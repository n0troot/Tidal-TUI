//! The command palette: everything the player can do, and what's on screen, found by typing.

use crate::{
    app::{App, NAV, Panel, Popup},
    model::{Item, clock},
    stage::Scene,
};
use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use std::time::Duration;

#[derive(Clone, Debug, PartialEq)]
pub enum Act {
    /// The same as pressing this key.
    Key(KeyCode),
    Panel(Panel),
    Scene(Scene),
    /// Stop the music after this many minutes; 0 cancels.
    Sleep(u64),
    /// Open or play an entry of the current page.
    Pick(usize),
    PlayQueued(usize),
    /// Go to this many seconds into the song.
    Seek(f64),
    /// Put this into the palette, to be completed.
    Fill(&'static str),
    Nothing,
    Search,
}

#[derive(Clone, Debug)]
pub struct Entry {
    pub icon: &'static str,
    pub label: String,
    pub hint: String,
    pub act: Act,
}

/// Reads a place in a song: 2:34, 1:02:03, 154, 2m34s, +10, -10 or 50%.
pub fn parse_time(text: &str, now: f64, length: f64) -> Option<f64> {
    let text = text.trim().to_lowercase();
    if let Some(ahead) = text.strip_prefix('+') {
        return Some(now + parse_time(ahead, 0.0, length)?);
    }
    if let Some(back) = text.strip_prefix('-') {
        return Some((now - parse_time(back, 0.0, length)?).max(0.0));
    }
    let number = |s: &str| if s.starts_with(|c: char| c.is_ascii_digit()) { s.parse::<f64>().ok().filter(|n| n.is_finite()) } else { None };
    if let Some(share) = text.strip_suffix('%') {
        return Some(number(share.trim())?.min(100.0) / 100.0 * length);
    }
    let spelled = text.replace(['h', 'm'], ":").replace(' ', "");
    let spelled = spelled.strip_suffix('s').unwrap_or(&spelled);
    // "2m" is two minutes, and so is "2:" while still typing.
    let parts: Vec<&str> = spelled.split(':').collect();
    if parts.len() > 3 || (parts.len() == 1 && text.contains(':')) {
        return None;
    }
    let last = parts.len() - 1;
    parts.iter().enumerate().try_fold(0.0, |total, (i, p)| {
        let n = if i == last && i > 0 && p.is_empty() { 0.0 } else { number(p)? };
        (i == 0 || n < 60.0).then_some(total * 60.0 + n)
    })
}

/// The answer to ":s 2:34".
fn seek_entry(app: &App, query: &str) -> Option<Entry> {
    let query = query.trim_start();
    let rest = query.strip_prefix("seek").or_else(|| query.strip_prefix('s'))?;
    if !rest.starts_with(' ') {
        return None;
    }
    let entry = |label: String, act| Some(Entry { icon: "»", label, hint: String::new(), act });
    let Some((title, length)) = app.playing_title().map(|t| (t, app.duration)) else {
        return entry("Nothing is playing".into(), Act::Nothing);
    };
    if rest.trim().is_empty() {
        return entry(format!("Jump to a time, like 2:34, 90, +15 or 50%  ({} long)", clock(length)), Act::Nothing);
    }
    match parse_time(rest, app.live_position(), length) {
        Some(at) if at < length => entry(format!("Jump to {} in {title}", clock(at)), Act::Seek(at)),
        Some(at) => entry(format!("{} is past the end, the song is {} long", clock(at), clock(length)), Act::Nothing),
        None => entry(format!("\"{}\" isn't a time. Try 2:34, 90, +15 or 50%", rest.trim()), Act::Nothing),
    }
}

/// How well `query` matches: its letters must appear in order. Higher is better.
pub fn score(query: &str, text: &str) -> Option<i32> {
    let text: Vec<char> = text.to_lowercase().chars().collect();
    let (mut at, mut total, mut last) = (0, 0, None);
    for q in query.to_lowercase().chars().filter(|c| !c.is_whitespace()) {
        let start = |i: usize| i == 0 || !text[i - 1].is_alphanumeric();
        let next = last.map(|l: usize| l + 1).filter(|n| text.get(*n) == Some(&q));
        // Best is to carry on a run, then the start of a word, then anywhere.
        let rest = || (at..text.len()).filter(|i| text[*i] == q);
        let found = next.or_else(|| rest().find(|i| start(*i))).or_else(|| rest().next())?;
        total += if next.is_some() { 12 } else { 0 } + if start(found) { 10 } else { 0 } - (found - at).min(6) as i32;
        (at, last) = (found + 1, Some(found));
    }
    Some(total - text.len() as i32 / 8)
}

fn entries(app: &App) -> Vec<Entry> {
    let mut all = Vec::new();
    let mut add = |icon, label: &str, hint: &str, act| all.push(Entry { icon, label: label.into(), hint: hint.into(), act });
    let key = |c| Act::Key(KeyCode::Char(c));
    add("▶", if app.playing { "Pause" } else { "Play" }, "space", key(' '));
    add("▶", "Next song", "n", key('n'));
    add("▶", "Previous song", "b", key('b'));
    add("»", "Seek: jump to a time in the song", "s 2:34", Act::Fill("s "));
    add("∿", "Start radio: songs like this one", "R", key('R'));
    for scene in Scene::ALL {
        add("✦", &format!("Visuals: {}", scene.name()), if scene == app.stage.scene { "z" } else { "" }, Act::Scene(scene));
    }
    add("≡", "Show lyrics", "v l", Act::Panel(Panel::Lyrics));
    add("≡", "Show credits", "v i", Act::Panel(Panel::Credits));
    add("♥", "Add song to or remove from your tracks", "f", key('f'));
    add("♥", "Add artist to or remove from your artists", "F", key('F'));
    add("+", "Add song to a playlist", "p", key('p'));
    add("→", "Go to the song's album", "L", key('L'));
    add("→", "Go to the song's artist", "A", key('A'));
    add("⇄", if app.shuffle { "Turn shuffle off" } else { "Turn shuffle on" }, "s", key('s'));
    add("↻", "Change repeat", "r", key('r'));
    for minutes in [15, 30, 45, 60, 90] {
        add("☾", &format!("Sleep timer: stop in {minutes} minutes"), "", Act::Sleep(minutes));
    }
    if app.sleep_left().is_some() {
        add("☾", "Sleep timer: turn off", "", Act::Sleep(0));
    }
    for (i, (name, _)) in NAV.iter().enumerate() {
        add("→", &format!("Go to {name}"), &(i + 1).to_string(), key((b'1' + i as u8) as char));
    }
    if !app.is_preview() {
        add("□", "Open Tidal's own window", "o", key('o'));
    }
    add("↻", "Refresh this page", "F5", Act::Key(KeyCode::F(5)));
    add("?", "All keys", "?", key('?'));
    add("×", "Quit", "q", key('q'));
    all
}

/// What to list for a query, best first.
pub fn find(app: &App, query: &str) -> Vec<Entry> {
    // It may have been opened with Ctrl+K and then a colon.
    let query = query.strip_prefix(':').unwrap_or(query);
    if let Some(seek) = seek_entry(app, query) {
        return vec![seek];
    }
    let actions = entries(app);
    if query.trim().is_empty() {
        return actions;
    }
    let page = app.view().page.sections.iter().flat_map(|s| &s.items).enumerate().map(|(i, item)| {
        let (icon, label) = match item {
            Item::Track(t) => ("♪", format!("{} · {}", t.title, t.artist_line())),
            Item::Card(c) => ("▣", c.title.clone()),
        };
        Entry { icon, label, hint: "this page".into(), act: Act::Pick(i) }
    });
    let queue = app.queue.iter().enumerate().map(|(i, t)| Entry {
        icon: "♪",
        label: format!("{} · {}", t.title, t.artist_line()),
        hint: "queue".into(),
        act: Act::PlayQueued(i),
    });
    let mut found: Vec<(i32, Entry)> =
        actions.into_iter().chain(page).chain(queue).filter_map(|e| Some((score(query, &e.label)?, e))).collect();
    found.sort_by_key(|(s, _)| -s);
    // Loose matches are noise next to good ones.
    let best = found.first().map_or(0, |f| f.0);
    found.retain(|(s, _)| *s * 2 >= best);
    found.truncate(40);
    let mut found: Vec<Entry> = found.into_iter().map(|f| f.1).collect();
    let search = Entry { icon: "⌕", label: format!("Search Tidal for \"{}\"", query.trim()), hint: String::new(), act: Act::Search };
    // Hardly anything here has that name, so it's probably a search.
    let place = if best < query.chars().filter(|c| !c.is_whitespace()).count() as i32 * 7 { 0 } else { found.len().min(5) };
    found.insert(place, search);
    found
}

impl App {
    pub fn open_palette(&mut self) {
        self.popup = Some(Popup::Palette { query: String::new(), selected: 0 });
    }

    pub fn palette_key(&mut self, mut query: String, mut selected: usize, code: KeyCode) {
        let count = find(self, &query).len();
        match code {
            KeyCode::Down | KeyCode::Tab => selected = (selected + 1) % count.max(1),
            KeyCode::Up | KeyCode::BackTab => selected = (selected + count.max(1) - 1) % count.max(1),
            KeyCode::PageDown => selected = (selected + 8).min(count.saturating_sub(1)),
            KeyCode::PageUp => selected = selected.saturating_sub(8),
            KeyCode::Enter => return self.palette_run(&query, selected),
            KeyCode::Char(c) => {
                query.push(c);
                selected = 0;
            }
            KeyCode::Backspace => {
                query.pop();
                selected = 0;
            }
            _ => {}
        }
        self.popup = Some(Popup::Palette { query, selected });
    }

    pub fn palette_run(&mut self, query: &str, selected: usize) {
        let Some(entry) = find(self, query).into_iter().nth(selected) else { return };
        self.popup = None;
        // Letters are commands here even if the search box was active.
        self.typing = false;
        match entry.act {
            Act::Key(code) => self.on_key(KeyEvent::new(code, KeyModifiers::NONE)),
            Act::Panel(panel) => {
                self.now_playing = true;
                self.stage.open = false;
                self.show_panel(panel);
            }
            Act::Scene(scene) => {
                self.now_playing = true;
                self.stage.show(scene);
            }
            Act::Sleep(minutes) => self.sleep_in(Duration::from_secs(minutes * 60)),
            Act::Pick(i) => self.pick(i),
            Act::PlayQueued(i) => self.play_index(i),
            Act::Seek(at) => self.jump_to(at),
            Act::Fill(text) => self.popup = Some(Popup::Palette { query: text.into(), selected: 0 }),
            Act::Nothing => self.popup = Some(Popup::Palette { query: query.into(), selected }),
            Act::Search => self.search_for(query.trim()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_time, score};

    #[test]
    fn reads_times_the_way_people_write_them() {
        let at = |s| parse_time(s, 100.0, 300.0);
        for (text, secs) in [("2:34", 154.0), ("154", 154.0), ("0:05", 5.0), ("1:02:03", 3723.0), ("2m34s", 154.0), ("2m", 120.0), ("90s", 90.0),
            ("2:", 120.0), ("+15", 115.0), ("-1:30", 10.0), ("-500", 0.0), ("50%", 150.0), (" 2:34 ", 154.0), ("1.5", 1.5)] {
            assert_eq!(at(text), Some(secs), "{text}");
        }
        for text in ["", "abc", "2:75", "1:2:3:4", ":", "%", "+", "nan", "inf", "2:x"] {
            assert_eq!(at(text), None, "{text}");
        }
    }

    #[test]
    fn finds_by_initials_and_prefers_whole_words() {
        assert!(score("xyz", "Next song").is_none());
        assert!(score("", "Next song").is_some());
        assert!(score("ns", "Next song").unwrap() > score("ns", "Consider").unwrap());
        assert!(score("sleep 30", "Sleep timer: stop in 30 minutes").unwrap() > score("sleep 30", "Sleep timer: stop in 90 minutes 3 0").unwrap());
        assert!(score("lyr", "Show lyrics").unwrap() > score("lyr", "Lately, your room").unwrap());
        assert!(score("שלום", "שלום עולם").is_some());
    }
}
