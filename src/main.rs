mod api;
mod app;
mod art;
mod audio;
mod auth;
mod cache;
mod dash;
mod deck;
mod slant;
mod extras;
mod memory;
mod letters;
mod model;
mod motion;
mod pages;
mod palette;
mod remote;
mod scope;
mod stage;
mod ui;

use anyhow::{Context, Result};
use app::{App, Backend};
use crossterm::{
    terminal::{BeginSynchronizedUpdate, EndSynchronizedUpdate},
    event::{DisableBracketedPaste, DisableMouseCapture, EnableBracketedPaste, EnableMouseCapture, EventStream},
    execute,
    terminal::SetTitle,
};
use futures_util::StreamExt;
use ratatui_image::picker::Picker;
use std::{
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::mpsc::unbounded_channel;

const HELP: &str = "tidal-tui - a full-screen Tidal player for the terminal

  tidal-tui              open the player (asks you to log in the first time)
  tidal-tui --previews   play 30-second previews here instead of using the Tidal app
  tidal-tui --blocks     draw covers with coloured blocks, if images look wrong
  tidal-tui --calm       turn animations off
  tidal-tui show         bring back the Tidal app's window, which is hidden while this runs
  tidal-tui logout       forget the saved login";

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    // How the player starts Tidal, see `remote::launch`.
    match args.iter().map(String::as_str).collect::<Vec<_>>()[..] {
        [remote::OPEN_FLAG, url] if url.starts_with("tidal://") => {
            remote::shell_open(url);
            return Ok(());
        }
        [remote::START_FLAG] => {
            remote::start_here();
            return Ok(());
        }
        [remote::WATCH_FLAG, player] => {
            remote::stop_tidal_after(player.parse()?);
            return Ok(());
        }
        _ => {}
    }
    let has = |flag: &str| args.iter().any(|a| a == flag);
    if let Some(unknown) = args.iter().find(|a| !["--previews", "--blocks", "--calm", "login", "logout", "show"].contains(&a.as_str())) {
        println!("{HELP}");
        anyhow::ensure!(matches!(unknown.as_str(), "--help" | "-h"), "unknown option: {unknown}");
        return Ok(());
    }
    if has("show") {
        remote::show();
        return Ok(());
    }
    let http = reqwest::Client::builder().user_agent("tidal-tui").connect_timeout(Duration::from_secs(10)).build()?;
    let auth = Arc::new(auth::Auth::load(http.clone()));
    if has("logout") {
        auth.logout().await?;
        memory::forget();
        cache::clear();
        println!("Logged out.");
        return Ok(());
    }
    if has("login") || !auth.is_logged_in().await {
        auth.login(|url| println!("Log in to Tidal in your browser. If it didn't open, visit:\n\n{url}\n")).await?;
        // It may be another account now.
        cache::clear();
    }
    let api = api::Api { http, auth };
    let memory = memory::load();
    let country = match &memory.country {
        // Known from last time, so there's nothing to wait for; it is checked again meanwhile.
        Some(country) => country.clone(),
        None => {
            // Checks the login while plain messages can still be printed.
            if let Err(e) = api.auth.token().await {
                anyhow::bail!("{e:#}\nIf this keeps happening, run: tidal-tui login");
            }
            api.country().await.or_else(|| std::env::var("TIDAL_COUNTRY").ok()).unwrap_or_else(|| "US".into())
        }
    };
    std::thread::spawn(cache::trim);

    let mut terminal = ratatui::init();
    // However this ends, Tidal's window must not stay invisible.
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if let Ok(dir) = auth::data_dir() {
            let what = format!("version {}\n{info}\n{}\n", env!("CARGO_PKG_VERSION"), std::backtrace::Backtrace::force_capture());
            let _ = std::fs::write(dir.join("tui-crash.log"), what);
        }
        // Panics in the audio decoder are caught and survivable, so only a dying main thread counts.
        if std::thread::current().name() == Some("main") {
            remote::leave();
        }
        previous(info);
    }));
    remote::reveal_on_close();
    let picker = if has("--blocks") { Picker::halfblocks() } else { Picker::from_query_stdio().unwrap_or_else(|_| Picker::halfblocks()) };
    let _ = execute!(std::io::stdout(), EnableMouseCapture, EnableBracketedPaste, SetTitle("TIDAL"));
    let result = run(&mut terminal, api, country, memory, picker, has("--previews"), has("--calm")).await;
    let _ = execute!(std::io::stdout(), DisableMouseCapture, DisableBracketedPaste);
    ratatui::restore();
    remote::leave();
    result
}

/// Windows usually wakes programs only every 15.6 ms, which makes motion uneven. This asks for
/// more exact timing, and only while something moves, as it costs power.
struct FineClock(bool);

impl FineClock {
    fn set(&mut self, on: bool) {
        use windows::Win32::Media::{timeBeginPeriod, timeEndPeriod};
        if self.0 != on {
            self.0 = on;
            // SAFETY: plain calls without pointers; each begin is matched by an end.
            unsafe { if on { timeBeginPeriod(1) } else { timeEndPeriod(1) } };
        }
    }
}

impl Drop for FineClock {
    fn drop(&mut self) {
        self.set(false);
    }
}

async fn run(
    terminal: &mut ratatui::DefaultTerminal,
    api: api::Api,
    country: String,
    memory: memory::Memory,
    picker: Picker,
    previews: bool,
    calm: bool,
) -> Result<()> {
    let (tx, mut messages) = unbounded_channel();
    let (art_tx, mut art) = unbounded_channel();
    // Only one of these is used; the other sender is kept so its channel stays quiet.
    let (remote_tx, mut remote_events) = unbounded_channel();
    let (audio_tx, mut audio_events) = unbounded_channel();
    let (_keep_remote, _keep_audio) = (remote_tx.clone(), audio_tx.clone());

    let use_app = !previews && remote::installed();
    let backend = if use_app { Backend::App(remote::spawn(remote_tx)) } else { Backend::Preview(audio::Player::spawn(audio_tx)) };
    let gallery = art::Gallery::new(api.http.clone(), picker, art_tx);
    let (check, report) = (api.clone(), tx.clone());
    tokio::spawn(async move {
        if let Err(e) = check.auth.token().await {
            let _ = report.send(app::Msg::Problem(format!("{e:#}. If this keeps happening, quit and run: tidal-tui login")));
        } else if let Some(country) = check.country().await {
            let _ = report.send(app::Msg::Country(country));
        }
    });
    let mut app = App::new(api, tx, gallery, backend, country, calm);
    app.keep_pages();
    if !use_app && !previews {
        app.notify("Install the Tidal app to hear full tracks. Playing previews.", false);
    }

    app.remember(memory);
    let (mut saved, mut saved_at) = (app.memory(), Instant::now());
    let mut window_title = String::new();
    // How long the terminal took over the last frame; a slow one gets fewer.
    let mut took = Duration::ZERO;

    let mut clock = FineClock(false);
    let mut input = EventStream::new();
    let mut frame = tokio::time::interval(Duration::from_millis(16));
    frame.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let (mut dirty, mut idle) = (true, 0);
    while !app.quit {
        tokio::select! {
            event = input.next() => {
                app.on_input(event.context("the terminal closed")??);
                dirty = true;
            }
            Some(m) = messages.recv() => { app.on_msg(m); dirty = true; }
            Some(a) = art.recv() => { app.on_art(a); dirty = true; }
            Some(e) = remote_events.recv() => app.on_remote(e),
            Some(e) = audio_events.recv() => { app.on_audio(e); dirty = true; }
            _ = frame.tick() => {
                app.tick();
                clock.set(app.pace() <= 2);
                idle += 1;
                if saved_at.elapsed() > Duration::from_secs(10) {
                    saved_at = Instant::now();
                    let now = app.memory();
                    if now != saved {
                        memory::save(&now);
                        saved = now;
                    }
                }
                let title = app.window_title();
                if title != window_title {
                    let _ = execute!(std::io::stdout(), SetTitle(&title));
                    window_title = title;
                }
                if (dirty || idle >= app.pace()) && idle > (took.as_millis() / 14) as u32 {
                    let begin = Instant::now();
                    // The terminal shows each frame in one go instead of as it trickles in.
                    let _ = execute!(std::io::stdout(), BeginSynchronizedUpdate);
                    terminal.draw(|f| ui::draw(f, &mut app))?;
                    let _ = execute!(std::io::stdout(), EndSynchronizedUpdate);
                    (dirty, idle) = (false, 0);
                    took = begin.elapsed();
                }
            }
        }
    }
    memory::save(&app.memory());
    Ok(())
}
