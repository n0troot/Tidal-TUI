//! Big letters, drawn with real pixels where the terminal can show them.

use crate::{model::Rgb, motion::{BASE, mix}, stage::{Canvas, Mask}};
use ratatui::{
    buffer::{Buffer, CellDiffOption},
    layout::Rect,
    style::Color,
};
use std::{
    collections::hash_map::DefaultHasher,
    fmt::Write,
    hash::{Hash, Hasher},
    num::NonZeroU16,
};

/// Steps from the background to the letters' colour, which make smooth edges.
const SHADES: usize = 8;
/// The most background colours in one picture. With the shades this must stay below 256.
const GROUNDS: usize = 24;

/// Words as a picture. It covers only the characters that the letters touch, so that everything
/// around them can go on moving.
#[derive(Default)]
pub struct Sharp {
    key: u64,
    /// The first character that the letters touch, and what to print there.
    first: (usize, usize),
    data: String,
}

/// The characters that the letters touch.
pub struct Spot {
    /// Where the picture starts, in characters.
    left: usize,
    top: usize,
    cols: usize,
    rows: usize,
    /// How far down the letters start in the picture, in pixels.
    down: usize,
    touched: Vec<bool>,
}

impl Spot {
    /// Finds the place of `mask` with its middle at the given pixel of the canvas.
    pub fn new(mask: &Mask, canvas: &Canvas, cx: i32, cy: i32, cell: (usize, usize)) -> Option<Self> {
        let (left, top) = (cx - mask.w as i32 / 2, cy - mask.h as i32 / 2);
        if left < 0 || top < 0 || left as usize + mask.w > canvas.w || top as usize + mask.h > canvas.h {
            return None;
        }
        let (left, top, down) = (left as usize, top as usize / 2, top as usize % 2 * cell.1 / 2);
        let (cols, rows) = (mask.w, (mask.h * cell.1 / 2 + down).div_ceil(cell.1));
        let mut touched = vec![false; cols * rows];
        for (i, _) in mask.ink.iter().enumerate().filter(|(_, ink)| **ink > 0.02) {
            let (x, y) = (i % mask.across(), i / mask.across() + down);
            touched[(y / cell.1).min(rows - 1) * cols + (x / cell.0).min(cols - 1)] = true;
        }
        touched.contains(&true).then_some(Self { left, top, cols, rows, down, touched })
    }

    fn touches(&self, col: i32, row: i32) -> bool {
        let inside = col >= 0 && row >= 0 && (col as usize) < self.cols && (row as usize) < self.rows;
        inside && self.touched[row as usize * self.cols + col as usize]
    }

    /// Darkens the canvas behind the letters, and softly around them.
    pub fn calm(&self, canvas: &mut Canvas) {
        const REACH: i32 = 3;
        for row in -REACH..self.rows as i32 + REACH {
            for col in -REACH - 1..self.cols as i32 + REACH + 1 {
                let near = (-REACH..=REACH).flat_map(|dy| (-REACH - 1..=REACH + 1).map(move |dx| (dx, dy)));
                let far = near.filter(|(dx, dy)| self.touches(col + dx, row + dy)).map(|(dx, dy)| dx * dx + dy * dy * 4).min();
                let Some(far) = far else { continue };
                let amount = if far == 0 { 1.0 } else { 0.85 * (1.0 - (far as f32).sqrt() / 5.0).max(0.0) };
                for half in 0..2 {
                    let (x, y) = (self.left as i32 + col, (self.top as i32 + row) * 2 + half);
                    canvas.blend(x, y, BASE, amount);
                }
            }
        }
    }
}

impl Sharp {
    /// Puts the picture on screen, after the canvas that it lies on.
    pub fn show(&mut self, buf: &mut Buffer, area: Rect, canvas: &Canvas, mask: &Mask, spot: &Spot, color: Rgb, cell: (usize, usize)) {
        let ground = |col: usize, row: usize, half: usize| {
            let c = canvas.at(spot.left + col, (spot.top + row) * 2 + half);
            (c.0 & !3, c.1 & !3, c.2 & !3)
        };
        let cells = || (0..spot.cols * spot.rows).filter(|i| spot.touched[*i]).map(|i| (i % spot.cols, i / spot.cols));
        let mut hasher = DefaultHasher::new();
        (mask.id, spot.left, spot.top, spot.down, color, cell).hash(&mut hasher);
        cells().for_each(|(col, row)| (ground(col, row, 0), ground(col, row, 1)).hash(&mut hasher));
        let key = hasher.finish();
        if key != self.key || self.data.is_empty() {
            let Some(first) = cells().next() else { return };
            let picture = encode(mask, spot, color, cell, ground);
            // The picture starts at the left edge, which other text may own. The cursor has to end up
            // right after this character, where ratatui expects it.
            let back = if first.0 > 0 { format!("\x1b[{}D", first.0) } else { String::new() };
            let up = if first.1 > 0 { format!("\x1b[{}A", first.1) } else { String::new() };
            *self = Self { key, first, data: format!("\x1b7{back}{up}{picture}\x1b8\x1b[C") };
        }
        for (col, row) in cells() {
            let at = (area.x + (spot.left + col) as u16, area.y + (spot.top + row) as u16);
            if !area.contains(at.into()) {
                continue;
            }
            // Colours that nothing else uses, so that the character is drawn again once the letters are gone.
            let c = &mut buf[at];
            c.set_symbol(" ").set_fg(Color::Black).set_bg(Color::Black);
            if (col, row) == self.first {
                c.set_symbol(&self.data).set_diff_option(CellDiffOption::ForcedWidth(NonZeroU16::MIN));
            } else {
                c.set_diff_option(CellDiffOption::Skip);
            }
        }
    }
}

/// Reduces colours to a few that are close to all of them.
pub fn few(mut colors: Vec<Rgb>, most: usize) -> Vec<Rgb> {
    colors.sort_unstable();
    colors.dedup();
    let part = |c: &Rgb, i: usize| [c.0, c.1, c.2][i];
    let widest = |group: &[Rgb]| {
        (0..3).map(|i| {
            let values = || group.iter().map(|c| part(c, i));
            (values().max().unwrap_or(0) - values().min().unwrap_or(0), i)
        }).max().unwrap_or((0, 0))
    };
    let mut groups = vec![colors];
    while groups.len() < most {
        let Some(i) = (0..groups.len()).max_by_key(|i| widest(&groups[*i]).0) else { break };
        let (range, by) = widest(&groups[i]);
        if range == 0 {
            break;
        }
        let mut group = groups.swap_remove(i);
        group.sort_unstable_by_key(|c| part(c, by));
        let rest = group.split_off(group.len() / 2);
        groups.extend([group, rest]);
    }
    let average = |group: Vec<Rgb>| {
        let sum = |i: usize| (group.iter().map(|c| part(c, i) as usize).sum::<usize>() / group.len().max(1)) as u8;
        (sum(0), sum(1), sum(2))
    };
    groups.into_iter().map(average).collect()
}

/// The letters in the sixel format: strips of six rows, one colour after another.
fn encode(mask: &Mask, spot: &Spot, color: Rgb, cell: (usize, usize), ground: impl Fn(usize, usize, usize) -> Rgb) -> String {
    const NOTHING: u8 = 255;
    let (w, h) = (spot.cols * cell.0, spot.rows * cell.1);
    let halves = || (0..spot.touched.len()).filter(|i| spot.touched[*i]).flat_map(|i| [(i, 0), (i, 1)]);
    let of = |(i, half): (usize, usize)| ground(i % spot.cols, i / spot.cols, half);
    let grounds = few(halves().map(of).collect(), GROUNDS);
    let mut pixels = vec![NOTHING; w * h];
    for spot_half in halves() {
        let (i, half) = spot_half;
        let c = of(spot_half);
        let off = |g: &Rgb| {
            let d = |a: u8, b: u8| (a as i32 - b as i32).pow(2);
            d(g.0, c.0) + d(g.1, c.1) + d(g.2, c.2)
        };
        let nearest = (0..grounds.len()).min_by_key(|g| off(&grounds[*g])).unwrap_or(0);
        let (x0, y0) = (i % spot.cols * cell.0, i / spot.cols * cell.1);
        for y in y0 + half * cell.1 / 2..y0 + (half + 1) * cell.1 / 2 {
            for x in x0..x0 + cell.0 {
                let ink = y.checked_sub(spot.down).and_then(|y| mask.ink.get(y * mask.across() + x)).copied().unwrap_or(0.0);
                pixels[y * w + x] = (nearest * SHADES + (ink * (SHADES - 1) as f32).round() as usize) as u8;
            }
        }
    }
    // The second 1 leaves everything alone that isn't painted.
    let mut out = format!("\x1bP0;1;0q\"1;1;{w};{h}");
    for (g, ground) in grounds.iter().enumerate() {
        for shade in 0..SHADES {
            let c = mix(*ground, color, shade as f32 / (SHADES - 1) as f32);
            let percent = |v: u8| (v as u32 * 100 + 127) / 255;
            let _ = write!(out, "#{};2;{};{};{}", g * SHADES + shade, percent(c.0), percent(c.1), percent(c.2));
        }
    }
    let mut strips = vec![0u8; 256 * w];
    for strip in pixels.chunks(w * 6) {
        let mut used = [false; 256];
        for (i, p) in strip.iter().enumerate().filter(|(_, p)| **p != NOTHING) {
            used[*p as usize] = true;
            strips[*p as usize * w + i % w] |= 1 << (i / w);
        }
        for c in (0..256).filter(|c| used[*c]) {
            let _ = write!(out, "#{c}");
            let row = &mut strips[c * w..(c + 1) * w];
            let end = row.iter().rposition(|b| *b != 0).map_or(0, |i| i + 1);
            for run in row[..end].chunk_by(|a, b| a == b) {
                let sign = (63 + run[0]) as char;
                if run.len() > 3 {
                    let _ = write!(out, "!{}{sign}", run.len());
                } else {
                    run.iter().for_each(|_| out.push(sign));
                }
            }
            row.fill(0);
            out.push('$');
        }
        out.push('-');
    }
    out + "\x1b\\"
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stage::Letters;

    #[test]
    fn sharp_letters_cover_only_what_they_touch() {
        let area = Rect::new(0, 0, 100, 30);
        let (cell, mut letters) = ((10, 20), Letters::default());
        let same = |s: &str| s.to_string();
        let Some(mask) = letters.set("Opeth", 80, 20, cell, same) else { return };
        let mut canvas = Canvas::new(area);
        canvas.each(|x, y| (x as u8, y as u8, 90));
        let spot = Spot::new(mask, &canvas, 50, 31, cell).unwrap();
        let (mut sharp, mut buf) = (Sharp::default(), Buffer::empty(area));
        let began = std::time::Instant::now();
        canvas.show(&mut buf, area);
        sharp.show(&mut buf, area, &canvas, mask, &spot, (250, 250, 250), cell);
        println!("{} KB in {:?}", sharp.data.len() / 1024, began.elapsed());
        let count = |f: fn(&CellDiffOption) -> bool| buf.content.iter().filter(|c| f(&c.diff_option)).count();
        assert_eq!(count(|d| matches!(d, CellDiffOption::ForcedWidth(_))), 1);
        assert_eq!(count(|d| matches!(d, CellDiffOption::Skip)) + 1, spot.touched.iter().filter(|t| **t).count());
        assert!(buf.content.iter().any(|c| c.symbol() == "▀"));
        assert!(sharp.data.starts_with("\x1b7") && sharp.data.ends_with("\x1b\\\x1b8\x1b[C"));
        // Nothing is sent again unless something changed.
        let before = sharp.data.clone();
        sharp.show(&mut buf, area, &canvas, mask, &spot, (250, 250, 250), cell);
        assert_eq!(before, sharp.data);
        assert!(few((0..200).map(|i| (i, 0, 0)).collect(), GROUNDS).len() <= GROUNDS);
        assert!(Spot::new(mask, &canvas, 5, 31, cell).is_none());
    }
}
