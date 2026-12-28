//! OAuth Authorization Code + PKCE login, using the same public client as tidal-cli.
//! No client secret is involved and the user's password is never seen by this program.

use anyhow::{Context, Result, anyhow, bail};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    path::PathBuf,
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    net::TcpListener,
    sync::Mutex,
};
use url::Url;

const CLIENT_ID: &str = "PYVtmSHMTGI9oBUs";
const PORT: u16 = 17893;
const REDIRECT_URI: &str = "http://localhost:17893/callback";
const TOKEN_URL: &str = "https://auth.tidal.com/v1/oauth2/token";
const SCOPES: &str = "collection.read collection.write playlists.read playlists.write playback \
user.read recommendations.read entitlements.read search.read search.write";

#[derive(Clone, Serialize, Deserialize)]
pub struct Session {
    access_token: String,
    refresh_token: String,
    expires_at: u64,
}

#[derive(Deserialize)]
struct TokenResponse {
    access_token: String,
    refresh_token: Option<String>,
    expires_in: u64,
}

/// Hands out valid access tokens, refreshing and persisting them when needed.
pub struct Auth {
    http: reqwest::Client,
    session: Mutex<Option<Session>>,
}

fn now() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_secs()
}

pub fn data_dir() -> Result<PathBuf> {
    Ok(dirs::home_dir().context("no home directory")?.join(".tidal-cli"))
}

fn session_path() -> Result<PathBuf> {
    Ok(data_dir()?.join("tui-session.json"))
}

fn random_token() -> String {
    URL_SAFE_NO_PAD.encode(rand::random::<[u8; 32]>())
}

fn challenge(verifier: &str) -> String {
    URL_SAFE_NO_PAD.encode(Sha256::digest(verifier.as_bytes()))
}

fn login_url(verifier: &str, state: &str) -> String {
    Url::parse_with_params(
        "https://login.tidal.com/authorize",
        [
            ("response_type", "code"),
            ("client_id", CLIENT_ID),
            ("redirect_uri", REDIRECT_URI),
            ("scope", SCOPES),
            ("code_challenge", &challenge(verifier)),
            ("code_challenge_method", "S256"),
            ("state", state),
        ],
    )
    .expect("static URL is valid")
    .into()
}

/// Interprets one HTTP request line sent to the callback server.
/// `None` means "not the callback" (favicon requests and the like).
fn parse_callback(request_line: &str, state: &str) -> Option<Result<String>> {
    let target = request_line.split_whitespace().nth(1)?;
    let url = Url::parse(REDIRECT_URI).ok()?.join(target).ok()?;
    if url.path() != "/callback" {
        return None;
    }
    let param = |name: &str| url.query_pairs().find(|(k, _)| k == name).map(|(_, v)| v.into_owned());
    // Check state first, so another page cannot abort or hijack a login in progress.
    if param("state").as_deref() != Some(state) {
        return Some(Err(anyhow!("login response did not match this login attempt")));
    }
    if let Some(error) = param("error") {
        return Some(Err(anyhow!("Tidal declined the login: {}", param("error_description").unwrap_or(error))));
    }
    Some(param("code").context("Tidal sent no login code"))
}

impl Auth {
    pub fn load(http: reqwest::Client) -> Self {
        let session = session_path()
            .ok()
            .and_then(|p| std::fs::read(p).ok())
            .and_then(|b| serde_json::from_slice(&b).ok());
        Self { http, session: Mutex::new(session) }
    }

    #[cfg(test)]
    pub fn logged_out(http: reqwest::Client) -> Self {
        Self { http, session: Mutex::new(None) }
    }

    pub async fn is_logged_in(&self) -> bool {
        self.session.lock().await.is_some()
    }

    /// Runs the browser login. `on_url` receives the URL in case the browser doesn't open.
    pub async fn login(&self, on_url: impl FnOnce(&str)) -> Result<()> {
        let (verifier, state) = (random_token(), random_token());
        let listener = TcpListener::bind(("127.0.0.1", PORT))
            .await
            .with_context(|| format!("port {PORT} is busy; is another login running?"))?;
        let url = login_url(&verifier, &state);
        on_url(&url);
        let _ = webbrowser::open(&url);

        let code = tokio::time::timeout(Duration::from_secs(300), wait_for_code(&listener, &state))
            .await
            .context("login timed out after 5 minutes")??;

        let token = self
            .request_token(&[
                ("grant_type", "authorization_code"),
                ("client_id", CLIENT_ID),
                ("code", &code),
                ("code_verifier", &verifier),
                ("redirect_uri", REDIRECT_URI),
                ("scope", SCOPES),
            ])
            .await?;
        let refresh = token.refresh_token.clone().context("Tidal returned no refresh token")?;
        let mut guard = self.session.lock().await;
        *guard = Some(save(token, refresh)?);
        Ok(())
    }

    pub async fn token(&self) -> Result<String> {
        let mut guard = self.session.lock().await;
        let session = guard.as_ref().context("not logged in")?;
        if session.expires_at > now() + 60 {
            return Ok(session.access_token.clone());
        }
        let refresh = session.refresh_token.clone();
        let token = self
            .request_token(&[
                ("grant_type", "refresh_token"),
                ("client_id", CLIENT_ID),
                ("refresh_token", &refresh),
                ("scope", SCOPES),
            ])
            .await?;
        let refresh = token.refresh_token.clone().unwrap_or(refresh);
        let session = save(token, refresh)?;
        let access = session.access_token.clone();
        *guard = Some(session);
        Ok(access)
    }

    /// Marks the cached token as expired, so the next `token()` call refreshes it.
    pub async fn invalidate(&self, rejected: &str) {
        if let Some(s) = self.session.lock().await.as_mut()
            && s.access_token == rejected
        {
            s.expires_at = 0;
        }
    }

    pub async fn logout(&self) -> Result<()> {
        *self.session.lock().await = None;
        match std::fs::remove_file(session_path()?) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    async fn request_token(&self, form: &[(&str, &str)]) -> Result<TokenResponse> {
        let res = self.http.post(TOKEN_URL).form(form).send().await?;
        let status = res.status();
        if !status.is_success() {
            let body: serde_json::Value = res.json().await.unwrap_or_default();
            let why = body["error_description"].as_str().or(body["error"].as_str()).unwrap_or("unknown error");
            bail!("Tidal login service said {status}: {why}");
        }
        Ok(res.json().await?)
    }
}

fn save(token: TokenResponse, refresh_token: String) -> Result<Session> {
    let session = Session {
        access_token: token.access_token,
        refresh_token,
        expires_at: now() + token.expires_in,
    };
    std::fs::create_dir_all(data_dir()?)?;
    // Write then rename, so a crash can't leave a half-written session behind.
    let path = session_path()?;
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(&session)?)?;
    std::fs::rename(&tmp, &path)?;
    Ok(session)
}

async fn wait_for_code(listener: &TcpListener, state: &str) -> Result<String> {
    loop {
        let (mut socket, _) = listener.accept().await?;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 2048];
        // Browsers may open idle connections; don't let one block the real callback.
        let read = tokio::time::timeout(Duration::from_secs(3), async {
            while !buf.contains(&b'\n') && buf.len() < 16 * 1024 {
                match socket.read(&mut chunk).await {
                    Ok(n) if n > 0 => buf.extend_from_slice(&chunk[..n]),
                    _ => break,
                }
            }
        });
        let _ = read.await;
        let request = String::from_utf8_lossy(&buf);
        let outcome = parse_callback(request.lines().next().unwrap_or(""), state);
        let (status, message) = match &outcome {
            None => ("404 Not Found", "Not found"),
            Some(Ok(_)) => ("200 OK", "You're in. Head back to your terminal."),
            Some(Err(_)) => ("400 Bad Request", "Login didn't complete. Head back to your terminal."),
        };
        let page = format!(
            "<!doctype html><meta charset=utf-8><title>tidal-tui</title>\
<body style='background:#000;color:#fff;font:600 28px system-ui;display:grid;place-items:center;height:95vh'>{message}"
        );
        let _ = socket
            .write_all(
                format!(
                    "HTTP/1.1 {status}\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}",
                    page.len()
                )
                .as_bytes(),
            )
            .await;
        let _ = socket.shutdown().await;
        if let Some(result) = outcome {
            return result;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pkce_challenge_matches_rfc7636_example() {
        assert_eq!(
            challenge("dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk"),
            "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM"
        );
    }

    #[test]
    fn callback_requires_matching_state() {
        let ok = parse_callback("GET /callback?code=abc&state=s1 HTTP/1.1", "s1");
        assert_eq!(ok.unwrap().unwrap(), "abc");
        assert!(parse_callback("GET /callback?code=abc&state=bad HTTP/1.1", "s1").unwrap().is_err());
        assert!(parse_callback("GET /callback?code=abc HTTP/1.1", "s1").unwrap().is_err());
    }

    #[test]
    fn callback_ignores_other_paths_and_reports_denial() {
        assert!(parse_callback("GET /favicon.ico HTTP/1.1", "s").is_none());
        assert!(parse_callback("", "s").is_none());
        let denied = parse_callback("GET /callback?error=access_denied&state=s HTTP/1.1", "s");
        assert!(denied.unwrap().unwrap_err().to_string().contains("access_denied"));
    }
}
