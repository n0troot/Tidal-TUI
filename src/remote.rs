//! Plays full tracks through the official Tidal desktop app, using only public interfaces:
//! `tidal://` links to start music and Windows' media controls to follow and steer it.

use std::{
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicIsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::mpsc::UnboundedSender;
use windows::{
    Media::{
        Control::{
            GlobalSystemMediaTransportControlsSession as Session, GlobalSystemMediaTransportControlsSessionManager as Manager,
            GlobalSystemMediaTransportControlsSessionPlaybackStatus as Status,
        },
        MediaPlaybackAutoRepeatMode,
    },
    Win32::{
        Foundation::{COLORREF, CloseHandle, HANDLE, HWND, LPARAM, RECT},
        Media::Audio::{
            IAudioSessionControl2, IAudioSessionManager2, IMMDeviceEnumerator, ISimpleAudioVolume, MMDeviceEnumerator, eConsole,
            eRender,
        },
        System::{
            Com::{CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoTaskMemFree, CoInitializeEx},
            Threading::{
                AttachThreadInput, GetCurrentThreadId, GetProcessTimes, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
                QueryFullProcessImageNameW,
            },
        },
        UI::{
            Accessibility::{HWINEVENTHOOK, SetWinEventHook},
            Input::KeyboardAndMouse::{
                HOT_KEY_MODIFIERS, KEYBD_EVENT_FLAGS, KEYEVENTF_KEYUP, MAPVK_VK_TO_VSC, MOD_CONTROL, MOD_SHIFT, MapVirtualKeyW, RegisterHotKey, UnregisterHotKey, keybd_event,
            },
            Shell::{ITaskbarList, ShellExecuteW, TaskbarList},
            WindowsAndMessaging::{
                DispatchMessageW, EVENT_SYSTEM_FOREGROUND, MSG, MsgWaitForMultipleObjects, PM_REMOVE, PeekMessageW, QS_ALLINPUT, WINEVENT_OUTOFCONTEXT, WM_HOTKEY,
                FindWindowExW, GWL_EXSTYLE, GetForegroundWindow, GetWindowLongPtrW, GetWindowThreadProcessId,
                GetLayeredWindowAttributes, GetWindowRect, HWND_BOTTOM, IsIconic, IsWindowVisible, LWA_ALPHA, SW_HIDE, SW_SHOW, SW_SHOWMINNOACTIVE,
                SW_SHOWNOACTIVATE, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, SWP_NOZORDER, SetForegroundWindow,
                SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowPos, ShowWindowAsync, WS_EX_APPWINDOW, WS_EX_LAYERED,
                WS_EX_TOOLWINDOW, WS_EX_TRANSPARENT,
            },
        },
    },
    core::{BOOL, HSTRING, Interface, PWSTR, w},
};

#[derive(Clone, Debug, Default)]
pub struct Snapshot {
    pub title: String,
    pub artist: String,
    pub album: String,
    /// The user is in Tidal's own window.
    pub in_front: bool,
    /// When this started playing from its beginning, as a Unix time.
    pub began: f64,
    pub playing: bool,
    pub position: f64,
    pub duration: f64,
}

pub enum Command {
    /// Start the `tidal://` link of an album or playlist, and in it the track at `index`. `order`
    /// has the title and length of all its tracks.
    Open { url: String, order: Vec<(String, f64)>, index: usize },
    Play,
    Pause,
    Seek(f64),
    Next,
    Previous,
    Volume(f32),
    /// Bring up Tidal's own window.
    Show,
    /// Start Tidal, so that it's ready by the time a song is chosen.
    Warm,
}

#[derive(Debug)]
pub enum Event {
    /// What Tidal is playing, or `None` when it isn't running.
    Now(Option<Snapshot>),
    Volume(f32),
    /// The requested track did start, but Tidal calls it this.
    KnownAs(String),
    Failed(String),
}

/// The program that Windows opens Tidal's links with.
fn tidal_exe() -> Option<String> {
    use windows::Win32::System::Registry::{HKEY_CLASSES_ROOT, RRF_RT_REG_SZ, RegGetValueW};
    let mut text = [0u16; 1024];
    let mut size = size_of_val(&text) as u32;
    let path = w!("tidal\\shell\\open\\command");
    let into = Some(text.as_mut_ptr().cast());
    unsafe { RegGetValueW(HKEY_CLASSES_ROOT, path, None, RRF_RT_REG_SZ, None, into, Some(&mut size)) }.ok().ok()?;
    let command = String::from_utf16_lossy(&text[..(size as usize / 2).saturating_sub(1)]);
    command.strip_prefix('"')?.split('"').next().map(Into::into)
}

/// Whether the Tidal app is installed, judging by its link handler.
pub fn installed() -> bool {
    use windows::Win32::System::Registry::{HKEY, HKEY_CLASSES_ROOT, KEY_READ, RegCloseKey, RegOpenKeyExW};
    let mut key = HKEY::default();
    unsafe {
        let found = RegOpenKeyExW(HKEY_CLASSES_ROOT, w!("tidal\\shell\\open\\command"), None, KEY_READ, &mut key).is_ok();
        if found {
            let _ = RegCloseKey(key);
        }
        found
    }
}

/// Compares titles by letters and digits only, as the app and the web service punctuate differently.
pub fn same_title(a: &str, b: &str) -> bool {
    let norm = |s: &str| {
        let lower = s.to_lowercase();
        let words = lower.split(|c: char| !c.is_alphanumeric()).map(|w| if matches!(w, "part" | "parts" | "pts") { "pt" } else { w });
        words.collect::<String>()
    };
    let (x, y) = (norm(a), norm(b));
    if x.is_empty() || y.is_empty() {
        return a.trim() == b.trim();
    }
    x == y || x.starts_with(&y) || y.starts_with(&x)
}

pub fn spawn(events: UnboundedSender<Event>) -> mpsc::Sender<Command> {
    let (tx, rx) = mpsc::channel();
    // Before Tidal starts, so that the watcher can tell that it was started for us.
    run_detached(&[WATCH_FLAG, &std::process::id().to_string()]);
    let _ = tx.send(Command::Warm);
    std::thread::Builder::new()
        .name("tidal-app".into())
        .spawn(move || {
            unsafe {
                let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
            }
            let manager = Manager::RequestAsync().and_then(|op| op.join());
            std::thread::spawn(|| {
                unsafe {
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                }
                keep_volume();
            });
            std::thread::spawn(keep_focus);
            // On its own thread because hiding can block for a while.
            std::thread::spawn(|| {
                unsafe {
                    let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
                }
                let mut passes = 0u32;
                loop {
                    let busy = BUSY.load(Ordering::SeqCst);
                    // Listing all windows costs more than checking the known ones, so do it rarely when idle.
                    if busy || passes.is_multiple_of(40) {
                        conceal_all();
                    } else {
                        conceal_known();
                    }
                    passes = passes.wrapping_add(1);
                    std::thread::sleep(Duration::from_millis(if busy { 2 } else { 10 }));
                }
            });
            match manager {
                Ok(manager) => Remote {
                    manager,
                    events,
                    opening: None,
                    clock: Clock::default(),
                    mixed: Mixed::default(),
                    hold: None,
                    quiet_until: Instant::now(),
                    vigil: Vigil::default(),
                    source: String::new(),
                    wanted: None,
                    restore_until: Instant::now(),
                    was: Default::default(),
                }
                .run(rx),
                Err(e) => {
                    let _ = events.send(Event::Failed(format!("Windows media controls aren't available: {}", e.message())));
                }
            }
        })
        .expect("can start a thread");
    tx
}

/// Works out the current position. Tidal only reports one when something changes, and right after
/// a track change its last report still belongs to the previous track.
#[derive(Default)]
struct Clock {
    title: String,
    /// The last raw report: position and when it was made.
    report: (f64, f64),
    base: f64,
    at: Option<Instant>,
    playing: bool,
}

impl Clock {
    /// `age` is how many seconds ago the report was made.
    fn update(&mut self, title: &str, playing: bool, position: f64, made: f64, age: f64) -> f64 {
        let now = Instant::now();
        let first = self.at.is_none();
        let report = (position, made);
        let fresh = report != self.report;
        let current = self.base + if self.playing { self.at.map_or(0.0, |t| (now - t).as_secs_f64()) } else { 0.0 };
        let reported = position + if playing { age.max(0.0) } else { 0.0 };
        let position = if fresh || first {
            reported
        } else if title != self.title {
            0.0
        } else {
            current
        };
        *self = Self { title: title.into(), report, base: position, at: Some(now), playing };
        position
    }

    fn jump(&mut self, position: f64) {
        (self.base, self.at) = (position, Some(Instant::now()));
    }
}

/// Notices reports that mix two songs. At a song change, Tidal updates the title and the length
/// separately, and for a moment the new title comes with the old song's length.
#[derive(Default)]
struct Mixed {
    /// Title, length and beginning of the last sound report.
    last: Option<(String, f64, f64)>,
    since: Option<Instant>,
}

impl Mixed {
    fn is_mixed(&mut self, s: &Snapshot) -> bool {
        let half = self.last.as_ref().is_some_and(|(title, duration, began)| {
            let same_length = (s.duration - duration).abs() < 0.01;
            if *title == s.title { !same_length } else { same_length && (s.began - began).abs() < 0.01 }
        });
        // If it stays like this, it's true after all.
        if half && self.since.get_or_insert_with(Instant::now).elapsed() < Duration::from_millis(1500) {
            return true;
        }
        self.since = None;
        self.last = Some((s.title.clone(), s.duration, s.began));
        false
    }
}

struct Opening {
    url: String,
    order: Vec<(String, f64)>,
    index: usize,
    /// The Unix time of opening the link; anything that began earlier is still the previous music.
    launched: f64,
    /// Whether Tidal has the link yet. While it starts up, it would drop it.
    linked: bool,
    /// Where in `order` Tidal was at the last look.
    seen: Option<usize>,
    skipped: Option<Instant>,
    since: Instant,
    /// Tidal wasn't running, so it needs much longer.
    cold: bool,
    next_try: Duration,
    /// When Tidal was last told to play a track that it loaded without playing.
    nudged: Option<Instant>,
    /// Since when Tidal has been playing its song from last time instead.
    stale: Option<Instant>,
}

/// Finds what is playing in an album. Titles can repeat or differ in detail, so the length decides.
fn locate(order: &[(String, f64)], title: &str, secs: f64) -> Option<usize> {
    let close = |i: &usize| (order[*i].1 - secs).abs();
    let alike = (0..order.len()).filter(|i| same_title(&order[*i].0, title) && close(i) <= 20.0);
    alike.min_by(|a, b| {
        let key = |i: &usize| (close(i) > 3.0, order[*i].0 != title);
        key(a).cmp(&key(b)).then(close(a).total_cmp(&close(b)))
    })
}

fn unix_now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs_f64()
}

/// Tidal's volume from before it was muted to skip to a track.
static MUTED: Mutex<Option<f32>> = Mutex::new(None);

/// The volume that Tidal is to be kept at for now. Being muted comes first.
static KEEP: Mutex<Option<f32>> = Mutex::new(None);

/// Undoes Tidal's own volume changes. On its own thread, as a moment at full volume is audible.
fn keep_volume() {
    // Finding Tidal in the mixer costs far more than asking for its level, so that is done less often.
    let (mut found, mut found_at) = (Vec::new(), None::<Instant>);
    loop {
        let keep = *KEEP.lock().unwrap_or_else(|e| e.into_inner());
        let muted = MUTED.lock().unwrap_or_else(|e| e.into_inner()).is_some();
        if !muted && keep.is_none() {
            found_at = None;
            std::thread::sleep(Duration::from_millis(25));
            continue;
        }
        // Some songs come with a new entry, at full volume. With no entry at all, Tidal is still starting.
        let every = if !found.is_empty() { 5 } else if muted { 15 } else { 40 };
        if found_at.is_none_or(|at| at.elapsed() >= Duration::from_millis(every)) {
            (found, found_at) = (mixer_entries(), Some(Instant::now()));
        }
        // Held meanwhile, so that it can't be silenced again right after `unmute`.
        let mut before = MUTED.lock().unwrap_or_else(|e| e.into_inner());
        for entry in &found {
            unsafe {
                let Ok(level) = entry.GetMasterVolume() else { continue };
                match (&mut *before, keep) {
                    (Some(before), _) if level > 0.0 => {
                        if *before < 0.0 {
                            *before = level;
                        }
                        let _ = entry.SetMasterVolume(0.0, std::ptr::null());
                    }
                    (None, Some(v)) if (level - v).abs() > 0.005 => {
                        let _ = entry.SetMasterVolume(v.clamp(0.0, 1.0), std::ptr::null());
                    }
                    _ => {}
                }
            }
        }
        drop(before);
        std::thread::sleep(Duration::from_millis(3));
    }
}

fn silence(before: &mut f32) {
    let level = app_volume(None);
    if *before < 0.0 {
        // Tidal may not be running yet, and then it starts with its own volume.
        *before = level.filter(|l| *l > 0.0).unwrap_or(-1.0);
    }
    if level != Some(0.0) {
        app_volume(Some(0.0));
    }
}

fn mute() {
    silence(MUTED.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert(-1.0));
}

fn unmute(wanted: Option<f32>) {
    let mut muted = MUTED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(before) = muted.take() {
        app_volume(Some(wanted.unwrap_or(if before < 0.0 { 1.0 } else { before })));
    }
}

/// Sees to it that only this app pauses the music. Tidal, hidden, also stops for reasons that nobody
/// asked for: by itself at the start of a song, or when some other program or device tells it to.
#[derive(Default)]
struct Vigil {
    /// The music was started from within this app, and not paused there since.
    wanted: bool,
    started: Option<Instant>,
    /// The song that played last, and where the sound went.
    playing: String,
    device: String,
    device_at: Option<Instant>,
    stopped: Option<Instant>,
    resumed: Option<Instant>,
    looked: Option<Instant>,
}

#[derive(Debug, PartialEq)]
enum Verdict {
    Fine,
    /// Paused, but maybe only for a moment.
    Wait,
    Resume,
}

impl Vigil {
    fn start(&mut self, now: Instant) {
        (self.wanted, self.started, self.stopped, self.resumed) = (true, Some(now), None, None);
    }

    fn look(&mut self, s: &Snapshot, device: impl Fn() -> String, now: Instant) -> Verdict {
        let since = |at: Option<Instant>| at.map_or(Duration::MAX, |at| now.saturating_duration_since(at));
        let slept = self.looked.is_some() && since(self.looked) > Duration::from_secs(15);
        self.looked = Some(now);
        if s.playing {
            self.stopped = None;
            self.playing.clone_from(&s.title);
            if since(self.device_at) > Duration::from_secs(2) {
                (self.device, self.device_at) = (device(), Some(now));
            }
            return Verdict::Fine;
        }
        if !self.wanted || s.duration <= 0.0 {
            return Verdict::Fine;
        }
        let starting = since(self.started) < Duration::from_secs(10) && s.position < 2.0;
        if !starting {
            // The end of a song, after which the app decides what comes.
            if s.title != self.playing || s.duration - s.position < 3.0 {
                return Verdict::Fine;
            }
            // Meant after all: paused again right after it was resumed, by a headset for example. Nor
            // should it start to blare from the speakers after the headphones are gone, or on waking up.
            if self.stopped.is_none() && (slept || since(self.resumed) < Duration::from_secs(3) || device() != self.device) {
                self.wanted = false;
                return Verdict::Fine;
            }
        }
        let patience = Duration::from_millis(if starting { 1500 } else { 250 });
        if now.saturating_duration_since(*self.stopped.get_or_insert(now)) < patience {
            return Verdict::Wait;
        }
        // Should Tidal not react, try again after a while.
        self.stopped = Some(now + Duration::from_millis(1000));
        if !starting {
            self.resumed = Some(now);
        }
        Verdict::Resume
    }
}

struct Remote {
    manager: Manager,
    events: UnboundedSender<Event>,
    opening: Option<Opening>,
    clock: Clock,
    mixed: Mixed,
    /// Until when a pause is enforced. A track that is still loading ignores being paused.
    hold: Option<Instant>,
    vigil: Vigil,
    /// Until when Tidal showing itself is taken for the effect of our own link.
    quiet_until: Instant,
    /// The link that Tidal's current queue came from.
    source: String,
    /// The volume set in this app. Tidal returns to its own whenever it starts playing.
    wanted: Option<f32>,
    restore_until: Instant,
    /// Title and state at the last look, to notice such a start.
    was: (String, bool),
}

impl Remote {
    fn run(mut self, rx: mpsc::Receiver<Command>) {
        let mut volume = None;
        let mut last_volume_check = Instant::now() - Duration::from_secs(9);
        let mut last_look = Instant::now() - Duration::from_secs(1);
        loop {
            // While Tidal may jump in front, react quickly.
            let muted = MUTED.lock().unwrap_or_else(|e| e.into_inner()).is_some();
            let restoring = muted || (self.wanted.is_some() && (self.is_quiet() || Instant::now() < self.restore_until));
            *KEEP.lock().unwrap_or_else(|e| e.into_inner()) = self.wanted.filter(|_| restoring);
            let wait = if self.is_quiet() { 5 } else if restoring { 10 } else { 150 };
            match rx.recv_timeout(Duration::from_millis(wait)) {
                Ok(command) => {
                    self.handle(command);
                    last_look = Instant::now() - Duration::from_secs(1);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            }
            self.guard_focus();
            if last_look.elapsed() < Duration::from_millis(if self.opening.is_some() { 60 } else { 140 }) {
                continue;
            }
            last_look = Instant::now();
            let session = self.session();
            let mut now = session.as_ref().and_then(|s| self.snapshot(s).ok());
            if now.as_ref().is_some_and(|n| self.mixed.is_mixed(n)) {
                continue;
            }
            if let Some(n) = &now {
                if n.playing && (!self.was.1 || self.was.0 != n.title) {
                    self.restore_until = Instant::now() + Duration::from_secs(4);
                }
                // Tidal returns to its own volume with each song, so be ready to undo that at once.
                // Tidal reports its position only now and then, so the clock has to tell when that is.
                let left = (n.duration - n.position).min(n.began + n.duration - unix_now());
                if n.playing && n.duration > 0.0 && left < 3.0 {
                    self.restore_until = Instant::now() + Duration::from_secs(4);
                }
                self.was = (n.title.clone(), n.playing);
            }
            if self.hold.is_some_and(|until| until < Instant::now()) {
                self.hold = None;
            }
            if self.hold.is_some() && now.as_ref().is_some_and(|n| n.playing) {
                let _ = session.as_ref().map(|s| s.TryPauseAsync());
                continue;
            }
            if self.opening.is_none() && self.hold.is_none() && QUIET.load(Ordering::SeqCst) && let Some(n) = &mut now {
                match self.vigil.look(n, output_device, Instant::now()) {
                    Verdict::Fine => {}
                    Verdict::Wait => n.playing = true,
                    Verdict::Resume => {
                        n.playing = true;
                        let _ = session.as_ref().map(|s| s.TryPlayAsync());
                    }
                }
            }
            if self.settled(now.as_ref()) && self.events.send(Event::Now(now)).is_err() {
                return;
            }
            let restoring = self.wanted.is_some() && (self.is_quiet() || Instant::now() < self.restore_until);
            if !restoring && last_volume_check.elapsed() > Duration::from_secs(2) {
                last_volume_check = Instant::now();
                let level = app_volume(None);
                // Changed in Tidal or in the Windows mixer, so that counts from now on.
                if level.zip(self.wanted).is_some_and(|(l, w)| (l - w).abs() > 0.005) {
                    self.wanted = None;
                }
                if level != volume {
                    volume = level;
                    if let Some(v) = level {
                        let _ = self.events.send(Event::Volume(v));
                    }
                }
            }
        }
    }

    fn session(&self) -> Option<Session> {
        self.manager.GetSessions().ok()?.into_iter().find(|s| {
            s.SourceAppUserModelId().is_ok_and(|id| id.to_string().to_lowercase().contains("tidal"))
        })
    }

    fn handle(&mut self, command: Command) {
        match command {
            Command::Pause => self.vigil.wanted = false,
            Command::Open { .. } | Command::Play | Command::Next | Command::Previous => self.vigil.start(Instant::now()),
            _ => {}
        }
        if let Command::Open { url, order, index } = command {
            // Within what Tidal already plays, skipping will do. That is much quicker than a link.
            let (mut within, mut here) = (false, false);
            if let Some(session) = self.session() {
                self.play_in_order(&session);
                let mut now = self.snapshot(&session);
                while now.as_ref().is_ok_and(|s| self.mixed.is_mixed(s)) {
                    std::thread::sleep(Duration::from_millis(40));
                    now = self.snapshot(&session);
                }
                if self.opening.is_none() && self.source == url && let Ok(s) = now {
                    let at = locate(&order, &s.title, s.duration);
                    within = s.playing && at.is_some();
                    here = within && at == Some(index);
                    // If it has only just begun, there's no need to start over.
                    if here && s.position > 5.0 {
                        self.clock.jump(0.0);
                        let _ = session.TryChangePlaybackPositionAsync(0);
                    }
                }
            }
            self.source = url.clone();
            if !tidal_is_running() {
                start_tidal();
            }
            let cold = started_since().is_some_and(|d| d < Duration::from_secs(40));
            // Until the right song plays, Tidal may briefly play others.
            if here || (index == 0 && self.session().is_none()) {
                unmute(self.wanted);
            } else {
                mute();
            }
            self.guard_focus();
            self.hold = None;
            self.quiet_until = Instant::now() + Duration::from_secs(6);
            QUIET.store(true, Ordering::SeqCst);
            BUSY.store(true, Ordering::SeqCst);
            conceal_all();
            let (since, launched) = (Instant::now(), if within { 0.0 } else { unix_now() });
            let next_try = Duration::from_secs(9);
            let linked = within || {
                // If the old song ended while Tidal handles the link, the new one wouldn't start.
                let _ = self.session().map(|s| s.TryPauseAsync().and_then(|op| op.join()));
                deliver(&unique(&url))
            };
            self.opening =
                Some(Opening { url, order, index, launched, linked, seen: None, skipped: None, since, cold, next_try, nudged: None, stale: None });
            return;
        }
        if let Command::Warm = command {
            if !tidal_is_running() {
                self.quiet_until = Instant::now() + Duration::from_secs(30);
                QUIET.store(true, Ordering::SeqCst);
                BUSY.store(true, Ordering::SeqCst);
                self.guard_focus();
                start_tidal();
            }
            return;
        }
        // Each of these can make Tidal return to its own volume.
        if matches!(command, Command::Seek(_) | Command::Next | Command::Previous) {
            self.restore_until = Instant::now() + Duration::from_secs(4);
            *KEEP.lock().unwrap_or_else(|e| e.into_inner()) = self.wanted;
        }
        if let Command::Show = command {
            unmute(self.wanted);
            self.opening = None;
            self.quiet_until = Instant::now();
            QUIET.store(false, Ordering::SeqCst);
            if !tidal_is_running() {
                start_tidal();
            }
            show();
            if let Some(window) = tidal_windows().first() {
                unsafe {
                    keybd_event(0, 0, KEYBD_EVENT_FLAGS(0), 0);
                    let _ = SetForegroundWindow(*window);
                }
            }
            return;
        }
        match command {
            Command::Pause => self.hold = Some(Instant::now() + Duration::from_secs(6)),
            Command::Play => (self.hold, self.restore_until) = (None, Instant::now() + Duration::from_secs(4)),
            Command::Next | Command::Previous => self.hold = None,
            Command::Seek(to) => self.clock.jump(to),
            _ => {}
        }
        if let Command::Volume(v) = command {
            self.wanted = Some(v);
            if MUTED.lock().unwrap_or_else(|e| e.into_inner()).is_none() {
                app_volume(Some(v));
            }
            return;
        }
        let Some(s) = self.session() else { return };
        // The result only says whether Tidal accepted the request; the next snapshot shows the effect.
        let _ = match command {
            Command::Play => s.TryPlayAsync(),
            Command::Pause => s.TryPauseAsync(),
            Command::Next => s.TrySkipNextAsync(),
            Command::Previous => s.TrySkipPreviousAsync(),
            Command::Seek(secs) => s.TryChangePlaybackPositionAsync((secs.max(0.0) * 1e7) as i64),
            Command::Open { .. } | Command::Volume(_) | Command::Show | Command::Warm => return,
        };
    }

    /// While a link is taking effect the reported track is still another one, so hold reports back.
    /// Also skips to the right track, and repairs links that fall flat: Tidal drops them while it
    /// starts up, and sometimes loads a track without playing it.
    fn settled(&mut self, now: Option<&Snapshot>) -> bool {
        let Some(mut o) = self.opening.take() else { return true };
        let session = self.session();
        let waited = o.since.elapsed();
        if !o.linked {
            o.linked = deliver(&unique(&o.url));
            // Too early a second link would start the song over: Tidal does remember the first one.
            (o.launched, o.next_try) = (unix_now(), waited + Duration::from_secs(if o.cold { 25 } else { 9 }));
        }
        let resting = o.skipped.is_none_or(|at| at.elapsed() > Duration::from_millis(2500));
        if let Some(s) = now.filter(|s| o.linked && s.began > o.launched - 0.3) {
            let mut place = locate(&o.order, &s.title, s.duration);
            // Links start from the top. So if the right one plays at once, it's the same song on the
            // album before, which had only just been started.
            let from_link = o.launched > 0.0 && o.index > 0 && o.skipped.is_none();
            if from_link && place == Some(o.index) && waited < Duration::from_secs(4) {
                place = None;
            }
            // The right length under an unknown name: the app and the web service disagree on the title.
            if place.is_none() && (o.skipped.is_some() || o.index == 0) && resting && (s.duration - o.order[o.index].1).abs() <= 2.0 {
                let _ = self.events.send(Event::KnownAs(s.title.clone()));
                place = Some(o.index);
            }
            // Something new plays but isn't recognised: links start from the top, so that is where it is.
            if place.is_none() && o.skipped.is_none() && s.playing && waited > Duration::from_secs(5) {
                place = Some(0);
            }
            // As long as it's getting somewhere, another link would only start it over.
            if place != o.seen {
                o.next_try = o.next_try.max(waited + Duration::from_secs(8));
            }
            if place == Some(o.index) {
                unmute(self.wanted);
            }
            let steady = place.is_some() && place == o.seen;
            o.seen = place;
            if steady && place == Some(o.index) {
                if s.playing || !self.vigil.wanted {
                    if self.vigil.wanted {
                        self.vigil.start(Instant::now());
                    }
                    if let Some(session) = &session {
                        self.play_in_order(session);
                    }
                    // A Tidal that is still starting up opens its window only after the music.
                    let after = Duration::from_secs(if o.cold { 20 } else { 3 });
                    self.quiet_until = self.quiet_until.max(Instant::now() + after);
                    return true;
                }
                if resting && o.nudged.is_none_or(|at| at.elapsed() > Duration::from_millis(1500)) {
                    o.nudged = Some(Instant::now());
                    let _ = session.as_ref().map(|s| s.TryPlayAsync());
                }
            } else if let (Some(at), Some(session)) = (place, &session)
                // The first time, there's no need to wait until the start of the album plays.
                // Later, this repairs a skip that went wrong, after which Tidal may also be paused.
                && (o.skipped.is_none() || (steady && resting))
                && at != o.index
            {
                // Later on in a song, "previous" only returns to its beginning. Right after a skip it
                // doesn't, so go one too far ahead first. After the last song there is nothing, though.
                let ahead = at > o.index && at + 1 < o.order.len();
                if at > o.index && !ahead {
                    let _ = session.TryChangePlaybackPositionAsync(0).and_then(|op| op.join());
                    // Tidal agrees before it has done so.
                    std::thread::sleep(Duration::from_millis(600));
                }
                // Tidal takes these all at once, and plays nothing in between.
                let back = if at > o.index { at - o.index + ahead as usize } else { 0 };
                for _ in 0..if at < o.index { o.index - at } else { ahead as usize } {
                    let _ = session.TrySkipNextAsync().and_then(|op| op.join());
                }
                for _ in 0..back {
                    let _ = session.TrySkipPreviousAsync().and_then(|op| op.join());
                }
                if !s.playing && self.vigil.wanted {
                    let _ = session.TryPlayAsync();
                }
                o.skipped = Some(Instant::now());
            }
        }
        // A Tidal that starts up may go on with its last song, and then the link is lost.
        let old = o.cold && o.linked && now.is_some_and(|s| s.playing && s.began <= o.launched - 0.3);
        o.stale = o.stale.filter(|_| old).or(old.then(Instant::now));
        if o.stale.is_some_and(|since| since.elapsed() > Duration::from_millis(1500)) {
            (o.stale, o.next_try) = (None, Duration::ZERO);
        }
        if waited > Duration::from_secs(if o.cold { 75 } else { 35 }) {
            unmute(self.wanted);
            // Its window stays hidden: popping up over the user's work is worse than a message.
            let title = &o.order[o.index].0;
            let _ = self.events.send(Event::Failed(format!("Tidal didn't start \"{title}\". Press o to open its window and check that it's signed in.")));
            return true;
        }
        if waited > o.next_try {
            o.next_try = waited + Duration::from_secs(8);
            (o.launched, o.seen, o.skipped) = (unix_now(), None, None);
            self.quiet_until = Instant::now() + Duration::from_secs(6);
            o.linked = deliver(&unique(&o.url));
        }
        self.opening = Some(o);
        false
    }

    /// Our own queue decides the order, so Tidal's shuffle and repeat must be off.
    fn play_in_order(&self, session: &Session) {
        let _ = session.TryChangeShuffleActiveAsync(false);
        let _ = session.TryChangeAutoRepeatModeAsync(MediaPlaybackAutoRepeatMode::None);
    }

    fn is_quiet(&self) -> bool {
        self.opening.is_some() || Instant::now() < self.quiet_until
    }

    fn guard_focus(&mut self) {
        BUSY.store(self.is_quiet(), Ordering::SeqCst);
    }

    fn snapshot(&mut self, s: &Session) -> windows::core::Result<Snapshot> {
        let media = s.TryGetMediaPropertiesAsync()?.join()?;
        let playing = s.GetPlaybackInfo()?.PlaybackStatus()? == Status::Playing;
        let t = s.GetTimelineProperties()?;
        let secs = |ticks: i64| ticks as f64 / 1e7;
        let (title, duration) = (media.Title()?.to_string(), secs(t.EndTime()?.Duration));
        const UNIX_IN_1601_SECS: f64 = 11_644_473_600.0;
        let made = secs(t.LastUpdatedTime()?.UniversalTime) - UNIX_IN_1601_SECS;
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs_f64();
        let age = if made > 0.0 { now - made } else { 0.0 };
        let began = made - secs(t.Position()?.Duration);
        let mut position = self.clock.update(&title, playing, secs(t.Position()?.Duration), made, age);
        if duration > 0.0 {
            position = position.min(duration);
        }
        let in_front = !self.is_quiet() && is_tidal(unsafe { GetForegroundWindow() });
        let (artist, album) = (media.Artist()?.to_string(), media.AlbumTitle()?.to_string());
        Ok(Snapshot { title, artist, album, in_front, began, playing, position, duration })
    }
}

/// The window that the user is in, to return them to after Tidal jumps in front.
static USER_WINDOW: AtomicIsize = AtomicIsize::new(0);

/// Tidal brings itself to the front for every link, and nothing can stop it. Keys pressed at that
/// moment would go to it, and there space pauses, and Tab and the arrows work its buttons and its
/// progress bar. So catch them, give the focus back at once, and pass them on to the user's window.
/// Only for the thread of `keep_focus`, which the caught keys are reported to.
fn guard(caught: &mut Caught) {
    let front = unsafe { GetForegroundWindow() };
    if front.is_invalid() || LEAVING.load(Ordering::SeqCst) {
        return;
    }
    if !is_tidal(front) {
        caught.end(front);
        USER_WINDOW.store(front.0 as isize, Ordering::SeqCst);
        return;
    }
    if !QUIET.load(Ordering::SeqCst) {
        caught.end(front);
        return;
    }
    // Outside of our own link, the user opened Tidal on purpose.
    if !BUSY.load(Ordering::SeqCst) {
        QUIET.store(false, Ordering::SeqCst);
        caught.end(front);
        reveal(front);
        return;
    }
    caught.begin();
    let user_window = HWND(USER_WINDOW.load(Ordering::SeqCst) as *mut _);
    if user_window.is_invalid() {
        return;
    }
    unsafe {
        // Windows only lets the program with the latest input move the focus. An empty key press
        // makes that us, and unlike the fallback it doesn't have to wait for Tidal to respond.
        keybd_event(0, 0, KEYBD_EVENT_FLAGS(0), 0);
        let _ = SetForegroundWindow(user_window);
        if GetForegroundWindow() != front {
            return;
        }
        let (ours, theirs) = (GetCurrentThreadId(), GetWindowThreadProcessId(front, None));
        let attached = AttachThreadInput(ours, theirs, true).as_bool();
        let _ = SetForegroundWindow(user_window);
        if attached {
            let _ = AttachThreadInput(ours, theirs, false);
        }
        let _ = ShowWindowAsync(front, SW_HIDE);
    }
}

/// Guards the focus on a thread of its own, as the one that controls Tidal often has to wait for
/// it. Windows tells at once when another window comes to the front.
fn keep_focus() {
    // Its only purpose is to end the wait below.
    unsafe extern "system" fn on_front(_: HWINEVENTHOOK, _: u32, _: HWND, _: i32, _: i32, _: u32, _: u32) {}
    let mut caught = Caught::default();
    unsafe {
        let _ = SetWinEventHook(EVENT_SYSTEM_FOREGROUND, EVENT_SYSTEM_FOREGROUND, None, Some(on_front), 0, 0, WINEVENT_OUTOFCONTEXT);
        loop {
            guard(&mut caught);
            // A change of the focus ends the wait early, so this is only to be on the safe side.
            let wait = if caught.active {
                1
            } else if BUSY.load(Ordering::SeqCst) {
                10
            } else {
                50
            };
            MsgWaitForMultipleObjects(None, false, wait, QS_ALLINPUT);
            caught.collect();
        }
    }
}

/// Keys pressed while Tidal was in front.
#[derive(Default)]
struct Caught {
    active: bool,
    /// Each with shift and the like.
    keys: Vec<(u8, u32)>,
}

impl Caught {
    /// Everything that could do something in Tidal, the most likely ones first.
    fn all() -> impl Iterator<Item = (i32, HOT_KEY_MODIFIERS, u32)> {
        let keys = (0x20..=0x28).chain([0x09, 0x0d, 0x1b, 0x08, 0x2d, 0x2e]).chain(0x41..=0x5a).chain(0x30..=0x39).chain(0xba..=0xc0).chain(0xdb..=0xde);
        let with = [HOT_KEY_MODIFIERS(0), MOD_SHIFT, MOD_CONTROL];
        with.into_iter().flat_map(move |m| keys.clone().map(move |k| ((m.0 * 256 + k) as i32, m, k)))
    }

    fn begin(&mut self) {
        if !self.active {
            self.active = true;
            for (id, with, key) in Self::all() {
                // Fails for those that another program has taken, which then don't get to Tidal either.
                let _ = unsafe { RegisterHotKey(None, id, with, key) };
            }
        }
    }

    fn collect(&mut self) {
        let mut message = MSG::default();
        while unsafe { PeekMessageW(&mut message, None, 0, 0, PM_REMOVE) }.as_bool() {
            if message.message == WM_HOTKEY {
                self.keys.push(((message.lParam.0 >> 16) as u8, message.lParam.0 as u32 & 0xffff));
            } else {
                unsafe { DispatchMessageW(&message) };
            }
        }
    }

    /// Passes the keys on once the user's window is back in front.
    fn end(&mut self, front: HWND) {
        if !self.active {
            return;
        }
        self.active = false;
        for (id, ..) in Self::all() {
            let _ = unsafe { UnregisterHotKey(None, id) };
        }
        self.collect();
        let keys = std::mem::take(&mut self.keys);
        // Meant for a window that the user has left since.
        if front.0 as isize != USER_WINDOW.load(Ordering::SeqCst) {
            return;
        }
        let press = |key: u8, up: bool| unsafe {
            // Arrows and the like share their codes with the number pad, unless marked.
            let extended = if (0x21..=0x2e).contains(&key) { 1 } else { 0 };
            let flags = KEYBD_EVENT_FLAGS(extended | if up { KEYEVENTF_KEYUP.0 } else { 0 });
            keybd_event(key, MapVirtualKeyW(key as u32, MAPVK_VK_TO_VSC) as u8, flags, 0);
        };
        for (key, with) in keys {
            let with = [(MOD_SHIFT.0, 0x10), (MOD_CONTROL.0, 0x11)].into_iter().filter(|w| with & w.0 != 0).map(|w| w.1);
            with.clone().for_each(|w| press(w, false));
            press(key, false);
            press(key, true);
            with.for_each(|w| press(w, true));
        }
    }
}

/// A window of Tidal's that we made invisible, and where it was before.
struct Concealed {
    window: isize,
    home: Option<(i32, i32)>,
    /// Since when it has been trying to show itself.
    shown: Option<Instant>,
}
static CONCEALED: Mutex<Vec<Concealed>> = Mutex::new(Vec::new());
/// Beyond any monitor.
const AWAY: i32 = -30_000;
/// Set once we are on the way out, so nothing is hidden again after being brought back.
static LEAVING: AtomicBool = AtomicBool::new(false);
/// Tidal has to stay out of sight.
static QUIET: AtomicBool = AtomicBool::new(false);
/// A link is taking effect, so Tidal may bring itself to the front. Otherwise the user did.
static BUSY: AtomicBool = AtomicBool::new(false);

/// Tidal's real windows, visible or not. It also has helper windows, which are of other classes.
fn tidal_windows() -> Vec<HWND> {
    let mut found = Vec::new();
    let (mut last, mut steps) = (None, 0);
    // Asks only for windows of the right class, as this runs up to 500 times a second.
    while let Ok(window) = unsafe { FindWindowExW(None, last, w!("Chrome_WidgetWin_1"), None) } {
        if is_tidal(window) {
            found.push(window);
        }
        last = Some(window);
        // Should the list change under way, it could go round in circles.
        steps += 1;
        if steps > 2000 {
            break;
        }
    }
    found
}

/// Keeps Tidal from being seen. It makes itself visible and opaque again with every link, so this
/// has to be called continually meanwhile, and the window is moved off the screen as well.
fn conceal_all() {
    if QUIET.load(Ordering::SeqCst) {
        conceal(tidal_windows());
    }
}

/// `conceal_all` for the windows seen before.
fn conceal_known() {
    if QUIET.load(Ordering::SeqCst) {
        let known = CONCEALED.lock().unwrap_or_else(|e| e.into_inner()).iter().map(|c| HWND(c.window as *mut _)).collect();
        conceal(known);
    }
}

/// Removes the button of a window that is already in the taskbar.
fn drop_taskbar_button(window: HWND) {
    unsafe {
        if let Ok(taskbar) = CoCreateInstance::<_, ITaskbarList>(&TaskbarList, None, CLSCTX_ALL) {
            let _ = taskbar.HrInit().and_then(|_| taskbar.DeleteTab(window));
        }
    }
}

fn conceal(windows: Vec<HWND>) {
    for window in windows {
        if !BUSY.load(Ordering::SeqCst) && unsafe { GetForegroundWindow() } == window {
            continue; // The user just opened it, and `guard_focus` is about to reveal it.
        }
        let mut concealed = CONCEALED.lock().unwrap_or_else(|e| e.into_inner());
        if LEAVING.load(Ordering::SeqCst) || !QUIET.load(Ordering::SeqCst) {
            return;
        }
        if !is_tidal(window) {
            // Closed since. Window numbers get reused, so forget it before it's someone else's.
            concealed.retain(|c| c.window != window.0 as isize);
            continue;
        }
        unsafe {
            let id = window.0 as isize;
            let index = concealed.iter().position(|c| c.window == id).unwrap_or_else(|| {
                concealed.push(Concealed { window: id, home: None, shown: None });
                concealed.len() - 1
            });
            // Tool windows are left out of the taskbar and of Alt+Tab.
            let style = GetWindowLongPtrW(window, GWL_EXSTYLE);
            let hidden = (style | (WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW).0 as isize) & !(WS_EX_APPWINDOW.0 as isize);
            if style != hidden {
                SetWindowLongPtrW(window, GWL_EXSTYLE, hidden);
            }
            let mut opacity = 255;
            let known = GetLayeredWindowAttributes(window, None, Some(&mut opacity), None).is_ok();
            if !known || opacity > 0 {
                let _ = SetLayeredWindowAttributes(window, COLORREF(0), 0, LWA_ALPHA);
            }
            if !IsWindowVisible(window).as_bool() {
                concealed[index].shown = None;
            } else if BUSY.load(Ordering::SeqCst) {
                drop_taskbar_button(window);
            } else if concealed[index].shown.get_or_insert_with(Instant::now).elapsed() < Duration::from_millis(600) {
                // Perhaps the user opened it. Then it gets the focus in a moment, unless it is hidden first.
                continue;
            } else {
                drop_taskbar_button(window);
            }
            let mut place = RECT::default();
            let flags = SWP_ASYNCWINDOWPOS | SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER;
            if IsIconic(window).as_bool() {
                // It would come back in its old place, so bring it back now, while it can't be seen.
                let _ = ShowWindowAsync(window, SW_SHOWNOACTIVATE);
            } else if GetWindowRect(window, &mut place).is_ok() && place.left > AWAY / 2 {
                concealed[index].home = Some((place.left, place.top));
                let _ = SetWindowPos(window, None, AWAY, AWAY, 0, 0, flags);
            } else if IsWindowVisible(window).as_bool() {
                // Hiding it as well takes it off the taskbar.
                let _ = ShowWindowAsync(window, SW_HIDE);
            }
        }
    }
}

/// Undoes `conceal_all` for one window, except for showing it.
fn make_visible(c: &Concealed) {
    let window = HWND(c.window as *mut _);
    let flags = SWP_ASYNCWINDOWPOS | SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER;
    let mut place = RECT::default();
    unsafe {
        let lost = !IsIconic(window).as_bool() && GetWindowRect(window, &mut place).is_ok() && place.left <= AWAY / 2;
        if lost {
            let (x, y) = c.home.unwrap_or((80, 80));
            let _ = SetWindowPos(window, None, x, y, 0, 0, flags);
        }
    }
    make_opaque(window);
}

fn make_opaque(window: HWND) {
    unsafe {
        let _ = SetLayeredWindowAttributes(window, COLORREF(0), 255, LWA_ALPHA);
        let style = GetWindowLongPtrW(window, GWL_EXSTYLE);
        SetWindowLongPtrW(window, GWL_EXSTYLE, style & !((WS_EX_TRANSPARENT | WS_EX_TOOLWINDOW).0 as isize));
    }
}

fn reveal(window: HWND) {
    let mut concealed = CONCEALED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(i) = concealed.iter().position(|c| c.window == window.0 as isize) {
        make_visible(&concealed.remove(i));
        // It may have been hidden again before we noticed that the user opened it.
        unsafe {
            let _ = ShowWindowAsync(window, SW_SHOW);
        }
    }
}

/// Gives Tidal's windows back, minimised, for when this program ends.
pub fn reveal_all() {
    if MUTED.lock().unwrap_or_else(|e| e.into_inner()).is_some() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        unmute(None);
    }
    LEAVING.store(true, Ordering::SeqCst);
    for c in CONCEALED.lock().unwrap_or_else(|e| e.into_inner()).drain(..) {
        let window = HWND(c.window as *mut _);
        // Tidal may have closed since, and window numbers get reused.
        if is_tidal(window) {
            make_visible(&c);
            unsafe {
                let _ = ShowWindowAsync(window, SW_SHOWMINNOACTIVE);
                // Otherwise it's next in line, and gets the focus if our terminal closes with us.
                let flags = SWP_ASYNCWINDOWPOS | SWP_NOACTIVATE | SWP_NOMOVE | SWP_NOSIZE;
                let _ = SetWindowPos(window, Some(HWND_BOTTOM), 0, 0, 0, 0, flags);
            }
        }
    }
}

/// `reveal_all` for a normal exit: also stays until Tidal has settled, so that the user's window
/// keeps the focus.
pub fn leave() {
    LEAVING.store(true, Ordering::SeqCst);
    pause_now();
    if started_since().is_some() {
        // The watcher closes it, so there's no point in showing it.
        return unmute(None);
    }
    let front = unsafe { GetForegroundWindow() };
    let touched = !CONCEALED.lock().unwrap_or_else(|e| e.into_inner()).is_empty();
    reveal_all();
    if !touched || front.is_invalid() || is_tidal(front) {
        return;
    }
    let begin = Instant::now();
    while begin.elapsed() < Duration::from_millis(350) {
        std::thread::sleep(Duration::from_millis(5));
        if is_tidal(unsafe { GetForegroundWindow() }) {
            unsafe {
                keybd_event(0, 0, KEYBD_EVENT_FLAGS(0), 0);
                let _ = SetForegroundWindow(front);
            }
        }
    }
}

/// Makes Tidal's windows visible, whoever hid them.
pub fn show() {
    let mut concealed: Vec<_> = CONCEALED.lock().unwrap_or_else(|e| e.into_inner()).drain(..).collect();
    for window in tidal_windows() {
        let id = window.0 as isize;
        let known = concealed.iter().position(|c| c.window == id).map(|i| concealed.remove(i));
        make_visible(&known.unwrap_or(Concealed { window: id, home: None, shown: None }));
        unsafe {
            let _ = ShowWindowAsync(window, SW_SHOWNOACTIVATE);
        }
    }
}

/// Closing the terminal ends this program without warning, except for this call.
pub fn reveal_on_close() {
    use windows::Win32::System::Console::SetConsoleCtrlHandler;
    unsafe extern "system" fn on_event(kind: u32) -> BOOL {
        const CLOSE_LOGOFF_SHUTDOWN: [u32; 3] = [2, 5, 6];
        if CLOSE_LOGOFF_SHUTDOWN.contains(&kind) {
            leave();
        }
        false.into()
    }
    unsafe {
        let _ = SetConsoleCtrlHandler(Some(on_event), true);
    }
}

/// Tidal ignores a link to the page that it is already on, so make each one different.
fn unique(url: &str) -> String {
    format!("{url}&n={:.0}", unix_now() * 1000.0)
}

pub const OPEN_FLAG: &str = "--open-link";

pub const START_FLAG: &str = "--start-tidal";
pub const WATCH_FLAG: &str = "--stop-tidal-after";

/// Runs a copy of this program that has no console and outlives the terminal.
fn run_detached(args: &[&str]) {
    use std::{os::windows::process::CommandExt, process::Stdio};
    const DETACHED_PROCESS: u32 = 8;
    let Ok(exe) = std::env::current_exe() else { return };
    let mut helper = std::process::Command::new(exe);
    helper.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
    if let Ok(mut child) = helper.creation_flags(DETACHED_PROCESS).spawn() {
        std::thread::spawn(move || child.wait());
    }
}

/// Opens a link through a detached copy of this program. Tidal attaches itself to the console of
/// whoever starts it: it would print its log across our screen, and end together with the terminal.
fn launch(url: &str) {
    if cfg!(test) {
        return shell_open(url);
    }
    run_detached(&[OPEN_FLAG, url]);
}

/// When we started Tidal, if we did.
static STARTED: Mutex<Option<Instant>> = Mutex::new(None);

fn started_since() -> Option<Duration> {
    STARTED.lock().unwrap_or_else(|e| e.into_inner()).map(|at| at.elapsed())
}

fn start_tidal() {
    *STARTED.lock().unwrap_or_else(|e| e.into_inner()) = Some(Instant::now());
    run_detached(&[START_FLAG]);
}

/// The detached copy's part of `start_tidal`.
pub fn start_here() {
    if let Some(exe) = tidal_exe() {
        shell_open(&exe);
    }
}

/// Hands Tidal a link, unless it is still too busy starting up to take one.
fn deliver(url: &str) -> bool {
    let starting = started_since();
    if starting.is_some_and(|d| d < Duration::from_millis(4500)) {
        return false;
    }
    if send_link(url) {
        return true;
    }
    if starting.is_some_and(|d| d < Duration::from_secs(20)) {
        return false;
    }
    launch(url);
    true
}

/// Gives a link to the running Tidal in the way that a second copy of it would. Starting that copy
/// takes seconds.
fn send_link(url: &str) -> bool {
    use windows::Win32::{
        Foundation::{LRESULT, WPARAM},
        System::DataExchange::COPYDATASTRUCT,
        UI::WindowsAndMessaging::{HWND_MESSAGE, InternalGetWindowText, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_COPYDATA},
    };
    let Some(exe) = tidal_exe() else { return false };
    let folder = std::env::var("USERPROFILE").unwrap_or_default();
    let text: Vec<u16> = format!("START\0{folder}\0\"{exe}\" \"{url}\"\0").encode_utf16().collect();
    let data = COPYDATASTRUCT { dwData: 0, cbData: size_of_val(&text[..]) as u32, lpData: text.as_ptr() as *mut _ };
    let mut window = HWND::default();
    unsafe {
        while let Ok(next) = FindWindowExW(Some(HWND_MESSAGE), Some(window), w!("Chrome_MessageWindow"), None) {
            window = next;
            // Only the one named after the profile folder takes links.
            let mut name = [0u16; 300];
            let len = InternalGetWindowText(window, &mut name).max(0) as usize;
            if len == 0 || !String::from_utf16_lossy(&name[..len]).to_lowercase().ends_with("\\tidal") || !is_tidal(window) {
                continue;
            }
            let mut taken = 0;
            let message = LPARAM(&raw const data as isize);
            let sent = SendMessageTimeoutW(window, WM_COPYDATA, WPARAM(0), message, SMTO_ABORTIFHUNG, 3000, Some(&mut taken));
            return sent != LRESULT(0) && taken != 0;
        }
    }
    false
}

/// When a process was started, in Windows' time.
fn born(process: HANDLE) -> u64 {
    let (mut born, mut a, mut b, mut c) = Default::default();
    let _ = unsafe { GetProcessTimes(process, &mut born, &mut a, &mut b, &mut c) };
    (born.dwHighDateTime as u64) << 32 | born.dwLowDateTime as u64
}

/// All processes of Tidal, and when each was started, in Windows' time.
fn tidal_processes() -> Vec<(u32, u64)> {
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
    };
    let mut found = Vec::new();
    unsafe {
        let Ok(list) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return found };
        let mut entry = PROCESSENTRY32W { dwSize: size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(list, &mut entry).is_ok();
        while more {
            let pid = entry.th32ProcessID;
            let name = String::from_utf16_lossy(&entry.szExeFile).to_lowercase();
            if (name.starts_with("tidal.exe") || name.starts_with("tidalplayer.exe"))
                && process_is_tidal(pid)
                && let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
            {
                found.push((pid, born(process)));
                let _ = CloseHandle(process);
            }
            more = Process32NextW(list, &mut entry).is_ok();
        }
        let _ = CloseHandle(list);
    }
    found
}

fn tidal_is_running() -> bool {
    !tidal_processes().is_empty() || started_since().is_some_and(|d| d < Duration::from_secs(8))
}

/// Pauses the music, but never waits long: Windows may not answer, and Tidal has to be stopped anyway.
fn pause_now() {
    let (done, wait) = mpsc::channel();
    std::thread::spawn(move || {
        pause_and_wait();
        let _ = done.send(());
    });
    let _ = wait.recv_timeout(Duration::from_millis(1200));
}

fn pause_and_wait() {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
    }
    let sessions = Manager::RequestAsync().and_then(|op| op.join()).and_then(|m| m.GetSessions());
    for s in sessions.into_iter().flatten() {
        if s.SourceAppUserModelId().is_ok_and(|id| id.to_string().to_lowercase().contains("tidal")) {
            let _ = s.TryPauseAsync().and_then(|op| op.join());
        }
    }
}

/// Runs in a detached copy of this program: waits until the player is gone, however it ended, and
/// stops the music. Closes Tidal if it was started for the player.
pub fn stop_tidal_after(player: u32) {
    use windows::Win32::{
        Foundation::WPARAM,
        System::Threading::{INFINITE, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess, WaitForSingleObject},
        UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE},
    };
    let mut player_born = u64::MAX;
    unsafe {
        if let Ok(process) = OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, false, player) {
            player_born = born(process);
            WaitForSingleObject(process, INFINITE);
            let _ = CloseHandle(process);
        }
    }
    pause_now();
    let processes = tidal_processes();
    let ours = !processes.is_empty() && processes.iter().all(|p| p.1 >= player_born);
    if !ours {
        // The user's own Tidal. The player may have ended without bringing its window back.
        for window in tidal_windows() {
            let mut opacity = 255;
            let known = unsafe { GetLayeredWindowAttributes(window, None, Some(&mut opacity), None) }.is_ok();
            if known && opacity == 0 {
                make_visible(&Concealed { window: window.0 as isize, home: None, shown: None });
                unsafe {
                    let _ = ShowWindowAsync(window, SW_SHOWMINNOACTIVE);
                }
            }
        }
        return;
    }
    for window in tidal_windows() {
        unsafe {
            let _ = PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
    let begin = Instant::now();
    while begin.elapsed() < Duration::from_secs(2) && !tidal_processes().is_empty() {
        std::thread::sleep(Duration::from_millis(100));
    }
    // It may only have closed to the notification area.
    for (pid, _) in tidal_processes() {
        unsafe {
            if let Ok(process) = OpenProcess(PROCESS_TERMINATE, false, pid) {
                let _ = TerminateProcess(process, 0);
                let _ = CloseHandle(process);
            }
        }
    }
}

pub fn shell_open(url: &str) {
    unsafe {
        ShellExecuteW(None, w!("open"), &HSTRING::from(url), None, None, SW_SHOWMINNOACTIVE);
    }
}

fn process_is_tidal(pid: u32) -> bool {
    unsafe {
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else { return false };
        let mut buf = [0u16; 1024];
        let mut len = buf.len() as u32;
        let ok = QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len).is_ok();
        let _ = CloseHandle(process);
        let path = String::from_utf16_lossy(&buf[..len as usize]).to_lowercase();
        // The window belongs to TIDAL.exe, but the sound comes from TIDALPlayer.exe.
        ok && (path.ends_with("\\tidal.exe") || path.ends_with("\\tidalplayer.exe"))
    }
}

fn is_tidal(window: HWND) -> bool {
    use std::{cell::RefCell, collections::HashMap};
    thread_local!(static KNOWN: RefCell<HashMap<u32, (bool, Instant)>> = RefCell::default());
    let mut pid = 0;
    unsafe { GetWindowThreadProcessId(window, Some(&mut pid)) };
    if pid == 0 {
        return false;
    }
    KNOWN.with_borrow_mut(|known| {
        // Process numbers get reused, so answers are kept only briefly.
        known.retain(|_, k| k.1.elapsed() < Duration::from_millis(1500));
        known.entry(pid).or_insert_with(|| (process_is_tidal(pid), Instant::now())).0
    })
}

/// Reads Tidal's level in the Windows volume mixer, first setting it if `set` is given.
fn app_volume(set: Option<f32>) -> Option<f32> {
    let mut level = None;
    for entry in mixer_entries() {
        unsafe {
            if let Some(v) = set {
                let _ = entry.SetMasterVolume(v.clamp(0.0, 1.0), std::ptr::null());
            }
            level = entry.GetMasterVolume().ok();
        }
    }
    level
}

/// Identifies what the sound comes out of.
fn output_device() -> String {
    let find = || unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let id = devices.GetDefaultAudioEndpoint(eRender, eConsole)?.GetId()?;
        let text = id.to_string().unwrap_or_default();
        CoTaskMemFree(Some(id.0 as *const _));
        windows::core::Result::Ok(text)
    };
    find().unwrap_or_default()
}

/// Tidal's entries in the Windows volume mixer.
fn mixer_entries() -> Vec<ISimpleAudioVolume> {
    let find = || unsafe {
        let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = devices.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let manager: IAudioSessionManager2 = device.Activate(CLSCTX_ALL, None)?;
        let sessions = manager.GetSessionEnumerator()?;
        let mut found = Vec::new();
        for i in 0..sessions.GetCount()? {
            let Ok(control) = sessions.GetSession(i).and_then(|s| s.cast::<IAudioSessionControl2>()) else { continue };
            if control.GetProcessId().is_ok_and(process_is_tidal)
                && let Ok(volume) = control.cast::<ISimpleAudioVolume>()
            {
                found.push(volume);
            }
        }
        windows::core::Result::Ok(found)
    };
    find().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_the_right_one_of_similar_tracks() {
        let order = [("In the Flesh?", 199.0), ("Another Brick in the Wall, Pt. 1", 191.0), ("Another Brick in the Wall, Pt. 2", 239.0), ("In the Flesh", 255.0)];
        let order = order.map(|(t, s)| (t.to_string(), s));
        assert_eq!(locate(&order, "In the Flesh?", 199.2), Some(0));
        assert_eq!(locate(&order, "In the Flesh", 254.0), Some(3));
        assert_eq!(locate(&order, "Another Brick in the Wall, Part 2", 239.0), Some(2));
        assert_eq!(locate(&order, "Comfortably Numb", 382.0), None);
        // Right after a change Tidal still reports the previous length.
        assert_eq!(locate(&order, "Another Brick in the Wall, Pt. 1", 382.0), None);
    }

    #[test]
    fn only_this_app_pauses() {
        let begin = Instant::now();
        let at = |secs: f64| begin + Duration::from_secs_f64(secs);
        let song = |playing: bool, position: f64| Snapshot { title: "Coil".into(), playing, position, duration: 190.0, ..Default::default() };
        let phones = || "headphones".to_string();
        let playing = || {
            let mut v = Vigil::default();
            v.start(begin);
            for i in 0..200 {
                assert_eq!(v.look(&song(true, i as f64 / 10.0), phones, at(i as f64 / 10.0)), Verdict::Fine);
            }
            v
        };
        // Something else pauses it: play on.
        let mut v = playing();
        assert_eq!(v.look(&song(false, 20.0), phones, at(20.0)), Verdict::Wait);
        assert_eq!(v.look(&song(false, 20.0), phones, at(20.3)), Verdict::Resume);
        assert_eq!(v.look(&song(false, 20.0), phones, at(20.4)), Verdict::Wait);
        assert_eq!(v.look(&song(true, 20.0), phones, at(20.6)), Verdict::Fine);
        // Again at once, so somebody means it.
        assert_eq!(v.look(&song(false, 22.0), phones, at(22.6)), Verdict::Fine);
        assert_eq!(v.look(&song(false, 22.0), phones, at(29.0)), Verdict::Fine);
        // Paused here.
        let mut v = playing();
        v.wanted = false;
        assert_eq!(v.look(&song(false, 20.0), phones, at(25.0)), Verdict::Fine);
        // The headphones are gone, the computer has slept, or the song is over.
        assert_eq!(playing().look(&song(false, 20.0), || "speakers".into(), at(20.0)), Verdict::Fine);
        assert_eq!(playing().look(&song(false, 20.0), phones, at(900.0)), Verdict::Fine);
        assert_eq!(playing().look(&song(false, 189.0), phones, at(20.0)), Verdict::Fine);
        // Tidal's hiccup at the start may take a moment, and the user's own Tidal is left alone.
        let mut v = Vigil::default();
        v.start(begin);
        assert_eq!(v.look(&song(false, 0.0), phones, at(1.0)), Verdict::Wait);
        assert_eq!(v.look(&song(false, 0.0), phones, at(2.6)), Verdict::Resume);
        assert_eq!(Vigil::default().look(&song(false, 0.0), phones, at(2.6)), Verdict::Fine);
    }

    #[test]
    fn half_updated_reports_are_held_back() {
        let at = |title: &str, duration: f64, began: f64| Snapshot { title: title.into(), duration, began, ..Default::default() };
        let mut mixed = Mixed::default();
        assert!(!mixed.is_mixed(&at("Nightvision", 104.5, 10.0)));
        assert!(mixed.is_mixed(&at("Superheroes", 104.5, 10.0)));
        assert!(!mixed.is_mixed(&at("Superheroes", 237.8, 114.5)));
        // The other way around, and a pause, which only changes when it seems to have begun.
        assert!(mixed.is_mixed(&at("Superheroes", 201.8, 352.0)));
        assert!(!mixed.is_mixed(&at("High Life", 201.8, 352.0)));
        assert!(!mixed.is_mixed(&at("High Life", 201.8, 360.0)));
        // Two songs of the same length.
        assert!(!mixed.is_mixed(&at("Another", 201.8, 562.0)));
        // Something that stays odd is accepted in the end.
        assert!(mixed.is_mixed(&at("Another", 300.0, 562.0)));
        mixed.since = Some(Instant::now() - Duration::from_secs(2));
        assert!(!mixed.is_mixed(&at("Another", 300.0, 562.0)));
    }

    #[test]
    fn a_stale_report_does_not_leak_into_the_next_track() {
        let mut c = Clock::default();
        // Joined mid-track: 100 s have passed since Tidal reported the start.
        assert!((c.update("A", true, 0.0, 50.0, 100.0) - 100.0).abs() < 0.1);
        // The title changes first; the old report must not count.
        assert!(c.update("B", true, 0.0, 50.0, 101.0) < 0.1);
        assert!(c.update("B", true, 0.0, 50.0, 102.0) < 0.1);
        // Then a fresh report arrives.
        assert!((c.update("B", true, 3.0, 153.0, 0.5) - 3.5).abs() < 0.1);
        // Paused: it stays put, and a seek of ours shows at once.
        assert!((c.update("B", false, 9.0, 160.0, 5.0) - 9.0).abs() < 0.1);
        c.jump(42.0);
        assert!((c.update("B", false, 9.0, 160.0, 6.0) - 42.0).abs() < 0.1);
    }

    /// Opens a page in the running Tidal app, without touching playback, and checks that nothing shows:
    /// cargo test tidal_stays_invisible -- --ignored --nocapture
    #[test]
    #[ignore]
    fn tidal_stays_invisible() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        assert!(!tidal_windows().is_empty(), "Tidal isn't running");
        let watcher = std::thread::spawn(|| {
            let (begin, mut seen, mut focused, mut popped) = (Instant::now(), 0.0, 0.0, 0);
            let (mut last, mut before) = (begin, (0, false, false, 0, 0));
            while begin.elapsed() < Duration::from_secs(7) {
                std::thread::sleep(Duration::from_millis(2));
                let step = last.elapsed().as_secs_f64() * 1000.0;
                last = Instant::now();
                for w in tidal_windows() {
                    let mut alpha = 255;
                    let _ = unsafe { GetLayeredWindowAttributes(w, None, Some(&mut alpha), None) };
                    // A minimised window counts as visible to Windows, but isn't on screen.
                    let shown = unsafe { IsWindowVisible(w).as_bool() && !IsIconic(w).as_bool() };
                    let mut place = RECT::default();
                    let _ = unsafe { GetWindowRect(w, &mut place) };
                    let shown = shown && place.left > AWAY / 2;
                    let state = (w.0 as isize, unsafe { IsWindowVisible(w).as_bool() }, unsafe { IsIconic(w).as_bool() }, alpha, place.left);
                    if state != before {
                        println!("{:>6.0} ms: window {} visible {} minimised {} opacity {} x {}", begin.elapsed().as_secs_f64() * 1000.0, state.0, state.1, state.2, state.3, state.4);
                        before = state;
                    }
                    popped += shown as u32;
                    seen += if shown && alpha > 0 { step } else { 0.0 };
                }
                focused += if is_tidal(unsafe { GetForegroundWindow() }) { step } else { 0.0 };
            }
            (seen, focused, popped)
        });
        let (events, _) = tokio::sync::mpsc::unbounded_channel();
        let mut remote = Remote {
            manager: Manager::RequestAsync().unwrap().join().unwrap(),
            events,
            opening: None,
            clock: Clock::default(),
            mixed: Mixed::default(),
            hold: None,
            quiet_until: Instant::now() + Duration::from_secs(7),
            vigil: Vigil::default(),
            source: String::new(),
            wanted: None,
            restore_until: Instant::now(),
            was: Default::default(),
        };
        std::thread::spawn(|| {
            while !LEAVING.load(Ordering::SeqCst) {
                conceal_all();
                std::thread::sleep(Duration::from_millis(2));
            }
        });
        QUIET.store(true, Ordering::SeqCst);
        remote.guard_focus();
        launch("tidal://track/55391450");
        while remote.is_quiet() {
            remote.guard_focus();
            std::thread::sleep(Duration::from_millis(5));
        }
        let (seen, focused, popped) = watcher.join().unwrap();
        println!("visible for {seen:.0} ms, had the focus for {focused:.0} ms, was shown while invisible in {popped} checks");
        println!("playing: {:?}", remote.session().and_then(|s| remote.snapshot(&s).ok()));
        let front = || is_tidal(unsafe { GetForegroundWindow() });
        println!("tidal in front before leaving: {}", front());
        let begin = Instant::now();
        let probe = std::thread::spawn(move || {
            let mut was = false;
            while begin.elapsed() < Duration::from_millis(1200) {
                let now = is_tidal(unsafe { GetForegroundWindow() });
                if now != was {
                    println!("leaving, {} ms: tidal in front {now}", begin.elapsed().as_millis());
                    was = now;
                }
                std::thread::sleep(Duration::from_millis(1));
            }
        });
        leave();
        println!("left after {} ms", begin.elapsed().as_millis());
        let _ = probe.join();
        LEAVING.store(false, Ordering::SeqCst);
        for w in tidal_windows() {
            let mut alpha = 0;
            let _ = unsafe { GetLayeredWindowAttributes(w, None, Some(&mut alpha), None) };
            println!("afterwards: visible {} minimised {} opacity {alpha}", unsafe { IsWindowVisible(w).as_bool() }, unsafe { IsIconic(w).as_bool() });
        }
    }

    /// Shows Tidal's window and hides it again: cargo test tidal_can_be_shown -- --ignored --nocapture
    #[test]
    #[ignore]
    fn tidal_can_be_shown_and_hidden_again() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let look = |what: &str| {
            for w in tidal_windows() {
                let mut alpha = 255;
                let mut r = RECT::default();
                unsafe {
                    let _ = GetLayeredWindowAttributes(w, None, Some(&mut alpha), None);
                    let _ = GetWindowRect(w, &mut r);
                    println!("{what}: visible {} minimised {} opacity {alpha} x {} style {:x} front {}", IsWindowVisible(w).as_bool(), IsIconic(w).as_bool(), r.left, GetWindowLongPtrW(w, GWL_EXSTYLE), GetForegroundWindow() == w);
                }
            }
        };
        let hide = |what: &str| {
            QUIET.store(true, Ordering::SeqCst);
            BUSY.store(true, Ordering::SeqCst);
            for i in 0..200 {
                let begin = Instant::now();
                conceal_all();
                if begin.elapsed() > Duration::from_millis(40) {
                    println!("{what}: pass {i} took {} ms", begin.elapsed().as_millis());
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            look(what);
        };
        look("before");
        hide("hidden");
        QUIET.store(false, Ordering::SeqCst);
        show();
        std::thread::sleep(Duration::from_millis(1500));
        look("shown");
        hide("hidden again");
        QUIET.store(false, Ordering::SeqCst);
        reveal_all();
        std::thread::sleep(Duration::from_millis(500));
        look("left");
    }

    /// Reads the Windows mixer: cargo test tidal_volume -- --ignored --nocapture
    /// Set SET_TIDAL_VOLUME (0 to 1) to change it too.
    #[test]
    #[ignore]
    fn tidal_volume_is_found() {
        unsafe {
            let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        }
        let set = std::env::var("SET_TIDAL_VOLUME").ok().map(|v| v.parse().unwrap());
        println!("Tidal's volume: {:?}", app_volume(set).expect("Tidal isn't in the mixer"));
    }

    #[test]
    fn titles_match_despite_punctuation_and_versions() {
        assert!(same_title("Don’t Stop", "Don't Stop"));
        assert!(same_title("One More Time (Live)", "One More Time"));
        assert!(!same_title("Aerodynamic", "One More Time"));
        assert!(!same_title("???", "One More Time"));
        assert!(same_title("הלילה", "הלילה"));
    }
}
