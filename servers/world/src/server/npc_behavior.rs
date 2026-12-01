use std::{
    collections::{HashMap, VecDeque},
    f32::consts::{FRAC_PI_4, PI, TAU},
    sync::Arc,
    time::Duration,
};

use glam::Vec3;
use kawari::{
    common::{
        ENEMY_AUTO_ATTACK_RATE, JumpState, MINIMUM_PATHFINDING_DISTANCE, MoveAnimationState,
        MoveAnimationType, ObjectId, ObjectTypeId, ObjectTypeKind, Position,
        STRIKING_DUMMY_NAME_ID, TimepointData,
    },
    ipc::zone::{
        ActionRequest, ActionType, ActorControlCategory, CharacterDataFlag, ServerZoneIpcData,
        ServerZoneIpcSegment, SpawnNpc,
    },
};
use parking_lot::Mutex;

use crate::{
    ClientId, FromServer, GameData,
    lua::KawariLua,
    server::{
        action::execute_enemy_action,
        actor::{NetworkedActor, NpcState},
        instance::{Instance, QueuedTaskData},
        network::{DestinationNetwork, NetworkState},
        set_shared_group_timeline_state,
    },
};

/// How far a hating NPC can be dragged from where it spawned before it gives up, returns
/// home, and resets. Kept larger than the aggro sensing range so a reset NPC doesn't instantly
/// re-aggro the same target.
const ENEMY_LEASH_RANGE: f32 = 30.0;

/// How far a pet may drift from its owner before it repositions. Used for the no-navmesh follow,
/// where there's no pathfinding to walk it back smoothly, so it snaps closer instead.
const PET_FOLLOW_DISTANCE: f32 = 4.0;
/// Where the pet comes to rest relative to its owner when it repositions.
const PET_FOLLOW_STOP: f32 = 2.0;
const ENEMY_CHASE_STEP: f32 = 2.0;
const ENEMY_TURN_STEP: f32 = FRAC_PI_4;
const AUTO_ATTACK_FACING_TOLERANCE: f32 = PI / 36.0;
const ENEMY_AUTO_ATTACK_INTERVAL: i64 = (ENEMY_AUTO_ATTACK_RATE + 1) * 2;
// 低于一个位置包的量化步长，容纳导航网格投影和浮点舍入误差。
const CHASE_EPSILON: f32 = 0.001;

pub(super) fn acquire_target(
    state: &mut NpcState, current: &mut Option<ObjectId>, spawn: &mut SpawnNpc, target: ObjectId,
) {
    *state = NpcState::Hate;
    *current = Some(target);
    spawn.common.target_id.object_id = target;
    spawn.common.combat_tagger_id.object_id = target;
    spawn.common.combat_tag_type = 1;
    spawn.character_data_flags.insert(CharacterDataFlag::IN_COMBAT);
}

pub(super) fn broadcast_aggro(network: &mut NetworkState, instance: &Instance, npc: ObjectId, target: ObjectId) {
    let target_id = ObjectTypeId { object_id: target, object_type: ObjectTypeKind::None };
    network.send_in_range_instance(npc, instance,
        FromServer::ActorControlTarget(npc, target_id, ActorControlCategory::SetTarget {}),
        DestinationNetwork::ZoneClients);
    network.send_ac_in_range_instance(instance, npc, ActorControlCategory::SetBattle { battle: true });
    let ipc = ServerZoneIpcSegment::new(ServerZoneIpcData::FirstAttack {
        unk1: 1, unk2: 0, combat_tagger: target, unk3: 0,
    });
    network.send_in_range_inclusive_instance(npc, instance,
        FromServer::PacketSegment(ipc, npc), DestinationNetwork::ZoneClients);
}

fn chase_step(start: Vec3, path: &[Vec3], mut distance: f32) -> Vec3 {
    let mut position = start;
    // Detour returns the projected starting point first.
    for &waypoint in path.iter().skip(1) {
        let offset = waypoint - position;
        let length = offset.length();
        if length > distance {
            return position + offset * (distance / length);
        }
        position = waypoint;
        distance -= length;
    }
    position
}

fn face(from: Vec3, to: Vec3) -> f32 {
    let rotation = (to.x - from.x).atan2(to.z - from.z);
    if rotation >= PI { -PI } else { rotation }
}

fn chase_rotation(origin: Vec3, next: Vec3, target: Vec3, current: f32) -> f32 {
    for point in [next, target] {
        if (point.x - origin.x).hypot(point.z - origin.z) > CHASE_EPSILON {
            return face(origin, point);
        }
    }
    current
}

fn facing_delta(current: f32, desired: f32) -> f32 {
    (desired - current + PI).rem_euclid(TAU) - PI
}

fn turn_towards(current: f32, desired: f32) -> f32 {
    let delta = facing_delta(current, desired);
    if delta.abs() <= ENEMY_TURN_STEP {
        desired
    } else {
        facing_delta(0.0, current + ENEMY_TURN_STEP.copysign(delta))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn enemy_chase_uses_new_direction_and_walks_around_waypoints() {
        let start = Vec3::ZERO;
        let first = chase_step(start, &[start, Vec3::X * 9.0], ENEMY_CHASE_STEP);
        assert_eq!(first, Vec3::X * 2.0);
        let corner = first + Vec3::Z;
        let moved = chase_step(first, &[first, corner, corner - Vec3::X * 8.0], ENEMY_CHASE_STEP);
        assert_eq!(moved, Vec3::X + Vec3::Z);
        assert_eq!(chase_step(moved, &[moved], ENEMY_CHASE_STEP), moved);
    }

    #[test]
    fn enemy_chase_keeps_target_facing_at_the_m8s_melee_boundary() {
        // 来自 x6r8 导航网格：最后一步只改变高度，目标位于负 Z 方向。
        let origin = Vec3::new(100., 0.08334345, 94.999504);
        let next = Vec3::new(origin.x, 0.08334346, origin.z);
        let target = Vec3::new(100., 0., 88.);
        assert!(origin.distance(target) > 7. && origin.distance(target) <= 7. + CHASE_EPSILON);
        assert_eq!(chase_rotation(origin, next, target, 0.), -PI);
        assert_eq!(chase_rotation(origin, next, next, 1.25), 1.25);
        assert_eq!(chase_rotation(origin, origin + Vec3::X, target, 0.), PI / 2.);
    }

    #[test]
    fn enemy_turn_takes_the_shorter_direction_across_pi() {
        let current = 170_f32.to_radians();
        let desired = -120_f32.to_radians();
        let partial = turn_towards(current, desired);
        assert!((partial.to_degrees() + 145.).abs() < 0.001);
        assert_eq!(turn_towards(partial, desired), desired);
    }
}

/// Updates NPCs in this instance.
pub fn npc_behavior(
    network: Arc<Mutex<NetworkState>>,
    lua: Arc<Mutex<KawariLua>>,
    gamedata: Arc<Mutex<GameData>>,
    instance: &mut Instance,
) {
    if instance.enemy_ai_disabled {
        return;
    }

    let is_striking_dummy = |spawn: &SpawnNpc| spawn.common.name_id == STRIKING_DUMMY_NAME_ID;

    // Director-registered bosses don't leash by distance — a boss in a sealed arena should stay
    // engaged until all its haters are gone (a wipe), matching retail. Collected here before the
    // mutable actor passes borrow the instance.
    let boss_ids: Vec<ObjectId> = instance
        .director
        .as_ref()
        .map(|d| d.boss_actor_ids())
        .unwrap_or_default();

    // Only pathfind if there's navmesh data available.
    if instance.navmesh.is_available() {
        let mut actor_moves = Vec::new();
        let enemies = instance.find_possible_enemies();

        let target_actor_pos: HashMap<_, _> = enemies
            .iter()
            .map(|&(id, position, _)| (id, position.0))
            .collect();

        // const pass
        for (id, actor) in &instance.actors {
            if actor.is_movement_locked(){continue;}
            if let NetworkedActor::Npc {
                navmesh_path: current_path,
                navmesh_path_lerp: current_path_lerp,
                navmesh_target: current_target,
                spawn,
                last_position,
                state,
                ai_paused: false,
                ..
            } = actor
                && current_target.is_some()
                && spawn.common.owner_id.is_valid()
                && *state != NpcState::Dead
                && spawn.common.health_points > 0
                && !is_striking_dummy(spawn)
            {
                let current_target = current_target.unwrap();

                let target_pos;
                if let Some(target_actor) = instance.find_actor(current_target) {
                    target_pos = target_actor.get_common_spawn().position.0;
                } else {
                    // If we can't find the target actor for some reason (despawn, disconnect, left zone), fall back on a sane-ish destination
                    target_pos = last_position.unwrap_or(spawn.common.position.0);
                }

                let distance = Vec3::distance(spawn.common.position.0, target_pos);

                let position;
                let rotation;
                // If we are in distance, rotate towards target
                if distance <= MINIMUM_PATHFINDING_DISTANCE {
                    position = Some(spawn.common.position);
                    // A Follow pet's navmesh_target is its owner, so this branch would normally
                    // re-face the pet at the owner every tick. When the pet holds a live enemy
                    // combat target — a demi-summon (Bahamut/Phoenix) mid auto-attack sets
                    // `target_id` to the enemy without leaving Follow — re-facing the owner would
                    // overwrite the attack facing and snap the pet back the next tick. Hold the
                    // current rotation in that case so the attack facing sticks; the paired
                    // dirty-check below then suppresses the redundant broadcast.
                    // NOTE: `enemies` (find_possible_enemies) is all LIVING actors, not only
                    // hostiles — hostility is guaranteed upstream (only demi/primal set a pet's
                    // target_id, gated by live_attackable_npc). Hence "live target", not "enemy".
                    let combat_target = spawn.common.target_id.object_id;
                    let holds_live_target = *state == NpcState::Follow
                        && combat_target.is_valid()
                        && combat_target != current_target
                        && enemies.iter().any(|(eid, _, _)| *eid == combat_target);
                    if holds_live_target {
                        rotation = Some(spawn.common.rotation);
                    } else {
                        rotation = Some(face(spawn.common.position.0, target_pos));
                    }
                } else if !current_path.is_empty() {
                    // otherwise, Follow current path
                    let next_position = current_path[0];

                    let current_position = last_position.unwrap_or(spawn.common.position.0);

                    position = Some(Position(Vec3::lerp(
                        current_position,
                        next_position,
                        *current_path_lerp,
                    )));
                    rotation = Some(face(current_position, next_position));
                } else {
                    position = None;
                    rotation = None;
                }

                if let Some(position) = position
                    && let Some(rotation) = rotation
                {
                    // Dirty-check: an at-rest pet inside MINIMUM_PATHFINDING_DISTANCE takes the
                    // "face target" branch above, which keeps `position` at the current spawn
                    // position and only recomputes `rotation`. Once the owner stands still the
                    // recomputed rotation also stops changing, so this would push an identical
                    // ActorMove every 300 ms tick — redundant packet spam that never moves the pet.
                    // Skip the push when neither position nor rotation actually changed. Genuine
                    // movement (the owner walks away → the path branch produces a new position) and
                    // genuine re-facing (a combat target moves) still differ and broadcast normally.
                    let unchanged =
                        position == spawn.common.position && rotation == spawn.common.rotation;
                    if !unchanged {
                        actor_moves.push(FromServer::ActorMove(
                            *id,
                            position,
                            rotation,
                            MoveAnimationType::empty(),
                            MoveAnimationState::empty(),
                            JumpState::empty(),
                        ));
                    }
                }
            }
        }

        let mut newly_acquired_targets = Vec::new();
        let mut new_action_requests = Vec::new();
        let mut new_timeline_states = Vec::new();
        // 脱仇的普通 NPC 回出生点，副本首领的 HP 和位置由副本生命周期负责。
        let mut disengaged: Vec<(ObjectId, Option<Position>)> = Vec::new();

        // mut pass
        for (id, actor) in &mut instance.actors {
            if actor.is_action_locked(){continue;}
            let movement_locked = actor.is_movement_locked();
            if let NetworkedActor::Npc {
                state,
                navmesh_path: current_path,
                navmesh_path_lerp: current_path_lerp,
                navmesh_target: current_target,
                hate_list,
                spawn,
                last_position,
                spawn_position,
                timeline_position,
                timeline,
                currently_invulnerable,
                ai_paused,
                auto_attack_enabled,
                next_auto_attack_tick,
                auto_attack_damage,
                auto_attack_range,
                engage_range,
                cast_locked,
                ..
            } = actor
                && *state != NpcState::Dead
                && spawn.common.health_points > 0
            {
                // 暂停默认行为时保留仇恨，恢复后重新选目标。
                if *ai_paused || engage_range.is_some() {
                    continue;
                }
                // Leash: if a hating NPC has been dragged too far from where it spawned, it
                // gives up combat, teleports home, and fully heals. Bosses are exempt — they stay
                // engaged until a wipe.
                if *state == NpcState::Hate
                    && !boss_ids.contains(id)
                    && Vec3::distance(spawn.common.position.0, *spawn_position) > ENEMY_LEASH_RANGE
                {
                    hate_list.clear();
                    *current_target = None;
                    *state = NpcState::natural_state_of(spawn);
                    current_path.clear();
                    *current_path_lerp = 0.0;
                    *last_position = None;
                    spawn.common.position = Position(*spawn_position);
                    spawn.common.health_points = spawn.common.max_health_points;
                    spawn.common.target_id = ObjectTypeId::default();
                    spawn.common.combat_tagger_id = ObjectTypeId::default();
                    spawn.common.combat_tag_type = 0;
                    spawn
                        .character_data_flags
                        .remove(CharacterDataFlag::IN_COMBAT);
                    disengaged.push((*id, Some(Position(*spawn_position))));
                    continue;
                }

                if is_striking_dummy(spawn) {
                    current_path.clear();
                    *current_path_lerp = 0.0;
                }

                // NOTE: this is *intentional* as I believe in retail the timing of actions are dependent on when the actor spawned
                // This doesn't have an effect if you re-aggro them or whatever.
                *timeline_position += 1; // NOTE: change if the length of a server tick changes

                // Locked in a cast bar: freeze MOVEMENT only — clear the path so the boss stops where
                // it stands and doesn't chase. Targeting + auto-attack below keep running on the
                // (still-advancing) timeline, so it doesn't walk up during a cast yet its action
                // cadence stays intact — no post-cast pause ("顿") and no drift ("延迟结算").
                if *cast_locked {
                    current_path.clear();
                    *current_path_lerp = 0.0;
                }

                // switch to the next node if we passed this one
                if *current_path_lerp >= 1.0 {
                    *current_path_lerp = 0.0;
                    if !current_path.is_empty() {
                        *last_position = Some(current_path[0]);
                        current_path.pop_front();
                    }
                }

                let highest_hater = hate_list
                    .iter()
                    .filter(|(actor_id, hate)| {
                        **hate > 0 && enemies.iter().any(|(id, _, _)| id == *actor_id)
                    })
                    .min_by_key(|(id, hate)| super::enmity::rank(**id, **hate, *current_target))
                    .map(|(actor_id, _)| *actor_id);

                if highest_hater != *current_target {
                    if let Some(actor_id) = highest_hater {
                        acquire_target(state, current_target, spawn, actor_id);
                        newly_acquired_targets.push(*id);
                    }
                }

                if current_target.is_none() {
                    // Wander *and* Stay both sense nearby enemies (Stay = fixed-position bosses that
                    // don't roam but still aggro on approach, e.g. trial bosses). The difference is
                    // movement, not aggro range.
                    if matches!(*state, NpcState::Wander | NpcState::Stay)
                        && !is_striking_dummy(spawn)
                        && spawn
                            .character_data_flags
                            .contains(CharacterDataFlag::HOSTILE)
                    {
                        let mut game_data = gamedata.lock();
                        let possible_enemies =
                            game_data.get_battalion_enemies(spawn.common.battalion as u32);

                        // find a player if in range
                        for (target_id, position, battalion) in &enemies {
                            if !possible_enemies[*battalion as usize] {
                                continue;
                            }

                            // TODO: hardcoded sensing range
                            if Vec3::distance(position.0, spawn.common.position.0) < 15.0 {
                                hate_list.entry(*target_id).or_insert(1);
                                acquire_target(state, current_target, spawn, *target_id);
                                newly_acquired_targets.push(*id);
                            }
                        }
                    } else if *state == NpcState::Follow {
                        // Current target always follows its owner
                        *current_target = Some(spawn.common.owner_id);
                    }
                } else if spawn.common.owner_id.is_valid() && !current_path.is_empty() {
                    let next_position = current_path[0];
                    let current_position = last_position.unwrap_or(spawn.common.position.0);
                    let distance = Vec3::distance(current_position, next_position);

                    *current_path_lerp =
                        f32::clamp(*current_path_lerp + (2.0 / distance), 0.0, 1.0);
                }

                let mut reset_target = false;
                let mut can_take_action = false;
                let mut can_auto_attack = false;
                let mut facing_target = false;
                let attack_range = auto_attack_range.unwrap_or(MINIMUM_PATHFINDING_DISTANCE);
                if let Some(current_target) = current_target {
                    // Check if the enemy is still valid
                    reset_target = !enemies.iter().any(|(id, _, _)| *id == *current_target)
                        || (*state == NpcState::Hate && !hate_list.contains_key(current_target));

                    if !reset_target && let Some(&target_pos) = target_actor_pos.get(current_target) {
                        let distance = Vec3::distance(spawn.common.position.0, target_pos);
                        let tolerance = if spawn.common.owner_id.is_valid() { 0.0 } else { CHASE_EPSILON };
                        can_take_action = distance <= MINIMUM_PATHFINDING_DISTANCE + tolerance;
                        let origin = spawn.common.position.0;
                        let previous_rotation = spawn.common.rotation;

                        if !*cast_locked && !movement_locked && !is_striking_dummy(spawn) {
                            if spawn.common.owner_id.is_valid() {
                                if current_path.is_empty() && !can_take_action {
                                    let path = instance.navmesh.calculate_path(origin, target_pos);
                                    reset_target = path.is_empty();
                                    *current_path = VecDeque::from_iter(path.into_iter().skip(1));
                                    *last_position = Some(origin);
                                    *current_path_lerp = 0.0;
                                }
                            } else {
                                let chase_range = if *auto_attack_enabled {
                                    attack_range
                                } else {
                                    MINIMUM_PATHFINDING_DISTANCE
                                };
                                let position = if distance <= chase_range + tolerance {
                                    origin
                                } else {
                                    let path = instance.navmesh.calculate_path(origin, target_pos);
                                    let step = ENEMY_CHASE_STEP.min(distance - chase_range);
                                    chase_step(origin, &path, step)
                                };
                                let desired = chase_rotation(origin, position, target_pos, previous_rotation);
                                let rotation = turn_towards(previous_rotation, desired);
                                if position != origin || rotation != previous_rotation {
                                    spawn.common.position = Position(position);
                                    spawn.common.rotation = rotation;
                                    actor_moves.push(FromServer::ActorMove(
                                        *id, Position(position), rotation,
                                        MoveAnimationType::empty(), MoveAnimationState::empty(), JumpState::empty(),
                                    ));
                                }
                            }
                        }

                        can_auto_attack = current_target.is_valid()
                            && spawn.common.target_id.object_id == *current_target
                            && spawn.common.position.0.distance(target_pos) <= attack_range + tolerance;
                        if can_auto_attack && !spawn.common.owner_id.is_valid() {
                            let position = spawn.common.position.0;
                            let rotation = spawn.common.rotation;
                            let desired = chase_rotation(position, position, target_pos, rotation);
                            // 转身前也要对准，避免同一 Tick 的平 A 动作打断最后一步转向。
                            facing_target = [previous_rotation, rotation].into_iter().all(|facing| {
                                facing_delta(facing, desired).abs() <= AUTO_ATTACK_FACING_TOLERANCE
                            });
                        }
                    }
                }

                // Only update the timeline on exact second marks
                if (*timeline_position % 2) == 0 && !is_striking_dummy(spawn) {
                    // TODO: something worth thinking about is whether to simplify timeline_always_play, and have it always play anyway but skip Action points?

                    // NOTE: the "+ 0.5" is a hack to ensure the last timepoint is always counted
                    let timeline_position_seconds = *timeline_position / 2;
                    let real_timeline_position =
                        timeline_position_seconds as f32 % (timeline.duration() as f32 + 0.5);
                    for timepoint in timeline.points_at(real_timeline_position as i32) {
                        match &timepoint.data {
                            TimepointData::Action { action_id, .. } => {
                                if spawn.common.target_id.object_id.is_valid() && can_take_action {
                                    let cast_time;
                                    {
                                        let mut game_data = gamedata.lock();
                                        cast_time = game_data.get_casttime(*action_id).unwrap(); // TODO: take into account the haste stat like the client does
                                    }
                                    let cast_time_seconds = (cast_time as f32 * 100.0) / 1000.0; // TODO: just change how the Duration is interpreted instead of this nonsense
                                    let request = ActionRequest {
                                        action_id: *action_id,
                                        action_type: ActionType::Action,
                                        rotation1: spawn.common.rotation,
                                        target: spawn.common.target_id,
                                        ..Default::default()
                                    };
                                    new_action_requests.push((*id, request, cast_time_seconds, None));
                                }
                            }
                            TimepointData::TimelineState { states } => {
                                // Find the event object bound to our gimmick.
                                let gimmick_id = spawn.gimmick_id;
                                new_timeline_states.push((gimmick_id, states.clone()));
                            }
                            TimepointData::Invulnerability { invulnerable } => {
                                *currently_invulnerable = *invulnerable;
                            }
                        }
                    }
                }

                // 玩家宠物由各职业自己的逻辑调度普攻。
                if !spawn.common.owner_id.is_valid()
                    && timeline.autoattack_action_id != 0
                    && !is_striking_dummy(spawn)
                {
                    let tick = *timeline_position;
                    let due = next_auto_attack_tick.get_or_insert(ENEMY_AUTO_ATTACK_RATE * 2);
                    if tick >= *due {
                        if !*auto_attack_enabled || !can_auto_attack {
                            // 关闭普攻或超出距离时跳过本轮，沿用当前节奏。
                            let elapsed = tick - *due;
                            *due = tick + ENEMY_AUTO_ATTACK_INTERVAL - elapsed % ENEMY_AUTO_ATTACK_INTERVAL;
                        } else if facing_target {
                            let request = ActionRequest {
                                action_id: timeline.autoattack_action_id,
                                action_type: ActionType::Action,
                                rotation1: spawn.common.rotation,
                                target: spawn.common.target_id,
                                ..Default::default()
                            };
                            new_action_requests.push((*id, request, 0.0, *auto_attack_damage));
                            *due = tick + ENEMY_AUTO_ATTACK_INTERVAL;
                        }
                    }
                }

                if reset_target {
                    if let Some(current_target) = current_target {
                        hate_list.remove(current_target);
                    }

                    if let Some(next_target) = hate_list
                        .iter()
                        .filter(|(actor_id, hate)| {
                            **hate > 0 && enemies.iter().any(|(id, _, _)| id == *actor_id)
                        })
                        .min_by_key(|(id, hate)| super::enmity::rank(**id, **hate, *current_target))
                        .map(|(actor_id, _)| *actor_id)
                    {
                        *current_target = Some(next_target);
                        *state = NpcState::Hate;
                        spawn.common.target_id.object_id = next_target;
                        newly_acquired_targets.push(*id);
                    } else {
                        if *state == NpcState::Hate {
                            hate_list.clear();
                            current_path.clear();
                            *current_path_lerp = 0.0;
                            *last_position = None;
                            let home = if boss_ids.contains(id) {
                                None
                            } else {
                                spawn.common.position = Position(*spawn_position);
                                spawn.common.health_points = spawn.common.max_health_points;
                                Some(spawn.common.position)
                            };
                            spawn.common.combat_tagger_id = ObjectTypeId::default();
                            spawn.common.combat_tag_type = 0;
                            spawn.character_data_flags.remove(CharacterDataFlag::IN_COMBAT);
                            disengaged.push((*id, home));
                        }
                        *current_target = None;
                        *state = NpcState::natural_state_of(spawn);
                        spawn.common.target_id = ObjectTypeId::default();
                    }
                }

                // update common spawn
                for msg in &actor_moves {
                    if let FromServer::ActorMove(msg_id, pos, rotation, ..) = msg
                        && *id == *msg_id
                    {
                        spawn.common.position = *pos;
                        spawn.common.rotation = *rotation;
                    }
                }
            }
        }

        if !actor_moves.is_empty() || !disengaged.is_empty() || !newly_acquired_targets.is_empty() {
            instance.wake_encounter();
        }
        // inform clients of the NPCs new positions
        for msg in actor_moves {
            // Skip movement for NPCs that leashed this tick — they're being teleported home.
            if let FromServer::ActorMove(msg_id, ..) = &msg
                && disengaged.iter().any(|(id, _)| id == msg_id)
            {
                continue;
            }
            if let FromServer::ActorMove(id, ..) = &msg {
                network.lock().send_in_range_instance(*id, instance, msg, DestinationNetwork::ZoneClients);
            }
        }

        // Broadcast deaggro + return-home for any NPCs that leashed this tick.
        for (id, home) in &disengaged {
            let mut network = network.lock();
            if let Some(home) = home {
                network.send_in_range_instance(
                    *id,
                    instance,
                    FromServer::ActorMove(
                        *id,
                        *home,
                        0.0,
                        MoveAnimationType::empty(),
                        MoveAnimationState::empty(),
                        JumpState::empty(),
                    ),
                    DestinationNetwork::ZoneClients,
                );
            }
            network.send_in_range_instance(
                *id,
                instance,
                FromServer::ActorControlTarget(
                    *id,
                    ObjectTypeId::default(),
                    ActorControlCategory::SetTarget {},
                ),
                DestinationNetwork::ZoneClients,
            );
            network.send_ac_in_range_instance(
                instance,
                *id,
                ActorControlCategory::SetBattle { battle: false },
            );
        }

        for (id, request, cast_time, base_damage) in new_action_requests {
            if cast_time == 0.0 {
                execute_enemy_action(network.clone(), instance, lua.clone(), id, request, base_damage);
            } else {
                let position;
                {
                    let actor = instance.find_actor(id).unwrap();
                    position = actor.position();
                }

                // inform players that this enemy is casting
                let ipc = ServerZoneIpcSegment::new(ServerZoneIpcData::ActorCast {
                    spell_id: request.action_id as u16,
                    action_type: request.action_type,
                    omen_delay: 0,
                    action_id: request.action_id,
                    cast_time,
                    target: request.target.object_id,
                    rotation: request.rotation1,
                    interruptible: false,
                    ballista_entity_id: ObjectId::default(),
                    position,
                });

                let mut network = network.lock();
                network.send_in_range_instance(
                    id,
                    instance,
                    FromServer::PacketSegment(ipc, id),
                    DestinationNetwork::ZoneClients,
                );

                instance.insert_task(
                    ClientId::default(),
                    id,
                    Duration::from_secs_f32(cast_time),
                    QueuedTaskData::CastEnemyAction {
                        request: request.clone(),
                    },
                );
            }
        }

        for (gimmick_id, states) in new_timeline_states {
            let actor_id;
            {
                actor_id = instance.find_object_by_bind_layout_id(gimmick_id);
            }
            if let Some(actor_id) = actor_id {
                let mut network = network.lock();
                set_shared_group_timeline_state(instance, &mut network, actor_id, &states);
            }
        }

        // Send aggro visuals (target reticle, in-battle flag, director notification) for NPCs that
        // just acquired a target this tick. Enmity itself is published separately below, so it works
        // even without a navmesh / when the NPC never enters the Hate state.
        for (id, actor) in &instance.actors {
            if let NetworkedActor::Npc {
                state,
                navmesh_target: current_target,
                spawn,
                ..
            } = actor
            {
                if *state == NpcState::Dead {
                    continue;
                }

                if *state == NpcState::Hate
                    && let Some(current_target) = current_target
                    && newly_acquired_targets.contains(id)
                {
                    broadcast_aggro(&mut network.lock(), instance, *id, *current_target);

                    if let Some(director) = &mut instance.director {
                        director.on_actor_aggro(spawn.common.layout_id);
                    }
                }
            }
        }
    }

    // Without a navmesh the chase logic above never runs, so NPCs can't pick a target or show as
    // engaged. Do a lightweight, movement-free version here so attacking something (e.g. a striking
    // dummy in a city / test area) still turns it hostile and makes it target the attacker — it just
    // won't walk toward them. With a navmesh, the block above already handled this.
    if !instance.navmesh.is_available() {
        let enemies = instance.find_possible_enemies();
        let mut newly_acquired = Vec::new();
        // NPCs that dropped combat this tick: (id, refilled hp, mp) — disengage + snap HP to full.
        let mut disengaged = Vec::new();
        // Pets that need to reposition toward their owner this tick: (id, position, rotation).
        let mut follow_moves = Vec::new();

        for (id, actor) in &mut instance.actors {
            if actor.is_action_locked(){continue;}
            if let NetworkedActor::Npc {
                state,
                hate_list,
                navmesh_target: current_target,
                spawn,
                ai_paused,
                engage_range,
                cast_locked,
                ..
            } = actor
                && *state != NpcState::Dead
                && spawn.common.health_points > 0
            {
                if *ai_paused || engage_range.is_some() || *cast_locked {
                    continue;
                }
                let npc_pos = spawn.common.position.0;
                // Highest hater that's still a valid enemy *within leash range*. A hater that has
                // run off no longer counts, so the NPC drops combat below.
                let highest_hater = hate_list
                    .iter()
                    .filter(|(actor_id, hate)| {
                        **hate > 0
                            && enemies.iter().any(|(eid, pos, _)| {
                                eid == *actor_id
                                    && (boss_ids.contains(id) || Vec3::distance(pos.0, npc_pos) <= ENEMY_LEASH_RANGE)
                            })
                    })
                    .min_by_key(|(id, hate)| super::enmity::rank(**id, **hate, *current_target))
                    .map(|(actor_id, _)| *actor_id);

                match highest_hater {
                    Some(target) if *current_target != Some(target) => {
                        acquire_target(state, current_target, spawn, target);
                        newly_acquired.push((*id, target));
                    }
                    Some(_) => {} // already engaged with this target
                    None if current_target.is_some() => {
                        // Out of combat (attacker gone or ran off): drop hate, disengage, and heal
                        // to full — so the dummy refills the moment enmity clears, not on the next
                        // hit.
                        hate_list.clear();
                        *current_target = None;
                        *state = NpcState::natural_state_of(spawn);
                        spawn.common.target_id = ObjectTypeId::default();
                        spawn.common.combat_tagger_id = ObjectTypeId::default();
                        spawn.common.combat_tag_type = 0;
                        spawn
                            .character_data_flags
                            .remove(CharacterDataFlag::IN_COMBAT);
                        let refill = if boss_ids.contains(id) {
                            None
                        } else {
                            spawn.common.health_points = spawn.common.max_health_points;
                            Some((spawn.common.health_points, spawn.common.resource_points))
                        };
                        disengaged.push((*id, refill));
                    }
                    None => {}
                }

                // Pet follow (no navmesh): keep a Follow-state pet near its owner, repositioning
                // when it drifts too far. Choppy on the slow tick, but it stays with the player
                // instead of being stranded (real following needs a navmesh to pathfind).
                if *state == NpcState::Follow
                    && let Some((_, owner_pos, _)) = enemies
                        .iter()
                        .find(|(eid, _, _)| *eid == spawn.common.owner_id)
                {
                    let to_pet = npc_pos - owner_pos.0;
                    let dist = to_pet.length();
                    if dist > PET_FOLLOW_DISTANCE {
                        let new_pos = owner_pos.0 + (to_pet / dist) * PET_FOLLOW_STOP;
                        let rot = f32::atan2(owner_pos.0.x - new_pos.x, owner_pos.0.z - new_pos.z);
                        spawn.common.position = Position(new_pos);
                        spawn.common.rotation = rot;
                        follow_moves.push((*id, Position(new_pos), rot));
                    }
                }
            }
        }

        if !follow_moves.is_empty() || !disengaged.is_empty() || !newly_acquired.is_empty() {
            instance.wake_encounter();
        }
        for (npc_id, target_id) in newly_acquired {
            broadcast_aggro(&mut network.lock(), instance, npc_id, target_id);
        }

        for (npc_id, refill) in disengaged {
            let mut network = network.lock();
            // Leave battle (nameplate back to neutral)...
            network.send_ac_in_range_instance(
                instance,
                npc_id,
                ActorControlCategory::SetBattle { battle: false },
            );
            // ...drop the combat tag (claim)...
            let ipc = ServerZoneIpcSegment::new(ServerZoneIpcData::FirstAttack {
                unk1: 1,
                unk2: 0,
                combat_tagger: ObjectId::default(),
                unk3: 0,
            });
            network.send_in_range_inclusive_instance(
                npc_id,
                instance,
                FromServer::PacketSegment(ipc, npc_id),
                DestinationNetwork::ZoneClients,
            );
            // ...and broadcast the refilled HP so the bar snaps back to full.
            if let Some((hp, mp)) = refill {
                let ipc = ServerZoneIpcSegment::new(ServerZoneIpcData::UpdateHpMpTp { hp, mp, unk: 0 });
                network.send_in_range_inclusive_instance(
                    npc_id,
                    instance,
                    FromServer::PacketSegment(ipc, npc_id),
                    DestinationNetwork::ZoneClients,
                );
            }
        }

        for (npc_id, position, rotation) in follow_moves {
            let mut network = network.lock();
            network.send_in_range_instance(
                npc_id,
                instance,
                FromServer::ActorMove(
                    npc_id,
                    position,
                    rotation,
                    MoveAnimationType::empty(),
                    MoveAnimationState::empty(),
                    JumpState::empty(),
                ),
                DestinationNetwork::ZoneClients,
            );
        }
    }
}
