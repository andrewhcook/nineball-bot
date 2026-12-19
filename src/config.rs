use crate::protocol::TableDims;
use anyhow::{bail, Context, Result};
use serde::Deserialize;
use std::env;

#[derive(Clone, Debug, Deserialize)]
pub struct BotCredential {
    pub username: String,
    #[serde(default)]
    pub email: Option<String>,
    #[serde(default)]
    pub password: Option<String>,
    #[serde(default)]
    pub auth_token: Option<String>,
    /// Optional per-bot skill override (0.0..=1.0). Defaults to `BOT_SKILL`.
    #[serde(default)]
    pub skill: Option<f32>,
}

#[derive(Clone, Debug)]
pub struct Config {
    pub port: u16,
    pub site_base_url: String,
    pub bots: Vec<BotCredential>,
    pub admin_api_key: Option<String>,

    // Configurable Loco route paths
    pub auth_login_path: String,
    pub auth_current_path: String,
    pub matchmaking_find_path: String,
    pub matchmaking_status_path: String,
    pub matchmaking_join_path: String,
    pub matchmaking_leave_path: String,
    pub matchmaking_list_path: String,

    // Behavior tuning
    pub poll_interval_secs: u64,
    pub shot_delay_ms: u64,
    pub default_skill: f32,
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

        let bots: Vec<BotCredential> = match env::var("BOTS_JSON") {
            Ok(raw) if !raw.trim().is_empty() => {
                serde_json::from_str(&raw).context("BOTS_JSON must be a valid JSON array")?
            }
            _ => {
                let single = BotCredential {
                    username: env::var("BOT_USERNAME").unwrap_or_else(|_| "NineBallBot".into()),
                    email: env::var("BOT_EMAIL").ok().filter(|s| !s.is_empty()),
                    password: env::var("BOT_PASSWORD").ok().filter(|s| !s.is_empty()),
                    auth_token: env::var("BOT_AUTH_TOKEN").ok().filter(|s| !s.is_empty()),
                    skill: None,
                };
                vec![single]
            }
        };

        if bots.is_empty() {
            bail!("Configure at least one bot in BOTS_JSON or BOT_EMAIL/BOT_PASSWORD");
        }

        Ok(Self {
            port: env::var("PORT")
                .unwrap_or_else(|_| "10000".into())
                .parse()
                .context("PORT must be a valid u16")?,
            site_base_url: env::var("NINEBALL_BASE_URL")
                .unwrap_or_else(|_| "https://nine-ball.net".into())
                .trim_end_matches('/')
                .to_string(),
            bots,
            admin_api_key: env::var("ADMIN_API_KEY").ok().filter(|s| !s.is_empty()),

            auth_login_path: env::var("AUTH_LOGIN_PATH")
                .unwrap_or_else(|_| "/api/auth/login".into()),
            auth_current_path: env::var("AUTH_CURRENT_PATH")
                .unwrap_or_else(|_| "/api/auth/current".into()),
            matchmaking_find_path: env::var("MATCHMAKING_FIND_PATH")
                .unwrap_or_else(|_| "/api/matchmaking/find".into()),
            matchmaking_status_path: env::var("MATCHMAKING_STATUS_PATH")
                .unwrap_or_else(|_| "/api/matchmaking/status".into()),
            matchmaking_join_path: env::var("MATCHMAKING_JOIN_PATH")
                .unwrap_or_else(|_| "/api/matchmaking/join".into()),
            matchmaking_leave_path: env::var("MATCHMAKING_LEAVE_PATH")
                .unwrap_or_else(|_| "/api/matchmaking/leave".into()),
            matchmaking_list_path: env::var("MATCHMAKING_LIST_PATH")
                .unwrap_or_else(|_| "/api/matchmaking/list".into()),

            poll_interval_secs: parse_u64("POLL_INTERVAL_SECS", 4),
            shot_delay_ms: parse_u64("SHOT_DELAY_MS", 1100),
            default_skill: parse_f32("BOT_SKILL", 0.88).clamp(0.0, 1.0),
            auto_issue_challenges: parse_bool("AUTO_ISSUE_CHALLENGES", true),
            auto_join_lobby: parse_bool("AUTO_JOIN_LOBBY", true),

            table: TableDims {
                table_width: parse_f32("TABLE_WIDTH", 1.3716 * 1.05 / 2.0),
                table_length: parse_f32("TABLE_LENGTH", 1.3716 * 1.05),
                ball_radius: parse_f32("STANDARD_BALL_RADIUS", 5.7 / 100.0 / 2.0),
                cue_radius: parse_f32("CUE_BALL_RADIUS", 5.7127 / 100.0 / 2.0),
                wall_half_thickness: parse_f32("WALL_HALF_THICKNESS", 0.02),
            },
        })
    }
}