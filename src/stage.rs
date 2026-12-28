//! The full-screen visual mode: scenes drawn in half-cell pixels that move with the music.

use crate::{
    art::rgb,
    letters::Sharp,
    model::Rgb,
    motion::{BASE, ease, hue_shift, mix},
};
use ab_glyph::{Font, FontVec, ScaleFont};
use ratatui::{
    buffer::{Buffer, CellDiffOption},
    layout::Rect,
};
use std::{
    collections::VecDeque,
    f32::consts::{PI, TAU},
    time::Instant,
};

pub const BANDS: usize = 64;
const RIDGES: usize = 17;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Scene {
    Ring,
    Nebula,
    Warp,
    Ridges,
}

impl Scene {
    pub const ALL: [Scene; 4] = [Scene::Ring, Scene::Nebula, Scene::Warp, Scene::Ridges];

    pub fn name(self) -> &'static str {
        match self {
            Scene::Ring => "Ring",
            Scene::Nebula => "Nebula",
            Scene::Warp => "Warp",
            Scene::Ridges => "Ridges",
        }
    }
    pub fn next(self) -> Self {
        let i = Self::ALL.iter().position(|s| *s == self).unwrap_or(0);
        Self::ALL[(i + 1) % Self::ALL.len()]
    }
}

pub struct Stage {
    pub open: bool,
    pub scene: Scene,
    /// When the scene last changed, for its entrance.
    pub since: Instant,
    /// When the user last did something, as the controls hide after a while.
    pub touched: Instant,
    /// Runs like time, but faster while the music is strong.
    flow: f32,
    last: Instant,
    /// Recent spectra, newest first.
    history: VecDeque<Vec<f32>>,
    pushed: Instant,
    pub letters: Letters,
    pub sharp: Sharp,
}

impl Stage {
    pub fn new() -> Self {
        let now = Instant::now();
        Self {
            open: false,
            scene: Scene::Ring,
            since: now,
            touched: now,
            flow: 0.0,
            last: now,
            history: VecDeque::new(),
            pushed: now,
            letters: Letters::default(),
            sharp: Sharp::default(),
        }
    }

    pub fn show(&mut self, scene: Scene) {
        (self.open, self.scene) = (true, scene);
        (self.since, self.touched) = (Instant::now(), Instant::now());
    }

    /// Moves on to the next frame.
    pub fn step(&mut self, bars: &[f32], pulse: f32, still: bool) {
        let dt = self.last.elapsed().as_secs_f32().min(0.2);
        self.last = Instant::now();
        if still {
            return;
        }
        let level = bars.iter().sum::<f32>() / bars.len().max(1) as f32;
        self.flow += dt * (0.25 + 1.3 * level + 1.6 * pulse);
        if self.pushed.elapsed().as_millis() >= 60 || self.history.is_empty() {
            self.pushed = Instant::now();
            self.history.push_front(bars.to_vec());
            self.history.truncate(RIDGES);
        }
    }

    pub fn paint(&self, canvas: &mut Canvas, look: &Look) {
        match self.scene {
            Scene::Ring => ring(canvas, look, self.flow),
            Scene::Nebula => nebula(canvas, look, self.flow),
            Scene::Warp => warp(canvas, look, self.flow),
            Scene::Ridges => ridges(canvas, look, &self.history),
        }
    }
}

/// What the scenes are drawn from.
pub struct Look<'a> {
    pub accent: Rgb,
    pub tint: Rgb,
    pub bars: &'a [f32],
    pub pulse: f32,
    /// The ring's centre and radius in pixels.
    pub ring: (f32, f32, f32),
}

/// Pixels that are as wide as a character and half as tall, so roughly square.
pub struct Canvas {
    pub w: usize,
    pub h: usize,
    px: Vec<Rgb>,
}

impl Canvas {
    pub fn new(area: Rect) -> Self {
        let (w, h) = (area.width as usize, area.height as usize * 2);
        Self { w, h, px: vec![BASE; w * h] }
    }

    pub fn each(&mut self, color: impl Fn(f32, f32) -> Rgb) {
        for (i, p) in self.px.iter_mut().enumerate() {
            *p = color((i % self.w) as f32 + 0.5, (i / self.w) as f32 + 0.5);
        }
    }

    /// Mixes a colour into one pixel. Outside the canvas nothing happens.
    pub fn blend(&mut self, x: i32, y: i32, color: Rgb, amount: f32) {
        if x >= 0 && y >= 0 && (x as usize) < self.w && (y as usize) < self.h {
            let p = &mut self.px[y as usize * self.w + x as usize];
            *p = mix(*p, color, amount);
        }
    }

    pub fn at(&self, x: usize, y: usize) -> Rgb {
        self.px[y * self.w + x]
    }

    /// Darkens everything from row `from` of pixels downwards, so that text can be read there.
    pub fn shade(&mut self, from: usize, amount: f32) {
        for y in from..self.h {
            let depth = ((y - from) as f32 + 1.0) / 6.0;
            for x in 0..self.w {
                self.blend(x as i32, y as i32, BASE, amount * depth.min(1.0));
            }
        }
    }

    pub fn fade(&mut self, shown: f32) {
        self.px.iter_mut().for_each(|p| *p = mix(BASE, *p, shown));
    }

    /// Draws big letters with their middle at the given pixel, on a soft shadow.
    pub fn write(&mut self, mask: &Mask, cx: i32, cy: i32, color: Rgb, shown: f32) {
        let (left, top) = (cx - mask.w as i32 / 2, cy - mask.h as i32 / 2);
        const REACH: i32 = 2;
        for y in -REACH..mask.h as i32 + REACH {
            for x in -REACH..mask.w as i32 + REACH {
                let near = (-REACH..=REACH).flat_map(|dy| (-REACH..=REACH).map(move |dx| (dx, dy)));
                let ink = near.map(|(dx, dy)| mask.at(x + dx, y + dy) / (1.0 + 0.35 * (dx * dx + dy * dy) as f32)).fold(0.0, f32::max);
                self.blend(left + x, top + y, BASE, ink * 0.8 * shown);
            }
        }
        for y in 0..mask.h as i32 {
            for x in 0..mask.w as i32 {
                self.blend(left + x, top + y, color, mask.at(x, y) * shown);
            }
        }
    }

    pub fn show(&self, buf: &mut Buffer, area: Rect) {
        // Slightly fewer colours means fewer cells to send to the terminal each time.
        let c = |c: Rgb| rgb((c.0 & !3, c.1 & !3, c.2 & !3));
        for y in 0..area.height {
            for x in 0..area.width {
                let at = |half: usize| self.px[(y as usize * 2 + half) * self.w + x as usize];
                let cell = &mut buf[(area.x + x, area.y + y)];
                if cell.diff_option == CellDiffOption::None {
                    cell.set_symbol("▀").set_fg(c(at(0))).set_bg(c(at(1)));
                }
            }
        }
    }
}

fn hash(n: u32) -> f32 {
    let n = (n ^ 0x9e37_79b9).wrapping_mul(0x85eb_ca6b);
    let n = (n ^ (n >> 13)).wrapping_mul(0xc2b2_ae35);
    (n ^ (n >> 16)) as f32 / u32::MAX as f32
}

/// The level at a place from 0 (low notes) to 1 (high notes), without steps between bars.
fn level(bars: &[f32], at: f32) -> f32 {
    let Some(last) = bars.len().checked_sub(1) else { return 0.0 };
    let x = at.clamp(0.0, 1.0) * last as f32;
    let (i, t) = (x as usize, x.fract());
    bars[i] + (bars[(i + 1).min(last)] - bars[i]) * t
}

/// Thick coloured smoke, folding into itself.
fn nebula(canvas: &mut Canvas, look: &Look, t: f32) {
    let other = hue_shift(look.accent, 0.16);
    let deep = mix(BASE, look.tint, 0.55);
    let (w, h) = (canvas.w as f32, canvas.h as f32);
    let strength = 0.62 + 0.38 * look.pulse;
    canvas.each(|x, y| {
        let (u, v) = ((x - w / 2.0) / h * 2.4, (y / h - 0.5) * 2.4);
        let a = (u * 1.3 + t * 0.5).sin() + (v * 1.7 - t * 0.37).cos();
        let b = (v * 1.5 + a * 1.2 + t * 0.29).sin() + (u * 0.9 - a * 0.8 - t * 0.41).cos();
        let c = (u * 0.8 + b * 1.4 + t * 0.2).sin() * 0.5 + 0.5;
        let d = (v * 1.1 + a * 0.9 - b * 0.7).sin() * 0.5 + 0.5;
        let color = mix(mix(deep, look.accent, c * c * strength), other, d * d * d * strength * 0.8);
        // Bright veins where the folds meet.
        let vein = (1.0 - (c - d).abs() * 5.0).max(0.0);
        mix(mix(BASE, color, 0.35 + 0.65 * c), (255, 255, 255), vein * vein * (0.10 + 0.32 * look.pulse))
    });
}

/// Flying through stars, which stretch out on every beat.
fn warp(canvas: &mut Canvas, look: &Look, t: f32) {
    let other = hue_shift(look.accent, 0.18);
    let (cx, cy) = (canvas.w as f32 / 2.0, canvas.h as f32 / 2.0);
    let far = (cx * cx + cy * cy).sqrt();
    canvas.each(|x, y| {
        let d = ((x - cx).powi(2) + (y - cy).powi(2)).sqrt() / far;
        mix(mix(BASE, look.tint, 0.35 * (1.0 - d)), look.accent, (-d * (9.0 - 5.0 * look.pulse)).exp() * (0.25 + 0.55 * look.pulse))
    });
    let count = (canvas.w * canvas.h / 28).clamp(80, 900) as u32;
    for i in 0..count {
        let (angle, lane) = (hash(i * 3) * TAU, 0.05 + 0.95 * hash(i * 3 + 1));
        let depth = 1.0 - (hash(i * 3 + 2) + t * 0.22).fract();
        let color = match i % 3 {
            0 => (255, 255, 255),
            1 => look.accent,
            _ => other,
        };
        let steps = 3 + (10.0 * look.pulse * (1.0 - depth)) as i32;
        for s in 0..steps {
            let z = depth + s as f32 * 0.011;
            let r = lane * far * 0.16 / z.max(0.03);
            let light = (1.0 - depth).powi(2) * (1.0 - s as f32 / steps as f32);
            canvas.blend((cx + angle.cos() * r) as i32, (cy + angle.sin() * r) as i32, color, light);
        }
    }
}

/// The spectrum wrapped around the cover, low notes at the bottom.
fn ring(canvas: &mut Canvas, look: &Look, t: f32) {
    let other = hue_shift(look.accent, 0.16);
    let (cx, cy, r) = look.ring;
    let spokes = (r * 1.5).clamp(16.0, 64.0).floor();
    canvas.each(|x, y| {
        let (dx, dy) = (x - cx, y - cy);
        let d = (dx * dx + dy * dy).sqrt();
        let turn = dx.abs().atan2(dy) / PI;
        let swirl = ((dy.atan2(dx) * 3.0 + d * 0.06 - t * 0.9).sin() * 0.5 + 0.5) * 0.22;
        let halo = (-(d - r).max(0.0) / (r * (0.55 + 0.6 * look.pulse))).exp();
        let back = mix(mix(BASE, look.tint, 0.18), look.accent, halo * (0.20 + 0.40 * look.pulse) + swirl * (-d / (r * 4.0)).exp());
        let spoke = turn * spokes;
        let reach = level(look.bars, (spoke.floor() + 0.5) / spokes * 0.92);
        let (from, to) = (r + 1.5, r + 2.5 + reach * r * 0.95);
        let color = mix(look.accent, other, turn);
        if d >= from && d < to + 1.0 {
            // Smooth along the spoke's end and sides.
            let side = ((0.5 - (spoke.fract() - 0.5).abs()) * PI * d / spokes - 0.25).clamp(0.0, 1.0);
            let end = (to + 1.0 - d).min(1.0);
            let tip = ((d - from) / (r * 0.95)).clamp(0.0, 1.0);
            return mix(back, mix(color, (255, 255, 255), 0.15 + 0.6 * tip), side * end);
        }
        let rim = 1.0 - ((d - r).abs() / 1.1).min(1.0);
        mix(back, mix(color, (255, 255, 255), 0.5 * look.pulse), rim * 0.9)
    });
}

/// The last moments of sound as a range of hills, the newest in front.
fn ridges(canvas: &mut Canvas, look: &Look, history: &VecDeque<Vec<f32>>) {
    let other = hue_shift(look.accent, 0.2);
    let (w, h) = (canvas.w, canvas.h as f32);
    canvas.each(|_, y| mix(mix(BASE, look.tint, 0.5), BASE, y / h * 1.6));
    let (top, bottom) = (h * 0.50, h * 0.93);
    for line in (0..RIDGES).rev() {
        let near = 1.0 - line as f32 / (RIDGES - 1) as f32;
        // Rows get closer together with distance.
        let base = top + (bottom - top) * near.powf(1.35);
        let bars = history.get(line).map_or(&[][..], Vec::as_slice);
        let width = 0.55 + 0.45 * near;
        let color = mix(mix(other, look.accent, near), (255, 255, 255), near.powi(6) * 0.6);
        let mut before: Option<f32> = None;
        for x in 0..w {
            let across = (x as f32 + 0.5) / w as f32 * 2.0 - 1.0;
            let inside = (1.0 - (across / width).abs()).max(0.0);
            if inside == 0.0 {
                before = None;
                continue;
            }
            let hill = (inside * PI / 2.0).sin().powi(2);
            let tall = level(bars, (1.0 - inside) * 0.95) * hill * h * 0.24 * (0.35 + 0.65 * near);
            let y = base - tall;
            // What's behind a hill stays hidden.
            for below in y as i32..=base as i32 + 1 {
                canvas.blend(x as i32, below, BASE, 0.94);
            }
            let from = before.unwrap_or(y);
            let light = (0.18 + 0.82 * near) * (inside * 6.0).min(1.0);
            for spot in from.min(y) as i32..=from.max(y) as i32 {
                canvas.blend(x as i32, spot, color, light);
            }
            before = Some(y);
        }
    }
}

/// How strongly each pixel is covered by ink.
pub struct Mask {
    /// The size in pixels of the canvas.
    pub w: usize,
    pub h: usize,
    pub ink: Vec<f32>,
    rows: usize,
    /// Differs between any two masks.
    pub id: u64,
}

impl Mask {
    /// Values per row of `ink`, which is finer than the canvas for sharp letters.
    pub fn across(&self) -> usize {
        self.ink.len() / self.rows
    }

    fn at(&self, x: i32, y: i32) -> f32 {
        let inside = x >= 0 && y >= 0 && (x as usize) < self.w && (y as usize) < self.h;
        if inside { self.ink[y as usize * self.w + x as usize] } else { 0.0 }
    }
}

static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Draws words in big letters, using a font that comes with Windows.
#[derive(Default)]
pub struct Letters {
    font: Option<Option<FontVec>>,
    last: Option<(String, usize, usize, (usize, usize), Option<Mask>)>,
    /// Start lines at the left instead of centring them.
    left: bool,
}

impl Letters {
    pub fn from_left() -> Self {
        Self { left: true, ..Default::default() }
    }

    /// The words as large as they fit, or nothing if the font can't show them.
    /// `order` puts each line's characters in the order they are drawn. `cell` is the size of a
    /// character in the pixels to use: (1, 2) for those of the canvas.
    pub fn set(&mut self, words: &str, w: usize, h: usize, cell: (usize, usize), order: impl Fn(&str) -> String) -> Option<&Mask> {
        if !matches!(&self.last, Some((s, lw, lh, lc, _)) if s == words && (*lw, *lh, *lc) == (w, h, cell)) {
            let font = self.font.get_or_insert_with(|| {
                let fonts = std::path::PathBuf::from(std::env::var("WINDIR").unwrap_or_else(|_| "C:\\Windows".into())).join("Fonts");
                let load = |name: &str| FontVec::try_from_vec(std::fs::read(fonts.join(name)).ok()?).ok();
                load("segoeuib.ttf").or_else(|| load("arialbd.ttf"))
            });
            let mask = font.as_ref().and_then(|f| typeset(f, words, w, h, cell, self.left, order));
            self.last = Some((words.into(), w, h, cell, mask));
        }
        self.last.as_ref()?.4.as_ref()
    }
}

fn typeset(font: &FontVec, words: &str, w: usize, h: usize, cell: (usize, usize), left: bool, order: impl Fn(&str) -> String) -> Option<Mask> {
    // Arabic letters would have to join up, which takes more than a font.
    let known = |c: char| c.is_whitespace() || (font.glyph_id(c).0 != 0 && !('\u{600}'..='\u{8ff}').contains(&c));
    if words.trim().is_empty() || !words.chars().all(known) {
        return None;
    }
    // Fine pixels can show smaller letters.
    let least = if cell.0 > 1 { 5 } else { 12 };
    let (fine_x, fine_y) = (cell.0 as f32, cell.1 as f32 / 2.0);
    let (across, rows) = (w * cell.0, |height: usize| height * cell.1 / 2);
    for size in (least..=34).rev() {
        let scaled = font.as_scaled(size as f32);
        let wide = |s: &str| s.chars().map(|c| scaled.h_advance(font.glyph_id(c))).sum::<f32>();
        let broken = |most: f32| {
            let mut lines: Vec<String> = Vec::new();
            for word in words.split_whitespace() {
                match lines.last_mut() {
                    Some(line) if wide(&format!("{line} {word}")) <= most => *line += &format!(" {word}"),
                    _ => lines.push(word.into()),
                }
            }
            lines
        };
        let most = w as f32 - 2.0;
        let full = broken(most);
        // The narrowest that takes no more lines, so that they come out about equally long.
        let even = (4..=10).map(|tenth| broken(most * tenth as f32 / 10.0)).find(|l| l.len() == full.len());
        let lines = even.unwrap_or(full);
        let tall = (size as f32 * 0.92).ceil();
        let height = tall as usize * lines.len() + 2;
        if height > h || lines.len() > 3 || lines.iter().any(|l| wide(l) > w as f32 - 2.0) {
            continue;
        }
        let rows = rows(height);
        let id = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut mask = Mask { w, h: height, ink: vec![0.0; across * rows], rows, id };
        for (i, line) in lines.iter().enumerate() {
            let mut x = if left { 0.0 } else { (w as f32 - wide(line)) / 2.0 };
            let y = i as f32 * tall + scaled.ascent() * 0.94;
            for c in order(line).chars() {
                let id = font.glyph_id(c);
                let glyph = id.with_scale_and_position(
                    ab_glyph::PxScale { x: size as f32 * fine_x, y: size as f32 * fine_y },
                    ab_glyph::point(x * fine_x, y * fine_y),
                );
                if let Some(outline) = font.outline_glyph(glyph) {
                    let corner = outline.px_bounds().min;
                    outline.draw(|gx, gy, ink| {
                        let (px, py) = (corner.x as i32 + gx as i32, corner.y as i32 + gy as i32);
                        if px >= 0 && py >= 0 && (px as usize) < across && (py as usize) < rows {
                            let p = &mut mask.ink[py as usize * across + px as usize];
                            *p = (*p + ink).min(1.0);
                        }
                    });
                }
                x += scaled.h_advance(id);
            }
        }
        return Some(mask);
    }
    None
}

/// How visible the controls are: they leave when nothing has been touched for a while.
pub fn controls_shown(idle: f32) -> f32 {
    1.0 - ease((idle - 4.0) / 0.6)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scenes_fit_any_size_and_react_to_sound() {
        let mut stage = Stage::new();
        for (w, h) in [(1, 1), (70, 18), (201, 60)] {
            let area = Rect::new(0, 0, w, h);
            for scene in Scene::ALL {
                stage.show(scene);
                let mut draw = |bars: &[f32], pulse: f32| {
                    stage.history.clear();
                    stage.step(bars, pulse, false);
                    stage.flow = 1.0;
                    let mut canvas = Canvas::new(area);
                    let look = Look { accent: (250, 90, 60), tint: (40, 50, 80), bars, pulse, ring: (w as f32 / 2.0, h as f32, h as f32 * 0.4) };
                    stage.paint(&mut canvas, &look);
                    canvas.shade(canvas.h.saturating_sub(5), 0.7);
                    let mut buf = Buffer::empty(area);
                    canvas.show(&mut buf, area);
                    canvas.px
                };
                let (quiet, loud) = (draw(&[0.0; BANDS], 0.0), draw(&[1.0; BANDS], 1.0));
                assert!(w == 1 || quiet != loud, "{scene:?} ignores the music");
                draw(&[], 0.0);
            }
        }
    }

    #[test]
    fn big_letters_fit_their_space() {
        let mut letters = Letters::default();
        let same = |s: &str| s.to_string();
        if letters.set("One more time, we're gonna celebrate", 130, 50, (1, 2), same).is_some() {
            let mask = letters.set("One more time, we're gonna celebrate", 130, 50, (1, 2), same).unwrap();
            assert!(mask.w == 130 && mask.h <= 50 && mask.ink.iter().any(|i| *i > 0.9));
            assert!(letters.set("שלום עולם", 130, 50, (1, 2), same).is_some());
            assert!(letters.set("one very long line that can't fit", 20, 14, (1, 2), same).is_none());
            assert!(letters.set("日本", 130, 50, (1, 2), same).is_none());
        }
        assert!(letters.set("  ", 130, 50, (1, 2), same).is_none());
    }
}
