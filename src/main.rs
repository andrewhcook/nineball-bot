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
use lobby::LobbyOrchestrator;
use protocol::{MatchTicket, WhoseMove};
use serde::Deserialize;
use std::net::SocketAddr;
use tracing::info;

#[derive(Deserialize)]
struct TriggerChallenge {
    /// If provided, joins this specific open match_id; otherwise posts a new open challenge.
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

async fn manual_challenge(
    State(lobby): State<LobbyOrchestrator>,
    headers: HeaderMap,
    Json(body): Json<TriggerChallenge>,
) -> StatusCode {
    if !check_api_key(&lobby.cfg.admin_api_key, &headers) {
        return StatusCode::UNAUTHORIZED;
    }

    let result = match body.match_id {
        Some(ref id) => lobby
            .join_open_challenge(id)
            .await
            .map(|t| (t, WhoseMove::Player2)),
        None => lobby
            .issue_open_challenge()
            .await
            .map(|t| (t, WhoseMove::Player1)),
    };

    match result {
        Ok((Some(ticket), default_seat)) => {
            lobby.spawn_match(ticket, default_seat).await;
            StatusCode::ACCEPTED
        }
        Ok((None, _)) => StatusCode::ACCEPTED,
        Err(_) => StatusCode::BAD_GATEWAY,
    }
}

/// Optional webhook endpoint: Loco can POST a MatchTicket directly when a match server starts.
async fn join_match_webhook(
    State(lobby): State<LobbyOrchestrator>,
    headers: HeaderMap,
    Json(ticket): Json<MatchTicket>,
) -> StatusCode {
    if !check_api_key(&lobby.cfg.admin_api_key, &headers) {
        return StatusCode::UNAUTHORIZED;
    }
    lobby.spawn_match(ticket, WhoseMove::Player2).await;
    StatusCode::ACCEPTED
}

async fn leave_queue_handler(
    State(lobby): State<LobbyOrchestrator>,
    headers: HeaderMap,
) -> StatusCode {
    if !check_api_key(&lobby.cfg.admin_api_key, &headers) {
        return StatusCode::UNAUTHORIZED;
    }
    match lobby.leave_queue().await {
        Ok(()) => StatusCode::OK,
        Err(_) => StatusCode::BAD_GATEWAY,
    }
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    // Ensure rustls uses the ring CryptoProvider across both reqwest and tokio-tungstenite
    let _ = rustls::crypto::ring::default_provider().install_default();

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| "nineball_bot=info".into()),
        )
        .init();

    let cfg = Config::from_env()?;
    let port = cfg.port;
    let lobby = LobbyOrchestrator::new(cfg)?;

    tokio::spawn(lobby.clone().run_forever());

    let app = Router::new()
        .route("/health", get(health))
        .route("/challenge", post(manual_challenge))
        .route("/join", post(join_match_webhook))
        .route("/leave", post(leave_queue_handler))
        .with_state(lobby);

    let addr = SocketAddr::from(([0, 0, 0, 0], port));
    info!(%addr, "Render control server listening");
    let listener = tokio::net::TcpListener::bind(addr).await?;
    axum::serve(listener, app).await?;
    Ok(())
}
