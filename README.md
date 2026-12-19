# nineball-bot

Autonomous Rust 9-ball player and challenge orchestrator built for `nine-ball.net` and packaged for Render.

## Architecture

- **`src/lobby.rs`**: Authenticates with the Loco backend (sending both `Cookie: token=<jwt>` for `/lobby/browse` and `Authorization: Bearer <jwt>` for API routes), posts open challenges via `find`, polls `status` for allocated match tickets, and optionally scans `/lobby/browse` to join open games.
- **`src/game_client.rs`**: Connects to `<gateway_url>?token=<handoff_token>` over binary WebSockets, deserializes 60 Hz `bincode` `GameState` frames, handles gravity settling after `BallPlacement`, auto-corrects seat assignment if omitted by Loco, and submits `ClientMessage::Shot` / `ClientMessage::BallPlacement` binary frames.
- **`src/engine.rs`**: 9-ball shot planner calibrated to Rapier3D physics (break shot, direct ghost-ball pots with tangent scratch avoidance and next-ball shape, legal early-9 combinations, 1-rail banks, 1-rail kicks, smart ball-in-hand placement, and configurable `BOT_SKILL` jitter).
- **`src/main.rs`**: Runs the background lobby/matchmaking orchestrator alongside an Axum control server exposing `/health`, `/challenge`, `/join`, and `/leave`.

## Before Deploying to Render

1. **Verify `bincode` layout (`src/protocol.rs`):** Confirm that the field order of `GameState` and `BallData`, and variant order of `WhoseMove`, `GamePhase`, and `ClientMessage`, match `nine_ball_game/src/lib.rs` verbatim.
2. **Match table constants (`render.yaml` / env vars):** Set `TABLE_WIDTH`, `TABLE_LENGTH`, `STANDARD_BALL_RADIUS`, and `CUE_BALL_RADIUS` to the exact values defined in `nine_ball_game/src/lib.rs`.
3. **Configure credentials & routes:** Set `BOT_AUTH_TOKEN` (the `token` cookie value for your bot user) or `BOT_EMAIL`/`BOT_PASSWORD`, and verify the `MATCHMAKING_*_PATH` env vars match your Loco router prefixes.
4. **Deploy:** Push this directory to a Git repo and create a Render Blueprint from `render.yaml` (or deploy via Docker Web Service).

## Control Endpoints

All mutating endpoints accept an `x-api-key: <ADMIN_API_KEY>` header when `ADMIN_API_KEY` is configured.

- `GET /health` — Render health check.
- `POST /challenge` — Body `{}` posts a new open challenge; body `{"match_id": "<uuid>"}` joins an existing open match.
- `POST /join` — Directly accepts a `MatchTicket` JSON payload (`match_id`, `gateway_url`, `handoff_token`, optional `seat`) so Loco can push matches to the bot immediately.
- `POST /leave` — Removes the bot from the matchmaking queue.
