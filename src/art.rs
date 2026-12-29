//! Cover art: downloading, scaling and drawing in whatever way the terminal supports.

use crate::{cache, model::Rgb, slant::{Flat, Picture}};
use image::{DynamicImage, imageops::FilterType};
use ratatui::{
    buffer::{Buffer, CellDiffOption},
    layout::Rect,
    style::Color,
    widgets::Widget,
};
use ratatui_image::{
    Image, Resize,
    picker::{Picker, ProtocolType},
    protocol::Protocol,
};
use std::{
    collections::HashMap,
    num::NonZeroU16,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::sync::{Semaphore, mpsc::UnboundedSender};

type Key = (String, u16, u16);

pub enum Art {
    /// Real pixels, on terminals that can show them.
    Pixels(Box<Protocol>),
    /// Two coloured half-cells per character, which works everywhere.
    Blocks(Vec<(Rgb, Rgb)>, u16),
}

/// A small copy of a cover, for drawing it while it moves.
pub struct Thumb(Vec<Rgb>);

impl Thumb {
    const SIDE: u32 = 48;

    fn new(image: &DynamicImage) -> Self {
        Self(image.resize_exact(Self::SIDE, Self::SIDE, FilterType::Triangle).to_rgb8().pixels().map(|p| p.0.into()).collect())
    }

    /// The colour at a place from (0, 0) to (1, 1).
    pub fn at(&self, x: f32, y: f32) -> Rgb {
        let spot = |v: f32| ((v * Self::SIDE as f32) as usize).min(Self::SIDE as usize - 1);
        self.0[spot(y) * Self::SIDE as usize + spot(x)]
    }
}

type SlantKey = (String, [u32; 6]);

pub enum Loaded {
    Cover(Key, Option<(Art, Rgb, Thumb)>),
    Slanted(SlantKey, Option<Picture>),
}

enum Slot {
    Loading,
    Ready(Art, Rgb, Thumb),
    Failed(Instant),
}

pub struct Gallery {
    http: reqwest::Client,
    picker: Picker,
    slots: HashMap<Key, (Slot, u64)>,
    /// Covers seen at an angle, oldest first.
    slanted: Vec<(SlantKey, Option<Picture>)>,
    tx: UnboundedSender<Loaded>,
    downloads: Arc<Semaphore>,
    frame: u64,
}

impl Gallery {
    pub fn new(http: reqwest::Client, picker: Picker, tx: UnboundedSender<Loaded>) -> Self {
        Self { http, picker, slots: HashMap::new(), slanted: Vec::new(), tx, downloads: Arc::new(Semaphore::new(8)), frame: 0 }
    }

    pub fn has_pixels(&self) -> bool {
        self.picker.protocol_type() != ProtocolType::Halfblocks
    }

    /// The size of a character in pixels, on terminals that take pictures as sixels.
    pub fn sixels(&self) -> Option<(usize, usize)> {
        let (w, h) = self.picker.font_size();
        (self.picker.protocol_type() == ProtocolType::Sixel && w > 1 && h > 1).then_some((w as usize, h as usize))
    }

    /// Pixel width needed to fill `cells` columns.
    pub fn pixels(&self, cells: u16) -> u32 {
        if self.has_pixels() { cells as u32 * self.picker.font_size().0 as u32 } else { cells as u32 }
    }

    /// Height in rows that makes an image `width` columns wide look square.
    pub fn square(&self, width: u16) -> u16 {
        let (w, h) = self.picker.font_size();
        ((width as f32 * w.max(1) as f32 / h.max(1) as f32).round() as u16).max(1)
    }

    /// Call once per frame; drops art that hasn't been on screen for a while.
    pub fn tick(&mut self) {
        self.frame += 1;
        if self.slots.len() > 400 {
            let frame = self.frame;
            self.slots.retain(|_, (_, used)| frame - *used < 600);
        }
    }

    pub fn receive(&mut self, loaded: Loaded) {
        let (key, art) = match loaded {
            Loaded::Cover(key, art) => (key, art),
            Loaded::Slanted(key, picture) => {
                self.slanted.retain(|s| s.0 != key);
                return self.slanted.push((key, picture));
            }
        };
        let slot = match art {
            Some((art, accent, thumb)) => Slot::Ready(art, accent, thumb),
            None => Slot::Failed(Instant::now()),
        };
        self.slots.insert(key, (slot, self.frame));
    }

    /// Fetches a cover for `thumb` and `slanted`. Returns its accent colour once known.
    pub fn prepare(&mut self, url: &str) -> Option<Rgb> {
        self.get(url, 4, 2).map(|found| found.1)
    }

    /// A cover seen at an angle, once it is ready. It has to be prepared first.
    pub fn slanted(&mut self, url: &str, flat: &Flat, area: Rect) -> Option<&Picture> {
        let cell = self.sixels()?;
        self.thumb(url)?;
        let key = (url.to_string(), flat.key());
        if !self.slanted.iter().any(|s| s.0 == key) {
            // Two for a change of records, and a few more for changes of size.
            if self.slanted.len() >= 4 {
                self.slanted.remove(0);
            }
            self.slanted.push((key.clone(), None));
            let (tx, flat, job) = (self.tx.clone(), *flat, key.clone());
            tokio::task::spawn_blocking(move || {
                let picture = cache::cover_file(&job.0).and_then(|file| {
                    let image = image::load_from_memory(&std::fs::read(file).ok()?).ok()?;
                    Picture::new(&image, &flat, area, cell)
                });
                let _ = tx.send(Loaded::Slanted(job, picture));
            });
        }
        self.slanted.iter().find(|s| s.0 == key)?.1.as_ref()
    }

    pub fn thumb(&self, url: &str) -> Option<&Thumb> {
        match &self.slots.get(&(url.to_string(), 4, 2))?.0 {
            Slot::Ready(_, _, thumb) => Some(thumb),
            _ => None,
        }
    }

    fn get(&mut self, url: &str, w: u16, h: u16) -> Option<(&Art, Rgb)> {
        let key = (url.to_string(), w, h);
        let retry = matches!(self.slots.get(&key), Some((Slot::Failed(at), _)) if at.elapsed() > Duration::from_secs(30));
        if retry || !self.slots.contains_key(&key) {
            self.slots.insert(key.clone(), (Slot::Loading, self.frame));
            let (http, picker, tx, gate) = (self.http.clone(), self.picker.clone(), self.tx.clone(), self.downloads.clone());
            let job = key.clone();
            tokio::spawn(async move {
                let _permit = gate.acquire_owned().await;
                let art = fetch(http, picker, &job).await;
                let _ = tx.send(Loaded::Cover(job, art));
            });
        }
        let slot = self.slots.get_mut(&key)?;
        slot.1 = self.frame;
        match &slot.0 {
            Slot::Ready(art, accent, _) => Some((art, *accent)),
            _ => None,
        }
    }

    /// Draws a cover, or a placeholder while it loads. `area` may be cut off by `clip`.
    /// Returns the cover's accent colour once known.
    pub fn draw(&mut self, url: Option<&str>, area: Rect, clip: Rect, tint: Rgb, buf: &mut Buffer) -> Option<Rgb> {
        let visible = area.intersection(clip);
        if visible.is_empty() {
            return None;
        }
        let found = url.and_then(|u| self.get(u, area.width, area.height));
        let accent = found.as_ref().map(|f| f.1);
        match found {
            Some((Art::Blocks(cells, width), _)) => {
                for y in visible.y..visible.bottom() {
                    for x in visible.x..visible.right() {
                        let i = (y - area.y) as usize * *width as usize + (x - area.x) as usize;
                        if let Some(&(top, bottom)) = cells.get(i) {
                            buf[(x, y)].set_symbol("▀").set_fg(rgb(top)).set_bg(rgb(bottom));
                        }
                    }
                }
            }
            // Pixel images can't be cut off, so only draw them when fully visible.
            Some((Art::Pixels(p), _)) if visible == area => {
                Image::new(p).render(area, buf);
                // The first cell now holds the whole picture as text. Without this, ratatui takes it
                // for a very wide character and never draws whatever comes after it.
                // Its colours must never vary either: any change makes ratatui send the whole picture
                // again, and the terminal wipes the old one first, which shows as flicker.
                buf[(area.x, area.y)]
                    .set_diff_option(CellDiffOption::ForcedWidth(NonZeroU16::MIN))
                    .set_fg(Color::Black)
                    .set_bg(Color::Black);
            }
            _ => {
                for y in visible.y..visible.bottom() {
                    for x in visible.x..visible.right() {
                        buf[(x, y)].set_symbol(" ").set_bg(rgb(tint));
                    }
                }
                let (cx, cy) = (area.x + area.width / 2, area.y + area.height / 2);
                if visible.contains((cx, cy).into()) {
                    buf[(cx, cy)].set_symbol("♪").set_fg(Color::Rgb(90, 90, 100));
                }
            }
        }
        accent
    }
}

pub fn rgb(c: Rgb) -> Color {
    Color::Rgb(c.0, c.1, c.2)
}

async fn fetch(http: reqwest::Client, picker: Picker, key: &Key) -> Option<(Art, Rgb, Thumb)> {
    let (url, w, h) = key.clone();
    let file = cache::cover_file(&url);
    let from = file.clone();
    let again = picker.clone();
    let kept = tokio::task::spawn_blocking(move || {
        let image = image::load_from_memory(&std::fs::read(from?).ok()?).ok()?;
        Some((render(&again, &image, w, h)?, accent(&image), Thumb::new(&image)))
    });
    if let Some(art) = kept.await.ok().flatten() {
        return Some(art);
    }
    let res = http.get(url).timeout(Duration::from_secs(20)).send().await.ok()?.error_for_status().ok()?;
    let bytes = res.bytes().await.ok()?;
    tokio::task::spawn_blocking(move || {
        let image = image::load_from_memory(&bytes).ok()?;
        let art = (render(&picker, &image, w, h)?, accent(&image), Thumb::new(&image));
        if let Some(file) = file {
            cache::write(&file, &bytes);
        }
        Some(art)
    })
    .await
    .ok()?
}

fn render(picker: &Picker, image: &DynamicImage, w: u16, h: u16) -> Option<Art> {
    if picker.protocol_type() == ProtocolType::Halfblocks {
        let small = image.resize_to_fill(w as u32, h as u32 * 2, FilterType::Lanczos3).to_rgb8();
        let at = |x: u32, y: u32| small.get_pixel(x, y).0.into();
        let cells = (0..h as u32).flat_map(|y| (0..w as u32).map(move |x| (x, y)));
        return Some(Art::Blocks(cells.map(|(x, y)| (at(x, y * 2), at(x, y * 2 + 1))).collect(), w));
    }
    let (fw, fh) = picker.font_size();
    let exact = image.resize_to_fill(w as u32 * fw as u32, h as u32 * fh as u32, FilterType::Lanczos3);
    let protocol = picker.new_protocol(exact, Rect::new(0, 0, w, h), Resize::Fit(None)).ok()?;
    Some(Art::Pixels(Box::new(protocol)))
}

/// Picks the cover's most vivid common hue and makes it bright enough to read on black.
fn accent(image: &DynamicImage) -> Rgb {
    let small = image.thumbnail(48, 48).to_rgb8();
    let mut buckets = [(0.0f32, [0.0f32; 3]); 24];
    for p in small.pixels() {
        let c = p.0.map(|v| v as f32 / 255.0);
        let (max, min) = (c[0].max(c[1]).max(c[2]), c[0].min(c[1]).min(c[2]));
        let chroma = max - min;
        if chroma < 0.12 {
            continue;
        }
        let hue = if max == c[0] {
            ((c[1] - c[2]) / chroma).rem_euclid(6.0)
        } else if max == c[1] {
            (c[2] - c[0]) / chroma + 2.0
        } else {
            (c[0] - c[1]) / chroma + 4.0
        };
        let bucket = &mut buckets[(hue * 4.0) as usize % 24];
        let weight = chroma * chroma;
        bucket.0 += weight;
        (0..3).for_each(|i| bucket.1[i] += c[i] * weight);
    }
    let best = buckets.iter().max_by(|a, b| a.0.total_cmp(&b.0)).expect("buckets exist");
    if best.0 < 0.4 {
        return (225, 225, 235); // a grey cover gets a neutral accent
    }
    let c = best.1.map(|v| v / best.0);
    let scale = 0.95 / c[0].max(c[1]).max(c[2]);
    // Blend a little white in, which keeps deep blues and reds legible.
    let [r, g, b] = c.map(|v| (((v * scale) * 0.85 + 0.15).min(1.0) * 255.0) as u8);
    (r, g, b)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::RgbImage;

    #[test]
    fn accent_is_bright_and_keeps_the_hue() {
        let navy = DynamicImage::ImageRgb8(RgbImage::from_pixel(60, 60, image::Rgb([10, 20, 90])));
        let (r, g, b) = accent(&navy);
        assert!(b > 200 && b > r && b > g);
        let grey = DynamicImage::ImageRgb8(RgbImage::from_pixel(60, 60, image::Rgb([90, 90, 90])));
        assert_eq!(accent(&grey), (225, 225, 235));
    }

    #[tokio::test]
    async fn several_pixel_images_can_appear_in_one_frame() {
        let mut picker = Picker::halfblocks();
        picker.set_protocol_type(ProtocolType::Sixel);
        let image = DynamicImage::ImageRgb8(RgbImage::from_pixel(64, 64, image::Rgb([200, 0, 0])));
        let (tx, _) = tokio::sync::mpsc::unbounded_channel();
        let mut gallery = Gallery::new(reqwest::Client::new(), picker.clone(), tx);
        for url in ["a", "b"] {
            let art = render(&picker, &image, 4, 2).unwrap();
            gallery.receive(Loaded::Cover((url.into(), 4, 2), Some((art, (1, 2, 3), Thumb::new(&image)))));
        }
        let screen = Rect::new(0, 0, 20, 6);
        let mut next = Buffer::empty(screen);
        gallery.draw(Some("a"), Rect::new(0, 0, 4, 2), screen, (0, 0, 0), &mut next);
        gallery.draw(Some("b"), Rect::new(8, 0, 4, 2), screen, (0, 0, 0), &mut next);
        next.set_string(0, 4, "text", ratatui::style::Style::default());
        let drawn: Vec<_> = Buffer::empty(screen).diff(&next).iter().map(|(x, y, _)| (*x, *y)).collect();
        for cell in [(0, 0), (8, 0), (0, 4)] {
            assert!(drawn.contains(&cell), "{cell:?} was not drawn");
        }
    }

    #[tokio::test]
    async fn a_moving_background_does_not_resend_the_cover() {
        let mut picker = Picker::halfblocks();
        picker.set_protocol_type(ProtocolType::Sixel);
        let image = DynamicImage::ImageRgb8(RgbImage::from_pixel(64, 64, image::Rgb([200, 0, 0])));
        let (tx, _) = tokio::sync::mpsc::unbounded_channel();
        let mut gallery = Gallery::new(reqwest::Client::new(), picker.clone(), tx);
        gallery.receive(Loaded::Cover(("a".into(), 4, 2), Some((render(&picker, &image, 4, 2).unwrap(), (1, 2, 3), Thumb::new(&image)))));
        let screen = Rect::new(0, 0, 8, 4);
        let mut frame = |background: u8| {
            let mut buf = Buffer::empty(screen);
            buf.set_style(screen, ratatui::style::Style::new().bg(Color::Rgb(background, 0, 0)).fg(Color::Rgb(0, background, 0)));
            gallery.draw(Some("a"), Rect::new(2, 1, 4, 2), screen, (0, 0, 0), &mut buf);
            buf
        };
        let (one, two) = (frame(10), frame(20));
        let sent: Vec<_> = one.diff(&two).iter().map(|c| (c.0, c.1)).collect();
        assert!(sent.contains(&(0, 0)));
        assert!(!sent.iter().any(|(x, y)| (2..6).contains(x) && (1..3).contains(y)), "{sent:?}");
    }

    #[test]
    fn half_blocks_cover_every_cell() {
        let image = DynamicImage::ImageRgb8(RgbImage::from_pixel(64, 64, image::Rgb([200, 0, 0])));
        let Some(Art::Blocks(cells, 10)) = render(&Picker::halfblocks(), &image, 10, 5) else { panic!() };
        assert_eq!(cells, vec![((200, 0, 0), (200, 0, 0)); 50]);
    }
}
