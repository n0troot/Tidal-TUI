//! Covers seen at an angle, as real pixels: only the characters that lie wholly on the cover hold
//! a part of the picture, and the ones at its edges are drawn as dots around it.

use crate::{letters::few, model::Rgb};
use image::{DynamicImage, imageops::FilterType};
use ratatui::{
    buffer::{Buffer, CellDiffOption},
    layout::Rect,
    style::Color,
};
use std::{fmt::Write, num::NonZeroU16};

/// A flat piece on the screen, in dots of which a character has two by four: its lower left corner
/// and its edges to the right and up.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Flat {
    pub corner: (f32, f32),
    pub across: (f32, f32),
    pub up: (f32, f32),
}

impl Flat {
    /// The place on it from (0, 0) at the lower left to (1, 1).
    pub fn place(&self, x: f32, y: f32) -> (f32, f32) {
        let area = self.across.0 * self.up.1 - self.across.1 * self.up.0;
        let area = if area.abs() < 0.01 { 0.01 } else { area };
        let (x, y) = (x - self.corner.0, y - self.corner.1);
        ((x * self.up.1 - y * self.up.0) / area, (y * self.across.0 - x * self.across.1) / area)
    }

    /// The characters it may touch.
    pub fn cells(&self, area: Rect) -> Rect {
        let ends = |o: f32, a: f32, b: f32| (o + a.min(0.0) + b.min(0.0), o + a.max(0.0) + b.max(0.0));
        let (x, y) = (ends(self.corner.0, self.across.0, self.up.0), ends(self.corner.1, self.across.1, self.up.1));
        let to = |v: f32, size: f32, most: u16| ((v / size).max(0.0) as u16).min(most);
        let (left, top) = (to(x.0, 2.0, area.width), to(y.0, 4.0, area.height));
        let (right, bottom) = (to(x.1 + 2.0, 2.0, area.width), to(y.1 + 4.0, 4.0, area.height));
        Rect::new(left, top, right - left, bottom - top)
    }

    /// Which of a character's dots are on it, counted row by row from the top left.
    pub fn dots(&self, col: u16, row: u16) -> u8 {
        (0..8).fold(0, |all, i| {
            let (p, q) = self.place((col * 2 + i % 2) as f32 + 0.5, (row * 4 + i / 2) as f32 + 0.5);
            all | (((0.0..1.0).contains(&p) && (0.0..1.0).contains(&q)) as u8) << i
        })
    }

    /// Tells places apart whose pictures differ.
    pub fn key(&self) -> [u32; 6] {
        [self.corner.0, self.corner.1, self.across.0, self.across.1, self.up.0, self.up.1].map(f32::to_bits)
    }
}

pub struct Picture {
    data: String,
    /// The characters it covers, the first of which holds it.
    cells: Vec<(u16, u16)>,
}

impl Picture {
    /// `cell` is the size of a character in pixels.
    pub fn new(image: &DynamicImage, flat: &Flat, area: Rect, cell: (usize, usize)) -> Option<Self> {
        let bounds = flat.cells(area);
        let cells: Vec<_> = bounds.positions().map(|p| (p.x, p.y)).filter(|c| flat.dots(c.0, c.1) == 255).collect();
        let first = *cells.first()?;
        // Dots to pixels.
        let (sx, sy) = (cell.0 as f32 / 2.0, cell.1 as f32 / 4.0);
        let long = |v: (f32, f32)| ((v.0 * sx).hypot(v.1 * sy).round() as u32).max(2);
        let (iw, ih) = (long(flat.across), long(flat.up));
        let small = image.resize_exact(iw, ih, FilterType::Lanczos3).to_rgb8();
        let color = |x: f32, y: f32| -> [f32; 3] {
            let (p, q) = flat.place(x / sx, y / sy);
            let (u, v) = ((p * iw as f32 - 0.5).clamp(0.0, iw as f32 - 1.0), ((1.0 - q) * ih as f32 - 0.5).clamp(0.0, ih as f32 - 1.0));
            let (fu, fv) = (u.fract(), v.fract());
            let at = |dx: u32, dy: u32| small.get_pixel((u as u32 + dx).min(iw - 1), (v as u32 + dy).min(ih - 1)).0;
            let (a, b, c, d) = (at(0, 0), at(1, 0), at(0, 1), at(1, 1));
            std::array::from_fn(|i| {
                let mix = |a: u8, b: u8, p: f32| a as f32 + (b as f32 - a as f32) * p;
                let (top, bottom) = (mix(a[i], b[i], fu), mix(c[i], d[i], fu));
                top + (bottom - top) * fv
            })
        };
        let (w, h) = (bounds.width as usize * cell.0, bounds.height as usize * cell.1);
        let mut pixels = vec![None; w * h];
        let origin = (bounds.x as usize * cell.0, bounds.y as usize * cell.1);
        for (col, row) in &cells {
            let (x0, y0) = (*col as usize * cell.0, *row as usize * cell.1);
            for y in y0..y0 + cell.1 {
                for x in x0..x0 + cell.0 {
                    pixels[(y - origin.1) * w + x - origin.0] = Some(color(x as f32 + 0.5, y as f32 + 0.5));
                }
            }
        }
        let sixel = encode(&mut pixels, w, h);
        // The picture starts above and to the left of its first character, but the cursor has to
        // end up right after that one, where ratatui expects it.
        let (left, up) = (first.0 - bounds.x, first.1 - bounds.y);
        let back = if left > 0 { format!("\x1b[{left}D") } else { String::new() };
        let up = if up > 0 { format!("\x1b[{up}A") } else { String::new() };
        Some(Self { data: format!("\x1b7{back}{up}{sixel}\x1b8\x1b[C"), cells })
    }

    pub fn show(&self, buf: &mut Buffer, area: Rect) {
        for (i, (col, row)) in self.cells.iter().enumerate() {
            let at = (area.x + col, area.y + row);
            if !area.contains(at.into()) {
                continue;
            }
            // Colours that nothing else uses, so that the character is drawn again once it's gone.
            let cell = &mut buf[at];
            cell.set_symbol(" ").set_fg(Color::Black).set_bg(Color::Black);
            if i == 0 {
                cell.set_symbol(&self.data).set_diff_option(CellDiffOption::ForcedWidth(NonZeroU16::MIN));
            } else {
                cell.set_diff_option(CellDiffOption::Skip);
            }
        }
    }
}

/// The sixel format: strips of six rows, one colour after another.
fn encode(pixels: &mut [Option<[f32; 3]>], w: usize, h: usize) -> String {
    let whole = |c: &[f32; 3]| -> Rgb { (c[0].clamp(0.0, 255.0) as u8 & !3, c[1].clamp(0.0, 255.0) as u8 & !3, c[2].clamp(0.0, 255.0) as u8 & !3) };
    let palette = few(pixels.iter().flatten().map(whole).collect(), 250);
    let mut known = std::collections::HashMap::new();
    let mut index = vec![None; pixels.len()];
    for i in 0..pixels.len() {
        let Some(c) = pixels[i] else { continue };
        let nearest = *known.entry(whole(&c)).or_insert_with(|| {
            let off = |p: &Rgb| (p.0 as f32 - c[0]).powi(2) + (p.1 as f32 - c[1]).powi(2) + (p.2 as f32 - c[2]).powi(2);
            (0..palette.len()).min_by(|a, b| off(&palette[*a]).total_cmp(&off(&palette[*b]))).unwrap_or(0)
        });
        index[i] = Some(nearest);
        // What the colour is off by goes to the neighbours, which hides the steps in soft gradients.
        let p = palette[nearest];
        let off = [c[0] - p.0 as f32, c[1] - p.1 as f32, c[2] - p.2 as f32];
        let mut pass = |to: usize, part: f32| {
            if let Some(Some(n)) = pixels.get_mut(to) {
                (0..3).for_each(|k| n[k] += off[k] * part);
            }
        };
        if i % w + 1 < w {
            pass(i + 1, 7.0 / 16.0);
            pass(i + w + 1, 1.0 / 16.0);
        }
        if i % w > 0 {
            pass(i + w - 1, 3.0 / 16.0);
        }
        pass(i + w, 5.0 / 16.0);
    }
    // The second 1 leaves everything alone that isn't painted.
    let mut out = format!("\x1bP0;1;0q\"1;1;{w};{h}");
    for (i, c) in palette.iter().enumerate() {
        let percent = |v: u8| (v as u32 * 100 + 127) / 255;
        let _ = write!(out, "#{i};2;{};{};{}", percent(c.0), percent(c.1), percent(c.2));
    }
    for strip in index.chunks(w * 6) {
        let mut rows = std::collections::BTreeMap::<usize, Vec<u8>>::new();
        for (i, c) in strip.iter().enumerate() {
            if let Some(c) = c {
                rows.entry(*c).or_insert_with(|| vec![0; w])[i % w] |= 1 << (i / w);
            }
        }
        for (c, row) in rows {
            let _ = write!(out, "#{c}");
            let end = row.iter().rposition(|b| *b != 0).map_or(0, |i| i + 1);
            for run in row[..end].chunk_by(|a, b| a == b) {
                let sign = (63 + run[0]) as char;
                if run.len() > 3 {
                    let _ = write!(out, "!{}{sign}", run.len());
                } else {
                    run.iter().for_each(|_| out.push(sign));
                }
            }
            out.push('$');
        }
        out.push('-');
    }
    out + "\x1b\\"
}

#[cfg(test)]
mod tests {
    use super::*;

    const FLAT: Flat = Flat { corner: (6.0, 60.0), across: (40.0, -12.0), up: (0.0, -40.0) };

    #[test]
    fn places_follow_the_slant() {
        let close = |a: (f32, f32), b: (f32, f32)| (a.0 - b.0).abs() < 1e-4 && (a.1 - b.1).abs() < 1e-4;
        assert!(close(FLAT.place(6.0, 60.0), (0.0, 0.0)) && close(FLAT.place(46.0, 8.0), (1.0, 1.0)));
        assert_eq!((FLAT.dots(0, 0), FLAT.dots(10, 9)), (0, 255));
    }

    #[test]
    fn a_picture_leaves_the_corners_to_others() {
        let area = Rect::new(0, 0, 40, 20);
        let image = DynamicImage::ImageRgb8(image::RgbImage::from_fn(64, 64, |x, y| image::Rgb([x as u8 * 4, y as u8 * 4, 90])));
        let picture = Picture::new(&image, &FLAT, area, (10, 20)).unwrap();
        let mut buf = Buffer::empty(area);
        picture.show(&mut buf, area);
        let owned = |x: u16, y: u16| buf[(x, y)].diff_option != CellDiffOption::None;
        // The upper left corner is empty, as the cover rises to the right.
        assert!(!owned(3, 2) && owned(10, 9) && !owned(30, 9));
        assert_eq!(buf.content.iter().filter(|c| c.symbol().contains("\x1bP")).count(), 1);
    }
}
