//! What each screen shows, and how it is fetched.

use crate::{
    api::Api,
    model::{Card, Doc, Item, Kind, Ref, Shelf, Track},
};
use crate::remote::same_title;
use anyhow::{Context, Result};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::time::Duration;

#[derive(Clone, Debug, PartialEq)]
pub enum Route {
    Home,
    Search(String),
    Tracks,
    Albums,
    Artists,
    Playlists,
    Queue,
    Album(String),
    Artist(String),
    Playlist(String),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Section {
    pub title: String,
    pub items: Vec<Item>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Page {
    pub title: String,
    pub header: Option<Card>,
    pub sections: Vec<Section>,
    /// Address of the next batch, appended to the last section.
    pub next: Option<String>,
    /// More of the artist's releases are on their way.
    pub filling: bool,
}

/// An artist page's sections. Releases go in those that name a shelf.
const ARTIST_SECTIONS: [(&str, Option<Shelf>); 7] = [
    ("Most played", None),
    ("Albums", Some(Shelf::Album)),
    ("Live", Some(Shelf::Live)),
    ("EPs", Some(Shelf::Ep)),
    ("Singles", Some(Shelf::Single)),
    ("Compilations", Some(Shelf::Compilation)),
    ("Fans also like", None),
];

impl Page {
    /// Puts releases on their shelves, newest first.
    pub fn add_releases(&mut self, items: Vec<Item>) {
        let date = |i: &Item| if let Item::Card(Card { release: Some((_, d)), .. }) = i { d.clone() } else { String::new() };
        for item in items {
            let Item::Card(Card { release: Some((shelf, _)), .. }) = &item else { continue };
            let Some(i) = ARTIST_SECTIONS.iter().position(|s| s.1 == Some(*shelf)) else { continue };
            self.sections[i].items.push(item);
        }
        for (section, _) in self.sections.iter_mut().zip(ARTIST_SECTIONS).filter(|(_, s)| s.1.is_some()) {
            section.items.sort_by_key(|i| std::cmp::Reverse(date(i)));
        }
    }
}

fn section(title: &str, items: Vec<Item>) -> Section {
    Section { title: title.into(), items }
}

fn only(items: Vec<Item>, kind: Kind) -> Vec<Item> {
    items.into_iter().filter(|i| matches!(i, Item::Card(c) if c.kind == kind)).collect()
}

/// What can be liked.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Liking {
    Track,
    Artist,
}

impl Liking {
    fn path(self) -> &'static str {
        match self {
            Liking::Track => "/userCollectionTracks/me/relationships/items",
            Liking::Artist => "/userCollectionArtists/me/relationships/items",
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Liking::Track => "tracks",
            Liking::Artist => "artists",
        }
    }
}

impl Api {
    /// Fetches a list, retrying when Tidal briefly answers with nothing (a known quirk).
    async fn list(&self, path: &str, query: &[(&str, &str)]) -> Result<(Vec<Item>, Option<String>)> {
        let mut json = self.get(path, query).await?;
        for _ in 0..2 {
            if json["data"].as_array().is_some_and(|d| !d.is_empty()) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
            json = self.get(path, query).await?;
        }
        let doc = Doc::new(&json);
        Ok((doc.list(), doc.next()))
    }

    pub async fn more(&self, next: &str) -> Result<(Vec<Item>, Option<String>)> {
        let json = self.get(next, &[]).await?;
        let doc = Doc::new(&json);
        Ok((doc.list(), doc.next()))
    }

    /// All tracks of an album in order, as (id, title, length).
    pub async fn album_order(&self, album: &str, country: &str) -> Result<Vec<(String, String, f64)>> {
        let mut order = Vec::new();
        let mut next = Some(format!("/albums/{album}/relationships/items?countryCode={country}&include=items"));
        for _ in 0..30 {
            let Some(page) = next.take() else { break };
            let (items, after) = self.more(&page).await?;
            order.extend(items.into_iter().filter_map(|i| if let Item::Track(t) = i { Some((t.id, t.title, t.secs)) } else { None }));
            next = after;
        }
        anyhow::ensure!(!order.is_empty(), "the album has no tracks");
        Ok(order)
    }

    /// The album a track is on.
    pub async fn album_of(&self, track: &str, country: &str) -> Result<String> {
        let query = [("countryCode", country), ("include", "albums")];
        let json = self.get(&format!("/tracks/{track}"), &query).await?;
        let id = json["data"]["relationships"]["albums"]["data"][0]["id"].as_str();
        id.map(Into::into).context("the track has no album")
    }

    /// The mix of songs like this one, which Tidal keeps as a playlist.
    pub async fn radio(&self, track: &str, country: &str) -> Result<(String, Page)> {
        let query = [("countryCode", country), ("include", "radio")];
        let json = self.get(&format!("/tracks/{track}/relationships/radio"), &query).await?;
        let id = json["data"][0]["id"].as_str().context("Tidal has no radio for this song")?.to_string();
        let page = self.load(&Route::Playlist(id.clone()), country).await?;
        anyhow::ensure!(page.len() > 0, "Tidal has no radio for this song");
        Ok((id, page))
    }

    pub async fn country(&self) -> Option<String> {
        self.get("/users/me", &[]).await.ok()?["data"]["attributes"]["country"].as_str().map(Into::into)
    }

    pub async fn load(&self, route: &Route, country: &str) -> Result<Page> {
        let cc = ("countryCode", country);
        match route {
            Route::Home => self.home().await,
            Route::Search(q) => self.search(q, country).await,
            Route::Tracks => {
                let query = [("sort", "-addedAt"), ("include", "items.artists,items.albums.coverArt")];
                let (items, next) = self.list("/userCollectionTracks/me/relationships/items", &query).await?;
                Ok(Page { title: "Tracks".into(), sections: vec![section("", items)], next, ..Default::default() })
            }
            Route::Albums => {
                let query = [("sort", "-addedAt"), ("include", "items.artists,items.coverArt")];
                let (items, next) = self.list("/userCollectionAlbums/me/relationships/items", &query).await?;
                Ok(Page { title: "Albums".into(), sections: vec![section("", items)], next, ..Default::default() })
            }
            Route::Artists => {
                let query = [("include", "items.profileArt")];
                let (items, next) = self.list("/userCollectionArtists/me/relationships/items", &query).await?;
                Ok(Page { title: "Artists".into(), sections: vec![section("", items)], next, ..Default::default() })
            }
            Route::Playlists => {
                let saved_query = [("include", "items.coverArt")];
                let (own, saved) =
                    tokio::join!(self.own_playlists(country), self.list("/userCollectionPlaylists/me/relationships/items", &saved_query));
                let own = own?;
                let is_own = |i: &Item| matches!(i, Item::Card(c) if own.iter().any(|o| o.id == c.id));
                let (saved, next) = saved?;
                let saved = saved.into_iter().filter(|i| !is_own(i)).collect();
                let own_items = own.iter().cloned().map(Item::Card).collect();
                let sections = vec![section("Your playlists", own_items), section("Saved playlists", saved)];
                Ok(Page { title: "Playlists".into(), sections, next, ..Default::default() })
            }
            Route::Album(id) => {
                let header = [cc, ("include", "artists,coverArt")];
                let items = [cc, ("include", "items.artists")];
                let (header_path, items_path) = (format!("/albums/{id}"), format!("/albums/{id}/relationships/items"));
                let (header, tracks) = tokio::try_join!(self.get(&header_path, &header), self.list(&items_path, &items))?;
                let card = Doc::new(&header).card(&header["data"]).context("album not found")?;
                let (mut tracks, mut next) = tracks;
                // Album order matters for playback, so fetch all of it up front.
                for _ in 0..20 {
                    let Some(n) = next.take() else { break };
                    let (more, after) = self.more(&n).await?;
                    tracks.extend(more);
                    next = after;
                }
                for item in &mut tracks {
                    if let Item::Track(t) = item {
                        t.album = Some(Ref { id: card.id.clone(), name: card.title.clone() });
                        t.cover = card.cover.clone();
                    }
                }
                Ok(Page { title: card.title.clone(), header: Some(card), sections: vec![section("", tracks)], ..Default::default() })
            }
            Route::Artist(id) => {
                let path = |rel: &str| format!("/artists/{id}/relationships/{rel}");
                let (artist, tracks, albums, similar) = tokio::join!(
                    self.get_owned(format!("/artists/{id}"), vec![cc, ("include", "profileArt")]),
                    self.get_owned(
                        path("tracks"),
                        vec![cc, ("collapseBy", "FINGERPRINT"), ("include", "tracks.artists,tracks.albums.coverArt")]
                    ),
                    self.get_owned(path("albums"), vec![cc, ("include", "albums.coverArt")]),
                    self.get_owned(path("similarArtists"), vec![cc, ("include", "similarArtists.profileArt")]),
                );
                let artist = artist?;
                let card = Doc::new(&artist).card(&artist["data"]).context("artist not found")?;
                let items = |r: Result<Value>| r.map(|j| Doc::new(&j).list()).unwrap_or_default();
                let mut top = items(tracks);
                // Tidal picks the most played ones but lists them in no useful order.
                top.sort_by(|a, b| match (a, b) {
                    (Item::Track(a), Item::Track(b)) => b.popularity.total_cmp(&a.popularity),
                    _ => std::cmp::Ordering::Equal,
                });
                top.truncate(10);
                let mut sections: Vec<_> = ARTIST_SECTIONS.iter().map(|s| section(s.0, vec![])).collect();
                sections[0].items = top;
                sections[6].items = items(similar);
                let albums = albums?;
                let next = Doc::new(&albums).next();
                let mut page = Page { title: card.title.clone(), header: Some(card), sections, filling: next.is_some(), next };
                page.add_releases(Doc::new(&albums).list());
                Ok(page)
            }
            Route::Playlist(id) => {
                let header = [cc, ("include", "coverArt")];
                let items = [cc, ("include", "items.artists,items.albums.coverArt")];
                let (header_path, items_path) = (format!("/playlists/{id}"), format!("/playlists/{id}/relationships/items"));
                let (header, items) = tokio::try_join!(self.get(&header_path, &header), self.list(&items_path, &items))?;
                let card = Doc::new(&header).card(&header["data"]).context("playlist not found")?;
                let (tracks, next) = items;
                Ok(Page { title: card.title.clone(), header: Some(card), sections: vec![section("", tracks)], next, filling: false })
            }
            Route::Queue => Ok(Page { title: "Queue".into(), ..Default::default() }),
        }
    }

    async fn get_owned(&self, path: String, query: Vec<(&str, &str)>) -> Result<Value> {
        self.get(&path, &query).await
    }

    async fn home(&self) -> Result<Page> {
        let include = [("include", "items.coverArt")];
        let recent = [("sort", "-addedAt"), ("include", "items.artists,items.coverArt")];
        let (daily, discovery, new, albums) = tokio::join!(
            self.get("/userDailyMixes/me", &include),
            self.get("/userDiscoveryMixes/me", &include),
            self.get("/userNewReleaseMixes/me", &include),
            self.get("/userCollectionAlbums/me/relationships/items", &recent),
        );
        // Any one of these may be missing for an account; only fail if nothing at all loaded.
        if let (Err(e), Err(_), Err(_), Err(_)) = (&daily, &discovery, &new, &albums) {
            anyhow::bail!("{e:#}");
        }
        let mix = |r: &Result<Value>| r.as_ref().map(|j| Doc::new(j).related(&j["data"], "items")).unwrap_or_default();
        let mut made_for_you = mix(&discovery);
        made_for_you.extend(mix(&new));
        made_for_you.extend(mix(&daily));
        let albums = albums.map(|j| Doc::new(&j).list()).unwrap_or_default();
        let sections = vec![section("Made for you", made_for_you), section("Recently added albums", albums)];
        Ok(Page { title: "Home".into(), sections, ..Default::default() })
    }

    async fn search(&self, q: &str, country: &str) -> Result<Page> {
        let base = [("filter[query]", q), ("countryCode", country)];
        // Tidal limits how much one request may include, hence two.
        let tracks = [base[0], base[1], ("include", "tracks.artists,tracks.albums.coverArt")];
        let cards = [base[0], base[1], ("include", "artists.profileArt,albums.artists,albums.coverArt,playlists.coverArt")];
        let (tracks, cards) = tokio::try_join!(self.get("/searchResults", &tracks), self.get("/searchResults", &cards))?;
        let take = |j: &Value, relation: &str, n: usize| {
            let data = if j["data"].is_array() { &j["data"][0] } else { &j["data"] };
            let mut items = Doc::new(j).related(data, relation);
            items.truncate(n);
            items
        };
        let sections = vec![
            section("Tracks", take(&tracks, "tracks", 8)),
            section("Artists", only(take(&cards, "artists", 12), Kind::Artist)),
            section("Albums", only(take(&cards, "albums", 12), Kind::Album)),
            section("Playlists", only(take(&cards, "playlists", 12), Kind::Playlist)),
        ];
        Ok(Page { title: "Search".into(), sections, ..Default::default() })
    }

    /// Finds the track Tidal says it is playing.
    pub async fn identify(&self, title: &str, artist: &str, album: &str, secs: f64, country: &str) -> Result<Option<Track>> {
        let query = format!("{title} {artist}");
        let query = [("filter[query]", query.as_str()), ("countryCode", country), ("include", "tracks.artists,tracks.albums.coverArt")];
        let json = self.get("/searchResults", &query).await?;
        let data = if json["data"].is_array() { &json["data"][0] } else { &json["data"] };
        let tracks = Doc::new(&json).related(data, "tracks").into_iter();
        let tracks = tracks.filter_map(|i| if let Item::Track(t) = i { Some(t) } else { None });
        // Songs come out many times; the album and the length tell which one this is.
        Ok(tracks.filter(|t| same_title(&t.title, title)).min_by_key(|t| {
            let other_album = !t.album.as_ref().is_some_and(|a| same_title(&a.name, album));
            (other_album, (t.secs - secs).abs() as u64)
        }))
    }

    pub async fn suggestions(&self, q: &str, country: &str) -> Result<Vec<String>> {
        let json = self.get("/searchSuggestions", &[("filter[query]", q), ("countryCode", country)]).await?;
        let data = if json["data"].is_array() { &json["data"][0] } else { &json["data"] };
        let list = data["attributes"]["suggestions"].as_array().into_iter().flatten();
        Ok(list.filter_map(|s| Some(s["query"].as_str()?.to_string())).take(4).collect())
    }

    /// The user's own playlists, all of them.
    pub async fn own_playlists(&self, country: &str) -> Result<Vec<Card>> {
        let query = [("filter[owners.id]", "me"), ("countryCode", country), ("include", "coverArt")];
        let (mut items, mut next) = self.list("/playlists", &query).await?;
        for _ in 0..50 {
            let Some(n) = next.take() else { break };
            let (more, after) = self.more(&n).await?;
            items.extend(more);
            next = after;
        }
        Ok(items.into_iter().filter_map(|i| if let Item::Card(c) = i { Some(c) } else { None }).collect())
    }

    /// Ids of everything in the user's collection of tracks or artists.
    pub async fn liked(&self, kind: Liking) -> Result<Vec<String>> {
        let mut json = self.get(kind.path(), &[]).await?;
        let mut ids = Vec::new();
        for _ in 0..100 {
            ids.extend(json["data"].as_array().into_iter().flatten().filter_map(|t| Some(t["id"].as_str()?.to_string())));
            let Some(next) = json["links"]["next"].as_str().map(String::from) else { break };
            json = self.get(&next, &[]).await?;
        }
        Ok(ids)
    }

    pub async fn set_liked(&self, kind: Liking, id: &str, liked: bool) -> Result<()> {
        let method = if liked { Method::POST } else { Method::DELETE };
        let body = json!({"data": [{"type": kind.name(), "id": id}]});
        self.send(method, kind.path(), &[], Some(&body)).await.map(|_| ())
    }

    pub async fn add_to_playlist(&self, playlist: &str, track: &str) -> Result<()> {
        let body = json!({"data": [{"type": "tracks", "id": track}]});
        self.send(Method::POST, &format!("/playlists/{playlist}/relationships/items"), &[], Some(&body)).await.map(|_| ())
    }

    pub async fn remove_from_playlist(&self, playlist: &str, track: &Track) -> Result<()> {
        let entry = track.entry.as_deref().context("this playlist entry can't be removed")?;
        let body = json!({"data": [{"type": "tracks", "id": track.id, "meta": {"itemId": entry}}]});
        self.send(Method::DELETE, &format!("/playlists/{playlist}/relationships/items"), &[], Some(&body)).await.map(|_| ())
    }

    /// Creates an unlisted playlist and returns its id.
    pub async fn create_playlist(&self, name: &str) -> Result<String> {
        let body = json!({"data": {"type": "playlists", "attributes": {"name": name, "description": "", "accessType": "UNLISTED"}}});
        let json = self.send(Method::POST, "/playlists", &[], Some(&body)).await?;
        json["data"]["id"].as_str().map(Into::into).context("Tidal didn't confirm the new playlist")
    }
}
