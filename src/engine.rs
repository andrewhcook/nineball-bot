use crate::protocol::{BallData, GameState, TableDims};
use glam::{Vec2, Vec3};
use rand::Rng;

#[derive(Debug, Clone, Copy)]
pub struct ComputedShot {
    /// Unit vector on the XZ plane (`y == 0.0`)
    pub direction: Vec3,
    /// Speed in m/s calibrated to the client's 2.0..=5.625 shot power range
    pub power: f32,
}

#[derive(Clone, Copy)]
struct Pocket {
    pos: Vec2,
    is_side: bool,
}

pub fn compute_shot(state: &GameState, dims: &TableDims, skill: f32) -> Option<ComputedShot> {
    let cue = state.balls.iter().find(|b| b.is_cue)?;
    let cue_xz = to_xz(cue.position);

    let mut object_balls: Vec<&BallData> = state.balls.iter().filter(|b| !b.is_cue).collect();
    object_balls.sort_by_key(|b| b.number);
    let target = *object_balls.first()?;
    let next_target = object_balls.get(1).copied();
    let nine_ball = object_balls.iter().find(|b| b.number == 9).copied();

    // 1. Opening break detection (all 9 balls intact, cue behind head string, 1-ball near rack apex)
    if object_balls.len() == 9
        && target.number == 1
        && cue_xz.y < -dims.table_width * 0.5
        && target.position.z > dims.table_width * 0.5
    {
        let aim_point = to_xz(target.position) + Vec2::new(dims.ball_radius * 0.12, 0.0);
        let dir = (aim_point - cue_xz).normalize_or_zero();
        return Some(apply_skill_jitter(dir, 5.35, skill));
    }

    let pockets = table_pockets(dims);
    let mut best_score = f32::NEG_INFINITY;
    let mut best: Option<(Vec2, f32)> = None;

    // 2. Direct ghost-ball shots on the lowest ball
    for pocket in &pockets {
        if let Some((dir, power, score)) =
            eval_direct_pot(cue_xz, target, next_target, *pocket, &state.balls, &pockets, dims)
        {
            if score > best_score {
                best_score = score;
                best = Some((dir, power));
            }
        }
    }

    // 3. Legal 9-ball combination (cue -> lowest -> 9-ball -> pocket) for early wins
    if let Some(nine) = nine_ball {
        if target.number != 9 {
            for pocket in &pockets {
                if let Some((dir, power, score)) =
                    eval_nine_combo(cue_xz, target, nine, *pocket, &state.balls, dims)
                {
                    if score > best_score {
                        best_score = score;
                        best = Some((dir, power));
                    }
                }
            }
        }
    }

    // 4. 1-rail bank shot on lowest ball if no strong direct shot is open
    if best_score < 0.35 {
        for pocket in &pockets {
            if let Some((dir, power, score)) =
                eval_one_rail_bank(cue_xz, target, *pocket, &state.balls, dims)
            {
                if score > best_score {
                    best_score = score;
                    best = Some((dir, power));
                }
            }
        }
    }

    if let Some((dir, power)) = best {
        return Some(apply_skill_jitter(dir, power, skill));
    }

    // 5. No pocketable shot: hit lowest ball directly as a safety if unblocked, else 1-rail kick
    let target_xz = to_xz(target.position);
    let direct_blocked = path_blocked(
        cue_xz,
        target_xz,
        dims.cue_radius + dims.ball_radius,
        &state.balls,
        &[0, target.number],
    );

    if !direct_blocked {
        let dist = cue_xz.distance(target_xz);
        let dir = (target_xz - cue_xz).normalize_or_zero();
        let power = (1.6 + 0.55 * dist).clamp(1.8, 3.0);
        return Some(apply_skill_jitter(dir, power, skill));
    }

    if let Some((kick_dir, kick_power)) = eval_one_rail_kick(cue_xz, target, &state.balls, dims) {
        return Some(apply_skill_jitter(kick_dir, kick_power, skill));
    }

    // Final fallback: direct line toward lowest ball
    let dir = (target_xz - cue_xz).normalize_or_zero();
    Some(apply_skill_jitter(dir, 2.8, skill))
}

/// Chooses an optimal XZ placement for `ClientMessage::BallPlacement`.
pub fn choose_ball_in_hand(state: &GameState, dims: &TableDims) -> Vec3 {
    let mut object_balls: Vec<&BallData> = state.balls.iter().filter(|b| !b.is_cue).collect();
    object_balls.sort_by_key(|b| b.number);

    let Some(&target) = object_balls.first() else {
        return Vec3::new(0.0, dims.cue_radius, 0.0);
    };
    let next_target = object_balls.get(1).copied();
    let target_xz = to_xz(target.position);
    let pockets = table_pockets(dims);

    let mut best_score = f32::NEG_INFINITY;
    let mut best_pos: Option<Vec2> = None;

    for pocket in &pockets {
        let obj_to_pocket = pocket.pos - target_xz;
        let pocket_dir = obj_to_pocket.normalize_or_zero();
        if pocket.is_side && pocket_dir.x.abs() < 0.42 {
            continue;
        }
        if path_blocked(
            target_xz,
            pocket.pos,
            dims.ball_radius * 2.0 + 0.002,
            &state.balls,
            &[0, target.number],
        ) {
            continue;
        }

        let ghost = target_xz - pocket_dir * (dims.cue_radius + dims.ball_radius);
        for &dist_mult in &[4.0_f32, 6.5, 9.0] {
            for &angle_offset in &[0.0_f32, 0.16, -0.16] {
                let back_dir = rotate_2d(-pocket_dir, angle_offset);
                let candidate = ghost + back_dir * (dims.cue_radius * dist_mult);
                if !inside_playable_felt(candidate, dims, dims.cue_radius * 1.4) {
                    continue;
                }
                if overlaps_any_ball(
                    candidate,
                    dims.cue_radius + dims.ball_radius + 0.008,
                    &state.balls,
                ) {
                    continue;
                }
                if path_blocked(
                    candidate,
                    ghost,
                    dims.cue_radius + dims.ball_radius + 0.002,
                    &state.balls,
                    &[0, target.number],
                ) {
                    continue;
                }

                let mut score = 2.0 - obj_to_pocket.length() * 0.4 - angle_offset.abs() * 0.8;
                if let Some(next) = next_target {
                    let next_xz = to_xz(next.position);
                    let to_next_dist = candidate.distance(next_xz);
                    score += (1.2 - to_next_dist * 0.3).max(0.0);
                }
                if score > best_score {
                    best_score = score;
                    best_pos = Some(candidate);
                }
            }
        }
    }

    let chosen = best_pos.unwrap_or_else(|| find_open_spot_near(target_xz, &state.balls, dims));
    Vec3::new(chosen.x, dims.cue_radius, chosen.y)
}

fn eval_direct_pot(
    cue_xz: Vec2,
    target: &BallData,
    next_target: Option<&BallData>,
    pocket: Pocket,
    balls: &[BallData],
    pockets: &[Pocket; 6],
    dims: &TableDims,
) -> Option<(Vec2, f32, f32)> {
    let target_xz = to_xz(target.position);
    let obj_to_pocket = pocket.pos - target_xz;
    let dist_obj = obj_to_pocket.length();
    if dist_obj < 1e-4 {
        return None;
    }
    let pocket_dir = obj_to_pocket / dist_obj;

    if pocket.is_side && pocket_dir.x.abs() < 0.36 {
        return None;
    }

    let contact_dist = dims.cue_radius + dims.ball_radius;
    let ghost = target_xz - pocket_dir * contact_dist;
    if !inside_playable_felt(ghost, dims, dims.cue_radius * 0.9) {
        return None;
    }

    let cue_to_ghost = ghost - cue_xz;
    let dist_cue = cue_to_ghost.length();
    if dist_cue < 1e-4 {
        return None;
    }
    let aim_dir = cue_to_ghost / dist_cue;

    let cos_cut = aim_dir.dot(pocket_dir);
    if cos_cut < 0.34 {
        return None;
    }

    if path_blocked(cue_xz, ghost, contact_dist + 0.002, balls, &[0, target.number])
        || path_blocked(
            target_xz,
            pocket.pos,
            dims.ball_radius * 2.0 + 0.002,
            balls,
            &[0, target.number],
        )
    {
        return None;
    }

    let v_obj_needed = (0.85 + 0.60 * dist_obj).clamp(1.0, 3.2);
    let v_cue_at_impact = v_obj_needed / cos_cut.max(0.34);
    let power = (v_cue_at_impact + 0.35 * dist_cue).clamp(2.0, 5.4);

    let tangent = (aim_dir - cos_cut * pocket_dir).normalize_or_zero();
    let scratch_penalty = if tangent_scratches(ghost, tangent, pockets, balls, target.number, dims) {
        -2.2
    } else {
        0.0
    };

    let mut shape_bonus = 0.0;
    if let Some(next) = next_target {
        let sin_cut = (1.0 - cos_cut * cos_cut).max(0.0).sqrt();
        let roll_dist = (power * sin_cut * 0.25).clamp(0.05, 0.65);
        let est_cue_stop = clamp_to_felt(ghost + tangent * roll_dist, dims);
        let next_xz = to_xz(next.position);
        let clean_next = !path_blocked(
            est_cue_stop,
            next_xz,
            contact_dist,
            balls,
            &[0, target.number, next.number],
        );
        if clean_next {
            shape_bonus = 0.35 - (est_cue_stop.distance(next_xz) * 0.12).min(0.25);
        }
    }

    let total_dist = dist_cue + dist_obj;
    let diag = (dims.table_width * 2.0).hypot(dims.table_length * 2.0);
    let score = cos_cut * 2.1 - (total_dist / diag) * 1.15 + scratch_penalty + shape_bonus;

    Some((aim_dir, power, score))
}

fn eval_nine_combo(
    cue_xz: Vec2,
    lowest: &BallData,
    nine: &BallData,
    pocket: Pocket,
    balls: &[BallData],
    dims: &TableDims,
) -> Option<(Vec2, f32, f32)> {
    let nine_xz = to_xz(nine.position);
    let lowest_xz = to_xz(lowest.position);

    let nine_to_pocket = pocket.pos - nine_xz;
    let dist_nine = nine_to_pocket.length();
    let pocket_dir = nine_to_pocket.normalize_or_zero();
    if pocket.is_side && pocket_dir.x.abs() < 0.42 {
        return None;
    }

    let ghost_on_nine = nine_xz - pocket_dir * (dims.ball_radius * 2.0);
    let lowest_to_ghost9 = ghost_on_nine - lowest_xz;
    let dist_mid = lowest_to_ghost9.length();
    let mid_dir = lowest_to_ghost9.normalize_or_zero();
    let cos_second = mid_dir.dot(pocket_dir);
    if cos_second < 0.62 {
        return None;
    }

    let contact_dist = dims.cue_radius + dims.ball_radius;
    let ghost_on_lowest = lowest_xz - mid_dir * contact_dist;
    if !inside_playable_felt(ghost_on_lowest, dims, dims.cue_radius) {
        return None;
    }

    let cue_to_ghost = ghost_on_lowest - cue_xz;
    let dist_cue = cue_to_ghost.length();
    let aim_dir = cue_to_ghost.normalize_or_zero();
    let cos_first = aim_dir.dot(mid_dir);
    if cos_first < 0.60 {
        return None;
    }

    let ignore = [0, lowest.number, 9];
    if path_blocked(cue_xz, ghost_on_lowest, contact_dist + 0.002, balls, &ignore)
        || path_blocked(
            lowest_xz,
            ghost_on_nine,
            dims.ball_radius * 2.0 + 0.002,
            balls,
            &ignore,
        )
        || path_blocked(
            nine_xz,
            pocket.pos,
            dims.ball_radius * 2.0 + 0.002,
            balls,
            &ignore,
        )
    {
        return None;
    }

    let total_dist = dist_cue + dist_mid + dist_nine;
    let power = ((1.2 + 0.55 * total_dist) / (cos_first * cos_second)).clamp(2.8, 5.5);
    let score = (cos_first * cos_second) * 2.4 - total_dist * 0.35 + 0.45;
    Some((aim_dir, power, score))
}

fn eval_one_rail_bank(
    cue_xz: Vec2,
    target: &BallData,
    pocket: Pocket,
    balls: &[BallData],
    dims: &TableDims,
) -> Option<(Vec2, f32, f32)> {
    let target_xz = to_xz(target.position);
    let inner_x = dims.table_width - dims.wall_half_thickness - dims.ball_radius;
    let inner_z = dims.table_length - dims.wall_half_thickness - dims.ball_radius;

    let mirror_x = if pocket.pos.x > 0.0 { -inner_x } else { inner_x };
    let mirrored_pocket = Vec2::new(2.0 * mirror_x - pocket.pos.x, pocket.pos.y);

    let bank_vec = mirrored_pocket - target_xz;
    let bank_dir = bank_vec.normalize_or_zero();
    if bank_dir.x.abs() < 0.25 {
        return None;
    }

    let t = (mirror_x - target_xz.x) / bank_dir.x;
    if t <= 0.05 {
        return None;
    }
    let rail_hit = target_xz + bank_dir * t;
    if rail_hit.y.abs() > inner_z - 0.12 {
        return None;
    }

    let contact_dist = dims.cue_radius + dims.ball_radius;
    let ghost = target_xz - bank_dir * contact_dist;
    if !inside_playable_felt(ghost, dims, dims.cue_radius) {
        return None;
    }

    let cue_to_ghost = ghost - cue_xz;
    let aim_dir = cue_to_ghost.normalize_or_zero();
    let cos_cut = aim_dir.dot(bank_dir);
    if cos_cut < 0.55 {
        return None;
    }

    let ignore = [0, target.number];
    if path_blocked(cue_xz, ghost, contact_dist + 0.002, balls, &ignore)
        || path_blocked(
            target_xz,
            rail_hit,
            dims.ball_radius * 2.0 + 0.002,
            balls,
            &ignore,
        )
        || path_blocked(
            rail_hit,
            pocket.pos,
            dims.ball_radius * 2.0 + 0.002,
            balls,
            &ignore,
        )
    {
        return None;
    }

    let total_dist =
        cue_to_ghost.length() + target_xz.distance(rail_hit) + rail_hit.distance(pocket.pos);
    let power = ((1.2 + 0.65 * total_dist) / cos_cut).clamp(2.8, 5.4);
    let score = cos_cut * 1.1 - total_dist * 0.25;
    Some((aim_dir, power, score))
}

fn eval_one_rail_kick(
    cue_xz: Vec2,
    target: &BallData,
    balls: &[BallData],
    dims: &TableDims,
) -> Option<(Vec2, f32)> {
    let target_xz = to_xz(target.position);
    let inner_x = dims.table_width - dims.wall_half_thickness - dims.cue_radius;
    let inner_z = dims.table_length - dims.wall_half_thickness - dims.cue_radius;
    let clearance = dims.cue_radius + dims.ball_radius + 0.002;
    let ignore = [0, target.number];

    let mirrors = [
        (Vec2::new(2.0 * inner_x - target_xz.x, target_xz.y), true, inner_x),
        (Vec2::new(-2.0 * inner_x - target_xz.x, target_xz.y), true, -inner_x),
        (Vec2::new(target_xz.x, 2.0 * inner_z - target_xz.y), false, inner_z),
        (Vec2::new(target_xz.x, -2.0 * inner_z - target_xz.y), false, -inner_z),
    ];

    let mut best_dist = f32::MAX;
    let mut best_kick = None;

    for (mirror, is_x_rail, rail_coord) in mirrors {
        let dir = (mirror - cue_xz).normalize_or_zero();
        let t = if is_x_rail {
            if dir.x.abs() < 0.15 {
                continue;
            }
            (rail_coord - cue_xz.x) / dir.x
        } else {
            if dir.y.abs() < 0.15 {
                continue;
            }
            (rail_coord - cue_xz.y) / dir.y
        };
        if t <= 0.05 {
            continue;
        }
        let bounce = cue_xz + dir * t;
        if is_x_rail && (bounce.y.abs() < 0.10 || bounce.y.abs() > inner_z - 0.10) {
            continue;
        }
        if !is_x_rail && bounce.x.abs() > inner_x - 0.10 {
            continue;
        }

        if path_blocked(cue_xz, bounce, clearance, balls, &ignore)
            || path_blocked(bounce, target_xz, clearance, balls, &ignore)
        {
            continue;
        }

        let total = cue_xz.distance(bounce) + bounce.distance(target_xz);
        if total < best_dist {
            best_dist = total;
            let power = (1.8 + 0.65 * total).clamp(2.4, 4.6);
            best_kick = Some((dir, power));
        }
    }

    best_kick
}

fn tangent_scratches(
    ghost: Vec2,
    tangent: Vec2,
    pockets: &[Pocket; 6],
    balls: &[BallData],
    target_num: u32,
    dims: &TableDims,
) -> bool {
    if tangent.length_squared() < 0.5 {
        return false;
    }
    for pocket in pockets {
        let to_p = pocket.pos - ghost;
        let along = to_p.dot(tangent);
        if along <= 0.05 {
            continue;
        }
        let perp = (to_p - tangent * along).length();
        if perp < dims.cue_radius * 2.3
            && !path_blocked(
                ghost,
                pocket.pos,
                dims.cue_radius + dims.ball_radius,
                balls,
                &[0, target_num],
            )
        {
            return true;
        }
    }
    false
}

fn table_pockets(dims: &TableDims) -> [Pocket; 6] {
    let cx = dims.table_width - 0.015;
    let cz = dims.table_length - 0.015;
    let sx = dims.table_width + 0.01;
    [
        Pocket {
            pos: Vec2::new(-cx, -cz),
            is_side: false,
        },
        Pocket {
            pos: Vec2::new(cx, -cz),
            is_side: false,
        },
        Pocket {
            pos: Vec2::new(-cx, cz),
            is_side: false,
        },
        Pocket {
            pos: Vec2::new(cx, cz),
            is_side: false,
        },
        Pocket {
            pos: Vec2::new(-sx, 0.0),
            is_side: true,
        },
        Pocket {
            pos: Vec2::new(sx, 0.0),
            is_side: true,
        },
    ]
}

fn inside_playable_felt(p: Vec2, dims: &TableDims, margin: f32) -> bool {
    let max_x = dims.table_width - dims.wall_half_thickness - margin;
    let max_z = dims.table_length - dims.wall_half_thickness - margin;
    p.x.abs() < max_x && p.y.abs() < max_z
}

fn clamp_to_felt(p: Vec2, dims: &TableDims) -> Vec2 {
    let max_x = dims.table_width - dims.wall_half_thickness - dims.cue_radius;
    let max_z = dims.table_length - dims.wall_half_thickness - dims.cue_radius;
    Vec2::new(p.x.clamp(-max_x, max_x), p.y.clamp(-max_z, max_z))
}

fn overlaps_any_ball(p: Vec2, min_dist: f32, balls: &[BallData]) -> bool {
    balls
        .iter()
        .filter(|b| !b.is_cue)
        .any(|b| to_xz(b.position).distance(p) < min_dist)
}

fn find_open_spot_near(target: Vec2, balls: &[BallData], dims: &TableDims) -> Vec2 {
    let min_dist = dims.cue_radius + dims.ball_radius + 0.01;
    for radius in [0.15_f32, 0.25, 0.40, 0.60] {
        for step in 0..16 {
            let theta = (step as f32) * std::f32::consts::TAU / 16.0;
            let cand = target + Vec2::new(theta.cos(), theta.sin()) * radius;
            if inside_playable_felt(cand, dims, dims.cue_radius * 1.5)
                && !overlaps_any_ball(cand, min_dist, balls)
            {
                return cand;
            }
        }
    }
    Vec2::new(0.0, -dims.table_width * 0.5)
}

fn path_blocked(a: Vec2, b: Vec2, clearance: f32, balls: &[BallData], ignore: &[u32]) -> bool {
    let ab = b - a;
    let len_sq = ab.length_squared();
    if len_sq < 1e-8 {
        return false;
    }
    for ball in balls {
        if ball.is_cue || ignore.contains(&ball.number) {
            continue;
        }
        let p = to_xz(ball.position);
        let t = ((p - a).dot(ab) / len_sq).clamp(0.0, 1.0);
        let closest = a + ab * t;
        if p.distance(closest) < clearance {
            return true;
        }
    }
    false
}

fn apply_skill_jitter(dir_xz: Vec2, power: f32, skill: f32) -> ComputedShot {
    let max_rad = (1.0 - skill) * 0.025;
    let jittered = if max_rad > 1e-5 {
        let angle = rand::thread_rng().gen_range(-max_rad..max_rad);
        rotate_2d(dir_xz, angle).normalize_or_zero()
    } else {
        dir_xz.normalize_or_zero()
    };

    ComputedShot {
        direction: Vec3::new(jittered.x, 0.0, jittered.y),
        power,
    }
}

fn rotate_2d(v: Vec2, rad: f32) -> Vec2 {
    let (s, c) = rad.sin_cos();
    Vec2::new(v.x * c - v.y * s, v.x * s + v.y * c)
}

fn to_xz(v: Vec3) -> Vec2 {
    Vec2::new(v.x, v.z)
}
