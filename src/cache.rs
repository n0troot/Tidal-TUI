//! Keeps pages that were already fetched, so that they open at once. The library is also kept on
//! disk, to be there as soon as the player starts.

use crate::{
    model::{Item, Kind},
    pages::{Page, Route},
};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    path::PathBuf,
    time::{Duration, Instant, SystemTime},
};

const MOST_PAGES: usize = 300;
const MOST_COVER_BYTES: u64 = 250 << 20;

pub fn dir() -> Option<PathBuf> {
    Some(dirs::cache_dir()?.join("tidal-tui"))
}

/// Where a file from the web is kept.
pub fn cover_file(url: &str) -> Option<PathBuf> {
    let name: String = Sha256::digest(url.as_bytes()).iter().take(16).map(|b| format!("{b:02x}")).collect();
    Some(dir()?.join("covers").join(name))
}

/// Replaces a file in one go, so that nobody ever reads half of it.
pub fn write(path: &std::path::Path, bytes: &[u8]) {
    let fresh = path.with_extension(format!("{:08x}", rand::random::<u32>()));
    let _ = path.parent().map(std::fs::create_dir_all);
    if std::fs::write(&fresh, bytes).is_ok() && std::fs::rename(&fresh, path).is_err() {
        let _ = std::fs::remove_file(&fresh);
    }
}

/// Drops the oldest covers once there are too many.
pub fn trim() {
    let Some(files) = dir().and_then(|d| std::fs::read_dir(d.join("covers")).ok()) else { return };
    let mut files: Vec<(SystemTime, u64, PathBuf)> =
        files.flatten().filter_map(|f| f.metadata().ok().map(|m| (m.modified().unwrap_or(SystemTime::UNIX_EPOCH), m.len(), f.path()))).collect();
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    if total <= MOST_COVER_BYTES {
        return;
    }
    files.sort();
    for (_, size, path) in files {
        if total <= MOST_COVER_BYTES * 3 / 4 {
            break;
        }
        if std::fs::remove_file(path).is_ok() {
            total -= size;
        }
    }
}

/// Forgets everything, for when the account changes.
pub fn clear() {
    if let Some(d) = dir() {
        let _ = std::fs::remove_dir_all(d);
    }
}

#[derive(Default)]
pub struct Pages {
    known: HashMap<String, (Page, Instant)>,
    /// Off in tests, which must not touch the real files.
    pub on_disk: bool,
}

fn file(route: &Route) -> Option<PathBuf> {
    let name = match route {
        Route::Home => "home",
        Route::Tracks => "tracks",
        Route::Albums => "albums",
        Route::Artists => "artists",
        Route::Playlists => "playlists",
        _ => return None,
    };
    Some(dir()?.join(format!("{name}.json")))
}

/// How long a page can be shown without asking Tidal again.
fn lasts(route: &Route) -> Duration {
    Duration::from_secs(match route {
        Route::Album(_) => 24 * 3600,
        Route::Artist(_) | Route::Search(_) => 1800,
        // The user's own things may have changed elsewhere.
        _ => 10,
    })
}

impl Pages {
    /// A known page, and whether it is still good as it is.
    pub fn get(&mut self, route: &Route) -> Option<(&Page, bool)> {
        let key = format!("{route:?}");
        if self.on_disk && !self.known.contains_key(&key) {
            let page = serde_json::from_slice(&std::fs::read(file(route)?).ok()?).ok()?;
            let old = Instant::now().checked_sub(Duration::from_secs(60)).unwrap_or_else(Instant::now);
            self.known.insert(key.clone(), (page, old));
        }
        let (page, at) = self.known.get(&key)?;
        Some((page, at.elapsed() < lasts(route)))
    }

    /// Looks only at what is in memory, so it can be used for every frame.
    pub fn peek(&self, route: &Route) -> Option<&Page> {
        self.known.get(&format!("{route:?}")).map(|k| &k.0)
    }

    pub fn put(&mut self, route: &Route, page: &Page) {
        // An artist's page that is still being filled would later pass for the whole.
        if page.filling || page.len() == 0 || *route == Route::Queue {
            return;
        }
        if self.known.len() >= MOST_PAGES
            && let Some(oldest) = self.known.iter().min_by_key(|k| k.1.1).map(|k| k.0.clone())
        {
            self.known.remove(&oldest);
        }
        let changed = self.known.insert(format!("{route:?}"), (page.clone(), Instant::now())).is_none_or(|old| old.0 != *page);
        if self.on_disk
            && changed
            && let (Some(path), Ok(text)) = (file(route), serde_json::to_vec(page))
        {
            std::thread::spawn(move || write(&path, &text));
        }
    }
}

/// The page behind a card.
pub fn behind(item: &Item) -> Option<Route> {
    let Item::Card(c) = item else { return None };
    Some(match c.kind {
        Kind::Album => Route::Album(c.id.clone()),
        Kind::Artist => Route::Artist(c.id.clone()),
        Kind::Playlist => Route::Playlist(c.id.clone()),
    })
}
