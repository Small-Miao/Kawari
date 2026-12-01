//! 敌人仇恨的结算、排序及两种客户端列表。
use std::{cmp::Reverse, collections::HashMap};

use kawari::{
    common::ObjectId,
    ipc::zone::{TargetEffect, TargetEffectKind},
};

use super::{
    actor::NetworkedActor, instance::Instance, network::NetworkState,
    party::get_party_id_from_actor_id,
};

pub(super) type HateList = HashMap<ObjectId, u64>;

pub(super) fn stance(actor: &NetworkedActor) -> u64 {
    if actor.status_effects().is_some_and(|s| {
        [79, 91, 743, 1833]
            .iter()
            .any(|id| s.get(*id).is_some_and(|effect| effect.duration > 0.0))
    }) {
        10
    } else {
        1
    }
}

pub(super) const PROVOKE_POTENCY: u32 = 5000;
pub(super) const STATUS_POTENCY: u32 = 8;

pub(super) fn action_multiplier(action: u32) -> u64 {
    match action {
        24 | 46 => 7,                                                  // 投盾、飞斧
        3624 | 16143 => 5,                                             // 伤残、闪雷弹
        7381 | 16457 | 41 | 16462 | 3621 | 16468 | 16141 | 16149 => 3, // 四坦的两段范围连击
        _ => 1,
    }
}

pub(super) fn add(table: &mut HateList, source: ObjectId, amount: u64) {
    if amount > 0 {
        let value = table.entry(source).or_default();
        *value = value.saturating_add(amount);
    }
}

pub(super) fn provoke(table: &mut HateList, source: ObjectId, bonus: u64) {
    let highest = table.values().copied().max().unwrap_or(0);
    table.insert(source, highest.saturating_add(bonus.max(1)));
}

pub(super) fn transfer(table: &mut HateList, source: ObjectId, target: ObjectId, percent: u32) {
    if source == target {
        return;
    }
    let Some(&balance) = table.get(&source) else {
        return;
    };
    let amount = ((u128::from(balance) * u128::from(percent.min(100))) / 100) as u64;
    let moved = amount.min(u64::MAX - table.get(&target).copied().unwrap_or(0));
    if moved > 0 {
        if balance == moved {
            table.remove(&source);
        } else {
            table.insert(source, balance - moved);
        }
        add(table, target, moved);
    }
}

pub(super) fn forget(instance: &mut Instance, id: ObjectId) {
    for actor in instance.actors.values_mut() {
        if let Some(table) = actor.npc_hate_list_mut() {
            table.remove(&id);
        }
    }
}

pub(super) fn healing(instance: &mut Instance, source: ObjectId, target: ObjectId, amount: u32) {
    if amount == 0 {
        return;
    }
    let Some(caster) = instance.find_actor(source) else {
        return;
    };
    if caster.get_common_spawn().health_points == 0 {
        return;
    }
    let total = u64::from(amount) * stance(caster);
    split(instance, source, total, |_, table| {
        table.contains_key(&target)
    });
}

fn split(
    instance: &mut Instance,
    source: ObjectId,
    total: u64,
    affected: impl Fn(ObjectId, &HateList) -> bool,
) {
    let enemies: Vec<_> = instance
        .actors
        .iter()
        .filter_map(|(id, actor)| {
            let NetworkedActor::Npc {
                spawn, hate_list, ..
            } = actor
            else {
                return None;
            };
            (spawn.common.health_points > 0
                && !spawn.common.owner_id.is_valid()
                && affected(*id, hate_list))
            .then_some(*id)
        })
        .collect();
    if let Some(share) = total.checked_div(enemies.len() as u64) {
        for id in enemies {
            if let Some(table) = instance
                .find_actor_mut(id)
                .and_then(NetworkedActor::npc_hate_list_mut)
            {
                add(table, source, share);
            }
        }
    }
}

/// 纯状态技能每次施放结算一次。友方状态只影响已有交战关系的敌人。
pub(super) fn status_action<'a>(
    instance: &mut Instance,
    source: ObjectId,
    base: u32,
    rows: impl Iterator<Item = (ObjectId, &'a [TargetEffect; 8])>,
    extra_targets: impl Iterator<Item = ObjectId>,
) {
    let mut recipients: Vec<_> = extra_targets.collect();
    for (target, effects) in rows {
        for effect in effects {
            match effect.0 {
                TargetEffectKind::Damage { .. }
                | TargetEffectKind::Heal { .. }
                | TargetEffectKind::Invincible {} => return,
                TargetEffectKind::GainEffectSelf { .. } => recipients.push(source),
                TargetEffectKind::GainEffect { .. } => recipients.push(target),
                _ => {}
            }
        }
    }
    if recipients.is_empty() {
        return;
    }
    recipients.sort_unstable_by_key(|id| id.0);
    recipients.dedup();
    let Some(caster) = instance.find_actor(source) else {
        return;
    };
    let total = u64::from(base.max(1)) * stance(caster);
    split(instance, source, total, |id, table| {
        recipients.contains(&id) || recipients.iter().any(|r| table.contains_key(r))
    });
}

/// 同分时维持现有目标，其余按角色 ID 排序，保证 AI、副本和界面读取相同顺序。
pub(super) fn rank(
    id: ObjectId,
    value: u64,
    current: Option<ObjectId>,
) -> (Reverse<u64>, bool, u32) {
    (Reverse(value), Some(id) != current, id.0)
}

fn percent(value: u64, top: u64, first: bool) -> u8 {
    if first {
        return 100;
    }
    ((u128::from(value) * 100 / u128::from(top.max(1))).min(99)) as u8
}

/// 每个敌人每轮只求一次榜首，所有观察者共享这次计算。
/// 玩家有实际仇恨即有映射条目，值只包含客户端应显示的敌人。
pub(super) fn collect_haters(instance: &Instance) -> HashMap<ObjectId, Vec<(ObjectId, u8)>> {
    let mut haters: HashMap<ObjectId, Vec<(ObjectId, u8)>> = HashMap::new();
    for (&id, actor) in &instance.actors {
        let NetworkedActor::Npc {
            spawn,
            hate_list,
            navmesh_target,
            state,
            show_in_enemy_list,
            ..
        } = actor
        else {
            continue;
        };
        if spawn.common.health_points == 0 || *state == super::actor::NpcState::Dead {
            continue;
        }
        let Some((&first, &top)) = hate_list
            .iter()
            .min_by_key(|(id, v)| rank(**id, **v, *navmesh_target))
        else {
            continue;
        };
        for (&viewer, &value) in hate_list {
            if value > 0 {
                let visible = haters.entry(viewer).or_default();
                if *show_in_enemy_list {
                    visible.push((id, percent(value, top, first == viewer)));
                }
            }
        }
    }
    for enemies in haters.values_mut() {
        enemies.sort_unstable_by_key(|(id, _)| id.0);
        enemies.truncate(32);
    }
    haters
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    enemies: Vec<(ObjectId, u8)>,
    target: ObjectId,
    party: Vec<(ObjectId, u8)>,
}

impl Snapshot {
    pub(super) fn build(
        instance: &Instance,
        network: &NetworkState,
        viewer: ObjectId,
        enemies: &[(ObjectId, u8)],
    ) -> Self {
        let target = instance
            .find_actor(viewer)
            .map(|a| a.get_common_spawn().target_id.object_id)
            .unwrap_or_default();
        let mut snapshot = Self {
            target,
            enemies: enemies.to_vec(),
            ..Default::default()
        };
        if let Some(NetworkedActor::Npc {
            hate_list,
            navmesh_target,
            spawn,
            ..
        }) = instance.find_actor(target)
            && spawn.common.health_points > 0
            && !hate_list.is_empty()
        {
            let party =
                get_party_id_from_actor_id(network, viewer).and_then(|id| network.parties.get(&id));
            let mut ranked: Vec<_> = hate_list.iter().filter(|(_, v)| **v > 0).collect();
            ranked.sort_by_key(|(id, v)| rank(**id, **v, *navmesh_target));
            if let Some(&(_, &top)) = ranked.first() {
                snapshot.party = ranked
                    .into_iter()
                    .enumerate()
                    .filter(|(_, (id, _))| {
                        **id == viewer
                            || party.is_some_and(|p| p.members.iter().any(|m| m.actor_id == **id))
                    })
                    .take(8)
                    .map(|(i, (&id, &v))| (id, percent(v, top, i == 0)))
                    .collect();
            }
        }
        snapshot
    }
}

pub(super) fn send_lists(
    instance: &mut Instance,
    network: &mut NetworkState,
    viewer: ObjectId,
    enemies: &[(ObjectId, u8)],
) {
    use super::{FromServer, network::DestinationNetwork};
    use kawari::ipc::zone::{
        EnmityList, Hater, HaterList, PlayerEnmity, ServerZoneIpcData, ServerZoneIpcSegment,
    };

    let view = Snapshot::build(instance, network, viewer, enemies);
    let Some(NetworkedActor::Player {
        last_enmity_sent, ..
    }) = instance.find_actor_mut(viewer)
    else {
        return;
    };
    let mut send = |packet| {
        network.send_to_by_actor_id(
            viewer,
            FromServer::PacketSegment(ServerZoneIpcSegment::new(packet), viewer),
            DestinationNetwork::ZoneClients,
        )
    };
    if view.enemies != last_enmity_sent.enemies {
        let list: Vec<_> = view
            .enemies
            .iter()
            .map(|&(actor_id, enmity)| Hater { actor_id, enmity })
            .collect();
        send(ServerZoneIpcData::HaterList(HaterList {
            count: list.len() as u8,
            list,
        }));
    }
    if view.target != last_enmity_sent.target || view.party != last_enmity_sent.party {
        let list: Vec<_> = view
            .party
            .iter()
            .map(|&(actor_id, enmity)| PlayerEnmity { actor_id, enmity })
            .collect();
        send(ServerZoneIpcData::EnmityList(EnmityList {
            count: list.len() as u8,
            list,
        }));
    }
    *last_enmity_sent = view;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shirk_conserves_each_balance_past_the_old_limit() {
        let tank = ObjectId(1);
        let ally = ObjectId(2);
        let original = u64::from(u32::MAX) + 8;
        let mut table = HateList::from([(tank, original), (ally, 17)]);
        transfer(&mut table, tank, ally, 25);
        assert_eq!(table[&tank], original - original / 4);
        assert_eq!(table[&ally], 17 + original / 4);
        transfer(&mut table, tank, ally, 100);
        assert_eq!(table, HateList::from([(ally, original + 17)]));
    }

    #[test]
    fn a_tied_or_close_second_never_displays_as_leader() {
        let a = ObjectId(1);
        let b = ObjectId(2);
        assert!(rank(b, 100, Some(b)) < rank(a, 100, Some(b)));
        assert!(rank(a, 100, None) < rank(b, 100, None));
        assert_eq!(percent(u64::MAX - 1, u64::MAX, false), 99);
        assert_eq!(percent(100, 100, false), 99);
        assert_eq!(percent(100, 100, true), 100);
    }
}
