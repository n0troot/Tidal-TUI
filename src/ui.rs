//! Draws the interface.

use crate::{
    cache,
    deck::{self, Room},
    app::{ART_WIDTH, App, CARD_WIDTH, Hit, NAV, Panel, Popup, Repeat, Row, Wave, rows},
    art::rgb,
    letters::Spot,
    model::{Cover, Item, Kind, Rgb, Track, clock},
    motion::{self, BASE, Motion, ease, fit, hue_shift, mix},
    pages::Route,
    palette,
    stage::{self, Canvas, Look, Scene},
};
use ratatui::{
    Frame,
    buffer::{Buffer, CellDiffOption},
    layout::{Alignment, Constraint, Layout, Margin, Rect},
    style::{Color, Modifier, Style, Stylize},
    text::{Line, Span},
    widgets::{Block, BorderType, Clear, Paragraph, Widget},
};
use std::borrow::Cow;
use unicode_bidi::BidiInfo;
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};

const PANEL: Rgb = (17, 17, 22);
const RAISED: Rgb = (30, 30, 38);
const TEXT: Color = Color::Rgb(238, 238, 243);
const SOFT: Color = Color::Rgb(158, 158, 172);
const FAINT: Color = Color::Rgb(98, 98, 112);

/// Shortens or pads text to exactly `width` columns.
fn pad(s: &str, width: usize) -> String {
    let s = fit(s, width);
    let gap = width.saturating_sub(s.width());
    s + &" ".repeat(gap)
}

/// Reorders right-to-left text for display. Terminals place characters strictly left to right,
/// so Hebrew and Arabic would otherwise read backwards.
pub fn visual(s: &str) -> Cow<'_, str> {
    if !s.chars().any(|c| matches!(c, '\u{590}'..='\u{8ff}' | '\u{fb1d}'..='\u{fdff}' | '\u{fe70}'..='\u{feff}')) {
        return Cow::Borrowed(s);
    }
    let info = BidiInfo::new(s, None);
    let mut out = String::with_capacity(s.len());
    for paragraph in &info.paragraphs {
        let (levels, runs) = info.visual_runs(paragraph, paragraph.range.clone());
        for run in runs {
            if levels[run.start].is_ltr() {
                out.push_str(&s[run]);
                continue;
            }
            // Reverse the run, keeping vowel points attached to their letter.
            let mut letters: Vec<String> = Vec::new();
            for c in s[run].chars() {
                match letters.last_mut() {
                    Some(last) if c.width() == Some(0) => last.push(c),
                    _ => letters.push(match c {
                        '(' => ')',
                        ')' => '(',
                        '[' => ']',
                        ']' => '[',
                        other => other,
                    }.into()),
                }
            }
            out.extend(letters.into_iter().rev());
        }
    }
    Cow::Owned(out)
}

fn fill(buf: &mut Buffer, area: Rect, color: Rgb) {
    let area = area.intersection(buf.area);
    buf.set_style(area, Style::new().bg(rgb(color)));
}

fn text(buf: &mut Buffer, x: u16, y: u16, width: u16, s: &str, style: Style) {
    if buf.area.contains((x, y).into()) {
        buf.set_stringn(x, y, visual(&fit(s, width as usize)), width as usize, style);
    }
}

/// Like `text`, but what doesn't fit scrolls through. `age` is how long it has been there.
#[allow(clippy::too_many_arguments)]
fn roll(buf: &mut Buffer, motion: &Motion, x: u16, y: u16, width: u16, s: &str, style: Style, age: f32) {
    text(buf, x, y, width, &motion.roll(s, width as usize, age), style);
}

/// Characters that are missing from the fonts that Windows comes with, and others in their place.
const EVERYWHERE: [(&str, &str); 29] = [
    ("╭", "┌"), ("╮", "┐"), ("╰", "└"), ("╯", "┘"), ("●", "•"),
    ("◆", "♦"), ("⇄", "↔"), ("↻", "∞"), ("⌕", "»"), ("✦", "☼"), ("☾", "○"), ("∿", "≈"), ("▶", "►"), ("▸", "►"), ("◂", "◄"), ("‖", "║"), ("▣", "■"),
    ("□", "■"), ("━", "─"), ("▁", "_"), ("▂", "▄"), ("▃", "▄"), ("▅", "▄"), ("▆", "█"), ("▇", "█"), ("▎", "▌"), ("▏", "│"), ("▔", "▀"), ("▕", "▐"),
];

pub fn draw(f: &mut Frame, app: &mut App) {
    draw_all(f, app);
    for cell in &mut f.buffer_mut().content {
        // Text and pictures aren't in question.
        if cell.symbol().is_ascii() || cell.symbol().len() > 4 {
            continue;
        }
        if let Some((_, other)) = EVERYWHERE.iter().find(|e| e.0 == cell.symbol()) {
            cell.set_symbol(other);
        }
        #[cfg(test)]
        if let Some(c) = cell.symbol().chars().next().filter(|c| matches!(*c as u32, 0x2190..=0x2bff | 0x1cc00..=0x1ffff)) {
            assert!("←↑→↓↔∞≈≡─│┌┐└┘├┤┬┴┼║═▀▄█▌▐░▒▓■►◄○♦♥♪☼".contains(c), "not every font has {c}");
        }
    }
}

fn draw_all(f: &mut Frame, app: &mut App) {
    app.hits.clear();
    app.gallery.tick();
    let area = f.area();
    fill(f.buffer_mut(), area, BASE);
    if area.width < 70 || area.height < 18 {
        let message = Paragraph::new("Please make this window a little larger").alignment(Alignment::Center).fg(SOFT);
        f.render_widget(message, area);
        return;
    }
    let nav = nav_row(nav_index(app));
    let tint = playing_now(app).and_then(|p| p.2?.color).unwrap_or((34, 34, 44));
    let bass = if app.now_playing && app.playing { app.spectrum.bass() } else { 0.0 };
    app.accent = app.motion.step(app.accent_target, tint, nav as f32, bass);
    if let Some(t) = app.motion.splash() {
        return motion::splash(f.buffer_mut(), area, app.accent, t);
    }
    // Images are drawn by the terminal on top of text, so leave them out behind a popup.
    let covered = app.popup.is_some() && app.gallery.has_pixels();
    if app.now_playing && app.stage.open {
        show_stage(f.buffer_mut(), area, app, covered);
    } else if app.now_playing {
        now_playing(f.buffer_mut(), area, app, covered);
    } else {
        app.motion.now_playing_age(false);
        let [body, bar] = Layout::vertical([Constraint::Min(5), Constraint::Length(6)]).areas(area);
        let [side, main] = Layout::horizontal([Constraint::Length(20), Constraint::Min(20)]).areas(body);
        sidebar(f.buffer_mut(), side, app);
        content(f.buffer_mut(), main, app, covered);
        player_bar(f.buffer_mut(), bar, app, covered);
    }
    if app.popup.is_none() {
        hover(f.buffer_mut(), app);
    }
    toast(f.buffer_mut(), area, app);
    popup(f, area, app);
}

/// Lights up whatever a click would act on.
fn hover(buf: &mut Buffer, app: &App) {
    let Some(at) = app.hover else { return };
    let Some((area, hit)) = app.hits.iter().rev().find(|(r, _)| r.contains(at)) else { return };
    if matches!(hit, Hit::Progress | Hit::Volume | Hit::SearchBox) || (app.now_playing && matches!(hit, Hit::NowPlaying)) {
        return;
    }
    let lift = |c: Color, by: f32| if let Color::Rgb(r, g, b) = c { rgb(mix((r, g, b), (255, 255, 255), by)) } else { c };
    let area = area.intersection(buf.area);
    for y in area.y..area.bottom() {
        for x in area.x..area.right() {
            let cell = &mut buf[(x, y)];
            if cell.diff_option == CellDiffOption::None {
                (cell.fg, cell.bg) = (lift(cell.fg, 0.25), lift(cell.bg, 0.07));
            }
        }
    }
}

/// The visual mode: one scene over the whole screen, with the lyrics in big letters.
fn show_stage(buf: &mut Buffer, area: Rect, app: &mut App, covered: bool) {
    let still = app.motion.calm;
    app.update_spectrum(stage::BANDS);
    app.stage.step(&app.spectrum.bars, app.motion.pulse, still);
    let (w, h) = (area.width as f32, area.height as f32 * 2.0);
    let playing = playing_now(app);
    let position = app.live_position();
    let mut words = None;
    let mut sung = false;
    let mut coming = String::new();
    if let Some(Ok(Some(found))) = &app.lyrics.answer && found.synced() {
        sung = true;
        if let Some((i, (Some(since), line))) = found.at(position).and_then(|i| Some((i, found.lines.get(i)?))) {
            coming = found.lines.get(i + 1).map_or(String::new(), |l| l.1.clone());
            words = Some((line.clone(), (position - since) as f32));
        }
    }
    // Before the singing starts, and at the start of songs without lyrics: the title.
    let turntable = app.stage.scene == Scene::Turntable;
    if let Some((title, artist, ..)) = &playing {
        let age = app.motion.track_age(title);
        if words.is_none() && (position < 9.0 || age < 9.0 || (turntable && !sung)) {
            words = Some((title.clone(), age));
            coming = artist.clone();
        }
    }
    let sleeve = playing.as_ref().and_then(|p| p.2.clone());
    // It leaves room for lyrics below the turntable, or for the title.
    let room = Room::new(w, h);
    let mut canvas = Canvas::new(area);
    let look = Look { accent: app.accent, tint: app.motion.tint(), pulse: app.motion.pulse };
    if turntable {
        deck::wall(&mut canvas, &room, look.accent, look.tint);
        if app.stage.deck.step(sleeve.as_ref(), app.playing, still) {
            app.motion.stir();
        }
    }
    app.stage.paint(&mut canvas, &look);
    let controls_shown = if app.playing { stage::controls_shown(app.motion.age(app.stage.touched)) } else { 1.0 };
    if controls_shown > 0.0 {
        canvas.shade(canvas.h.saturating_sub(12), 0.85 * controls_shown);
    }
    let mut plain = None;
    let mut drawn = false;
    if let Some((line, age)) = words.filter(|w| !w.0.trim().is_empty()) {
        let (middle, space) = match app.stage.scene {
            Scene::Turntable => room.words,
            Scene::Mountains => (h * 0.24, h * 0.42),
            _ => (h * 0.46, h * 0.6),
        };
        let shown = if still { 1.0 } else { ease(age / 0.4) };
        let color = mix((255, 255, 255), app.accent, 0.12 + 0.25 * app.motion.pulse);
        let wide = (canvas.w as f32 * 0.86) as usize;
        let order = |l: &str| visual(l).into_owned();
        // Letters as a picture stay as they are while the scene moves around them.
        let fine = app.gallery.sixels().filter(|_| !covered);
        let sharp = fine.and_then(|cell| {
            let mask = app.stage.letters.set(&line, wide, space as usize, cell, order)?;
            Some((Spot::new(mask, &canvas, (w / 2.0) as i32, middle as i32, cell)?, mask, cell))
        });
        if let Some((spot, mask, cell)) = sharp {
            spot.calm(&mut canvas);
            canvas.fade(ease(app.motion.age(app.stage.since) / 0.5));
            canvas.show(buf, area);
            let color = mix((255, 255, 255), app.accent_target, 0.14);
            app.stage.sharp.show(buf, area, &canvas, mask, &spot, color, cell);
            plain = Some((coming, middle as u16 / 2 + mask.h as u16 / 4 + 1, SOFT));
            drawn = true;
        } else {
            // Behind a menu there can be no picture, and coarse letters would look blurry.
            let coarse = app.gallery.sixels().is_none();
            match app.stage.letters.set(&line, wide, space as usize, (1, 2), order).filter(|_| coarse) {
            Some(mask) => {
                // Each line rises into place.
                let y = middle + (1.0 - shown) * 5.0;
                canvas.write(mask, (w / 2.0) as i32, y as i32, color, shown);
                plain = Some((coming, middle as u16 / 2 + mask.h as u16 / 4 + 1, SOFT));
            }
            None => plain = Some((line, middle as u16 / 2, TEXT)),
            }
        }
    }
    if !drawn {
        canvas.fade(ease(app.motion.age(app.stage.since) / 0.5));
        canvas.show(buf, area);
    }
    if let Some((line, row, color)) = plain.filter(|p| !p.0.is_empty() && p.1 + 3 < area.height) {
        let line = fit(&line, area.width as usize - 8);
        let x = area.x + (area.width - line.width() as u16) / 2;
        text(buf, x, area.y + row, area.width - 8, &line, Style::new().fg(color).bold());
    }
    if turntable {
        // All sizes of it come from the same file.
        let wide = app.gallery.pixels((room.sleeve.across.0 / 2.0) as u16);
        let address = |c: &Cover| c.url(wide).map(String::from);
        let moving = app.stage.deck.moving();
        let (keys, urls) = (moving.map(|c| c.and_then(|c| c.url(0)).map(String::from)), moving.map(|c| c.and_then(address)));
        for (key, url) in keys.into_iter().zip(&urls) {
            if let Some((key, accent)) = key.zip(url.as_ref().and_then(|u| app.gallery.prepare(u))) {
                app.accents.entry(key).or_insert(accent);
            }
            // The next one is made while the old one is on its way.
            if let Some(url) = url {
                app.gallery.slanted(url, &room.sleeve, area);
            }
        }
        let shown = ease(app.motion.age(app.stage.since) / 0.5);
        let color = mix(BASE, mix(app.accent, (255, 255, 255), 0.72), shown);
        let through = (position / app.duration.max(1.0)) as f32;
        let standing = app.stage.deck.standing().and_then(address).filter(|_| !covered);
        let ready = standing.as_ref().is_some_and(|u| app.gallery.slanted(u, &room.sleeve, area).is_some());
        let thumbs = [0, 1].map(|i| urls[i].as_ref().and_then(|u| app.gallery.thumb(u)));
        app.stage.deck.show(buf, area, &canvas, &room, color, &app.spectrum.bars, app.motion.pulse, through, thumbs, ready);
        if let Some(picture) = standing.as_ref().and_then(|u| app.gallery.slanted(u, &room.sleeve, area)) {
            picture.show(buf, area);
        }
    }
    if let Some(cover) = playing.as_ref().and_then(|p| p.2.as_ref()) && let Some(accent) = cover.url(0).and_then(|k| app.accents.get(k)) {
        app.accent_target = *accent;
    }
    if controls_shown < 0.5 {
        return;
    }
    let y = area.bottom() - 4;
    let (title, artist) = playing.map_or(("Nothing playing".into(), String::new()), |p| (p.0, p.1));
    let left = area.width as usize - 24;
    text(buf, area.x + 4, y, left as u16, &title, Style::new().fg(TEXT).bold());
    let used = fit(&title, left).width();
    text(buf, area.x + 6 + used as u16, y, (left - used).saturating_sub(2) as u16, &artist, Style::new().fg(SOFT));
    let name = app.stage.scene.name();
    text(buf, area.right() - 4 - name.len() as u16, y, name.len() as u16, name, Style::new().fg(rgb(app.accent)).bold());
    progress(buf, Rect::new(area.x + 4, area.bottom() - 3, area.width - 8, 1), app);
    controls(buf, area.x + area.width / 2, area.bottom() - 2, app);
    volume(buf, area.right() - 4, area.bottom() - 2, app);
    text(buf, area.x + 4, area.bottom() - 2, (area.width / 2).saturating_sub(17), "esc back  c scene", Style::new().fg(SOFT));
}

/// Menu row of entry `i`, leaving gaps between discovery, the library and the queue.
fn nav_row(i: usize) -> u16 {
    i as u16 + (i >= 2) as u16 + (i >= 6) as u16
}

fn nav_index(app: &App) -> usize {
    let root = &app.views[0].route;
    NAV.iter().position(|(_, r)| std::mem::discriminant(r) == std::mem::discriminant(root)).unwrap_or(0)
}

fn sidebar(buf: &mut Buffer, area: Rect, app: &mut App) {
    fill(buf, area, PANEL);
    let accent = rgb(app.accent);
    text(buf, area.x + 2, area.y + 1, 16, "◆ T I D A L", Style::new().fg(accent).bold());
    app.motion.shine(buf, Rect::new(area.x + 2, area.y + 1, 11, 1), app.accent);
    // The highlight glides between entries.
    let glow = Rect::new(area.x, area.y + 3 + app.motion.nav.round() as u16, area.width, 1);
    if glow.y < area.bottom() {
        for x in 0..glow.width {
            let c = mix(mix(PANEL, app.accent, 0.28), PANEL, x as f32 / glow.width as f32);
            buf[(glow.x + x, glow.y)].set_bg(rgb(c));
        }
        text(buf, glow.x, glow.y, 1, "▌", Style::new().fg(accent));
    }
    let current = nav_index(app);
    for (i, (name, _)) in NAV.iter().enumerate() {
        let y = area.y + 3 + nav_row(i);
        if y >= area.bottom() {
            break;
        }
        let row = Rect::new(area.x, y, area.width, 1);
        let here = i == current;
        let style = if here { Style::new().fg(TEXT).bold() } else { Style::new().fg(SOFT) };
        text(buf, area.x + 2, y, 14, name, style);
        text(buf, area.right() - 3, y, 1, &(i + 1).to_string(), Style::new().fg(FAINT));
        app.hits.push((row, Hit::Nav(i)));
    }
    if area.height > 17 {
        text(buf, area.x + 2, area.bottom() - 2, 16, "? help", Style::new().fg(FAINT));
    }
}

fn content(buf: &mut Buffer, area: Rect, app: &mut App, covered: bool) {
    let mut area = area.inner(Margin::new(2, 1));
    // Wide windows have room for a preview of what is selected.
    let card_page = !matches!(app.view().route, Route::Album(_) | Route::Playlist(_) | Route::Queue);
    if area.width >= 126 && card_page && area.height >= 24 {
        let side = (area.width / 3).min(46);
        preview(buf, Rect::new(area.right() - side, area.y, side, area.height), app, covered);
        area.width -= side + 3;
    }
    let top = if matches!(app.view().route, Route::Search(_)) {
        search_box(buf, area, app)
    } else if app.view().page.header.is_some() && area.height >= 18 {
        heading(buf, area, app, covered)
    } else {
        text(buf, area.x, area.y, area.width, &title(app), Style::new().fg(TEXT).bold());
        2
    };
    let list = Rect { y: area.y + top, height: area.height.saturating_sub(top), ..area };
    app.list_area = list;
    app.card_height = app.gallery.square(ART_WIDTH) + 3;

    let age = app.motion.age(app.view().since);
    if app.view().loading && app.view().page.len() == 0 {
        skeleton(buf, list, app);
        return;
    }
    let view = app.view();
    if view.page.len() == 0 {
        let (message, color) = match (&view.error, &view.route) {
            (Some(e), _) => (format!("{e}  ·  F5 to try again"), Color::Rgb(255, 120, 120)),
            (_, Route::Search(q)) if q.is_empty() => ("Find tracks, albums, artists and playlists".into(), FAINT),
            (_, Route::Search(q)) => (format!("Nothing found for \"{q}\""), SOFT),
            (_, Route::Queue) => ("Your queue is empty. Play something, or press a on a track.".into(), FAINT),
            _ => ("Nothing here yet".into(), FAINT),
        };
        text(buf, list.x, list.y + 1, list.width, &message, Style::new().fg(color));
        return;
    }
    list_rows(buf, list, app, covered);
    let from = if app.view().page.header.is_some() { area } else { list };
    motion::reveal(buf, from, age);
}

/// Shapes standing in for a page that is on its way.
fn skeleton(buf: &mut Buffer, area: Rect, app: &App) {
    let time = app.motion.time();
    let cards = matches!(app.view().route, Route::Home | Route::Albums | Route::Artists | Route::Playlists);
    if cards {
        for y in (area.y..area.bottom()).step_by(app.card_height as usize) {
            for x in (area.x..area.right().saturating_sub(ART_WIDTH - 1)).step_by(CARD_WIDTH as usize) {
                let art = app.card_height - 3;
                motion::shimmer(buf, Rect::new(x, y, ART_WIDTH, art).intersection(area), time);
                motion::shimmer(buf, Rect::new(x, y + art + 1, ART_WIDTH / 2, 1).intersection(area), time);
            }
        }
        return;
    }
    for (i, y) in (area.y..area.bottom()).step_by(2).enumerate() {
        // Uneven lengths read as text.
        let width = area.width / 4 + (i as u16 * 7) % (area.width / 5).max(1);
        motion::shimmer(buf, Rect::new(area.x + 6, y, width, 1).intersection(area), time);
        motion::shimmer(buf, Rect::new(area.x + area.width * 3 / 5, y, area.width / 6, 1).intersection(area), time);
    }
}

fn title(app: &App) -> String {
    let view = app.view();
    match &view.route {
        Route::Queue if !app.queue.is_empty() => {
            let left: f64 = app.queue.iter().skip(app.current.unwrap_or(0)).map(|t| t.secs).sum();
            format!("Queue  ·  {} tracks  ·  {} left", app.queue.len(), clock(left))
        }
        // Until a page loads, name it after its menu entry.
        route if view.page.title.is_empty() => {
            let same = |r: &Route| std::mem::discriminant(r) == std::mem::discriminant(route);
            NAV.into_iter().find(|(_, r)| same(r)).map_or("", |(name, _)| name).to_string()
        }
        _ => view.page.title.clone(),
    }
}

fn search_box(buf: &mut Buffer, area: Rect, app: &mut App) -> u16 {
    let bar = Rect { height: 1, ..area };
    fill(buf, bar, RAISED);
    let accent = Style::new().fg(rgb(app.accent));
    text(buf, area.x + 1, area.y, 2, "⌕", accent.bold());
    let room = area.width.saturating_sub(6) as usize;
    if app.query.is_empty() && !app.typing {
        text(buf, area.x + 4, area.y, room as u16, "Press / to search", Style::new().fg(FAINT));
    } else {
        // Keep the end of long searches in view.
        let mut shown = app.query.as_str();
        while shown.width() > room.saturating_sub(1) {
            let mut chars = shown.chars();
            chars.next();
            shown = chars.as_str();
        }
        let style = Style::new().fg(TEXT).bold();
        let marked = app.typing && app.replacing;
        text(buf, area.x + 4, area.y, room as u16, shown, if marked { style.bg(rgb(mix(RAISED, app.accent, 0.4))) } else { style });
        if app.typing {
            text(buf, area.x + 4 + shown.width() as u16, area.y, 1, "▏", accent);
        }
    }
    app.hits.push((bar, Hit::SearchBox));
    let mut line = vec![];
    if app.typing && !app.suggestions.is_empty() {
        line.push(Span::styled("tab ", accent));
        for (i, s) in app.suggestions.iter().enumerate() {
            let style = if i == 0 { Style::new().fg(TEXT) } else { Style::new().fg(FAINT) };
            line.push(Span::styled(visual(s).into_owned(), style));
            line.push(Span::raw("   "));
        }
    } else if app.view().loading {
        line.push(Span::styled(format!("{} searching", motion::spinner(app.motion.time())), Style::new().fg(FAINT)));
    }
    buf.set_line(area.x + 1, area.y + 1, &Line::from(line), area.width.saturating_sub(1));
    3
}

fn header(buf: &mut Buffer, area: Rect, app: &mut App, covered: bool) -> u16 {
    let Some(card) = app.view().page.header.clone() else { return 0 };
    let width = 16;
    let height = app.gallery.square(width);
    let art = Rect::new(area.x, area.y, width, height);
    let tint = card.cover.as_ref().and_then(|c| c.color).unwrap_or(RAISED);
    // A soft glow in the cover's own colour behind the heading.
    for y in 0..height {
        let glow = mix(mix(BASE, tint, 0.55), BASE, y as f32 / height as f32);
        fill(buf, Rect::new(area.x, area.y + y, area.width, 1), glow);
    }
    cover(buf, app, card.cover.as_ref(), art, area, covered);
    let x = art.right() + 3;
    let w = area.right().saturating_sub(x);
    let kind = match card.kind {
        Kind::Album => "ALBUM",
        Kind::Artist => "ARTIST",
        Kind::Playlist => "PLAYLIST",
    };
    text(buf, x, area.y + 1, w, kind, Style::new().fg(rgb(app.accent)).bold());
    let age = app.motion.age(app.view().since);
    roll(buf, &app.motion, x, area.y + 2, w, &card.title, Style::new().fg(TEXT).bold(), age);
    roll(buf, &app.motion, x, area.y + 3, w, &card.subtitle, Style::new().fg(SOFT), age);
    let page = &app.view().page;
    let tracks: Vec<f64> =
        page.sections.iter().flat_map(|s| &s.items).filter_map(|i| if let Item::Track(t) = i { Some(t.secs) } else { None }).collect();
    if card.kind != Kind::Artist && !tracks.is_empty() {
        let more = if page.next.is_some() { "+" } else { "" };
        let line = format!("{}{more} tracks  ·  {}{more}", tracks.len(), clock(tracks.iter().sum()));
        text(buf, x, area.y + 4, w, &line, Style::new().fg(FAINT));
    }
    if card.kind == Kind::Artist {
        let releases = page.sections.iter().flat_map(|s| &s.items).filter(|i| matches!(i, Item::Card(c) if c.release.is_some())).count();
        let wait = if page.filling { format!("  {} loading more", motion::spinner(app.motion.time())) } else { String::new() };
        text(buf, x, area.y + 4, w, &format!("{releases} releases{wait}"), Style::new().fg(FAINT));
        text(buf, x, area.y + 5, w, "pgdn / pgup to jump between sections", Style::new().fg(FAINT));
    }
    height + 1
}

fn cover(buf: &mut Buffer, app: &mut App, c: Option<&Cover>, area: Rect, clip: Rect, covered: bool) -> Option<Rgb> {
    let url = c.filter(|_| !covered).and_then(|c| c.url(app.gallery.pixels(area.width)));
    let tint = c.and_then(|c| c.color).map_or(RAISED, |t| mix(t, BASE, 0.3));
    let accent = app.gallery.draw(url, area, clip, tint, buf)?;
    let key = c.and_then(|c| c.url(0))?.to_string();
    Some(*app.accents.entry(key).or_insert(accent))
}

fn list_rows(buf: &mut Buffer, area: Rect, app: &mut App, covered: bool) {
    // Borrowed for the moment: copying a long list for every frame would take most of the time.
    let page = std::mem::take(&mut app.views.last_mut().expect("a view is open").page);
    let items: Vec<&Item> = page.sections.iter().flat_map(|s| &s.items).collect();
    let (selected, key, target) = (app.view().selected, app.view().key, app.view().scroll);
    // Pixel images are heavy to resend for every step of a smooth scroll.
    let instant = app.gallery.has_pixels();
    let scroll = app.motion.scroll_to(key, target, instant) as i32;
    let age = app.motion.age(app.view().since);
    let rows = rows(&page, area.width);
    let total: i32 = rows.iter().map(|r| app.row_height(r) as i32).sum();
    let mut y = area.y as i32 - scroll;
    focus(buf, area, app, &rows, selected, y);
    for row in &rows {
        let height = app.row_height(row) as i32;
        if y >= area.bottom() as i32 {
            break;
        }
        if y + height > area.y as i32 {
            match row {
                Row::Title(s) if y >= area.y as i32 => {
                    text(buf, area.x, y as u16, area.width, &page.sections[*s].title, Style::new().fg(TEXT).bold());
                }
                Row::Title(_) | Row::Gap => {}
                Row::Track(i) => {
                    if let Item::Track(t) = items[*i] {
                        let line = Rect::new(area.x, y as u16, area.width, 1);
                        track_row(buf, line, app, t, *i, *i == selected, page.header.is_some());
                    }
                }
                Row::Cards { first, count } => {
                    for n in 0..*count {
                        let i = first + n;
                        if let Item::Card(c) = items[i] {
                            // Pixel images can't fade in, so they wait for their row to appear.
                            let row = (y - area.y as i32).max(0) as u16;
                            let hidden = covered || (app.gallery.has_pixels() && motion::cascade(age, row) < 0.9);
                            card(buf, area, app, c, i, (area.x + n as u16 * CARD_WIDTH, y), i == selected, hidden);
                        }
                    }
                }
            }
        }
        y += height;
    }
    // Scroll indicator in the margin.
    if total > area.height as i32 {
        let size = (area.height as i32 * area.height as i32 / total).max(1);
        let top = scroll * (area.height as i32 - size) / (total - area.height as i32).max(1);
        for i in 0..size {
            let y = area.y as i32 + top + i;
            if y < area.bottom() as i32 {
                text(buf, area.right() + 1, y as u16, 1, "▐", Style::new().fg(rgb(RAISED)));
            }
        }
    }
    app.views.last_mut().expect("a view is open").page = page;
}

/// A lit frame behind the selected card, gliding from one to the next.
fn focus(buf: &mut Buffer, area: Rect, app: &mut App, rows: &[Row], selected: usize, mut y: i32) {
    let mut place = None;
    for row in rows {
        if let Row::Cards { first, count } = row
            && (*first..first + count).contains(&selected)
        {
            place = Some(((selected - first) as u16 * CARD_WIDTH + area.x, y));
            break;
        }
        y += app.row_height(row) as i32;
    }
    let Some((x, y)) = place else { return };
    let tall = app.card_height as i32 - 1;
    // Kept relative to the page, so that scrolling carries it along.
    let from_top = y - area.y as i32 + app.motion.scroll.round() as i32;
    let target = [x as f32 - 1.0, from_top as f32, ART_WIDTH as f32 + 2.0, tall as f32];
    let [fx, fy, fw, fh] = app.motion.focus_to(app.view().key, target);
    let (left, top) = (fx.round() as i32, (fy - app.motion.scroll).round() as i32 + area.y as i32);
    let (right, bottom) = (left + fw.round() as i32, top + fh.round() as i32);
    let glow = |row: i32| rgb(mix(BASE, app.accent, 0.16 + 0.24 * ((row - top) as f32 / fh.max(1.0)).clamp(0.0, 1.0)));
    for row in top - 1..=bottom {
        if row < area.y as i32 || row >= area.bottom() as i32 {
            continue;
        }
        for column in left.max(0)..right.min(buf.area.right() as i32) {
            let cell = &mut buf[(column as u16, row as u16)];
            // Half cells round off the top and the bottom.
            match row {
                _ if row == top - 1 => cell.set_symbol("▄").set_fg(glow(top)),
                _ if row == bottom => cell.set_symbol("▀").set_fg(glow(bottom)),
                _ => cell.set_bg(glow(row)),
            };
        }
    }
}

/// What the selected album, playlist or artist holds, without opening it.
fn preview(buf: &mut Buffer, area: Rect, app: &mut App, covered: bool) {
    let Some(item) = app.peek.clone() else { return };
    let art_width = (8..=area.width - 4).rev().find(|w| app.gallery.square(*w) <= area.height * 45 / 100).unwrap_or(8);
    let art = Rect::new(area.x + 2, area.y + 1, art_width, app.gallery.square(art_width));
    let (title, subtitle, picture) = match &item {
        Item::Card(c) => (c.title.clone(), c.subtitle.clone(), c.cover.clone()),
        Item::Track(t) => (t.title.clone(), t.artist_line(), t.cover.clone()),
    };
    let tint = picture.as_ref().and_then(|c| c.color).unwrap_or(RAISED);
    for y in 0..area.height {
        let shade = mix(mix(PANEL, tint, 0.42), PANEL, y as f32 / (area.height as f32 * 0.7));
        fill(buf, Rect::new(area.x, area.y + y, area.width, 1), shade);
    }
    cover(buf, app, picture.as_ref(), art, area, covered);
    let (x, w) = (area.x + 2, area.width - 4);
    let mut y = art.bottom() + 1;
    for line in wrap(&title, w as usize, 2) {
        text(buf, x, y, w, &line, Style::new().fg(TEXT).bold());
        y += 1;
    }
    let age = app.motion.since_selected();
    roll(buf, &app.motion, x, y, w, &subtitle, Style::new().fg(SOFT), age);
    y += 2;
    let bottom = area.bottom().saturating_sub(1);
    if let Item::Track(t) = &item {
        let facts = [
            ("Album", t.album.as_ref().map_or(String::new(), |a| a.name.clone())),
            ("Length", clock(t.secs)),
            ("Format", app.format_of(t).map_or(t.quality().into(), |f| f.quality())),
            ("Bitrate", app.format_of(t).map_or(String::new(), |f| format!("~{} kbps", f.kbps))),
        ];
        for (name, fact) in facts.iter().filter(|f| !f.1.is_empty()) {
            if y < bottom {
                text(buf, x, y, 9, name, Style::new().fg(FAINT));
                roll(buf, &app.motion, x + 9, y, w - 9, fact, Style::new().fg(SOFT), age);
            }
            y += 1;
        }
        if y + 1 < bottom {
            text(buf, x, y + 1, w, "enter play   R radio   L album", Style::new().fg(FAINT));
        }
        return;
    }
    let Some(page) = cache::behind(&item).and_then(|r| app.pages.peek(&r)) else {
        for i in 0..(bottom.saturating_sub(y) / 2).min(6) {
            motion::shimmer(buf, Rect::new(x, y + i * 2, w * (9 - i % 3) / 10, 1), app.motion.time());
        }
        return;
    };
    let tracks = page.sections.iter().flat_map(|s| &s.items).filter_map(|i| if let Item::Track(t) = i { Some(t) } else { None });
    for (i, t) in tracks.enumerate().take(bottom.saturating_sub(y) as usize) {
        let (y, time) = (y + i as u16, clock(t.secs));
        text(buf, x, y, 3, &format!("{:>2}", i + 1), Style::new().fg(FAINT));
        roll(buf, &app.motion, x + 4, y, w - 11, &t.title, Style::new().fg(Color::Rgb(205, 205, 215)), age);
        text(buf, x + w - time.width() as u16, y, 8, &time, Style::new().fg(FAINT));
    }
}

/// A page's heading: large at the top of the page, and a slim bar once it is scrolled.
fn heading(buf: &mut Buffer, area: Rect, app: &mut App, covered: bool) -> u16 {
    let Some(card) = app.view().page.header.clone() else { return 0 };
    let roomy = area.height >= 32 && area.width >= 80;
    let width = if roomy { 24 } else { 16 };
    let full = app.gallery.square(width) + if roomy { 2 } else { 0 };
    let slim = app.view().scroll > 0;
    let height = app.motion.heading_to(app.view().key, if slim { 1 } else { full });
    let tint = card.cover.as_ref().and_then(|c| c.color).unwrap_or(RAISED);
    if height < full {
        for y in 0..height {
            let across = mix(mix(BASE, tint, 0.6), BASE, y as f32 / full as f32);
            fill(buf, Rect::new(area.x, area.y + y, area.width, 1), across);
        }
        let age = app.motion.age(app.view().since);
        roll(buf, &app.motion, area.x + 2, area.y, area.width / 2, &card.title, Style::new().fg(TEXT).bold(), age);
        let used = card.title.width().min(area.width as usize / 2) as u16 + 4;
        roll(buf, &app.motion, area.x + used, area.y, area.width.saturating_sub(used), &card.subtitle, Style::new().fg(SOFT), age);
        return height + 1;
    }
    if !roomy {
        return header(buf, area, app, covered);
    }
    let place = Rect::new(area.x, area.y, area.width, height);
    let x = area.x + width + 5;
    let w = area.right().saturating_sub(x + 2);
    let mut canvas = Canvas::new(place);
    let (cw, ch) = (canvas.w as f32, canvas.h as f32);
    let other = hue_shift(tint, 0.10);
    // Light falling in from behind the cover, and a second colour from the far corner.
    canvas.each(|px, py| {
        let near = (-((px - 14.0).powi(2) + (py - ch * 0.3).powi(2)).sqrt() / (cw * 0.42)).exp();
        let far = (-((px - cw).powi(2) + (py * 2.0).powi(2)).sqrt() / (cw * 0.20)).exp();
        let edge = ((ch - py) / (ch * 0.35)).min(1.0);
        mix(BASE, mix(mix(BASE, tint, 0.18 + 0.75 * near), other, far * 0.5), edge)
    });
    let order = |l: &str| visual(l).into_owned();
    let fine = app.gallery.sixels().filter(|_| !covered);
    let mut title = fine.and_then(|cell| {
        let mask = app.headline.set(&card.title, w as usize, 17, cell, order)?;
        let spot = Spot::new(mask, &canvas, (x - area.x) as i32 + mask.w as i32 / 2, 5 + mask.h as i32 / 2, cell)?;
        canvas.show(buf, place);
        app.headline_sharp.show(buf, place, &canvas, mask, &spot, (250, 250, 253), cell);
        Some(mask.h as u16 / 2)
    });
    if title.is_none() {
        let coarse = app.gallery.sixels().is_none();
        title = app.headline.set(&card.title, w as usize, 17, (1, 2), order).filter(|_| coarse).map(|mask| {
            canvas.write(mask, (x - area.x) as i32 + mask.w as i32 / 2, 5 + mask.h as i32 / 2, (250, 250, 253), 1.0);
            mask.h as u16 / 2
        });
        canvas.show(buf, place);
    }
    cover(buf, app, card.cover.as_ref(), Rect::new(area.x + 2, area.y + 1, width, app.gallery.square(width)), area, covered);
    let kind = match card.kind {
        Kind::Album => "ALBUM",
        Kind::Artist => "ARTIST",
        Kind::Playlist => "PLAYLIST",
    };
    text(buf, x, area.y + 1, w, kind, Style::new().fg(rgb(app.accent)).bold());
    if card.kind == Kind::Artist && app.followed.contains(&card.id) {
        text(buf, x + 9, area.y + 1, w.saturating_sub(9), "♥ In your artists", Style::new().fg(rgb(app.accent)));
    }
    let age = app.motion.age(app.view().since);
    let mut y = area.y + 3 + title.unwrap_or(1);
    if title.is_none() {
        roll(buf, &app.motion, x, area.y + 3, w, &card.title, Style::new().fg(TEXT).bold(), age);
        y += 1;
    }
    roll(buf, &app.motion, x, y, w, &card.subtitle, Style::new().fg(Color::Rgb(205, 205, 215)), age);
    let page = &app.view().page;
    let items = || page.sections.iter().flat_map(|s| &s.items);
    let facts = if card.kind == Kind::Artist {
        let releases = items().filter(|i| matches!(i, Item::Card(c) if c.release.is_some())).count();
        let wait = if page.filling { format!("  {} loading more", motion::spinner(app.motion.time())) } else { String::new() };
        format!("{releases} releases{wait}")
    } else {
        let more = if page.next.is_some() { "+" } else { "" };
        let secs = items().filter_map(|i| if let Item::Track(t) = i { Some(t.secs) } else { None }).sum();
        let format = app.album_sample().map(|t| app.format_of(t).map_or(t.quality().into(), |f| f.quality())).filter(|f| !f.is_empty()).map_or(String::new(), |f| format!("  ·  {f}"));
        format!("{}{more} tracks  ·  {}{more}{format}", items().count(), clock(secs))
    };
    text(buf, x, y + 1, w, &facts, Style::new().fg(SOFT));
    let hint = if card.kind == Kind::Artist { "pgdn / pgup next section    F like" } else { "enter play    a queue    R radio" };
    if y + 3 < place.bottom() {
        text(buf, x, y + 3, w, hint, Style::new().fg(Color::Rgb(140, 140, 154)));
    }
    height + 1
}

fn track_row(buf: &mut Buffer, area: Rect, app: &mut App, t: &Track, index: usize, selected: bool, numbered: bool) {
    let in_queue = app.view().route == Route::Queue;
    let current = if in_queue { app.current == Some(index) } else { app.track().is_some_and(|c| c.id == t.id) };
    let accent = Style::new().fg(rgb(app.accent));
    if selected {
        // The highlight sweeps in from the left.
        let key = app.view().key;
        let reach = (ease(app.motion.selected_age(key, index) / 0.22) * area.width as f32) as u16;
        for x in 0..reach.min(area.width) {
            let c = mix(mix(BASE, app.accent, 0.30), RAISED, x as f32 / area.width as f32 * 1.6);
            buf[(area.x + x, area.y)].set_bg(rgb(c));
        }
        text(buf, area.x, area.y, 1, "▎", accent);
    }
    let marker = match current {
        true if app.starting => motion::spinner(app.motion.time()).to_string(),
        true if app.playing => motion::equaliser(app.motion.time()),
        true => "‖".to_string(),
        false => match t.number {
            Some((_, n)) if numbered && matches!(app.view().route, Route::Album(_)) => n.to_string(),
            _ => (index + 1).to_string(),
        },
    };
    text(buf, area.x + 1, area.y, 4, &format!("{marker:>3}"), if current { accent } else { Style::new().fg(FAINT) });
    let time = clock(t.secs);
    text(buf, area.right().saturating_sub(time.width() as u16 + 1), area.y, 8, &time, Style::new().fg(FAINT));
    if app.liked.contains(&t.id) {
        text(buf, area.right().saturating_sub(10), area.y, 1, "♥", accent);
    }
    let room = area.width.saturating_sub(18) as usize;
    let wide = room >= 70 && !matches!(app.view().route, Route::Album(_));
    let title_width = if wide { room * 42 / 100 } else { room * 58 / 100 };
    let artist_width = if wide { room * 29 / 100 } else { room - title_width };
    let quality = app.format_of(t).map_or(if t.hires { " HR".into() } else { String::new() }, |f| format!(" {}", f.short()));
    let badges = [(t.explicit, " E"), (true, quality.as_str())];
    let badge_width: usize = badges.iter().filter(|b| b.0).map(|b| b.1.width()).sum();
    // The selected row starts scrolling when it is selected, the others with the page.
    let page_age = app.motion.age(app.view().since);
    let age = if selected { app.motion.since_selected().min(page_age) } else { page_age };
    let mut line = vec![Span::styled(
        visual(&app.motion.roll(&t.title, title_width.saturating_sub(badge_width + 1), age)).into_owned(),
        if current { accent.bold() } else { Style::new().fg(TEXT) },
    )];
    line.extend(badges.iter().filter(|b| b.0).map(|b| Span::styled(b.1, Style::new().fg(FAINT))));
    let x = area.x + 6;
    buf.set_line(x, area.y, &Line::from(line), title_width as u16);
    let x = x + title_width as u16;
    roll(buf, &app.motion, x, area.y, artist_width.saturating_sub(1) as u16, &t.artist_line(), Style::new().fg(SOFT), age);
    if wide && let Some(album) = &t.album {
        let x = x + artist_width as u16;
        roll(buf, &app.motion, x, area.y, (room - title_width - artist_width) as u16, &album.name, Style::new().fg(FAINT), age);
    }
    app.hits.push((area, Hit::Item(index)));
}

#[allow(clippy::too_many_arguments)]
fn card(
    buf: &mut Buffer,
    clip: Rect,
    app: &mut App,
    c: &crate::model::Card,
    index: usize,
    (x, y): (u16, i32),
    selected: bool,
    covered: bool,
) {
    let art_height = app.card_height as i32 - 3;
    let accent = rgb(app.accent);
    let page_age = app.motion.age(app.view().since);
    // Partly scrolled cards: `Rect` can't start above the screen, so draw art only when its top shows.
    if y >= clip.y as i32 {
        let art = Rect::new(x, y as u16, ART_WIDTH, art_height as u16);
        cover(buf, app, c.cover.as_ref(), art, clip, covered);
    }
    let line = |n: i32| (y + art_height + n >= clip.y as i32 && y + art_height + n < clip.bottom() as i32).then(|| (y + art_height + n) as u16);
    if let Some(y) = line(0) {
        let style = if selected { Style::new().fg(accent).bold() } else { Style::new().fg(TEXT) };
        let indent = if selected { 2 } else { 0 };
        let key = app.view().key;
        text(buf, x, y, indent, "▸", style);
        let age = if selected { app.motion.selected_age(key, index).min(page_age) } else { page_age };
        roll(buf, &app.motion, x + indent, y, ART_WIDTH - indent, &c.title, style, age);
        if selected {
            app.motion.shine(buf, Rect::new(x, y, ART_WIDTH, 1), app.accent);
        }
    }
    if let Some(y) = line(1) {
        let age = if selected { app.motion.since_selected().min(page_age) } else { page_age };
        let liked = c.kind == Kind::Artist && app.followed.contains(&c.id);
        let from = if liked { 2 } else { 0 };
        text(buf, x, y, from, "♥", Style::new().fg(accent));
        roll(buf, &app.motion, x + from, y, ART_WIDTH - from, &c.subtitle, Style::new().fg(if selected { Color::Rgb(215, 215, 222) } else { FAINT }), age);
    }
    let top = y.max(clip.y as i32) as u16;
    let bottom = (y + art_height + 2).clamp(clip.y as i32, clip.bottom() as i32) as u16;
    app.hits.push((Rect::new(x, top, ART_WIDTH, bottom.saturating_sub(top)), Hit::Item(index)));
}

/// Title, artist and cover of whatever is playing.
fn playing_now(app: &App) -> Option<(String, String, Option<Cover>)> {
    if let Some(t) = app.shown() {
        return Some((t.title.clone(), t.artist_line(), t.cover.clone()));
    }
    app.external.as_ref().map(|s| (s.title.clone(), s.artist.clone(), None))
}

fn progress(buf: &mut Buffer, area: Rect, app: &mut App) {
    let (position, duration) = (app.live_position(), app.duration);
    let (left, right) = (clock(position), clock(duration));
    text(buf, area.x, area.y, 8, &format!("{left:>7}"), Style::new().fg(SOFT));
    text(buf, area.right() - 7, area.y, 7, &right, Style::new().fg(FAINT));
    let bar = Rect::new(area.x + 8, area.y, area.width.saturating_sub(16), 1);
    let fraction = if duration > 0.0 { position / duration } else { 0.0 };
    slider(buf, bar, fraction, app.accent, if app.playing { app.motion.time() } else { 0.0 });
    app.hits.push((bar, Hit::Progress));
}

fn slider(buf: &mut Buffer, area: Rect, fraction: f64, accent: Rgb, time: f32) {
    let exact = fraction.clamp(0.0, 1.0) * area.width.saturating_sub(1) as f64;
    let head = exact as u16;
    for i in 0..area.width {
        let (symbol, color) = match i {
            _ if i == head => ("●", accent),
            // Fades in towards the current position.
            _ if i < head => {
                let color = mix(mix(accent, BASE, 0.55), accent, i as f32 / head.max(1) as f32);
                // A glint runs up to the current position every few seconds.
                let d = (i as f32 - (time * 45.0) % (area.width as f32 + 120.0)) / 3.5;
                let glint = if time > 0.0 { (-d * d).exp() } else { 0.0 };
                ("━", mix(color, (255, 255, 255), glint * 0.8))
            }
            // The next cell brightens as the position nears it, so even long songs visibly move.
            _ if i == head + 1 => ("─", mix((58, 58, 68), accent, exact.fract() as f32)),
            _ => ("─", (58, 58, 68)),
        };
        text(buf, area.x + i, area.y, 1, symbol, Style::new().fg(rgb(color)));
    }
}

fn controls(buf: &mut Buffer, center: u16, y: u16, app: &mut App) {
    let accent = rgb(app.accent);
    let on = |b: bool| if b { Style::new().fg(accent) } else { Style::new().fg(FAINT) };
    let play = if app.playing { "‖" } else { "▶" };
    text(buf, center.saturating_sub(12), y, 1, "⇄", on(app.shuffle));
    text(buf, center.saturating_sub(6), y, 2, "◂◂", Style::new().fg(TEXT));
    text(buf, center, y, 1, play, Style::new().fg(accent).bold());
    text(buf, center + 5, y, 2, "▸▸", Style::new().fg(TEXT));
    text(buf, center + 11, y, 3, if app.repeat == Repeat::One { "↻1" } else { "↻" }, on(app.repeat != Repeat::Off));
    app.hits.push((Rect::new(center.saturating_sub(7), y, 4, 1), Hit::Previous));
    app.hits.push((Rect::new(center.saturating_sub(2), y, 5, 1), Hit::Toggle));
    app.hits.push((Rect::new(center + 4, y, 4, 1), Hit::Next));
}

fn volume(buf: &mut Buffer, right: u16, y: u16, app: &mut App) {
    let area = Rect::new(right.saturating_sub(10), y, 10, 1);
    text(buf, area.x.saturating_sub(4), y, 3, "vol", Style::new().fg(FAINT));
    let filled = (app.volume * 10.0).round() as u16;
    for i in 0..10 {
        let color = if i < filled { SOFT } else { Color::Rgb(58, 58, 68) };
        text(buf, area.x + i, y, 1, if i < filled { "━" } else { "─" }, Style::new().fg(color));
    }
    app.hits.push((area, Hit::Volume));
}

fn player_bar(buf: &mut Buffer, area: Rect, app: &mut App, covered: bool) {
    fill(buf, area, PANEL);
    let Some((title, artist, art)) = playing_now(app) else {
        text(buf, area.x + 3, area.y + 2, area.width - 6, "Nothing playing", Style::new().fg(SOFT));
        text(buf, area.x + 3, area.y + 3, area.width - 6, "Pick a track and press Enter", Style::new().fg(FAINT));
        return;
    };
    let height = 4;
    // As wide as needed to look square at this height.
    let width = (6..=12).min_by_key(|w| app.gallery.square(*w).abs_diff(height)).unwrap_or(8);
    let box_area = Rect::new(area.x + 2, area.y + 1, width, height);
    if let Some(accent) = cover(buf, app, art.as_ref(), box_area, area, covered) {
        app.accent_target = accent;
    }
    app.hits.push((Rect::new(area.x, area.y, area.width / 3, area.height), Hit::NowPlaying));
    let x = box_area.right() + 2;
    let third = area.width / 3;
    let left = (area.x + third).saturating_sub(x);
    let liked = app.shown().is_some_and(|t| app.liked.contains(&t.id));
    let (age, time) = (app.motion.track_age(&title), app.motion.time());
    roll(buf, &app.motion, x, area.y + 1, left, &motion::decode(&title, age, time), Style::new().fg(TEXT).bold(), age);
    roll(buf, &app.motion, x, area.y + 2, left, &artist, Style::new().fg(SOFT), age);
    let spinner = format!("{} starting", motion::spinner(time));
    let status = if app.starting {
        spinner.as_str()
    } else if app.clipped {
        "30s preview"
    } else if app.track().is_none() {
        "Playing in Tidal"
    } else if liked {
        "♥"
    } else {
        ""
    };
    text(buf, x, area.y + 3, left, status, Style::new().fg(rgb(app.accent)));
    let after = if status.is_empty() { 0 } else { status.width() as u16 + 2 };
    let format = app.shown().map(|t| app.format_of(t).map_or(t.quality().into(), |f| f.quality())).filter(|f| !f.is_empty()).unwrap_or("v now playing".into());
    text(buf, x + after, area.y + 3, left.saturating_sub(after), &format, Style::new().fg(FAINT));

    let middle = Rect::new(area.x + third + 1, area.y + 3, area.width.saturating_sub(third + 21), 1);
    controls(buf, middle.x + middle.width / 2, area.y + 1, app);
    progress(buf, middle, app);
    volume(buf, area.right() - 2, area.y + 3, app);
}

fn now_playing(buf: &mut Buffer, area: Rect, app: &mut App, covered: bool) {
    let playing = playing_now(app);
    let opened = app.motion.now_playing_age(true);
    let Some((title, artist, art)) = playing else {
        text(buf, area.x + 4, area.y + 2, area.width - 8, "Nothing playing", Style::new().fg(TEXT).bold());
        text(buf, area.x + 4, area.y + 4, area.width - 8, "esc to go back", Style::new().fg(SOFT));
        return;
    };
    let wave_height = (area.height / 5).clamp(3, 9);
    let top = area.y + 2;
    let room = area.height.saturating_sub(wave_height + 7);
    // The largest square that leaves space for the text beside it.
    let widest = |max: u16, room: u16| (8..=max.max(8)).rev().find(|w| app.gallery.square(*w) <= room).unwrap_or(8);
    let beside = widest(area.width * 45 / 100, room);
    // In a tall window the cover goes on top, with the text below it.
    let below = widest(area.width.saturating_sub(8), room * 11 / 20);
    let tall = below > beside && room >= 40;
    let art_width = if tall { below } else { beside };
    let art_area = Rect::new(area.x + 4, top, art_width, app.gallery.square(art_width));
    motion::aurora(buf, area, art_area, app.motion.tint(), app.accent, app.motion.time(), app.motion.pulse);
    // Pixel images can't fade in, so the cover appears once the glow has reached it.
    let hidden = covered || (app.gallery.has_pixels() && opened < 0.4);
    if let Some(accent) = cover(buf, app, art.as_ref(), art_area, area, hidden) {
        app.accent_target = accent;
    }
    app.hits.push((art_area, Hit::NowPlaying));

    let accent = rgb(app.accent);
    let (x, top) = if tall { (area.x + 4, art_area.bottom() + 2) } else { (art_area.right() + 4, top) };
    let w = area.right().saturating_sub(x + 3);
    let mut y = top;
    let (age, time) = (app.motion.track_age(&title), app.motion.time());
    let label = if app.starting { "STARTING" } else if app.clipped { "30S PREVIEW" } else { "NOW PLAYING" };
    text(buf, x, y, w, label, Style::new().fg(accent).bold());
    y += 2;
    app.motion.shine(buf, Rect::new(x, top, label.len() as u16, 1), app.accent);
    for line in wrap(&title, w as usize, 2) {
        text(buf, x, y, w, &motion::decode(&line, age, time), Style::new().fg(TEXT).bold());
        y += 1;
    }
    roll(buf, &app.motion, x, y, w, &motion::decode(&artist, age - 0.15, time), Style::new().fg(Color::Rgb(205, 205, 215)), age);
    if let Some(t) = app.shown() {
        y += 1;
        roll(buf, &app.motion, x, y, w, t.album.as_ref().map_or("", |a| a.name.as_str()), Style::new().fg(SOFT), age);
        let mut tags = vec![];
        tags.extend(app.liked.contains(&t.id).then_some("♥ In your tracks"));
        tags.extend(t.artists.first().is_some_and(|a| app.followed.contains(&a.id)).then_some("♥ In your artists"));
        let format = app.format_of(t).map(|f| f.full());
        tags.extend(format.as_deref().or(Some(t.quality()).filter(|q| !q.is_empty())));
        tags.extend(t.explicit.then_some("Explicit"));
        y += 1;
        text(buf, x, y, w, &tags.join("  ·  "), Style::new().fg(accent));
    }
    y += 2;
    let end = area.bottom().saturating_sub(wave_height + 5);
    if y + 1 < end {
        let mut tab = x;
        for (name, panel) in [("UP NEXT", Panel::Next), ("LYRICS", Panel::Lyrics), ("CREDITS", Panel::Credits)] {
            let style = if app.panel == panel { Style::new().fg(accent).bold() } else { Style::new().fg(FAINT).bold() };
            let width = name.len() as u16;
            if tab + width <= area.right() {
                text(buf, tab, y, width, name, style);
                app.hits.push((Rect::new(tab, y, width, 1), Hit::Panel(panel)));
            }
            tab += width + 3;
        }
        let place = Rect::new(x, y + 1, w, end - y - 1);
        match app.panel {
            Panel::Next => up_next(buf, place, app, age),
            Panel::Lyrics => lyrics(buf, Rect { y: place.y + 1, height: place.height.saturating_sub(1), ..place }, app),
            Panel::Credits => credits(buf, Rect { y: place.y + 1, height: place.height.saturating_sub(1), ..place }, app),
        }
    }

    let wave = Rect::new(area.x + 4, area.bottom() - wave_height - 4, area.width - 8, wave_height);
    visualiser(buf, wave, app);
    progress(buf, Rect::new(area.x + 4, area.bottom() - 3, area.width - 8, 1), app);
    controls(buf, area.x + area.width / 2, area.bottom() - 2, app);
    volume(buf, area.right() - 4, area.bottom() - 2, app);
    text(buf, area.x + 4, area.bottom() - 2, (area.width / 2).saturating_sub(17), if area.width >= 130 { "esc back  tab lyrics & credits  z visuals  c style" } else { "esc back  tab lyrics" }, Style::new().fg(FAINT));
    // Faint text is made for a black background; this one is brighter.
    for cell in buf.content.iter_mut().filter(|c| c.fg == FAINT) {
        cell.fg = Color::Rgb(160, 160, 174);
    }
    motion::bloom(buf, area, (art_area.x + art_area.width / 2, art_area.y + art_area.height / 2), opened);
}

fn up_next(buf: &mut Buffer, area: Rect, app: &mut App, age: f32) {
    let upcoming: Vec<Track> = app.current.map(|c| app.queue.iter().skip(c + 1).cloned().collect()).unwrap_or_default();
    if upcoming.is_empty() {
        return text(buf, area.x, area.y, area.width, if app.track().is_some() { "Nothing else in the queue" } else { "Tidal picks what comes next" }, Style::new().fg(FAINT));
    }
    let most = upcoming.len().saturating_sub(area.height as usize) as i32;
    app.panel_scroll.0 = app.panel_scroll.0.clamp(0, most);
    for (i, t) in upcoming.iter().skip(app.panel_scroll.0 as usize).take(area.height as usize).enumerate() {
        let y = area.y + i as u16;
        // Later tracks fade away.
        let settled = motion::cascade(age - 0.25, i as u16 * 4);
        let color = rgb(mix((60, 60, 70), mix((225, 225, 235), (120, 120, 135), i as f32 / 8.0), settled));
        let time = clock(t.secs);
        let name = format!("{}  ·  {}", t.title, t.artist_line());
        roll(buf, &app.motion, area.x, y, area.width.saturating_sub(8), &name, Style::new().fg(color), age);
        text(buf, area.x + area.width.saturating_sub(time.width() as u16), y, 8, &time, Style::new().fg(FAINT));
    }
}

/// Waiting or failure text for a panel.
fn panel_note(buf: &mut Buffer, area: Rect, app: &App, failed: Option<&str>) {
    let note = failed.map_or_else(|| format!("{} looking it up", motion::spinner(app.motion.time())), String::from);
    for (i, line) in wrap(&note, area.width as usize, area.height as usize).iter().enumerate() {
        text(buf, area.x, area.y + i as u16, area.width, line, Style::new().fg(SOFT));
    }
}

fn lyrics(buf: &mut Buffer, area: Rect, app: &mut App) {
    if area.height == 0 {
        return;
    }
    let found = match &app.lyrics.answer {
        None => return panel_note(buf, area, app, None),
        Some(Err(e)) => return panel_note(buf, area, app, Some(e)),
        Some(Ok(None)) => return panel_note(buf, area, app, Some("No lyrics found for this song")),
        Some(Ok(Some(l))) => l,
    };
    let (synced, active) = (found.synced(), found.at(app.live_position()));
    // Long lines take several rows; remember which line each row belongs to.
    let mut rows: Vec<(usize, Option<f64>, String)> = Vec::new();
    for (i, (time, line)) in found.lines.iter().enumerate() {
        let line = if synced && line.is_empty() { "♪" } else { line };
        rows.extend(wrap(line, area.width as usize, 4).into_iter().map(|l| (i, *time, l)));
    }
    rows.push((usize::MAX, None, String::new()));
    rows.push((usize::MAX, None, format!("Lyrics from {}", found.source)));
    let most = rows.len() as i32 - area.height as i32;
    // After scrolling by hand, synced lyrics return to the song by themselves.
    if synced && app.motion.age(app.panel_scroll.1) > 5.0 {
        app.panel_scroll.0 = 0;
    }
    let first = active.and_then(|a| rows.iter().position(|r| r.0 == a)).unwrap_or(0) as i32;
    let base = if synced { first - area.height as i32 / 3 } else { 0 };
    let target = (base + app.panel_scroll.0).clamp(0, most.max(0));
    app.panel_scroll.0 = target - base.clamp(0, most.max(0));
    let offset = app.motion.lyric_to(target as f32).max(0) as usize;
    let mut hits = Vec::new();
    for (n, (line, time, words)) in rows.iter().skip(offset).take(area.height as usize).enumerate() {
        let y = area.y + n as u16;
        let style = if *line == usize::MAX {
            Style::new().fg(FAINT)
        } else if !synced {
            Style::new().fg(Color::Rgb(205, 205, 215))
        } else if Some(*line) == active {
            Style::new().fg(rgb(mix(app.accent, (255, 255, 255), 0.45 + 0.4 * app.motion.pulse))).bold()
        } else {
            // Lines fade with their distance from the one being sung.
            let away = line.abs_diff(active.unwrap_or(0)) as f32;
            Style::new().fg(rgb(mix((190, 190, 202), (105, 105, 120), away / 7.0)))
        };
        text(buf, area.x, y, area.width, words, style);
        if let Some(t) = time {
            hits.push((Rect::new(area.x, y, area.width, 1), Hit::SeekTo(*t)));
        }
    }
    app.hits.extend(hits);
}

fn credits(buf: &mut Buffer, area: Rect, app: &mut App) {
    if area.height == 0 {
        return;
    }
    let found = match &app.credits.answer {
        None => return panel_note(buf, area, app, None),
        Some(Err(e)) => return panel_note(buf, area, app, Some(e)),
        Some(Ok(c)) => c,
    };
    let role_width = (area.width * 2 / 5).clamp(8, 24);
    let names_width = area.width.saturating_sub(role_width + 1);
    let mut rows: Vec<(String, String)> = Vec::new();
    let mut push = |list: &[crate::extras::Credit]| {
        for (role, names) in list {
            let roles = wrap(role, role_width as usize - 1, 3);
            let names = wrap(&names.join(", "), names_width as usize, 6);
            for i in 0..roles.len().max(names.len()) {
                rows.push((roles.get(i).cloned().unwrap_or_default(), names.get(i).cloned().unwrap_or_default()));
            }
        }
    };
    push(&found.people);
    if found.people.is_empty() {
        let note = if found.incomplete { "The credits service is busy. Press i twice to try again." } else { "None listed for this recording" };
        push(&[("Credits".into(), vec![note.into()])]);
    }
    push(&[(String::new(), vec![String::new()])]);
    push(&found.about);
    if !found.people.is_empty() {
        push(&[("Credits from".into(), vec![found.source.into()])]);
    }
    let most = (rows.len() as i32 - area.height as i32).max(0);
    app.panel_scroll.0 = app.panel_scroll.0.clamp(0, most);
    for (n, (role, names)) in rows.iter().skip(app.panel_scroll.0 as usize).take(area.height as usize).enumerate() {
        let y = area.y + n as u16;
        text(buf, area.x, y, role_width, role, Style::new().fg(SOFT));
        text(buf, area.x + role_width + 1, y, names_width, names, Style::new().fg(TEXT));
    }
    if app.panel_scroll.0 < most {
        text(buf, area.right().saturating_sub(1), area.bottom() - 1, 1, "↓", Style::new().fg(rgb(app.accent)));
    }
}

fn visualiser(buf: &mut Buffer, area: Rect, app: &mut App) {
    let count = (area.width / 3) as usize;
    let samples = app.update_spectrum(count);
    let far = hue_shift(app.accent, 0.14);
    // Colour drifts from the accent to a neighbouring hue across the width.
    let hue = |x: u16| mix(app.accent, far, x as f32 / area.width.max(1) as f32);
    let mut put = |x: u16, row: u16, symbol: &str, color: Rgb| {
        text(buf, area.x + x, area.y + row, 1, symbol, Style::new().fg(rgb(color)));
    };
    match app.wave {
        Wave::Bars => {
            for (i, (level, peak)) in app.spectrum.bars.iter().zip(&app.spectrum.peaks).enumerate() {
                let eighths = (level * area.height as f32 * 8.0) as u16;
                let cap = (peak * area.height as f32) as u16;
                for row in 0..area.height {
                    let step = eighths.saturating_sub(row * 8).min(8);
                    for x in [i as u16 * 3, i as u16 * 3 + 1] {
                        let color = mix(mix(hue(x), BASE, 0.6), hue(x), (row as f32 + 1.0) / area.height as f32);
                        let y = area.height - 1 - row;
                        match step {
                            0 if row == cap && *peak > 0.04 => put(x, y, "▁", mix(hue(x), (255, 255, 255), 0.6)),
                            // A faint baseline keeps the shape visible in silence.
                            0 if row == 0 => put(x, y, "▁", mix(hue(x), BASE, 0.8)),
                            0 => {}
                            _ => put(x, y, ["▁", "▂", "▃", "▄", "▅", "▆", "▇", "█"][step as usize - 1], color),
                        }
                    }
                }
            }
        }
        Wave::Mirror => {
            // Low notes in the middle, spreading outwards; every bar grows both up and down.
            let middle = area.width / 2;
            let half = area.height as f32 / 2.0;
            for x in 0..area.width {
                let away = x.abs_diff(middle) as usize * app.spectrum.bars.len() / (middle.max(1) as usize + 1);
                let level = app.spectrum.bars.get(away).copied().unwrap_or(0.0) * half;
                for row in 0..area.height {
                    // Each half of a cell is its own pixel.
                    let lit = |offset: f32| (row as f32 + offset - half).abs() <= level.max(0.25);
                    let symbol = match (lit(0.25), lit(0.75)) {
                        (true, true) => "█",
                        (true, false) => "▀",
                        (false, true) => "▄",
                        _ => continue,
                    };
                    let edge = (row as f32 + 0.5 - half).abs() / half.max(1.0);
                    put(x, row, symbol, mix(mix(hue(x), (255, 255, 255), 0.35), mix(hue(x), BASE, 0.45), edge * 1.3));
                }
            }
        }
        Wave::Scope => {
            // The sound wave itself, in braille dots: 2 across and 4 down per cell.
            let (columns, dots) = (area.width as usize * 2, area.height as usize * 4);
            let loudest = samples.iter().fold(0.05f32, |a, s| a.max(s.abs()));
            let mut cells = vec![0u32; area.width as usize * area.height as usize];
            let mut previous: Option<usize> = None;
            for column in 0..columns {
                let sample = samples.get(column * samples.len() / columns).copied().unwrap_or(0.0) / loudest;
                // Taper the ends so the line rests at both edges.
                let taper = (std::f32::consts::PI * column as f32 / columns as f32).sin();
                let y = (((1.0 - sample * taper * 0.95) / 2.0) * (dots - 1) as f32).round() as usize;
                let from = previous.unwrap_or(y);
                for dot in from.min(y)..=from.max(y) {
                    const BITS: [[u32; 4]; 2] = [[0x01, 0x02, 0x04, 0x40], [0x08, 0x10, 0x20, 0x80]];
                    cells[dot / 4 * area.width as usize + column / 2] |= BITS[column % 2][dot % 4];
                }
                previous = Some(y);
            }
            for (i, bits) in cells.iter().enumerate().filter(|c| *c.1 != 0) {
                let (x, row) = ((i % area.width as usize) as u16, (i / area.width as usize) as u16);
                let symbol = char::from_u32(0x2800 + bits).unwrap_or(' ').to_string();
                put(x, row, &symbol, mix(hue(x), (255, 255, 255), 0.25));
            }
        }
    }
}

/// Breaks text into at most `max` lines at spaces; the last one is shortened if needed.
fn wrap(s: &str, width: usize, max: usize) -> Vec<String> {
    let mut lines: Vec<String> = vec![String::new()];
    for word in s.split_whitespace() {
        let last = lines.last_mut().expect("never empty");
        if last.is_empty() {
            last.push_str(word);
        } else if last.width() + 1 + word.width() <= width || lines.len() == max {
            let last = lines.last_mut().expect("never empty");
            last.push(' ');
            last.push_str(word);
        } else {
            lines.push(word.into());
        }
    }
    lines.iter().map(|l| fit(l, width)).collect()
}

fn toast(buf: &mut Buffer, area: Rect, app: &App) {
    let Some((message, problem, since)) = &app.toast else { return };
    let message = fit(message, area.width as usize - 8);
    let width = message.width() as u16 + 4;
    // Slides in from the right edge.
    let shown = (ease(app.motion.age(*since) / 0.25) * (width + 2) as f32) as u16;
    let place = Rect::new(area.right() - shown, area.y + 1, shown.min(width), 1);
    let background = if *problem { (150, 40, 50) } else { app.accent };
    let color = if *problem { Color::White } else { Color::Rgb(10, 10, 14) };
    fill(buf, place, background);
    text(buf, place.x + 2, place.y, place.width.saturating_sub(3), &message, Style::new().fg(color).bold());
}

fn dialog(f: &mut Frame, area: Rect, title: &str, accent: Rgb, width: u16, age: f32, lines: Vec<Line>) -> Rect {
    let full = lines.len() as u16 + 4;
    // Unfolds from its middle.
    let height = ((full as f32 * ease(age / 0.18)) as u16).clamp(3, full).min(area.height);
    let width = width.min(area.width);
    let place = Rect::new(area.x + (area.width - width) / 2, area.y + (area.height - height) / 2, width, height);
    Clear.render(place, f.buffer_mut());
    let block = Block::bordered()
        .border_type(BorderType::Rounded)
        .border_style(Style::new().fg(rgb(accent)))
        .title(Line::from(format!(" {title} ")).style(Style::new().fg(TEXT).add_modifier(Modifier::BOLD)))
        .style(Style::new().bg(rgb(PANEL)));
    let inner = block.inner(place).inner(Margin::new(2, 1));
    f.render_widget(block, place);
    f.render_widget(Paragraph::new(lines), inner);
    inner
}

fn popup(f: &mut Frame, area: Rect, app: &mut App) {
    let age = app.motion.popup_age(app.popup.is_some());
    let accent = Style::new().fg(rgb(app.accent));
    match &app.popup {
        None => {}
        Some(Popup::Help) => {
            const KEYS: [[(&str, &str); 2]; 18] = [
                [("ctrl+k  :", "do or find anything"), ("z", "full-screen visuals")],
                [(":s 2:34", "jump to a time"), ("R", "radio from a song")],
                [("enter", "play or open"), ("space", "play / pause")],
                [("esc", "go back"), ("n  b", "next / previous")],
                [("/", "search"), (",  .", "skip 10 seconds")],
                [("1-7 tab", "switch screen"), ("-  +", "volume")],
                [("arrows", "move around"), ("s", "shuffle")],
                [("g  G", "top / bottom"), ("r", "repeat")],
                [("pgdn/pgup", "next / last section"), ("f", "like song or artist")],
                [("v  F2", "now playing"), ("tab", "its next panel")],
                [("l", "its lyrics"), ("i", "its credits")],
                [("a", "add to queue"), ("p", "add to playlist")],
                [("e", "play next"), ("x", "remove from list")],
                [("A", "go to artist"), ("J  K", "reorder queue")],
                [("L", "go to album"), ("F5", "refresh")],
                [("c", "visuals style"), ("wheel", "scroll / volume")],
                [("o", "open Tidal's window"), ("?", "this help")],
                [("q", "quit"), ("F", "like song's artist")],
            ];
            let cell = |(key, what): (&str, &str)| {
                [Span::styled(pad(key, 10), accent), Span::styled(pad(what, 20), Style::new().fg(SOFT))]
            };
            let lines = KEYS.iter().map(|[a, b]| Line::from([cell(*a), cell(*b)].concat())).collect();
            dialog(f, area, "Keys", app.accent, 66, age, lines);
        }
        Some(Popup::Palette { query, selected }) => {
            const SHOWN: usize = 12;
            let width = 72.min(area.width);
            let found = palette::find(app, query);
            let from = selected.saturating_sub(SHOWN - 1);
            let mut lines = vec![
                Line::from(vec![
                    Span::styled("› ", accent.bold()),
                    Span::styled(visual(query).into_owned(), Style::new().fg(TEXT).bold()),
                    Span::styled("▏", accent),
                    Span::styled(if query.is_empty() { "Type a command, a song or anything to search" } else { "" }, Style::new().fg(FAINT)),
                ]),
                Line::default(),
            ];
            let label = width as usize - 6 - 3 - 10;
            let chosen = app.motion.choice_age(query, *selected);
            for (i, e) in found.iter().enumerate().skip(from).take(SHOWN) {
                let here = i == *selected;
                let back = if here { Style::new().bg(rgb(mix(PANEL, app.accent, 0.22))) } else { Style::new() };
                let name = if here { Style::new().fg(TEXT).bold() } else { Style::new().fg(Color::Rgb(205, 205, 215)) };
                lines.push(
                    Line::from(vec![
                        Span::styled(pad(e.icon, 3), accent),
                        Span::styled(pad(&visual(&if here { app.motion.roll(&e.label, label, chosen) } else { fit(&e.label, label) }), label), name),
                        Span::styled(format!("{:>10}", e.hint), Style::new().fg(FAINT)),
                    ])
                    .style(back),
                );
            }
            let count = lines.len() - 2;
            // A steady size while typing.
            lines.resize(SHOWN + 2, Line::default());
            let inner = dialog(f, area, "Go", app.accent, width, age, lines);
            for i in 0..count as u16 {
                if i + 2 < inner.height {
                    app.hits.push((Rect::new(inner.x, inner.y + 2 + i, inner.width, 1), Hit::Choice(from + i as usize)));
                }
            }
        }
        Some(Popup::AddTo { track, playlists, selected }) => {
            let count = playlists.as_ref().map_or(0, Vec::len);
            let names = std::iter::once("+ New playlist").chain(playlists.iter().flatten().map(|p| p.title.as_str()));
            let window = 10;
            let from = selected.saturating_sub(window - 1);
            let mut lines: Vec<Line> = names
                .enumerate()
                .skip(from)
                .take(window)
                .map(|(i, name)| {
                    let here = i == *selected;
                    let style = if here { accent.bold() } else { Style::new().fg(TEXT) };
                    Line::styled(format!("{} {}", if here { "▸" } else { " " }, visual(&fit(name, 42))), style)
                })
                .collect();
            if playlists.is_none() {
                lines.push(Line::styled("  Loading…", Style::new().fg(FAINT)));
            } else if count == 0 {
                lines.push(Line::styled("  You have no playlists yet", Style::new().fg(FAINT)));
            }
            dialog(f, area, &format!("Add \"{}\" to", visual(&fit(&track.title, 30))), app.accent, 52, age, lines);
        }
        Some(Popup::NewPlaylist { name, .. }) => {
            let line = Line::from(vec![Span::styled(visual(name).into_owned(), Style::new().fg(TEXT).bold()), Span::styled("▏", accent)]);
            let hint = Line::styled("enter to create   esc to cancel", Style::new().fg(FAINT));
            dialog(f, area, "Name your playlist", app.accent, 52, age, vec![line, Line::default(), hint]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortens_by_display_width() {
        assert_eq!(fit("hello", 5), "hello");
        assert_eq!(fit("hello!", 5), "hell…");
        assert_eq!(fit("日本語", 5), "日本…");
        assert_eq!(pad("日本", 6), "日本  ");
        assert_eq!(fit("abc", 0), "");
    }

    #[test]
    fn right_to_left_text_is_reordered_for_display() {
        assert_eq!(visual("plain (text)"), "plain (text)");
        assert_eq!(visual("שלום"), "םולש");
        assert_eq!(visual("גולי · 2010"), "2010 · ילוג");
        assert_eq!(visual("שיר (חי)"), "(יח) ריש");
        assert_eq!(visual("Song שלום"), "Song םולש");
    }

    /// How long frames take to compute. Run in release mode with --ignored --nocapture.
    #[tokio::test]
    #[ignore]
    async fn frame_cost() {
        use crate::{api::Api, app::Backend, art::Gallery, auth::Auth, model::Ref, pages::Section, remote, stage::Scene};
        use ratatui::{Terminal, backend::TestBackend};
        let http = reqwest::Client::new();
        let api = Api { auth: std::sync::Arc::new(Auth::logged_out(http.clone())), http: http.clone() };
        let (tx, _m) = tokio::sync::mpsc::unbounded_channel();
        let (art, _a) = tokio::sync::mpsc::unbounded_channel();
        let (commands, _c) = std::sync::mpsc::channel::<remote::Command>();
        let gallery = Gallery::new(http, ratatui_image::picker::Picker::halfblocks(), art);
        let mut app = App::new(api, tx, gallery, Backend::App(commands), "US".into(), false);
        app.go(Route::Queue);
        let track = |n: u64| Track {
            id: n.to_string(), title: format!("A song with a normal title {n}"), artists: vec![Ref { id: "1".into(), name: "Some Artist".into() }],
            album: Some(Ref { id: "2".into(), name: "An album name".into() }), cover: None, secs: 200.0, explicit: true, hires: true, lossless: true,
            number: Some((1, n)), popularity: 0.5, entry: None,
        };
        app.queue = (0..2000).map(track).collect();
        app.current = Some(3);
        app.playing = true;
        app.views[0].page.sections = vec![Section { title: String::new(), items: (0..2000).map(|n| Item::Track(track(n))).collect() }];
        app.motion.skip_splash();
        app.test_sound = Some((0..2048).map(|i| (i as f32 * 0.05).sin()).collect());
        let mut terminal = Terminal::new(TestBackend::new(200, 50)).unwrap();
        let mut measure = |app: &mut App, name: &str| {
            let begin = std::time::Instant::now();
            for _ in 0..200 {
                terminal.draw(|f| draw(f, app)).unwrap();
            }
            println!("{name:<12} {:>6.2} ms a frame", begin.elapsed().as_secs_f64() * 5.0);
        };
        measure(&mut app, "2000 songs");
        app.now_playing = true;
        measure(&mut app, "now playing");
        let begin = std::time::Instant::now();
        (0..200).for_each(|_| drop(app.update_spectrum(64)));
        println!("  of which sound {:.2} ms", begin.elapsed().as_secs_f64() * 5.0);
        for scene in Scene::ALL {
            app.stage.show(scene);
            measure(&mut app, scene.name());
        }
    }

    #[test]
    fn wraps_at_words() {
        assert_eq!(wrap("one two three four", 8, 2), ["one two", "three f…"]);
        assert_eq!(wrap("", 8, 2), [""]);
    }

    /// Writes real screens as HTML for a visual check. Needs a login; plays nothing.
    /// SCREENS_DIR=... cargo test screens -- --ignored
    #[tokio::test(flavor = "multi_thread")]
    #[ignore]
    async fn screens() {
        use crate::{api::Api, app::{Backend, Msg}, art::Gallery, auth::Auth, remote};
        use crossterm::event::{Event, KeyCode, KeyEvent, KeyModifiers};
        use ratatui::{Terminal, backend::TestBackend};
        use std::time::Duration;

        let dir = std::env::var("SCREENS_DIR").unwrap();
        let http = reqwest::Client::new();
        let api = Api { auth: std::sync::Arc::new(Auth::load(http.clone())), http: http.clone() };
        let country = api.country().await.unwrap();
        let (tx, mut messages) = tokio::sync::mpsc::unbounded_channel::<Msg>();
        let (art_tx, mut art) = tokio::sync::mpsc::unbounded_channel();
        let gallery = Gallery::new(http, ratatui_image::picker::Picker::halfblocks(), art_tx);
        // A backend whose commands go nowhere, so nothing is heard.
        let (commands, _silent) = std::sync::mpsc::channel::<remote::Command>();
        let mut app = App::new(api, tx, gallery, Backend::App(commands), country, false);
        app.go(Route::Home);

        // (name, width, height, keys to press first, milliseconds to wait before the picture)
        let steps: [(&str, u16, u16, &str, u64); 33] = [
            ("splash", 140, 42, "", 650),
            ("loading", 140, 42, "", 1000),
            ("home", 140, 42, "", 4000),
            ("cascade", 140, 42, "1", 0),
            ("search", 140, 42, "/daft punk", 4000),
            ("album", 140, 42, "\n8\n", 4000),
            ("artist", 140, 42, "A", 4000),
            ("opening", 140, 42, "v", 280),
            ("bars", 140, 42, "", 3000),
            ("mirror", 140, 42, "c", 1200),
            ("scope", 140, 42, "c", 1200),
            ("lyrics", 140, 42, "l", 5000),
            ("credits", 140, 42, "i", 6000),
            ("ring", 140, 42, "z", 5000),
            ("nebula", 140, 42, "c", 1500),
            ("warp", 140, 42, "c", 1500),
            ("ridges", 140, 42, "c", 2500),
            ("ringsmall", 80, 24, "c", 1500),
            ("palette", 140, 42, "z:", 600),
            ("typed", 140, 42, "sleep", 600),
            ("seek", 140, 42, "\u{1b}:s 2:34", 600),
            ("small", 80, 24, "\u{1b}lc", 2000),
            ("tall", 110, 92, "l", 5000),
            ("releases", 140, 42, "vAn", 5000),
            ("queue", 140, 42, "7", 1500),
            ("help", 100, 30, "?", 700),
            ("albums", 140, 42, "?4", 4000),
            ("tracks", 200, 50, "3", 3000),
            ("tiny", 70, 18, "", 500),
            ("wide", 210, 55, "1>>", 4500),
            ("widesearch", 210, 55, "/pink floyd", 4500),
            ("hero", 210, 55, "\u{1b}4\n", 4500),
            ("playlist", 140, 42, "1\n", 4000),
        ];
        for (name, w, h, keys, wait) in steps {
            let mut terminal = Terminal::new(TestBackend::new(w, h)).unwrap();
            let mut settle = async |app: &mut App, terminal: &mut Terminal<TestBackend>, ms: u64, until_loaded: bool| {
                let begin = std::time::Instant::now();
                let (mut frames, mut changed, mut last) = (0, 0, terminal.backend().buffer().clone());
                while begin.elapsed() < Duration::from_millis(ms) {
                    while let Ok(m) = messages.try_recv() { app.on_msg(m); }
                    while let Ok(a) = art.try_recv() { app.on_art(a); }
                    app.tick();
                    let t = app.motion.time();
                    if app.now_playing && let Some(track) = app.track().cloned() {
                        // Two beats a second over a chord.
                        let kick = (1.0 - (t * 2.0).fract()).powi(3);
                        app.test_sound = Some((0..2048).map(|i| {
                            let s = i as f32 / 48000.0 * std::f32::consts::TAU;
                            let chord: f32 = [220.0, 277.0, 330.0, 880.0, 1760.0, 3500.0, 7000.0].iter().enumerate()
                                .map(|(k, f)| (s * f).sin() * (0.35 + 0.3 * (t * (k + 1) as f32).sin()) / (k + 1) as f32).sum();
                            (s * 62.0).sin() * kick * 1.6 + chord
                        }).collect());
                        app.on_remote(remote::Event::Now(Some(remote::Snapshot {
                            title: track.title, playing: true, position: track.secs * 0.4, duration: track.secs, ..Default::default()
                        })));
                    }
                    terminal.draw(|f| draw(f, app)).unwrap();
                    let now = terminal.backend().buffer().clone();
                    changed += last.diff(&now).len();
                    (frames, last) = (frames + 1, now);
                    if until_loaded && !app.view().loading && app.view().page.len() > 0 { break; }
                    tokio::time::sleep(Duration::from_millis(33)).await;
                }
                (frames, changed / frames.max(1) as usize)
            };
            for c in keys.chars() {
                match c {
                    // '8' stands for "open the album of the selected track".
                    '>' => {
                        settle(&mut app, &mut terminal, 1500, false).await;
                        app.on_input(Event::Key(KeyEvent::new(KeyCode::Right, KeyModifiers::NONE)));
                    }
                    'n' => app.on_input(Event::Key(KeyEvent::new(KeyCode::PageDown, KeyModifiers::NONE))),
                    '8' => app.on_input(Event::Key(KeyEvent::new(KeyCode::Char('L'), KeyModifiers::NONE))),
                    '\n' => {
                        settle(&mut app, &mut terminal, 3000, false).await;
                        app.on_input(Event::Key(KeyEvent::new(KeyCode::Enter, KeyModifiers::NONE)));
                    }
                    '\u{1b}' => app.on_input(Event::Key(KeyEvent::new(KeyCode::Esc, KeyModifiers::NONE))),
                    c => app.on_input(Event::Key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE))),
                }
            }
            let (frames, changed) = if name == "cascade" {
                settle(&mut app, &mut terminal, 6000, true).await;
                settle(&mut app, &mut terminal, 260, false).await
            } else {
                settle(&mut app, &mut terminal, wait, false).await
            };
            println!("{name:<9} {frames:>4} frames, {changed:>5} of {} cells redrawn each", w * h);
            let buf = terminal.backend().buffer();
            let css = |c: Color, default: &str| if let Color::Rgb(r, g, b) = c { format!("rgb({r},{g},{b})") } else { default.into() };
            let mut html = String::from("<meta charset=utf-8><style>body{margin:0;background:#000}i{position:absolute;width:10px;height:20px;font:16.6px/20px 'Cascadia Mono',Consolas,monospace;font-style:normal;white-space:pre}</style>");
            for y in 0..h {
                for x in 0..w {
                    let c = &buf[(x, y)];
                    let weight = if c.modifier.contains(Modifier::BOLD) { ";font-weight:700" } else { "" };
                    let (fg, bg) = (css(c.fg, "#ccc"), css(c.bg, "#000"));
                    let (body, bg) = if c.symbol() == "▀" { (" ", format!("linear-gradient({fg} 50%,{bg} 50%)")) } else { (c.symbol(), bg) };
                    html += &format!("<i style=\"left:{}px;top:{}px;color:{fg};background:{bg}{weight}\">{}</i>", x * 10, y * 20, body.replace('&', "&amp;").replace('<', "&lt;"));
                }
            }
            std::fs::write(format!("{dir}/{name}.{}x{}.html", w * 10, h * 20), html).unwrap();
        }
    }
}
