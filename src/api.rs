//! Client for the Tidal v2 (JSON:API) web service.

use crate::{auth::Auth, dash};
use anyhow::{Context, Result, bail};
use base64::{Engine, engine::general_purpose::STANDARD};
use reqwest::{Method, StatusCode};
use serde_json::Value;
use std::{sync::Arc, time::Duration};

const BASE: &str = "https://openapi.tidal.com/v2";

#[derive(Clone)]
pub struct Api {
    pub http: reqwest::Client,
    pub auth: Arc<Auth>,
}

/// A playable stream for one track.
#[derive(Clone, Debug)]
pub struct Stream {
    pub manifest: dash::Manifest,
    /// Tidal offered only a short preview instead of the full track.
    pub preview: bool,
    /// Linear loudness-normalisation factor.
    pub gain: f32,
}

impl Api {
    pub async fn get(&self, path: &str, query: &[(&str, &str)]) -> Result<Value> {
        self.send(Method::GET, path, query, None).await
    }

    pub async fn send(&self, method: Method, path: &str, query: &[(&str, &str)], body: Option<&Value>) -> Result<Value> {
        for attempt in 0.. {
            let token = self.auth.token().await?;
            let mut req = self
                .http
                .request(method.clone(), format!("{BASE}{path}"))
                .bearer_auth(&token)
                .header("accept", "application/vnd.api+json")
                .query(query);
            if let Some(body) = body {
                req = req.body(body.to_string()).header("content-type", "application/vnd.api+json");
            }
            let res = req.send().await.context("can't reach Tidal")?;
            let status = res.status();
            if status == StatusCode::UNAUTHORIZED && attempt == 0 {
                self.auth.invalidate(&token).await;
                continue;
            }
            // Rate limiting means the request was not processed, so any method may be retried.
            if status == StatusCode::TOO_MANY_REQUESTS && attempt < 4 {
                let wait = res.headers().get("retry-after").and_then(|v| v.to_str().ok()?.parse().ok());
                tokio::time::sleep(Duration::from_secs(wait.unwrap_or(1u64 << attempt).min(15))).await;
                continue;
            }
            let text = res.text().await?;
            let json: Value = serde_json::from_str(&text).unwrap_or_default();
            if !status.is_success() {
                let e = &json["errors"][0];
                let why = e["detail"].as_str().or(e["title"].as_str()).or(e["code"].as_str()).unwrap_or("no details given");
                bail!("Tidal returned {}: {why}", status.as_u16());
            }
            return Ok(json);
        }
        unreachable!()
    }

    pub async fn stream(&self, track_id: &str, hires: bool) -> Result<Stream> {
        parse_stream(&self.manifest(track_id, hires).await?)
    }

    /// The best format that a track comes in.
    pub async fn format(&self, track_id: &str) -> Result<dash::Format> {
        dash::format(&manifest_xml(&self.manifest(track_id, true).await?)?).context("the format isn't given")
    }

    async fn manifest(&self, track_id: &str, hires: bool) -> Result<Value> {
        let mut query = vec![
            ("adaptive", "false"),
            ("manifestType", "MPEG_DASH"),
            ("uriScheme", "DATA"),
            ("usage", "PLAYBACK"),
            ("formats", "AACLC"),
            ("formats", "FLAC"),
        ];
        if hires {
            query.push(("formats", "FLAC_HIRES"));
        }
        let mut json = self.get(&format!("/trackManifests/{track_id}"), &query).await?;
        Ok(json["data"]["attributes"].take())
    }
}

fn manifest_xml(attrs: &Value) -> Result<String> {
    let uri = attrs["uri"].as_str().context("Tidal returned no stream for this track")?;
    let b64 = uri.split_once(";base64,").context("unexpected stream address")?.1;
    Ok(String::from_utf8(STANDARD.decode(b64)?)?)
}

fn parse_stream(attrs: &Value) -> Result<Stream> {
    if attrs["drmData"].is_object() {
        bail!("this track is copy-protected and can't be played here");
    }
    let xml = manifest_xml(attrs)?;
    let norm = &attrs["trackAudioNormalizationData"];
    let db = norm["replayGain"].as_f64().unwrap_or(0.0) as f32;
    let peak = norm["peakAmplitude"].as_f64().unwrap_or(1.0) as f32;
    Ok(Stream {
        manifest: dash::parse(&xml)?,
        preview: attrs["trackPresentation"] == "PREVIEW",
        gain: 10f32.powf(db / 20.0).min(1.0 / peak.max(0.01)),
    })
}
