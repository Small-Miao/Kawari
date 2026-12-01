//! 全员倒地后的团灭通知、场地复位和重新开始。
use std::{
    collections::HashSet,
    sync::Arc,
    time::{Duration, Instant},
};

use glam::{Affine3A, EulerRot};
use kawari::{
    common::{CharacterMode, DirectorEvent, ObjectId, Position, euler_to_direction},
    ipc::zone::{
        ActorControlCategory, ActorControlSelf, ActorSetPos, ClientTriggerCommand,
        ServerZoneIpcData, ServerZoneIpcSegment, WarpType,
    },
};
use parking_lot::Mutex;

use super::{
    actor::NetworkedActor,
    instance::{Instance, QueuedTaskData},
    network::{DestinationNetwork, NetworkState},
};
use crate::FromServer;

// 国服 build 14101351 的 62 次记录，复位开始约 3.0 秒，重新开始约 10.3 秒。
const RESET_DELAY: Duration = Duration::from_millis(3200);
const RECOMMENCE_DELAY: Duration = Duration::from_millis(10300);
const TRANSPORT_DELAY: Duration = Duration::from_millis(80);
const ARRIVAL_TIMEOUT: Duration = Duration::from_millis(900);

#[derive(Debug)]
pub(super) enum Wipe {
    Defeated(Instant),
    Transport {
        move_at: Instant,
        ready_at: Instant,
        remaining: u32,
    },
    Restored {
        ready_at: Instant,
        remaining: u32,
        arrival_deadline: Instant,
        awaiting: HashSet<ObjectId>,
    },
}

impl Wipe {
    pub(super) fn deadline(&self) -> Instant {
        match self {
            Self::Defeated(at) => *at + RESET_DELAY,
            Self::Transport { move_at, .. } => *move_at,
            Self::Restored { arrival_deadline, ready_at, awaiting, .. } => {
                if awaiting.is_empty() { (*ready_at).max(*arrival_deadline) } else { *arrival_deadline }
            }
        }
    }
}

// 返回是否可以推进副本脚本。复位后允许脚本恢复场景，但本阶段不接收开战。
pub(super) fn advance(
    network: &Arc<Mutex<NetworkState>>,
    instance: &mut Instance,
    now: Instant,
) -> bool {
    match instance.duty_wipe.as_ref() {
        Some(Wipe::Defeated(at)) if now.saturating_duration_since(*at) >= RESET_DELAY => {
            let ready_at = *at + RECOMMENCE_DELAY;
            let elapsed = instance
                .duty_started_at
                .map_or(0, |start| now.saturating_duration_since(start).as_secs());
            let remaining = instance
                .duty_duration_secs
                .saturating_sub(elapsed.min(u64::from(u32::MAX)) as u32);
            prepare_transport(&mut network.lock(), instance, remaining);
            instance.duty_wipe = Some(Wipe::Transport {
                move_at: now + TRANSPORT_DELAY,
                ready_at,
                remaining,
            });
            false
        }
        Some(Wipe::Defeated(_)) => false,
        Some(Wipe::Transport {
            move_at,
            ready_at,
            remaining,
        }) if now >= *move_at => {
            let (ready_at, remaining) = (*ready_at, *remaining);
            let awaiting = restore(network, instance);
            instance.duty_wipe = Some(Wipe::Restored {
                ready_at,
                remaining,
                arrival_deadline: now + ARRIVAL_TIMEOUT,
                awaiting,
            });
            false
        }
        Some(Wipe::Transport { .. }) => false,
        Some(Wipe::Restored {
            ready_at,
            remaining,
            arrival_deadline,
            ..
        }) => {
            let (ready_at, remaining, arrival_deadline) =
                (*ready_at, *remaining, *arrival_deadline);
            if now >= arrival_deadline
                && let Some(Wipe::Restored { awaiting, .. }) = instance.duty_wipe.as_mut()
                && !awaiting.is_empty()
            {
                let mut net = network.lock();
                for actor in awaiting.drain() {
                    finish_transport(&mut net, actor);
                }
            }
            if now >= ready_at && now >= arrival_deadline {
                send_event(&mut network.lock(), instance, 0x40000006, remaining);
                instance.duty_wipe = None;
                instance.wake_encounter();
            }
            true
        }
        None => {
            if !instance.duty_commenced
                || instance.duty_completed
                || instance.content_director_id.0 == 0
                || instance.director.is_none()
            {
                return true;
            }
            let mut active_players = instance
                .actors
                .values()
                .filter_map(NetworkedActor::get_player_spawn)
                .peekable();
            if active_players.peek().is_none()
                || active_players.any(|player| {
                    player.common.health_points > 0 || player.common.mode != CharacterMode::Dead
                })
            {
                return true;
            }
            let players = players(instance);
            tracing::info!(
                duty = instance.content_director_id.0,
                players = players.len(),
                "Duty party wipe"
            );
            instance.duty_wipe = Some(Wipe::Defeated(now));
            instance.retain_tasks(|task| {
                !matches!(
                    task.data,
                    QueuedTaskData::CastAction { .. } | QueuedTaskData::CastEnemyAction { .. }
                )
            });
            let director = instance.director.as_mut().unwrap();
            director.runtime.cancel_all();
            director.tasks.clear();
            let mut network = network.lock();
            send_event(&mut network, instance, 0x40000005, 0);
            send_self(
                &mut network,
                &players,
                ActorControlCategory::Unknown {
                    category: 3401,
                    param1: 0,
                    param2: 0,
                    param3: 0,
                    param4: 0,
                    param5: 0,
                },
            );
            for &actor in &players {
                super::revival::clear(&mut network, instance, actor);
            }
            false
        }
    }
}

fn players(instance: &Instance) -> Vec<ObjectId> {
    instance
        .actors
        .iter()
        .filter_map(|(id, actor)| actor.get_player_spawn().map(|_| *id))
        .collect()
}

fn prepare_transport(net: &mut NetworkState, instance: &Instance, remaining: u32) {
    send_event(net, instance, 0x80000029, 0);
    send_event(net, instance, 0x40000013, 0);
    send_event(net, instance, 0x4000000F, remaining);
    // 录像中先 PrepareZoning，再发 0x40000011，最后才送 type 25 的位移。
    for id in players(instance) {
        send_packet(
            net,
            id,
            ServerZoneIpcData::PrepareZoning {
                log_message: 0,
                target_zone: instance.zone.id,
                animation: 0,
                param4: 0,
                hide_character: 0,
                warp_type: WarpType::Event,
                param_7: 1,
                fade_out_time: 0,
                unk1: 2,
                unk2: 0,
            },
        );
    }
    send_event(net, instance, 0x40000011, 0);
}

fn restore(network: &Arc<Mutex<NetworkState>>, instance: &mut Instance) -> HashSet<ObjectId> {
    let players = players(instance);
    if players.is_empty() {
        instance.director.as_mut().unwrap().reset_after_wipe();
        return HashSet::new();
    }
    let destination = respawn_point(instance);
    {
        let mut net = network.lock();
        if instance
            .director
            .as_ref()
            .unwrap()
            .runtime
            .limit_break_gauge
            .is_some()
        {
            super::limit_break::set_gauge(&mut net, instance, 0);
        }
        for &id in &players {
            net.send_ac_in_range_instance(
                instance,
                id,
                ActorControlCategory::ActorDespawnEffect {
                    warp_mode: 1,
                    animation: 0,
                },
            );
            let actor = instance.find_actor_mut(id).unwrap();
            super::jobs::paladin::toggle_auto_attack(actor, false, ObjectId::default(), true);
            if let NetworkedActor::Player { combat_state, .. } = actor {
                combat_state.cooldowns.clear();
            }
            let spawn = actor.get_common_spawn_mut();
            spawn.health_points = spawn.max_health_points.max(1);
            spawn.resource_points = spawn.max_resource_points;
            if let Some((position, rotation)) = destination {
                spawn.position = position;
                spawn.rotation = rotation;
            }
            let packet = ServerZoneIpcSegment::new(ServerZoneIpcData::ActorSetPos(ActorSetPos {
                position: spawn.position,
                rotation: spawn.rotation,
                warp_type: WarpType::Event,
                warp_type_arg: 2,
                ..Default::default()
            }));
            // 移动后的坐标和恢复同步给玩家本人及附近角色。
            net.send_in_range_inclusive_instance(
                id,
                instance,
                FromServer::PacketSegment(packet, id),
                DestinationNetwork::ZoneClients,
            );
            super::set_character_mode(instance, &mut net, id, CharacterMode::Normal, 0);
            for control in [
                ActorControlCategory::PlayIdleAnimation {},
                ActorControlCategory::UnkAnimationRelated {},
            ] {
                net.send_ac_in_range_inclusive_instance(instance, id, control);
            }
            net.send_ac_in_range_instance(
                instance,
                id,
                ActorControlCategory::ZoneIn {
                    warp_finish_anim: 1,
                    raise_anim: 0,
                    unk1: 0,
                },
            );
            net.send_ac_in_range_inclusive_instance(
                instance,
                id,
                ActorControlCategory::ToggleWeapon {
                    shown: false,
                    immediately: true,
                },
            );
        }
    }
    for &id in &players {
        super::action::update_actor_hp_mp(network.clone(), instance, id);
    }
    instance.director.as_mut().unwrap().reset_after_wipe();
    players.into_iter().collect()
}

pub(super) fn handle_transport(
    net: &mut NetworkState,
    instance: &mut Instance,
    actor: ObjectId,
    trigger: &ClientTriggerCommand,
) -> bool {
    if !matches!(
        trigger,
        ClientTriggerCommand::FinishZoning {
            position_change_type: 25,
            ..
        } | ClientTriggerCommand::FinishZoning {
            location_change_type: 25,
            ..
        } | ClientTriggerCommand::FinishTerritoryTransport {}
    ) {
        return false;
    }
    match instance.duty_wipe.as_mut() {
        Some(Wipe::Restored { awaiting, .. }) => {
            if awaiting.remove(&actor) {
                finish_transport(net, actor);
            }
            true
        }
        Some(Wipe::Transport { .. }) => true,
        _ => false,
    }
}

fn finish_transport(net: &mut NetworkState, actor: ObjectId) {
    // 录像中的本人回包类别 200 参数全零，区别于旁观者淡入。
    send_self(
        net,
        &[actor],
        ActorControlCategory::ZoneIn {
            warp_finish_anim: 0,
            raise_anim: 0,
            unk1: 0,
        },
    );
}

fn respawn_point(instance: &Instance) -> Option<(Position, f32)> {
    if let Some(pose) = instance.duty_spawn_points.wipe {
        return Some(pose);
    }
    let zone = &instance.zone;
    let checkpoint = instance
        .director
        .as_ref()?
        .shortcut_poprange_id
        .and_then(|id| zone.find_pop_range(id))
        .map(|(object, _)| object);
    if let Some(object) = checkpoint {
        let (_, rotation, _) = Affine3A::from(object.transform).to_scale_rotation_translation();
        return Some((
            super::zone::pick_point_in_pop_range(object),
            euler_to_direction(rotation.to_euler(EulerRot::XYZ)),
        ));
    }
    let entrance = zone.map_ranges.iter().find(|range| range.entrance);
    if let Some(object) = zone.find_entrance() {
        return Some((
            super::zone::pick_point_in_pop_range(object),
            entrance.map_or(std::f32::consts::FRAC_PI_2, |range| range.rotation),
        ));
    }
    if let Some(range) = entrance {
        return Some((Position(range.position), range.rotation));
    }
    let object = zone.find_first_pc_pop_range()?;
    let (_, rotation, _) = Affine3A::from(object.transform).to_scale_rotation_translation();
    Some((
        super::zone::pick_point_in_pop_range(object),
        euler_to_direction(rotation.to_euler(EulerRot::XYZ)),
    ))
}

fn send_event(net: &mut NetworkState, instance: &Instance, id: u32, arg1: u32) {
    let event = match id {
        0x40000005 => DirectorEvent::PartyWipe {
            arg1,
            arg2: 0,
            arg3: 0,
            arg4: 0,
        },
        0x40000006 => DirectorEvent::DutyRecommence {
            arg1,
            arg2: 0,
            arg3: 0,
            arg4: 0,
        },
        _ => DirectorEvent::Unknown {
            id,
            arg1,
            arg2: 0,
            arg3: 0,
            arg4: 0,
        },
    };
    send_self(
        net,
        &players(instance),
        ActorControlCategory::DirectorEvent {
            handler_id: instance.content_director_id,
            event,
        },
    );
}

fn send_self(net: &mut NetworkState, players: &[ObjectId], category: ActorControlCategory) {
    for &id in players {
        send_packet(
            net,
            id,
            ServerZoneIpcData::ActorControlSelf(ActorControlSelf {
                category: category.clone(),
            }),
        );
    }
}

fn send_packet(net: &mut NetworkState, actor: ObjectId, packet: ServerZoneIpcData) {
    net.send_to_by_actor_id(
        actor,
        FromServer::PacketSegment(ServerZoneIpcSegment::new(packet), actor),
        DestinationNetwork::ZoneClients,
    );
}
