//! Lyrics and credits. Tidal is asked first; as it often has none to give, LRCLIB (lyrics) and
//! MusicBrainz (credits) fill in. Only the song's own details are sent there, and only once the
//! panel in question is opened.

use crate::{api::Api, model::{clock, parse_duration}};
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::time::Duration;

/// Enough about a song to look it up.
#[derive(Clone, Debug, Default)]
pub struct Song {
    /// Tidal's id; missing for something started in the Tidal app itself.
    pub id: Option<String>,
    pub title: String,
    pub artist: String,
    pub album: String,
    pub secs: f64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Lyrics {
    /// Each line, with the time it is sung if known.
    pub lines: Vec<(Option<f64>, String)>,
    pub source: &'static str,
}

impl Lyrics {
    pub fn synced(&self) -> bool {
        self.lines.iter().any(|l| l.0.is_some())
    }

    /// The line being sung at `position`.
    pub fn at(&self, position: f64) -> Option<usize> {
        self.lines.iter().rposition(|l| l.0.is_some_and(|t| t <= position + 0.15))
    }

    fn parse(timed: &str, plain: &str, source: &'static str) -> Option<Self> {
        let mut lines: Vec<_> = timed.lines().flat_map(timed_line).collect();
        lines.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        if lines.is_empty() {
            lines = plain.trim().lines().map(|l| (None, l.trim().to_string())).collect();
        }
        (!lines.is_empty()).then_some(Self { lines, source })
    }
}

/// Reads "[01:02.50] text", which may carry several times for a repeated line.
fn timed_line(line: &str) -> Vec<(Option<f64>, String)> {
    let (mut rest, mut times) = (line.trim(), Vec::new());
    while let Some((stamp, after)) = rest.strip_prefix('[').and_then(|r| r.split_once(']')) {
        let time = stamp.split_once(':').and_then(|(m, s)| Some(m.parse::<f64>().ok()? * 60.0 + s.parse::<f64>().ok()?));
        let Some(time) = time else { return vec![] }; // a heading such as [ar:Artist]
        times.push(time);
        rest = after.trim_start();
    }
    times.into_iter().map(|t| (Some(t), rest.trim().to_string())).collect()
}

/// A title without "(2011 Remaster)", "[feat. X]" and the like.
fn plain_title(title: &str) -> &str {
    let cut = title.find(['(', '[']).or_else(|| title.find(" - ")).unwrap_or(title.len());
    let short = title[..cut].trim();
    if short.is_empty() { title } else { short }
}

/// Role and the people who filled it.
pub type Credit = (String, Vec<String>);

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Credits {
    pub people: Vec<Credit>,
    pub about: Vec<Credit>,
    pub source: &'static str,
    /// The lookup didn't finish, so asking again may find more.
    pub incomplete: bool,
}

fn add(list: &mut Vec<Credit>, role: String, name: &str) {
    match list.iter_mut().find(|c| c.0 == role) {
        Some((_, names)) if names.iter().any(|n| n == name) => {}
        Some((_, names)) => names.push(name.into()),
        None => list.push((role, vec![name.into()])),
    }
}

fn capital(s: &str) -> String {
    let mut c = s.chars();
    c.next().map_or(String::new(), |f| f.to_uppercase().chain(c).collect())
}

/// Turns a MusicBrainz recording into roles: writers, then performers, then everyone else.
fn people(recording: &Value) -> Vec<Credit> {
    let list = |v: &Value| v["relations"].as_array().cloned().unwrap_or_default();
    let (mut writers, mut performers, mut others) = (vec![], vec![], vec![]);
    for r in list(recording) {
        for w in list(&r["work"]) {
            if let (Some(role @ ("composer" | "lyricist" | "writer" | "librettist" | "arranger")), Some(name)) =
                (w["type"].as_str(), w["artist"]["name"].as_str())
            {
                add(&mut writers, capital(role), name);
            }
        }
        let (Some(kind), Some(name)) = (r["type"].as_str(), r["artist"]["name"].as_str()) else { continue };
        let details: Vec<_> = r["attributes"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        match kind {
            "instrument" | "vocal" | "performer" | "performing orchestra" => {
                let role = match kind {
                    "vocal" if details.is_empty() => "Vocals".into(),
                    "performing orchestra" => "Orchestra".into(),
                    _ if details.is_empty() => capital(kind),
                    _ => capital(&details.join(", ")),
                };
                add(&mut performers, role, name);
            }
            _ => add(&mut others, capital(&[details.join(" "), kind.into()].join(" ").trim().replace("co producer", "co-producer")), name),
        }
    }
    others.sort_by_key(|c| !c.0.to_lowercase().contains("producer"));
    [writers, performers, others].concat()
}

impl Api {
    /// Reads JSON from one of the open databases. `None` means it has no such record.
    async fn open_data(&self, url: &str, query: &[(&str, &str)]) -> Result<Option<Value>> {
        for attempt in 0..7 {
            let request = self.http.get(url).query(query).timeout(Duration::from_secs(20));
            let res = request.send().await.context("can't reach the lyrics and credits services")?;
            match res.status().as_u16() {
                404 => return Ok(None),
                // Both ask callers to slow down this way.
                429 | 503 if attempt < 6 => tokio::time::sleep(Duration::from_millis(1200 * (attempt + 1))).await,
                _ => return Ok(Some(res.error_for_status()?.json().await?)),
            }
        }
        bail!("the service is busy, try again in a moment")
    }

    pub async fn lyrics(&self, song: &Song, country: &str) -> Result<Option<Lyrics>> {
        if let Some(id) = &song.id {
            let query = [("countryCode", country), ("include", "lyrics")];
            // Failing here is fine, there is a second source.
            if let Ok(json) = self.get(&format!("/tracks/{id}/relationships/lyrics"), &query).await {
                let a = &json["included"][0]["attributes"];
                let found = Lyrics::parse(a["lrcText"].as_str().unwrap_or(""), a["text"].as_str().unwrap_or(""), "Tidal");
                if found.is_some() {
                    return Ok(found);
                }
            }
        }
        let read = |v: &Value| {
            Lyrics::parse(v["syncedLyrics"].as_str().unwrap_or(""), v["plainLyrics"].as_str().unwrap_or(""), "LRCLIB")
        };
        let artist = song.artist.split(", ").next().unwrap_or("");
        let secs = format!("{:.0}", song.secs);
        let exact = [("track_name", song.title.as_str()), ("artist_name", artist), ("album_name", &song.album), ("duration", &secs)];
        if !song.album.is_empty()
            && let Some(found) = self.open_data("https://lrclib.net/api/get", &exact).await?.as_ref().and_then(read)
            && found.synced()
        {
            return Ok(Some(found));
        }
        let loose = [("track_name", plain_title(&song.title)), ("artist_name", artist)];
        let results = self.open_data("https://lrclib.net/api/search", &loose).await?.unwrap_or_default();
        Ok(best_lyrics(&results, song.secs).and_then(read))
    }

    pub async fn credits(&self, song: &Song, country: &str) -> Result<Credits> {
        let id = song.id.as_ref().context("Credits are only available for songs played from here")?;
        let json = self.get(&format!("/tracks/{id}"), &[("countryCode", country), ("include", "albums,credits")]).await?;
        let a = &json["data"]["attributes"];
        let included = |kind: &'static str| json["included"].as_array().into_iter().flatten().filter(move |v| v["type"] == kind);
        let mut credits = Credits { source: "Tidal", ..Default::default() };
        for c in included("credits") {
            if let (Some(role), Some(name)) = (c["attributes"]["role"].as_str(), c["attributes"]["name"].as_str()) {
                add(&mut credits.people, role.into(), name);
            }
        }
        let mut about = |what: &str, value: String| {
            if !value.is_empty() {
                credits.about.push((what.into(), vec![value]));
            }
        };
        if let Some(album) = included("albums").next() {
            let text = |k: &str| album["attributes"][k].as_str().unwrap_or("").to_string();
            about("Album", text("title"));
            about("Released", text("releaseDate"));
        }
        about("Length", clock(parse_duration(a["duration"].as_str().unwrap_or(""))));
        let tags: Vec<_> = a["mediaTags"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
        match self.format(id).await {
            Ok(f) => about("Format", f.full()),
            Err(_) => about("Quality", tags.join(", ").replace('_', " ").to_lowercase()),
        }
        about("Rights", a["copyright"]["text"].as_str().unwrap_or("").to_string());
        let isrc = a["isrc"].as_str().unwrap_or("").to_string();
        about("ISRC", isrc.clone());
        if credits.people.is_empty() && !isrc.is_empty() {
            credits.source = "MusicBrainz";
            // What Tidal knows is still worth showing if this fails.
            match self.musicbrainz(&isrc, song.secs).await {
                Ok(people) => credits.people = people,
                Err(_) => credits.incomplete = true,
            }
        }
        Ok(credits)
    }

    async fn musicbrainz(&self, isrc: &str, secs: f64) -> Result<Vec<Credit>> {
        const BASE: &str = "https://musicbrainz.org/ws/2";
        let Some(found) = self.open_data(&format!("{BASE}/isrc/{isrc}"), &[("fmt", "json")]).await? else { return Ok(vec![]) };
        let off = |r: &&Value| (r["length"].as_f64().unwrap_or(0.0) - secs * 1000.0).abs() as u64;
        let Some(id) = found["recordings"].as_array().into_iter().flatten().min_by_key(off).and_then(|r| r["id"].as_str()) else {
            return Ok(vec![]);
        };
        // They allow one request per second.
        tokio::time::sleep(Duration::from_millis(1100)).await;
        let query = [("fmt", "json"), ("inc", "artist-rels+work-rels+work-level-rels")];
        // The plus signs must arrive as they are, so they can't go through `query`.
        let url = format!("{BASE}/recording/{id}?{}={}", query[1].0, query[1].1);
        Ok(self.open_data(&url, &query[..1]).await?.map(|r| people(&r)).unwrap_or_default())
    }
}

/// Prefers lyrics with times, made for a recording of the same length.
fn best_lyrics(results: &Value, secs: f64) -> Option<&Value> {
    let off = |v: &Value| (v["duration"].as_f64().unwrap_or(0.0) - secs).abs();
    let has = |v: &Value, k: &str| v[k].as_str().is_some_and(|s| !s.is_empty());
    let nearest = |k: &str, within: f64| {
        results.as_array()?.iter().filter(|v| has(v, k) && off(v) <= within).min_by(|a, b| off(a).total_cmp(&off(b)))
    };
    // Times only fit the very same recording; words fit any version.
    nearest("syncedLyrics", 3.0).or_else(|| nearest("plainLyrics", f64::MAX))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn reads_timed_lyrics() {
        let l = Lyrics::parse("[ar:Someone]\n[00:10.50] First\n[00:20.00][01:00.00] Chorus\n[00:30.00]", "ignored", "x").unwrap();
        let times: Vec<_> = l.lines.iter().map(|l| (l.0.unwrap(), l.1.as_str())).collect();
        assert_eq!(times, [(10.5, "First"), (20.0, "Chorus"), (30.0, ""), (60.0, "Chorus")]);
        assert_eq!((l.at(5.0), l.at(10.5), l.at(25.0), l.at(999.0)), (None, Some(0), Some(1), Some(3)));
        let plain = Lyrics::parse("", "One\n\nTwo", "x").unwrap();
        assert!(!plain.synced() && plain.lines.len() == 3 && plain.at(50.0).is_none());
        assert_eq!(Lyrics::parse("", " ", "x"), None);
    }

    #[test]
    fn picks_lyrics_for_the_right_recording() {
        let r = json!([
            {"id": 1, "duration": 200.0, "syncedLyrics": "[00:01.00] a", "plainLyrics": "a"},
            {"id": 2, "duration": 301.0, "syncedLyrics": "[00:01.00] a", "plainLyrics": "a"},
        ]);
        assert_eq!(best_lyrics(&r, 300.0).unwrap()["id"], 2);
        assert_eq!(best_lyrics(&json!([{"id": 3, "duration": 100.0, "syncedLyrics": null, "plainLyrics": "a"}]), 300.0).unwrap()["id"], 3);
        assert!(best_lyrics(&json!([]), 1.0).is_none());
        assert_eq!((plain_title("Money (2011 Remaster)"), plain_title("(I Can't Get No) Satisfaction")), ("Money", "(I Can't Get No) Satisfaction"));
    }

    #[test]
    fn groups_credits_by_role() {
        let r = json!({"relations": [
            {"type": "engineer", "artist": {"name": "E"}, "attributes": []},
            {"type": "producer", "artist": {"name": "P"}, "attributes": ["co"]},
            {"type": "instrument", "artist": {"name": "G"}, "attributes": ["guitar"]},
            {"type": "instrument", "artist": {"name": "H"}, "attributes": ["guitar"]},
            {"type": "vocal", "artist": {"name": "G"}, "attributes": []},
            {"type": "performance", "work": {"relations": [{"type": "composer", "artist": {"name": "W"}}, {"type": "publishing"}]}},
        ]});
        let roles: Vec<_> = people(&r).into_iter().map(|(r, n)| format!("{r}: {}", n.join(", "))).collect();
        assert_eq!(roles, ["Composer: W", "Guitar: G, H", "Vocals: G", "Co-producer: P", "Engineer: E"]);
    }

    /// Looks real songs up: cargo test real_lookups -- --ignored --nocapture
    #[tokio::test]
    #[ignore]
    async fn real_lookups() {
        let http = reqwest::Client::builder().user_agent("tidal-tui").build().unwrap();
        let api = Api { auth: std::sync::Arc::new(crate::auth::Auth::load(http.clone())), http };
        let song = Song {
            id: Some("55391466".into()), title: "Comfortably Numb".into(), artist: "Pink Floyd".into(), album: "The Wall".into(), secs: 382.0,
        };
        let l = api.lyrics(&song, "US").await.unwrap().unwrap();
        println!("{} lines, synced {}, from {}", l.lines.len(), l.synced(), l.source);
        let c = api.credits(&song, "US").await.unwrap();
        println!("{c:#?}");
        assert!(l.synced() && c.people.len() > 5);
        let t = api.identify("Another Brick in the Wall, Pt. 2", "Pink Floyd", "The Wall", 238.9, "US").await.unwrap().unwrap();
        println!("identified {} on {:?}, {} s, cover {}", t.title, t.album, t.secs, t.cover.is_some());
        assert!(t.cover.is_some() && (t.secs - 238.9).abs() < 3.0);
    }
}
