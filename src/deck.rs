//! The turntable scene: a record player on a shelf, seen from above at an angle, with a row of
//! records and the sleeve of the one that is on. It is a small 3D scene drawn in a single colour
//! of ink, with two by four dots in each character.

use crate::{
    art::Thumb,
    model::{Cover, Rgb},
    slant::Flat,
    motion::{BASE, ease, mix},
    stage::{BANDS, Canvas},
};
use ratatui::{
    buffer::{Buffer, Cell, CellDiffOption},
    layout::Rect,
};
use std::{
    f32::consts::{PI, TAU},
    time::Instant,
};

/// Turns per second of a record.
const SPEED: f32 = 100.0 / 3.0 / 60.0;
/// How many seconds it takes to change the record.
const CHANGE: f32 = 3.6;
const SPINES: usize = 15;
/// How far the camera looks down.
const PITCH: f32 = 31.0 * PI / 180.0;
/// How deep the shelf is, and how large the player and the sleeves are.
const DEPTH: f32 = 114.0;
const BODY: V = V(100.0, 78.0, 13.0);
const SLEEVE: f32 = 62.0;
/// The middle of the platter, seen from the player's corner.
const HUB: (f32, f32) = (39.0, 39.5);
const DISC: f32 = 32.0;

/// A point or direction: to the right, away from the viewer, and up.
#[derive(Clone, Copy)]
struct V(f32, f32, f32);

impl V {
    fn plus(self, o: V, times: f32) -> V {
        V(self.0 + o.0 * times, self.1 + o.1 * times, self.2 + o.2 * times)
    }

    fn towards(self, o: V, p: f32) -> V {
        self.plus(V(o.0 - self.0, o.1 - self.1, o.2 - self.2), p)
    }
}

/// Where a thing stands and how it is turned.
#[derive(Clone, Copy)]
struct Place {
    at: V,
    turned: f32,
}

impl Place {
    fn way(&self, x: f32, y: f32, z: f32) -> V {
        let (s, c) = self.turned.sin_cos();
        V(x * c - y * s, x * s + y * c, z)
    }

    fn point(&self, x: f32, y: f32, z: f32) -> V {
        self.at.plus(self.way(x, y, z), 1.0)
    }
}

const PLAYER: Place = Place { at: V(-56.0, 47.0, 0.0), turned: -24.0 * PI / 180.0 };
/// The stand, turned towards the player.
const STAND: Place = Place { at: V(-127.0, 13.0, 0.0), turned: 33.0 * PI / 180.0 };
const ROW: Place = Place { at: V(80.0, 24.0, 0.0), turned: 17.0 * PI / 180.0 };

#[derive(Default)]
pub struct Deck {
    /// The sleeve on the stand, and the one before it while they are being swapped.
    on: Option<Cover>,
    before: Option<Cover>,
    started: bool,
    changing: Option<Instant>,
    turn: f32,
    speed: f32,
    last: Option<Instant>,
}

/// Where the scene is on the screen, in dots.
pub struct Room {
    u: f32,
    /// The middle of the shelf's front edge.
    x: f32,
    y: f32,
    /// Half the length of the shelf, which goes on until both sides of the window.
    half: f32,
    /// Where the middle of the words below is, and how much room they have, in halves of characters.
    pub words: (f32, f32),
    /// The sleeve on the stand.
    pub sleeve: Flat,
}

impl Room {
    /// For a window of any shape, with its width in characters and its height in halves of them. The
    /// scene gets as large as it can, and is in the middle together with the words below it.
    pub fn new(w: f32, tall: f32) -> Self {
        let (w, tall) = (w * 2.0, tall * 2.0);
        let u = (tall * 0.70 / 98.0).min(w / 268.0).max(0.2);
        let below = (tall * 0.27).min(70.0 * u);
        let top = (tall - 98.0 * u - below) / 2.0;
        let (x, y) = (w / 2.0, top + 87.0 * u);
        let half = (w / 2.0 / u - 3.0).max(131.0);
        let words = ((top + 98.0 * u + below * 0.40) / 2.0, below * 0.70 / 2.0);
        let mut room = Self { u, x, y, half, words, sleeve: Flat { corner: (0.0, 0.0), across: (1.0, 0.0), up: (0.0, -1.0) } };
        room.sleeve = room.flat(STAND.point(0.0, 0.0, LEDGE), STAND.way(SLEEVE, 0.0, 0.0), V(0.0, 0.0, SLEEVE));
        room
    }

    fn flat(&self, corner: V, across: V, up: V) -> Flat {
        let o = self.spot(corner);
        let edge = |e: V| {
            let p = self.spot(corner.plus(e, 1.0));
            (p.0 - o.0, p.1 - o.1)
        };
        Flat { corner: (o.0, o.1), across: edge(across), up: edge(up) }
    }

    /// Where a point is on the screen, and how far away.
    fn spot(&self, p: V) -> (f32, f32, f32) {
        let (s, c) = PITCH.sin_cos();
        (self.x + p.0 * self.u, self.y - (p.1 * s + p.2 * c) * self.u, p.1 * c - p.2 * s)
    }
}

/// How high the sleeve stands.
const LEDGE: f32 = 3.2;

/// The scene is drawn this much finer than the dots, which makes shades of its patterns and smooths
/// its edges.
const FINER: usize = 2;

/// Dots of ink, and how far away what they show is.
struct Ink<'a> {
    room: &'a Room,
    w: usize,
    h: usize,
    dots: Vec<bool>,
    far: Vec<f32>,
}

#[derive(Clone, Copy, PartialEq)]
enum Side {
    Top,
    Front,
    Left,
    Right,
}

/// Decides dot by dot whether a shade from 0 to 1 gets ink, in an even pattern.
fn shade(x: i32, y: i32, amount: f32) -> bool {
    const ORDER: [[u8; 4]; 4] = [[0, 8, 2, 10], [12, 4, 14, 6], [3, 11, 1, 9], [15, 7, 13, 5]];
    amount > (ORDER[(y & 3) as usize][(x & 3) as usize] as f32 + 0.5) / 16.0
}

impl Ink<'_> {
    /// How much ink there is in a dot of the screen, from 0 to 1.
    fn level(&self, x: usize, y: usize) -> f32 {
        let inked = (0..FINER * FINER).filter(|i| self.dots[(y * FINER + i / FINER) * self.w + x * FINER + i % FINER]);
        inked.count() as f32 / (FINER * FINER) as f32
    }

    fn put(&mut self, x: usize, y: usize, far: f32, ink: impl FnOnce() -> Option<bool>) {
        let i = y * self.w + x;
        if far < self.far[i] && let Some(ink) = ink() {
            (self.dots[i], self.far[i]) = (ink, far);
        }
    }

    /// The dots between two corners.
    fn within(&self, x0: f32, y0: f32, x1: f32, y1: f32) -> (std::ops::Range<usize>, std::ops::Range<usize>) {
        let to = |v: f32, most: usize| (v.max(0.0) as usize).min(most);
        (to(x0, self.w)..to(x1.ceil() + 1.0, self.w), to(y0, self.h)..to(y1.ceil() + 1.0, self.h))
    }

    /// A flat piece that starts in a corner and reaches along two edges. `color` gets the place on
    /// it from 0 to 1 and the dot, and says whether there is ink, or nothing where there is a hole.
    fn face(&mut self, corner: V, a: V, b: V, color: impl Fn(f32, f32, i32, i32) -> Option<bool>) {
        let o = self.room.spot(corner);
        let edge = |e: V| {
            let p = self.room.spot(corner.plus(e, 1.0));
            (p.0 - o.0, p.1 - o.1, p.2 - o.2)
        };
        let (a, b) = (edge(a), edge(b));
        let area = a.0 * b.1 - a.1 * b.0;
        if area.abs() < 0.05 {
            return;
        }
        let ends = |o: f32, a: f32, b: f32| (o + a.min(0.0) + b.min(0.0), o + a.max(0.0) + b.max(0.0));
        let ((x0, x1), (y0, y1)) = (ends(o.0, a.0, b.0), ends(o.1, a.1, b.1));
        let (columns, rows) = self.within(x0, y0, x1, y1);
        for y in rows {
            for x in columns.clone() {
                let (dx, dy) = (x as f32 + 0.5 - o.0, y as f32 + 0.5 - o.1);
                let (p, q) = ((dx * b.1 - dy * b.0) / area, (dy * a.0 - dx * a.1) / area);
                if (0.0..1.0).contains(&p) && (0.0..1.0).contains(&q) {
                    self.put(x, y, o.2 + a.2 * p + b.2 * q, || color(p, q, x as i32, y as i32));
                }
            }
        }
    }

    /// A box, whose top may be pushed to the side. `color` gets the side and the place on it.
    fn block(&mut self, place: &Place, at: V, size: V, lean: f32, color: impl Fn(Side, f32, f32, i32, i32) -> bool) {
        let corner = |x: f32, y: f32, z: f32| place.point(at.0 + x, at.1 + y, at.2 + z);
        let (wide, deep, up) = (place.way(size.0, 0.0, 0.0), place.way(0.0, size.1, 0.0), place.way(lean, 0.0, size.2));
        let mut side = |side: Side, from: V, a: V, b: V, w: f32, h: f32| {
            self.face(from, a, b, |p, q, x, y| Some(color(side, p * w, q * h, x, y)));
        };
        side(Side::Front, corner(0.0, 0.0, 0.0), wide, up, size.0, size.2);
        side(Side::Left, corner(0.0, 0.0, 0.0), deep, up, size.1, size.2);
        side(Side::Right, corner(size.0, 0.0, 0.0), deep, up, size.1, size.2);
        side(Side::Top, corner(lean, 0.0, size.2), wide, deep, size.0, size.1);
    }

    /// A flat round thing. `color` gets the place from its middle, with its edge at 1.
    fn round(&mut self, middle: V, a: V, b: V, color: impl Fn(f32, f32, i32, i32) -> Option<bool>) {
        let twice = |v: V| V(v.0 * 2.0, v.1 * 2.0, v.2 * 2.0);
        self.face(middle.plus(a, -1.0).plus(b, -1.0), twice(a), twice(b), |p, q, x, y| {
            let (p, q) = (p * 2.0 - 1.0, q * 2.0 - 1.0);
            if p * p + q * q > 1.0 { None } else { color(p, q, x, y) }
        });
    }

    /// An upright cylinder: many flat ones on top of each other.
    fn drum(&mut self, place: &Place, at: V, r: f32, high: f32, color: impl Fn(bool, f32, f32, i32, i32) -> bool) {
        let steps = (high * self.room.u * 1.3).ceil().max(1.0) as usize;
        let (a, b) = (place.way(r, 0.0, 0.0), place.way(0.0, r, 0.0));
        for i in 0..=steps {
            let middle = place.point(at.0, at.1, at.2 + high * i as f32 / steps as f32);
            self.round(middle, a, b, |p, q, x, y| Some(color(i == steps, p, q, x, y)));
        }
    }

    /// A rod with an empty edge around it, so that it stands out from what is behind.
    fn rod(&mut self, a: V, b: V, thick: f32) {
        let (a, b) = (self.room.spot(a), self.room.spot(b));
        let half = thick * self.room.u / 2.0;
        let edge = half + 1.1 * FINER as f32;
        let (columns, rows) = self.within(a.0.min(b.0) - edge, a.1.min(b.1) - edge, a.0.max(b.0) + edge, a.1.max(b.1) + edge);
        let (dx, dy) = (b.0 - a.0, b.1 - a.1);
        for y in rows {
            for x in columns.clone() {
                let (px, py) = (x as f32 + 0.5 - a.0, y as f32 + 0.5 - a.1);
                let along = ((px * dx + py * dy) / (dx * dx + dy * dy).max(0.001)).clamp(0.0, 1.0);
                let off = (px - along * dx).hypot(py - along * dy);
                if off < edge {
                    self.put(x, y, a.2 + (b.2 - a.2) * along - 1.0, || Some(off < half));
                }
            }
        }
    }

    /// A record. Its shine stays where the light is, while marks and label go round.
    fn record(&mut self, middle: V, a: V, b: V, turn: f32) {
        let angle = turn * TAU;
        self.round(middle, a, b, |x, y, dx, dy| {
            let d = x.hypot(y);
            let a = y.atan2(x);
            let label = 0.36;
            if d < 0.045 {
                return Some(true);
            }
            if d < 0.10 || (label..label + 0.05).contains(&d) {
                return Some(false);
            }
            if d < label {
                // Two halves, and a dot in the darker one, make the turning easy to see.
                let spot = (x + 0.23 * angle.cos()).hypot(y + 0.23 * angle.sin()) < 0.075;
                return Some((a - angle).cos() > 0.0 || spot || shade(dx, dy, 0.2));
            }
            if d > 0.965 {
                return Some(true);
            }
            // The gaps between songs.
            if [0.55, 0.70, 0.85].iter().any(|gap| (d - gap).abs() < 0.018) {
                return Some(shade(dx, dy, 0.42));
            }
            // Light falls on it in two opposite wedges, which tremble as it turns.
            let shine = (a - 2.2 + 0.07 * (angle * 2.0).sin()).cos().powi(2).powi(8);
            let ring = (d * 11.0) as i32;
            let mark = (a - angle + ring as f32 * 2.4).rem_euclid(PI) < 0.30 && ring % 2 == 0;
            Some(shade(dx, dy, 0.04 + 0.80 * shine + if mark { 0.34 } else { 0.0 }))
        });
    }
}

/// Whether a place on a side is near one of its edges.
fn rim((p, q): (f32, f32), (w, h): (f32, f32), near: f32) -> bool {
    p < near || q < near || p > w - near || q > h - near
}

fn between(t: f32, from: f32, to: f32) -> f32 {
    let t = ((t - from) / (to - from)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn hash(n: usize) -> f32 {
    let n = (n as u32 ^ 0x9e37_79b9).wrapping_mul(0x85eb_ca6b);
    let n = (n ^ (n >> 13)).wrapping_mul(0xc2b2_ae35);
    (n ^ (n >> 16)) as f32 / u32::MAX as f32
}

fn key(cover: Option<&Cover>) -> Option<&str> {
    cover.and_then(|c| c.url(0))
}

/// The place on the shelf that a sleeve belongs to.
fn slot(cover: Option<&Cover>) -> Option<usize> {
    Some(key(cover)?.bytes().fold(7usize, |a, b| a.wrapping_mul(31).wrapping_add(b as usize)) % SPINES)
}

impl Deck {
    /// Moves on to the next frame. Returns whether something moves that needs every frame.
    pub fn step(&mut self, cover: Option<&Cover>, playing: bool, still: bool) -> bool {
        let now = Instant::now();
        let dt = self.last.replace(now).map_or(0.0, |l| (now - l).as_secs_f32().min(0.2));
        if !self.started || (still && key(cover) != key(self.on.as_ref())) {
            (self.on, self.started) = (cover.cloned(), true);
        } else if key(cover) != key(self.on.as_ref()) && self.time().is_none_or(|t| t > CHANGE * 0.6) {
            // A change that comes in the middle of another waits until the sleeve has arrived.
            self.before = std::mem::replace(&mut self.on, cover.cloned());
            self.changing = Some(now);
        }
        if self.time().is_none() {
            (self.changing, self.before) = (None, None);
        }
        if still {
            return false;
        }
        let spinning = playing && self.time().is_none_or(|t| t > 3.0);
        // The platter takes a moment to get going and to stop.
        let target = if spinning { SPEED } else { 0.0 };
        self.speed += (target - self.speed) * (1.0 - (-dt * 5.0).exp());
        self.turn = (self.turn + self.speed * dt).fract();
        self.changing.is_some() || (!spinning && self.speed > 0.01)
    }

    fn time(&self) -> Option<f32> {
        self.changing.map(|c| c.elapsed().as_secs_f32()).filter(|t| *t < CHANGE)
    }

    /// The sleeve that is standing still on the stand, if there is one.
    pub fn standing(&self) -> Option<&Cover> {
        match self.time() {
            Some(t) if t < 0.95 => self.before.as_ref(),
            Some(t) if t < 2.2 => None,
            _ => self.on.as_ref(),
        }
    }

    /// The sleeves whose pictures are needed for moving them.
    pub fn moving(&self) -> [Option<&Cover>; 2] {
        if self.changing.is_some() { [self.before.as_ref(), self.on.as_ref()] } else { [self.on.as_ref(), None] }
    }

    /// Draws everything, except for the picture on the sleeve that is standing still if it is `ready`. `through` is how far the needle
    /// has got, from 0 to 1.
    #[allow(clippy::too_many_arguments)]
    pub fn show(&self, buf: &mut Buffer, area: Rect, canvas: &Canvas, room: &Room, color: Rgb, bars: &[f32], pulse: f32, through: f32, thumbs: [Option<&Thumb>; 2], ready: bool) {
        let (w, h, more) = (canvas.w * 2 * FINER, canvas.h * 2 * FINER, FINER as f32);
        let finer = Room { u: room.u * more, x: room.x * more, y: room.y * more, ..*room };
        let mut ink = Ink { room: &finer, w, h, dots: vec![false; w * h], far: vec![f32::MAX; w * h] };
        let u = room.u;
        // How much of a thing is one dot.
        let dot = 1.0 / u;
        let t = self.time().unwrap_or(CHANGE);
        let straight = Place { at: V(0.0, 0.0, 0.0), turned: 0.0 };
        // The shelf: a board with some grain, on two brackets.
        ink.block(&straight, V(-room.half, 0.0, -6.0), V(room.half * 2.0, DEPTH, 6.0), 0.0, |side, p, q, x, y| match side {
            Side::Top => {
                let line = (q / 7.0) as usize;
                let grain = hash(line * 31 + ((p + hash(line) * 90.0) / 34.0) as usize) > 0.62 && q % 7.0 < 1.9 * dot;
                q < 1.6 * dot || q > DEPTH - 2.0 * dot || rim((p, 9.0), (room.half * 2.0, 18.0), dot) || (grain && x % 5 != 0)
            }
            _ => q > 6.0 - dot || shade(x, y, 0.62),
        });
        for x in [-98.0, 90.0] {
            ink.block(&straight, V(x, 1.0, -11.0), V(8.0, 2.0, 5.0), 0.0, |_, _, _, x, y| shade(x, y, 0.8));
        }
        // Shadows, which fall to the right.
        let mut shadow = |place: &Place, at: V, w: f32, d: f32| {
            ink.face(place.point(at.0, at.1, 0.1), place.way(w, 0.0, 0.0), place.way(0.0, d, 0.0), |_, _, _, _| Some(false));
        };
        shadow(&PLAYER, V(-3.0, -1.5, 0.0), BODY.0 + 8.0, BODY.1 + 3.0);
        shadow(&ROW, V(-3.0, -4.0, 0.0), 62.0, 50.0);
        shadow(&STAND, V(2.0, -6.0, 0.0), SLEEVE + 4.0, 24.0);

        // The records. They hop with the music, low notes on the left.
        let filed = |i: usize| {
            let (old, new) = (slot(self.before.as_ref()), slot(self.on.as_ref()));
            // The one on the stand has left a gap.
            !(Some(i) == new && t > 1.45 || self.changing.is_some() && Some(i) == old && t < 1.65)
        };
        let mut x = 0.0;
        let mut spines = [(0.0, 0.0, 0.0, 0.0); SPINES];
        for (i, spine) in spines.iter_mut().enumerate() {
            let (thick, tall) = (2.7 + (hash(i) * 3.0).floor() * 0.6, 51.0 + hash(i + 40) * 2.5);
            // The last ones lean against the others.
            let lean = [-7.0, -4.5][..].get(SPINES - 1 - i).copied().unwrap_or(0.0);
            x += if lean < 0.0 { 2.6 } else { 0.0 };
            *spine = (x, thick, tall, lean);
            x += thick;
            if !filed(i) {
                continue;
            }
            let band = (i * BANDS * 9 / 10 / SPINES).min(bars.len().saturating_sub(1));
            let hop = bars.get(band).copied().unwrap_or(0.0).powi(2) * 5.0;
            let style = (hash(i + 80) * 6.0) as u32;
            ink.block(&ROW, V(spine.0, hash(i + 20) * 1.2, hop), V(thick, 43.0, tall), lean, |side, p, q, x, y| match side {
                // Every sleeve ends in a dark line, which tells it from the next one.
                Side::Front if p > thick - 0.9 * dot => false,
                Side::Front => {
                    let up = q / tall;
                    match style {
                        0 => true,
                        1 => shade(x, y, 0.55) || !(0.06..0.94).contains(&up),
                        2 => !(0.78..0.84).contains(&up) && !(0.12..0.18).contains(&up),
                        // Lettering along the spine.
                        3 => !(0.25..0.80).contains(&up) || hash(i * 97 + (q * 0.8) as usize) > 0.62,
                        4 => shade(x, y, 0.3) || up > 0.9 || (0.2..0.26).contains(&up),
                        _ => up > 0.55 || shade(x, y, 0.5),
                    }
                }
                // The open edges of the sleeves, with the record's edge in between.
                Side::Top => p < thick - 1.3 * dot && (p < 1.2 * dot || q < 1.5 * dot || q > 41.5 || shade(x, y, if style % 2 == 0 { 0.7 } else { 0.25 })),
                Side::Left if i == 0 || lean < 0.0 => {
                    // A little cover: a sun over hills.
                    let (p, q) = (p / 43.0, q / tall);
                    let hills = q < 0.30 + 0.10 * (p * 9.0).sin() + 0.05 * (p * 23.0).cos();
                    let sun = ((p - 0.55) * 0.8).hypot(q - 0.62) < 0.18;
                    rim((p, q), (1.0, 1.0), 0.035) || sun || (hills && shade(x, y, 0.5))
                }
                Side::Left | Side::Right => rim((p, q), (43.0, tall), 1.2 * dot) || shade(x, y, 0.12),
            });
        }

        // The stand: an easel with a ledge.
        let half = SLEEVE / 2.0;
        let peak = STAND.point(half, 9.0, SLEEVE * 0.72);
        for side in [-1.0, 1.0] {
            ink.rod(STAND.point(half + side * 17.0, 2.0, 0.0), peak, 1.6);
        }
        ink.rod(STAND.point(half, 24.0, 0.0), peak, 1.2);
        ink.block(&STAND, V(5.0, -5.0, 0.0), V(SLEEVE - 10.0, 8.0, LEDGE), 0.0, |side, p, q, x, y| match side {
            Side::Top => rim((p, q), (SLEEVE - 10.0, 8.0), 1.4 * dot),
            _ => q > LEDGE - dot || shade(x, y, 0.5),
        });
        if self.standing().is_some() {
            // The sleeve's own edge, which gives it some thickness.
            ink.block(&STAND, V(0.0, 0.1, LEDGE), V(SLEEVE, 2.0, SLEEVE), 0.0, |side, _, _, _, _| side != Side::Front);
        }

        // The player: a box of brushed metal on four feet.
        const FEET: f32 = 3.5;
        for (x, y) in [(5.0, 5.0), (95.0, 5.0), (95.0, 73.0)] {
            ink.drum(&PLAYER, V(x, y, 0.0), 4.0, FEET, |_, p, _, _, _| p < 0.2);
        }
        let running = self.speed > SPEED * 0.5;
        let lamp = 1.6 + 1.6 * pulse;
        ink.block(&PLAYER, V(0.0, 0.0, FEET), BODY, 0.0, |side, p, q, x, y| match side {
            Side::Top => {
                let near = |x: f32, y: f32| (p - x).hypot(q - y);
                if rim((p, q), (BODY.0, BODY.1), 1.5 * dot) {
                    return true;
                }
                if rim((p, q), (BODY.0, BODY.1), 3.2 * dot) {
                    return false;
                }
                // The start button, the lamp and the speed slider.
                if (4.0..13.0).contains(&p) && (4.0..12.5).contains(&q) {
                    return !rim((p - 4.0, q - 4.0), (9.0, 8.5), 1.4) && (running || shade(x, y, 0.35));
                }
                if near(18.5, 8.0) < 3.2 {
                    return near(18.5, 8.0) < lamp;
                }
                if (91.0..95.5).contains(&p) && (7.0..40.0).contains(&q) {
                    return (21.5..26.0).contains(&q) || (92.7..93.8).contains(&p);
                }
                // A shadow under the platter.
                if (p - HUB.0 - 1.5).hypot(q - HUB.1 + 2.0) < 36.8 || near(86.0, 61.0) < 10.5 {
                    return false;
                }
                shade(x, y, 0.60)
            }
            Side::Front => q > BODY.2 - 1.2 * dot || q < 1.2 * dot || shade(x, y, 0.20),
            _ => rim((p, q), (BODY.1, BODY.2), 1.2 * dot) || shade(x, y, 0.10),
        });

        // The platter, with the dots on its rim that seem to stand still at the right speed.
        let top = FEET + BODY.2;
        ink.drum(&PLAYER, V(HUB.0, HUB.1, top), 34.5, 4.2, |upper, p, q, x, y| {
            let dots = ((q.atan2(p) / TAU + self.turn * 0.05) * 54.0).rem_euclid(1.0) < 0.5;
            if upper { p.hypot(q) > 0.955 || shade(x, y, 0.14) } else { dots }
        });
        let hub = PLAYER.point(HUB.0, HUB.1, top + 4.4);
        ink.drum(&PLAYER, V(HUB.0, HUB.1, top + 4.2), 1.1, 2.5, |_, _, _, _, _| true);

        // A record goes back into its sleeve, and the next one comes out: it rises, turns to face
        // us and slips behind the cover.
        let away = match t {
            t if t < 0.35 => Some(0.0),
            t if t < 0.95 => Some(between(t, 0.35, 0.95)),
            t if t < 2.25 => None,
            t if t < 2.95 => Some(1.0 - between(t, 2.25, 2.95)),
            _ => Some(0.0),
        };
        if let Some(p) = away.filter(|_| self.on.is_some() || self.before.is_some()) {
            // Just behind the cover.
            let sleeve = STAND.point(half, 1.0, LEDGE + half);
            let mut at = hub.towards(sleeve, p);
            at.2 += (p * PI).sin() * 10.0;
            let size = DISC * (1.0 - 0.14 * p);
            let (tilt, turned) = ((p * 1.3).min(1.0) * PI / 2.0, PLAYER.turned + (STAND.turned - PLAYER.turned) * p);
            let flat = Place { at, turned };
            ink.record(at, flat.way(size, 0.0, 0.0), flat.way(0.0, size * tilt.cos(), size * tilt.sin()), self.turn);
        }

        // The arm rests beside the platter and moves inwards as the song goes on.
        let pivot = (86.0, 61.0);
        let lifted = if self.changing.is_some() { (1.0 - between(t, 3.1, 3.55) + 1.0 - between(t, 0.0, 0.3)).clamp(0.0, 1.0) } else { 0.0 };
        // Up first, then aside.
        let aside = between(lifted, 0.25, 1.0);
        let groove = 30.0 - 16.0 * through.clamp(0.0, 1.0);
        let reach = groove + (40.0 - groove) * aside;
        let long = 49.0;
        let (cx, cy) = (HUB.0 - pivot.0, HUB.1 - pivot.1);
        let far = f32::hypot(cx, cy);
        let turn = ((far * far + long * long - reach * reach) / (2.0 * far * long)).clamp(-1.0, 1.0).acos();
        let angle = cy.atan2(cx) + turn;
        let arm = |l: f32, z: f32| PLAYER.point(pivot.0 + angle.cos() * l, pivot.1 + angle.sin() * l, top + z);
        ink.drum(&PLAYER, V(pivot.0, pivot.1, top), 8.6, 2.4, |upper, p, q, x, y| p.hypot(q) > 0.82 || (!upper && shade(x, y, 0.5)));
        ink.drum(&PLAYER, V(pivot.0, pivot.1, top + 2.4), 4.2, 6.0, |upper, p, _, _, _| upper || p < -0.1);
        let up = lifted * 6.0;
        ink.rod(arm(-6.5, 8.6), arm(-12.5, 8.4), 5.2);
        ink.rod(arm(-6.0, 9.0), arm(long * 0.80, 7.6 + up * 0.8), 1.7);
        ink.rod(arm(long * 0.80, 7.6 + up * 0.8), arm(long, 6.0 + up), 3.4);

        self.print(buf, area, canvas, &ink, color);

        let mut sleeve = |flat: &Flat, cover: Option<&Cover>, thumb: Option<&Thumb>, ready: bool| {
            let plain = cover.and_then(|c| c.color).unwrap_or((90, 90, 100));
            sleeve(buf, area, canvas, &ink, color, flat, (plain, thumb), ready);
        };
        // A sleeve turns on its way to the shelf, until only its spine is to be seen.
        let on_the_way = |cover: Option<&Cover>, p: f32| {
            let (x, thick, _, _) = spines[slot(cover).unwrap_or(0)];
            let from = STAND.point(0.0, 0.0, LEDGE);
            let to = ROW.point(x + thick / 2.0, 0.0, 0.0);
            let mut at = from.towards(to, p);
            // Over the player, and into the row from above.
            at.2 += (p * PI).sin() * 6.0;
            let turned = STAND.turned + (PI / 2.0 - STAND.turned) * p * p;
            let size = SLEEVE + (52.0 - SLEEVE) * p;
            let mut flat = room.flat(at, Place { at, turned }.way(size, 0.0, 0.0), V(0.0, 0.0, size));
            // Never too thin to be seen.
            if flat.across.0.abs() < thick * u {
                flat.across.0 = thick * u;
            }
            flat
        };
        if self.changing.is_some() && (0.95..1.65).contains(&t) {
            sleeve(&on_the_way(self.before.as_ref(), between(t, 0.95, 1.65)), self.before.as_ref(), thumbs[0], false);
        }
        if self.changing.is_some() && (1.45..2.2).contains(&t) {
            sleeve(&on_the_way(self.on.as_ref(), 1.0 - between(t, 1.45, 2.2)), self.on.as_ref(), thumbs[1], false);
        }
        if let Some(cover) = self.standing() {
            let old = self.time().is_some_and(|t| t < 0.95);
            let thumb = if old || self.changing.is_none() { thumbs[0] } else { thumbs[1] };
            sleeve(&room.sleeve, Some(cover), thumb, ready);
        }
    }

    fn print(&self, buf: &mut Buffer, area: Rect, canvas: &Canvas, ink: &Ink, color: Rgb) {
        for row in 0..canvas.h / 2 {
            for col in 0..canvas.w {
                let dots: [f32; 8] = std::array::from_fn(|i| ink.level(col * 2 + i % 2, row * 4 + i / 2));
                let cell = &mut buf[(area.x + col as u16, area.y + row as u16)];
                if dots == [0.0; 8] || cell.diff_option != CellDiffOption::None {
                    continue;
                }
                let back = mix(canvas.at(col, row * 2), canvas.at(col, row * 2 + 1), 0.5);
                fill(cell, dots.map(|d| mix(back, color, d)));
            }
        }
    }
}

/// Shows two by four dots with characters that every font has, cut in half either way. Each half gets
/// the average of its dots, and of the two ways the one that is closer to them is taken.
fn fill(cell: &mut Cell, dots: [Rgb; 8]) {
    let average = |half: &dyn Fn(usize) -> bool| {
        let mut sum = [0.0f32; 3];
        for c in dots.iter().enumerate().filter(|d| half(d.0)).map(|d| d.1) {
            sum = [sum[0] + c.0 as f32, sum[1] + c.1 as f32, sum[2] + c.2 as f32];
        }
        sum.map(|s| s / 4.0)
    };
    let off = |half: &dyn Fn(usize) -> bool, c: [f32; 3]| -> f32 {
        let one = |d: &Rgb| (d.0 as f32 - c[0]).powi(2) + (d.1 as f32 - c[1]).powi(2) + (d.2 as f32 - c[2]).powi(2);
        dots.iter().enumerate().filter(|d| half(d.0)).map(|d| one(d.1)).sum()
    };
    let split = |half: &dyn Fn(usize) -> bool| {
        let other = |i: usize| !half(i);
        let (a, b) = (average(half), average(&other));
        (off(half, a) + off(&other, b), a, b)
    };
    let (rows, columns) = (split(&|i| i < 4), split(&|i| i % 2 == 0));
    let (symbol, (_, a, b)) = if columns.0 < rows.0 * 0.8 { ("▌", columns) } else { ("▀", rows) };
    // Tiny differences aren't worth sending to the terminal.
    let even = |c: [f32; 3]| crate::art::rgb((c[0] as u8 & !3, c[1] as u8 & !3, c[2] as u8 & !3));
    let (a, b) = (even(a), even(b));
    cell.set_symbol(if a == b { "█" } else { symbol }).set_fg(a).set_bg(b);
}

/// Draws a sleeve in colour. If its picture is `ready`, only the edges around that are left to do.
#[allow(clippy::too_many_arguments)]
fn sleeve(buf: &mut Buffer, area: Rect, canvas: &Canvas, ink: &Ink, color: Rgb, flat: &Flat, (plain, thumb): (Rgb, Option<&Thumb>), ready: bool) {
    for at in flat.cells(area).positions() {
        let on = flat.dots(at.x, at.y);
        let cell = &mut buf[(area.x + at.x, area.y + at.y)];
        if on == 0 || (on == 255 && ready) || cell.diff_option != CellDiffOption::None {
            continue;
        }
        let wall = mix(canvas.at(at.x as usize, at.y as usize * 2), canvas.at(at.x as usize, at.y as usize * 2 + 1), 0.5);
        fill(cell, std::array::from_fn(|i| {
            if on >> i & 1 == 1 {
                let (p, q) = flat.place((at.x as usize * 2 + i % 2) as f32 + 0.5, (at.y as usize * 4 + i / 2) as f32 + 0.5);
                thumb.map_or(plain, |t| t.at(p.clamp(0.0, 1.0), 1.0 - q.clamp(0.0, 1.0)))
            } else {
                mix(wall, color, ink.level(at.x as usize * 2 + i % 2, at.y as usize * 4 + i / 2))
            }
        }));
    }
}

/// The light on the wall behind the shelf. It stays as it is, so that only what moves has to be
/// sent to the terminal.
pub fn wall(canvas: &mut Canvas, room: &Room, accent: Rgb, tint: Rgb) {
    let (cx, cy) = (room.x / 2.0, (room.y - 42.0 * room.u) / 2.0);
    let reach = 78.0 * room.u;
    let back = mix(BASE, tint, 0.16);
    canvas.each(|x, y| {
        let d = ((x - cx) / reach).hypot((y - cy) / (reach * 0.62));
        mix(back, mix(tint, accent, 0.5), ease(1.0 - d) * 0.20)
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn cover(n: u32) -> Cover {
        serde_json::from_value(serde_json::json!({"files": [[80, format!("https://x/{n}.jpg")]], "color": [n, 90, 120]})).unwrap()
    }

    #[test]
    fn the_record_is_changed_with_the_album() {
        let (one, two) = (cover(1), cover(2));
        let mut deck = Deck::default();
        assert!(!deck.step(Some(&one), true, false) && deck.standing() == Some(&one));
        assert!(deck.step(Some(&two), true, false));
        assert_eq!(deck.standing(), Some(&one));
        let start = deck.changing.unwrap();
        for (secs, standing) in [(1.5, None), (2.5, Some(&two)), (4.0, Some(&two))] {
            deck.changing = Some(start - Duration::from_secs_f32(secs));
            assert_eq!(deck.standing(), standing);
        }
        deck.step(Some(&two), true, false);
        assert!(deck.changing.is_none());
        // Without animations the new one is simply there.
        assert!(!deck.step(Some(&one), true, true) && deck.standing() == Some(&one));
    }

    #[test]
    fn it_fits_any_size_at_any_moment() {
        for (w, h) in [(70, 18), (70, 60), (90, 45), (150, 44), (240, 20), (300, 90)] {
            let area = Rect::new(0, 0, w, h);
            {
                let room = Room::new(w as f32, h as f32 * 2.0);
                // The words stay below the shelf and inside the window.
                assert!(room.words.0 - room.words.1 / 2.0 > room.y / 2.0 && room.words.0 + room.words.1 / 2.0 < h as f32 * 2.0);
                assert!(room.x - room.half * room.u >= 0.0 && room.y - 87.0 * room.u >= 0.0);
                let place = room.sleeve.cells(area);
                assert!(place.width > 8 && place.right() < w && place.bottom() < h, "{place:?}");
                let mut deck = Deck::default();
                deck.step(Some(&cover(1)), true, false);
                deck.step(Some(&cover(2)), true, false);
                let start = deck.changing.unwrap();
                for i in 0..40 {
                    deck.changing = Some(start - Duration::from_millis(i * 100));
                    let mut canvas = Canvas::new(area);
                    wall(&mut canvas, &room, (250, 200, 90), (60, 40, 30));
                    let mut buf = Buffer::empty(area);
                    canvas.show(&mut buf, area);
                    deck.show(&mut buf, area, &canvas, &room, (240, 230, 220), &[1.0; BANDS], 1.0, i as f32 / 40.0, [None, None], false);
                    assert!(buf.content.iter().any(|c| c.symbol() == "▌" || c.symbol() == "▀"));
                }
            }
        }
    }

    #[test]
    fn dots_become_halves() {
        let (on, off) = ((200, 200, 200), (0, 0, 0));
        let show = |on_at: &dyn Fn(usize) -> bool| {
            let mut cell = Cell::default();
            fill(&mut cell, std::array::from_fn(|i| if on_at(i) { on } else { off }));
            (cell.symbol().to_string(), cell.fg, cell.bg)
        };
        let color = |v| crate::art::rgb((v, v, v));
        assert_eq!(show(&|i| i < 4), ("▀".into(), color(200), color(0)));
        assert_eq!(show(&|i| i % 2 == 1), ("▌".into(), color(0), color(200)));
        assert_eq!(show(&|_| true).0, "█");
        // An even pattern becomes an even shade.
        assert_eq!(show(&|i| (i % 2 + i / 2) % 2 == 0).1, color(100));
    }
}
