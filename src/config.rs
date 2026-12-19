use crate::protocol::TableDims;
use anyhow::{Context, Result};
use std::env;

#[derive(Clone, Debug)]
pub struct Config {
    pub port: u16,
    pub site_base_url: String,
    pub bot_user_id: Option<String>,
    pub bot_username: Option<String>,
    pub bot_email: Option<String>,
    pub bot_password: Option<String>,
    /// Pre-issued JWT value stored in the `token` cookie used by nine-ball.net
    pub bot_auth_token: Option<String>,
    pub admin_api_key: Option<String>,

    // Configurable Loco route paths so you can adjust without recompiling
    pub auth_login_path: String,
    pub lobby_browse_path: String,
    pub matchmaking_find_path: String,
    pub matchmaking_status_path: String,
    pub matchmaking_join_path: String,
    pub matchmaking_leave_path: String,

    // Behavior tuning
    pub poll_interval_secs: u64,
    pub challenge_interval_secs: u64,
    pub max_active_games: usize,
    pub shot_delay_ms: u64,
    /// 1.0 = laser accurate, 0.85 = strong human-like player
    pub bot_skill: f32,
    pub auto_issue_challenges: bool,
    pub auto_join_lobby: bool,

    pub table: TableDims,
}

impl Config {
    pub fn from_env() -> Result<Self> {
        let parse_f32 = |key: &str, default: f32| -> f32 {
            env::var(key)
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(default)
        };
        let parse_u64 = |key: &str, default: u64| -> u64 {
            env::var(key)
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(default)
        };
        let parse_bool = |key: &str, default: bool| -> bool {
            env::var(key)
                .ok()
                .map(|v| matches!(v.to_ascii_lowercase().as_str(), "1" | "true" | "yes"))
                .unwrap_or(default)
        };

        Ok(Self {
            port: env::var("PORT")
                .unwrap_or_else(|_| "10000".into())
                .parse()
                .context("PORT must be a valid u16")?,
            site_base_url: env::var("NINEBALL_BASE_URL")
                .unwrap_or_else(|_| "https://nine-ball.net".into())
                .trim_end_matches('/')
                .to_string(),
            bot_user_id: env::var("BOT_USER_ID").ok().filter(|s| !s.is_empty()),
            bot_username: env::var("BOT_USERNAME").ok().filter(|s| !s.is_empty()),
            bot_email: env::var("BOT_EMAIL").ok().filter(|s| !s.is_empty()),
            bot_password: env::var("BOT_PASSWORD").ok().filter(|s| !s.is_empty()),
            bot_auth_token: env::var("BOT_AUTH_TOKEN").ok().filter(|s| !s.is_empty()),
            admin_api_key: env::var("ADMIN_API_KEY").ok().filter(|s| !s.is_empty()),

            auth_login_path: env::var("AUTH_LOGIN_PATH")
                .unwrap_or_else(|_| "/api/auth/login".into()),
            lobby_browse_path: env::var("LOBBY_BROWSE_PATH")
                .unwrap_or_else(|_| "/lobby/browse".into()),
            matchmaking_find_path: env::var("MATCHMAKING_FIND_PATH")
                .unwrap_or_else(|_| "/api/matchmaking/find".into()),
            matchmaking_status_path: env::var("MATCHMAKING_STATUS_PATH")
                .unwrap_or_else(|_| "/api/matchmaking/status".into()),
            matchmaking_join_path: env::var("MATCHMAKING_JOIN_PATH")
                .unwrap_or_else(|_| "/api/matchmaking/join".into()),
            matchmaking_leave_path: env::var("MATCHMAKING_LEAVE_PATH")
                .unwrap_or_else(|_| "/api/matchmaking/leave".into()),

            poll_interval_secs: parse_u64("POLL_INTERVAL_SECS", 4),
            challenge_interval_secs: parse_u64("CHALLENGE_INTERVAL_SECS", 45),
            max_active_games: env::var("MAX_ACTIVE_GAMES")
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(2),
            shot_delay_ms: parse_u64("SHOT_DELAY_MS", 1100),
            bot_skill: parse_f32("BOT_SKILL", 0.88).clamp(0.0, 1.0),
            auto_issue_challenges: parse_bool("AUTO_ISSUE_CHALLENGES", true),
            auto_join_lobby: parse_bool("AUTO_JOIN_LOBBY", true),

            table: TableDims {
                table_width: parse_f32("TABLE_WIDTH", 0.68),
                table_length: parse_f32("TABLE_LENGTH", 1.36),
                ball_radius: parse_f32("STANDARD_BALL_RADIUS", 0.028575),
                cue_radius: parse_f32("CUE_BALL_RADIUS", 0.028575),
                // Matches WALL_DIMENSIONS.half_size.x = 0.02 in server/src/main.rs
                wall_half_thickness: parse_f32("WALL_HALF_THICKNESS", 0.02),
            },
        })
    }
}
