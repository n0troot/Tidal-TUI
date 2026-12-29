//! Remembers the queue, the place in the song and the settings between runs, on this PC only.

use crate::{
    app::{App, Repeat, Wave},
    auth::data_dir,
    model::Track,
    stage::Scene,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

const MOST_TRACKS: usize = 500;

#[derive(Serialize, Deserialize, Default, Debug, PartialEq)]
#[serde(default)]
pub struct Memory {
    /// Only if it was ever chosen here; otherwise Tidal's own volume applies.
    volume: Option<f32>,
    shuffle: bool,
    repeat: u8,
    wave: u8,
    scene: u8,
    queue: Vec<Track>,
    current: Option<usize>,
    position: f64,
    pub country: Option<String>,
}

const REPEATS: [Repeat; 3] = [Repeat::Off, Repeat::All, Repeat::One];
const WAVES: [Wave; 3] = [Wave::Bars, Wave::Mirror, Wave::Scope];

fn index_of<T: PartialEq>(all: &[T], one: &T) -> u8 {
    all.iter().position(|x| x == one).unwrap_or(0) as u8
}

fn path() -> Option<PathBuf> {
    Some(data_dir().ok()?.join("tui-state.json"))
}

pub fn load() -> Memory {
    path().and_then(|p| std::fs::read(p).ok()).and_then(|b| serde_json::from_slice(&b).ok()).unwrap_or_default()
}

pub fn forget() {
    if let Some(p) = path() {
        let _ = std::fs::remove_file(p);
    }
}

pub fn save(memory: &Memory) {
    let (Some(path), Ok(text)) = (path(), serde_json::to_vec(memory)) else { return };
    // Replaced in one go, so that being killed midway can't leave half a file.
    let fresh = path.with_extension("new");
    if std::fs::write(&fresh, text).is_ok() {
        let _ = std::fs::rename(&fresh, &path);
    }
}

impl App {
    pub fn memory(&self) -> Memory {
        // Of a very long queue, the part around the current track.
        let from = self.current.unwrap_or(0).saturating_sub(MOST_TRACKS / 5);
        Memory {
            volume: self.chosen_volume().map(|v| (v * 100.0).round() / 100.0),
            shuffle: self.shuffle,
            repeat: index_of(&REPEATS, &self.repeat),
            wave: index_of(&WAVES, &self.wave),
            scene: index_of(&Scene::ALL, &self.stage.scene),
            queue: self.queue.iter().skip(from).take(MOST_TRACKS).cloned().collect(),
            current: self.current.map(|c| c - from),
            position: self.live_position().floor(),
            country: Some(self.country.clone()),
        }
    }

    pub fn remember(&mut self, m: Memory) {
        if let Some(v) = m.volume {
            self.set_volume(v);
        }
        self.shuffle = m.shuffle;
        self.repeat = *REPEATS.get(m.repeat as usize).unwrap_or(&Repeat::Off);
        self.wave = *WAVES.get(m.wave as usize).unwrap_or(&Wave::Bars);
        self.stage.scene = *Scene::ALL.get(m.scene as usize).unwrap_or(&Scene::Turntable);
        self.queue = m.queue;
        if let Some(current) = m.current.filter(|c| *c < self.queue.len()) {
            self.park(current, m.position);
        }
    }
}
