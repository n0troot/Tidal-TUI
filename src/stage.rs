//! The full-screen visual mode: scenes drawn in half-cell pixels that move with the music.

use crate::{
    art::rgb,
    deck::Deck,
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
    f32::consts::TAU,
    time::Instant,
};

pub const BANDS: usize = 64;
/// How many mountain ranges there are, and how many peaks each has.
const RANGES: usize = 5;
const PEAKS: usize = 13;

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Scene {
    Turntable,
    Nebula,
    Warp,
    Mountains,
}

impl Scene {
    pub const ALL: [Scene; 4] = [Scene::Turntable, Scene::Nebula, Scene::Warp, Scene::Mountains];

    pub fn name(self) -> &'static str {
        match self {
            Scene::Turntable => "Turntable",
            Scene::Nebula => "Nebula",
            Scene::Warp => "Warp",
            Scene::Mountains => "Mountains",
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
    /// The heights of the peaks, nearest range first.
    ranges: [[f32; PEAKS]; RANGES],
    pub deck: Deck,
    pub letters: Letters,
    pub sharp: Sharp,
}

impl Stage {
    pub fn new() -> Self {
        let now = Instant::now();
        Self {
            open: false,
            scene: Scene::Turntable,
            since: now,
            touched: now,
            flow: 0.0,
            last: now,
            ranges: [[0.0; PEAKS]; RANGES],
            deck: Deck::default(),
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
        for (layer, peaks) in self.ranges.iter_mut().enumerate() {
            let slower = 1.0 + layer as f32 * 1.1;
            for (i, peak) in peaks.iter_mut().enumerate() {
                let part = bars.len() * i / PEAKS..(bars.len() * (i + 1) / PEAKS).max(1).min(bars.len());
                let loud = bars.get(part).filter(|b| !b.is_empty()).map_or(0.0, |b| b.iter().sum::<f32>() / b.len() as f32);
                let rate = if loud > *peak { 11.0 } else { 3.2 } / slower;
                *peak += (loud - *peak) * (1.0 - (-dt * rate).exp());
            }
        }
    }

    pub fn paint(&self, canvas: &mut Canvas, look: &Look) {
        match self.scene {
            // Drawn by the deck itself, as it needs finer dots.
            Scene::Turntable => {}
            Scene::Nebula => nebula(canvas, look, self.flow),
            Scene::Warp => warp(canvas, look, self.flow),
            Scene::Mountains => mountains(canvas, look, &self.ranges, self.flow),
        }
    }
}

/// What the scenes are drawn from.
pub struct Look {
    pub accent: Rgb,
    pub tint: Rgb,
    pub pulse: f32,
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

/// Mountains, one behind the other. Every peak belongs to a part of the sound, from the lowest
/// notes on the left to the highest on the right, and is as high as that part is loud. The ones
/// further away follow more slowly, like an echo.
fn mountains(canvas: &mut Canvas, look: &Look, ranges: &[[f32; PEAKS]; RANGES], t: f32) {
    let (w, h) = (canvas.w as f32, canvas.h as f32);
    let far = hue_shift(look.accent, 0.12);
    let (night, dawn) = (mix(BASE, look.tint, 0.30), mix(look.accent, look.tint, 0.45));
    let horizon = h * 0.74;
    // In steps, as every change of the sky means sending all of it to the terminal.
    let glow = 0.42 + 0.22 * (look.pulse * 4.0).round() / 4.0;
    canvas.each(|x, y| {
        // Light behind the mountains, stronger on the beat.
        let side = ((x / w - 0.5) * 1.5).powi(2);
        let light = (y / horizon).clamp(0.0, 1.0).powi(3) * (1.0 - side).max(0.25);
        mix(night, dawn, light * glow)
    });
    for i in 0..(canvas.w * canvas.h / 190) as u32 {
        let (x, y) = (hash(i * 5 + 1) * w, hash(i * 5 + 2).powf(1.4) * h * 0.55);
        let twinkle = 0.5 + 0.5 * (t * 1.3 + hash(i * 5 + 3) * TAU).sin();
        canvas.blend(x as i32, y as i32, (255, 255, 255), (0.10 + 0.45 * hash(i * 5 + 4) * twinkle) * (1.0 - y / (h * 0.6)));
    }
    for (layer, peaks) in ranges.iter().enumerate().rev() {
        let near = 1.0 - layer as f32 / (RANGES - 1) as f32;
        let foot = h * (0.70 + 0.32 * near);
        let tall = h * (0.36 + 0.14 * near);
        let seed = layer as u32 * 977;
        let rock = mix(mix(mix(far, dawn, 0.35), night, 0.30), mix(BASE, look.tint, 0.22), near.powf(0.8));
        let lit = mix(rock, mix(look.accent, (255, 255, 255), 0.35), 0.20 + 0.16 * near);
        let snow = mix(mix(far, (255, 255, 255), 0.72), dawn, 0.35 * (1.0 - near));
        // Rough edges that belong to the rock, so they stay where they are.
        let rough = |x: f32, fine: f32, salt: u32| {
            let x = x * fine;
            let (i, f) = (x.floor(), x.fract());
            let (a, b) = (hash(seed + salt + i as u32), hash(seed + salt + i as u32 + 1));
            (a + (b - a) * f) * 2.0 - 1.0
        };
        for px in 0..canvas.w {
            let x = (px as f32 + 0.5) / w;
            // The highest slope at this place, and how far along its peak's width it is.
            let (mut height, mut top, mut side) = (0.0f32, 0.0f32, 0.0f32);
            for (i, level) in peaks.iter().enumerate() {
                let shift = (hash(seed + i as u32 * 3) - 0.5) * 0.7;
                let center = (i as f32 + 0.5 + shift + 0.5 * (layer % 2) as f32) / PEAKS as f32;
                let width = (1.05 + 0.75 * hash(seed + i as u32 * 3 + 1)) / PEAKS as f32;
                let peak = 0.10 + 0.05 * hash(seed + i as u32 * 3 + 2) + (0.95 + 0.4 * hash(seed + i as u32 * 7 + 5)) * level.powf(1.5);
                let off = (x - center) / width;
                let slope = peak * (1.0 - off.abs()).max(0.0).powf(1.15);
                if slope > height {
                    (height, top, side) = (slope, peak, off);
                }
            }
            height += (rough(x, 46.0, 100) * 0.05 + rough(x, 110.0, 300) * 0.03) * (0.35 + height);
            let edge = foot - (height + 0.03).max(0.0) * tall;
            for py in edge.max(0.0) as i32..canvas.h as i32 {
                let below = (py as f32 + 0.5 - edge) / tall;
                let zigzag = rough(py as f32 / h + layer as f32, 24.0, 500) * 0.10 * (below * 6.0).min(1.0);
                let sunny = side < zigzag;
                // Snow covers the upper part of a high peak, further down in the gullies.
                let cap = top * (0.66 + 0.16 * rough(x, 75.0, 700));
                let color = if height - below > cap && top > 0.32 {
                    if sunny { snow } else { mix(snow, rock, 0.55) }
                } else if sunny {
                    mix(lit, rock, (below * 1.8).min(1.0))
                } else {
                    rock
                };
                // Mist gathers at the foot of each range.
                let mist = ((py as f32 - foot + tall * 0.30) / (tall * 0.5)).clamp(0.0, 1.0) * 0.42 * (1.0 - near);
                canvas.blend(px as i32, py, mix(color, dawn, mist), (py as f32 + 1.0 - edge).clamp(0.0, 1.0));
            }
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
            for scene in Scene::ALL.into_iter().skip(1) {
                stage.show(scene);
                let mut draw = |bars: &[f32], pulse: f32| {
                    stage.last = Instant::now() - std::time::Duration::from_millis(200);
                    stage.step(bars, pulse, false);
                    stage.flow = 1.0;
                    let mut canvas = Canvas::new(area);
                    let look = Look { accent: (250, 90, 60), tint: (40, 50, 80), pulse };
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
