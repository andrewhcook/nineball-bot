use crate::config::Config;
use crate::game_client::play_match;
use crate::protocol::{MatchTicket, SeatLabel, WhoseMove};
use anyhow::{Context, Result};
use reqwest::header::{AUTHORIZATION, COOKIE};
use reqwest::{Client, RequestBuilder};
use serde::Deserialize;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Duration;
use tokio::sync::RwLock;
use tracing::{error, info, warn};

#[derive(Debug, Deserialize)]
struct LoginResponse {
    token: String,
}

#[derive(Debug, Deserialize)]
struct StatusResponse {
    #[serde(default)]
    status: String,
    #[serde(default, alias = "id")]
    match_id: Option<String>,
    #[serde(default, alias = "ws_url", alias = "server_url", alias = "url")]
    gateway_url: Option<String>,
    #[serde(default, alias = "token", alias = "game_token")]
    handoff_token: Option<String>,
    #[serde(default, alias = "role", alias = "player_role")]
    seat: Option<SeatLabel>,
}

#[derive(Clone)]
pub struct LobbyOrchestrator {
    pub cfg: Config,
    http: Client,
    token: Arc<RwLock<Option<String>>>,
    active_matches: Arc<RwLock<HashSet<String>>>,
    searching: Arc<RwLock<bool>>,
}

impl LobbyOrchestrator {
    pub fn new(cfg: Config) -> Result<Self> {
        let http = Client::builder()
            .cookie_store(true)
            .timeout(Duration::from_secs(15))
            .build()?;

        let initial_token = cfg.bot_auth_token.clone();
        Ok(Self {
            cfg,
            http,
            token: Arc::new(RwLock::new(initial_token)),
            active_matches: Arc::new(RwLock::new(HashSet::new())),
            searching: Arc::new(RwLock::new(false)),
        })
    }

    /// Returns the raw JWT used in both `Cookie: token=<jwt>` (checked by `lobby.rs`)
    /// and `Authorization: Bearer <jwt>` (checked by Loco JWT API extractors).
    async fn auth_token(&self) -> Result<String> {
        if let Some(tok) = self.token.read().await.clone() {
            return Ok(tok);
        }

        let email = self
            .cfg
            .bot_email
            .clone()
            .context("Set BOT_AUTH_TOKEN or BOT_EMAIL/BOT_PASSWORD")?;
        let password = self
            .cfg
            .bot_password
            .clone()
            .context("BOT_PASSWORD required when BOT_AUTH_TOKEN is unset")?;

        let url = format!("{}{}", self.cfg.site_base_url, self.cfg.auth_login_path);
        let resp = self
            .http
            .post(&url)
            .json(&serde_json::json!({ "email": email, "password": password }))
            .send()
            .await?
            .error_for_status()?;

        // Check `Set-Cookie: token=...` first, then fall back to JSON `{ "token": "..." }`
        let cookie_tok = resp.cookies().find(|c| c.name() == "token").map(|c| c.value().to_string());
        let token = if let Some(t) = cookie_tok {
            t
        } else {
            let body: LoginResponse = resp.json().await?;
            body.token
        };

        *self.token.write().await = Some(token.clone());
        info!("Authenticated bot session with nine-ball.net");
        Ok(token)
    }

    fn with_auth(&self, req: RequestBuilder, token: &str) -> RequestBuilder {
        req.header(COOKIE, format!("token={token}"))
            .header(AUTHORIZATION, format!("Bearer {token}"))
    }

    /// Issues an open challenge / enters matchmaking via Loco's `find` handler.
    pub async fn issue_open_challenge(&self) -> Result<Option<MatchTicket>> {
        let token = self.auth_token().await?;
        let url = format!("{}{}", self.cfg.site_base_url, self.cfg.matchmaking_find_path);
        let resp = self
            .with_auth(self.http.post(&url), &token)
            .json(&serde_json::json!({}))
            .send()
            .await?
            .error_for_status()?;

        let text = resp.text().await?;
        if let Ok(ticket) = serde_json::from_str::<MatchTicket>(&text) {
            *self.searching.write().await = false;
            info!(match_id = %ticket.match_id, "Paired immediately on challenge creation");
            return Ok(Some(ticket));
        }

        *self.searching.write().await = true;
        info!("Posted open challenge / entered matchmaking queue");
        Ok(None)
    }

    /// Joins a specific open match from `/lobby/browse` via Loco's `join` handler.
    pub async fn join_open_challenge(&self, match_id: &str) -> Result<Option<MatchTicket>> {
        let token = self.auth_token().await?;
        let url = format!("{}{}", self.cfg.site_base_url, self.cfg.matchmaking_join_path);

        let resp = self
            .with_auth(self.http.post(&url), &token)
            .json(&serde_json::json!({ "match_id": match_id }))
            .send()
            .await?
            .error_for_status()?;

        let text = resp.text().await?;
        if let Ok(ticket) = serde_json::from_str::<MatchTicket>(&text) {
            info!(match_id = %ticket.match_id, "Joined open lobby match");
            return Ok(Some(ticket));
        }

        // Some implementations return status without immediate ticket; polling status will pick it up
        info!(match_id, "Requested join for open lobby match");
        Ok(None)
    }

    /// Leaves the matchmaking queue cleanly.
    pub async fn leave_queue(&self) -> Result<()> {
        let token = self.auth_token().await?;
        let url = format!("{}{}", self.cfg.site_base_url, self.cfg.matchmaking_leave_path);
        let _ = self
            .with_auth(self.http.post(&url), &token)
            .send()
            .await;
        *self.searching.write().await = false;
        Ok(())
    }

    /// Spawns a concurrent binary WebSocket player task for a MatchTicket.
    pub async fn spawn_match(&self, ticket: MatchTicket, default_seat: WhoseMove) {
        {
            let mut active = self.active_matches.write().await;
            if active.len() >= self.cfg.max_active_games || !active.insert(ticket.match_id.clone())
            {
                return;
            }
        }
        *self.searching.write().await = false;

        let match_id = ticket.match_id.clone();
        let active_ref = self.active_matches.clone();
        let cfg = self.cfg.clone();

        tokio::spawn(async move {
            if let Err(err) = play_match(ticket, default_seat, cfg).await {
                error!(%match_id, ?err, "Match session terminated with error");
            }
            active_ref.write().await.remove(&match_id);
        });
    }

    pub async fn run_forever(self) {
        let mut poll_tick = tokio::time::interval(Duration::from_secs(self.cfg.poll_interval_secs));
        let mut challenge_tick =
            tokio::time::interval(Duration::from_secs(self.cfg.challenge_interval_secs));

        loop {
            tokio::select! {
                _ = poll_tick.tick() => {
                    if let Err(err) = self.poll_status_and_lobby().await {
                        warn!(?err, "Polling tick failed");
                    }
                }
                _ = challenge_tick.tick() => {
                    if self.cfg.auto_issue_challenges {
                        if let Err(err) = self.maybe_issue_challenge().await {
                            warn!(?err, "Periodic challenge tick failed");
                        }
                    }
                }
            }
        }
    }

    async fn poll_status_and_lobby(&self) -> Result<()> {
        if self.active_matches.read().await.len() >= self.cfg.max_active_games {
            return Ok(());
        }

        // 1. Check matchmaking status for an allocated match server ticket
        if let Some(ticket) = self.check_matchmaking_status().await? {
            self.spawn_match(ticket, WhoseMove::Player1).await;
            return Ok(());
        }

        // 2. Optionally scan `/lobby/browse` for open human challenges to accept
        if self.cfg.auto_join_lobby && !*self.searching.read().await {
            if let Some(open_id) = self.find_open_lobby_match_id().await? {
                if !self.active_matches.read().await.contains(&open_id) {
                    if let Some(ticket) = self.join_open_challenge(&open_id).await? {
                        self.spawn_match(ticket, WhoseMove::Player2).await;
                    }
                }
            }
        }

        Ok(())
    }

    async fn maybe_issue_challenge(&self) -> Result<()> {
        if self.active_matches.read().await.len() >= self.cfg.max_active_games {
            return Ok(());
        }
        if *self.searching.read().await {
            return Ok(());
        }
        if let Some(ticket) = self.issue_open_challenge().await? {
            self.spawn_match(ticket, WhoseMove::Player1).await;
        }
        Ok(())
    }

    async fn check_matchmaking_status(&self) -> Result<Option<MatchTicket>> {
        let token = self.auth_token().await?;
        let url = format!(
            "{}{}",
            self.cfg.site_base_url, self.cfg.matchmaking_status_path
        );

        let resp = self
            .with_auth(self.http.get(&url), &token)
            .send()
            .await?;

        if !resp.status().is_success() {
            return Ok(None);
        }

        let body: StatusResponse = match resp.json().await {
            Ok(b) => b,
            Err(_) => return Ok(None),
        };

        if let (Some(match_id), Some(gateway_url), Some(handoff_token)) =
            (body.match_id, body.gateway_url, body.handoff_token)
        {
            return Ok(Some(MatchTicket {
                match_id,
                gateway_url,
                handoff_token,
                seat: body.seat,
            }));
        }

        if body.status.eq_ignore_ascii_case("searching") {
            *self.searching.write().await = true;
        }

        Ok(None)
    }

    /// Fetches `/lobby/browse` (which authenticates via the `token` cookie in `lobby.rs`)
    /// and extracts the first open searching match UUID rendered in the lobby table.
    async fn find_open_lobby_match_id(&self) -> Result<Option<String>> {
        let url = format!("{}{}", self.cfg.site_base_url, self.cfg.auth_login_path);
        let login_http = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(15))
            .build()?;

        let resp = login_http
            .post(&url)
            .form(&[("email", email.as_str()), ("password", password.as_str())])
            .send()
            .await?
            .error_for_status()?;

        // Check `Set-Cookie: token=...` first (handles 200 or 302/303 form redirects),
        // then fall back to JSON `{ "token": "..." }`
        let cookie_tok = resp
            .cookies()
            .find(|c| c.name() == "token")
            .map(|c| c.value().to_string());
        let token = if let Some(t) = cookie_tok {
            t
        } else {
            let body: LoginResponse = resp.json().await?;
            body.token
        };
        if !resp.status().is_success() {
            return Ok(None);
        }

        let html = resp.text().await?;
        // Avoid joining our own hosted game if BOT_USERNAME is set
        if let Some(bot_name) = &self.cfg.bot_username {
            if html.contains(bot_name) && count_uuids(&html) <= 1 {
                return Ok(None);
            }
        }

        Ok(extract_first_uuid(&html))
    }
}

fn is_hex(b: u8) -> bool {
    b.is_ascii_hexdigit()
}

/// Zero-dependency UUIDv4 scanner (`8-4-4-4-12` hex) for extracting `match_req.match_id`
/// from `home/lobby_browse.html` (e.g., `data-match-id="..."` or `joinMatch('...')`).
fn extract_first_uuid(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    if bytes.len() < 36 {
        return None;
    }
    for i in 0..=bytes.len() - 36 {
        let s = &bytes[i..i + 36];
        if s[8] == b'-'
            && s[13] == b'-'
            && s[18] == b'-'
            && s[23] == b'-'
            && s[0..8].iter().all(|&b| is_hex(b))
            && s[9..13].iter().all(|&b| is_hex(b))
            && s[14..18].iter().all(|&b| is_hex(b))
            && s[19..23].iter().all(|&b| is_hex(b))
            && s[24..36].iter().all(|&b| is_hex(b))
        {
            return std::str::from_utf8(s).ok().map(str::to_string);
        }
    }
    None
}

fn count_uuids(text: &str) -> usize {
    let mut count = 0;
    let mut rest = text;
    while let Some(found) = extract_first_uuid(rest) {
        count += 1;
        if let Some(pos) = rest.find(&found) {
            rest = &rest[pos + 36..];
        } else {
            break;
        }
    }
    count
}
