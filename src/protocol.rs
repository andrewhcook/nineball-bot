use glam::{Quat, Vec3};
use serde::{Deserialize, Serialize};

/// Mirror of `nine_ball_game::WhoseMove`.
/// IMPORTANT: `bincode` encodes enums by variant index; verify order against `nine_ball_game/src/lib.rs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum WhoseMove {
    Player1,
    Player2,
}

impl WhoseMove {
    pub fn opposite(self) -> Self {
        match self {
            WhoseMove::Player1 => WhoseMove::Player2,
            WhoseMove::Player2 => WhoseMove::Player1,
        }
    }
}

/// Mirror of `nine_ball_game::GamePhase`.
/// IMPORTANT: verify variant order against `nine_ball_game/src/lib.rs`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum GamePhase {
    PreShot,
    InMotion,
    PostShot,
    BallInHand,
    GameEnded,
}

/// Mirror of `nine_ball_game::BallData`.
/// IMPORTANT: verify field order against `nine_ball_game/src/lib.rs`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BallData {
    pub number: u32,
    pub position: Vec3,
    pub velocity: Vec3,
    pub rotation: Quat,
    pub is_cue: bool,
}

/// Mirror of `nine_ball_game::GameState`.
/// IMPORTANT: verify field order against `nine_ball_game/src/lib.rs`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GameState {
    pub whose_move: WhoseMove,
    pub phase: GamePhase,
    pub should_show_shot_controls: bool,
    pub balls: Vec<BallData>,
}

/// Mirror of `nine_ball_game::ClientMessage`.
/// IMPORTANT: verify variant order against `nine_ball_game/src/lib.rs`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ClientMessage {
    Shot {
        power: f32,
        direction: Vec3,
        angvel: Vec3,
        token: String,
    },
    BallPlacement {
        position: Vec3,
        token: String,
    },
}

/// Handoff ticket returned by Loco once a game server has been allocated for a match.
#[derive(Debug, Clone, Deserialize)]
pub struct MatchTicket {
    #[serde(alias = "id")]
    pub match_id: String,
    #[serde(alias = "ws_url", alias = "server_url", alias = "url")]
    pub gateway_url: String,
    #[serde(alias = "token", alias = "game_token")]
    pub handoff_token: String,
    /// Optional seat hint ("player1" / "player2"). If omitted, the bot infers and auto-corrects.
    #[serde(default, alias = "role", alias = "player_role")]
    pub seat: Option<SeatLabel>,
}

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SeatLabel {
    #[serde(alias = "p1", alias = "Player1", alias = "1")]
    Player1,
    #[serde(alias = "p2", alias = "Player2", alias = "2")]
    Player2,
}

impl From<SeatLabel> for WhoseMove {
    fn from(s: SeatLabel) -> Self {
        match s {
            SeatLabel::Player1 => WhoseMove::Player1,
            SeatLabel::Player2 => WhoseMove::Player2,
        }
    }
}

/// Table geometry constants matching `nine_ball_game/src/lib.rs` and `server/src/main.rs`.
#[derive(Debug, Clone, Copy)]
pub struct TableDims {
    pub table_width: f32,
    pub table_length: f32,
    pub ball_radius: f32,
    pub cue_radius: f32,
    pub wall_half_thickness: f32,
}
