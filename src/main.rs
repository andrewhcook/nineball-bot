mod config;
mod engine;
mod game_client;
mod lobby;
mod protocol;

use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    routing::{get, post},
    Json, Router,
};
use config::Config;
use lobby::{BotPool, BotStatusView};
use protocol::MatchTicket;
use serde::Deserialize;
use std::net::SocketAddr;
use tracing::info;

#[derive(Deserialize)]
struct TriggerChallenge {
    match_id: Option<String>,
}

fn check_api_key(expected: &Option<String>, headers: &HeaderMap) -> bool {
    let Some(exp) = expected else {
        return true;
    };
    headers
        .get("x-api-key")
        .and_then(|v| v.to_str().ok())
        .is_some_and(|v| v == exp)
}

async fn health() -> &'static str {
    "ok"
}

async fn status(State(pool): State<BotPool>) -> Json<Vec<BotStatusView>> {
    Json(pool.status_snapshot().await)
}

async fn manual_challenge(
    State(pool): State<BotPool>,
    headers: HeaderMap,
    Json(body): Json<TriggerChallenge>,
) -> StatusCode {
    if !check_api_key(&pool.cfg.admin_api_key, &headers) {
        return StatusCode::UNAUTHORIZED;
    }
    match pool.trigger_manual_challenge(body.match_id).await {
        Ok(()) => StatusCode::ACCEPTED,
        Err(_) => StatusCode::CONFLICT,
    }
}

async fn join_match_webhook(
    State(pool): State<BotPool>,
    headers: HeaderMap,
    Json(ticket): Json<MatchTicket>,
) -> StatusCode {
    if !check_api_key(&pool.cfg.admin_api_key, &headers) {
        return StatusCode::UNAUTHORIZED;
    }
    match pool.accept_pushed_ticket(ticket).await {
        Ok(()) => StatusCode::ACCEPTED,
        Err(_) => StatusCode::CONFLICT,
    }
}

async fn leave_queue_handler(
    State(pool): State<BotPool>,
    headers: HeaderMap,
) -> StatusCode {
    if !check_api_key(&pool.cfg.admin_api_key, &headers) {
        return StatusCode::UNAUTHORIZED;
    }
    pool.leave_all_queues().await;
    StatusCode::OK
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    let _ = rustls::crypto::ring::default_provider().install_default();

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "nineball_bot=info".into()),
        )
        .init();

    let cfg = Config::from_env()?;
    let port = cfg.port;
    let bot_count = cfg.bots.len();
    let pool = BotPool::new(cfg)?;

    tokio::spawn(pool.clone().run_forever());

    let app = Router::new()
        .route("/health", get(health))
        .route("/status", get(status))
        .route("/challenge", post(manual_challenge))
        .route("/join", post(join_match_webhook))
        .route("/leave", post(leave_queue_handler))
        .with_state(pool);

    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    info!(%addr, bot_count, "Render control server listening");
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}