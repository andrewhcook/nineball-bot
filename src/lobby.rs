use crate::config::Config;
use crate::game_client::play_match;
use crate::protocol::{MatchTicket, SeatLabel, WhoseMove};
use anyhow::{Context, Result};
use reqwest::header::{AUTHORIZATION, COOKIE, LOCATION};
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
struct LobbyListItem {
    id: String,
    host_name: String,
}

#[derive(Debug, Deserialize)]
struct JoinGameResponse {
    gateway_url: String,
    handoff_token: String,
    #[serde(default)]
    match_id: Option<String>,
    #[serde(default)]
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
            .redirect(reqwest::redirect::Policy::none())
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
            .form(&[("email", email.as_str()), ("password", password.as_str())])
            .send()
            .await?;

        let status = resp.status();
        let location = resp
            .headers()
            .get(LOCATION)
            .and_then(|v| v.to_str().ok())
            .map(str::to_string);

        // Loco's `auth.rs` sets `Set-Cookie: token=<jwt>` and returns a 303/302 Redirect to /lobby
        let cookie_tok = resp
            .cookies()
            .find(|c| c.name() == "token")
            .map(|c| c.value().to_string());

        let token = if let Some(t) = cookie_tok {
            t
        } else if status.is_success() {
            let body: LoginResponse = resp.json().await?;
            body.token
        } else {
            anyhow::bail!("login failed: status={status}, location={location:?}");
        };

        *self.token.write().await = Some(token.clone());
        info!("Authenticated bot session with nine-ball.net");
        Ok(token)
    }

    fn with_auth(&self, req: RequestBuilder, token: &str) -> RequestBuilder {
        req.header(COOKIE, format!("token={token}"))
            .header(AUTHORIZATION, format!("Bearer {token}"))
    }

    /// Calls `POST /api/matchmaking/find` (triggers `MatchmakingWorker::perform_later`).
    pub async fn issue_open_challenge(&self) -> Result<Option<MatchTicket>> {
        let token = self.auth_token().await?;
        let url = format!("{}{}", self.cfg.site_base_url, self.cfg.matchmaking_find_path);
        let resp = self
            .with_auth(self.http.post(&url), &token)
            .json(&serde_json::json!({}))
            .send()
            .await?;

        let status = resp.status();
        let text = resp.text().await?;
        info!(%url, %status, body = %text, "Response from matchmaking find");

        if !status.is_success() {
            anyhow::bail!("matchmaking find failed: status={status}, body={text}");
        }

        if let Ok(ticket) = serde_json::from_str::<MatchTicket>(&text) {
            *self.searching.write().await = false;
            return Ok(Some(ticket));
        }

        *self.searching.write().await = true;
        Ok(None)
    }

    /// Joins a specific open match from `GET /api/matchmaking/list` via `POST /api/matchmaking/join`.
    pub async fn join_open_challenge(&self, match_id: &str) -> Result<Option<MatchTicket>> {
        let token = self.auth_token().await?;
        let url = format!("{}{}", self.cfg.site_base_url, self.cfg.matchmaking_join_path);

        let resp = self
            .with_auth(self.http.post(&url), &token)
            .json(&serde_json::json!({ "match_id": match_id }))
            .send()
            .await?;

        let status = resp.status();
        let text = resp.text().await?;
        info!(%url, %status, body = %text, "Response from matchmaking join");

        if !status.is_success() {
            anyhow::bail!("matchmaking join failed: status={status}, body={text}");
        }

        let joined: JoinGameResponse = serde_json::from_str(&text)
            .with_context(|| format!("Failed to parse join response: {text}"))?;

        Ok(Some(MatchTicket {
            match_id: joined.match_id.unwrap_or_else(|| match_id.to_string()),
            gateway_url: joined.gateway_url,
            handoff_token: joined.handoff_token,
            seat: joined.seat,
        }))
    }

    pub async fn leave_queue(&self) -> Result<()> {
        let token = self.auth_token().await?;
        let url = format!("{}{}", self.cfg.site_base_url, self.cfg.matchmaking_leave_path);
        let _ = self.with_auth(self.http.post(&url), &token).send().await;
        *self.searching.write().await = false;
        Ok(())
    }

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

        // 1. Check `GET /api/matchmaking/status` for ready ticket or searching/idle text
        if let Some(ticket) = self.check_matchmaking_status().await? {
            self.spawn_match(ticket, WhoseMove::Player1).await;
            return Ok(());
        }

        // 2. Scan `GET /api/matchmaking/list` JSON for open human games to join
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

        let status = resp.status();
        let text = resp.text().await?;
        let trimmed = text.trim().trim_matches('"');

        if !status.is_success() {
            warn!(%url, %status, body = %text, "Unexpected matchmaking status response");
            return Ok(None);
        }

        if trimmed.eq_ignore_ascii_case("searching") {
            *self.searching.write().await = true;
            return Ok(None);
        }

        if trimmed.eq_ignore_ascii_case("idle") || trimmed.eq_ignore_ascii_case("finished") {
            *self.searching.write().await = false;
            return Ok(None);
        }

        // Ready game: Loco returns `format::json(game)`
        let ticket: MatchTicket = serde_json::from_str(&text)
            .with_context(|| format!("Failed to parse ready MatchTicket from status: {text}"))?;

        *self.searching.write().await = false;
        Ok(Some(ticket))
    }

    /// Calls `GET /api/matchmaking/list` (same JSON endpoint `lobby_browse.html` uses).
    async fn find_open_lobby_match_id(&self) -> Result<Option<String>> {
        let url = format!("{}/api/matchmaking/list", self.cfg.site_base_url);
        let resp = self.http.get(&url).send().await?;
        if !resp.status().is_success() {
            return Ok(None);
        }

        let games: Vec<LobbyListItem> = resp.json().await?;
        let bot_name = self.cfg.bot_username.as_deref();

        Ok(games
            .into_iter()
            .find(|g| bot_name.map_or(true, |name| !g.host_name.eq_ignore_ascii_case(name)))
            .map(|g| g.id))
    }
}