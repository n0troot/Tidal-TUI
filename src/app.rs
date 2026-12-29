//! Application state and behaviour. Drawing lives in `ui`.

use crate::{
    dash::Format,
    api::{Api, Stream},
    art::{Gallery, Loaded},
    audio::{self, PlayId, Player, Source},
    cache::{self, Pages},
    model::{Card, Item, Kind, Rgb, Track, Ref},
    extras::{Credits, Lyrics, Song},
    motion::Motion,
    pages::{Liking, Page, Route},
    remote::{self, same_title},
    scope::{Listener, Spectrum},
    letters::Sharp,
    stage::{Letters, Stage},
};
use crossterm::event::{Event as Input, KeyCode, KeyEvent, KeyEventKind, KeyModifiers, MouseButton, MouseEvent, MouseEventKind};
use rand::seq::SliceRandom;
use ratatui::layout::{Position, Rect};
use std::{
    collections::HashSet,
    sync::mpsc,
    time::{Duration, Instant},
};
use tokio::sync::mpsc::UnboundedSender;

pub const NAV: [(&str, Route); 7] = [
    ("Home", Route::Home),
    ("Search", Route::Search(String::new())),
    ("Tracks", Route::Tracks),
    ("Albums", Route::Albums),
    ("Artists", Route::Artists),
    ("Playlists", Route::Playlists),
    ("Queue", Route::Queue),
];

/// Results of background work.
pub enum Msg {
    Page(u64, Route, Result<Page, String>),
    /// A page that was fetched in case it gets opened.
    Ahead(Route, Result<Page, String>),
    Country(String),
    /// The playlist of a song's radio.
    Radio(Result<(String, Page), String>),
    More(u64, Result<(Vec<Item>, Option<String>), String>),
    Suggestions(String, Vec<String>),
    /// The track order of the album that the play with this number needs.
    Order(u64, Result<(String, Order), String>),
    /// What the song with this title, playing outside our queue, turned out to be.
    Identified(String, Option<Box<Track>>),
    /// Lyrics or credits for the song with this key.
    Lyrics(String, Result<Option<Lyrics>, String>),
    Credits(String, Result<Credits, String>),
    /// The rest of a long list that is already playing.
    QueueMore(u64, Vec<Item>),
    Format(String, Option<Format>),
    Liked(Liking, Vec<String>),
    /// It turned out not to work: what, which, and whether it was liked before.
    LikeFailed(Liking, String, bool, String),
    Playlists(Result<Vec<Card>, String>),
    Removed(u64, String),
    Notice(String),
    Problem(String),
    Preview { play: PlayId, queued: bool, stream: Box<Result<Stream, String>> },
}

/// The tracks of an album or playlist as (id, title, length).
type Order = Vec<(String, String, f64)>;

pub enum Backend {
    /// Full tracks, played by the official app.
    App(mpsc::Sender<remote::Command>),
    /// 30-second previews, played by this program.
    Preview(Player),
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Repeat {
    Off,
    All,
    One,
}

pub struct View {
    pub key: u64,
    pub route: Route,
    pub page: Page,
    pub selected: usize,
    pub scroll: u16,
    pub loading: bool,
    /// The user asked for everything anew.
    reloading: bool,
    pub error: Option<String>,
    /// When its content appeared, for the entrance animation.
    pub since: Instant,
}

/// What fills the space beside the cover on the now-playing screen.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Panel {
    Next,
    Lyrics,
    Credits,
}

/// Something looked up for one song. No answer means it is still on its way.
pub struct Lookup<T> {
    key: String,
    pub answer: Option<Result<T, String>>,
}

impl<T> Default for Lookup<T> {
    fn default() -> Self {
        Self { key: String::new(), answer: None }
    }
}

/// A seek that Tidal hasn't confirmed yet.
struct Seeking {
    due: Instant,
    sent: Option<Instant>,
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Wave {
    Bars,
    Mirror,
    Scope,
}

pub enum Popup {
    Help,
    Palette { query: String, selected: usize },
    /// Choose a playlist for a track. The first entry creates a new one.
    AddTo { track: Track, playlists: Option<Vec<Card>>, selected: usize },
    NewPlaylist { track: Track, name: String },
}

/// Things that can be clicked, recorded while drawing.
#[derive(Clone, Debug)]
pub enum Hit {
    Nav(usize),
    Item(usize),
    Progress,
    Volume,
    Toggle,
    Next,
    Previous,
    NowPlaying,
    SearchBox,
    Panel(Panel),
    /// A line of lyrics, which plays from there.
    SeekTo(f64),
    /// An entry of the command palette.
    Choice(usize),
}

/// One horizontal strip of a page.
#[derive(Clone, Debug, PartialEq)]
pub enum Row {
    /// Space between a track list and the next section.
    Gap,
    Title(usize),
    Track(usize),
    Cards { first: usize, count: usize },
}

pub const CARD_WIDTH: u16 = 20;
pub const ART_WIDTH: u16 = 18;

pub struct App {
    pub api: Api,
    pub tx: UnboundedSender<Msg>,
    /// One accent colour per cover, as differently sized files can give slightly different ones.
    pub accents: std::collections::HashMap<String, Rgb>,
    pub gallery: Gallery,
    pub backend: Backend,
    pub country: String,

    pub views: Vec<View>,
    next_key: u64,
    pub query: String,
    pub typing: bool,
    /// The text in the search box is from before, and typing replaces it.
    pub replacing: bool,
    search_due: Option<Instant>,
    pub suggestions: Vec<String>,

    pub queue: Vec<Track>,
    pub current: Option<usize>,
    /// Tells lists still being fetched for an older queue apart.
    queue_key: u64,
    /// The track order Tidal itself is following, when it was started on a whole playlist.
    tidal_order: Vec<String>,
    /// Something playing in the Tidal app that isn't from our queue.
    pub external: Option<remote::Snapshot>,
    /// The same as a full track, once looked up.
    external_track: Option<Track>,
    /// Tidal has confirmed that it plays the current track.
    confirmed: bool,
    /// What Tidal calls the current track, if that differs from the web service.
    alias: Option<String>,
    /// The title Tidal last played, and when the current song was asked for.
    left: (Option<String>, Instant),
    pub playing: bool,
    pub starting: bool,
    /// The current stream is only a preview.
    pub clipped: bool,
    pub position: f64,
    pub duration: f64,
    position_at: Instant,
    seeking: Option<Seeking>,
    /// Where the progress bar is being dragged to.
    scrub: Option<f64>,
    /// The bar that the mouse button went down on.
    drag: Option<(Rect, Hit)>,
    /// Skipped to within the Tidal app, and when; used to spot it going elsewhere.
    expected: Option<(usize, Instant)>,
    play_id: PlayId,
    prepared: Option<(PlayId, usize)>,
    pub volume: f32,
    pub shuffle: bool,
    pub repeat: Repeat,
    pub liked: HashSet<String>,
    /// How songs are stored, by their ids. Nothing means that it is being looked up or unknown.
    pub formats: std::collections::HashMap<String, Option<Format>>,
    asking_format: bool,
    /// The artists in the user's collection.
    pub followed: HashSet<String>,
    /// Track orders of albums, by album.
    orders: std::collections::HashMap<String, Order>,
    /// The album order for the current track is being looked up, so Tidal still plays the last one.
    finding: bool,

    pub now_playing: bool,
    pub panel: Panel,
    pub lyrics: Lookup<Option<Lyrics>>,
    pub credits: Lookup<Credits>,
    /// Rows the user scrolled the panel by, and when.
    pub panel_scroll: (i32, Instant),
    /// Section jump asked for before the search results were in.
    jump_when_loaded: bool,
    pub popup: Option<Popup>,
    pub toast: Option<(String, bool, Instant)>,
    pub listener: Option<Listener>,
    pub spectrum: Spectrum,
    /// Stands in for real sound when rendering test screens.
    #[cfg(test)]
    pub test_sound: Option<Vec<f32>>,
    pub wave: Wave,
    pub stage: Stage,
    /// Big letters for the heading of a page.
    pub headline: Letters,
    pub headline_sharp: Sharp,
    pub pages: Pages,
    /// The page being fetched ahead.
    ahead: Option<Route>,
    /// What the selection rested on, since when: page, item.
    resting: (u64, usize, Instant),
    /// The item whose preview is shown.
    pub peek: Option<Item>,
    /// Where the mouse rests, until a key is pressed.
    pub hover: Option<Position>,
    /// A song from last time that hasn't been started again, and the place in it.
    parked: Option<f64>,
    /// Where to go in the song that is starting.
    resume_at: Option<f64>,
    /// When to stop the music, and the volume from before it began to fade.
    sleep: Option<(Instant, Option<f32>)>,
    volume_chosen: bool,
    /// The accent colour on screen, which glides towards `accent_target`.
    pub accent: Rgb,
    pub accent_target: Rgb,
    pub motion: Motion,
    pub hits: Vec<(Rect, Hit)>,
    /// Size of the list area at the last draw, for navigation.
    pub list_area: Rect,
    pub card_height: u16,
    last_click: Option<(usize, Instant)>,
    pub quit: bool,
}

/// Splits a page into rows for a given width.
pub fn rows(page: &Page, width: u16) -> Vec<Row> {
    let per_row = (width / CARD_WIDTH).max(1) as usize;
    let (mut rows, mut index) = (Vec::new(), 0);
    for (s, section) in page.sections.iter().enumerate() {
        if section.items.is_empty() {
            continue;
        }
        if matches!(rows.last(), Some(Row::Track(_))) {
            rows.push(Row::Gap);
        }
        if !section.title.is_empty() {
            rows.push(Row::Title(s));
        }
        let mut cards = 0;
        for item in &section.items {
            match item {
                Item::Track(_) => rows.push(Row::Track(index)),
                Item::Card(_) if cards % per_row != 0 => {
                    if let Some(Row::Cards { count, .. }) = rows.last_mut() {
                        *count += 1;
                    }
                }
                Item::Card(_) => rows.push(Row::Cards { first: index, count: 1 }),
            }
            cards += matches!(item, Item::Card(_)) as usize;
            index += 1;
        }
    }
    rows
}

impl Page {
    pub fn item(&self, index: usize) -> Option<&Item> {
        self.sections.iter().flat_map(|s| &s.items).nth(index)
    }
    pub fn len(&self) -> usize {
        self.sections.iter().map(|s| s.items.len()).sum()
    }
    /// All tracks of the section holding `index`, and where `index` falls among them.
    fn tracks_around(&self, index: usize) -> Option<(Vec<Track>, usize)> {
        let mut start = 0;
        for s in &self.sections {
            if index < start + s.items.len() {
                let track = |i: &Item| if let Item::Track(t) = i { Some(t.clone()) } else { None };
                let before = s.items[..index - start].iter().filter_map(track).count();
                return Some((s.items.iter().filter_map(track).collect(), before));
            }
            start += s.items.len();
        }
        None
    }
}

impl App {
    pub fn new(api: Api, tx: UnboundedSender<Msg>, gallery: Gallery, backend: Backend, country: String, calm: bool) -> Self {
        let app = Self {
            api,
            tx,
            accents: Default::default(),
            gallery,
            backend,
            country,
            views: Vec::new(),
            next_key: 0,
            query: String::new(),
            typing: false,
            replacing: false,
            search_due: None,
            suggestions: Vec::new(),
            queue: Vec::new(),
            current: None,
            queue_key: 0,
            tidal_order: Vec::new(),
            external: None,
            external_track: None,
            confirmed: false,
            alias: None,
            left: (None, Instant::now()),
            playing: false,
            starting: false,
            clipped: false,
            position: 0.0,
            duration: 0.0,
            position_at: Instant::now(),
            seeking: None,
            scrub: None,
            drag: None,
            expected: None,
            play_id: 0,
            prepared: None,
            volume: 1.0,
            shuffle: false,
            repeat: Repeat::Off,
            liked: HashSet::new(),
            followed: HashSet::new(),
            formats: Default::default(),
            asking_format: false,
            orders: Default::default(),
            finding: false,
            now_playing: false,
            panel: Panel::Next,
            lyrics: Lookup::default(),
            credits: Lookup::default(),
            panel_scroll: (0, Instant::now()),
            jump_when_loaded: false,
            popup: None,
            toast: None,
            listener: None,
            spectrum: Spectrum::default(),
            #[cfg(test)]
            test_sound: None,
            wave: Wave::Bars,
            stage: Stage::new(),
            headline: Letters::from_left(),
            headline_sharp: Sharp::default(),
            pages: Pages::default(),
            ahead: None,
            resting: (0, 0, Instant::now()),
            peek: None,
            hover: None,
            parked: None,
            resume_at: None,
            sleep: None,
            volume_chosen: false,
            accent: (0, 255, 255),
            accent_target: (0, 255, 255),
            motion: Motion::new(calm, (0, 255, 255)),
            hits: Vec::new(),
            list_area: Rect::default(),
            card_height: 12,
            last_click: None,
            quit: false,
        };
        let (api, tx) = (app.api.clone(), app.tx.clone());
        tokio::spawn(async move {
            for kind in [Liking::Track, Liking::Artist] {
                if let Ok(ids) = api.liked(kind).await {
                    let _ = tx.send(Msg::Liked(kind, ids));
                }
            }
        });
        app
    }

    /// Uses the pages kept on disk and opens the first one.
    pub fn keep_pages(&mut self) {
        self.pages.on_disk = true;
        self.go(Route::Home);
    }

    pub fn view(&self) -> &View {
        self.views.last().expect("there is always a view")
    }
    fn view_mut(&mut self) -> &mut View {
        self.views.last_mut().expect("there is always a view")
    }
    pub fn track(&self) -> Option<&Track> {
        self.current.and_then(|i| self.queue.get(i))
    }
    /// Whatever is playing, from our queue or not, as far as it is known.
    pub fn shown(&self) -> Option<&Track> {
        self.track().or(self.external_track.as_ref().filter(|_| self.external.is_some()))
    }
    /// The position right now, estimated between reports.
    pub fn live_position(&self) -> f64 {
        self.scrub.unwrap_or_else(|| self.played())
    }

    fn played(&self) -> f64 {
        let drift = if self.playing && !self.starting { self.position_at.elapsed().as_secs_f64() } else { 0.0 };
        let p = self.position + drift;
        if self.duration > 0.0 { p.min(self.duration) } else { p }
    }
    pub fn is_preview(&self) -> bool {
        matches!(self.backend, Backend::Preview(_))
    }

    pub fn notify(&mut self, text: impl Into<String>, problem: bool) {
        self.toast = Some((text.into(), problem, Instant::now()));
        self.motion.stir();
    }

    // ---- Navigation -------------------------------------------------------------------------

    /// Opens a top-level screen, forgetting where we were.
    pub fn go(&mut self, route: Route) {
        self.views.clear();
        self.open(route);
    }

    fn open(&mut self, route: Route) {
        self.now_playing = false;
        self.motion.stir();
        self.typing = matches!(route, Route::Search(_)) && self.query.is_empty();
        let route = if let Route::Search(_) = route { Route::Search(self.query.clone()) } else { route };
        self.jump_when_loaded = false;
        self.next_key += 1;
        let view =
            View { key: self.next_key, route, page: Page::default(), selected: 0, scroll: 0, loading: false, reloading: false, error: None, since: Instant::now() };
        self.views.push(view);
        let route = self.view().route.clone();
        if let Some((page, fresh)) = self.pages.get(&route) {
            let page = page.clone();
            self.view_mut().page = page;
            if fresh {
                return;
            }
        }
        self.reload();
    }

    /// Fetches what the selection rests on before it is opened, and shows its preview.
    fn look_ahead(&mut self) {
        let (key, selected) = (self.view().key, self.view().selected);
        if (self.resting.0, self.resting.1) != (key, selected) {
            self.resting = (key, selected, Instant::now());
        }
        let rested = self.resting.2.elapsed();
        if self.now_playing || rested < Duration::from_millis(120) {
            return;
        }
        let item = self.view().page.item(selected);
        if item != self.peek.as_ref() {
            self.peek = item.cloned();
            self.motion.stir();
        }
        let Some(route) = self.peek.as_ref().and_then(cache::behind) else { return };
        // One at a time, as Tidal limits how much can be asked for. Artists take several requests.
        let patience = if matches!(route, Route::Artist(_)) { 500 } else { 200 };
        if self.ahead.is_some() || rested < Duration::from_millis(patience) || rested > Duration::from_secs(20) || self.pages.peek(&route).is_some() {
            return;
        }
        self.ahead = Some(route.clone());
        let (api, tx, country) = (self.api.clone(), self.tx.clone(), self.country.clone());
        tokio::spawn(async move {
            let page = api.load(&route, &country).await.map_err(|e| format!("{e:#}"));
            let _ = tx.send(Msg::Ahead(route, page));
        });
    }

    /// Finds out how the songs are stored that are being looked at, one after another. That means
    /// asking for the music, which counts as listening on a second device: Tidal then pauses the
    /// first. So never do it while Tidal itself plays.
    fn look_up_formats(&mut self) {
        if self.asking_format || !self.is_preview() {
            return;
        }
        let rested = self.resting.2.elapsed() > Duration::from_millis(300);
        let selected = if let Some(Item::Track(t)) = self.peek.as_ref().filter(|_| rested && !self.now_playing) { Some(t) } else { None };
        let wanted = [self.shown(), selected, self.album_sample().filter(|_| !self.now_playing)];
        let Some(id) = wanted.into_iter().flatten().map(|t| &t.id).find(|id| !self.formats.contains_key(*id)).cloned() else { return };
        self.asking_format = true;
        self.formats.insert(id.clone(), None);
        let (api, tx) = (self.api.clone(), self.tx.clone());
        tokio::spawn(async move {
            let format = api.format(&id).await.ok();
            let _ = tx.send(Msg::Format(id, format));
        });
    }

    /// The first song of the open album, whose format stands for all of it.
    pub fn album_sample(&self) -> Option<&Track> {
        let view = self.view();
        let first = view.page.sections.iter().flat_map(|s| &s.items).next().filter(|_| matches!(view.route, Route::Album(_)));
        if let Some(Item::Track(t)) = first { Some(t) } else { None }
    }

    pub fn format_of(&self, t: &Track) -> Option<&Format> {
        self.formats.get(&t.id)?.as_ref()
    }

    /// Keeps a page for later. An album's also tells its track order, which playing it needs.
    fn keep(&mut self, route: &Route, page: &Page) {
        if let Route::Album(id) = route {
            let tracks = page.sections.iter().flat_map(|s| &s.items);
            let order: Order = tracks.filter_map(|i| if let Item::Track(t) = i { Some((t.id.clone(), t.title.clone(), t.secs)) } else { None }).collect();
            if !order.is_empty() {
                self.orders.insert(id.clone(), order);
            }
        }
        self.pages.put(route, page);
    }

    fn reload(&mut self) {
        self.next_key += 1;
        let key = self.next_key;
        let queue = self.queue_page();
        let view = self.view_mut();
        view.key = key;
        view.error = None;
        match &view.route {
            Route::Queue => {
                view.page = queue;
                view.selected = view.selected.min(view.page.len().saturating_sub(1));
                return;
            }
            Route::Search(q) if q.trim().is_empty() => {
                view.page = Page { title: "Search".into(), ..Default::default() };
                view.loading = false;
                return;
            }
            // With something to show already, this happens quietly.
            _ => view.loading = view.page.len() == 0 || view.reloading,
        }
        let route = view.route.clone();
        let (api, tx, country) = (self.api.clone(), self.tx.clone(), self.country.clone());
        tokio::spawn(async move {
            let mut page = api.load(&route, &country).await.map_err(|e| format!("{e:#}"));
            let is_artist = matches!(route, Route::Artist(_));
            let mut next = page.as_mut().ok().filter(|_| is_artist).and_then(|p| p.next.take());
            if tx.send(Msg::Page(key, route, page)).is_err() {
                return;
            }
            // An artist's releases come in batches; show the first at once and fill in the rest.
            // The limit is far beyond any real discography.
            for _ in 0..100 {
                let Some(address) = next.take() else { return };
                let more = api.more(&address).await.map_err(|e| format!("{e:#}"));
                next = more.as_ref().ok().and_then(|m| m.1.clone());
                if tx.send(Msg::More(key, more)).is_err() {
                    return;
                }
            }
        });
    }

    fn queue_page(&self) -> Page {
        let items = self.queue.iter().cloned().map(Item::Track).collect();
        Page {
            title: "Queue".into(),
            sections: vec![crate::pages::Section { title: String::new(), items }],
            ..Default::default()
        }
    }

    fn refresh_queue_views(&mut self) {
        let page = self.queue_page();
        for v in self.views.iter_mut().filter(|v| v.route == Route::Queue) {
            v.page = page.clone();
            v.selected = v.selected.min(v.page.len().saturating_sub(1));
        }
    }

    fn back(&mut self) {
        if self.now_playing && self.stage.open {
            self.stage.open = false;
        } else if self.now_playing {
            self.now_playing = false;
            self.view_mut().since = Instant::now();
        } else if self.views.len() > 1 {
            self.views.pop();
            self.view_mut().since = Instant::now();
        }
    }

    pub fn row_height(&self, row: &Row) -> u16 {
        match row {
            Row::Title(_) => 2,
            Row::Track(_) | Row::Gap => 1,
            Row::Cards { .. } => self.card_height,
        }
    }

    fn move_selection(&mut self, dx: i32, dy: i32) {
        let rows = rows(&self.view().page, self.list_area.width);
        let selectable: Vec<(usize, usize)> = rows
            .iter()
            .filter_map(|r| match r {
                Row::Title(_) | Row::Gap => None,
                Row::Track(i) => Some((*i, 1)),
                Row::Cards { first, count } => Some((*first, *count)),
            })
            .collect();
        let selected = self.view().selected;
        let Some(row) = selectable.iter().position(|(f, n)| (*f..f + n).contains(&selected)) else { return };
        let column = selected - selectable[row].0;
        let target = if dx != 0 {
            let (first, count) = selectable[row];
            first + (column as i32 + dx).clamp(0, count as i32 - 1) as usize
        } else {
            let (first, count) = selectable[(row as i32 + dy).clamp(0, selectable.len() as i32 - 1) as usize];
            first + column.min(count - 1)
        };
        self.view_mut().selected = target;
        self.reveal();
        self.load_more_if_near_end();
    }

    /// Moves by about one screenful.
    fn move_page(&mut self, by: i32) {
        let height = self.list_area.height;
        let card = matches!(self.view().page.item(self.view().selected), Some(Item::Card(_)));
        let rows = if card { height / self.card_height.max(1) } else { height.saturating_sub(2) };
        (0..rows.max(1)).for_each(|_| self.move_selection(0, by));
    }

    /// Goes to the next or previous section of the page, or by a screenful where there is none.
    fn jump_section(&mut self, forward: bool) {
        if self.view().loading && self.view().page.len() == 0 {
            self.jump_when_loaded = forward;
            return;
        }
        let (mut starts, mut index) = (Vec::new(), 0);
        for s in self.view().page.sections.iter().filter(|s| !s.items.is_empty()) {
            starts.push(index);
            index += s.items.len();
        }
        let selected = self.view().selected;
        let target = if starts.len() < 2 {
            None
        } else if forward {
            starts.iter().copied().find(|s| *s > selected)
        } else {
            starts.iter().copied().rfind(|s| *s < selected)
        };
        let Some(target) = target else { return self.move_page(if forward { 1 } else { -1 }) };
        // Put the section's title at the top.
        let rows = rows(&self.view().page, self.list_area.width);
        let (mut y, mut title) = (0u16, 0);
        for row in &rows {
            match row {
                Row::Title(_) => title = y,
                Row::Track(i) if *i == target => break,
                Row::Cards { first, .. } if *first == target => break,
                _ => {}
            }
            y = y.saturating_add(self.row_height(row));
        }
        let total: u16 = rows.iter().map(|r| self.row_height(r)).fold(0, u16::saturating_add);
        let max = total.saturating_sub(self.list_area.height);
        let view = self.view_mut();
        view.selected = target;
        view.scroll = title.min(max);
        self.reveal();
        self.load_more_if_near_end();
    }

    /// Scrolls just enough to show the selected item.
    fn reveal(&mut self) {
        let rows = rows(&self.view().page, self.list_area.width);
        let selected = self.view().selected;
        let mut y = 0u16;
        for (i, row) in rows.iter().enumerate() {
            let h = self.row_height(row);
            let here = match row {
                Row::Title(_) | Row::Gap => false,
                Row::Track(t) => *t == selected,
                Row::Cards { first, count } => (*first..first + count).contains(&selected),
            };
            if here {
                // Keep a section's title in view with its first row.
                let title = if i > 0 && matches!(rows[i - 1], Row::Title(_)) { 2 } else { 0 };
                let height = self.list_area.height;
                let view = self.view_mut();
                if y.saturating_sub(title) < view.scroll {
                    view.scroll = y - title;
                } else if y + h > view.scroll + height {
                    view.scroll = (y + h).saturating_sub(height);
                }
                return;
            }
            y += h;
        }
    }

    fn scroll(&mut self, by: i32) {
        let rows = rows(&self.view().page, self.list_area.width);
        let total: u16 = rows.iter().map(|r| self.row_height(r)).fold(0, u16::saturating_add);
        let max = total.saturating_sub(self.list_area.height) as i32;
        let view = self.view_mut();
        view.scroll = (view.scroll as i32 + by).clamp(0, max.max(0)) as u16;
        if view.scroll as i32 >= max - 5 {
            self.load_more();
        }
    }

    fn load_more_if_near_end(&mut self) {
        let v = self.view();
        if v.selected + 15 >= v.page.len() {
            self.load_more();
        }
    }

    fn load_more(&mut self) {
        let view = self.view_mut();
        if view.loading {
            return;
        }
        let Some(next) = view.page.next.take() else { return };
        view.loading = true;
        let key = view.key;
        let (api, tx) = (self.api.clone(), self.tx.clone());
        tokio::spawn(async move {
            let _ = tx.send(Msg::More(key, api.more(&next).await.map_err(|e| format!("{e:#}"))));
        });
    }

    // ---- Playback ---------------------------------------------------------------------------

    /// `playlist` is given when these are a playlist's tracks in its own order.
    fn play_queue(&mut self, tracks: Vec<Track>, index: usize, playlist: Option<String>) {
        self.queue = tracks;
        self.queue_key += 1;
        if self.shuffle && !self.queue.is_empty() {
            let chosen = self.queue.remove(index);
            self.queue.shuffle(&mut rand::rng());
            self.queue.insert(0, chosen);
            self.play_index(0);
        } else if let (0..=40, Some(id), false) = (index, playlist, self.is_preview()) {
            // Handing Tidal the whole playlist lets it move between tracks by itself.
            let order = self.queue.iter().map(|t| (t.id.clone(), t.title.clone(), t.secs)).collect();
            self.start(index, Some((id, order)));
        } else {
            self.play_index(index);
        }
        self.refresh_queue_views();
    }

    fn set_position(&mut self, position: f64) {
        self.position = position;
        self.position_at = Instant::now();
    }

    pub fn play_index(&mut self, index: usize) {
        self.start(index, None);
    }

    fn start(&mut self, index: usize, playlist: Option<(String, Order)>) {
        let Some(track) = self.queue.get(index).cloned() else { return };
        self.left.1 = Instant::now();
        self.current = Some(index);
        (self.parked, self.resume_at) = (None, None);
        self.external = None;
        (self.confirmed, self.alias) = (false, None);
        self.expected = None;
        self.prepared = None;
        self.seeking = None;
        self.scrub = None;
        self.starting = true;
        self.finding = false;
        self.playing = true;
        self.duration = track.secs;
        self.set_position(0.0);
        self.play_id += 1;
        match &self.backend {
            Backend::App(tx) => {
                let _ = tx;
                if let Some((id, order)) = playlist {
                    // Tidal's own mixes look like playlists here, but the app knows them by another name.
                    let kind = if id.contains('-') { "playlist" } else { "mix" };
                    return self.open_link(format!("tidal://{kind}/{id}?play=true"), order);
                }
                if let Some((id, order)) = track.album.as_ref().and_then(|a| self.orders.get_key_value(&a.id)) {
                    return self.open_link(format!("tidal://album/{id}?play=true"), order.clone());
                }
                self.finding = true;
                self.find_order(track, self.play_id);
            }
            Backend::Preview(player) => {
                player.stop();
                self.fetch_preview(track.id, self.play_id, false);
            }
        }
    }

    /// Looks up the album that a track is on, for `play`.
    fn find_order(&self, track: Track, play: u64) {
        let (api, tx, country) = (self.api.clone(), self.tx.clone(), self.country.clone());
        tokio::spawn(async move {
            let find = async {
                let album = match track.album {
                    Some(a) => a.id,
                    None => api.album_of(&track.id, &country).await?,
                };
                let order = api.album_order(&album, &country).await?;
                anyhow::Ok((album, order))
            };
            let _ = tx.send(Msg::Order(play, find.await.map_err(|e| format!("{e:#}"))));
        });
    }

    /// Has Tidal play the current track. Links can only start an album or a playlist from the top,
    /// so Tidal then skips to the right place in `order`.
    fn open_link(&mut self, url: String, order: Order) {
        let (Some(track), Backend::App(tx)) = (self.current.and_then(|i| self.queue.get(i)), &self.backend) else { return };
        let index = order.iter().position(|o| o.0 == track.id).or_else(|| order.iter().position(|o| o.1 == track.title));
        let Some(index) = index else {
            self.finding = false;
            self.starting = false;
            self.playing = false;
            return self.notify("Tidal doesn't list this track on its album, so it can't be started", true);
        };
        self.tidal_order = order.iter().map(|o| o.0.clone()).collect();
        let order = order.into_iter().map(|o| (o.1, o.2)).collect();
        let _ = tx.send(remote::Command::Open { url, order, index });
        self.finding = false;
        // Have the next one ready. No play has the number 0.
        if let Some(next) = self.current.and_then(|i| self.queue.get(i + 1))
            && next.album.as_ref().is_some_and(|a| !self.orders.contains_key(&a.id))
        {
            self.find_order(next.clone(), 0);
        }
    }

    fn fetch_preview(&self, track: String, play: PlayId, queued: bool) {
        let (api, tx) = (self.api.clone(), self.tx.clone());
        tokio::spawn(async move {
            let stream = api.stream(&track, true).await.map_err(|e| format!("{e:#}"));
            let _ = tx.send(Msg::Preview { play, queued, stream: Box::new(stream) });
        });
    }

    /// The queue index that follows the current track by itself.
    fn upcoming(&self) -> Option<usize> {
        let current = self.current?;
        match self.repeat {
            Repeat::One => Some(current),
            _ if current + 1 < self.queue.len() => Some(current + 1),
            Repeat::All if !self.queue.is_empty() => Some(0),
            _ => None,
        }
    }

    /// Whether the Tidal app will reach `next` by itself: it follows on the same playlist or album.
    fn flows_into(&self, next: usize) -> bool {
        let Some(current) = self.current else { return false };
        let (from, to) = (&self.queue[current], &self.queue[next]);
        if next != current + 1 {
            return false;
        }
        if self.tidal_order.is_empty() {
            return from.leads_into(to);
        }
        self.tidal_order.windows(2).any(|w| w[0] == from.id && w[1] == to.id)
    }

    /// Shows a song from last time, ready to go on from the same place.
    pub fn park(&mut self, index: usize, position: f64) {
        self.advance_to(index);
        self.parked = Some(position);
        self.set_position(position);
        self.refresh_queue_views();
    }

    pub fn toggle(&mut self) {
        if let (Some(at), Some(current)) = (self.parked, self.current) {
            self.play_index(current);
            // Previews are too short to be worth it.
            self.resume_at = Some(at).filter(|at| *at > 5.0 && !self.is_preview());
            return;
        }
        if self.current.is_none() && self.external.is_none() {
            return;
        }
        let position = self.live_position();
        self.playing = !self.playing;
        self.set_position(position);
        match &self.backend {
            Backend::App(tx) => {
                let _ = tx.send(if self.playing { remote::Command::Play } else { remote::Command::Pause });
            }
            Backend::Preview(p) => p.set_paused(!self.playing),
        }
    }

    pub fn next(&mut self) {
        let Some(current) = self.current else {
            if let Backend::App(tx) = &self.backend {
                let _ = tx.send(remote::Command::Next);
            }
            return;
        };
        let next = if current + 1 < self.queue.len() {
            current + 1
        } else if self.repeat == Repeat::All {
            0
        } else {
            return self.notify("That's the end of the queue", false);
        };
        if let Backend::App(tx) = &self.backend
            && !self.starting
            && self.parked.is_none()
            && self.flows_into(next)
        {
            let _ = tx.send(remote::Command::Next);
            self.advance_to(next);
            self.expected = Some((next, Instant::now()));
        } else {
            self.play_index(next);
        }
    }

    pub fn previous(&mut self) {
        match self.current {
            Some(i) if i > 0 && self.live_position() < 4.0 => self.play_index(i - 1),
            Some(_) => self.seek_to(0.0),
            None => {
                if let Backend::App(tx) = &self.backend {
                    let _ = tx.send(remote::Command::Previous);
                }
            }
        }
    }

    /// Shows another queue entry as current, without starting it.
    fn advance_to(&mut self, index: usize) {
        self.current = Some(index);
        self.external = None;
        (self.confirmed, self.alias) = (false, None);
        self.seeking = None;
        self.scrub = None;
        self.duration = self.queue[index].secs;
        self.set_position(0.0);
    }

    pub fn playing_title(&self) -> Option<String> {
        self.song().map(|s| s.title)
    }

    /// Goes to a place in the song, even if it is only just starting.
    pub fn jump_to(&mut self, secs: f64) {
        if self.starting && !self.is_preview() {
            self.resume_at = Some(secs);
        } else {
            self.seek_to(secs);
        }
        self.notify(format!("Jumped to {}", crate::model::clock(secs)), false);
    }

    pub fn seek_to(&mut self, secs: f64) {
        if self.starting || (self.current.is_none() && self.external.is_none()) {
            return;
        }
        let secs = secs.clamp(0.0, (self.duration - 1.0).max(0.0));
        self.set_position(secs);
        if self.parked.is_some() {
            self.parked = Some(secs);
            return;
        }
        match &self.backend {
            // Tidal drops seeks that follow each other quickly, so wait for the last one.
            Backend::App(_) => self.seeking = Some(Seeking { due: Instant::now() + Duration::from_millis(220), sent: None }),
            Backend::Preview(_) => {
                // Our engine seeks by reopening the stream at the new place.
                if let Some(track) = self.track() {
                    let id = track.id.clone();
                    self.play_id += 1;
                    self.prepared = None;
                    self.starting = true;
                    self.playing = true;
                    self.fetch_preview(id, self.play_id, false);
                }
            }
        }
    }

    pub fn chosen_volume(&self) -> Option<f32> {
        let fading = self.sleep.and_then(|s| s.1);
        self.volume_chosen.then_some(fading.unwrap_or(self.volume))
    }

    /// Stops the music after a while, or not after all if that is zero.
    pub fn sleep_in(&mut self, wait: Duration) {
        if let Some((_, Some(volume))) = self.sleep.take() {
            self.set_volume(volume);
        }
        if wait.is_zero() {
            return self.notify("Sleep timer off", false);
        }
        self.sleep = Some((Instant::now() + wait, None));
        self.notify(format!("The music stops in {} minutes", wait.as_secs() / 60), false);
    }

    pub fn sleep_left(&self) -> Option<Duration> {
        self.sleep.map(|s| s.0.saturating_duration_since(Instant::now()))
    }

    /// Fades the music out as the sleep timer ends.
    fn doze(&mut self) {
        const FADE: f32 = 20.0;
        let Some((end, before)) = self.sleep else { return };
        let left = end.saturating_duration_since(Instant::now()).as_secs_f32();
        if left > FADE {
            return;
        }
        let volume = before.unwrap_or(self.volume);
        self.sleep = Some((end, Some(volume)));
        if left > 0.0 {
            let faded = volume * left / FADE;
            if (self.volume - faded).abs() > 0.02 {
                self.apply_volume(faded);
            }
        } else if self.playing {
            self.toggle();
        } else if end.elapsed() > Duration::from_secs(2) {
            // Only once it is quiet, so that the end isn't loud.
            self.apply_volume(volume);
            self.sleep = None;
        }
    }

    pub fn set_volume(&mut self, v: f32) {
        self.volume_chosen = true;
        self.apply_volume(v);
    }

    fn apply_volume(&mut self, v: f32) {
        self.volume = v.clamp(0.0, 1.0);
        match &self.backend {
            Backend::App(tx) => {
                let _ = tx.send(remote::Command::Volume(self.volume));
            }
            Backend::Preview(p) => p.set_volume(self.volume),
        }
    }

    /// The queue changed after the current track, so anything prepared may be wrong.
    fn queue_edited(&mut self) {
        self.refresh_queue_views();
        if let Backend::Preview(p) = &self.backend {
            p.clear_next();
        }
        self.prepared = None;
        self.prepare_next();
    }

    /// Lines up the next preview so it follows without a gap.
    fn prepare_next(&mut self) {
        if !self.is_preview() || self.prepared.is_some() || self.starting || self.current.is_none() {
            return;
        }
        let Some(next) = self.upcoming() else { return };
        self.play_id += 1;
        self.prepared = Some((self.play_id, next));
        self.fetch_preview(self.queue[next].id.clone(), self.play_id, true);
    }

    pub fn on_remote(&mut self, event: remote::Event) {
        match event {
            remote::Event::Volume(v) => self.volume = v,
            remote::Event::KnownAs(title) => self.alias = Some(title),
            remote::Event::Failed(why) => {
                self.starting = false;
                self.playing = false;
                self.notify(why, true);
            }
            remote::Event::Now(_) if self.finding => {}
            remote::Event::Now(None) => {
                self.external = None;
                self.starting = false;
                self.playing = false;
            }
            remote::Event::Now(Some(s)) => self.follow(s),
        }
    }

    /// Keeps our queue in step with what the Tidal app is really doing.
    fn follow(&mut self, s: remote::Snapshot) {
        if self.parked.is_some() {
            // Whatever Tidal has open is no reason to drop the queue, unless the user plays it.
            if !s.playing {
                return;
            }
            self.parked = None;
        }
        // Lengths differ a little between the app and the web service, so the artist will do as well.
        let by_same = |t: &Track| t.artists.iter().any(|a| !s.artist.is_empty() && s.artist.to_lowercase().contains(&a.name.to_lowercase()));
        let is = |t: &Track| {
            let off = (t.secs - s.duration).abs();
            same_title(&t.title, &s.title) && (s.duration <= 0.0 || off <= 3.0 || (off <= 20.0 && by_same(t)))
        };
        let remaining = self.duration - self.played();
        // While it loads a song, Tidal still tells about the one before.
        let wanted = self.track().is_some_and(is) || self.alias.as_ref() == Some(&s.title);
        if self.starting && !wanted && self.left.1.elapsed() < Duration::from_secs(12) && (!s.playing || self.left.0.as_ref().is_some_and(|t| same_title(t, &s.title))) {
            return;
        }
        self.starting = false;
        self.left.0 = Some(s.title.clone());

        if let Some((index, since)) = self.expected {
            if is(&self.queue[index]) {
                self.expected = None;
            } else if since.elapsed() < Duration::from_secs(3) {
                return; // the skip hasn't happened yet
            } else {
                return self.play_index(index); // Tidal went somewhere else
            }
        }

        if self.track().is_some_and(is) || (self.current.is_some() && self.alias.as_ref() == Some(&s.title)) {
            self.confirmed = true;
            self.playing = s.playing;
            self.external = None;
            if s.duration > 0.0 {
                self.duration = s.duration;
            }
            if let Some(at) = self.resume_at.filter(|_| s.playing) {
                self.resume_at = None;
                self.set_position(at.min((self.duration - 1.0).max(0.0)));
                self.seeking = Some(Seeking { due: Instant::now(), sent: None });
            }
            if self.awaiting_seek(s.position) {
                return;
            }
            self.set_position(s.position);
            let left = self.duration - s.position;
            if s.playing && self.duration > 0.0 && left < 0.5 {
                match self.upcoming() {
                    Some(next) if self.flows_into(next) => {}
                    Some(next) => self.play_index(next),
                    // Otherwise Tidal would carry on with the rest of the album.
                    None => self.toggle(),
                }
            }
            return;
        }
        // The Tidal app moved on by itself.
        let upcoming = self.upcoming();
        if let Some(next) = upcoming.filter(|n| is(&self.queue[*n])) {
            self.advance_to(next);
        } else if self.current.is_some() && self.confirmed && self.playing && (remaining < 12.0 || (!s.in_front && upcoming.is_some())) {
            // Either our track ended, a little early if Tidal blends songs into each other, or a
            // media key skipped it. Both mean our queue's next track, not Tidal's own idea.
            match upcoming {
                Some(next) => return self.play_index(next),
                None => {
                    if let Backend::App(tx) = &self.backend {
                        let _ = tx.send(remote::Command::Pause);
                    }
                    self.current = None;
                }
            }
        } else if let Some(found) = self.queue.iter().position(is) {
            self.advance_to(found);
        } else {
            // The user chose something in Tidal itself; show it rather than fight it.
            self.current = None;
            self.duration = s.duration;
            if self.external.as_ref().is_none_or(|e| e.title != s.title) {
                self.external_track = None;
                self.identify(&s);
            }
            self.external = Some(s.clone());
        }
        self.playing = s.playing;
        if !self.awaiting_seek(s.position) {
            self.set_position(s.position);
        }
    }

    /// Looks up something Tidal plays by itself, for its cover, album and so on.
    fn identify(&self, s: &remote::Snapshot) {
        let (api, tx, country, s) = (self.api.clone(), self.tx.clone(), self.country.clone(), s.clone());
        tokio::spawn(async move {
            let found = api.identify(&s.title, &s.artist, &s.album, s.duration, &country).await.ok().flatten();
            let _ = tx.send(Msg::Identified(s.title, found.map(Box::new)));
        });
    }

    /// Whether a report still describes the time before our own seek.
    fn awaiting_seek(&mut self, reported: f64) -> bool {
        let Some(seeking) = &self.seeking else { return false };
        let waiting = match seeking.sent.map(|t| t.elapsed()) {
            None => true,
            Some(t) => t < Duration::from_millis(2500) && (reported - self.played()).abs() > 3.0,
        };
        if !waiting {
            self.seeking = None;
        }
        waiting
    }

    pub fn on_audio(&mut self, event: audio::Event) {
        match event {
            audio::Event::Started(id) => {
                if let Some((_, index)) = self.prepared.filter(|p| p.0 == id) {
                    self.prepared = None;
                    self.advance_to(index);
                } else if id != self.play_id {
                    return;
                }
                self.starting = false;
                self.playing = true;
                self.prepare_next();
            }
            audio::Event::Finished => {
                self.prepared = None;
                match self.upcoming() {
                    Some(next) if self.playing && !self.starting => self.play_index(next),
                    _ if self.starting => {}
                    _ => self.playing = false,
                }
            }
            audio::Event::Failed(id, why) => {
                self.notify(why, true);
                if id == self.play_id && self.prepared.is_none() {
                    self.starting = false;
                    self.playing = false;
                }
            }
            audio::Event::Dropped => self.prepared = None,
            audio::Event::DeviceLost => {
                let position = self.live_position();
                self.starting = false;
                self.seek_to(position);
            }
        }
    }

    // ---- Background results -----------------------------------------------------------------

    pub fn on_msg(&mut self, msg: Msg) {
        match msg {
            Msg::Country(country) => self.country = country,
            Msg::Ahead(route, page) => {
                self.ahead = None;
                match page {
                    Ok(page) => self.keep(&route, &page),
                    // Not worth a message; just don't try again right away.
                    Err(_) => self.resting.2 = Instant::now(),
                }
                self.motion.stir();
            }
            Msg::Radio(Ok((id, page))) => {
                let tracks = page.sections.into_iter().flat_map(|s| s.items);
                let tracks: Vec<Track> = tracks.filter_map(|i| if let Item::Track(t) = i { Some(t) } else { None }).collect();
                self.notify(format!("Radio: songs like {}", page.title), false);
                self.play_queue(tracks, 0, Some(id));
                self.queue_rest(page.next);
            }
            Msg::Radio(Err(e)) => self.notify(e, true),
            Msg::Page(key, route, result) => {
                if let Ok(page) = &result {
                    self.keep(&route, page);
                }
                let Some(view) = self.views.iter_mut().find(|v| v.key == key) else { return };
                let shown = view.page.len();
                // More of the list was asked for meanwhile, which goes with what is shown now.
                let growing = shown > 0 && !matches!(route, Route::Search(_)) && !view.reloading;
                view.reloading = false;
                view.loading = false;
                match result {
                    Ok(page) if growing && (page == view.page || (shown > page.len() && page.item(0) == view.page.item(0))) => {}
                    Ok(page) => {
                        let id = |i: &Item| match i {
                            Item::Track(t) => t.id.clone(),
                            Item::Card(c) => c.id.clone(),
                        };
                        let selected = view.page.item(view.selected).map(id);
                        if view.selected > 0 && growing {
                            let moved = page.sections.iter().flat_map(|s| &s.items).position(|i| Some(id(i)) == selected);
                            view.selected = moved.unwrap_or(view.selected);
                        }
                        view.page = page;
                        // Only what wasn't there before makes an entrance.
                        if !growing {
                            view.since = Instant::now();
                        }
                        self.motion.stir();
                        view.selected = view.selected.min(view.page.len().saturating_sub(1));
                        if std::mem::take(&mut self.jump_when_loaded) {
                            self.jump_section(true);
                        }
                    }
                    Err(e) if growing => self.notify(format!("Couldn't refresh: {e}"), true),
                    Err(e) => view.error = Some(e),
                }
            }
            Msg::More(key, result) if self.views.iter().any(|v| v.key == key && matches!(v.route, Route::Artist(_))) => {
                let Some(view) = self.views.iter_mut().find(|v| v.key == key) else { return };
                match result {
                    Ok((items, next)) => {
                        // Items land in the middle of the page; stay on the selected one.
                        let id = |i: &Item| match i {
                            Item::Track(t) => t.id.clone(),
                            Item::Card(c) => c.id.clone(),
                        };
                        let selected = view.page.item(view.selected).map(id);
                        view.page.add_releases(items);
                        view.page.filling = next.is_some();
                        self.pages.put(&view.route, &view.page);
                        let all = view.page.sections.iter().flat_map(|s| &s.items);
                        let moved = all.map(id).position(|i| Some(i) == selected).unwrap_or(view.selected);
                        if std::mem::replace(&mut view.selected, moved) != moved && self.view().key == key {
                            self.reveal();
                        }
                    }
                    Err(e) => {
                        view.page.filling = false;
                        self.notify(format!("Some releases are missing: {e}"), true);
                    }
                }
            }
            Msg::Order(play, found) => match found {
                Ok((album, order)) => {
                    self.orders.insert(album.clone(), order.clone());
                    if play == self.play_id && self.current.is_some() {
                        self.open_link(format!("tidal://album/{album}?play=true"), order);
                    }
                }
                Err(why) if play == self.play_id => {
                    self.finding = false;
                    self.starting = false;
                    self.playing = false;
                    self.notify(format!("Couldn't look up the album: {why}"), true);
                }
                Err(_) => {}
            },
            Msg::Identified(title, found) => {
                if self.external.as_ref().is_some_and(|e| e.title == title) {
                    self.external_track = found.map(|t| *t);
                    self.motion.stir();
                }
            }
            Msg::Lyrics(key, answer) if key == self.lyrics.key => self.lyrics.answer = Some(answer),
            Msg::Credits(key, answer) if key == self.credits.key => self.credits.answer = Some(answer),
            Msg::Lyrics(..) | Msg::Credits(..) => {}
            Msg::More(key, result) => {
                let Some(view) = self.views.iter_mut().find(|v| v.key == key) else { return };
                view.loading = false;
                match result {
                    Ok((items, next)) => {
                        if let Some(s) = view.page.sections.last_mut() {
                            s.items.extend(items);
                        }
                        view.page.next = next;
                    }
                    Err(e) => self.notify(e, true),
                }
            }
            Msg::Suggestions(q, list) if q == self.query => self.suggestions = list,
            Msg::Suggestions(..) => {}
            Msg::QueueMore(key, items) => {
                if key != self.queue_key {
                    return;
                }
                let more: Vec<Track> = items.into_iter().filter_map(|i| if let Item::Track(t) = i { Some(t) } else { None }).collect();
                if !self.tidal_order.is_empty() {
                    self.tidal_order.extend(more.iter().map(|t| t.id.clone()));
                }
                self.queue.extend(more);
                if self.shuffle {
                    let from = self.current.map_or(0, |c| c + 1).min(self.queue.len());
                    self.queue[from..].shuffle(&mut rand::rng());
                }
                self.queue_edited();
            }
            Msg::Format(id, format) => {
                self.asking_format = false;
                self.formats.insert(id, format);
            }
            Msg::Liked(kind, ids) => self.likes(kind).extend(ids),
            Msg::LikeFailed(kind, id, was_liked, why) => {
                if was_liked {
                    self.likes(kind).insert(id);
                } else {
                    self.likes(kind).remove(&id);
                }
                self.notify(why, true);
            }
            Msg::Playlists(result) => match (result, &mut self.popup) {
                (Ok(list), Some(Popup::AddTo { playlists, .. })) => *playlists = Some(list),
                (Err(e), Some(Popup::AddTo { .. })) => {
                    self.popup = None;
                    self.notify(e, true);
                }
                _ => {}
            },
            Msg::Removed(key, entry) => {
                if let Some(view) = self.views.iter_mut().find(|v| v.key == key) {
                    for s in &mut view.page.sections {
                        s.items.retain(|i| !matches!(i, Item::Track(t) if t.entry.as_ref() == Some(&entry)));
                    }
                    view.selected = view.selected.min(view.page.len().saturating_sub(1));
                }
                self.notify("Removed from playlist", false);
            }
            Msg::Notice(text) => self.notify(text, false),
            Msg::Problem(text) => self.notify(text, true),
            Msg::Preview { play, queued, stream } => {
                let wanted = if queued { self.prepared.is_some_and(|p| p.0 == play) } else { play == self.play_id };
                let Backend::Preview(player) = &self.backend else { return };
                if !wanted {
                    return;
                }
                match *stream {
                    Ok(stream) => {
                        let start = if queued { 0.0 } else { self.position };
                        let source = Source::open(play, self.api.http.clone(), &stream, start);
                        if queued {
                            player.enqueue(source);
                        } else {
                            self.clipped = stream.preview;
                            player.load(source);
                            self.duration = stream.manifest.duration;
                        }
                    }
                    Err(_) if queued => self.prepared = None,
                    Err(e) => {
                        self.starting = false;
                        self.playing = false;
                        self.notify(e, true);
                    }
                }
            }
        }
    }

    pub fn on_art(&mut self, loaded: Loaded) {
        self.gallery.receive(loaded);
    }

    /// Runs several times a second.
    /// Shown on the terminal's tab.
    pub fn window_title(&self) -> String {
        let song = self.song().filter(|_| self.playing);
        song.map_or("TIDAL".into(), |s| format!("♪ {} · {}", s.title, s.artist)).replace(char::is_control, " ")
    }

    pub fn tick(&mut self) {
        self.doze();
        self.look_ahead();
        if !cfg!(test) {
            self.look_up_formats();
        }
        self.stage.open &= self.now_playing;
        if self.toast.as_ref().is_some_and(|t| t.2.elapsed() > Duration::from_secs(4)) {
            self.toast = None;
        }
        if self.search_due.is_some_and(|t| t <= Instant::now()) {
            self.search_due = None;
            self.search_now();
        }
        if let Backend::Preview(p) = &self.backend
            && !self.starting
            && self.current.is_some()
        {
            let position = p.position();
            self.set_position(position);
        }
        if self.seeking.as_ref().is_some_and(|s| s.sent.is_none() && s.due <= Instant::now()) {
            let target = self.played();
            self.seeking = Some(Seeking { due: Instant::now(), sent: Some(Instant::now()) });
            if let Backend::App(tx) = &self.backend {
                let _ = tx.send(remote::Command::Seek(target));
            }
        }
        if self.now_playing {
            self.look_up();
        }
        // Only listen while the visualiser is on screen.
        if self.now_playing && self.playing {
            if self.listener.is_none() && !self.is_preview() && !cfg!(test) {
                self.listener = Listener::start();
            }
        } else {
            self.listener = None;
        }
    }

    fn song(&self) -> Option<Song> {
        if let Some(t) = self.shown() {
            let album = t.album.as_ref().map_or(String::new(), |a| a.name.clone());
            return Some(Song { id: Some(t.id.clone()), title: t.title.clone(), artist: t.artist_line(), album, secs: t.secs });
        }
        let s = self.external.as_ref()?;
        Some(Song { id: None, title: s.title.clone(), artist: s.artist.clone(), album: s.album.clone(), secs: s.duration })
    }

    /// Fetches what the open panel needs, once per song.
    fn look_up(&mut self) {
        let panel = if self.stage.open { Panel::Lyrics } else { self.panel };
        let Some(song) = self.song().filter(|_| panel != Panel::Next) else { return };
        let key = song.id.clone().unwrap_or_else(|| format!("{}/{}", song.artist, song.title));
        let known = if panel == Panel::Lyrics { &self.lyrics.key } else { &self.credits.key };
        if *known == key {
            return;
        }
        self.panel_scroll.0 = 0;
        let (api, tx, country) = (self.api.clone(), self.tx.clone(), self.country.clone());
        if panel == Panel::Lyrics {
            self.lyrics = Lookup { key: key.clone(), answer: None };
            tokio::spawn(async move {
                let _ = tx.send(Msg::Lyrics(key, api.lyrics(&song, &country).await.map_err(|e| format!("{e:#}"))));
            });
        } else {
            self.credits = Lookup { key: key.clone(), answer: None };
            tokio::spawn(async move {
                let _ = tx.send(Msg::Credits(key, api.credits(&song, &country).await.map_err(|e| format!("{e:#}"))));
            });
        }
    }

    pub fn show_panel(&mut self, panel: Panel) {
        // Opening a panel again retries what went wrong the last time.
        if matches!(self.lyrics.answer, Some(Err(_))) {
            self.lyrics = Lookup::default();
        }
        if self.credits.answer.as_ref().is_some_and(|a| a.as_ref().map_or(true, |c| c.incomplete)) {
            self.credits = Lookup::default();
        }
        self.panel = panel;
        self.panel_scroll.0 = 0;
    }

    fn scroll_panel(&mut self, by: i32) {
        self.panel_scroll = (self.panel_scroll.0 + by, Instant::now());
    }

    /// Updates the spectrum and returns the sound it was made from.
    pub fn update_spectrum(&mut self, bars: usize) -> Vec<f32> {
        let (samples, rate) = match (&self.backend, &self.listener) {
            (Backend::Preview(p), _) if self.playing => (p.scope(), p.sample_rate()),
            (_, Some(l)) => (l.samples(), l.rate),
            _ => (Vec::new(), 0),
        };
        #[cfg(test)]
        let (samples, rate) = self.test_sound.clone().map_or((samples, rate), |s| (s, 48000));
        self.spectrum.update(&samples, rate, bars);
        samples
    }

    /// How many ticks (of 33 ms) may pass between frames: smooth when something moves, idle otherwise.
    pub fn pace(&self) -> u32 {
        match () {
            // Moving things get 60 frames a second, music 30.
            _ if self.motion.busy() => 1,
            _ if self.now_playing && self.playing => 2,
            _ if self.motion.calm => 16,
            _ if self.now_playing || self.starting || self.view().loading => 4,
            _ if self.playing => 8,
            _ => 16,
        }
    }

    // ---- Search -----------------------------------------------------------------------------

    fn query_changed(&mut self) {
        self.suggestions.clear();
        self.search_due = Some(Instant::now() + Duration::from_millis(180));
    }

    fn search_now(&mut self) {
        let q = self.query.trim().to_string();
        if !matches!(&self.view().route, Route::Search(old) if *old != q) {
            return;
        }
        let view = self.view_mut();
        view.route = Route::Search(q.clone());
        view.selected = 0;
        view.scroll = 0;
        view.reloading = true;
        match self.pages.get(&Route::Search(q.clone())) {
            Some((page, true)) => {
                let page = page.clone();
                // Answers to an earlier search must not replace this one.
                self.next_key += 1;
                let key = self.next_key;
                let view = self.view_mut();
                (view.key, view.page, view.loading, view.reloading, view.error) = (key, page, false, false, None);
                self.motion.stir();
            }
            _ => self.reload(),
        }
        if q.is_empty() {
            return;
        }
        let (api, tx, country, query) = (self.api.clone(), self.tx.clone(), self.country.clone(), self.query.clone());
        tokio::spawn(async move {
            if let Ok(list) = api.suggestions(&q, &country).await {
                let _ = tx.send(Msg::Suggestions(query, list));
            }
        });
    }

    // ---- Actions on the selected item -------------------------------------------------------

    fn selected_track(&self) -> Option<Track> {
        if self.now_playing {
            return self.shown().cloned();
        }
        match self.view().page.item(self.view().selected) {
            Some(Item::Track(t)) => Some(t.clone()),
            _ => None,
        }
    }

    /// Opens or plays an entry of the current page.
    pub fn pick(&mut self, index: usize) {
        if matches!(self.view().page.item(index), Some(Item::Card(_))) {
            self.now_playing = false;
        }
        self.view_mut().selected = index;
        self.reveal();
        self.activate();
    }

    pub fn search_for(&mut self, query: &str) {
        self.now_playing = false;
        self.go(Route::Search(String::new()));
        self.typing = true;
        self.query = query.into();
        self.query_changed();
    }

    fn activate(&mut self) {
        let view = self.view();
        let index = view.selected;
        match view.page.item(index) {
            Some(Item::Card(c)) => {
                let id = c.id.clone();
                self.open(match c.kind {
                    Kind::Album => Route::Album(id),
                    Kind::Artist => Route::Artist(id),
                    Kind::Playlist => Route::Playlist(id),
                });
            }
            Some(Item::Track(_)) if view.route == Route::Queue => self.play_index(index),
            Some(Item::Track(_)) => {
                let playlist = if let Route::Playlist(id) = &view.route { Some(id.clone()) } else { None };
                let next = view.page.next.clone();
                if let Some((tracks, i)) = view.page.tracks_around(index) {
                    self.play_queue(tracks, i, playlist);
                    self.queue_rest(next);
                }
            }
            None => {}
        }
    }

    /// Long lists arrive in batches; fetches those not loaded yet so the whole list plays.
    fn queue_rest(&self, mut next: Option<String>) {
        let (api, tx, key) = (self.api.clone(), self.tx.clone(), self.queue_key);
        tokio::spawn(async move {
            // Far more than anyone queues, but it does end.
            for _ in 0..100 {
                let Some(address) = next.take() else { return };
                let Ok((items, after)) = api.more(&address).await else { return };
                next = after;
                if tx.send(Msg::QueueMore(key, items)).is_err() {
                    return;
                }
            }
        });
    }

    fn enqueue(&mut self, next: bool) {
        let Some(track) = self.selected_track() else { return };
        let title = track.title.clone();
        match self.current {
            Some(i) if next => self.queue.insert(i + 1, track),
            _ => self.queue.push(track),
        }
        self.queue_edited();
        self.notify(format!("{title} {}", if next { "plays next" } else { "added to queue" }), false);
    }

    fn remove_selected(&mut self) {
        let selected = self.view().selected;
        match self.view().route.clone() {
            Route::Queue if selected < self.queue.len() => {
                if self.current == Some(selected) {
                    return self.notify("That one is playing now", false);
                }
                self.queue.remove(selected);
                self.current = self.current.map(|c| if selected < c { c - 1 } else { c });
                self.queue_edited();
            }
            Route::Playlist(id) => {
                let Some(track) = self.selected_track() else { return };
                let (api, tx, key) = (self.api.clone(), self.tx.clone(), self.view().key);
                tokio::spawn(async move {
                    let _ = tx.send(match api.remove_from_playlist(&id, &track).await {
                        Ok(()) => Msg::Removed(key, track.entry.unwrap_or_default()),
                        Err(e) => Msg::Problem(format!("{e:#}")),
                    });
                });
            }
            _ => {}
        }
    }

    fn move_in_queue(&mut self, by: i32) {
        let from = self.view().selected;
        let to = from as i32 + by;
        if self.view().route != Route::Queue || to < 0 || to as usize >= self.queue.len() {
            return;
        }
        let to = to as usize;
        self.queue.swap(from, to);
        self.current = self.current.map(|c| if c == from { to } else if c == to { from } else { c });
        self.view_mut().selected = to;
        self.queue_edited();
        self.reveal();
    }

    fn toggle_like(&mut self) {
        if let Some(artist) = self.selected_artist() {
            return self.like(Liking::Artist, artist);
        }
        match self.selected_track() {
            Some(t) => self.like(Liking::Track, Ref { id: t.id, name: t.title }),
            None => self.notify("Only songs and artists can be liked here", false),
        }
    }

    fn likes(&mut self, kind: Liking) -> &mut HashSet<String> {
        if kind == Liking::Artist { &mut self.followed } else { &mut self.liked }
    }

    /// Adds something to the user's collection, or takes it out again.
    fn like(&mut self, kind: Liking, what: Ref) {
        let was = !self.likes(kind).insert(what.id.clone());
        if was {
            self.likes(kind).remove(&what.id);
        }
        self.notify(if was { format!("Removed {} from your {}", what.name, kind.name()) } else { format!("Added {} to your {}", what.name, kind.name()) }, false);
        let (api, tx) = (self.api.clone(), self.tx.clone());
        tokio::spawn(async move {
            if let Err(e) = api.set_liked(kind, &what.id, !was).await {
                let _ = tx.send(Msg::LikeFailed(kind, what.id, was, format!("{e:#}")));
            }
        });
    }

    fn selected_artist(&self) -> Option<Ref> {
        match self.view().page.item(self.view().selected) {
            Some(Item::Card(c)) if !self.now_playing && c.kind == Kind::Artist => Some(Ref { id: c.id.clone(), name: c.title.clone() }),
            _ => None,
        }
    }

    /// Likes the selected artist, or else the one whose page or song this is.
    fn toggle_like_artist(&mut self) {
        let header = self.view().page.header.as_ref().filter(|h| !self.now_playing && h.kind == Kind::Artist);
        let artist = self
            .selected_artist()
            .or_else(|| header.map(|h| Ref { id: h.id.clone(), name: h.title.clone() }))
            .or_else(|| self.selected_track()?.artists.into_iter().next());
        match artist {
            Some(a) => self.like(Liking::Artist, a),
            None => self.notify("Pick an artist or a song first", false),
        }
    }

    fn open_add_to(&mut self) {
        let Some(track) = self.selected_track() else { return };
        self.popup = Some(Popup::AddTo { track, playlists: None, selected: 0 });
        let (api, tx, country) = (self.api.clone(), self.tx.clone(), self.country.clone());
        tokio::spawn(async move {
            let _ = tx.send(Msg::Playlists(api.own_playlists(&country).await.map_err(|e| format!("{e:#}"))));
        });
    }

    /// Plays songs like the selected one, or the one that is playing.
    fn start_radio(&mut self) {
        let Some(track) = self.selected_track() else { return self.notify("Pick a song to start a radio from", false) };
        self.notify(format!("Finding songs like {}", track.title), false);
        let (api, tx, country) = (self.api.clone(), self.tx.clone(), self.country.clone());
        tokio::spawn(async move {
            let _ = tx.send(Msg::Radio(api.radio(&track.id, &country).await.map_err(|e| format!("{e:#}"))));
        });
    }

    fn open_related(&mut self, artist: bool) {
        let Some(track) = self.selected_track() else { return };
        let target = if artist { track.artists.first() } else { track.album.as_ref() };
        if let Some(r) = target {
            self.open(if artist { Route::Artist(r.id.clone()) } else { Route::Album(r.id.clone()) });
        }
    }

    fn toggle_shuffle(&mut self) {
        self.shuffle = !self.shuffle;
        if self.shuffle {
            let from = self.current.map_or(0, |c| c + 1).min(self.queue.len());
            self.queue[from..].shuffle(&mut rand::rng());
            self.queue_edited();
        }
        self.notify(if self.shuffle { "Shuffle on" } else { "Shuffle off" }, false);
    }

    fn cycle_repeat(&mut self) {
        let (repeat, text) = match self.repeat {
            Repeat::Off => (Repeat::All, "Repeating the queue"),
            Repeat::All => (Repeat::One, "Repeating this track"),
            Repeat::One => (Repeat::Off, "Repeat off"),
        };
        self.repeat = repeat;
        self.queue_edited();
        self.notify(text, false);
    }

    // ---- Input ------------------------------------------------------------------------------

    pub fn on_input(&mut self, input: Input) {
        // Mouse movement alone changes nothing on screen.
        if !matches!(input, Input::Mouse(MouseEvent { kind: MouseEventKind::Moved, .. })) {
            self.motion.stir();
        }
        self.stage.touched = Instant::now();
        // Any key skips the opening animation; the key itself still counts.
        if matches!(input, Input::Key(_)) {
            self.hover = None;
            self.motion.skip_splash();
        }
        match input {
            Input::Key(key) if key.kind != KeyEventKind::Release => self.on_key(key),
            Input::Mouse(mouse) => self.on_mouse(mouse),
            Input::Paste(text) if self.typing => {
                self.query.extend(text.chars().filter(|c| !c.is_control()));
                self.query_changed();
            }
            _ => {}
        }
    }

    pub fn on_key(&mut self, key: KeyEvent) {
        if key.modifiers.contains(KeyModifiers::CONTROL) && key.code == KeyCode::Char('c') {
            self.quit = true;
            return;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL) && matches!(key.code, KeyCode::Char('k' | 'p')) {
            return if matches!(self.popup, Some(Popup::Palette { .. })) { self.popup = None } else { self.open_palette() };
        }
        // Ctrl+Alt together is AltGr, which types ordinary characters on many keyboards.
        let command = key.modifiers.contains(KeyModifiers::CONTROL) != key.modifiers.contains(KeyModifiers::ALT);
        if command && matches!(key.code, KeyCode::Char(_)) {
            return;
        }
        if self.popup.is_some() {
            return self.popup_key(key.code);
        }
        // Unlike v, this works while typing too.
        if key.code == KeyCode::F(2) {
            self.typing = false;
            self.now_playing = !self.now_playing;
            return;
        }
        if self.typing {
            return self.typing_key(key.code);
        }
        match key.code {
            KeyCode::Char('q') => self.quit = true,
            KeyCode::Char('?') => self.popup = Some(Popup::Help),
            KeyCode::Char(':') => self.open_palette(),
            KeyCode::Char('z') if self.now_playing && self.stage.open => self.stage.open = false,
            KeyCode::Char('z') => {
                self.now_playing = true;
                self.stage.show(self.stage.scene);
            }
            KeyCode::Char('c') if self.now_playing && self.stage.open => self.stage.show(self.stage.scene.next()),
            KeyCode::Tab | KeyCode::BackTab | KeyCode::Char('l' | 'i') if self.now_playing && self.stage.open => self.stage.open = false,
            KeyCode::Char('/') => {
                if !matches!(self.view().route, Route::Search(_)) {
                    self.go(Route::Search(String::new()));
                }
                self.now_playing = false;
                self.typing = true;
                self.replacing = !self.query.is_empty();
            }
            KeyCode::Char(c @ '1'..='7') => self.go(NAV[c as usize - '1' as usize].1.clone()),
            KeyCode::Tab | KeyCode::BackTab if self.now_playing => {
                let forward = key.code == KeyCode::Tab;
                self.show_panel(match self.panel {
                    Panel::Next if forward => Panel::Lyrics,
                    Panel::Lyrics if forward => Panel::Credits,
                    Panel::Credits if forward => Panel::Next,
                    Panel::Next => Panel::Credits,
                    Panel::Lyrics => Panel::Next,
                    Panel::Credits => Panel::Lyrics,
                });
            }
            KeyCode::Char('l') if self.now_playing => {
                self.show_panel(if self.panel == Panel::Lyrics { Panel::Next } else { Panel::Lyrics });
            }
            KeyCode::Char('i') if self.now_playing => {
                self.show_panel(if self.panel == Panel::Credits { Panel::Next } else { Panel::Credits });
            }
            KeyCode::Down | KeyCode::Char('j') if self.now_playing => self.scroll_panel(1),
            KeyCode::Up | KeyCode::Char('k') if self.now_playing => self.scroll_panel(-1),
            KeyCode::PageDown if self.now_playing => self.scroll_panel(8),
            KeyCode::PageUp if self.now_playing => self.scroll_panel(-8),
            KeyCode::Tab | KeyCode::BackTab => {
                let here = NAV.iter().position(|(_, r)| std::mem::discriminant(r) == std::mem::discriminant(&self.views[0].route));
                let step = if key.code == KeyCode::Tab { 1 } else { NAV.len() - 1 };
                self.go(NAV[(here.unwrap_or(0) + step) % NAV.len()].1.clone());
                self.typing = false;
            }
            KeyCode::Esc | KeyCode::Backspace => self.back(),
            KeyCode::Char('v') if self.now_playing => self.back(),
            KeyCode::Char('v') => self.now_playing = true,
            KeyCode::Char('o') => {
                if let Backend::App(tx) = &self.backend {
                    let _ = tx.send(remote::Command::Show);
                }
            }
            KeyCode::Char('c') if self.now_playing => {
                self.wave = match self.wave {
                    Wave::Bars => Wave::Mirror,
                    Wave::Mirror => Wave::Scope,
                    Wave::Scope => Wave::Bars,
                }
            }
            KeyCode::Char(' ') => self.toggle(),
            KeyCode::Char('n') => self.next(),
            KeyCode::Char('b') => self.previous(),
            KeyCode::Char('.') | KeyCode::Char('>') => self.seek_to(self.live_position() + 10.0),
            KeyCode::Char(',') | KeyCode::Char('<') => self.seek_to(self.live_position() - 10.0),
            KeyCode::Char('+') | KeyCode::Char('=') => self.set_volume(self.volume + 0.05),
            KeyCode::Char('-') => self.set_volume(self.volume - 0.05),
            KeyCode::Char('s') => self.toggle_shuffle(),
            KeyCode::Char('r') => self.cycle_repeat(),
            KeyCode::Char('f') => self.toggle_like(),
            KeyCode::Char('F') => self.toggle_like_artist(),
            KeyCode::Char('p') => self.open_add_to(),
            KeyCode::Char('R') => self.start_radio(),
            KeyCode::Char('A') => self.open_related(true),
            KeyCode::Char('L') => self.open_related(false),
            _ if self.now_playing => {}
            KeyCode::F(5) => {
                self.view_mut().reloading = true;
                self.reload();
            }
            KeyCode::Down | KeyCode::Char('j') => self.move_selection(0, 1),
            KeyCode::Up | KeyCode::Char('k') => self.move_selection(0, -1),
            KeyCode::Right | KeyCode::Char('l') => self.move_selection(1, 0),
            KeyCode::Left | KeyCode::Char('h') => self.move_selection(-1, 0),
            KeyCode::PageDown => self.jump_section(true),
            KeyCode::PageUp => self.jump_section(false),
            KeyCode::Home | KeyCode::Char('g') => {
                self.view_mut().selected = 0;
                self.reveal();
            }
            KeyCode::End | KeyCode::Char('G') => {
                self.view_mut().selected = self.view().page.len().saturating_sub(1);
                self.reveal();
                self.load_more_if_near_end();
            }
            KeyCode::Enter => self.activate(),
            KeyCode::Char('a') => self.enqueue(false),
            KeyCode::Char('e') => self.enqueue(true),
            KeyCode::Char('x') | KeyCode::Delete => self.remove_selected(),
            KeyCode::Char('J') => self.move_in_queue(1),
            KeyCode::Char('K') => self.move_in_queue(-1),
            _ => {}
        }
    }

    fn typing_key(&mut self, code: KeyCode) {
        // Like a selected address in a browser: typing starts over, anything else edits it.
        if std::mem::take(&mut self.replacing) && matches!(code, KeyCode::Char(_) | KeyCode::Backspace | KeyCode::Delete) {
            self.query.clear();
        }
        match code {
            KeyCode::Char(c) => {
                self.query.push(c);
                self.query_changed();
            }
            KeyCode::Backspace => {
                self.query.pop();
                self.query_changed();
            }
            KeyCode::Tab => {
                if let Some(s) = self.suggestions.first().cloned() {
                    self.query = s;
                    self.query_changed();
                }
            }
            KeyCode::Enter | KeyCode::Down => {
                self.typing = false;
                self.search_due = None;
                self.search_now();
            }
            // Straight from the search box to the first artist.
            KeyCode::PageDown => {
                self.typing = false;
                self.search_due = None;
                self.search_now();
                if self.view().loading {
                    self.jump_when_loaded = true;
                } else {
                    self.jump_section(true);
                }
            }
            KeyCode::Esc if self.query.is_empty() => self.typing = false,
            KeyCode::Esc => {
                self.query.clear();
                self.query_changed();
            }
            _ => {}
        }
    }

    fn popup_key(&mut self, code: KeyCode) {
        match (self.popup.take(), code) {
            (None, _) | (Some(Popup::Help), _) | (Some(_), KeyCode::Esc) => {}
            (Some(Popup::Palette { query, selected }), code) => self.palette_key(query, selected, code),
            (Some(Popup::AddTo { track, playlists, mut selected }), code) => {
                let count = playlists.as_ref().map_or(0, Vec::len);
                match code {
                    KeyCode::Down | KeyCode::Char('j') => selected = (selected + 1).min(count),
                    KeyCode::Up | KeyCode::Char('k') => selected = selected.saturating_sub(1),
                    KeyCode::Enter if selected == 0 => {
                        self.popup = Some(Popup::NewPlaylist { track, name: String::new() });
                        return;
                    }
                    KeyCode::Enter => {
                        if let Some(p) = playlists.as_ref().and_then(|l| l.get(selected - 1)) {
                            return self.add_to(p.id.clone(), p.title.clone(), track);
                        }
                    }
                    _ => {}
                }
                self.popup = Some(Popup::AddTo { track, playlists, selected });
            }
            (Some(Popup::NewPlaylist { track, mut name }), code) => {
                match code {
                    KeyCode::Char(c) => name.push(c),
                    KeyCode::Backspace => {
                        name.pop();
                    }
                    KeyCode::Enter if !name.trim().is_empty() => {
                        let (api, tx, name) = (self.api.clone(), self.tx.clone(), name.trim().to_string());
                        tokio::spawn(async move {
                            let result = async {
                                let id = api.create_playlist(&name).await?;
                                api.add_to_playlist(&id, &track.id).await
                            };
                            let _ = tx.send(match result.await {
                                Ok(()) => Msg::Notice(format!("Created {name} with {}", track.title)),
                                Err(e) => Msg::Problem(format!("{e:#}")),
                            });
                        });
                        return;
                    }
                    _ => {}
                }
                self.popup = Some(Popup::NewPlaylist { track, name });
            }
        }
    }

    fn add_to(&mut self, playlist: String, name: String, track: Track) {
        let (api, tx) = (self.api.clone(), self.tx.clone());
        tokio::spawn(async move {
            let _ = tx.send(match api.add_to_playlist(&playlist, &track.id).await {
                Ok(()) => Msg::Notice(format!("Added to {name}")),
                Err(e) => Msg::Problem(format!("{e:#}")),
            });
        });
    }

    /// Follows the mouse along the progress or volume bar. Seeking waits for the button's release.
    fn drag_to(&mut self, x: u16) {
        let Some((area, hit)) = self.drag.clone() else { return };
        let fraction = (x.saturating_sub(area.x) as f64 / area.width.saturating_sub(1).max(1) as f64).min(1.0);
        match hit {
            Hit::Volume => self.set_volume(fraction as f32),
            _ if !self.starting && self.duration > 0.0 => self.scrub = Some(self.duration * fraction),
            _ => {}
        }
    }

    fn on_mouse(&mut self, m: MouseEvent) {
        let at = Position::new(m.column, m.row);
        self.hover = Some(at);
        if let Some(Popup::Palette { query, selected }) = &self.popup {
            let (query, selected) = (query.clone(), *selected);
            match m.kind {
                MouseEventKind::ScrollDown => return self.palette_key(query, selected, KeyCode::Down),
                MouseEventKind::ScrollUp => return self.palette_key(query, selected, KeyCode::Up),
                MouseEventKind::Down(MouseButton::Left) => {
                    let hit = self.hits.iter().rev().find(|(r, _)| r.contains(at));
                    if let Some((_, Hit::Choice(i))) = hit.cloned() {
                        return self.palette_run(&query, i);
                    }
                }
                _ => {}
            }
        }
        match m.kind {
            _ if self.popup.is_some() => {
                if matches!(m.kind, MouseEventKind::Down(_)) {
                    self.popup = None;
                }
            }
            MouseEventKind::ScrollDown | MouseEventKind::ScrollUp => {
                let down = m.kind == MouseEventKind::ScrollDown;
                let over_volume = self.hits.iter().any(|(r, h)| r.contains(at) && matches!(h, Hit::Volume));
                if over_volume {
                    self.set_volume(self.volume + if down { -0.05 } else { 0.05 });
                } else if self.now_playing {
                    self.scroll_panel(if down { 2 } else { -2 });
                } else {
                    self.scroll(if down { 3 } else { -3 });
                }
            }
            MouseEventKind::Drag(MouseButton::Left) => self.drag_to(at.x),
            // Some terminals miss the release outside the window; plain movement means the same.
            MouseEventKind::Up(MouseButton::Left) | MouseEventKind::Moved => {
                self.drag = None;
                if let Some(target) = self.scrub.take() {
                    self.seek_to(target);
                }
            }
            MouseEventKind::Down(MouseButton::Left) => {
                let Some((area, hit)) = self.hits.iter().rev().find(|(r, _)| r.contains(at)).cloned() else { return };
                self.typing = matches!(hit, Hit::SearchBox);
                match hit {
                    Hit::Nav(i) => self.go(NAV[i].1.clone()),
                    Hit::Progress | Hit::Volume => {
                        self.drag = Some((area, hit));
                        self.drag_to(at.x);
                    }
                    Hit::Panel(p) => self.show_panel(p),
                    Hit::SeekTo(t) => self.seek_to(t),
                    Hit::Toggle => self.toggle(),
                    Hit::Next => self.next(),
                    Hit::Previous => self.previous(),
                    Hit::NowPlaying if self.now_playing => self.back(),
                    Hit::NowPlaying => self.now_playing = true,
                    Hit::SearchBox | Hit::Choice(_) => {}
                    Hit::Item(i) => {
                        let double = self.last_click.is_some_and(|(j, t)| i == j && t.elapsed() < Duration::from_millis(450));
                        self.last_click = Some((i, Instant::now()));
                        self.view_mut().selected = i;
                        // Cards open at once; tracks need a double click, so a stray click can't change the music.
                        let card = matches!(self.view().page.item(i), Some(Item::Card(_)));
                        if double || card {
                            self.last_click = None;
                            self.activate();
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{auth::Auth, pages::Section, remote::{Command, Snapshot}};

    fn track(n: u64, album: &str) -> Track {
        Track {
            id: format!("{album}{n}"),
            title: format!("{album} song {n}"),
            artists: vec![],
            album: Some(Ref { id: album.into(), name: album.into() }),
            cover: None,
            secs: 100.0 + n as f64 * 10.0,
            explicit: false,
            hires: false,
            lossless: false,
            number: Some((1, n)),
            popularity: 0.0,
            entry: None,
        }
    }

    /// An app whose playback commands can be inspected. It makes no real requests worth waiting for.
    fn app(queue: Vec<Track>) -> (App, mpsc::Receiver<Command>) {
        let http = reqwest::Client::new();
        let api = Api { auth: std::sync::Arc::new(Auth::logged_out(http.clone())), http: http.clone() };
        let (tx, _) = tokio::sync::mpsc::unbounded_channel();
        let (art, _) = tokio::sync::mpsc::unbounded_channel();
        let (commands, sent) = mpsc::channel();
        let gallery = Gallery::new(http, ratatui_image::picker::Picker::halfblocks(), art);
        let mut app = App::new(api, tx, gallery, Backend::App(commands), "US".into(), true);
        app.go(Route::Home);
        for album in 'a'..='z' {
            let order = (1..20).map(|n| track(n, &album.to_string())).map(|t| (t.id, t.title, t.secs)).collect();
            app.orders.insert(album.to_string(), order);
        }
        app.play_queue(queue, 0, None);
        (app, sent)
    }

    fn report(app: &mut App, t: &Track, position: f64, playing: bool) {
        app.on_remote(remote::Event::Now(Some(Snapshot {
            title: t.title.clone(), playing, position, duration: t.secs, ..Default::default()
        })));
    }

    fn opened(sent: &mpsc::Receiver<Command>) -> Vec<String> {
        sent.try_iter().filter_map(|c| if let Command::Open { order, index, .. } = c { Some(order[index].0.clone()) } else { None }).collect()
    }

    #[tokio::test]
    async fn last_times_song_goes_on_where_it_stopped() {
        let (mut before, _sent) = app(vec![track(1, "a"), track(2, "a"), track(3, "a")]);
        before.next();
        before.position = 42.0;
        before.playing = false;
        before.set_volume(0.3);
        let text = serde_json::to_vec(&before.memory()).unwrap();

        let (mut app, sent) = app(vec![]);
        app.remember(serde_json::from_slice(&text).unwrap());
        assert!(opened(&sent).is_empty(), "nothing plays by itself");
        assert_eq!((app.track().unwrap().id.as_str(), app.live_position(), app.volume), ("a2", 42.0, 0.3));
        // Something paused in Tidal doesn't replace it.
        report(&mut app, &track(9, "z"), 3.0, false);
        assert_eq!(app.track().unwrap().id, "a2");
        app.toggle();
        assert_eq!(opened(&sent), ["a song 2"]);
        report(&mut app, &track(2, "a"), 0.2, true);
        app.tick();
        assert!(matches!(sent.try_iter().last(), Some(Command::Seek(p)) if (p - 42.0).abs() < 0.5));
        // Skipping instead has to start the next song, as Tidal has nothing open.
        app.park(0, 10.0);
        app.next();
        assert_eq!(opened(&sent), ["a song 2"]);
        assert!(app.resume_at.is_none());
    }

    #[tokio::test]
    async fn the_sleep_timer_fades_out_pauses_and_restores_the_volume() {
        let (mut app, sent) = app(vec![track(1, "a")]);
        report(&mut app, &track(1, "a"), 5.0, true);
        app.set_volume(0.8);
        app.sleep_in(Duration::from_secs(10));
        app.tick();
        assert!((app.volume - 0.4).abs() < 0.02, "halfway through the fade");
        assert_eq!(app.chosen_volume(), Some(0.8));
        app.sleep = Some((Instant::now(), Some(0.8)));
        sent.try_iter().count();
        app.tick();
        assert!(!app.playing && matches!(sent.try_recv(), Ok(Command::Pause)));
        app.sleep = Some((Instant::now() - Duration::from_secs(3), Some(0.8)));
        app.tick();
        assert!(app.volume == 0.8 && app.sleep.is_none());
    }

    #[tokio::test]
    async fn a_new_search_replaces_the_old_one() {
        let (mut app, _sent) = app(vec![]);
        let press = |app: &mut App, keys: &[KeyCode]| keys.iter().for_each(|k| app.on_key(KeyEvent::new(*k, KeyModifiers::NONE)));
        let word = |s: &str| s.chars().map(KeyCode::Char).collect::<Vec<_>>();
        press(&mut app, &word("/abba"));
        press(&mut app, &[KeyCode::Enter]);
        press(&mut app, &word("/queen"));
        assert_eq!(app.query, "queen");
        press(&mut app, &[KeyCode::Enter]);
        press(&mut app, &[KeyCode::Char('/'), KeyCode::End]);
        press(&mut app, &word("s"));
        assert_eq!(app.query, "queens");
    }

    #[tokio::test]
    async fn likes_songs_and_artists() {
        let (mut app, _sent) = app(vec![]);
        let artist = |id: &str| Card { kind: Kind::Artist, id: id.into(), title: id.to_uppercase(), subtitle: String::new(), cover: None, release: None };
        let mut song = track(1, "a");
        song.artists = vec![Ref { id: "x".into(), name: "X".into() }];
        let items = vec![Item::Track(song.clone()), Item::Card(artist("y"))];
        app.view_mut().page = Page { sections: vec![Section { items, ..Default::default() }], ..Default::default() };
        let press = |app: &mut App, c| app.on_key(KeyEvent::new(KeyCode::Char(c), KeyModifiers::NONE));
        press(&mut app, 'f');
        press(&mut app, 'F');
        assert!(app.liked.contains(&song.id) && app.followed.contains("x"));
        app.view_mut().selected = 1;
        press(&mut app, 'f');
        assert!(app.followed.contains("y"));
        press(&mut app, 'F');
        assert!(!app.followed.contains("y"));
        // On an artist's page it is about that artist, whatever song is selected.
        app.view_mut().selected = 0;
        app.view_mut().page.header = Some(artist("z"));
        press(&mut app, 'F');
        assert!(app.followed.contains("z") && app.followed.contains("x"));
        app.on_msg(Msg::LikeFailed(Liking::Artist, "z".into(), false, "no".into()));
        assert!(!app.followed.contains("z"));
    }

    #[tokio::test]
    async fn seeks_to_a_typed_time() {
        let (mut app, sent) = app(vec![track(9, "a")]);
        let press = |app: &mut App, code| app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
        let run = |app: &mut App, words: &str| {
            words.chars().for_each(|c| press(app, KeyCode::Char(c)));
            press(app, KeyCode::Enter);
        };
        // While the song is still starting, it goes there as soon as it plays.
        run(&mut app, ":s 1:30");
        assert_eq!(app.resume_at, Some(90.0));
        report(&mut app, &track(9, "a"), 0.1, true);
        app.tick();
        assert!(matches!(sent.try_iter().last(), Some(Command::Seek(p)) if (p - 90.0).abs() < 0.5));
        run(&mut app, ":s 2:34");
        assert!((app.live_position() - 154.0).abs() < 0.5 && app.popup.is_none());
        // Past the end it explains instead of skipping the song.
        run(&mut app, ":s 9:00");
        assert!((app.live_position() - 154.0).abs() < 0.5);
        assert!(matches!(&app.popup, Some(Popup::Palette { query, .. }) if query == "s 9:00"));
    }

    #[tokio::test]
    async fn known_pages_open_at_once_and_refresh_without_moving_the_selection() {
        let (mut app, _sent) = app(vec![]);
        let page = |ids: &[u64]| Page { sections: vec![Section { title: String::new(), items: ids.iter().map(|n| Item::Track(track(*n, "a"))).collect() }], ..Default::default() };
        app.go(Route::Tracks);
        let key = app.view().key;
        app.on_msg(Msg::Page(key, Route::Tracks, Ok(page(&[1, 2, 3]))));
        app.go(Route::Home);
        app.go(Route::Tracks);
        assert!(app.view().page.len() == 3 && !app.view().loading);
        app.view_mut().selected = 1;
        let key = app.view().key;
        app.on_msg(Msg::Page(key, Route::Tracks, Ok(page(&[7, 1, 2, 3]))));
        assert_eq!((app.view().page.len(), app.view().selected), (4, 2));
        // A list that was scrolled further isn't cut back to its first part.
        app.on_msg(Msg::Page(key, Route::Tracks, Ok(page(&[7, 1]))));
        assert_eq!(app.view().page.len(), 4);
        // Unless asked for.
        app.view_mut().reloading = true;
        app.on_msg(Msg::Page(key, Route::Tracks, Ok(page(&[7, 1]))));
        assert_eq!(app.view().page.len(), 2);
    }

    #[tokio::test]
    async fn the_palette_runs_what_was_typed() {
        let (mut app, sent) = app(vec![track(1, "a"), track(5, "b")]);
        opened(&sent);
        let press = |app: &mut App, code| app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
        let run = |app: &mut App, words: &str| {
            app.on_key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL));
            words.chars().for_each(|c| press(app, KeyCode::Char(c)));
            press(app, KeyCode::Enter);
        };
        run(&mut app, "sleep 45");
        assert_eq!(app.sleep_left().unwrap().as_secs().div_ceil(60), 45);
        run(&mut app, "warp");
        assert!(app.now_playing && app.stage.open && app.stage.scene == crate::stage::Scene::Warp);
        press(&mut app, KeyCode::Esc);
        assert!(app.now_playing && !app.stage.open);
        run(&mut app, "b song 5");
        assert_eq!(opened(&sent), ["b song 5"]);
        run(&mut app, "radiohead");
        assert!(app.typing && app.query == "radiohead" && !app.now_playing);
    }

    #[tokio::test]
    async fn a_track_is_started_through_its_place_on_the_album() {
        let (mut app, sent) = app(vec![track(1, "a"), track(7, "b")]);
        opened(&sent);
        app.next();
        let Ok(Command::Open { url, index, .. }) = sent.try_recv() else { panic!("nothing opened") };
        assert_eq!((url.as_str(), index), ("tidal://album/b?play=true", 6));
        // An album that isn't known yet is looked up first, and a late answer is ignored.
        app.play_queue(vec![track(3, "new")], 0, None);
        assert!(opened(&sent).is_empty() && app.starting);
        // Meanwhile Tidal goes on with the previous track, which must not count as the user's choice.
        report(&mut app, &track(1, "a"), 30.0, true);
        assert!(app.starting && app.current == Some(0) && app.external.is_none());
        let order: Order = (1..5).map(|n| track(n, "new")).map(|t| (t.id, t.title, t.secs)).collect();
        app.on_msg(Msg::Order(app.play_id - 1, Ok(("old".into(), order.clone()))));
        assert!(opened(&sent).is_empty());
        app.on_msg(Msg::Order(app.play_id, Ok(("new".into(), order))));
        assert_eq!(opened(&sent), ["new song 3"]);
    }

    #[tokio::test]
    async fn moves_on_when_a_track_ends() {
        let q = vec![track(1, "a"), track(1, "b")];
        let (mut app, sent) = app(q.clone());
        assert_eq!(opened(&sent), ["a song 1"]);
        report(&mut app, &q[0], 50.0, true);
        assert!(opened(&sent).is_empty());
        report(&mut app, &q[0], q[0].secs - 0.3, true);
        assert_eq!((opened(&sent), app.current), (vec!["b song 1".to_string()], Some(1)));
    }

    #[tokio::test]
    async fn lets_tidal_carry_an_album_by_itself() {
        let q = vec![track(1, "a"), track(2, "a")];
        let (mut app, sent) = app(q.clone());
        opened(&sent);
        report(&mut app, &q[0], q[0].secs - 0.3, true);
        report(&mut app, &q[1], 0.1, true);
        assert_eq!((opened(&sent).len(), app.current), (0, Some(1)));
    }

    #[tokio::test]
    async fn a_playlist_is_handed_to_tidal_whole() {
        let q = vec![track(1, "a"), track(5, "b"), track(3, "c")];
        let (mut app, sent) = app(vec![]);
        app.play_queue(q.clone(), 0, Some("a-list".into()));
        app.play_queue(q.clone(), 0, Some("list".into()));
        let urls: Vec<_> = sent.try_iter().filter_map(|c| if let Command::Open { url, .. } = c { Some(url) } else { None }).collect();
        assert_eq!(urls, ["tidal://playlist/a-list?play=true", "tidal://mix/list?play=true"]);
        report(&mut app, &q[0], q[0].secs - 0.3, true);
        report(&mut app, &q[1], 0.1, true);
        app.next();
        assert!(sent.try_iter().all(|c| matches!(c, Command::Next)) && app.current == Some(2));
        // Batches that arrive later extend the queue, unless something else is playing by then.
        app.on_msg(Msg::QueueMore(app.queue_key, vec![Item::Track(track(9, "d"))]));
        app.on_msg(Msg::QueueMore(app.queue_key - 1, vec![Item::Track(track(9, "e"))]));
        assert_eq!(app.queue.len(), 4);
        assert!(app.flows_into(3));
    }

    #[tokio::test]
    async fn stops_instead_of_playing_beyond_the_queue() {
        let q = vec![track(1, "a")];
        let (mut app, sent) = app(q.clone());
        report(&mut app, &q[0], q[0].secs - 0.3, true);
        assert!(sent.try_iter().any(|c| matches!(c, Command::Pause)));
        assert!(!app.playing);
    }

    #[tokio::test]
    async fn returns_to_the_queue_when_tidal_rolls_onto_something_else() {
        let q = vec![track(1, "a"), track(1, "b")];
        let (mut app, sent) = app(q.clone());
        opened(&sent);
        report(&mut app, &q[0], q[0].secs - 1.0, true);
        report(&mut app, &track(2, "a"), 0.2, true);
        assert_eq!((opened(&sent), app.current), (vec!["b song 1".to_string()], Some(1)));
    }

    #[tokio::test]
    async fn respects_a_choice_made_in_the_tidal_app() {
        let q = vec![track(1, "a"), track(1, "b")];
        let (mut app, sent) = app(q.clone());
        opened(&sent);
        report(&mut app, &q[0], 30.0, true);
        let chosen = track(7, "z");
        let now = Snapshot { title: chosen.title.clone(), playing: true, position: 1.0, duration: chosen.secs, in_front: true, ..Default::default() };
        app.on_remote(remote::Event::Now(Some(now)));
        assert!(opened(&sent).is_empty() && app.current.is_none() && app.external.is_some());
        assert!(app.shown().is_none());
        app.on_msg(Msg::Identified("something else".into(), Some(Box::new(track(1, "y")))));
        assert!(app.shown().is_none());
        app.on_msg(Msg::Identified(chosen.title.clone(), Some(Box::new(chosen))));
        assert_eq!(app.shown().unwrap().id, "z7");
    }

    #[tokio::test]
    async fn media_keys_and_blended_endings_stay_with_the_queue() {
        let q = vec![track(1, "a"), track(1, "b"), track(1, "c")];
        let (mut app, sent) = app(q.clone());
        opened(&sent);
        report(&mut app, &q[0], 30.0, true);
        report(&mut app, &track(2, "a"), 0.1, true); // skipped by a media key
        assert_eq!((opened(&sent), app.current), (vec!["b song 1".to_string()], Some(1)));
        report(&mut app, &q[1], q[1].secs - 8.0, true);
        report(&mut app, &track(2, "b"), 0.1, true); // blended into Tidal's next song
        assert_eq!((opened(&sent), app.current), (vec!["c song 1".to_string()], Some(2)));
    }

    #[tokio::test]
    async fn only_the_keys_for_it_touch_the_music() {
        let q = vec![track(1, "a"), track(1, "b")];
        let codes = [KeyCode::Tab, KeyCode::BackTab, KeyCode::Up, KeyCode::Down, KeyCode::Left, KeyCode::Right, KeyCode::PageUp, KeyCode::PageDown, KeyCode::Home, KeyCode::End, KeyCode::Esc]
            .into_iter()
            .chain("vlizc123456?hjkgGofF".chars().map(KeyCode::Char));
        for now_playing in [false, true] {
            for code in codes.clone() {
                let (mut app, sent) = app(q.clone());
                opened(&sent);
                report(&mut app, &q[0], 30.0, true);
                app.now_playing = now_playing;
                app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
                app.tick();
                // This alone makes Tidal pause.
                app.look_up_formats();
                assert!(!app.asking_format, "{code:?}");
                let played = |c: &Command| !matches!(c, Command::Show | Command::Volume(_) | Command::Warm);
                assert!(app.playing && app.current == Some(0) && app.seeking.is_none() && !sent.try_iter().any(|c| played(&c)), "{code:?}");
            }
        }
    }

    #[tokio::test]
    async fn the_song_before_does_not_come_back_while_the_next_one_loads() {
        let old = track(1, "a");
        let (mut app, _sent) = app(vec![old.clone()]);
        report(&mut app, &old, 30.0, true);
        app.play_queue(vec![track(5, "b")], 0, None);
        for playing in [true, false] {
            report(&mut app, &old, 31.0, playing);
            assert!(app.starting && app.shown().unwrap().id == "b5");
        }
        report(&mut app, &track(5, "b"), 0.5, true);
        assert!(!app.starting && app.playing && app.shown().unwrap().id == "b5");
    }

    #[tokio::test]
    async fn a_track_with_another_name_in_tidal_is_still_followed() {
        let q = vec![track(1, "a"), track(1, "b")];
        let (mut app, sent) = app(q);
        opened(&sent);
        app.on_remote(remote::Event::KnownAs("Totally different".into()));
        let now = Snapshot { title: "Totally different".into(), playing: true, position: 5.0, duration: 110.0, ..Default::default() };
        app.on_remote(remote::Event::Now(Some(now)));
        assert!(opened(&sent).is_empty() && app.current == Some(0) && app.playing);
    }

    #[tokio::test]
    async fn editing_the_queue_keeps_the_current_track() {
        let q = vec![track(1, "a"), track(1, "b"), track(1, "c")];
        let (mut app, _sent) = app(q);
        app.play_index(1);
        app.go(Route::Queue);
        app.remove_selected(); // removes "a"
        assert_eq!(app.track().unwrap().id, "b1");
        app.move_in_queue(1);
        assert_eq!((app.track().unwrap().id.as_str(), app.current), ("b1", Some(1)));
    }

    #[tokio::test]
    async fn quick_seeks_become_one_and_old_reports_are_ignored() {
        let q = vec![track(1, "a")];
        let (mut app, sent) = app(q.clone());
        report(&mut app, &q[0], 10.0, true);
        sent.try_iter().count();
        for _ in 0..3 {
            app.seek_to(app.live_position() + 10.0);
            report(&mut app, &q[0], 10.0, true); // Tidal hasn't caught up
        }
        app.tick();
        assert_eq!(sent.try_iter().count(), 0);
        std::thread::sleep(Duration::from_millis(230));
        app.tick();
        let seeks: Vec<_> = sent.try_iter().filter_map(|c| if let Command::Seek(t) = c { Some(t) } else { None }).collect();
        assert!(seeks.len() == 1 && (seeks[0] - 40.0).abs() < 1.0, "{seeks:?}");
        report(&mut app, &q[0], 10.4, true);
        assert!((app.live_position() - 40.0).abs() < 1.0);
        report(&mut app, &q[0], 41.0, true);
        report(&mut app, &q[0], 60.0, true);
        assert!((app.live_position() - 60.0).abs() < 1.0);
    }

    #[tokio::test]
    async fn dragging_the_progress_bar_seeks_on_release() {
        let q = vec![track(1, "a")]; // 110 s
        let (mut app, sent) = app(q.clone());
        report(&mut app, &q[0], 10.0, true);
        app.hits.push((Rect::new(10, 5, 101, 1), Hit::Progress));
        let mouse = |app: &mut App, kind, column| app.on_mouse(MouseEvent { kind, column, row: 5, modifiers: KeyModifiers::NONE });
        mouse(&mut app, MouseEventKind::Down(MouseButton::Left), 20);
        mouse(&mut app, MouseEventKind::Drag(MouseButton::Left), 60);
        report(&mut app, &q[0], 10.2, true);
        assert_eq!(app.live_position(), 55.0);
        mouse(&mut app, MouseEventKind::Up(MouseButton::Left), 60);
        std::thread::sleep(Duration::from_millis(230));
        app.tick();
        assert!(sent.try_iter().any(|c| matches!(c, Command::Seek(t) if (t - 55.0).abs() < 1.0)));
    }

    #[tokio::test]
    async fn keeps_following_when_lengths_differ_a_little() {
        let mut q = vec![track(1, "a"), track(2, "b")];
        q[0].artists = vec![Ref { id: "1".into(), name: "Band".into() }];
        let (mut app, _sent) = app(q.clone());
        let now = |title: &str, artist: &str| Snapshot { title: title.into(), artist: artist.into(), playing: true, position: 5.0, duration: 121.0, in_front: true, ..Default::default() };
        app.on_remote(remote::Event::Now(Some(now("a song 1", "Band"))));
        assert_eq!(app.current, Some(0));
        app.on_remote(remote::Event::Now(Some(now("a song 1", "Someone else"))));
        assert_eq!(app.current, None);
    }

    #[tokio::test]
    async fn page_keys_go_from_section_to_section() {
        let card = |n: usize| Item::Card(Card { kind: Kind::Artist, id: n.to_string(), title: String::new(), subtitle: String::new(), cover: None, release: None });
        let (mut app, _sent) = app(vec![]);
        app.list_area = Rect::new(0, 0, 60, 20);
        app.view_mut().page.sections = vec![
            Section { title: "Tracks".into(), items: (1..9).map(|n| Item::Track(track(n, "a"))).collect() },
            Section { title: "none".into(), items: vec![] },
            Section { title: "Artists".into(), items: (0..5).map(card).collect() },
            Section { title: "Albums".into(), items: (5..20).map(card).collect() },
        ];
        let press = |app: &mut App, code| {
            app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
            app.view().selected
        };
        assert_eq!([(); 2].map(|_| press(&mut app, KeyCode::PageDown)), [8, 13]);
        assert!(press(&mut app, KeyCode::PageDown) > 13); // no more sections, so a screenful
        assert_eq!([(); 3].map(|_| press(&mut app, KeyCode::PageUp)), [13, 8, 0]);
    }

    #[tokio::test]
    async fn later_releases_keep_the_selection() {
        let album = |id: &str, shelf, date: &str| {
            Item::Card(Card { kind: Kind::Album, id: id.into(), title: id.into(), subtitle: String::new(), cover: None, release: Some((shelf, date.into())) })
        };
        let (mut app, _sent) = app(vec![]);
        app.views[0].route = Route::Artist("x".into());
        let key = app.view().key;
        let mut page = Page { sections: (0..7).map(|_| Section::default()).collect(), filling: true, ..Default::default() };
        use crate::model::Shelf;
        page.add_releases(vec![album("s", Shelf::Single, "2020"), album("old", Shelf::Album, "1970")]);
        app.on_msg(Msg::Page(key, app.view().route.clone(), Ok(page)));
        app.view_mut().selected = 1;
        app.on_msg(Msg::More(key, Ok((vec![album("new", Shelf::Album, "1999"), album("l", Shelf::Live, "1980")], None))));
        let ids: Vec<_> = app.view().page.sections.iter().flat_map(|s| &s.items).map(|i| if let Item::Card(c) = i { c.id.as_str() } else { "" }).collect();
        assert_eq!(ids, ["new", "old", "l", "s"]);
        assert_eq!((app.view().selected, app.view().page.filling), (3, false));
    }

    #[test]
    fn lays_out_cards_in_a_grid_after_tracks() {
        let card = |n: usize| Item::Card(Card { kind: Kind::Album, id: n.to_string(), title: String::new(), subtitle: String::new(), cover: None, release: None });
        let page = Page {
            sections: vec![
                Section { title: "T".into(), items: vec![Item::Track(track(1, "a"))] },
                Section { title: "none".into(), items: vec![] },
                Section { title: "A".into(), items: (0..5).map(card).collect() },
            ],
            ..Default::default()
        };
        let expected = [Row::Title(0), Row::Track(0), Row::Gap, Row::Title(2), Row::Cards { first: 1, count: 3 }, Row::Cards { first: 4, count: 2 }];
        assert_eq!(rows(&page, CARD_WIDTH * 3), expected);
    }
}
