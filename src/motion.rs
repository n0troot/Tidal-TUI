//! Animation: timing, easing and effects applied to what has already been drawn.

use crate::{art::rgb, model::Rgb};
use ratatui::{
    buffer::{Buffer, CellDiffOption},
    layout::Rect,
    style::{Color, Style},
};
use unicode_width::{UnicodeWidthChar, UnicodeWidthStr};
use std::time::{Duration, Instant};

pub const BASE: Rgb = (9, 9, 12);
const SPLASH: f32 = 0.6;

pub fn mix(a: Rgb, b: Rgb, t: f32) -> Rgb {
    let f = |x: u8, y: u8| (x as f32 + (y as f32 - x as f32) * t.clamp(0.0, 1.0)).round() as u8;
    (f(a.0, b.0), f(a.1, b.1), f(a.2, b.2))
}

/// Starts fast and settles gently.
pub fn ease(t: f32) -> f32 {
    1.0 - (1.0 - t.clamp(0.0, 1.0)).powi(3)
}

/// Rotates a colour around the colour wheel by `turn` (1.0 is all the way round).
pub fn hue_shift(c: Rgb, turn: f32) -> Rgb {
    let (sin, cos) = (turn * std::f32::consts::TAU).sin_cos();
    let (r, g, b) = (c.0 as f32, c.1 as f32, c.2 as f32);
    let (even, skew) = ((1.0 - cos) / 3.0, sin / 3f32.sqrt());
    let row = |x: f32, y: f32, z: f32| (x * (cos + even) + y * (even - skew) + z * (even + skew)).clamp(0.0, 255.0) as u8;
    (row(r, g, b), row(g, b, r), row(b, r, g))
}

pub struct Motion {
    /// Movement switched off, for slow connections or by preference.
    pub calm: bool,
    born: Instant,
    last: Instant,
    accent: [f32; 3],
    tint: [f32; 3],
    /// Highlighted menu row, gliding between entries.
    pub nav: f32,
    pub scroll: f32,
    lyric: f32,
    scroll_view: u64,
    /// The frame around the selected card, as x, y, width and height, and the page it is on.
    focus: (u64, [f32; 4]),
    /// Height of a page's heading, and the page.
    heading: (u64, f32),
    selected: (u64, usize, Instant),
    track: (String, Instant),
    popup: Option<Instant>,
    now_playing: Option<Instant>,
    /// Bass level right now, 0 to 1.
    pub pulse: f32,
    busy_until: Instant,
    choice: std::cell::RefCell<(String, usize, Instant)>,
    /// When something endless on screen moves next. Set while drawing.
    wake: std::cell::Cell<Option<Instant>>,
}

fn glide(from: &mut f32, to: f32, amount: f32) {
    *from += (to - *from) * amount;
    if (to - *from).abs() < 0.02 {
        *from = to;
    }
}

fn floats(c: Rgb) -> [f32; 3] {
    [c.0 as f32, c.1 as f32, c.2 as f32]
}

impl Motion {
    pub fn new(calm: bool, accent: Rgb) -> Self {
        let now = Instant::now();
        Self {
            calm,
            born: now,
            last: now,
            accent: floats(accent),
            tint: floats((34, 34, 44)),
            nav: 0.0,
            scroll: 0.0,
            lyric: 0.0,
            scroll_view: 0,
            focus: (0, [0.0; 4]),
            heading: (0, 0.0),
            selected: (0, 0, now),
            track: (String::new(), now),
            popup: None,
            now_playing: None,
            pulse: 0.0,
            busy_until: now + Duration::from_secs_f32(SPLASH + 0.5),
            choice: std::cell::RefCell::new((String::new(), 0, now)),
            wake: std::cell::Cell::new(None),
        }
    }

    /// Something changed on screen: draw at full speed for a moment.
    pub fn stir(&mut self) {
        self.busy_until = self.busy_until.max(Instant::now() + Duration::from_millis(900));
    }

    pub fn busy(&self) -> bool {
        let now = Instant::now();
        !self.calm && (now < self.busy_until || self.wake.get().is_some_and(|w| w <= now))
    }

    /// Asks for a frame in this many seconds, for something that has to move then.
    pub fn wake_in(&self, secs: f32) {
        let at = Instant::now() + Duration::from_secs_f32(secs.clamp(0.0, 60.0));
        self.wake.set(Some(self.wake.get().map_or(at, |w| w.min(at))));
    }

    /// Seconds since this entry of the command palette was chosen.
    pub fn choice_age(&self, query: &str, entry: usize) -> f32 {
        let mut choice = self.choice.borrow_mut();
        if choice.0 != query || choice.1 != entry {
            *choice = (query.into(), entry, Instant::now());
        }
        self.age(choice.2)
    }

    /// Seconds since the selection last moved.
    pub fn since_selected(&self) -> f32 {
        self.age(self.selected.2)
    }

    /// A band of light that crosses a line of text now and then. In between the screen can rest.
    pub fn shine(&self, buf: &mut Buffer, area: Rect, color: Rgb) {
        const EVERY: f32 = 3.4;
        const SPEED: f32 = 26.0;
        const EDGE: f32 = 10.0;
        let time = self.time() % EVERY;
        let crossing = (area.width as f32 + 2.0 * EDGE) / SPEED;
        let center = (!self.calm && time < crossing).then_some(time * SPEED - EDGE);
        self.wake_in(if center.is_some() { 0.0 } else { EVERY - time });
        shine(buf, area, color, center);
    }

    /// The part of a text to show in `width` columns: all of it if it fits, and otherwise it
    /// scrolls through, resting at its start. `age` is how long it has been there.
    pub fn roll(&self, text: &str, width: usize, age: f32) -> String {
        const SPEED: f32 = 7.0;
        // A whole number of steps, so that all texts on screen move at the same moments.
        const REST: f32 = 11.0 / SPEED;
        const GAP: &str = "    ";
        let long = text.width();
        if long <= width || self.calm || width < 4 {
            return fit(text, width);
        }
        let total = long + GAP.len();
        let phase = age.max(0.0) % (REST + total as f32 / SPEED);
        let moved = (phase - REST) * SPEED;
        if moved < 1.0 {
            self.wake_in(REST + 1.0 / SPEED - phase);
            return fit(text, width);
        }
        self.wake_in((moved.floor() + 1.0 - moved) / SPEED);
        let (from, mut at, mut used, mut out) = (moved as usize, 0, 0, String::new());
        for c in text.chars().chain(GAP.chars()).chain(text.chars()) {
            let w = c.width().unwrap_or(0);
            at += w;
            if at <= from {
                continue;
            }
            // Half of a wide character has already left.
            let w = if used == 0 && at - w < from { out.push(' '); at - from } else { out.push(c); w };
            used += w;
            if used >= width {
                if used > width {
                    out.pop();
                    out.push(' ');
                }
                break;
            }
        }
        out
    }

    /// Seconds since start, for endless movement. Stands still in calm mode.
    pub fn time(&self) -> f32 {
        if self.calm { 0.0 } else { self.born.elapsed().as_secs_f32() }
    }

    /// Seconds since `t`. In calm mode everything has long finished.
    pub fn age(&self, t: Instant) -> f32 {
        if self.calm { 99.0 } else { t.elapsed().as_secs_f32() }
    }

    pub fn splash(&self) -> Option<f32> {
        let t = self.age(self.born);
        (t < SPLASH).then_some(t / SPLASH)
    }

    pub fn skip_splash(&mut self) -> bool {
        let showing = self.splash().is_some();
        if showing {
            self.born -= Duration::from_secs_f32(SPLASH);
        }
        showing
    }

    /// Advances to the next frame. Returns the accent colour to draw with.
    pub fn step(&mut self, accent: Rgb, tint: Rgb, nav: f32, bass: f32) -> Rgb {
        self.wake.set(None);
        let dt = self.last.elapsed().as_secs_f32().min(0.3);
        self.last = Instant::now();
        let speed = |rate: f32| if self.calm { 1.0 } else { 1.0 - (-dt * rate).exp() };
        let (slow, fast) = (speed(4.0), speed(18.0));
        for i in 0..3 {
            glide(&mut self.accent[i], floats(accent)[i], slow);
            glide(&mut self.tint[i], floats(tint)[i], slow);
        }
        glide(&mut self.nav, nav, fast);
        // The pulse hits at once and fades out.
        self.pulse = if self.calm { 0.0 } else { bass.max(self.pulse * (-dt * 7.0).exp()) };
        let a = self.accent.map(|v| v.round() as u8);
        (a[0], a[1], a[2])
    }

    pub fn tint(&self) -> Rgb {
        let t = self.tint.map(|v| v.round() as u8);
        (t[0], t[1], t[2])
    }

    /// The scroll offset to draw, easing towards `target` within one view.
    pub fn scroll_to(&mut self, view: u64, target: u16, instant: bool) -> u16 {
        if self.calm || instant || self.scroll_view != view {
            self.scroll = target as f32;
            self.scroll_view = view;
        } else {
            glide(&mut self.scroll, target as f32, 0.4);
            if (self.scroll - target as f32).abs() < 0.5 {
                self.scroll = target as f32;
            }
        }
        self.scroll.round() as u16
    }

    /// The frame around the selected card, gliding from the one selected before.
    pub fn focus_to(&mut self, view: u64, target: [f32; 4]) -> [f32; 4] {
        if self.calm || self.focus.0 != view {
            self.focus = (view, target);
        } else {
            for (from, to) in self.focus.1.iter_mut().zip(target) {
                glide(from, to, 0.34);
            }
            if self.focus.1 != target {
                self.busy_until = self.busy_until.max(Instant::now() + Duration::from_millis(100));
            }
        }
        self.focus.1
    }

    /// The height of a page's heading, which folds away smoothly.
    pub fn heading_to(&mut self, view: u64, target: u16) -> u16 {
        if self.calm || self.heading.0 != view {
            self.heading = (view, target as f32);
        } else {
            glide(&mut self.heading.1, target as f32, 0.4);
            if (self.heading.1 - target as f32).abs() < 0.5 {
                self.heading.1 = target as f32;
            } else {
                self.busy_until = self.busy_until.max(Instant::now() + Duration::from_millis(100));
            }
        }
        self.heading.1.round() as u16
    }

    /// The lyrics' offset, following the song smoothly.
    pub fn lyric_to(&mut self, target: f32) -> i32 {
        // Far away means a seek or another song, where gliding would only blur past.
        if self.calm || (self.lyric - target).abs() > 25.0 {
            self.lyric = target;
        } else {
            glide(&mut self.lyric, target, 0.16);
        }
        self.lyric.round() as i32
    }

    pub fn selected_age(&mut self, view: u64, item: usize) -> f32 {
        if (self.selected.0, self.selected.1) != (view, item) {
            self.selected = (view, item, Instant::now());
        }
        self.age(self.selected.2)
    }

    pub fn track_age(&mut self, title: &str) -> f32 {
        if self.track.0 != title {
            self.track = (title.into(), Instant::now());
            self.stir();
        }
        self.age(self.track.1)
    }

    pub fn popup_age(&mut self, open: bool) -> f32 {
        if !open {
            self.popup = None;
            return 99.0;
        }
        let since = *self.popup.get_or_insert_with(Instant::now);
        self.age(since)
    }

    pub fn now_playing_age(&mut self, open: bool) -> f32 {
        if !open {
            self.now_playing = None;
            return 99.0;
        }
        let since = *self.now_playing.get_or_insert_with(Instant::now);
        self.age(since)
    }
}

/// How far row `row` of a cascading page has appeared, 0 to 1.
pub fn cascade(age: f32, row: u16) -> f32 {
    ease((age - row as f32 * 0.012) / 0.28)
}

fn dim(c: Color, p: f32) -> Color {
    if let Color::Rgb(r, g, b) = c { rgb(mix(BASE, (r, g, b), p)) } else { c }
}

/// Fades cells in, with `progress` choosing how far along each one is.
fn fade(buf: &mut Buffer, area: Rect, progress: impl Fn(u16, u16) -> f32) {
    let area = area.intersection(buf.area);
    for y in area.y..area.bottom() {
        for x in area.x..area.right() {
            let p = progress(x, y);
            let cell = &mut buf[(x, y)];
            // Cells that carry a pixel image can't be faded.
            if p < 1.0 && cell.diff_option == CellDiffOption::None {
                cell.fg = dim(cell.fg, p);
                cell.bg = dim(cell.bg, p);
            }
        }
    }
}

/// Rows appear one after another from the top, each sweeping slightly rightwards.
pub fn reveal(buf: &mut Buffer, area: Rect, age: f32) {
    if age < 2.0 {
        fade(buf, area, |x, y| cascade(age - (x - area.x) as f32 * 0.0012, y - area.y));
    }
}

/// The screen opens outwards from a point.
pub fn bloom(buf: &mut Buffer, area: Rect, from: (u16, u16), age: f32) {
    if age < 1.5 {
        fade(buf, area, |x, y| {
            let (dx, dy) = (x as f32 - from.0 as f32, (y as f32 - from.1 as f32) * 2.0);
            ease((age - (dx * dx + dy * dy).sqrt() * 0.0045) / 0.3)
        });
    }
}

fn shine(buf: &mut Buffer, area: Rect, color: Rgb, center: Option<f32>) {
    let area = area.intersection(buf.area);
    for x in area.x..area.right() {
        let glow = center.map_or(0.0, |c| (-(((x - area.x) as f32 - c) / 4.0).powi(2)).exp());
        buf[(x, area.y)].fg = rgb(mix(color, (255, 255, 255), glow * 0.85));
    }
}

/// Placeholder shapes with a soft diagonal shimmer, shown while a page loads.
pub fn shimmer(buf: &mut Buffer, shape: Rect, time: f32) {
    let shape = shape.intersection(buf.area);
    for y in shape.y..shape.bottom() {
        for x in shape.x..shape.right() {
            let d = ((x as f32 + y as f32 * 2.0 - time * 70.0).rem_euclid(110.0) - 55.0) / 14.0;
            let light = if time == 0.0 { 0.3 } else { (-d * d).exp() };
            buf[(x, y)].set_bg(rgb(mix((20, 20, 26), (46, 46, 58), light)));
        }
    }
}

/// Text that resolves out of random symbols, left to right.
pub fn decode(text: &str, age: f32, time: f32) -> String {
    const NOISE: [char; 12] = ['▓', '▒', '░', '/', '\\', '<', '>', '=', '+', '*', '#', '%'];
    text.chars()
        .enumerate()
        .map(|(i, c)| {
            let settled = age > 0.1 + i as f32 * 0.022;
            if settled || !c.is_ascii_alphanumeric() {
                return c;
            }
            let seed = (i as u32).wrapping_mul(7919).wrapping_add((time * 24.0) as u32).wrapping_mul(2_654_435_761);
            NOISE[(seed >> 16) as usize % NOISE.len()]
        })
        .collect()
}

/// Shortens text to `width` columns, counting wide characters properly.
pub fn fit(s: &str, width: usize) -> String {
    if s.width() <= width {
        return s.to_string();
    }
    let (mut out, mut used) = (String::new(), 0);
    for c in s.chars() {
        let w = c.width().unwrap_or(0);
        if used + w + 1 > width {
            break;
        }
        used += w;
        out.push(c);
    }
    if width > 0 { out + "…" } else { out }
}

/// Three tiny dancing bars, marking the track that is playing.
pub fn equaliser(time: f32) -> String {
    const LEVELS: [char; 7] = ['▁', '▂', '▃', '▄', '▅', '▆', '▇'];
    let level = |speed: f32, offset: f32| ((time * speed + offset).sin() * 0.5 + 0.5) * 6.0;
    [level(7.3, 0.0), level(9.1, 2.0), level(6.1, 4.0)].iter().map(|l| LEVELS[*l as usize]).collect()
}

pub fn spinner(time: f32) -> char {
    ['⠋', '⠙', '⠹', '⠸', '⠼', '⠴', '⠦', '⠧', '⠇', '⠏'][(time * 14.0) as usize % 10]
}

/// Slow drifting light in the album's colours, with a glow around the cover that follows the bass.
pub fn aurora(buf: &mut Buffer, area: Rect, cover: Rect, tint: Rgb, accent: Rgb, time: f32, pulse: f32) {
    // Colours move in small steps so that only part of the screen changes per frame.
    let t = (time * 10.0).floor() / 10.0;
    let pulse = (pulse * 12.0).round() / 12.0;
    let other = hue_shift(accent, 0.12);
    let (w, h) = (area.width.max(1) as f32, area.height.max(1) as f32);
    let blobs = [
        (0.55 + 0.38 * (t * 0.23).sin(), 0.20 + 0.16 * (t * 0.31).cos(), 0.24, accent),
        (0.45 + 0.42 * (t * 0.17 + 2.0).cos(), 0.38 + 0.20 * (t * 0.27).sin(), 0.20, other),
        (0.75 + 0.22 * (t * 0.13 + 4.0).sin(), 0.10 + 0.10 * (t * 0.19).sin(), 0.30, tint),
    ];
    let (cx, cy) = (cover.x as f32 + cover.width as f32 / 2.0, cover.y as f32 + cover.height as f32 / 2.0);
    for y in 0..area.height {
        let v = y as f32 / h;
        for x in (0..area.width).step_by(2) {
            let u = x as f32 / w;
            let mut c = mix(mix(BASE, tint, 0.6), BASE, v * 1.3);
            for (bx, by, strength, color) in blobs {
                let (dx, dy) = ((u - bx) * 1.6, v - by);
                c = mix(c, color, strength * (-(dx * dx + dy * dy) * 9.0).exp());
            }
            // Distance from the edge of the cover; rows count double as cells are tall.
            let dx = (((area.x + x) as f32 - cx).abs() - cover.width as f32 / 2.0).max(0.0);
            let dy = (((area.y + y) as f32 - cy).abs() - cover.height as f32 / 2.0).max(0.0) * 2.0;
            let halo = (-(dx * dx + dy * dy).sqrt() / (4.0 + 5.0 * pulse)).exp();
            c = mix(c, accent, halo * (0.10 + 0.42 * pulse));
            let c = rgb((c.0 & !1, c.1 & !1, c.2 & !1));
            for x in [x, x + 1] {
                if x < area.width {
                    buf[(area.x + x, area.y + y)].set_bg(c);
                }
            }
        }
    }
}

/// The four diamonds of the Tidal mark falling into place. `t` runs from 0 to 1.
pub fn splash(buf: &mut Buffer, area: Rect, accent: Rgb, t: f32) {
    let size = 5i32; // half a diamond, in half-rows
    let (cx, cy) = ((area.x + area.width / 2) as i32, (area.y + area.height / 2) as i32 * 2 - 6);
    let leaving = ((t - 0.82) / 0.18).clamp(0.0, 1.0);
    let spots = [(-2, 0), (0, 0), (2, 0), (0, 2)];
    let mut pixels = std::collections::HashMap::new();
    for (i, (dx, dy)) in spots.into_iter().enumerate() {
        let p = ease((t - i as f32 * 0.09) / 0.34);
        if p <= 0.0 {
            continue;
        }
        let (x0, y0) = (cx + dx * size, cy + dy * size / 2 * 2 - ((1.0 - p) * 14.0) as i32);
        let color = mix(BASE, mix(accent, (255, 255, 255), (1.0 - p) * 0.8), p * (1.0 - leaving));
        for y in -size..=size {
            let reach = size - y.abs();
            for x in -reach..reach.max(1) {
                pixels.insert((x0 + x, y0 + y), color);
            }
        }
    }
    let inside = |x: i32, y: i32| {
        x >= area.x as i32 && x < area.right() as i32 && y >= area.y as i32 && y < area.bottom() as i32
    };
    for &(x, y) in pixels.keys() {
        let row = y.div_euclid(2);
        if inside(x, row) {
            let other = |half: i32| pixels.get(&(x, row * 2 + half)).copied().unwrap_or(BASE);
            buf[(x as u16, row as u16)].set_symbol("▀").set_fg(rgb(other(0))).set_bg(rgb(other(1)));
        }
    }
    let name = decode("T I D A L", (t - 0.3) * 1.2, t * 1.5);
    let (x, y) = (cx - 4, cy / 2 + 12);
    if t > 0.3 && inside(x, y) && inside(x + 9, y) {
        let color = mix(BASE, (238, 238, 243), ((t - 0.3) * 6.0).min(1.0) * (1.0 - leaving));
        buf.set_string(x as u16, y as u16, name, Style::new().fg(rgb(color)).bold());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decoded_text_settles_on_the_original() {
        assert_eq!(decode("One More Time", 9.0, 9.0), "One More Time");
        let early = decode("One More Time", 0.0, 0.5);
        assert_ne!(early, "One More Time");
        assert_eq!(early.chars().count(), 13);
        assert_eq!(decode("שלום", 0.0, 0.0), "שלום");
    }

    #[test]
    fn long_text_rolls_through_its_space() {
        let m = Motion::new(false, (0, 0, 0));
        assert_eq!(m.roll("abc", 5, 50.0), "abc");
        assert!(m.wake.get().is_none());
        assert_eq!(m.roll("abcdefgh", 5, 1.0), "abcd…");
        assert!(m.wake.get().is_some());
        assert_eq!(m.roll("abcdefgh", 5, 1.6 + 2.5 / 7.0), "cdefg");
        assert_eq!(m.roll("abcdefgh", 5, 1.6 + 9.5 / 7.0), "   ab");
        for text in ["Emerson, Lake & Palmer", "日本語のとても長い名前", "שלום עולם ארוך מאוד", "e\u{301}e\u{301}e\u{301}e\u{301}e\u{301}e\u{301}e\u{301}"] {
            for i in 0..300 {
                assert!(m.roll(text, 6, i as f32 * 0.05).width() <= 6);
            }
        }
        assert_eq!(Motion::new(true, (0, 0, 0)).roll("abcdefgh", 5, 3.0), "abcd…");
    }

    #[test]
    fn light_crosses_at_full_speed_and_then_rests() {
        let mut m = Motion::new(false, (0, 0, 0));
        let mut buf = Buffer::empty(Rect::new(0, 0, 30, 1));
        let mut wakes = |secs: f32| {
            m.born = Instant::now() - Duration::from_secs_f32(3.4 + secs);
            m.busy_until = m.born;
            m.wake.set(None);
            m.shine(&mut buf, Rect::new(0, 0, 18, 1), (9, 9, 9));
            m.busy()
        };
        assert!(wakes(0.1) && wakes(1.0) && !wakes(2.0));
    }

    #[test]
    fn effects_stay_inside_any_area() {
        for (w, h) in [(1, 1), (7, 3), (70, 18), (250, 70)] {
            let area = Rect::new(0, 0, w, h);
            let mut buf = Buffer::empty(area);
            for t in [0.0, 0.3, 0.7, 1.0] {
                splash(&mut buf, area, (0, 255, 255), t);
                aurora(&mut buf, area, Rect::new(4, 2, 30, 15), (40, 50, 70), (250, 180, 90), t * 50.0, t);
                shimmer(&mut buf, Rect::new(2, 2, 300, 90), t);
                shine(&mut buf, Rect::new(0, 0, 300, 1), (1, 2, 3), Some(t));
                reveal(&mut buf, area, t);
                bloom(&mut buf, area, (5, 5), t);
            }
        }
    }

    #[test]
    fn hue_shift_moves_red_to_green() {
        let (r, g, b) = hue_shift((255, 0, 0), 1.0 / 3.0);
        assert!(g > 250 && r < 5 && b < 5);
    }
}
