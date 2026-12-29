//! Turns Tidal's JSON:API documents into the handful of types the interface shows.

use serde_json::Value;
use std::collections::HashMap;

use serde::{Deserialize, Serialize};

pub type Rgb = (u8, u8, u8);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Ref {
    pub id: String,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Cover {
    /// (width in pixels, address), smallest first.
    files: Vec<(u64, String)>,
    pub color: Option<Rgb>,
}

impl Cover {
    /// The smallest file that is at least `px` wide, or the largest there is.
    pub fn url(&self, px: u32) -> Option<&str> {
        let fit = self.files.iter().find(|f| f.0 >= px as u64).or(self.files.last());
        fit.map(|f| f.1.as_str())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Track {
    pub id: String,
    pub title: String,
    pub artists: Vec<Ref>,
    pub album: Option<Ref>,
    pub cover: Option<Cover>,
    pub secs: f64,
    pub explicit: bool,
    pub hires: bool,
    #[serde(default)]
    pub lossless: bool,
    /// (volume, track number) on its album.
    pub number: Option<(u64, u64)>,
    /// How much it is played, 0 to 1.
    pub popularity: f64,
    /// Identifies this entry within a playlist; needed to remove it.
    pub entry: Option<String>,
}

impl Track {
    /// The best that Tidal has of it, as far as that is known without asking for the music itself.
    pub fn quality(&self) -> &'static str {
        match (self.hires, self.lossless) {
            (true, _) => "Hi-Res FLAC",
            (_, true) => "FLAC 16-bit / 44.1 kHz",
            _ => "",
        }
    }

    pub fn artist_line(&self) -> String {
        self.artists.iter().map(|a| a.name.as_str()).collect::<Vec<_>>().join(", ")
    }

    /// Whether `next` comes straight after this track on the same album.
    pub fn leads_into(&self, next: &Track) -> bool {
        match (&self.album, &next.album, self.number, next.number) {
            (Some(a), Some(b), Some((v1, n1)), Some((v2, n2))) => a.id == b.id && v1 == v2 && n2 == n1 + 1,
            _ => false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    Album,
    Artist,
    Playlist,
}

/// Where a release belongs on its artist's page, in the order shown there.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Shelf {
    Album,
    Live,
    Ep,
    Single,
    Compilation,
}

fn shelf(kind: &str, title: &str) -> Shelf {
    let title = title.to_lowercase();
    let has = |words: &[&str]| words.iter().any(|w| title.contains(w));
    match kind {
        "SINGLE" => Shelf::Single,
        "EP" => Shelf::Ep,
        _ if has(&["(live", "[live", "- live", ": live", " live at ", " live in ", " live from ", "unplugged", "in concert"])
            || ["live at ", "live in ", "live from "].iter().any(|w| title.starts_with(w))
            || title.ends_with(" live")
            || title.ends_with(" live)") =>
        {
            Shelf::Live
        }
        _ if has(&["best of", "greatest hits", "anthology", "the collection", "the essential", "the hits", "the singles"]) => Shelf::Compilation,
        _ => Shelf::Album,
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Card {
    pub kind: Kind,
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub cover: Option<Cover>,
    /// For albums: the shelf and the release date.
    pub release: Option<(Shelf, String)>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Item {
    Track(Track),
    Card(Card),
}

pub fn parse_hex(s: &str) -> Option<Rgb> {
    let n = u32::from_str_radix(s.strip_prefix('#')?, 16).ok()?;
    (s.len() == 7).then_some(((n >> 16) as u8, (n >> 8) as u8, n as u8))
}

/// ISO 8601 duration (PT1H2M3S) in seconds.
pub fn parse_duration(s: &str) -> f64 {
    let (mut total, mut number) = (0.0, String::new());
    for c in s.trim_start_matches("PT").chars() {
        let unit = match c {
            'H' => 3600.0,
            'M' => 60.0,
            'S' => 1.0,
            _ => {
                number.push(c);
                continue;
            }
        };
        total += number.parse::<f64>().unwrap_or(0.0) * unit;
        number.clear();
    }
    total
}

/// Looks up the related records that come bundled with a response.
pub struct Doc<'a> {
    pub json: &'a Value,
    included: HashMap<(&'a str, &'a str), &'a Value>,
}

impl<'a> Doc<'a> {
    pub fn new(json: &'a Value) -> Self {
        let included = json["included"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| Some(((v["type"].as_str()?, v["id"].as_str()?), v)))
            .collect();
        Self { json, included }
    }

    fn links(v: &'a Value, relation: &str) -> impl Iterator<Item = &'a Value> + use<'a> {
        let data = &v["relationships"][relation]["data"];
        // A to-one relation holds an object instead of a list.
        data.as_array().map(Vec::as_slice).unwrap_or(std::slice::from_ref(data)).iter()
    }

    fn find(&self, link: &Value) -> Option<&'a Value> {
        self.included.get(&(link["type"].as_str()?, link["id"].as_str()?)).copied()
    }

    pub fn related(&self, v: &'a Value, relation: &str) -> Vec<Item> {
        Self::links(v, relation).filter_map(|l| self.item(l)).collect()
    }

    /// Items of a list response, in the order Tidal gave them.
    pub fn list(&self) -> Vec<Item> {
        self.json["data"].as_array().into_iter().flatten().filter_map(|l| self.item(l)).collect()
    }

    /// Resolves a link. Whole records are accepted too, as list responses may contain either.
    fn item(&self, link: &'a Value) -> Option<Item> {
        let v = if link["attributes"].is_object() { link } else { self.find(link)? };
        match v["type"].as_str()? {
            "tracks" => {
                let mut track = self.track(v)?;
                track.number = number(&link["meta"]).or(track.number);
                track.entry = link["meta"]["itemId"].as_str().map(Into::into);
                Some(Item::Track(track))
            }
            _ => self.card(v).map(Item::Card),
        }
    }

    fn artwork(&self, v: &'a Value, relation: &str) -> Option<Cover> {
        let a = &Self::links(v, relation).find_map(|l| self.find(l))?["attributes"];
        let mut files: Vec<_> = a["files"]
            .as_array()?
            .iter()
            .filter_map(|f| Some((f["meta"]["width"].as_u64().unwrap_or(0), f["href"].as_str()?.to_string())))
            .collect();
        files.sort_by_key(|f| f.0);
        let color = a["visualMetadata"]["selectedPaletteColor"].as_str().and_then(parse_hex);
        (a["mediaType"] != "VIDEO" && !files.is_empty()).then_some(Cover { files, color })
    }

    fn artists(&self, v: &'a Value) -> Vec<Ref> {
        Self::links(v, "artists")
            .filter_map(|l| self.find(l))
            .filter_map(|a| Some(Ref { id: a["id"].as_str()?.into(), name: a["attributes"]["name"].as_str()?.into() }))
            .collect()
    }

    fn track(&self, v: &'a Value) -> Option<Track> {
        let a = &v["attributes"];
        let mut title = a["title"].as_str()?.to_string();
        if let Some(version) = a["version"].as_str().filter(|s| !s.is_empty()) {
            title += &format!(" ({version})");
        }
        let link = Self::links(v, "albums").next();
        let album = link.and_then(|l| self.find(l));
        Some(Track {
            id: v["id"].as_str()?.into(),
            title,
            artists: self.artists(v),
            album: album
                .and_then(|a| Some(Ref { id: a["id"].as_str()?.into(), name: a["attributes"]["title"].as_str()?.into() })),
            cover: album.and_then(|a| self.artwork(a, "coverArt")),
            secs: parse_duration(a["duration"].as_str().unwrap_or("")),
            explicit: a["explicit"].as_bool().unwrap_or(false),
            hires: a["mediaTags"].as_array().is_some_and(|t| t.iter().any(|t| t == "HIRES_LOSSLESS")),
            lossless: a["mediaTags"].as_array().is_some_and(|t| t.iter().any(|t| t == "LOSSLESS")),
            number: link.and_then(|l| number(&l["meta"])),
            popularity: a["popularity"].as_f64().unwrap_or(0.0),
            entry: None,
        })
    }

    pub fn card(&self, v: &'a Value) -> Option<Card> {
        let a = &v["attributes"];
        let text = |k: &str| a[k].as_str().unwrap_or("").to_string();
        let id = v["id"].as_str()?.to_string();
        Some(match v["type"].as_str()? {
            "albums" => {
                let artists = self.artists(v).into_iter().map(|a| a.name).collect::<Vec<_>>().join(", ");
                let year = text("releaseDate").chars().take(4).collect::<String>();
                // Without artists this is a list of one artist's own releases, so tell those apart instead.
                let only_atmos = a["mediaTags"].as_array().is_some_and(|t| t.len() == 1 && t[0] == "DOLBY_ATMOS");
                let extra = match a["numberOfItems"].as_u64() {
                    _ if !artists.is_empty() => String::new(),
                    _ if only_atmos => "Atmos".into(),
                    Some(n) if n > 1 => format!("{n} tracks"),
                    _ => String::new(),
                };
                let parts: Vec<_> = [artists, year, extra].into_iter().filter(|s| !s.is_empty()).collect();
                Card {
                    kind: Kind::Album,
                    id,
                    title: text("title"),
                    subtitle: parts.join(" · "),
                    cover: self.artwork(v, "coverArt"),
                    release: Some((shelf(&text("albumType"), &text("title")), text("releaseDate"))),
                }
            }
            "artists" => Card {
                kind: Kind::Artist,
                id,
                title: text("name"),
                subtitle: a["numberOfFollowers"].as_u64().map_or("Artist".into(), |n| format!("{} followers", compact(n))),
                cover: self.artwork(v, "profileArt"),
                release: None,
            },
            "playlists" => {
                let subtitle = match a["numberOfItems"].as_u64() {
                    Some(1) => "1 track".into(),
                    Some(n) => format!("{n} tracks"),
                    None => text("description").lines().next().unwrap_or("").into(),
                };
                Card { kind: Kind::Playlist, id, title: text("name"), subtitle, cover: self.artwork(v, "coverArt"), release: None }
            }
            _ => return None,
        })
    }

    pub fn next(&self) -> Option<String> {
        self.json["links"]["next"].as_str().map(Into::into)
    }
}

fn number(meta: &Value) -> Option<(u64, u64)> {
    Some((meta["volumeNumber"].as_u64()?, meta["trackNumber"].as_u64()?))
}

fn compact(n: u64) -> String {
    match n {
        0..1_000 => n.to_string(),
        1_000..1_000_000 => format!("{:.1}K", n as f64 / 1e3),
        _ => format!("{:.1}M", n as f64 / 1e6),
    }
}

pub fn clock(secs: f64) -> String {
    let s = secs.max(0.0) as u64;
    match s / 3600 {
        0 => format!("{}:{:02}", s / 60, s % 60),
        h => format!("{h}:{:02}:{:02}", s / 60 % 60, s % 60),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn sample() -> Value {
        json!({
            "data": [{"type": "tracks", "id": "2", "meta": {"itemId": "e2"}}, {"type": "tracks", "id": "1"}, {"type": "tracks", "id": "gone"}],
            "links": {"next": "/more?page%5Bcursor%5D=x"},
            "included": [
                {"type": "tracks", "id": "1", "attributes": {"title": "One", "duration": "PT3M5S", "mediaTags": ["LOSSLESS"]},
                 "relationships": {"albums": {"data": [{"type": "albums", "id": "9", "meta": {"trackNumber": 1, "volumeNumber": 1}}]}}},
                {"type": "tracks", "id": "2", "attributes": {"title": "Two", "version": "Live", "duration": "PT1H0M1S", "explicit": true, "mediaTags": ["HIRES_LOSSLESS"]},
                 "relationships": {"artists": {"data": [{"type": "artists", "id": "5"}]},
                                   "albums": {"data": [{"type": "albums", "id": "9", "meta": {"trackNumber": 2, "volumeNumber": 1}}]}}},
                {"type": "artists", "id": "5", "attributes": {"name": "Band"}},
                {"type": "albums", "id": "9", "attributes": {"title": "LP"}, "relationships": {"coverArt": {"data": [{"type": "artworks", "id": "a"}]}}},
                {"type": "artworks", "id": "a", "attributes": {"mediaType": "IMAGE", "visualMetadata": {"selectedPaletteColor": "#2A3347"},
                 "files": [{"href": "big", "meta": {"width": 1280}}, {"href": "small", "meta": {"width": 160}}]}}
            ]
        })
    }

    fn tracks(v: &Value) -> Vec<Track> {
        Doc::new(v).list().into_iter().filter_map(|i| if let Item::Track(t) = i { Some(t) } else { None }).collect()
    }

    #[test]
    fn resolves_tracks_in_listed_order() {
        let v = sample();
        let t = tracks(&v);
        assert_eq!(t.iter().map(|t| t.title.as_str()).collect::<Vec<_>>(), ["Two (Live)", "One"]);
        assert_eq!((t[0].artist_line().as_str(), t[0].secs, t[0].hires, t[0].explicit), ("Band", 3601.0, true, true));
        assert_eq!(t[0].entry.as_deref(), Some("e2"));
        let cover = t[0].cover.as_ref().unwrap();
        assert_eq!((cover.url(100), cover.url(300), cover.url(5000)), (Some("small"), Some("big"), Some("big")));
        assert_eq!(cover.color, Some((0x2a, 0x33, 0x47)));
    }

    #[test]
    fn knows_when_an_album_continues() {
        let v = sample();
        let t = tracks(&v);
        assert!(t[1].leads_into(&t[0]));
        assert!(!t[0].leads_into(&t[1]));
    }

    #[test]
    fn sorts_releases_onto_shelves() {
        for (kind, title, expected) in [
            ("ALBUM", "Animals", Shelf::Album),
            ("ALBUM", "Pulse (Live)", Shelf::Live),
            ("ALBUM", "Live at Knebworth 1990", Shelf::Live),
            ("ALBUM", "Alive 2007", Shelf::Album),
            ("ALBUM", "Live Through This", Shelf::Album),
            ("ALBUM", "Echoes: The Best of Pink Floyd", Shelf::Compilation),
            ("SINGLE", "Sorrow (Live at Knebworth 1990)", Shelf::Single),
            ("EP", "Four Songs", Shelf::Ep),
        ] {
            assert_eq!(shelf(kind, title), expected, "{title}");
        }
    }

    #[test]
    fn formats_times() {
        assert_eq!((clock(65.9), clock(3601.0), clock(-1.0)), ("1:05".into(), "1:00:01".into(), "0:00".into()));
    }
}
