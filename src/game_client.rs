use crate::config::Config;
use crate::engine::{choose_ball_in_hand, compute_shot};
use crate::protocol::{ClientMessage, GamePhase, GameState, MatchTicket, WhoseMove};
use anyhow::Result;
use futures_util::{SinkExt, StreamExt};
use std::time::{Duration, Instant};
use tokio_tungstenite::tungstenite::Message;
use tracing::{info, warn};

pub async fn play_match(
    ticket: MatchTicket,
    default_seat: WhoseMove,
    cfg: Config,
) -> Result<()> {
    let sep = if ticket.gateway_url.contains('?') { "&" } else { "?" };
    let full_url = format!("{}{}token={}", ticket.gateway_url, sep, ticket.handoff_token);

    let mut my_seat = ticket.seat.map(WhoseMove::from).unwrap_or(default_seat);
    let mut seat_confirmed = ticket.seat.is_some();

    info!(
        match_id = %ticket.match_id,
        ?my_seat,
        seat_confirmed,
        "Connecting to game server"
    );

    let (ws_stream, _) = tokio_tungstenite::connect_async(full_url.as_str()).await?;
    let (mut write, mut read) = ws_stream.split();

    let mut last_shot_sent: Option<Instant> = None;
    let mut last_placement_sent: Option<Instant> = None;
    let mut turn_ready_since: Option<Instant> = None;
    let mut logged_first_state = false;

    while let Some(frame) = read.next().await {
        let msg = frame?;
        let Message::Binary(bytes) = msg else {
            continue;
        };

        let state: GameState = match bincode::deserialize(&bytes) {
            Ok(s) => s,
            Err(err) => {
                warn!(
                    ?err,
                    len = bytes.len(),
                    "Failed to deserialize bincode GameState"
                );
                continue;
            }
        };

        if !logged_first_state {
            let cue_pos = state.balls.iter().find(|b| b.is_cue).map(|b| b.position);
            info!(
                match_id = %ticket.match_id,
                whose_move = ?state.whose_move,
                phase = ?state.phase,
                ball_count = state.balls.len(),
                ?cue_pos,
                "Received first GameState from game server"
            );
            logged_first_state = true;
        }

        if state.whose_move != my_seat {
            turn_ready_since = None;
            last_shot_sent = None;
            last_placement_sent = None;
            continue;
        }

        match state.phase {
            GamePhase::BallInHand => {
                if let Some(sent_at) = last_placement_sent {
                    if sent_at.elapsed() < Duration::from_secs(2) {
                        continue;
                    }
                    if !seat_confirmed {
                        my_seat = my_seat.opposite();
                        seat_confirmed = true;
                        last_placement_sent = None;
                        info!(
                            match_id = %ticket.match_id,
                            ?my_seat,
                            "Placement ignored by server; switching assumed seat"
                        );
                        continue;
                    }
                }

                let pos = choose_ball_in_hand(&state, &cfg.table);
                info!(match_id = %ticket.match_id, ?pos, "Sending BallPlacement");
                let msg = ClientMessage::BallPlacement {
                    position: pos,
                    token: ticket.handoff_token.clone(),
                };
                let payload = bincode::serialize(&msg)?;
                write.send(Message::Binary(payload.into())).await?;

                last_placement_sent = Some(Instant::now());
                turn_ready_since = None;
            }

            GamePhase::PreShot => {
                if let Some(sent_at) = last_shot_sent {
                    if sent_at.elapsed() < Duration::from_secs(2) {
                        continue;
                    }
                    // If our shot did not move the server to InMotion, our seat guess was flipped.
                    if !seat_confirmed {
                        my_seat = my_seat.opposite();
                        seat_confirmed = true;
                        last_shot_sent = None;
                        info!(
                            match_id = %ticket.match_id,
                            ?my_seat,
                            "Shot ignored by server; switching assumed seat"
                        );
                        continue;
                    }
                }

                // Wait until cue ball drops to the felt after BallPlacement (server spawns at y + 2.0)
                let Some(cue) = state.balls.iter().find(|b| b.is_cue) else {
                    continue;
                };
                // Server spawns BallPlacement at y + 2.0; any y < 0.5 with near-zero velocity is on the felt
                let cue_on_felt = cue.position.y < 0.5
                    && cue.velocity.length_squared() < 0.0025;
                let all_settled = state
                    .balls
                    .iter()
                    .all(|b| b.velocity.length_squared() < 0.0025);

                if !cue_on_felt || !all_settled {
                    turn_ready_since = None;
                    continue;
                }

                let ready_at = *turn_ready_since.get_or_insert_with(Instant::now);
                if ready_at.elapsed() < Duration::from_millis(cfg.shot_delay_ms) {
                    continue;
                }

                if let Some(shot) = compute_shot(&state, &cfg.table, cfg.bot_skill) {
                    info!(
                        match_id = %ticket.match_id,
                        dir = ?shot.direction,
                        power = shot.power,
                        "Taking shot"
                    );
                    let msg = ClientMessage::Shot {
                        power: shot.power,
                        direction: shot.direction,
                        angvel: glam::Vec3::ZERO,
                        token: ticket.handoff_token.clone(),
                    };
                    let payload = bincode::serialize(&msg)?;
                    write.send(Message::Binary(payload.into())).await?;

                    last_shot_sent = Some(Instant::now());
                    last_placement_sent = None;
                    turn_ready_since = None;
                }
            }

            GamePhase::InMotion | GamePhase::PostShot => {
                if last_shot_sent.is_some() {
                    seat_confirmed = true;
                }
                last_shot_sent = None;
                last_placement_sent = None;
                turn_ready_since = None;
            }

            GamePhase::GameEnded => break,
        }
    }

    Ok(())
}
