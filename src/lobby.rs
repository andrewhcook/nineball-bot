use crate::config::{BotCredential, Config};
use crate::game_client::play_match;
use crate::protocol::{MatchTicket, SeatLabel, WhoseMove};
use anyhow::{bail, Context, Result};
use reqwest::header::{AUTHORIZATION, COOKIE, LOCATION};
use reqwest::{Client, RequestBuilder, StatusCode};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tokio::sync::RwLock;
use tracing::{error, info, warn};

/// Grace period after `POST /api/matchmaking/find` while `MatchmakingWorker` inserts the DB row.
const SEARCH_GRACE_PERIOD: Duration = Duration::from_secs(12);

#[derive(Debug, Deserialize)]
struct LoginResponse {
    token: String,
}

#[derive(Debug, Deserialize)]
struct CurrentUserResponse {
    name: String,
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

#[derive(Debug, Clone)]
enum BotState {
    Idle,
    Searching { since: Instant },
    InGame { match_id: String },
}

#[derive(Debug, Serialize)]
pub struct BotStatusView {
    pub username: String,
    pub state: String,
    pub match_id: Option<String>,
    pub skill: f32,
}

enum StatusPoll {
    Ready(MatchTicket),
    Searching,
    Idle,
}

struct BotAccount {
    cred: BotCredential,
    resolved_name: RwLock<Option<String>>,
    token: RwLock<Option<String>>,
    state: RwLock<BotState>,
}

impl BotAccount {
    fn new(cred: BotCredential) -> Self {
        let initial_token = cred.auth_token.clone();
        Self {
            cred,
            resolved_name: RwLock::new(None),
            token: RwLock::new(initial_token),
            state: RwLock::new(BotState::Idle),
        }
    }

    async fn display_name(&self) -> String {
        self.resolved_name
            .read()
            .await
            .clone()
            .unwrap_or_else(|| self.cred.username.clone())
    }

    fn skill(&self, default_skill: f32) -> f32 {
        self.cred.skill.unwrap_or(default_skill).clamp(0.0, 1.0)
    }

    async fn clear_token_if_refreshable(&self) {
        if self.cred.email.is_some() && self.cred.password.is_some() {
            *self.token.write().await = None;
        }
    }
}

#[derive(Clone)]
pub struct BotPool {
    pub cfg: Config,
    http: Client,
    bots: Arc<Vec<Arc<BotAccount>>>,
    next_lobby_idx: Arc<AtomicUsize>,
}

impl BotPool {
    pub fn new(cfg: Config) -> Result<Self> {
        // Deliberately NO shared cookie_store so the 5 bot sessions never collide.
        let http = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(15))
            .build()?;

        let bots = cfg
            .bots
            .iter()
            .cloned()
            .map(|c| Arc::new(BotAccount::new(c)))
            .collect();

        Ok(Self {
            cfg,
            http,
            bots: Arc::new(bots),
            next_lobby_idx: Arc::new(AtomicUsize::new(0)),
        })
    }

    fn with_auth(&self, req: RequestBuilder, token: &str) -> RequestBuilder {
        req.header(COOKIE, format!("token={token}"))
            .header(AUTHORIZATION, format!("Bearer {token}"))
    }

    async fn auth_token(&self, bot: &BotAccount) -> Result<String> {
        if let Some(tok) = bot.token.read().await.clone() {
            return Ok(tok);
        }

        let email = bot
            .cred
            .email
            .clone()
            .with_context(|| format!("Bot {} needs auth_token or email/password", bot.cred.username))?;
        let password = bot
            .cred
            .password
            .clone()
            .with_context(|| format!("Bot {} missing password", bot.cred.username))?;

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
            bail!(
                "Bot {} login failed: status={status}, location={location:?}",
                bot.cred.username
            );
        };

        *bot.token.write().await = Some(token.clone());
        info!(bot = %bot.cred.username, "Authenticated bot session");

        // Resolve exact `users.name` from `/api/auth/current` so the bot-vs-bot guard
        // matches `/api/matchmaking/list` even if `username` in BOTS_JSON differs slightly.
        if bot.resolved_name.read().await.is_none() {
            let current_url = format!("{}{}", self.cfg.site_base_url, self.cfg.auth_current_path);
            if let Ok(res) = self.with_auth(self.http.get(&current_url), &token).send().await {
                if res.status().is_success() {
                    if let Ok(me) = res.json::<CurrentUserResponse>().await {
                        *bot.resolved_name.write().await = Some(me.name);
                    }
                }
            }
        }

        Ok(token)
    }

    async fn check_status(&self, bot: &BotAccount) -> Result<StatusPoll> {
        let token = self.auth_token(bot).await?;
        let url = format!("{}{}", self.cfg.site_base_url, self.cfg.matchmaking_status_path);
        let resp = self.with_auth(self.http.get(&url), &token).send().await?;

        let status = resp.status();
        if status == StatusCode::UNAUTHORIZED {
            bot.clear_token_if_refreshable().await;
            bail!("Bot {} unauthorized on status poll", bot.cred.username);
        }
        let text = resp.text().await?;
        if !status.is_success() {
            bail!("status poll failed ({status}): {text}");
        }

        let trimmed = text.trim().trim_matches('"');
        if trimmed.eq_ignore_ascii_case("searching") {
            return Ok(StatusPoll::Searching);
        }
        if trimmed.eq_ignore_ascii_case("idle") || trimmed.eq_ignore_ascii_case("finished") {
            return Ok(StatusPoll::Idle);
        }

        let ticket: MatchTicket = serde_json::from_str(&text)
            .with_context(|| format!("Failed to parse MatchTicket for {}: {text}", bot.cred.username))?;
        Ok(StatusPoll::Ready(ticket))
    }

    async fn issue_open_challenge(&self, bot: &BotAccount) -> Result<Option<MatchTicket>> {
        let token = self.auth_token(bot).await?;
        let url = format!("{}{}", self.cfg.site_base_url, self.cfg.matchmaking_find_path);
        let resp = self
            .with_auth(self.http.post(&url), &token)
            .json(&serde_json::json!({}))
            .send()
            .await?;

        let status = resp.status();
        if status == StatusCode::UNAUTHORIZED {
            bot.clear_token_if_refreshable().await;
            bail!("Bot {} unauthorized on find", bot.cred.username);
        }
        let text = resp.text().await?;
        info!(bot = %bot.cred.username, %status, body = %text, "Posted open challenge");

        if !status.is_success() {
            bail!("matchmaking find failed ({status}): {text}");
        }

        if let Ok(ticket) = serde_json::from_str::<MatchTicket>(&text) {
            return Ok(Some(ticket));
        }
        *bot.state.write().await = BotState::Searching {
            since: Instant::now(),
        };
        Ok(None)
    }

    async fn join_open_challenge(&self, bot: &BotAccount, match_id: &str) -> Result<MatchTicket> {
        let token = self.auth_token(bot).await?;
        let url = format!("{}{}", self.cfg.site_base_url, self.cfg.matchmaking_join_path);
        let resp = self
            .with_auth(self.http.post(&url), &token)
            .json(&serde_json::json!({ "match_id": match_id }))
            .send()
            .await?;

        let status = resp.status();
        if status == StatusCode::UNAUTHORIZED {
            bot.clear_token_if_refreshable().await;
            bail!("Bot {} unauthorized on join", bot.cred.username);
        }
        let text = resp.text().await?;
        info!(bot = %bot.cred.username, %match_id, %status, "Joined human lobby match");

        if !status.is_success() {
            bail!("matchmaking join failed ({status}): {text}");
        }

        let joined: JoinGameResponse = serde_json::from_str(&text)
            .with_context(|| format!("Failed to parse join response: {text}"))?;

        Ok(MatchTicket {
            match_id: joined.match_id.unwrap_or_else(|| match_id.to_string()),
            gateway_url: joined.gateway_url,
            handoff_token: joined.handoff_token,
            seat: joined.seat,
        })
    }

    async fn leave_queue_for(&self, bot: &BotAccount) -> Result<()> {
        let token = self.auth_token(bot).await?;
        let url = format!("{}{}", self.cfg.site_base_url, self.cfg.matchmaking_leave_path);
        let _ = self.with_auth(self.http.post(&url), &token).send().await;
        Ok(())
    }

    async fn spawn_match(&self, bot: Arc<BotAccount>, ticket: MatchTicket, default_seat: WhoseMove) {
        {
            let mut st = bot.state.write().await;
            if matches!(*st, BotState::InGame { .. }) {
                return;
            }
            *st = BotState::InGame {
                match_id: ticket.match_id.clone(),
            };
        }

        let pool = self.clone();
        let match_id = ticket.match_id.clone();
        let bot_name = bot.display_name().await;
        let skill = bot.skill(self.cfg.default_skill);
        let cfg = self.cfg.clone();

        tokio::spawn(async move {
            if let Err(err) = play_match(ticket, default_seat, bot_name.clone(), skill, cfg).await {
                error!(bot = %bot_name, %match_id, ?err, "Match session terminated with error");
            }
            // Clean up DB state just like lobby_browse.html does on game over
            if let Err(err) = pool.leave_queue_for(&bot).await {
                warn!(bot = %bot_name, ?err, "Post-match leave cleanup failed");
            }
            *bot.state.write().await = BotState::Idle;
            info!(bot = %bot_name, %match_id, "Bot returned to Idle");
        });
    }

    async fn known_bot_names_lower(&self) -> HashSet<String> {
        let mut names = HashSet::with_capacity(self.bots.len() * 2);
        for bot in self.bots.iter() {
            names.insert(bot.cred.username.to_ascii_lowercase());
            if let Some(resolved) = bot.resolved_name.read().await.as_ref() {
                names.insert(resolved.to_ascii_lowercase());
            }
        }
        names
    }

    async fn pick_idle_bot(&self) -> Option<Arc<BotAccount>> {
        let len = self.bots.len();
        let start = self.next_lobby_idx.fetch_add(1, Ordering::Relaxed) % len;
        for offset in 0..len {
            let candidate = &self.bots[(start + offset) % len];
            if matches!(*candidate.state.read().await, BotState::Idle) {
                return Some(candidate.clone());
            }
        }
        None
    }

    async fn fetch_lobby_list(&self) -> Result<Vec<LobbyListItem>> {
        let url = format!("{}{}", self.cfg.site_base_url, self.cfg.matchmaking_list_path);
        let resp = self.http.get(&url).send().await?;
        if !resp.status().is_success() {
            return Ok(Vec::new());
        }
        Ok(resp.json().await.unwrap_or_default())
    }

    /// Runs once on startup: authenticates every bot and clears any leftover `searching` rows
    /// from previous container runs so two bots can never accidentally match each other.
    async fn startup_cleanup(&self) {
        info!(count = self.bots.len(), "Initializing bot pool and clearing stale lobby rows");
        for bot in self.bots.iter() {
            match self.leave_queue_for(bot).await {
                Ok(()) => info!(bot = %bot.cred.username, "Cleared prior queue state"),
                Err(err) => warn!(bot = %bot.cred.username, ?err, "Startup auth/cleanup failed"),
            }
        }
    }

    pub async fn run_forever(self) {
        self.startup_cleanup().await;

        let mut tick = tokio::time::interval(Duration::from_secs(self.cfg.poll_interval_secs));
        loop {
            tick.tick().await;
            if let Err(err) = self.reconcile_once().await {
                warn!(?err, "Pool reconciliation tick failed");
            }
        }
    }

    async fn reconcile_once(&self) -> Result<()> {
        // 1. Poll status for every bot currently waiting in the lobby
        for bot in self.bots.iter() {
            let since = match *bot.state.read().await {
                BotState::Searching { since } => since,
                _ => continue,
            };

            match self.check_status(bot).await {
                Ok(StatusPoll::Ready(ticket)) => {
                    self.spawn_match(bot.clone(), ticket, WhoseMove::Player1).await;
                }
                Ok(StatusPoll::Searching) => {}
                Ok(StatusPoll::Idle) => {
                    if since.elapsed() >= SEARCH_GRACE_PERIOD {
                        warn!(bot = %bot.cred.username, "Search returned idle after grace period; resetting to Idle");
                        *bot.state.write().await = BotState::Idle;
                    }
                }
                Err(err) => {
                    warn!(bot = %bot.cred.username, ?err, "Status poll failed");
                }
            }
        }

        // 2. Hard invariant: never allow >1 bot in Searching simultaneously
        let mut searching_bots: Vec<Arc<BotAccount>> = Vec::new();
        for bot in self.bots.iter() {
            if matches!(*bot.state.read().await, BotState::Searching { .. }) {
                searching_bots.push(bot.clone());
            }
        }
        for extra in searching_bots.iter().skip(1) {
            warn!(bot = %extra.cred.username, "Extra bot found searching; leaving queue");
            let _ = self.leave_queue_for(extra).await;
            *extra.state.write().await = BotState::Idle;
        }
        let mut searching_count = searching_bots.len().min(1);

        // 3. Inspect live lobby list once per tick
        let lobby_games = self.fetch_lobby_list().await?;
        let bot_names = self.known_bot_names_lower().await;

        // 4. Optional: assign Idle bots to open HUMAN challenges (strictly excluding all bots)
        if self.cfg.auto_join_lobby {
            for game in &lobby_games {
                if bot_names.contains(&game.host_name.to_ascii_lowercase()) {
                    continue;
                }
                let Some(idle_bot) = self.pick_idle_bot().await else {
                    break;
                };
                match self.join_open_challenge(&idle_bot, &game.id).await {
                    Ok(ticket) => {
                        self.spawn_match(idle_bot, ticket, WhoseMove::Player2).await;
                    }
                    Err(err) => {
                        warn!(
                            bot = %idle_bot.cred.username,
                            match_id = %game.id,
                            ?err,
                            "Failed joining human lobby game"
                        );
                    }
                }
            }
        }

        // 5. Maintain exactly ONE bot waiting in the lobby (if any Idle bot is available)
        let lobby_already_has_bot = lobby_games
            .iter()
            .any(|g| bot_names.contains(&g.host_name.to_ascii_lowercase()));

        if self.cfg.auto_issue_challenges && searching_count == 0 && !lobby_already_has_bot {
            if let Some(next_bot) = self.pick_idle_bot().await {
                match self.issue_open_challenge(&next_bot).await {
                    Ok(Some(ticket)) => {
                        self.spawn_match(next_bot, ticket, WhoseMove::Player1).await;
                    }
                    Ok(None) => {
                        searching_count = 1;
                    }
                    Err(err) => {
                        warn!(bot = %next_bot.cred.username, ?err, "Failed posting open challenge");
                    }
                }
            }
        }

        let _ = searching_count;
        Ok(())
    }

    // --- Admin / HTTP Control Helpers ---

    pub async fn status_snapshot(&self) -> Vec<BotStatusView> {
        let mut out = Vec::with_capacity(self.bots.len());
        for bot in self.bots.iter() {
            let (state, match_id) = match &*bot.state.read().await {
                BotState::Idle => ("idle".to_string(), None),
                BotState::Searching { .. } => ("searching".to_string(), None),
                BotState::InGame { match_id } => ("in_game".to_string(), Some(match_id.clone())),
            };
            out.push(BotStatusView {
                username: bot.display_name().await,
                state,
                match_id,
                skill: bot.skill(self.cfg.default_skill),
            });
        }
        out
    }

    pub async fn trigger_manual_challenge(&self, match_id: Option<String>) -> Result<()> {
        let bot = self
            .pick_idle_bot()
            .await
            .context("All bots are currently busy")?;

        if let Some(id) = match_id {
            let ticket = self.join_open_challenge(&bot, &id).await?;
            self.spawn_match(bot, ticket, WhoseMove::Player2).await;
        } else {
            // Only allow a manual open challenge if no bot is already searching
            for existing in self.bots.iter() {
                if matches!(*existing.state.read().await, BotState::Searching { .. }) {
                    bail!("A bot is already waiting in the lobby");
                }
            }
            if let Some(ticket) = self.issue_open_challenge(&bot).await? {
                self.spawn_match(bot, ticket, WhoseMove::Player1).await;
            }
        }
        Ok(())
    }

    pub async fn accept_pushed_ticket(&self, ticket: MatchTicket) -> Result<()> {
        let bot = self
            .pick_idle_bot()
            .await
            .context("All bots are currently busy")?;
        self.spawn_match(bot, ticket, WhoseMove::Player2).await;
        Ok(())
    }

    pub async fn leave_all_queues(&self) {
        for bot in self.bots.iter() {
            if matches!(*bot.state.read().await, BotState::Searching { .. }) {
                let _ = self.leave_queue_for(bot).await;
                *bot.state.write().await = BotState::Idle;
            }
        }
    }
}