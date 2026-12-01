//! Executing actions and other related functions.

pub(in crate::server) mod area;

use std::{sync::Arc, time::Duration};

use glam::Vec3;
use mlua::Function;
use parking_lot::Mutex;

use crate::{
    ClientId, FromServer, GameData, PlayerData, StatusEffects, TickDamageSnapshot, TickEffectKind,
    ToServer,
    lua::{
        EffectsBuilder, EnmityAction, KawariLua, KawariLuaState, LuaContent, LuaPlayer, LuaZone,
        StatusGrant, TickKind,
    },
    server::{
        WorldServer,
        actor::{NetworkedActor, NpcState},
        combat_state::PlayerCombatState,
        effect::{gain_effect, send_effects_list},
        instance::{Instance, QueuedTaskData},
        jobs::{
            astrologian, black_mage,
            dispatch::{Job, JobActionUpdate, JobAreaContext, job_for, send_job_gauge_update, send_job_gauge_update_extended},
            paladin, pictomancer, summoner, viper, white_mage, warrior,
        },
        network::{DestinationNetwork, NetworkState},
        party::get_party_id_from_actor_id,
        set_character_mode, set_shared_group_timeline_state,
    },
    zone_connection::{BaseParameters, DamageRollModifiers},
};
use kawari::{
    common::{
        ANIMATION_LOCK_TIME, COMBO_TIMEOUT, CharacterMode, DEAD_FADE_OUT_TIME, ObjectId,
        ObjectTypeId, TimepointData,
    },
    config::FilesystemConfig,
    ipc::zone::{
        ActionEffect1, ActionEffect8, ActionEffect16, ActionEffect24, ActionEffect32,
        ActionEffectHeader, ActionRequest, ActionType, ActorControlCategory, DamageType,
        EffectEntry, EffectResult, STATUS_NOTIFICATION_GAINED_FROM_OTHER, ServerZoneIpcData,
        ServerZoneIpcSegment, TargetEffect, TargetEffectKind,
    },
};

const STATUS_FEINT: u16 = 1195;
const STATUS_ADDLE: u16 = 1203;
const STATUS_SWIFTCAST: u16 = 167;
const STATUS_RAGING_STRIKES: u16 = 125;
const STATUS_BATTLE_VOICE: u16 = 141;
const STATUS_RADIANT_FINALE: u16 = 2964;
const STATUS_MAGES_BALLAD: u16 = 2217;
const STATUS_ARMYS_PAEON: u16 = 2218;
const STATUS_WANDERERS_MINUET: u16 = 2216;

/// The cooldown group used by GCD weaponskills/spells (Action.CooldownGroup). Only this group's
/// recast is shortened by skill/spell speed; oGCD ability cooldowns are fixed.
const GCD_COOLDOWN_GROUP: u8 = 58;
const ADDITIONAL_ACTION_LOCK_100MS: u32 = 10;

/// Retail's action handler accepts a GCD/recast a hair before it technically expires, to absorb the
/// small offset between the client's locally predicted GCD and the server clock. Even with the GCD
/// started at cast time and centisecond-exact recast math, the client still *sends* the next action
/// a few milliseconds before its GCD wheel visually completes (input buffering / sub-frame timing).
/// A strict `elapsed >= duration` check rejects that request as a double-cast, which shows up as the
/// periodic "有伤害/没伤害" dropped-cast loop. A few tens of milliseconds of slack covers the
/// prediction offset without letting a genuine early double-cast (which is hundreds of ms early)
/// through. See [[gcd-cast-timing]].
const COOLDOWN_TOLERANCE: Duration = Duration::from_millis(50);

/// Extra grace applied only to the *rejection* check for an incoming action request. The client
/// predicts cooldowns/charges locally and fires the instant its own timer says ready; the request
/// reaches the server ~one uplink latency later (~120ms observed, up to ~200ms on jitter), so the
/// server's authoritative timer is slightly behind. Accept an action whose cooldown is within this
/// window of expiring instead of rejecting it — matching retail's early-use grace. This is only
/// for the accept/reject decision; the cooldown itself still starts from the real (unshifted) time.
const COOLDOWN_REJECTION_TOLERANCE: Duration = Duration::from_millis(500);

/// Mounting always uses a fixed 1-second summon cast ("Summoning..."), regardless of which mount or
/// the caster's stats. The client sends the *Mount* sheet row as the action_id, so reading a cast
/// time from the Action sheet would be meaningless, and mount casts aren't shortened by spell/skill
/// speed. Expressed in centiseconds (10ms units) to match the cast-timing pipeline.
const MOUNT_CAST_CENTISEC: u32 = 100;

/// Localhost responses can arrive before the client-side action hook finishes recording
/// `LastUsedActionSequence`. Retail always has at least network/server latency here; keep a small
/// delay so TargetEffect.SourceSequence can be matched without falling back to the 300ms task tick.
/// This is not intended to emulate RTT; it just needs to be long enough for the client to finish
/// request bookkeeping before the action-effect packet is processed.
const INSTANT_ACTION_RESPONSE_DELAY: Duration = Duration::from_millis(10);

fn is_spell_action(game_data: &mut GameData, action_id: u32) -> bool {
    game_data.get_action_category(action_id) == 2
}

fn job_adjusted_sheet_mp_cost(
    game_data: &mut GameData,
    class_job: u8,
    level: u8,
    action_id: u32,
) -> u32 {
    let cost = game_data.get_action_mp_cost(action_id);
    if cost != 0
        && paladin::has_divine_magic_mastery(class_job, level)
        && is_spell_action(game_data, action_id)
    {
        return cost / 2;
    }
    cost
}

fn actor_has_status(actor: &NetworkedActor, status_id: u16) -> bool {
    actor
        .status_effects()
        .is_some_and(|status_effects| status_effects.get(status_id).is_some())
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct ActionDamageModifiers {
    pub(crate) roll: DamageRollModifiers,
    raging_strikes: bool,
    mages_ballad: bool,
    radiant_finale_bonus_percent: u8,
    /// BLM elemental stance multiplier in percent (100 = no change, 0 = not a BLM cast).
    /// Set per-action because it depends on the action's element, not just the caster.
    black_mage_damage_percent: u32,
    astrologian_card_bonus: u8,
    divination: bool,
    fight_or_flight: bool,
    reprisal: bool,
    dismantle: bool,
    damage_down_percent: u16,
    riddle_fire: bool,
    brotherhood: bool,
    dancer_standard:u16,
    dancer_technical:u16,
    embolden:bool,
    arcane_circle:bool,
    pub(in crate::server) source_actor_id:Option<ObjectId>,
    pub(in crate::server) action_id: u32,
    deaths_design:bool,
    starry_muse: bool,
    surging_tempest: bool,
    pub(in crate::server) job_damage_percent: u32,
    encounter_multiplier: Option<f64>,
}

impl ActionDamageModifiers {
    /// 连环计作用于被攻击目标；同一范围技能逐目标计算，不能污染其他目标的快照。
    pub(crate) fn against_target(mut self,target:Option<&NetworkedActor>)->Self{
        self.deaths_design=self.source_actor_id.is_some_and(|source|target.and_then(NetworkedActor::status_effects).and_then(|s|s.get_from(2586,source)).is_some_and(|s|s.duration>0.0));
        if target.and_then(NetworkedActor::status_effects).is_some_and(|s|s.get(1221).is_some_and(|s|s.duration>0.0)){
            self.roll.crit_rate_bonus+=0.1;
        }
        self
    }
    pub(crate) fn apply_base_damage(self, amount: u32) -> u32 {
        self.apply_encounter_damage(self.snapshot_base_damage(amount))
    }

    pub(super) fn apply_encounter_damage(self, amount: u32) -> u32 {
        (f64::from(amount) * self.encounter_multiplier.unwrap_or(1.0)).floor() as u32
    }

    pub(super) fn snapshot_base_damage(self, amount: u32) -> u32 {
        let mut amount = amount;
        if self.raging_strikes {
            amount = apply_damage_percent(amount, 115);
        }
        if self.mages_ballad {
            amount = apply_damage_percent(amount, 101);
        }
        if self.radiant_finale_bonus_percent > 0 {
            amount =
                apply_damage_percent(amount, 100 + u32::from(self.radiant_finale_bonus_percent));
        }
        if self.black_mage_damage_percent > 0 {
            amount = apply_damage_percent(amount, self.black_mage_damage_percent);
        }
        if self.astrologian_card_bonus > 0 {
            amount = apply_damage_percent(amount, 100 + u32::from(self.astrologian_card_bonus));
        }
        if self.divination {
            amount = apply_damage_percent(amount, 106);
        }
        if self.fight_or_flight {
            amount = apply_damage_percent(amount, 125);
        }
        if self.starry_muse {
            amount = apply_damage_percent(amount, 105);
        }
        if self.reprisal {
            amount = apply_damage_percent(amount, 90);
        }
        if self.dismantle { amount = apply_damage_percent(amount, 90); }
        if self.damage_down_percent != 0 {
            amount = apply_damage_percent(amount, 100 - u32::from(self.damage_down_percent));
        }
        if self.riddle_fire {amount=apply_damage_percent(amount,115);}
        if self.brotherhood {amount=apply_damage_percent(amount,105);}
        if self.embolden {amount=apply_damage_percent(amount,105);}
        if self.arcane_circle {amount=apply_damage_percent(amount,103);}
        if self.deaths_design {amount=apply_damage_percent(amount,110);}
        amount=apply_damage_percent(amount,100+u32::from(self.dancer_standard));
        amount=apply_damage_percent(amount,100+u32::from(self.dancer_technical));
        if self.surging_tempest { amount = apply_damage_percent(amount, 110); }
        if self.job_damage_percent>0 {amount=apply_damage_percent(amount,self.job_damage_percent);}
        amount
    }
}

fn apply_damage_percent(amount: u32, percent: u32) -> u32 {
    (u64::from(amount) * u64::from(percent) / 100).min(u64::from(u32::MAX)) as u32
}

pub(crate) fn action_damage_modifiers(actor: Option<&NetworkedActor>) -> ActionDamageModifiers {
    let Some(actor) = actor else {
        return ActionDamageModifiers::default();
    };

    let (astrologian_card_bonus, divination) = astrologian::damage_bonus(actor);
    let mut modifiers = ActionDamageModifiers {
        raging_strikes: actor_has_status(actor, STATUS_RAGING_STRIKES),
        mages_ballad: actor_has_status(actor, STATUS_MAGES_BALLAD),
        astrologian_card_bonus,
        divination,
        fight_or_flight: paladin::damage_bonus(actor),
        reprisal: actor_has_status(actor,1193),
        dismantle: actor_has_status(actor,860),
        damage_down_percent: actor.status_effects().and_then(|s| s.get(2911))
            .map_or(0, |effect| effect.param.min(100)),
        riddle_fire:actor_has_status(actor,1181),
        brotherhood:actor_has_status(actor,1185),
        dancer_standard:actor.status_effects().and_then(|s|s.magnitude(1821)).unwrap_or(0),
        dancer_technical:actor.status_effects().and_then(|s|s.magnitude(1822)).unwrap_or(0),
        embolden:actor_has_status(actor,1297),
        arcane_circle:actor_has_status(actor,2599),
        source_actor_id:None,
        starry_muse: actor_has_status(actor, pictomancer::STARRY),
        surging_tempest: actor_has_status(actor, warrior::SURGING_TEMPEST),
        job_damage_percent: job_for(actor.get_common_spawn().class_job).map_or(100,|job|job.damage_percent(actor)),
        encounter_multiplier: Some(actor.encounter_damage_multiplier(None)),
        ..Default::default()
    };

    if actor_has_status(actor, STATUS_BATTLE_VOICE) {
        modifiers.roll.direct_hit_rate_bonus += 0.20;
    }
    if actor_has_status(actor,1825){modifiers.roll.crit_rate_bonus+=0.2;modifiers.roll.direct_hit_rate_bonus+=0.2;}
    if actor_has_status(actor, STATUS_ARMYS_PAEON) {
        modifiers.roll.direct_hit_rate_bonus += 0.03;
    }
    if actor_has_status(actor, STATUS_WANDERERS_MINUET) {
        modifiers.roll.crit_rate_bonus += 0.02;
    }
    // The bonus magnitude rides in the status param (set at grant time on both the caster's own
    // GainEffectSelf and every propagated party copy), so any holder scales — not just the Bard
    // whose combat_state carries the coda math.
    if let Some(status) = actor
        .status_effects()
        .and_then(|s| s.get(STATUS_RADIANT_FINALE))
    {
        modifiers.radiant_finale_bonus_percent = status.param as u8;
    }

    modifiers
}

/// Party members that should receive a caster's propagated party buff: every member whose actor is
/// present as a Player in the caster's instance, excluding the caster.
///
/// `instance_player_ids` is the set of ObjectIds in the caster's instance that are
/// `NetworkedActor::Player`; `party_member_ids` is `party.members[].actor_id` (order preserved).
/// Returns recipients in party order, deduplicated, caster excluded.
pub(crate) fn party_player_recipients(
    caster: ObjectId,
    party_member_ids: &[ObjectId],
    instance_player_ids: &std::collections::HashSet<ObjectId>,
) -> Vec<ObjectId> {
    let mut recipients = Vec::new();
    for &member in party_member_ids {
        if member == caster
            || !instance_player_ids.contains(&member)
            || recipients.contains(&member)
        {
            continue;
        }
        recipients.push(member);
    }
    recipients
}

pub(crate) fn apply_target_player_mitigation(
    amount: u32,
    target: Option<&NetworkedActor>,
    damage_type: DamageType,
) -> u32 {
    if target.is_some_and(|a| a.is_god_mode() || super::revival::is_protected(a)) {
        return 0;
    }
    if let Some(NetworkedActor::Player { parameters, .. }) = target {
        let mitigation = parameters.mitigation_against(damage_type == DamageType::Magic);
        let lb = target
            .and_then(|a| a.status_effects())
            .is_some_and(|s| [196, 863, 864, 1931].iter().any(|id| s.get(*id).is_some()));
        let white_mage_multiplier = white_mage::white_mage_mitigation_multiplier(target);
        return ((amount as f64)
            * (1.0 - mitigation)
            * white_mage_multiplier
            * target.map_or(1.0, astrologian::mitigation_multiplier)
            * target.map_or(1.0, paladin::mitigation_multiplier)
            * target.map_or(1.0, warrior::mitigation_multiplier)
            * target.map_or(1.0, |a|super::jobs::dark_knight::mitigation(a,damage_type))
            * target.map_or(1.0, |a|super::jobs::gunbreaker::mitigation(a,damage_type))
            * target.map_or(1.0, |a|super::jobs::scholar::mitigation(a,damage_type))
            * target.map_or(1.0,super::jobs::sage::mitigation)
            * target.map_or(1.0,super::jobs::machinist::mitigation)
            * target.map_or(1.0,super::jobs::samurai::mitigation)
            * target.map_or(1.0,|a|super::jobs::red_mage::mitigation(a,damage_type))
            * target.map_or(1.0, |a| a.encounter_damage_multiplier(Some(damage_type)))
            * if lb { 0.2 } else { 1.0 })
        .floor() as u32;
    }

    amount
}

/// The `LoseEffect` status ids in `effects` that `actor_id` currently holds.
///
/// Must be called before the job modules run, because they consume most procs themselves and the
/// live state is already clear by the time the `LoseEffect` entries are walked.
///
/// Filtering on what is actually held is also what keeps the client from announcing a removal
/// twice: an action may list several ids for one concept (Blast Arrow declares both 2692 and
/// 3142 for "Blast Arrow Ready") and only one of them is ever present.
fn collect_held_lost_statuses(
    instance: &Instance,
    actor_id: ObjectId,
    effects: &[TargetEffect],
) -> Vec<u16> {
    let Some(actor) = instance.find_actor(actor_id) else {
        return Vec::new();
    };
    let Some(status_effects) = actor.status_effects() else {
        return Vec::new();
    };

    effects
        .iter()
        .filter_map(|effect| match effect.0 {
            TargetEffectKind::LoseEffect { effect_id, .. } => Some(effect_id),
            _ => None,
        })
        .filter(|effect_id| status_effects.get(*effect_id).is_some())
        .collect()
}

fn remove_status_from_actor_instance(
    instance: &mut Instance,
    actor_id: ObjectId,
    status_id: u16,
) -> bool {
    let Some(actor) = instance.find_actor_mut(actor_id) else {
        return false;
    };
    let Some(status_effects) = actor.status_effects_mut() else {
        return false;
    };
    if status_effects.get(status_id).is_none() {
        return false;
    }

    status_effects.remove(status_id);
    true
}

fn outgoing_damage_multiplier(has_feint: bool, has_addle: bool, damage_type: DamageType) -> f64 {
    let is_magic = damage_type == DamageType::Magic;
    let mut multiplier = 1.0;

    // Feint primarily weakens physical attacks, with a smaller magical reduction.
    if has_feint {
        multiplier *= if is_magic { 0.95 } else { 0.90 };
    }

    // Addle primarily weakens magical attacks, with a smaller physical reduction.
    if has_addle {
        multiplier *= if is_magic { 0.90 } else { 0.95 };
    }

    multiplier
}

/// Maximum number of targets a single `ActionEffect32` packet can carry. Targets beyond this are
/// dropped (their damage is swallowed), matching how retail caps one effect packet.
const MAX_AOE_TARGETS: usize = 32;

/// Build the smallest `ActionEffectN` IPC data that holds `targets`, packing each target's effect into
/// its own 8-slot row. `targets` is `(target, effect)` pairs and must already be capped to
/// [`MAX_AOE_TARGETS`]. Returns `None` if there are no targets.
fn build_aoe_effect_packet(
    header: ActionEffectHeader,
    targets: &[(ObjectTypeId, TargetEffect)],
    center: kawari::common::Position,
    caster_mp_gain: Option<TargetEffect>,
) -> Option<ServerZoneIpcData> {
    let mut rows: Vec<_> = targets
        .iter()
        .map(|&(target, effect)| {
            let mut row = [TargetEffect::default(); 8];
            row[0] = effect;
            (target, row)
        })
        .collect();
    if let Some(effect) = caster_mp_gain
        && let Some((_, row)) = rows.first_mut()
    {
        row[1] = effect;
    }
    build_action_rows_packet(header, &rows, center)
}

fn build_action_rows_packet(
    header: ActionEffectHeader,
    targets: &[(ObjectTypeId, [TargetEffect; 8])],
    center: kawari::common::Position,
) -> Option<ServerZoneIpcData> {
    if targets.is_empty() || targets.len() > MAX_AOE_TARGETS {
        return None;
    }

    /// Fill a fixed `[[TargetEffect; 8]; N]` / `[ObjectTypeId; N]` pair from `targets`.
    macro_rules! build_variant {
        ($variant:ident, $struct:ident, $n:expr) => {{
            let mut effects = [[TargetEffect::default(); 8]; $n];
            let mut target_ids = [ObjectTypeId::default(); $n];
            for (i, (target, row)) in targets.iter().enumerate() {
                effects[i] = *row;
                target_ids[i] = *target;
            }
            ServerZoneIpcData::$variant(Box::new($struct {
                header,
                effects,
                target_ids,
                position: center,
            }))
        }};
    }

    Some(match targets.len() {
        0..=8 => build_variant!(ActionEffect8, ActionEffect8, 8),
        9..=16 => build_variant!(ActionEffect16, ActionEffect16, 16),
        17..=24 => build_variant!(ActionEffect24, ActionEffect24, 24),
        _ => build_variant!(ActionEffect32, ActionEffect32, 32),
    })
}

pub(in crate::server) fn send_area_action_result(
    network: &mut NetworkState,
    instance: &Instance,
    caster: ObjectId,
    action_id: u32,
    request: ActionRequest,
    mut result: area::AreaResult,
) -> u32 {
    if result.targets.is_empty() {
        result.targets.push((
            ObjectTypeId {
                object_id: caster,
                ..Default::default()
            },
            [TargetEffect::default(); 8],
        ));
    }
    let sequence = network.global_action_sequence;
    let caster_job = instance.find_actor(caster).map(|actor| actor.get_common_spawn().class_job);
    let animation_lock = caster_job
        .and_then(job_for)
        .map_or(ANIMATION_LOCK_TIME,|job|job.animation_lock(action_id));
    let header = ActionEffectHeader {
        animation_target_id: request.target,
        action_id,
        global_sequence: sequence,
        animation_lock,
        source_sequence: request.sequence,
        rotation: request.rotation1,
        spell_id: action_id as u16,
        action_type: ActionType::Action,
        target_count: result.targets.len() as u8,
        ..Default::default()
    };
    let built = if matches!(action_id, 7440 | 7441) && result.targets.len() == 1 {
        let (target, effects) = result.targets[0];
        Some(ServerZoneIpcData::ActionEffect1(ActionEffect1 {
            animation_target_id: target,
            target_id_again: target,
            action_id,
            global_sequence: sequence,
            animation_lock,
            spell_id: action_id as u16,
            action_type: ActionType::Action,
            target_count: 1,
            effects,
            ..Default::default()
        }))
    } else {
        build_action_rows_packet(header, &result.targets, result.center)
    };
    let Some(data) = built else {
        return 0;
    };
    network.global_action_sequence += 1;
    network.send_in_range_inclusive_instance(
        caster,
        instance,
        FromServer::PacketSegment(ServerZoneIpcSegment::new(data), caster),
        DestinationNetwork::ZoneClients,
    );
    for (target, effects) in result.targets {
        white_mage::send_hp_mp(network, instance, target.object_id);
        if target.object_id == caster
            && caster_job == Some(viper::CLASS_JOB)
            && viper::handles_action(action_id)
        {
            // 蝰蛇自身的状态列表在祖灵状态通知之后统一发送。
            continue;
        }
        if effects.iter().any(|effect| {
            matches!(
                effect.0,
                TargetEffectKind::GainEffect { .. } | TargetEffectKind::GainEffectSelf { .. }
            )
        }) || matches!(
            instance.find_actor(target.object_id),
            Some(NetworkedActor::Player { .. })
        ) {
            super::effect::send_effects_list_with(network, instance, target.object_id);
        }
    }
    sequence
}

/// Bit 7 of an effect's flags byte: the status lands on the action's source, not its target.
const EFFECT_FLAG_AT_SOURCE: u8 = 0x80;

/// Marks a caster-bound status gain as such for the client.
///
/// The two gain kinds say *who a single entry is for*, independent of whom the action was
/// aimed at: 14 (`ApplyStatusEffectTarget`) goes to the action's target, 15
/// (`ApplyStatusEffectSource`) bypasses it and goes to the caster. Standard Finish shows both
/// in one packet while aimed at the dancer -- the party buffs ride 14, the Last Dance Ready
/// proc rides 15 -- so the choice cannot come from the action's target. It comes from which
/// Lua call the script used: `gain_effect` means "to the target", `gain_effect_self` means
/// "to the caster".
///
/// Only the flag needs adding. `unk3` is the flags byte (BossMod calls it Param4) and bit 7 is
/// "at source"; without it the client credits the buff to the target and announces it there --
/// Apex Arrow on a striking dummy read as the dummy gaining Blast Arrow Ready.
fn wire_effect_kind(kind: TargetEffectKind) -> TargetEffectKind {
    match kind {
        TargetEffectKind::GainEffectSelf {
            unk1,
            unk2,
            unk3,
            effect_id,
            param,
            duration,
        } => TargetEffectKind::GainEffectSelf {
            unk1,
            unk2,
            unk3: unk3 | EFFECT_FLAG_AT_SOURCE,
            effect_id,
            param,
            duration,
        },
        other => other,
    }
}

/// Builds the `ActionEffect1` effect array shown to the client.
///
/// Status gains must reach the client through here: this array drives the buff-applied animation
/// and the "X gains Y" battle log line. Filtering them out left songs and self-buffs silent.
fn target_action_result_effects(effects: &[TargetEffect]) -> [TargetEffect; 8] {
    let mut target_effects = [TargetEffect::default(); 8];
    let mut count = 0usize;

    for effect in effects {
        if matches!(effect.0, TargetEffectKind::LoseEffect { .. }) {
            continue;
        }
        if count == target_effects.len() {
            break;
        }

        target_effects[count] = TargetEffect(wire_effect_kind(effect.0));
        count += 1;
    }

    target_effects
}

/// The `(recipient, status_id)` pairs the outgoing effect array already notifies (path 1). Only the
/// first `wire_effect_count` slots are considered, so entries dropped by the 8-slot cap are
/// correctly absent. A `GainEffect` credits the action's `target`; a `GainEffectSelf` credits the
/// `caster`. Pass `0` for the AoE branch, which writes no status entries.
fn wire_notified_status_pairs(
    effects: &[TargetEffect],
    wire_effect_count: u8,
    target: ObjectId,
    caster: ObjectId,
) -> Vec<(ObjectId, u16)> {
    let mut pairs = Vec::new();
    for effect in effects.iter().take(wire_effect_count as usize) {
        match effect.0 {
            TargetEffectKind::GainEffect { effect_id, .. } => pairs.push((target, effect_id)),
            TargetEffectKind::GainEffectSelf { effect_id, .. } => pairs.push((caster, effect_id)),
            _ => {}
        }
    }
    pairs
}

/// Grants that still need path 2 (a cat 23 notification): deduplicated, and with any grant whose
/// `(recipient, effect_id)` pair is already covered by the outgoing effect array (`notified`)
/// removed, so no recipient is notified twice for the same status.
fn grants_needing_actor_control(
    grants: &[StatusGrant],
    notified: &[(ObjectId, u16)],
) -> Vec<StatusGrant> {
    let mut kept: Vec<StatusGrant> = Vec::new();
    for grant in grants {
        let pair = (grant.recipient, grant.effect_id);
        if notified.contains(&pair) {
            continue;
        }
        if kept
            .iter()
            .any(|g| g.recipient == grant.recipient && g.effect_id == grant.effect_id)
        {
            continue;
        }
        kept.push(*grant);
    }
    kept
}

/// AoE damage falloff applied to *secondary* targets (the primary at slot 0 always takes full
/// damage). FFXIV does not encode falloff in any Excel sheet — two actions with byte-identical
/// Action-sheet geometry can have different falloff — so this is a hardcoded table sourced from the
/// per-action ActionTransient tooltip ("对目标之外的敌人威力降低50%"). Actions absent from the table
/// take no falloff (full damage to every target), which is correct for spread-type AoEs
/// (Shadowbite, Rain of Death, Ladonsbite, Quick Nock, Wide Volley, Apex Arrow, ...).
fn aoe_secondary_falloff_base(action_id: u32, base_damage: u32) -> u32 {
    let fraction = match action_id {
        34662 | 34663 => 0.35,
        34670..=34673 | 34676..=34681 => 0.30,
        34688 => 0.15,
        // Bard 50%-falloff finishers/procs.
        7404 | 25784 | 36976 | 36977 => 0.5_f32,
        // BLM: Flare "对目标之外的敌人威力降低30%".
        162 => 0.7_f32,
        // BLM: Foul -25%.
        7422 => 0.75_f32,
        // BLM: Flare Star -65%.
        36989 => 0.35_f32,
        // WHM: Afflatus Misery -50%.
        16535 => 0.5_f32,
        // WHM: Glare IV -40%.
        37009 => 0.6_f32,
        _ => 1.0_f32,
    };
    if fraction >= 1.0 {
        base_damage
    } else {
        (base_damage as f32 * fraction).round() as u32
    }
}

fn cooldown_groups_for_action(game_data: &mut GameData, action_id: u32) -> Vec<usize> {
    let mut groups = Vec::new();

    let cooldown_group = game_data.get_action_cooldown_group(action_id);
    if cooldown_group > 0 {
        groups.push((cooldown_group - 1) as usize);
    }

    let additional_cooldown_group = game_data.get_action_additional_cooldown_group(action_id);
    if additional_cooldown_group > 0 && additional_cooldown_group != cooldown_group {
        groups.push((additional_cooldown_group - 1) as usize);
    }

    groups
}

fn action_cooldown_rejections(
    game_data: &mut GameData,
    combat_state: &mut PlayerCombatState,
    action_id: u32,
    level: u8,
) -> Vec<(usize, Duration)> {
    // 铃引爆使用录像中的独立 1 秒锁定，在 start_action_cooldowns 中处理。
    if action_id == white_mage::ACTION_LITURGY_OF_THE_BELL_DETONATE {
        return Vec::new();
    }

    let primary_group = game_data.get_action_cooldown_group(action_id);
    let max_charges = game_data.get_action_max_charges_at_level(action_id, level);

    cooldown_groups_for_action(game_data, action_id)
        .into_iter()
        // For multi-charge actions the additional non-GCD group carries a 1s client-side
        // visual lock only (retail behaviour confirmed by capture). The server must not
        // reject on it: two consecutive charges both land inside that 1s window. Only the
        // primary charge group gates real availability; the GCD group (58) always gates GCDs.
        .filter(|&group| {
            if max_charges > 1
                && primary_group > 0
                && group != (usize::from(primary_group) - 1)
                && group != (usize::from(GCD_COOLDOWN_GROUP) - 1)
            {
                return false;
            }
            true
        })
        .filter_map(|group| {
            if combat_state.cooldown_ready(group, COOLDOWN_REJECTION_TOLERANCE) {
                None
            } else {
                Some((group, combat_state.cooldown_remaining(group)))
            }
        })
        .collect()
}

#[derive(Debug, Clone, Copy)]
pub(super) struct StartedCooldown {
    cooldown_group: u32,
    action_id: u32,
    duration_centisec: u32,
}

pub(super) fn start_action_cooldowns(
    actor: &mut NetworkedActor,
    game_data: &mut GameData,
    action_id: u32,
) -> Vec<StartedCooldown> {
    let level = actor.get_common_spawn().level;
    // Ley Lines haste shortens spell recasts too; snapshot before the mutable destructure.
    let in_ley_lines = actor_has_status(actor, black_mage::STATUS_CIRCLE_OF_POWER);
    // Presence of Mind (WHM) does the same.
    let has_pom = actor_has_status(actor, white_mage::STATUS_PRESENCE_OF_MIND);
    let pct_haste = pictomancer::haste(actor, action_id);
    let pct_rainbow = action_id == 34688 && pictomancer::instant(actor, action_id);
    let pct_motif = actor.get_common_spawn().class_job == 42 && pictomancer::is_motif(action_id);
    let job_recast=job_for(actor.get_common_spawn().class_job).and_then(|job|job.recast_100ms(action_id,actor));
    let fixed_recast=job_for(actor.get_common_spawn().class_job).is_some_and(|job|job.fixed_recast(action_id));
    let fixed_primary=job_for(actor.get_common_spawn().class_job).is_some_and(|job|job.fixed_primary_recast(action_id));
    let additional_gcd=job_for(actor.get_common_spawn().class_job).and_then(|job|job.additional_gcd_100ms(action_id));
    let job_speed=job_for(actor.get_common_spawn().class_job).map_or(100,|job|job.speed_percent(actor));
    let NetworkedActor::Player {
        combat_state,
        parameters,
        remove_cooldowns,
        ..
    } = actor
    else {
        return Vec::new();
    };

    // GM cheat: never put anything on cooldown so actions can be spammed.
    if *remove_cooldowns {
        return Vec::new();
    }

    // Bell detonation: retail starts a bare 1s lock on wire group 0 (captured
    // SetCooldownTimerMax{group: 0, action: 28509, 100cs}) instead of starting the placement cooldown.
    if action_id == white_mage::ACTION_LITURGY_OF_THE_BELL_DETONATE {
        combat_state.start_cooldown(0, action_id, Duration::from_secs(1), 1, COOLDOWN_TOLERANCE);
        return vec![StartedCooldown {
            cooldown_group: 0,
            action_id,
            duration_centisec: 100,
        }];
    }

    let recast_100ms = if let Some(recast)=job_recast {recast} else if pct_rainbow {
        25
    } else if action_id == 7561 && level >= 94 {
        400
    } else {
        u32::from(game_data.get_action_recast(action_id))
    };
    if recast_100ms == 0 {
        return Vec::new();
    }

    let primary_group = game_data.get_action_cooldown_group(action_id);
    let additional_group = game_data.get_action_additional_cooldown_group(action_id);
    let max_charges = game_data.get_action_max_charges_at_level(action_id, level);

    // Standard GCD recast (2.5s base) used for the GCD cooldown group whenever it's the
    // *additional* cooldown of an action — most importantly demi summons, which have
    // `CooldownGroup=10 (60s)` plus `AdditionalCooldownGroup=58 (GCD)`. Non-GCD additional groups
    // (e.g. group 71 on multi-charge abilities) are only a short anti-repeat lock; the real charge
    // recovery lives on the primary group.
    const STANDARD_GCD_100MS: u32 = 25;

    // Avoid double-stamping the same group when an action lists it as both primary and
    // additional (shouldn't happen, but the data is external).
    let mut applied: Vec<u8> = Vec::with_capacity(2);
    let mut started = Vec::with_capacity(2);
    for &group_id in &[primary_group, additional_group] {
        if group_id == 0 || applied.contains(&group_id) {
            continue;
        }

        applied.push(group_id);

        // Primary group → action's own Recast100ms. Additional GCD group → the standard 2.5s GCD
        // lock. Other additional groups are short shared locks to avoid immediate double-taps.
        let base_100ms = if group_id == primary_group {
            recast_100ms
        } else if group_id == GCD_COOLDOWN_GROUP {
            if let Some(value)=additional_gcd {value} else if (34650..=34691).contains(&action_id) && game_data.get_action_category(action_id) == 2
            {
                recast_100ms
            } else {
                STANDARD_GCD_100MS
            }
        } else {
            ADDITIONAL_ACTION_LOCK_100MS
        };

        // Skill/spell speed shortens magic/weaponskill recasts. Abilities stay fixed.
        let base_centisec = base_100ms * 10;
        let recast_centisec = if pct_motif || fixed_recast || fixed_primary&&group_id==primary_group {
            base_centisec
        } else if pct_haste && (group_id == GCD_COOLDOWN_GROUP || group_id == primary_group) {
            parameters.apply_speed(base_centisec) * 75 / 100
        } else if group_id == GCD_COOLDOWN_GROUP
            || (group_id == primary_group
                && matches!(game_data.get_action_category(action_id), 2 | 3))
        {
            white_mage::apply_pom_haste(
                black_mage::apply_ley_lines_haste(
                    parameters.apply_speed(base_centisec)*job_speed/100,
                    in_ley_lines,
                ),
                has_pom,
            )
        } else {
            base_centisec
        };

        combat_state.start_cooldown(
            (group_id - 1) as usize,
            action_id,
            Duration::from_millis(u64::from(recast_centisec) * 10),
            if group_id == primary_group {
                max_charges
            } else {
                1
            },
            COOLDOWN_TOLERANCE,
        );
        // For multi-charge actions the wire packet must encode the *entire pool* duration
        // (MaxCharges × R). The client derives perCharge = total / MaxCharges and displays
        // charges as floor(elapsed / perCharge). With total = R the client computes
        // perCharge = R/MaxCharges → wrong; the UI never decrements correctly.
        // CooldownState.start_cooldown above still receives the single-charge duration so
        // internal charge accounting is unaffected.
        let wire_duration_centisec = if group_id == primary_group && max_charges > 1 {
            recast_centisec.saturating_mul(u32::from(max_charges))
        } else {
            recast_centisec
        };
        started.push(StartedCooldown {
            // ActorControl uses zero-based cooldown group ids on the wire.
            cooldown_group: u32::from(group_id - 1),
            action_id,
            duration_centisec: wire_duration_centisec,
        });
    }

    started
}

/// LogMessage row 582 = "该动作暂时无法发动。" — the standard "action not ready" reject text.
const LOG_MESSAGE_ACTION_NOT_READY: u32 = 582;

fn reset_client_action_cooldowns(
    network: &mut NetworkState,
    actor_id: ObjectId,
    action_id: u32,
    recast_elapsed_centisec: u32,
    recast_total_centisec: u32,
    source_seq: u32,
) {
    // The client optimistically locks the recast group (and the shared GCD) at cast-send time,
    // *before* the request reaches us. On a genuine rejection we must roll that lock back or the
    // player is stuck waiting the full predicted recast for an action that never happened. Retail
    // does this with ActorControlSelf category 700, which the client interprets in one of two ways
    // depending on the elapsed/total fields (confirmed by IDA + retail capture):
    //   * elapsed==0 && total==0 -> ResetCooldownForGroup: charge-aware reset (full clear for a
    //     non-charge action, refund exactly one charge for a multi-charge pool, plus clears the
    //     shared GCD group). This is the "the action never happened, give it all back" path — used
    //     for job-state / resource rejections where the group is genuinely idle.
    //   * either nonzero -> SetCooldown: writes Elapsed=elapsed/100, Total=total/100 (seconds)
    //     verbatim to the action's primary recast group, calibrating the client to the server's
    //     authoritative cooldown. This is the path for cooldown rejections (double-tap / charge not
    //     ready): the caller passes the group's real pool-scaled timer values so the client's charge
    //     math (floor(MaxCharges * Elapsed / Total)) lands on the correct remaining charges.
    // The caller resolves which path applies simply by reading the primary group's timer values:
    // an on-cooldown group yields nonzero (Path B); a ready/untracked group yields (0,0) (Path A).
    // source_seq echoes the client's ActionRequest.sequence so the client cancels the correct
    // in-flight optimistic action.
    network.send_to_by_actor_id(
        actor_id,
        FromServer::ActorControlSelf(ActorControlCategory::ActionRejected {
            log_message_id: LOG_MESSAGE_ACTION_NOT_READY,
            action_type: 1,
            action_id,
            recast_elapsed_centisec,
            recast_total_centisec,
            source_seq,
        }),
        DestinationNetwork::ZoneClients,
    );
}

pub(super) fn clear_action_cooldowns(
    actor: &mut NetworkedActor,
    game_data: &mut GameData,
    action_id: u32,
) -> Vec<u32> {
    let NetworkedActor::Player { combat_state, .. } = actor else {
        return Vec::new();
    };

    let mut groups = Vec::new();
    for group in cooldown_groups_for_action(game_data, action_id) {
        combat_state.clear_cooldown(group);
        groups.push(group as u32);
    }

    groups
}

fn send_dirty_status_effects(
    network: Arc<Mutex<NetworkState>>,
    instance: &mut Instance,
    actor_id: ObjectId,
) {
    let is_dirty = instance
        .find_actor(actor_id)
        .and_then(NetworkedActor::status_effects)
        .map(StatusEffects::is_dirty)
        .unwrap_or(false);

    if !is_dirty {
        return;
    }

    send_effects_list(network, instance, actor_id);

    if let Some(actor) = instance.find_actor_mut(actor_id)
        && let Some(status_effects) = actor.status_effects_mut()
    {
        status_effects.reset_dirty();
    }
}

fn resolve_player_action_id(
    actor: &NetworkedActor,
    actor_id: ObjectId,
    request: &ActionRequest,
    game_data: &mut GameData,
    check_cooldown: bool,
) -> Option<u32> {
    if request.action_type == ActionType::Action
        && game_data.action_sheet.row(request.action_id).is_none()
    {
        tracing::warn!(action_id = request.action_id, "动作表中缺少请求的技能");
        return None;
    }
    let NetworkedActor::Player {
        combat_state,
        remove_cooldowns,
        ..
    } = actor
    else {
        return Some(request.action_id);
    };

    let class_job = actor.get_common_spawn().class_job;
    if request.action_type == ActionType::Action
        && let Some((job, _)) = super::limit_break::specification(request.action_id)
    {
        return (class_job == job).then_some(request.action_id);
    }
    let level = actor.get_common_spawn().level;
    let resolved_action_id = if request.action_type == ActionType::Action
        && let Some(job) = job_for(class_job)
    {
        let resolved = job.resolve_action(request, combat_state, level, game_data);
        if !job.can_execute(resolved, combat_state, level) {
            tracing::warn!(
                ?actor_id,
                action_id = request.action_id,
                resolved_action_id = resolved,
                level,
                summoner_state = ?combat_state.summoner,
                bard_state = ?combat_state.bard,
                "Rejected job action because the current job state does not allow it",
            );
            return None;
        }
        resolved
    } else if request.action_type == ActionType::Action && black_mage::is_black_mage(class_job) {
        let resolved = black_mage::resolve_black_mage_action(request, combat_state, level);
        let empty_status_effects = StatusEffects::default();
        let status_effects = actor.status_effects().unwrap_or(&empty_status_effects);
        if !black_mage::can_execute_black_mage_action(resolved, combat_state, status_effects, level)
        {
            tracing::warn!(
                ?actor_id,
                action_id = request.action_id,
                resolved_action_id = resolved,
                level,
                state = ?combat_state.black_mage,
                "Rejected Black Mage action because the current job state does not allow it",
            );
            return None;
        }
        resolved
    } else if request.action_type == ActionType::Action && white_mage::is_white_mage(class_job) {
        let resolved = white_mage::resolve_white_mage_action(request, level);
        let empty_status_effects = StatusEffects::default();
        let status_effects = actor.status_effects().unwrap_or(&empty_status_effects);
        if !white_mage::can_execute_white_mage_action(resolved, combat_state, status_effects, level)
        {
            tracing::warn!(
                ?actor_id,
                action_id = request.action_id,
                resolved_action_id = resolved,
                level,
                state = ?combat_state.white_mage,
                "Rejected White Mage action because the current job state does not allow it",
            );
            return None;
        }
        resolved
    } else {
        request.action_id
    };

    if resolved_action_id != request.action_id
        && game_data.action_sheet.row(resolved_action_id).is_none()
    {
        tracing::warn!(action_id = resolved_action_id, "动作表中缺少替换后的技能");
        return None;
    }
    // Only the immediate message handler checks the cooldown (to reject genuine double-casts). The
    // tick-driven execute path passes false, so the 500ms server-tick granularity can't spuriously
    // reject an action whose GCD was already validated and started at cast time.
    if check_cooldown && request.action_type == ActionType::Action && !*remove_cooldowns {
        let mut combat_state = combat_state.clone();
        let rejected_groups =
            action_cooldown_rejections(game_data, &mut combat_state, resolved_action_id, level);
        if !rejected_groups.is_empty() {
            tracing::warn!(
                ?actor_id,
                action_id = request.action_id,
                resolved_action_id,
                rejected_groups = ?rejected_groups,
                "Rejected action because one or more cooldown groups are not ready",
            );
            return None;
        }
    }

    if request.action_type == ActionType::Action {
        // BLM rewrites the sheet MP cost with its elemental stance rules (AF doubles fire
        // cost unless an Umbral Heart pays, ice/fire are free in the opposite stance, Flare
        // and Despair consume all MP, Firestarter makes Fire III free).
        let mp_cost = if black_mage::is_black_mage(class_job) {
            let aspect = game_data.get_action_aspect(resolved_action_id);
            let sheet_cost = game_data.get_action_mp_cost(resolved_action_id);
            let common = actor.get_common_spawn();
            black_mage::effective_mp_cost(
                &combat_state.black_mage,
                resolved_action_id,
                sheet_cost,
                aspect,
                u32::from(common.resource_points),
                actor_has_status(actor, black_mage::STATUS_FIRESTARTER),
            )
        } else if white_mage::is_white_mage(class_job) {
            // WHM: Freecure makes Cure II free, Thin Air makes the next action free.
            white_mage::effective_mp_cost(
                resolved_action_id,
                game_data.get_action_mp_cost(resolved_action_id),
                actor_has_status(actor, white_mage::STATUS_FREECURE),
                actor_has_status(actor, white_mage::STATUS_THIN_AIR),
            )
        } else {
            job_adjusted_sheet_mp_cost(game_data, class_job, level, resolved_action_id)
        };
        let mp_cost=job_for(class_job).and_then(|job|job.mp_cost(resolved_action_id,actor,mp_cost)).unwrap_or(mp_cost);
        let current_mp = actor.get_common_spawn().resource_points;
        if mp_cost > u32::from(current_mp)
            || u32::from(current_mp) < black_mage::min_mp_requirement(resolved_action_id)
        {
            tracing::warn!(
                ?actor_id,
                action_id = request.action_id,
                resolved_action_id,
                current_mp,
                mp_cost,
                "Rejected action because the actor does not have enough MP",
            );
            return None;
        }
    }

    Some(resolved_action_id)
}

fn valid_job_target(
    class_job: u8,
    action: u32,
    instance: &Instance,
    network: &NetworkState,
    caster: ObjectId,
    requested_target: ObjectId,
) -> bool {
    if matches!(action, 7533 | 7537) && !(paladin::is_paladin(class_job) || warrior::is_warrior(class_job) || matches!(class_job, 32 | 37)) {
        return false;
    }
    if action == 7533 {
        return matches!(instance.find_actor(requested_target), Some(NetworkedActor::Npc {spawn, targetable: true, ..})
            if spawn.common.health_points > 0 && !spawn.common.owner_id.is_valid());
    }
    if super::revival::is_raise(action) {
        return super::revival::valid_target(instance, caster, requested_target, action);
    }
    if matches!(action, 34684 | 37008 | 36926 | 36934 | 7386 | 25753 | 24295 | 25762 | 7492 | 7493 | 16010 | 34646 | 7506 | 7515 | 24401..=24403)
        && instance
            .find_actor(caster)
            .and_then(|a| a.status_effects())
            .is_some_and(|s| s.get(13).is_some())
    {
        return false;
    }
    if action == 34686
        && instance
            .find_actor(caster)
            .and_then(|a| a.status_effects())
            .is_none_or(|s| s.get(pictomancer::COAT).is_none())
    {
        return false;
    }
    if action == 7571 {
        if !matches!(instance.find_actor(caster), Some(NetworkedActor::Player {combat_state, ..}) if combat_state.in_combat)
        {
            return false;
        }
        if instance
            .find_actor(requested_target)
            .and_then(|a| a.status_effects())
            .is_some_and(|s| s.get(160).is_some() || s.get(1209).is_some())
        {
            return false;
        }
    }
    let is_astrologian = class_job == astrologian::CLASSJOB_ASTROLOGIAN;
    if !(action == 7537 || is_astrologian && astrologian::party_target_only(action)
        || paladin::is_paladin(class_job) && paladin::party_target_only(action)
        || warrior::is_warrior(class_job) && action == 16464
        || class_job==32 && matches!(action,7393|25754)
        || class_job==37 && matches!(action,16151|16161|25758)
        || class_job==28 && matches!(action,7434|7437|25867|3585|7571)
        || class_job==40 && matches!(action,24285|24303|24305|24317|7571)
        || class_job==38 && action==16006
        || class_job==41 && action==34646 && !matches!(instance.find_actor(requested_target),Some(NetworkedActor::Npc{..}))
        || matches!(class_job,2|20) && action==25762 && !matches!(instance.find_actor(requested_target),Some(NetworkedActor::Npc{..}))
        || white_mage::is_white_mage(class_job) && action == 7571)
    {
        return true;
    }
    let target = if requested_target.is_valid() {
        requested_target
    } else {
        caster
    };
    if target == caster {
        return is_astrologian && action != 3612 || class_job==32 && matches!(action,7393|25754) || class_job==37 && matches!(action,16151|16161|25758) || matches!(class_job,28|40) && action!=7571;
    }
    if !matches!(instance.find_actor(target), Some(NetworkedActor::Player { spawn, .. })
        if spawn.common.health_points > 0)
    {
        return false;
    }
    let party = get_party_id_from_actor_id(network, caster);
    party.is_some() && party == get_party_id_from_actor_id(network, target)
}

fn reject_time_stopped_action(
    data: &Arc<Mutex<WorldServer>>,
    network: &Arc<Mutex<NetworkState>>,
    actor_id: ObjectId,
    request: &ActionRequest,
) -> bool {
    let world = data.lock();
    let Some(instance) = world.find_actor_instance(actor_id) else {
        return false;
    };
    if !instance
        .find_actor(actor_id)
        .is_some_and(NetworkedActor::is_action_locked)
    {
        return false;
    }
    network.lock().send_ac_in_range_inclusive_instance(
        instance,
        actor_id,
        ActorControlCategory::CancelCast {
            log_message_id: 0,
            action_type: 1,
            action_id: request.action_id,
            interrupted: true,
        },
    );
    true
}

/// Process action-related messages.
pub fn handle_action_messages(
    data: Arc<Mutex<WorldServer>>,
    game_data: Arc<Mutex<GameData>>,
    network: Arc<Mutex<NetworkState>>,
    lua: Arc<Mutex<KawariLua>>,
    msg: &ToServer,
) -> bool {
    let (from_id, from_actor_id, request, ground_position) = match msg {
        ToServer::ActionRequest(from_id, from_actor_id, request) => {
            (from_id, from_actor_id, request.clone(), None)
        }
        ToServer::ActionRequestGroundTargeted(from_id, from_actor_id, request) => {
            // Ground-targeted actions have no target actor; normalize to a regular
            // ActionRequest whose target is the self-alias (0xE0000000), matching retail's
            // ActionResult for these actions.
            let base_request = ActionRequest {
                action_id: request.action_id,
                unk1: request.unk1,
                action_type: request.action_type,
                sequence: request.sequence,
                rotation1: request.rotation1,
                rotation2: request.rotation2,
                ..Default::default()
            };
            (from_id, from_actor_id, base_request, Some(request.position))
        }
        _ => return false,
    };
    {
        if reject_time_stopped_action(&data, &network, *from_actor_id, &request) {
            return true;
        }
        if request.action_type == ActionType::Action
            && super::limit_break::specification(request.action_id).is_some()
        {
            let world = data.lock();
            if let Some(instance) = world.find_actor_instance(*from_actor_id)
                && instance
                    .director
                    .as_ref()
                    .is_some_and(|d| d.runtime.limit_break_gauge.is_some())
                && !super::limit_break::allowed(instance, *from_actor_id, request.action_id)
            {
                network.lock().send_ac_in_range_inclusive_instance(
                    instance,
                    *from_actor_id,
                    ActorControlCategory::CancelCast {
                        log_message_id: 0,
                        action_type: 1,
                        action_id: request.action_id,
                        interrupted: true,
                    },
                );
                return true;
            }
        }
        let mut resolved_request = request.clone();

        if request.action_type == ActionType::Action {
            let resolved_action_id = {
                let data = data.lock();
                let Some(instance) = data.find_actor_instance(*from_actor_id) else {
                    return true;
                };
                let Some(actor) = instance.find_actor(*from_actor_id) else {
                    return true;
                };

                let mut game_data = game_data.lock();
                let resolved =
                    resolve_player_action_id(actor, *from_actor_id, &request, &mut game_data, true);
                drop(game_data);
                resolved.filter(|&action| {
                    valid_job_target(
                        actor.get_common_spawn().class_job,
                        action,
                        instance,
                        &network.lock(),
                        *from_actor_id,
                        request.target.object_id,
                    )
                })
            };

            let Some(resolved_action_id) = resolved_action_id else {
                // Genuine rejection: roll back the client's optimistic recast lock. Read the
                // primary cooldown group's authoritative timer so the client calibrates (Path B)
                // when the group is really on cooldown, and fully resets (Path A) when it's idle.
                let (recast_elapsed_centisec, recast_total_centisec) = {
                    let mut world = data.lock();
                    let game_data = game_data.lock();
                    world
                        .find_actor_instance_mut(*from_actor_id)
                        .and_then(|instance| instance.find_actor_mut(*from_actor_id))
                        .and_then(|actor| {
                            if let NetworkedActor::Player { combat_state, .. } = actor {
                                let group = game_data.action_sheet.row(request.action_id)?.CooldownGroup;
                                if group > 0 {
                                    Some(combat_state.cooldown_timer_values(usize::from(group - 1)))
                                } else {
                                    Some((0, 0))
                                }
                            } else {
                                None
                            }
                        })
                        .unwrap_or((0, 0))
                };
                let mut network = network.lock();
                reset_client_action_cooldowns(
                    &mut network,
                    *from_actor_id,
                    request.action_id,
                    recast_elapsed_centisec,
                    recast_total_centisec,
                    u32::from(request.sequence),
                );
                return true;
            };
            resolved_request.action_id = resolved_action_id;
            let mut world=data.lock();
            if let Some(instance) = world.find_actor_instance_mut(*from_actor_id) {
                super::revival::end_protection(&mut network.lock(), instance, *from_actor_id);
            }
            if let Some(actor)=world.find_actor_instance_mut(*from_actor_id).and_then(|i|i.find_actor_mut(*from_actor_id)){
                if let Some(job)=job_for(actor.get_common_spawn().class_job){job.on_action_requested(resolved_action_id,actor);}
            }
        }

        // Mounts always use a fixed 1s summon cast: the client sends the Mount *sheet* row as the
        // action_id. 道具使用 Item 表的读条秒数，只有普通技能应用职业速度修正。
        let cast_centisec = if resolved_request.action_type == ActionType::Mount {
            MOUNT_CAST_CENTISEC
        } else if resolved_request.action_type == ActionType::Item {
            let id = crate::inventory::item_id_base(resolved_request.action_id);
            let Some(item) = game_data.lock().item_sheet.row(id) else {
                return true;
            };
            u32::from(item.CastTimeSeconds) * 100
        } else if resolved_request.action_type != ActionType::Action {
            tracing::warn!(action_type = ?resolved_request.action_type, "暂不支持此动作类型");
            return true;
        } else {
            let (cast_time_100ms, is_spell, action_aspect) = {
                let mut game_data = game_data.lock();
                (
                    game_data
                        .get_casttime(resolved_request.action_id)
                        .unwrap_or_default(),
                    resolved_request.action_type == ActionType::Action
                        && is_spell_action(&mut game_data, resolved_request.action_id),
                    game_data.get_action_aspect(resolved_request.action_id),
                )
            };
            let base_centisec = u32::from(cast_time_100ms) * 10;
            let data = data.lock();
            data.find_actor_instance(*from_actor_id)
                .and_then(|instance| instance.find_actor(*from_actor_id))
                .and_then(|actor| match actor {
                    NetworkedActor::Player {
                        parameters,
                        combat_state,
                        ..
                    } => {
                        let base_centisec=job_for(actor.get_common_spawn().class_job).and_then(|j|j.cast_100ms(resolved_request.action_id,actor)).map_or(base_centisec,|t|t*10);
                        let job_speed=job_for(actor.get_common_spawn().class_job).map_or(100,|j|j.speed_percent(actor));
                        if pictomancer::instant(actor, resolved_request.action_id) {
                            Some(0)
                        } else if pictomancer::haste(actor, resolved_request.action_id)
                            && !actor_has_status(actor, STATUS_SWIFTCAST)
                        {
                            Some(parameters.apply_speed(base_centisec) * 75 / 100)
                        } else if pictomancer::is_motif(resolved_request.action_id)
                            && !actor_has_status(actor, STATUS_SWIFTCAST)
                        {
                            Some(base_centisec)
                        } else if base_centisec > 0
                            && is_spell
                            && actor_has_status(actor, STATUS_SWIFTCAST)
                        {
                            Some(0)
                        } else if is_spell
                            && black_mage::is_black_mage(actor.get_common_spawn().class_job)
                        {
                            // Opposite-element casts are halved under max stance. Ley Lines
                            // shaves another 15% off both cast and recast.
                            if black_mage::is_instant_without_cast_buff(
                                resolved_request.action_id,
                                actor.get_common_spawn().level,
                                actor_has_status(actor, black_mage::STATUS_FIRESTARTER),
                            ) || combat_state.black_mage.has_triplecast()
                            {
                                Some(0)
                            } else {
                                let mut centisec = parameters.apply_speed(base_centisec);
                                if black_mage::cast_time_halved(
                                    &combat_state.black_mage,
                                    action_aspect,
                                ) {
                                    centisec /= 2;
                                }
                                Some(black_mage::apply_ley_lines_haste(
                                    centisec,
                                    actor_has_status(actor, black_mage::STATUS_CIRCLE_OF_POWER),
                                ))
                            }
                        } else if is_spell
                            && paladin::is_paladin(actor.get_common_spawn().class_job)
                            && paladin::instant_cast(actor, resolved_request.action_id)
                        {
                            Some(0)
                        } else if is_spell && astrologian::has_lightspeed(actor) {
                            Some(parameters.apply_speed(base_centisec).saturating_sub(250))
                        } else {
                            // Presence of Mind (神速咏唱) shaves 20% off WHM spell casts.
                            Some(white_mage::apply_pom_haste(
                                parameters.apply_speed(base_centisec)*job_speed/100,
                                is_spell
                                    && actor_has_status(actor, white_mage::STATUS_PRESENCE_OF_MIND),
                            ))
                        }
                    }
                    _ => None,
                })
                .unwrap_or(base_centisec)
        };
        let delay_milliseconds = u64::from(cast_centisec) * 10;

        let mut world = data.lock();
        let Some(instance) = world.find_actor_instance_mut(*from_actor_id) else {
            return true;
        };
        if instance.duty_wipe.is_some() {
            return true;
        }
        if let Some(director) = instance.director.as_mut() {
            use super::director::EncounterVar;
            let value = director
                .player_vars
                .entry(*from_actor_id)
                .or_default()
                .entry("__action_count".into())
                .or_insert(EncounterVar::Int(0));
            if let EncounterVar::Int(count) = value {
                *count = count.saturating_add(1);
            }
            director.world_changed();
        }

        if cast_centisec > 0 {
            let Some(actor) = instance.find_actor(*from_actor_id) else {
                return true;
            };

            let actor_cast = ServerZoneIpcSegment::new(ServerZoneIpcData::ActorCast {
                spell_id: resolved_request.action_id as u16,
                action_id: resolved_request.action_id,
                action_type: resolved_request.action_type,
                omen_delay: 0,
                cast_time: delay_milliseconds as f32 / 1000.0,
                target: resolved_request.target.object_id,
                rotation: resolved_request.rotation1,
                interruptible: false,
                ballista_entity_id: ObjectId::default(),
                position: actor.position(),
            });
            let mut network = network.lock();
            network.send_in_range_inclusive_instance(
                *from_actor_id,
                instance,
                FromServer::PacketSegment(actor_cast, *from_actor_id),
                DestinationNetwork::ZoneClients,
            );
        }

        // Start the server-side GCD now, at cast start. This handler runs immediately on the
        // request (not on the 500ms server tick like execute_action), so the anti-double-cast
        // check lines up with the client's locally predicted GCD instead of lagging a whole tick.
        let started_cooldowns = if resolved_request.action_type == ActionType::Action
            && let Some(actor) = instance.find_actor_mut(*from_actor_id)
        {
            let mut game_data = game_data.lock();
            start_action_cooldowns(actor, &mut game_data, resolved_request.action_id)
        } else {
            Vec::new()
        };
        if !started_cooldowns.is_empty() {
            let mut network = network.lock();
            for cooldown in started_cooldowns {
                network.send_to_by_actor_id(
                    *from_actor_id,
                    FromServer::ActorControlSelf(ActorControlCategory::SetCooldownTimerMax {
                        cooldown_group: cooldown.cooldown_group,
                        action_id: cooldown.action_id,
                        duration_centisec: cooldown.duration_centisec,
                    }),
                    DestinationNetwork::ZoneClients,
                );
            }
        }

        // A cast bar (delay > 0) is interruptible by movement, *except* mounting — in current
        // retail you can move freely while summoning a mount without cancelling it.
        let interruptible =
            delay_milliseconds > 0 && resolved_request.action_type != ActionType::Mount;

        if delay_milliseconds == 0 {
            let from_id = *from_id;
            let from_actor_id = *from_actor_id;
            let request = resolved_request;
            drop(world);
            tokio::task::spawn(async move {
                tokio::time::sleep(INSTANT_ACTION_RESPONSE_DELAY).await;
                execute_action(
                    network,
                    data,
                    game_data,
                    lua,
                    from_id,
                    from_actor_id,
                    request,
                    ground_position,
                );
            });
            return true;
        }

        instance.insert_task(
            *from_id,
            *from_actor_id,
            Duration::from_millis(delay_milliseconds),
            QueuedTaskData::CastAction {
                request: resolved_request,
                interruptible,
                ground_position,
            },
        );

        return true;
    }
}

/// Executes an action, and returns a list of Tasks that must be executed by the client.
pub fn execute_action(
    network: Arc<Mutex<NetworkState>>,
    data: Arc<Mutex<WorldServer>>,
    game_data: Arc<Mutex<GameData>>,
    lua: Arc<Mutex<KawariLua>>,
    from_id: ClientId,
    from_actor_id: ObjectId,
    request: ActionRequest,
    ground_position: Option<kawari::common::Position>,
) {
    if reject_time_stopped_action(&data, &network, from_actor_id, &request) {
        return;
    }
    if request.action_type == ActionType::Mount {
        {
            let mut data = data.lock();
            let Some(instance) = data.find_actor_instance_mut(from_actor_id) else {
                return;
            };

            let Some(actor) = instance.find_actor_mut(from_actor_id) else {
                return;
            };

            let current_mount;
            {
                let common = actor.get_common_spawn_mut();
                common.current_mount = request.action_id as u16;
                common.mode = CharacterMode::Mounted;
                current_mount = common.current_mount;
            }

            let mut network = network.lock();
            network.send_to_by_actor_id(
                from_actor_id,
                FromServer::SetCurrentMount(current_mount),
                DestinationNetwork::ZoneClients,
            );
        }

        {
            let data = data.lock();
            let Some(instance) = data.find_actor_instance(from_actor_id) else {
                return;
            };
            let Some(actor) = instance.find_actor(from_actor_id) else {
                return;
            };

            let _ = execute_mount_action(network.clone(), from_actor_id, &request, actor, instance);
        }

        let mut data = data.lock();
        let Some(instance) = data.find_actor_instance_mut(from_actor_id) else {
            return;
        };
        let mut network = network.lock();
        let class_job = instance
            .find_actor(from_actor_id)
            .map(|actor| actor.get_common_spawn().class_job);
        if let Some(actors) = class_job.and_then(job_for).and_then(Job::persistent_actors) {
            actors.sync_pet_for_mount(&mut network, instance, from_actor_id);
        }
        return;
    }

    let mut resolved_request = request.clone();
    if request.action_type == ActionType::Action
        && super::limit_break::specification(request.action_id).is_some()
    {
        let mut world = data.lock();
        if let Some(instance) = world.find_actor_instance_mut(from_actor_id)
            && super::limit_break::execute(network.clone(), instance, from_actor_id, &request)
        {
            return;
        }
    }
    let mut lua_player = LuaPlayer {
        player_data: PlayerData::default(),
        status_effects: StatusEffects::default(),
        queued_tasks: Vec::new(),
        zone_data: LuaZone::default(),
        content_data: LuaContent::default(),
        base_parameters: BaseParameters::default(),
        combat_state: PlayerCombatState::default(),
        level: 0,
    };

    let (mut common_spawn, _combo_action_id, in_combo, remove_cooldowns, class_job) = {
        let data = data.lock();
        let Some(instance) = data.find_actor_instance(from_actor_id) else {
            return;
        };
        let Some(actor) = instance.find_actor(from_actor_id) else {
            return;
        };

        let NetworkedActor::Player {
            teleport_query,
            parameters,
            status_effects,
            combat_state,
            remove_cooldowns,
            last_combo_action,
            ..
        } = actor
        else {
            return;
        };

        lua_player.player_data.teleport_query = teleport_query.clone();
        lua_player.base_parameters = parameters.clone();
        lua_player.status_effects = status_effects.clone();
        lua_player.combat_state = combat_state.clone();
        lua_player.level = actor.get_common_spawn().level as u16;

        let combo_action_id = if resolved_request.action_type == ActionType::Action {
            let mut game_data = game_data.lock();
            game_data.get_combo_action(resolved_request.action_id)
        } else {
            0
        };

        (
            actor.get_common_spawn().clone(),
            combo_action_id,
            combo_action_id == *last_combo_action || job_for(actor.get_common_spawn().class_job).is_some_and(|j|j.grants_combo(resolved_request.action_id,combat_state)),
            *remove_cooldowns,
            actor.get_common_spawn().class_job,
        )
    };
    if class_job == astrologian::CLASSJOB_ASTROLOGIAN
        && resolved_request.action_type == ActionType::Action
        && astrologian::party_target_only(resolved_request.action_id)
        && !resolved_request.target.object_id.is_valid()
    {
        resolved_request.target.object_id = from_actor_id;
    }

    let effects_builder = {
        let data = data.lock();
        let Some(instance) = data.find_actor_instance(from_actor_id) else {
            return;
        };
        let Some(actor) = instance.find_actor(from_actor_id) else {
            return;
        };

        if white_mage::is_white_mage(class_job)
            && resolved_request.action_type == ActionType::Action
            && let NetworkedActor::Player {
                combat_state,
                status_effects,
                ..
            } = actor
            && (!white_mage::can_execute_white_mage_action(
                resolved_request.action_id,
                combat_state,
                status_effects,
                common_spawn.level,
            ) || !valid_job_target(
                class_job,
                resolved_request.action_id,
                instance,
                &network.lock(),
                from_actor_id,
                resolved_request.target.object_id,
            ))
        {
            return;
        }
        if resolved_request.action_type == ActionType::Action
            && let NetworkedActor::Player { combat_state, .. } = actor
            && let Some(job) = job_for(class_job)
            && (!job.can_execute(resolved_request.action_id, combat_state, common_spawn.level)
                || !valid_job_target(
                    class_job,
                    resolved_request.action_id,
                    instance,
                    &network.lock(),
                    from_actor_id,
                    resolved_request.target.object_id,
                ))
        {
            return;
        }

        match resolved_request.action_type {
            ActionType::None => None,
            ActionType::Action => {
                let native = if super::revival::is_raise(resolved_request.action_id) {
                    if !super::revival::valid_target(instance, from_actor_id, resolved_request.target.object_id, resolved_request.action_id) {
                        return;
                    }
                    Some(EffectsBuilder { effects: vec![super::revival::offer_effect()], ..Default::default() })
                } else if class_job == astrologian::CLASSJOB_ASTROLOGIAN {
                    let target = instance.find_actor(resolved_request.target.object_id);
                    let role = target
                        .and_then(NetworkedActor::common_spawn)
                        .and_then(|target| {
                            game_data
                                .lock()
                                .classjob_sheet
                                .row(u32::from(target.class_job))
                                .map(|row| row.Role)
                        })
                        .unwrap_or_default();
                    astrologian::action_effects(resolved_request.action_id, actor, target, role)
                } else if white_mage::is_white_mage(class_job) && resolved_request.action_id == 7571
                {
                    Some(EffectsBuilder {
                        effects: vec![TargetEffect(TargetEffectKind::AttractCustom1 {
                            speed: 12,
                            min_distance: 1,
                            unk: [0; 3],
                            distance: 30,
                        })],
                        ..Default::default()
                    })
                } else if class_job == pictomancer::CLASS_JOB {
                    pictomancer::action_effects(resolved_request.action_id, actor)
                } else if paladin::is_paladin(class_job) {
                    paladin::action_effects(resolved_request.action_id, actor, in_combo)
                } else {
                    job_for(class_job).and_then(|job| job.action_effects(
                        resolved_request.action_id, actor,
                        instance.find_actor(resolved_request.target.object_id), in_combo))
                };
                native.or_else(|| {
                    execute_normal_action(lua.clone(), &resolved_request, &mut lua_player, in_combo)
                })
            }
            ActionType::Item => execute_item_action(
                game_data.clone(),
                lua.clone(),
                &resolved_request,
                &mut lua_player,
            ),
            ActionType::Mount => execute_mount_action(
                network.clone(),
                from_actor_id,
                &resolved_request,
                actor,
                instance,
            ),
            _ => return,
        }
    };

    if let Some(mut effects_builder) = effects_builder {
        // Retail's Teleport (action 5) ActionEffect1 carries a single magic-61 effect holding the
        // destination TerritoryType (one populated effect slot). Kawari's Teleport Lua returns an
        // empty builder, so without this the result is malformed (no effects) and the teleport-out
        // animation never resolves — the caster stays stuck in the teleport pose. Resolve the
        // destination territory from the queued aetheryte and attach the effect to match retail.
        const TELEPORT_ACTION_ID: u32 = 5;
        if resolved_request.action_type == ActionType::Action && resolved_request.action_id == TELEPORT_ACTION_ID {
            let territory = {
                let mut game_data = game_data.lock();
                game_data
                    .get_aetheryte(
                        lua_player.player_data.teleport_query.aetheryte_id as u32,
                        false,
                    )
                    .map(|(_, zone)| zone)
                    .unwrap_or_default()
            };
            effects_builder
                .effects
                .push(TargetEffect(TargetEffectKind::Teleport {
                    unk: [0; 5],
                    territory,
                }));
        }

        let cleared_cooldown_groups;
        // 蝰蛇量谱由范围结算更新，只能在动作和状态发完后读取。
        let viper_action = class_job == viper::CLASS_JOB
            && resolved_request.action_type == ActionType::Action
            && viper::handles_action(resolved_request.action_id);
        // Unified per-job gauge send: `Some((gauge_class_job_id, gauge_data))` or `None`.
        let job_gauge_data;
        let bard_action_update;
        let lost_statuses: Vec<u16>;
        let black_mage_gauge_data;
        let black_mage_mp_gain;
        let black_mage_ground_object;
        let black_mage_action_update;
        let white_mage_gauge_data;
        let mut white_mage_bell_detonation = None;
        let white_mage_action_update;
        let (sheet_mp_cost, action_aspect) = if resolved_request.action_type == ActionType::Action {
            let mut game_data = game_data.lock();
            (
                job_adjusted_sheet_mp_cost(
                    &mut game_data,
                    class_job,
                    common_spawn.level,
                    resolved_request.action_id,
                ),
                game_data.get_action_aspect(resolved_request.action_id),
            )
        } else {
            (0, 0)
        };
        // Captured inside the data block below, used by the AoE fan-out further down.
        let damage_enmity: u64;
        let aoe_base_damage: u32;
        let aoe_damage_type: DamageType;
        let aoe_radius: f32;
        let consume_swiftcast: bool;
        let consume_triplecast: bool;
        let mut source_damage_modifiers: ActionDamageModifiers;
        // Base heal amount for WHM AoE heals, captured before per-target multipliers are applied.
        let mut white_mage_aoe_heal_base: Option<u32> = None;
        let mut white_mage_area_heals: Vec<(ObjectId, u32)> = Vec::new();
        let mut white_mage_offensive_area = None;
        // Whether this action summons a generic carbuncle; the spawn is deferred until after the
        // result packet so the client plays the summon animation before the pet appears.
        let mut summon_pet_after = false;
        let has_summoner_pet_transition = job_for(class_job)
            .and_then(Job::persistent_actors)
            .is_some_and(|actors| actors.has_pet_transition_for_action(resolved_request.action_id));

        {
            let mut data = data.lock();
            let Some(instance) = data.find_actor_instance_mut(from_actor_id) else {
                return;
            };

            if instance.duty_wipe.is_some() {
                return;
            }
            let native_hit = job_for(class_job).is_none_or(|job|
                job.hit_test(instance,from_actor_id,resolved_request.target.object_id,resolved_request.action_id));
            if !native_hit && let Some(job)=job_for(class_job) {job.filter_missed_effects(resolved_request.action_id,&mut effects_builder);}

            if resolved_request.action_type == ActionType::Action && super::revival::is_raise(resolved_request.action_id)
                && !super::revival::valid_target(instance, from_actor_id, resolved_request.target.object_id, resolved_request.action_id)
            {
                return;
            }

            // BLM rewrites the sheet MP cost with its elemental stance rules, mirroring the
            // request-time check in resolve_player_action_id (AF doubles fire cost unless an
            // Umbral Heart pays, ice/fire are free in the opposite stance, Flare and Despair
            // consume all MP, Firestarter makes Fire III free).
            let action_mp_cost = if resolved_request.action_type == ActionType::Action
                && black_mage::is_black_mage(class_job)
                && let Some(actor) = instance.find_actor(from_actor_id)
            {
                let common = actor.get_common_spawn();
                let NetworkedActor::Player { combat_state, .. } = actor else {
                    return;
                };
                black_mage::effective_mp_cost(
                    &combat_state.black_mage,
                    resolved_request.action_id,
                    sheet_mp_cost,
                    action_aspect,
                    u32::from(common.resource_points),
                    actor_has_status(actor, black_mage::STATUS_FIRESTARTER),
                )
            } else if resolved_request.action_type == ActionType::Action
                && white_mage::is_white_mage(class_job)
                && let Some(actor) = instance.find_actor(from_actor_id)
            {
                white_mage::effective_mp_cost(
                    resolved_request.action_id,
                    sheet_mp_cost,
                    actor_has_status(actor, white_mage::STATUS_FREECURE),
                    actor_has_status(actor, white_mage::STATUS_THIN_AIR),
                )
            } else {
                sheet_mp_cost
            };

            let action_mp_cost=job_for(class_job).and_then(|job|
                instance.find_actor(from_actor_id).and_then(|actor|
                    job.mp_cost(resolved_request.action_id,actor,action_mp_cost))).unwrap_or(action_mp_cost);
            if action_mp_cost > 0 {
                let Some(actor) = instance.find_actor_mut(from_actor_id) else {
                    return;
                };
                let common = actor.get_common_spawn_mut();
                if action_mp_cost > u32::from(common.resource_points) {
                    tracing::warn!(
                        ?from_actor_id,
                        action_id = resolved_request.action_id,
                        current_mp = common.resource_points,
                        action_mp_cost,
                        "Skipped action execution because the actor no longer has enough MP",
                    );
                    return;
                }
                common.resource_points -= action_mp_cost as u16;
                common_spawn.resource_points = common.resource_points;
            }

            if resolved_request.action_type == ActionType::Action && super::revival::is_raise(resolved_request.action_id) {
                if !super::revival::offer(instance, from_actor_id, resolved_request.target.object_id, resolved_request.action_id, std::time::Instant::now()) {
                    return;
                }
            }

            // 神圣与法令以施术者为中心，只攻击敌方演员，不能把自身或选中队友作为伤害主目标。
            if resolved_request.action_type == ActionType::Action && white_mage::is_white_mage(class_job)
                && matches!(resolved_request.action_id, 139 | 25860 | 3571)
            {
                let mut result = area::AreaResult::new(common_spawn.position);
                let potency = match resolved_request.action_id {
                    139 => 140,
                    25860 => 150,
                    _ => 400,
                };
                let radius = game_data
                    .lock()
                    .get_action_effect_range(resolved_request.action_id)
                    as f32;
                let reserve = if resolved_request.action_id == 3571 {
                    area::party_in_range(
                        &network.lock(),
                        instance,
                        from_actor_id,
                        common_spawn.position.0,
                        15.0,
                    )
                    .len()
                } else {
                    0
                };
                result.apply_damage_up_to(
                    instance,
                    from_actor_id,
                    &lua_player.base_parameters,
                    area::AreaDamage {
                        action: resolved_request.action_id,
                        potency,
                        falloff: 0,
                        radius,
                        damage_type: DamageType::Magic,
                    },
                    MAX_AOE_TARGETS.saturating_sub(reserve),
                );
                if resolved_request.action_id != 3571 {
                    for (target, row) in &mut result.targets {
                        if matches!(row[0].0, TargetEffectKind::Damage { .. }) {
                            if let Some(status) = instance
                                .find_actor_mut(target.object_id)
                                .and_then(|a| a.status_effects_mut())
                            {
                                status.add_with_source(2, 0, 4.0, from_actor_id);
                            }
                            row[1] = TargetEffect(TargetEffectKind::GainEffect {
                                unk1: 0,
                                unk2: 0,
                                param: 0,
                                unk3: 0,
                                effect_id: 2,
                                duration: 4.0,
                            });
                        }
                    }
                }
                for (target, _) in &result.targets {
                    update_actor_hp_mp(network.clone(), instance, target.object_id);
                }
                effects_builder.effects.retain(|effect| {
                    !matches!(
                        effect.0,
                        TargetEffectKind::Damage { .. }
                            | TargetEffectKind::GainEffect { effect_id: 2, .. }
                    )
                });
                white_mage_offensive_area = Some(result);
            }
            if let Some(actor) = instance.find_actor_mut(resolved_request.target.object_id)
                && let NetworkedActor::Npc {
                    currently_invulnerable,
                    ..
                } = actor
                && *currently_invulnerable
            {
                effects_builder.effects = effects_builder
                    .effects
                    .iter()
                    .map(|effect| match effect.0 {
                        TargetEffectKind::Damage { .. } => {
                            TargetEffect(TargetEffectKind::Invincible {})
                        }
                        _ => *effect,
                    })
                    .collect();
            }

            let combo_sequence = if !(paladin::is_paladin(class_job)
                && paladin::preserves_combo(resolved_request.action_id))
                && !job_for(class_job).is_some_and(|job| job.preserves_combo(resolved_request.action_id))
                && let Some(actor) = instance.find_actor_mut(from_actor_id)
            {
                if let NetworkedActor::Player {
                    last_combo_action,
                    combo_sequence,
                    ..
                } = actor
                {
                    let sequence = *combo_sequence;
                    if in_combo {
                        *combo_sequence = combo_sequence.saturating_add(1);
                    } else {
                        *combo_sequence = 0;
                    }
                    *last_combo_action = job_for(class_job).map_or(resolved_request.action_id as u16, |job|job.combo_action_id(resolved_request.action_id));
                    Some(sequence)
                } else {
                    None
                }
            } else {
                None
            };

            if let Some(sequence) = combo_sequence {
                instance.retain_tasks(|task| {
                    !(task.from_actor_id == from_actor_id
                        && matches!(task.data, QueuedTaskData::ResetCombo))
                });

                instance.insert_task(
                    from_id,
                    from_actor_id,
                    COMBO_TIMEOUT,
                    QueuedTaskData::ResetCombo,
                );

                effects_builder
                    .effects
                    .push(TargetEffect(TargetEffectKind::ExecuteCombo {
                        sequence,
                        unk2: 0,
                        unk3: 0,
                        unk4: 0,
                        unk5: 128,
                        action_id: job_for(class_job).map_or(resolved_request.action_id as u16, |job|job.combo_action_id(resolved_request.action_id)),
                    }));
            }

            if let Some(actors) = job_for(class_job).and_then(Job::persistent_actors) {
                actors.augment_action_result_effects(
                    resolved_request.action_id,
                    &mut effects_builder.effects,
                );
            }

            // Capture the base (pre-roll) damage and AoE radius before the loop below rolls the
            // primary target's damage in place, so we can fan the hit out to nearby enemies after.
            (aoe_base_damage, aoe_damage_type) = effects_builder
                .effects
                .iter()
                .find_map(|effect| match effect.0 {
                    TargetEffectKind::Damage {
                        amount,
                        damage_type,
                        ..
                    } => Some((amount, damage_type)),
                    _ => None,
                })
                .unwrap_or((0, DamageType::Physical));
            aoe_radius = if resolved_request.action_type == ActionType::Action {
                let mut game_data = game_data.lock();
                let cast_type = game_data.get_action_cast_type(resolved_request.action_id);
                let effect_range = game_data.get_action_effect_range(resolved_request.action_id);
                // cast_type 1 = single target. Everything else with a radius is some AoE shape; we
                // approximate them all as a circle around the primary target for now.
                if cast_type != 1 && effect_range > 0 {
                    f32::from(effect_range)
                } else {
                    0.0
                }
            } else {
                0.0
            };
            let cast_buff_eligible = {
                let mut game_data = game_data.lock();
                resolved_request.action_type == ActionType::Action
                    && is_spell_action(&mut game_data, resolved_request.action_id)
                    && game_data
                        .get_casttime(resolved_request.action_id)
                        .unwrap_or_default()
                        > 0
                    && !instance
                        .find_actor(from_actor_id)
                        .is_some_and(|a| pictomancer::instant(a, resolved_request.action_id))
                    && !(class_job == astrologian::CLASSJOB_ASTROLOGIAN
                        && game_data
                            .get_casttime(resolved_request.action_id)
                            .unwrap_or_default()
                            <= 25
                        && instance
                            .find_actor(from_actor_id)
                            .is_some_and(astrologian::has_lightspeed))
                    && !(paladin::is_paladin(class_job)
                        && instance.find_actor(from_actor_id).is_some_and(|actor| {
                            paladin::instant_cast(actor, resolved_request.action_id)
                        }))
                    && !(black_mage::is_black_mage(class_job)
                        && instance.find_actor(from_actor_id).is_some_and(|actor| {
                            black_mage::is_instant_without_cast_buff(
                                resolved_request.action_id,
                                actor.get_common_spawn().level,
                                actor_has_status(actor, black_mage::STATUS_FIRESTARTER),
                            )
                        }))
            };
            consume_swiftcast = cast_buff_eligible
                && !instance.find_actor(from_actor_id).is_some_and(|a|class_job==35&&super::jobs::red_mage::acceleration(a,resolved_request.action_id))
                && !instance.find_actor(from_actor_id).is_some_and(|a|class_job==39&&job_for(39).and_then(|j|j.cast_100ms(resolved_request.action_id,a))==Some(0))
                && instance
                    .find_actor(from_actor_id)
                    .is_some_and(|actor| actor_has_status(actor, STATUS_SWIFTCAST));
            consume_triplecast = cast_buff_eligible
                && !consume_swiftcast
                && black_mage::is_black_mage(class_job)
                && instance.find_actor(from_actor_id).is_some_and(|actor| {
                    matches!(actor, NetworkedActor::Player { combat_state, .. } if combat_state.black_mage.has_triplecast())
                });
            source_damage_modifiers = action_damage_modifiers(instance.find_actor(from_actor_id));
            source_damage_modifiers.source_actor_id=Some(from_actor_id);
            source_damage_modifiers.action_id = resolved_request.action_id;
            let enmity_multiplier = instance
                .find_actor(from_actor_id)
                .map_or(1, super::enmity::stance);
            damage_enmity = enmity_multiplier * super::enmity::action_multiplier(resolved_request.action_id);
            // BLM elemental stance multiplier (AF boosts fire / weakens ice, UI weakens fire;
            // also rolls Scathe's 20% double damage).
            if black_mage::is_black_mage(class_job)
                && let Some(NetworkedActor::Player { combat_state, .. }) =
                    instance.find_actor(from_actor_id)
            {
                source_damage_modifiers.black_mage_damage_percent =
                    black_mage::element_damage_percent(
                        &combat_state.black_mage,
                        resolved_request.action_id,
                        action_aspect,
                        common_spawn.level,
                    );
            }

            if class_job == pictomancer::CLASS_JOB
                && matches!(resolved_request.action_id, 34678..=34680)
                || instance.find_actor(from_actor_id).is_some_and(|actor|
                    job_for(class_job).is_some_and(|job| job.forced_critical_direct(resolved_request.action_id, actor)))
            {
                source_damage_modifiers.roll.force_critical = true;
                source_damage_modifiers.roll.force_direct_hit = true;
            }
            for effect in &mut effects_builder.effects {
                match &mut effect.0 {
                    TargetEffectKind::Damage {
                        amount,
                        damage_kind,
                        damage_type,
                        damage_element,
                        ..
                    } => {
                        // Roll crit/direct-hit/variance from the attacker's stats, and tell the
                        // client the resulting hit severity so it shows the right number style.
                        let base_amount = source_damage_modifiers.apply_base_damage(*amount);
                        let (rolled, kind) = lua_player
                            .base_parameters
                            .roll_damage_with_modifiers(base_amount, source_damage_modifiers.against_target(instance.find_actor(resolved_request.target.object_id)).roll);
                        *amount = apply_target_player_mitigation(
                            rolled,
                            instance.find_actor(resolved_request.target.object_id),
                            *damage_type,
                        );
                        *damage_kind = kind;

                        if let Some(actor) =
                            instance.find_actor_mut(resolved_request.target.object_id)
                            && let Some(hate_list) = actor.npc_hate_list_mut()
                        {
                            super::enmity::add(hate_list, from_actor_id, u64::from(*amount) * damage_enmity);
                        }

                        let Some(actor) =
                            instance.find_actor_mut(resolved_request.target.object_id)
                        else {
                            return;
                        };
                        actor.apply_damage(*amount);
                        if *amount > 0
                            && paladin::uses_native_auto_attack(class_job)
                            && matches!(actor, NetworkedActor::Npc { .. })
                            && let Some(caster) = instance.find_actor_mut(from_actor_id)
                        {
                            paladin::engage_auto_attack(caster, resolved_request.target.object_id);
                        }
                        super::director::notify_attack_hit(
                            instance,
                            from_actor_id,
                            resolved_request.target.object_id,
                            *amount,
                        );

                        if resolved_request.action_type == ActionType::Action {
                            *damage_element = game_data.lock().get_action_damage_element(resolved_request.action_id);
                        }
                    }
                    TargetEffectKind::Heal { amount, unk1 } => {
                        let heal_target = if unk1[4] & EFFECT_FLAG_AT_SOURCE != 0
                            || !resolved_request.target.object_id.is_valid()
                        {
                            from_actor_id
                        } else {
                            resolved_request.target.object_id
                        };

                        // Capture the unmultiplied base for WHM AoE heals so secondary targets can
                        // have their own incoming-heal multipliers applied.
                        if white_mage::is_white_mage(class_job)
                            && white_mage::aoe_heal_profile(resolved_request.action_id).is_some()
                        {
                            white_mage_aoe_heal_base = Some(*amount);
                            continue; // 所有友方统一结算一次，避免主目标被单体与范围路径重复治疗。
                        }

                        // Apply WHM healing multipliers (Temperance self outgoing, Asylum
                        // incoming) to direct heals before restoring HP.
                        let heal_multiplier = white_mage::outgoing_heal_multiplier(
                            instance.find_actor(from_actor_id),
                            resolved_request.action_id,
                        ) * white_mage::incoming_heal_multiplier(
                            instance.find_actor(heal_target),
                        );
                        *amount = ((*amount as f64) * heal_multiplier) as u32;

                        if let Some(actor) = instance.find_actor_mut(heal_target) {
                            if actor.get_common_spawn().health_points == 0 { *amount = 0; }
                            actor.apply_heal(*amount);
                            super::enmity::healing(instance, from_actor_id, heal_target, *amount);
                        }
                    }
                    TargetEffectKind::MpGain { params, amount } => {
                        let recipient = if params[4] & EFFECT_FLAG_AT_SOURCE != 0
                            || !resolved_request.target.object_id.is_valid()
                        {
                            from_actor_id
                        } else {
                            resolved_request.target.object_id
                        };
                        if let Some(actor) = instance.find_actor_mut(recipient) {
                            let common = actor.get_common_spawn_mut();
                            common.resource_points = common
                                .resource_points
                                .saturating_add(*amount)
                                .min(common.max_resource_points);
                        }
                    }
                    TargetEffectKind::InterruptAction {} => {
                        instance.cancel_actor_tasks(resolved_request.target.object_id);
                    }
                    TargetEffectKind::SummonPet { .. } => {
                        // Defer the actual pet spawn until *after* the result packet is sent, so the
                        // client receives the SummonPet effect (which plays the summon gesture/VFX)
                        // before the pet actor appears. Spawning here would pop the pet in with no
                        // animation. Egi-II summons use the same wire effect but are handled by
                        // the elemental primal transition path below, not the generic carbuncle
                        // spawn path.
                        summon_pet_after =
                            !summoner::is_elemental_primal_summon(resolved_request.action_id);
                    }
                    _ => {}
                }
            }

            // WHM-specific fan-outs and special-case actions that Lua cannot resolve on its own
            // (party-wide heals/buffs, Raise, Benediction).
            if white_mage::is_white_mage(class_job) || resolved_request.action_id == 7568 {
                if resolved_request.action_id == 7568 {
                    let dispel = instance
                        .find_actor(resolved_request.target.object_id)
                        .and_then(|a| a.status_effects())
                        .and_then(|statuses| {
                            statuses.data().into_iter().find(|s| {
                                game_data
                                    .lock()
                                    .status_sheet
                                    .row(s.effect_id as u32)
                                    .is_some_and(|row| row.CanDispel && row.StatusCategory == 2)
                            })
                        });
                    if let Some(status) = dispel {
                        super::effect::remove_source_with_reason(
                            &network,
                            instance,
                            resolved_request.target.object_id,
                            status.effect_id,
                            status.source_actor_id,
                            "Dispelled",
                        );
                        effects_builder
                            .effects
                            .push(TargetEffect(TargetEffectKind::Unknown {
                                magic: 16,
                                param0: status.param as u8,
                                param1: (status.param >> 8) as u8,
                                param2: 0,
                                param3: 0,
                                param4: 0,
                                value: status.effect_id,
                            }));
                    }
                }
                if let Some((radius, centered_on_caster)) =
                    white_mage::aoe_heal_profile(resolved_request.action_id)
                {
                    if let Some(base_amount) = white_mage_aoe_heal_base {
                        let center_actor_id = if centered_on_caster {
                            from_actor_id
                        } else {
                            resolved_request.target.object_id
                        };
                        let center = instance
                            .find_actor(center_actor_id)
                            .map(|actor| actor.position().0)
                            .unwrap_or_default();
                        let outgoing_multiplier = white_mage::outgoing_heal_multiplier(
                            instance.find_actor(from_actor_id),
                            resolved_request.action_id,
                        );
                        let healed = {
                            let network_guard = network.lock();
                            white_mage::fan_out_aoe_heal(
                                &network_guard,
                                instance,
                                from_actor_id,
                                resolved_request.action_id,
                                center,
                                radius,
                                base_amount,
                                outgoing_multiplier,
                            )
                        };
                        white_mage_area_heals = healed;
                        for &(member_id, _) in &white_mage_area_heals {
                            if member_id != resolved_request.target.object_id {
                                update_actor_hp_mp(network.clone(), instance, member_id);
                            }
                        }
                    }
                }

                if let Some((radius, status_id, duration, param)) =
                    white_mage::party_buff_profile(resolved_request.action_id)
                {
                    let center = instance
                        .find_actor(from_actor_id)
                        .map(|actor| actor.position().0)
                        .unwrap_or_default();
                    let buffed = {
                        let network_guard = network.lock();
                        white_mage::fan_out_party_status(
                            &network_guard,
                            instance,
                            from_actor_id,
                            center,
                            radius,
                            status_id,
                            param,
                            duration,
                        )
                    };
                    for member_id in buffed {
                        send_dirty_status_effects(network.clone(), instance, member_id);
                    }
                }

                if let Some(radius) = white_mage::divine_caress_radius(resolved_request.action_id) {
                    let center = instance
                        .find_actor(from_actor_id)
                        .map(|actor| actor.position().0)
                        .unwrap_or_default();
                    let buffed = {
                        let network_guard = network.lock();
                        white_mage::fan_out_divine_caress(
                            &network_guard,
                            instance,
                            from_actor_id,
                            center,
                            radius,
                            &lua_player.base_parameters,
                        )
                    };
                    for member_id in buffed {
                        send_dirty_status_effects(network.clone(), instance, member_id);
                    }
                }

                if resolved_request.action_id == white_mage::ACTION_BENEDICTION {
                    if let Some(actor) = instance.find_actor_mut(resolved_request.target.object_id)
                    {
                        let max_hp = actor.get_common_spawn().max_health_points;
                        if actor.get_common_spawn().health_points > 0 {
                            actor.get_common_spawn_mut().health_points = max_hp;
                            effects_builder
                                .effects
                                .push(TargetEffect(TargetEffectKind::Heal {
                                    unk1: [0; 5],
                                    amount: max_hp,
                                }));
                        }
                    }
                }
            }

            // Resolve server-side enmity instructions (provoke / flat enmity / transfers) now
            // that the action's target is known.
            for enmity_action in &effects_builder.enmity_actions {
                match enmity_action {
                    EnmityAction::Add { amount } => {
                        if let Some(actor) =
                            instance.find_actor_mut(resolved_request.target.object_id)
                            && let Some(hate_list) = actor.npc_hate_list_mut()
                        {
                            crate::server::enmity::add(hate_list, from_actor_id, u64::from(*amount) * enmity_multiplier);
                        }
                    }
                    EnmityAction::Provoke => {
                        if let Some(actor) =
                            instance.find_actor_mut(resolved_request.target.object_id)
                            && let Some(hate_list) = actor.npc_hate_list_mut()
                        {
                            let bonus = lua_player.base_parameters.calc_physical_damage(super::enmity::PROVOKE_POTENCY);
                            super::enmity::provoke(hate_list, from_actor_id, u64::from(bonus) * enmity_multiplier);
                        }
                    }
                    EnmityAction::Transfer { percent } => {
                        let target = resolved_request.target.object_id;
                        if valid_job_target(class_job, 7537, instance, &network.lock(), from_actor_id, target) {
                            for actor in instance.actors.values_mut() {
                                if let Some(table) = actor.npc_hate_list_mut() {
                                    super::enmity::transfer(table, from_actor_id, target, *percent);
                                }
                            }
                        }
                    }
                }
            }

            // Apply the gauge changes the action requested (e.g. Necrotize spending Aetherflow),
            // before the gauge is rebuilt below so the change is reflected immediately.
            if !effects_builder.gauge_actions.is_empty()
                && let Some(NetworkedActor::Player { combat_state, .. }) =
                    instance.find_actor_mut(from_actor_id)
            {
                if let Some(job) = job_for(class_job) {
                    for gauge_action in &effects_builder.gauge_actions {
                        job.apply_gauge_action(combat_state, gauge_action);
                    }
                }
            }

            // Register any DoT/HoT ticks the action applied. The status itself was already added to
            // the wire effects (as a normal gain_effect); here we attach the per-tick potency so the
            // 3-second regen tick (see server_logic_tick) can resolve damage/healing each tick.
            for tick_action in &effects_builder.tick_actions {
                let healing_multiplier = white_mage::outgoing_heal_multiplier(
                    instance.find_actor(from_actor_id),
                    resolved_request.action_id,
                );
                if white_mage::is_white_mage(class_job)
                    && matches!(tick_action.kind, TickKind::Heal)
                    && white_mage::aoe_heal_profile(resolved_request.action_id).is_some()
                {
                    for &(member, _) in &white_mage_area_heals {
                        if let Some(status) = instance
                            .find_actor_mut(member)
                            .and_then(|a| a.status_effects_mut())
                        {
                            status.add_tick(
                                tick_action.effect_id,
                                tick_action.param,
                                tick_action.duration,
                                TickEffectKind::Heal,
                                tick_action.potency,
                                None,
                                from_actor_id,
                            );
                            status.snapshot_healing_multiplier(
                                tick_action.effect_id,
                                from_actor_id,
                                healing_multiplier,
                            );
                        }
                    }
                    continue;
                }
                let tick_target = if tick_action.on_self {
                    from_actor_id
                } else {
                    resolved_request.target.object_id
                };
                let kind = match tick_action.kind {
                    TickKind::DamageMagic => TickEffectKind::DamageMagic,
                    TickKind::DamagePhysical => TickEffectKind::DamagePhysical,
                    TickKind::Heal => TickEffectKind::Heal,
                    TickKind::RestoreMp => TickEffectKind::RestoreMp,
                };
                let damage_snapshot = match tick_action.kind {
                    TickKind::DamageMagic => {
                        let base_amount = lua_player
                            .base_parameters
                            .calc_magical_damage(tick_action.potency as u32);
                        Some(TickDamageSnapshot {
                            base_amount: source_damage_modifiers.snapshot_base_damage(base_amount),
                            roll_modifiers: source_damage_modifiers.against_target(instance.find_actor(tick_target)).roll,
                        })
                    }
                    TickKind::DamagePhysical => {
                        let base_amount = lua_player
                            .base_parameters
                            .calc_physical_damage(tick_action.potency as u32);
                        Some(TickDamageSnapshot {
                            base_amount: source_damage_modifiers.snapshot_base_damage(base_amount),
                            roll_modifiers: source_damage_modifiers.against_target(instance.find_actor(tick_target)).roll,
                        })
                    }
                    TickKind::Heal | TickKind::RestoreMp => None,
                };
                if let Some(actor) = instance.find_actor_mut(tick_target)
                    && let Some(status_effects) = actor.status_effects_mut()
                {
                    status_effects.add_tick(
                        tick_action.effect_id,
                        tick_action.param,
                        tick_action.duration,
                        kind,
                        tick_action.potency,
                        damage_snapshot,
                        from_actor_id,
                    );
                    status_effects.snapshot_healing_multiplier(
                        tick_action.effect_id,
                        from_actor_id,
                        healing_multiplier,
                    );
                }

            }

            // The action's LoseEffect statuses that the caster really holds, sampled BEFORE the
            // job modules below can consume them. See `lost_statuses` use further down.
            lost_statuses =
                collect_held_lost_statuses(instance, from_actor_id, &effects_builder.effects);

            // Register damage barriers requested by the action. The status itself is also sent as a
            // normal gain effect, but the absorb pool lives server-side and is consumed on damage.
            for barrier_action in &effects_builder.barrier_actions {
                let barrier_target = if barrier_action.on_self {
                    from_actor_id
                } else {
                    resolved_request.target.object_id
                };
                if let Some(actor) = instance.find_actor_mut(barrier_target) {
                    let max_health_points = actor.get_common_spawn().max_health_points;
                    if let Some(status_effects) = actor.status_effects_mut() {
                        status_effects.add_barrier(
                            barrier_action.effect_id,
                            barrier_action.param,
                            barrier_action.duration,
                            barrier_action.amount,
                            from_actor_id,
                            max_health_points,
                        );
                    }
                }
            }

            job_gauge_data = if resolved_request.action_type == ActionType::Action
                && let Some(job) = job_for(class_job)
                && let Some(actor) = instance.find_actor_mut(from_actor_id)
            {
                if paladin::is_paladin(class_job) && in_combo {
                    paladin::apply_combo_proc(actor, resolved_request.action_id);
                }
                if in_combo && native_hit { job.after_combo(resolved_request.action_id, actor, from_actor_id); }
                bard_action_update =
                    job.update_state_after_result(resolved_request.action_id, actor, from_actor_id,native_hit);
                let level = actor.get_common_spawn().level;
                if !viper_action
                    && ((class_job != astrologian::CLASSJOB_ASTROLOGIAN
                        && !paladin::is_paladin(class_job))
                        || bard_action_update.changed)
                    && let NetworkedActor::Player { combat_state, .. } = actor
                {
                    job.build_gauge_data(combat_state, level)
                        .map(|data| (job.gauge_class_job_id(class_job), data,job.build_gauge_extra(combat_state,level)))
                } else {
                    None
                }
            } else {
                bard_action_update = JobActionUpdate::default();
                None
            };

            // Party raid-buff propagation (Battle Voice / Radiant Finale). Runs after the bard
            // state update (which computed the coda bonus) and before the grant routing consumes
            // status_grants. Coda bonus is 0 for Battle Voice, harmless.
            let coda_bonus = if let Some(NetworkedActor::Player { combat_state, .. }) =
                instance.find_actor(from_actor_id)
            {
                combat_state.bard.radiant_finale_damage_bonus_percent
            } else {
                0
            };
            if let Some((status_id, param, duration)) = job_for(class_job)
                .and_then(|job| job.party_buff_for_action(resolved_request.action_id, coda_bonus))
            {
                // Radiant Finale only: stamp the coda bonus onto the caster's own GainEffectSelf
                // entry so the param-based read-site scales the caster too. Battle Voice's self
                // entry already has param 0, so guarding on the RF status id leaves it untouched.
                if status_id == STATUS_RADIANT_FINALE {
                    for effect in &mut effects_builder.effects {
                        if let TargetEffectKind::GainEffectSelf {
                            effect_id,
                            param: self_param,
                            ..
                        } = &mut effect.0
                            && *effect_id == status_id
                        {
                            *self_param = param;
                        }
                    }
                }
                // Every Player present in the caster's instance is a candidate recipient.
                let instance_player_ids: std::collections::HashSet<ObjectId> = instance
                    .actors
                    .iter()
                    .filter(|(_, actor)| matches!(actor, NetworkedActor::Player { .. }))
                    .map(|(id, _)| *id)
                    .collect();
                // Snapshot the party members in a SHORT network-lock scope; do not hold the lock
                // across the push loop (matches the party.rs broadcast helpers' discipline).
                let member_ids: Vec<ObjectId> = {
                    let network = network.lock();
                    crate::server::party::get_party_id_from_actor_id(&network, from_actor_id)
                        .and_then(|id| network.parties.get(&id))
                        .map(|party| party.members.iter().map(|m| m.actor_id).collect())
                        .unwrap_or_default()
                };
                for recipient in
                    party_player_recipients(from_actor_id, &member_ids, &instance_player_ids)
                {
                    effects_builder.status_grants.push(StatusGrant {
                        recipient,
                        effect_id: status_id,
                        param,
                        duration,
                    });
                }
            }

            black_mage_gauge_data = if resolved_request.action_type == ActionType::Action
                && black_mage::is_black_mage(class_job)
                && let Some(actor) = instance.find_actor_mut(from_actor_id)
            {
                let landed_damage = effects_builder
                    .effects
                    .iter()
                    .any(|effect| matches!(effect.0, TargetEffectKind::Damage { .. }));
                let action_update = black_mage::update_black_mage_state_after_action(
                    resolved_request.action_id,
                    actor,
                    from_actor_id,
                    action_mp_cost,
                    action_aspect,
                    landed_damage,
                );
                let level = actor.get_common_spawn().level;
                let gauge_data = if action_update.changed
                    && let NetworkedActor::Player { combat_state, .. } = actor
                {
                    Some(black_mage::build_black_mage_gauge_data(combat_state, level))
                } else {
                    None
                };
                black_mage_action_update = action_update;
                gauge_data
            } else {
                black_mage_action_update = black_mage::BlackMageActionUpdate::default();
                None
            };
            black_mage_mp_gain = (black_mage_action_update.mp_restored > 0).then(|| {
                let mut params = [0; 5];
                if resolved_request.target.object_id != from_actor_id
                    || resolved_request.action_id != black_mage::ACTION_MANAFONT
                {
                    params[4] = EFFECT_FLAG_AT_SOURCE;
                }
                TargetEffect(TargetEffectKind::MpGain {
                    params,
                    amount: black_mage_action_update.mp_restored,
                })
            });

            white_mage_gauge_data = if white_mage::is_white_mage(class_job) {
                // 先取走旧铃状态；技能确认包之后再发送召唤物治疗与消失演出。
                if matches!(
                    resolved_request.action_id,
                    white_mage::ACTION_LITURGY_OF_THE_BELL
                        | white_mage::ACTION_LITURGY_OF_THE_BELL_DETONATE
                ) {
                    white_mage_bell_detonation = instance
                        .find_actor_mut(from_actor_id)
                        .and_then(white_mage::take_bell_detonation);
                }

                let gauge_data = if let Some(actor) = instance.find_actor_mut(from_actor_id) {
                    let action_update = white_mage::update_white_mage_state_after_action(
                        resolved_request.action_id,
                        actor,
                        from_actor_id,
                        sheet_mp_cost,
                        ground_position,
                    );
                    let level = actor.get_common_spawn().level;
                    let gauge_data = if let NetworkedActor::Player { combat_state, .. } = actor {
                        Some(white_mage::build_white_mage_gauge_data(combat_state, level))
                    } else {
                        None
                    };
                    white_mage_action_update = action_update;
                    gauge_data
                } else {
                    white_mage_action_update = white_mage::WhiteMageActionUpdate::default();
                    None
                };

                gauge_data
            } else {
                white_mage_action_update = white_mage::WhiteMageActionUpdate::default();
                None
            };

            // Thunder DoTs are mutually exclusive per caster and target ("自身对目标附加的雷系
            // 魔法持续伤害效果同时只能存在一种"): a new thunder DoT drops all the others.
            if black_mage::thunder_dot_status(resolved_request.action_id).is_some()
                && let Some(target) = instance.find_actor_mut(resolved_request.target.object_id)
                && let Some(status_effects) = target.status_effects_mut()
            {
                let new_dot = black_mage::thunder_dot_status(resolved_request.action_id).unwrap();
                for dot in black_mage::THUNDER_DOT_STATUSES {
                    if dot != new_dot {
                        status_effects.remove(dot);
                    }
                }
            }

            black_mage_ground_object = if black_mage::is_black_mage(class_job)
                && resolved_request.action_type == ActionType::Action
            {
                black_mage::register_ley_lines_after_action(
                    network.clone(),
                    instance,
                    from_actor_id,
                    resolved_request.action_id,
                    ground_position,
                )
            } else {
                None
            };

            if remove_cooldowns && resolved_request.action_type == ActionType::Action {
                if let Some(actor) = instance.find_actor_mut(from_actor_id) {
                    let mut game_data = game_data.lock();
                    cleared_cooldown_groups =
                        clear_action_cooldowns(actor, &mut game_data, resolved_request.action_id);
                } else {
                    cleared_cooldown_groups = Vec::new();
                }
            } else {
                // Normal cooldowns are started at cast start in handle_action_messages (which runs
                // immediately), not here on the 500ms tick, so they stay aligned with the client.
                cleared_cooldown_groups = Vec::new();
            }

            update_actor_hp_mp(network.clone(), instance, resolved_request.target.object_id);
            if from_actor_id != resolved_request.target.object_id
                && (action_mp_cost > 0
                    || black_mage_action_update.mp_restored > 0
                    || effects_builder
                        .effects
                        .iter()
                        .any(|effect| matches!(effect.0, TargetEffectKind::MpGain { .. }))
                    || effects_builder.effects.iter().any(|effect| {
                        matches!(effect.0,
                        TargetEffectKind::Heal { unk1, .. } if unk1[4] & EFFECT_FLAG_AT_SOURCE != 0)
                    })
                    || white_mage_action_update.mp_changed)
            {
                update_actor_hp_mp(network.clone(), instance, from_actor_id);
            }
            if let Some(actors) = job_for(class_job).and_then(Job::persistent_actors) {
                actors.register_lingering_aoe_after_action(
                    instance,
                    from_actor_id,
                    resolved_request.action_id,
                    resolved_request.target.object_id,
                );
            }
            if consume_swiftcast {
                remove_status_from_actor_instance(instance, from_actor_id, STATUS_SWIFTCAST);
            }
            if consume_triplecast && let Some(actor) = instance.find_actor_mut(from_actor_id) {
                black_mage::consume_triplecast_stack(actor, from_actor_id);
            }
            send_dirty_status_effects(network.clone(), instance, from_actor_id);
        }

        {
            let mut network = network.lock();

            // Only the remove-cooldowns cheat pushes explicit cooldown packets; normal GCDs are
            // predicted client-side (see start_action_cooldowns), so we don't echo them back.
            for cooldown_group in cleared_cooldown_groups {
                network.send_to_by_actor_id(
                    from_actor_id,
                    FromServer::ActorControlSelf(ActorControlCategory::SetCooldownTimer {
                        cooldown_group,
                        elapsed_centisec: 0,
                        total_centisec: 0,
                    }),
                    DestinationNetwork::ZoneClients,
                );
            }

            if let Some(cooldown_update) = bard_action_update.cooldown_update {
                network.send_to_by_actor_id(
                    from_actor_id,
                    FromServer::ActorControlSelf(ActorControlCategory::IncrementRecast {
                        cooldown_group: cooldown_update.cooldown_group,
                        delta_time_centisec: cooldown_update.delta_centisec,
                    }),
                    DestinationNetwork::ZoneClients,
                );
            }
        }

        if has_summoner_pet_transition
            && let Some(actors) = job_for(class_job).and_then(Job::persistent_actors)
        {
            let mut data = data.lock();
            let Some(instance) = data.find_actor_instance_mut(from_actor_id) else {
                return;
            };
            let mut network = network.lock();
            actors.prepare_pet_transition_for_action(
                &mut network,
                instance,
                from_actor_id,
                resolved_request.action_id,
            );
        }

        // The global sequence the action packet below actually consumed. The `EffectResult`s sent
        // further down describe the status changes *from this action*, so they have to quote the
        // same number rather than taking one of their own -- that is what lets the client tie the
        // two together.
        //
        // Stays 0 only if no action packet went out at all (the AoE builder refusing to produce
        // one), in which case there is nothing for the client to correlate against anyway.
        let mut action_global_sequence = 0;

        // The (recipient, status_id) pairs the outgoing effect array already notified via path 1.
        // Populated only on the single-target path; the AoE builder writes no status entries, so it
        // stays empty and every status_grant falls through to path 2 (cat 23).
        let mut notified: Vec<(ObjectId, u16)> = Vec::new();

        {
            effects_builder.effects.extend(black_mage_mp_gain);
            let effects = target_action_result_effects(&effects_builder.effects);

            let action_animation_id = {
                let mut game_data = game_data.lock();
                if resolved_request.action_type == ActionType::Item {
                    game_data
                        .lookup_item_action_data(crate::inventory::item_id_base(resolved_request.action_id))
                        .map(|(action_type, _, _)| action_type)
                        .unwrap_or(resolved_request.action_id as u16)
                } else {
                    resolved_request.action_id as u16
                }
            };

            let aoe_damage_element = if aoe_radius > 0.0 && aoe_base_damage > 0 {
                let mut game_data = game_data.lock();
                Some(game_data.get_action_damage_element(resolved_request.action_id))
            } else {
                None
            };

            let mut data = data.lock();
            let Some(instance) = data.find_actor_instance_mut(from_actor_id) else {
                return;
            };

            // Gather every *other* enemy inside the AoE radius (if this action is an AoE at all),
            // rolling and applying each one's damage/enmity/HP now. The primary target occupies
            // slot 0; these are slots 1.. of the same effect packet.
            let mut secondary_targets: Vec<(ObjectTypeId, TargetEffect)> = Vec::new();
            if let Some(damage_element) = aoe_damage_element {
                if let Some(center) = instance
                    .find_actor(resolved_request.target.object_id)
                    .map(|actor| actor.position().0)
                {
                    let mut secondaries: Vec<ObjectId> = instance
                        .actors
                        .iter()
                        .filter_map(|(id, actor)| match actor {
                            NetworkedActor::Npc {
                                spawn,
                                state,
                                targetable,
                                ..
                            } if *id != resolved_request.target.object_id
                                && *state != NpcState::Dead
                                && *targetable
                                && !spawn.common.owner_id.is_valid()
                                && spawn.common.health_points > 0
                                && if matches!(resolved_request.action_id, 34676 | 34677 | 34688) {
                                    pictomancer::line_contains(
                                        common_spawn.position.0,
                                        center,
                                        spawn.common.position.0,
                                        25.0,
                                        2.0,
                                    )
                                } else {
                                    Vec3::distance(spawn.common.position.0, center) <= aoe_radius
                                } =>
                            {
                                Some(*id)
                            }
                            _ => None,
                        })
                        .collect();

                    // Reserve slot 0 for the primary; secondaries fill the rest, capped at the
                    // largest AoE packet. Anything past that is dropped (its damage swallowed),
                    // matching how retail caps a single effect packet.
                    let secondary_cap = MAX_AOE_TARGETS - 1;
                    if secondaries.len() > secondary_cap {
                        tracing::debug!(
                            "AoE {} hit {} secondaries, capping at {} (dropping {})",
                            resolved_request.action_id,
                            secondaries.len(),
                            secondary_cap,
                            secondaries.len() - secondary_cap,
                        );
                        secondaries.truncate(secondary_cap);
                    }

                    for target_id in secondaries {
                        if matches!(instance.find_actor(target_id), Some(NetworkedActor::Npc {currently_invulnerable: true, ..})) {
                            secondary_targets.push((ObjectTypeId {object_id: target_id, ..Default::default()}, TargetEffect(TargetEffectKind::Invincible {})));
                            continue;
                        }
                        let falloff_base =
                            aoe_secondary_falloff_base(resolved_request.action_id, aoe_base_damage);
                        let base_amount = source_damage_modifiers.apply_base_damage(falloff_base);
                        let (rolled, kind) = lua_player
                            .base_parameters
                            .roll_damage_with_modifiers(base_amount, source_damage_modifiers.against_target(instance.find_actor(target_id)).roll);
                        let rolled = apply_target_player_mitigation(
                            rolled,
                            instance.find_actor(target_id),
                            aoe_damage_type,
                        );

                        if let Some(actor) = instance.find_actor_mut(target_id)
                            && let Some(hate_list) = actor.npc_hate_list_mut()
                        {
                            super::enmity::add(hate_list, from_actor_id, u64::from(rolled) * damage_enmity);
                        }

                        if let Some(actor) = instance.find_actor_mut(target_id) {
                            actor.apply_damage(rolled);
                        } else {
                            continue;
                        }
                        super::director::notify_attack_hit(
                            instance,
                            from_actor_id,
                            target_id,
                            rolled,
                        );

                        // AoE DoTs (e.g. BLM Thunder II/IV) land on every secondary too — the
                        // primary got its tick earlier during effect registration.
                        for tick_action in &effects_builder.tick_actions {
                            if tick_action.on_self {
                                continue;
                            }
                            let kind = match tick_action.kind {
                                TickKind::DamageMagic => TickEffectKind::DamageMagic,
                                TickKind::DamagePhysical => TickEffectKind::DamagePhysical,
                                TickKind::Heal => TickEffectKind::Heal,
                                TickKind::RestoreMp => TickEffectKind::RestoreMp,
                            };
                            let damage_snapshot = match tick_action.kind {
                                TickKind::DamageMagic => Some(TickDamageSnapshot {
                                    base_amount: source_damage_modifiers.snapshot_base_damage(
                                        lua_player
                                            .base_parameters
                                            .calc_magical_damage(tick_action.potency as u32),
                                    ),
                                    roll_modifiers: source_damage_modifiers.against_target(instance.find_actor(target_id)).roll,
                                }),
                                TickKind::DamagePhysical => Some(TickDamageSnapshot {
                                    base_amount: source_damage_modifiers.snapshot_base_damage(
                                        lua_player
                                            .base_parameters
                                            .calc_physical_damage(tick_action.potency as u32),
                                    ),
                                    roll_modifiers: source_damage_modifiers.against_target(instance.find_actor(target_id)).roll,
                                }),
                                TickKind::Heal | TickKind::RestoreMp => None,
                            };
                            if let Some(actor) = instance.find_actor_mut(target_id)
                                && let Some(status_effects) = actor.status_effects_mut()
                            {
                                status_effects.add_tick(
                                    tick_action.effect_id,
                                    tick_action.param,
                                    tick_action.duration,
                                    kind,
                                    tick_action.potency,
                                    damage_snapshot,
                                    from_actor_id,
                                );
                            }
                        }

                        secondary_targets.push((
                            ObjectTypeId {
                                object_id: target_id,
                                object_type: resolved_request.target.object_type,
                            },
                            TargetEffect(TargetEffectKind::Damage {
                                amount: rolled,
                                damage_kind: kind,
                                damage_type: aoe_damage_type,
                                damage_element,
                                bonus_percent: 0,
                                unk3: 0,
                                unk4: 0,
                            }),
                        ));
                    }
                }
            }

            let ley_lines_result = if black_mage::is_black_mage(class_job)
                && resolved_request.action_type == ActionType::Action
            {
                instance.find_actor(from_actor_id).and_then(|actor| {
                    black_mage::ley_lines_action_result(actor, resolved_request.action_id)
                })
            } else {
                None
            };

            let white_mage_area =
                if !white_mage_area_heals.is_empty() || white_mage_offensive_area.is_some() {
                    let center = if white_mage::aoe_heal_profile(resolved_request.action_id)
                        .is_some_and(|(_, own)| own)
                    {
                        common_spawn.position
                    } else {
                        instance
                            .find_actor(resolved_request.target.object_id)
                            .map(NetworkedActor::position)
                            .unwrap_or(common_spawn.position)
                    };
                    let mut result = white_mage_offensive_area
                        .take()
                        .unwrap_or_else(|| area::AreaResult::new(center));
                    let primary_damage: Vec<_> = effects_builder
                        .effects
                        .iter()
                        .copied()
                        .filter(|e| {
                            matches!(
                                e.0,
                                TargetEffectKind::Damage { .. } | TargetEffectKind::Invincible {}
                            )
                        })
                        .collect();
                    if !primary_damage.is_empty() {
                        result.push(resolved_request.target.object_id, primary_damage);
                    }
                    for (target, effect) in &secondary_targets {
                        result.push(target.object_id, [*effect]);
                    }
                    for &(member, amount) in &white_mage_area_heals {
                        let mut entries = vec![TargetEffect(TargetEffectKind::Heal {
                            unk1: [0; 5],
                            amount,
                        })];
                        for tick in &effects_builder.tick_actions {
                            if matches!(tick.kind, TickKind::Heal) {
                                entries.push(TargetEffect(TargetEffectKind::GainEffect {
                                    unk1: 0,
                                    unk2: 0,
                                    param: tick.param,
                                    unk3: 0,
                                    effect_id: tick.effect_id,
                                    duration: tick.duration,
                                }));
                            }
                        }
                        if member == from_actor_id {
                            entries.extend(
                                effects_builder
                                    .effects
                                    .iter()
                                    .copied()
                                    .filter(|e| matches!(e.0, TargetEffectKind::MpGain { .. })),
                            );
                        }
                        result.push(member, entries);
                    }
                    Some(result)
                } else {
                    None
                };
            let job_area = if white_mage_area.is_some() {
                white_mage_area
            } else if resolved_request.action_type != ActionType::Action {
                None
            } else if class_job == astrologian::CLASSJOB_ASTROLOGIAN {
                let direct_heal = effects
                    .iter()
                    .find_map(|effect| match effect.0 {
                        TargetEffectKind::Heal { amount, .. } => Some(amount),
                        _ => None,
                    })
                    .unwrap_or_default();
                astrologian::apply_support_action(
                    &mut network.lock(),
                    instance,
                    from_actor_id,
                    resolved_request.target.object_id,
                    resolved_request.action_id,
                    ground_position,
                    direct_heal,
                )
            } else if paladin::is_paladin(class_job) {
                paladin::apply_area_action(
                    &mut network.lock(),
                    instance,
                    from_actor_id,
                    resolved_request.action_id,
                    in_combo,
                    &lua_player.status_effects,
                    &effects,
                )
            } else if class_job == pictomancer::CLASS_JOB {
                pictomancer::support_result(
                    &network.lock(),
                    instance,
                    from_actor_id,
                    resolved_request.action_id,
                )
                .or_else(|| {
                    if secondary_targets.is_empty() {
                        return None;
                    }
                    let center = instance
                        .find_actor(resolved_request.target.object_id)
                        .map(NetworkedActor::position)
                        .unwrap_or_default();
                    let mut result = area::AreaResult::new(center);
                    result.push(
                        resolved_request.target.object_id,
                        effects_builder
                            .effects
                            .iter()
                            .map(|e| TargetEffect(wire_effect_kind(e.0))),
                    );
                    for (target, effect) in &secondary_targets {
                        result.push(target.object_id, [*effect]);
                    }
                    Some(result)
                })
            } else {
                None
            };

            let job_area = job_area.or_else(|| (resolved_request.action_type==ActionType::Action && !super::revival::is_raise(resolved_request.action_id)).then(||job_for(class_job)).flatten().and_then(|job|
                job.apply_area_action(&mut network.lock(), instance, JobAreaContext {
                    caster: from_actor_id, target: resolved_request.target.object_id,
                    action: resolved_request.action_id, combo: in_combo,
                    ground:ground_position,
                    statuses: &lua_player.status_effects, effects: &effects,
                    modifiers:source_damage_modifiers,
                })));
            if resolved_request.action_type == ActionType::Action && effects_builder.enmity_actions.is_empty() {
                let single = [(resolved_request.target, effects)];
                let rows = job_area.as_ref().map_or(single.as_slice(), |result| result.targets.as_slice());
                let recipients = effects_builder.status_grants.iter().map(|s| s.recipient)
                    .chain(effects_builder.tick_actions.iter().map(|tick|
                        if tick.on_self { from_actor_id } else { resolved_request.target.object_id }));
                super::enmity::status_action(instance, from_actor_id, lua_player.base_parameters.calc_physical_damage(super::enmity::STATUS_POTENCY),
                    rows.iter().map(|(target, row)| (target.object_id, row)), recipients);
            }
            let mut action_hit=effects.iter().any(|e|matches!(e.0,TargetEffectKind::Damage{..}));
            let direct_effects:Vec<_>=if let Some(result)=job_area.as_ref(){
                result.targets.iter().flat_map(|(_,es)|es.iter().copied()).collect()
            }else{effects.iter().copied().chain(secondary_targets.iter().map(|(_,e)|*e)).collect()};
            super::jobs::role::heal_from_damage(&mut network.lock(),instance,from_actor_id,direct_effects);
            let mut action_critical=effects.iter().any(|e|matches!(e.0,TargetEffectKind::Damage{damage_kind,..}if damage_kind.contains(kawari::ipc::zone::DamageKind::CRITICAL)));
            if let Some(result) = job_area {
                action_hit=result.targets.iter().any(|(_,es)|es.iter().any(|e|matches!(e.0,TargetEffectKind::Damage{..})));
                action_critical=result.targets.iter().any(|(_,es)|es.iter().any(|e|matches!(e.0,TargetEffectKind::Damage{damage_kind,..}if damage_kind.contains(kawari::ipc::zone::DamageKind::CRITICAL))));
                action_global_sequence = send_area_action_result(
                    &mut network.lock(),
                    instance,
                    from_actor_id,
                    resolved_request.action_id,
                    resolved_request.clone(),
                    result,
                );
            } else if secondary_targets.is_empty() && ley_lines_result.is_none() {
                // Single target (or an AoE that hit nothing else): a plain ActionEffect1, carrying
                // the primary's full effect set (damage, combo, gained buffs, ...).
                // Record which (recipient, status) pairs this array notifies so status_grants that
                // are already covered here are not also sent a cat 23 (path 2).
                let wire_effect_count = effects
                    .iter()
                    .filter(|e| !matches!(e.0, TargetEffectKind::None))
                    .count() as u8;
                notified = wire_notified_status_pairs(
                    &effects,
                    wire_effect_count,
                    resolved_request.target.object_id,
                    from_actor_id,
                );
                let mut net = network.lock();
                let ipc =
                    ServerZoneIpcSegment::new(ServerZoneIpcData::ActionEffect1(ActionEffect1 {
                        animation_target_id: resolved_request.target,
                        target_id_again: resolved_request.target,
                        action_id: resolved_request.action_id,
                        animation_lock: job_for(class_job).map_or(ANIMATION_LOCK_TIME,|job|job.animation_lock(resolved_request.action_id)),
                        rotation: common_spawn.rotation,
                        spell_id: action_animation_id,
                        source_sequence: resolved_request.sequence,
                        target_count: 1,
                        effects,
                        action_type: resolved_request.action_type,
                        global_sequence: net.global_action_sequence,
                        ..Default::default()
                    }));
                action_global_sequence = net.global_action_sequence;
                net.global_action_sequence += 1;
                net.send_in_range_inclusive_instance(
                    from_actor_id,
                    instance,
                    FromServer::PacketSegment(ipc, from_actor_id),
                    DestinationNetwork::ZoneClients,
                );
            } else {
                let mut all_targets: Vec<(ObjectTypeId, TargetEffect)> =
                    Vec::with_capacity(secondary_targets.len() + 1);
                let (center, animation_target_id, animation_lock) =
                    if let Some((position, effect, lock)) = ley_lines_result {
                        let caster = ObjectTypeId {
                            object_id: from_actor_id,
                            ..Default::default()
                        };
                        all_targets.push((caster, TargetEffect(wire_effect_kind(effect))));
                        (position, ObjectTypeId::default(), lock)
                    } else {
                        let center = instance
                            .find_actor(resolved_request.target.object_id)
                            .map(NetworkedActor::position)
                            .unwrap_or_default();
                        let primary_effect = effects_builder
                            .effects
                            .iter()
                            .copied()
                            .find(|e| matches!(e.0, TargetEffectKind::Damage { .. }))
                            .unwrap_or_default();
                        all_targets.push((resolved_request.target, primary_effect));
                        (center, resolved_request.target, ANIMATION_LOCK_TIME)
                    };
                all_targets.extend(secondary_targets.iter().copied());

                let mut net = network.lock();
                let header = ActionEffectHeader {
                    animation_target_id,
                    action_id: resolved_request.action_id,
                    animation_lock,
                    rotation: common_spawn.rotation,
                    spell_id: action_animation_id,
                    source_sequence: resolved_request.sequence,
                    action_type: resolved_request.action_type,
                    target_count: all_targets.len() as u8,
                    global_sequence: net.global_action_sequence,
                    ..Default::default()
                };
                if let Some(ipc_data) =
                    build_aoe_effect_packet(header, &all_targets, center, black_mage_mp_gain)
                {
                    action_global_sequence = net.global_action_sequence;
                    net.global_action_sequence += 1;
                    let ipc = ServerZoneIpcSegment::new(ipc_data);
                    net.send_in_range_inclusive_instance(
                        from_actor_id,
                        instance,
                        FromServer::PacketSegment(ipc, from_actor_id),
                        DestinationNetwork::ZoneClients,
                    );
                }

                // Drop the network lock before update_actor_hp_mp (which locks it internally),
                // then sync each secondary's HP bar (the primary's is synced elsewhere).
                drop(net);
                for (target, _) in &secondary_targets {
                    update_actor_hp_mp(network.clone(), instance, target.object_id);
                }
            }
            if resolved_request.action_type==ActionType::Action {
                let category=game_data.lock().get_action_category(resolved_request.action_id);
                super::jobs::monk::notify_action(&mut network.lock(),instance,from_actor_id,resolved_request.action_id,category,action_hit,action_critical);
                super::jobs::dancer::notify_action(&mut network.lock(),instance,from_actor_id,category,action_hit);
                super::jobs::reaper::notify_action(&mut network.lock(),instance,from_actor_id,category,action_hit);
            }
            if white_mage::is_white_mage(class_job)
                && resolved_request.action_type == ActionType::Action
            {
                white_mage::finish_ground_action(
                    &mut network.lock(),
                    instance,
                    from_actor_id,
                    resolved_request.action_id,
                    ground_position,
                    white_mage_bell_detonation,
                );
            }
            if class_job == pictomancer::CLASS_JOB {
                pictomancer::finish_action(
                    &mut network.lock(),
                    instance,
                    from_actor_id,
                    resolved_request.action_id,
                    resolved_request.target.object_id,
                );
            }
            if let Some(object_id) = black_mage_ground_object {
                network
                    .lock()
                    .spawn_inserted_object_in_range(instance, object_id);
            }
            if class_job == astrologian::CLASSJOB_ASTROLOGIAN
                && resolved_request.action_type == ActionType::Action
            {
                astrologian::finish_earthly_star_action(
                    &mut network.lock(),
                    instance,
                    from_actor_id,
                    resolved_request.action_id,
                );
            }
        }

        if let Some((gauge_class_job_id, data,extra)) = job_gauge_data {
            let mut network = network.lock();
            send_job_gauge_update_extended(&mut network, from_actor_id, gauge_class_job_id, data,extra);
        }

        if let Some(data) = black_mage_gauge_data {
            let mut network = network.lock();
            send_job_gauge_update(
                &mut network,
                from_actor_id,
                black_mage::gauge_class_job_id(),
                data,
            );
        }

        if let Some(data) = white_mage_gauge_data {
            let mut network = network.lock();
            send_job_gauge_update(
                &mut network,
                from_actor_id,
                white_mage::gauge_class_job_id(),
                data,
            );
        }

        if has_summoner_pet_transition
            && let Some(actors) = job_for(class_job).and_then(Job::persistent_actors)
        {
            let mut data = data.lock();
            let Some(instance) = data.find_actor_instance_mut(from_actor_id) else {
                return;
            };
            let mut network = network.lock();
            actors.spawn_pet_after_action(
                &mut network,
                instance,
                from_actor_id,
                resolved_request.action_id,
                resolved_request.target.object_id,
            );
            if actors.is_demi_summon(resolved_request.action_id) {
                actors.schedule_demi_auto_attack(instance, from_actor_id);
            }
        }

        // Now that the result packet (carrying the SummonPet effect, which plays the summon
        // gesture/VFX) has been sent, actually spawn the pet so it appears with animation.
        if summon_pet_after {
            let mut data = data.lock();
            if let Some(instance) = data.find_actor_instance_mut(from_actor_id)
                && let Some(actors) = job_for(class_job).and_then(Job::persistent_actors)
            {
                actors.apply_summon_pet_effect(network.clone(), instance, from_actor_id);
            }
        }

        {
            let mut num_self_entries = 0u8;
            let mut self_entries = [EffectEntry::default(); 4];
            let mut num_target_entries = 0u8;
            let mut target_entries = [EffectEntry::default(); 4];

            for effect in &effects_builder.effects {
                if let TargetEffectKind::GainEffect {
                    effect_id,
                    duration,
                    param,
                    ..
                } = effect.0
                {
                    let index = gain_effect(
                        network.clone(),
                        data.clone(),
                        resolved_request.target.object_id,
                        effect_id,
                        param,
                        duration,
                        from_actor_id,
                        false,
                    );

                    target_entries[num_target_entries as usize] = EffectEntry {
                        index,
                        id: effect_id,
                        param,
                        duration,
                        source_actor_id: from_actor_id,
                        ..Default::default()
                    };
                    num_target_entries += 1;
                }

                if let TargetEffectKind::GainEffectSelf {
                    effect_id,
                    duration,
                    param,
                    ..
                } = effect.0
                {
                    let index = gain_effect(
                        network.clone(),
                        data.clone(),
                        from_actor_id,
                        effect_id,
                        param,
                        duration,
                        from_actor_id,
                        false,
                    );

                    self_entries[num_self_entries as usize] = EffectEntry {
                        index,
                        id: effect_id,
                        param,
                        duration,
                        source_actor_id: from_actor_id,
                        ..Default::default()
                    };
                    num_self_entries += 1;
                }

                if let TargetEffectKind::LoseEffect { effect_id, .. } = effect.0 {
                    let mut data = data.lock();
                    if let Some(instance) = data.find_actor_instance_mut(from_actor_id) {
                        remove_status_from_actor_instance(instance, from_actor_id, effect_id);
                        if lost_statuses.contains(&effect_id) {
                            let ipc = ActorControlCategory::LoseEffect {
                                effect_id: effect_id as u32,
                                unk2: 0,
                                source_actor_id: from_actor_id,
                            };
                            network.lock().send_ac_in_range_inclusive_instance(
                                instance,
                                from_actor_id,
                                ipc,
                            );
                        }
                    }
                }
            }

            if num_self_entries > 0 {
                let mut data = data.lock();
                let Some(instance) = data.find_actor_instance_mut(from_actor_id) else {
                    return;
                };
                let Some(actor) = instance.find_actor(from_actor_id) else {
                    return;
                };
                let current_common_spawn = actor.get_common_spawn().clone();
                let shield = actor.shield_percent();
                let ipc =
                    ServerZoneIpcSegment::new(ServerZoneIpcData::EffectResult(EffectResult {
                        count: 1,
                        global_sequence: action_global_sequence,
                        target_id: from_actor_id,
                        health_points: current_common_spawn.health_points,
                        max_health_points: current_common_spawn.max_health_points,
                        resource_points: current_common_spawn.resource_points,
                        classjob_id: current_common_spawn.class_job,
                        shield,
                        entry_count: num_self_entries,
                        statuses: self_entries,
                        ..Default::default()
                    }));
                let mut network = network.lock();
                network.send_in_range_inclusive_instance(
                    from_actor_id,
                    instance,
                    FromServer::PacketSegment(ipc, from_actor_id),
                    DestinationNetwork::ZoneClients,
                );
            }

            if num_target_entries > 0 {
                let mut data = data.lock();
                let Some(instance) = data.find_actor_instance_mut(from_actor_id) else {
                    return;
                };

                let Some(actor) = instance.find_actor(resolved_request.target.object_id) else {
                    return;
                };
                let target_common_spawn = actor.get_common_spawn().clone();
                let shield = actor.shield_percent();

                let ipc =
                    ServerZoneIpcSegment::new(ServerZoneIpcData::EffectResult(EffectResult {
                        count: 1,
                        global_sequence: action_global_sequence,
                        target_id: resolved_request.target.object_id,
                        health_points: target_common_spawn.health_points,
                        max_health_points: target_common_spawn.max_health_points,
                        resource_points: target_common_spawn.resource_points,
                        classjob_id: target_common_spawn.class_job,
                        shield,
                        entry_count: num_target_entries,
                        statuses: target_entries,
                        ..Default::default()
                    }));
                let mut network = network.lock();
                let Some(instance) = data.find_actor_instance_mut(from_actor_id) else {
                    return;
                };
                network.send_in_range_inclusive_instance(
                    resolved_request.target.object_id,
                    instance,
                    FromServer::PacketSegment(ipc, resolved_request.target.object_id),
                    DestinationNetwork::ZoneClients,
                );
            }

            // Path 2: statuses granted to a recipient the effect array did not already notify (a
            // party buff to a dance partner, an AoE self-buff dropped by the AoE builder, ...). Each
            // surviving grant is applied server-side (inform_players: false) and announced with its
            // own cat 23, but only when the recipient is a player -- retail never sends cat 23 to an
            // enemy (PLAN F1 = B-narrowed).
            let surviving_grants =
                grants_needing_actor_control(&effects_builder.status_grants, &notified);
            for grant in &surviving_grants {
                gain_effect(
                    network.clone(),
                    data.clone(),
                    grant.recipient,
                    grant.effect_id,
                    grant.param,
                    grant.duration,
                    from_actor_id,
                    false,
                );

                let mut data = data.lock();
                let Some(instance) = data.find_actor_instance_mut(grant.recipient) else {
                    continue;
                };
                let is_player = matches!(
                    instance.find_actor(grant.recipient),
                    Some(NetworkedActor::Player { .. })
                );
                if !is_player {
                    continue;
                }
                let ipc = if from_actor_id != grant.recipient {
                    ActorControlCategory::StatusEffectNotification {
                        effect_id: grant.effect_id as u32,
                        effect_kind: STATUS_NOTIFICATION_GAINED_FROM_OTHER,
                        effect_id_again: grant.effect_id as u32,
                        source_actor_id: from_actor_id,
                    }
                } else {
                    ActorControlCategory::GainEffect {
                        effect_id: grant.effect_id as u32,
                        param: grant.param as u32,
                        source_actor_id: from_actor_id,
                    }
                };
                network
                    .lock()
                    .send_ac_in_range_inclusive_instance(instance, grant.recipient, ipc);
            }

            {
                let mut data = data.lock();
                if let Some(instance) = data.find_actor_instance_mut(from_actor_id) {
                    if viper_action {
                        viper::sync_reawaken_notifications(
                            &mut network.lock(),
                            instance,
                            from_actor_id,
                            &lua_player.status_effects,
                        );
                    }
                    send_dirty_status_effects(network.clone(), instance, from_actor_id);
                    if viper_action
                        && let Some(NetworkedActor::Player { combat_state, spawn, .. }) =
                            instance.find_actor(from_actor_id)
                    {
                        let job = &viper::Viper;
                        let level = spawn.common.level;
                        if let Some(gauge) = job.build_gauge_data(combat_state, level) {
                            send_job_gauge_update_extended(
                                &mut network.lock(),
                                from_actor_id,
                                class_job,
                                gauge,
                                job.build_gauge_extra(combat_state, level),
                            );
                        }
                    }
                    if resolved_request.target.object_id != from_actor_id {
                        send_dirty_status_effects(
                            network.clone(),
                            instance,
                            resolved_request.target.object_id,
                        );
                    }
                }
            }

            // Path 2 changed each grant recipient's status list; flush each against its OWN instance
            // (a third-party recipient need not share the caster's instance). send_dirty_status_effects
            // is idempotent, so a recipient coinciding with the caster/target (already flushed above)
            // no-ops here.
            for grant in &surviving_grants {
                let mut data = data.lock();
                if let Some(instance) = data.find_actor_instance_mut(grant.recipient) {
                    send_dirty_status_effects(network.clone(), instance, grant.recipient);
                }
            }
        }
    }

    let mut network = network.lock();
    network.send_to(
        from_id,
        FromServer::NewTasks(lua_player.queued_tasks),
        DestinationNetwork::ZoneClients,
    );
}

/// Executes an action from an enemy.
pub fn execute_enemy_action(
    network: Arc<Mutex<NetworkState>>,
    instance: &mut Instance,
    lua: Arc<Mutex<KawariLua>>,
    from_actor_id: ObjectId,
    request: ActionRequest,
    base_damage: Option<u32>,
) {
    if instance.find_actor(from_actor_id).is_some_and(NetworkedActor::is_action_locked){return;}
    let mut lua_player = LuaPlayer {
        player_data: PlayerData::default(),
        status_effects: StatusEffects::default(),
        queued_tasks: Vec::new(),
        zone_data: LuaZone::default(),
        content_data: LuaContent::default(),
        base_parameters: BaseParameters::default(),
        combat_state: PlayerCombatState::default(),
        level: 0,
    };

    let effects_builder;
    let common_spawn;
    let source_has_feint;
    let source_has_addle;
    let reprisal_multiplier;
    {
        let Some(actor) = instance.find_actor(from_actor_id) else {
            return;
        };

        common_spawn = actor.get_common_spawn().clone();
        lua_player.level = common_spawn.level as u16;
        let source_status_effects = actor.status_effects();
        source_has_feint = source_status_effects
            .and_then(|status_effects| status_effects.get(STATUS_FEINT))
            .is_some();
        source_has_addle = source_status_effects
            .and_then(|status_effects| status_effects.get(STATUS_ADDLE))
            .is_some();
        reprisal_multiplier = paladin::outgoing_multiplier(actor);

        effects_builder = match &request.action_type {
            ActionType::Action => {
                execute_normal_action(lua.clone(), &request, &mut lua_player, false)
            }
            _ => unreachable!(),
        };
    }

    if let Some(mut effects_builder) = effects_builder {
        let mut wire_effects = [TargetEffect::default(); 8];
        {
            let Some(actor) = instance.find_actor_mut(request.target.object_id) else {
                return;
            };

            // Player targets mitigate enemy damage by their defense; NPCs have none.
            let (mitigation_phys, mitigation_magic) =
                if let NetworkedActor::Player { parameters, .. } = &*actor {
                    (
                        parameters.mitigation_against(false),
                        parameters.mitigation_against(true),
                    )
                } else {
                    (0.0, 0.0)
                };
            let incoming_multiplier = white_mage::white_mage_mitigation_multiplier(Some(&*actor))
                * astrologian::mitigation_multiplier(actor)
                * paladin::mitigation_multiplier(actor)
                * warrior::mitigation_multiplier(actor);

            // Apply ±5% variance and the target's defense mitigation to each hit.
            for effect in &mut effects_builder.effects {
                if let TargetEffectKind::Damage {
                    amount,
                    damage_type,
                    ..
                } = &mut effect.0
                {
                    if actor.is_god_mode() || super::revival::is_protected(actor) {
                        *amount = 0;
                        continue;
                    }
                    let mitigation = if *damage_type == DamageType::Magic {
                        mitigation_magic
                    } else {
                        mitigation_phys
                    };
                    let variance = 0.95 + fastrand::f64() * 0.10;
                    let outgoing_multiplier = outgoing_damage_multiplier(
                        source_has_feint,
                        source_has_addle,
                        *damage_type,
                    );
                    *amount = (f64::from(base_damage.unwrap_or(*amount))
                        * variance
                        * outgoing_multiplier
                        * (1.0 - mitigation)
                        * super::jobs::dark_knight::mitigation(actor,*damage_type)
                        * super::jobs::gunbreaker::mitigation(actor,*damage_type)
                        * super::jobs::scholar::mitigation(actor,*damage_type)
                        * super::jobs::sage::mitigation(actor)
                        * super::jobs::machinist::mitigation(actor)
                        * super::jobs::samurai::mitigation(actor)
                        * super::jobs::red_mage::mitigation(actor,*damage_type)
                        * actor.encounter_damage_multiplier(Some(*damage_type))
                        * incoming_multiplier
                        * reprisal_multiplier)
                        .floor() as u32;
                }
            }

            for (index, effect) in effects_builder.effects.iter().enumerate() {
                let mut wire = *effect;
                if let TargetEffectKind::Damage { amount, .. } = &mut wire.0 {
                    let hp_before = actor.get_common_spawn().health_points;
                    actor.apply_damage(*amount);
                    // 客户端先预演伤害，再应用权威 HP，避免过量命中显示负数。
                    *amount = (*amount).min(hp_before);
                }
                if let Some(slot) = wire_effects.get_mut(index) {
                    *slot = wire;
                }
            }
        }

        for effect in &effects_builder.effects {
            if let TargetEffectKind::Damage { amount, .. } = effect.0 {
                super::director::notify_attack_hit(
                    instance,
                    from_actor_id,
                    request.target.object_id,
                    amount,
                );
            }
        }
        // Liturgy of the Bell trigger: the WHM target took damage.
        for effect in &effects_builder.effects {
            if let TargetEffectKind::Damage{amount,damage_type,..}=effect.0 {
                warrior::retaliate(&mut network.lock(),instance,from_actor_id,request.target.object_id,damage_type,amount);
            }
        }
        if white_mage::is_white_mage(
            instance
                .find_actor(request.target.object_id)
                .map(|actor| actor.get_common_spawn().class_job)
                .unwrap_or_default(),
        ) {
            let mut network_guard = network.lock();
            white_mage::on_white_mage_took_damage(
                &mut network_guard,
                instance,
                request.target.object_id,
            );
        }

        // Quoted by the `EffectResult` below so the status changes are tied to this action. See the
        // equivalent in `handle_action_messages`.
        let action_global_sequence;

        {
            let mut network = network.lock();

            let ipc = ServerZoneIpcSegment::new(ServerZoneIpcData::ActionEffect1(ActionEffect1 {
                animation_target_id: request.target,
                target_id_again: request.target,
                action_id: request.action_id,
                animation_lock: ANIMATION_LOCK_TIME,
                rotation: common_spawn.rotation,
                spell_id: request.action_id as u16,
                source_sequence: request.sequence,
                target_count: 1,
                effects: wire_effects,
                action_type: request.action_type,
                global_sequence: network.global_action_sequence,
                ..Default::default()
            }));
            action_global_sequence = network.global_action_sequence;
            network.global_action_sequence += 1;

            network.send_in_range_inclusive_instance(
                from_actor_id,
                instance,
                FromServer::PacketSegment(ipc, from_actor_id),
                DestinationNetwork::ZoneClients,
            );
        }

        {
            let mut num_entries = 0u8;
            let mut entries = [EffectEntry::default(); 4];

            for effect in &effects_builder.effects {
                if let TargetEffectKind::GainEffect {
                    effect_id,
                    duration,
                    param,
                    ..
                } = effect.0
                {
                    entries[num_entries as usize] = EffectEntry {
                        index: num_entries,
                        unk1: 0,
                        id: effect_id,
                        param,
                        unk2: 0,
                        duration,
                        source_actor_id: Default::default(),
                    };
                    num_entries += 1;
                }

                // A LoseEffect deliberately takes no entry. EffectResult is a gain notification
                // and the client writes each entry to the slot named by its `index`, so a zeroed
                // entry reads as "slot 0 is now empty" and wipes whatever really occupied it.
            }

            let Some(actor) = instance.find_actor(request.target.object_id) else {
                return;
            };
            let target_common_spawn = actor.get_common_spawn().clone();
            let shield = actor.shield_percent();

            let target_id = request.target.object_id;
            let data = if num_entries == 0 {
                ServerZoneIpcData::EffectResultBasic {
                    unk1: 1,
                    unk2: action_global_sequence,
                    target_id,
                    current_hp: target_common_spawn.health_points,
                    unk3: 0,
                    unk4: 0,
                }
            } else {
                ServerZoneIpcData::EffectResult(EffectResult {
                    count: 1,
                    global_sequence: action_global_sequence,
                    target_id,
                    health_points: target_common_spawn.health_points,
                    max_health_points: target_common_spawn.max_health_points,
                    resource_points: target_common_spawn.resource_points,
                    target_index: 0,
                    classjob_id: target_common_spawn.class_job,
                    shield,
                    entry_count: num_entries,
                    statuses: entries,
                })
            };
            let ipc = ServerZoneIpcSegment::new(data);
            let mut network = network.lock();
            // 同一个技能效果序号下，受击方发送自己的 HP 确认和状态结果。
            network.send_in_range_inclusive_instance(
                target_id,
                instance,
                FromServer::PacketSegment(ipc, target_id),
                DestinationNetwork::ZoneClients,
            );
        }
        update_actor_hp_mp(network, instance, request.target.object_id);
    }
}

pub fn cancel_action(
    network: Arc<Mutex<NetworkState>>,
    from_id: ClientId,
    log_message_id: Option<u32>,
    action_type: Option<ActionType>,
    action_id: Option<u32>,
    interrupted: Option<bool>,
) {
    let log_message_id = log_message_id.unwrap_or(0);
    let action_type = action_type.unwrap_or(ActionType::None);
    let action_id = action_id.unwrap_or(0);
    let interrupted = interrupted.unwrap_or(false);

    let msg = FromServer::ActorControlSelf(ActorControlCategory::CancelCast {
        log_message_id,
        action_type: action_type as u32,
        action_id,
        interrupted,
    });

    let mut network = network.lock();
    network.send_to(from_id, msg, DestinationNetwork::ZoneClients);
}

/// Handles normal actions, powered by Lua.
pub fn execute_normal_action(
    lua: Arc<Mutex<KawariLua>>,
    request: &ActionRequest,
    lua_player: &mut LuaPlayer,
    in_combo: bool,
) -> Option<EffectsBuilder> {
    let mut effects_builder = None;
    let lua = lua.lock();
    let state = lua.0.app_data_ref::<KawariLuaState>().unwrap();

    let key = request.action_id;
    if let Some(action_script) = state.action_scripts.get(&key) {
        let script_bytes = match std::fs::read(action_script) {
            Ok(bytes) => bytes,
            Err(err) => {
                tracing::warn!("Failed to read action script {action_script}: {err:?}");
                return None;
            }
        };

        let result = lua.0.scope(|scope| {
            let connection_data = scope.create_userdata_ref_mut(lua_player)?;

            lua.0
                .load(script_bytes)
                .set_name("@".to_string() + action_script)
                .exec()?;

            let func: Function = lua.0.globals().get("doAction")?;

            effects_builder = Some(func.call::<EffectsBuilder>((connection_data, in_combo))?);

            Ok(())
        });
        if let Err(err) = result {
            tracing::warn!("Error executing action script {action_script}: {err:?}");
            return None;
        }
    } else {
        tracing::warn!("Action {key} isn't scripted yet!");
    }

    effects_builder
}

/// Handles item actions, powered by Lua.
pub fn execute_item_action(
    game_data: Arc<Mutex<GameData>>,
    lua: Arc<Mutex<KawariLua>>,
    request: &ActionRequest,
    lua_player: &mut LuaPlayer,
) -> Option<EffectsBuilder> {
    let lua = lua.lock();

    let key = crate::inventory::item_id_base(request.action_id);
    let (action_type, action_data, additional_data);
    let is_misc;
    {
        let mut gamedata = game_data.lock();
        (action_type, action_data, additional_data) =
            gamedata.lookup_item_action_data(key).unwrap_or_default();
        is_misc = gamedata.item_is_misc(key);
    }

    let mut effects_builder = None;
    let result = lua.0.scope(|scope| {
        let connection_data = scope.create_userdata_ref_mut(lua_player)?;

        let func: Function = lua.0.globals().get("dispatchItem")?;

        match func.call::<(String, u32)>((
            &connection_data,
            key,
            action_type,
            action_data,
            additional_data,
            is_misc,
        )) {
            Ok((action_script, arg)) => {
                let path = FilesystemConfig::locate_script_file(&action_script);
                let script_bytes = match std::fs::read(&path) {
                    Ok(bytes) => bytes,
                    Err(err) => {
                        tracing::warn!(
                            "Failed to read item action script {action_script}: {err:?}"
                        );
                        return Ok(());
                    }
                };
                lua.0
                    .load(script_bytes)
                    .set_name("@".to_string() + &action_script)
                    .exec()?;

                let func: Function = lua.0.globals().get("doAction")?;

                effects_builder = Some(func.call::<EffectsBuilder>((connection_data, arg))?);
            }
            Err(err) => {
                tracing::error!("Error while calling dispatchItem: {:?}", err);
            }
        }

        Ok(())
    });
    if let Err(err) = result {
        tracing::warn!("Error executing item action {key}: {err:?}");
    }

    effects_builder
}

/// Handles mount-related actions.
pub fn execute_mount_action(
    network: Arc<Mutex<NetworkState>>,
    from_actor_id: ObjectId,
    request: &ActionRequest,
    actor: &NetworkedActor,
    instance: &Instance,
) -> Option<EffectsBuilder> {
    let mut network = network.lock();

    let common_spawn = actor.get_common_spawn();

    let mut effects = [TargetEffect::default(); 8];
    effects[0] = TargetEffect(TargetEffectKind::Mount {
        unk1: 1,
        unk2: 0,
        id: request.action_id as u16,
    });

    let ipc = ServerZoneIpcSegment::new(ServerZoneIpcData::ActionEffect1(ActionEffect1 {
        animation_target_id: request.target,
        target_id_again: request.target,
        action_id: request.action_id,
        animation_lock: ANIMATION_LOCK_TIME,
        rotation: common_spawn.rotation,
        spell_id: 4,
        source_sequence: request.sequence,
        target_count: 1,
        effects,
        action_type: request.action_type,
        global_sequence: network.global_action_sequence,
        ..Default::default()
    }));
    network.global_action_sequence += 1;

    network.send_in_range_inclusive_instance(
        from_actor_id,
        instance,
        FromServer::PacketSegment(ipc, from_actor_id),
        DestinationNetwork::ZoneClients,
    );

    let ipc = ServerZoneIpcSegment::new(ServerZoneIpcData::Mount {
        id: request.action_id as u16,
        unk1: [1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    });
    network.send_in_range_inclusive_instance(
        from_actor_id,
        instance,
        FromServer::PacketSegment(ipc, from_actor_id),
        DestinationNetwork::ZoneClients,
    );

    None
}

// Sends the ActorControls to inform the actor that they're dead.
pub fn kill_actor(
    network: Arc<Mutex<NetworkState>>,
    instance: &mut Instance,
    from_actor_id: ObjectId,
) {
    let Some(actor) = instance.find_actor_mut(from_actor_id) else {
        return;
    };
    if actor.is_god_mode() { return; }
    if let NetworkedActor::Player { encounter_damage, .. } = actor {
        encounter_damage.clear();
    }
    // 坠落和脚本击杀会直接进入此处，未必已经通过伤害路径扣血。
    let common = actor.get_common_spawn_mut();
    let hp_changed = common.health_points != 0;
    common.health_points = 0;
    if matches!(
        instance.find_actor(from_actor_id),
        Some(NetworkedActor::Player { .. })
    ) {
        for status in [3444, 3446, 3448] {
            super::effect::remove_effect_instance(network.clone(), instance, from_actor_id, status);
        }
    }
    let mut net = network.lock();

    set_character_mode(
        instance,
        &mut net,
        from_actor_id,
        CharacterMode::Dead,
        0,
    );

    net.send_ac_in_range_inclusive_instance(
        instance,
        from_actor_id,
        ActorControlCategory::Kill { animation_id: 0 },
    );

    let mut npc_id = None;
    let mut position = None;
    if let Some(actor) = instance.find_actor(from_actor_id)
        && let Some(npc) = actor.get_npc_spawn()
    {
        npc_id = Some(
            instance
                .director
                .as_ref()
                .and_then(|d| d.boss_key(from_actor_id))
                .unwrap_or(npc.common.layout_id),
        );
    }

    if let Some(actor) = instance.find_actor_mut(from_actor_id)
        && let NetworkedActor::Npc {
            state,
            spawn,
            hate_list,
            ..
        } = actor
    {
        *state = NpcState::Dead;
        position = Some(spawn.common.position);
        // Clear hate so nothing lingers if this actor is ever revived/reset.
        hate_list.clear();
    }

    if let Some(npc_id) = npc_id
        && let Some(director) = &mut instance.director
    {
        director.on_actor_death(npc_id, position.unwrap(), from_actor_id);
    }

    instance.cancel_actor_tasks(from_actor_id);

    if let Some(actor) = instance.find_actor_mut(from_actor_id)
        && let NetworkedActor::Npc {
            spawn, timeline, ..
        } = actor
    {
        let mut new_timeline_states = Vec::new();

        for action in &timeline.on_death {
            match action {
                TimepointData::TimelineState { states } => {
                    let gimmick_id = spawn.gimmick_id;
                    new_timeline_states.push((gimmick_id, states.clone()));
                }
                _ => unimplemented!(),
            }
        }

        for (gimmick_id, states) in new_timeline_states {
            let actor_id = instance.find_object_by_bind_layout_id(gimmick_id);
            if let Some(actor_id) = actor_id {
                set_shared_group_timeline_state(instance, &mut net, actor_id, &states);
            }
        }

        instance.insert_task(
            ClientId::default(),
            from_actor_id,
            DEAD_FADE_OUT_TIME,
            QueuedTaskData::DeadFadeOut {
                actor_id: from_actor_id,
            },
        );
    }
    drop(net);
    if hp_changed {
        update_actor_hp_mp(network, instance, from_actor_id);
    }
}

/// Updates other actors about this actor's HP and MP.
pub fn update_actor_hp_mp(
    network: Arc<Mutex<NetworkState>>,
    instance: &mut Instance,
    target_actor_id: ObjectId,
) {
    instance.wake_encounter();
    if let Some(actor) = instance.find_actor_mut(target_actor_id)
        && actor.is_god_mode()
    {
        let common = actor.get_common_spawn_mut();
        common.health_points = common.max_health_points.max(1);
    }
    let mut send_kill_actor = false;

    {
        let Some(actor) = instance.find_actor(target_actor_id) else {
            return;
        };

        let common_spawn = actor.get_common_spawn();

        {
            let ipc = ServerZoneIpcSegment::new(ServerZoneIpcData::UpdateHpMpTp {
                hp: common_spawn.health_points,
                mp: common_spawn.resource_points,
                unk: 0,
            });
            let mut network = network.lock();
            network.send_in_range_inclusive_instance(
                target_actor_id,
                instance,
                FromServer::PacketSegment(ipc, target_actor_id),
                DestinationNetwork::ZoneClients,
            );
        }

        if common_spawn.health_points == 0 && common_spawn.mode != CharacterMode::Dead {
            send_kill_actor = true;
        }
    }

    send_dirty_status_effects(network.clone(), instance, target_actor_id);

    if send_kill_actor {
        kill_actor(network, instance, target_actor_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    #[ignore = "需要从工作区根目录读取配置中的国服 SqPack"]
    fn cn_paladin_confiteor_chain_uses_one_thousand_mp_per_spell() {
        let caster = ObjectId(0x1000_0001);
        let target = ObjectId(0x4000_0002);
        let client = ClientId::default();
        let mut instance = Instance::default();
        instance.insert_empty_actor(caster);
        let common = instance
            .find_actor_mut(caster)
            .unwrap()
            .get_common_spawn_mut();
        common.class_job = 19;
        common.level = 100;
        common.health_points = 1000;
        common.max_health_points = 1000;
        common.resource_points = 4000;
        common.max_resource_points = 10000;
        let mut dummy = kawari::ipc::zone::SpawnNpc::default();
        dummy.common.health_points = 100000;
        dummy.common.max_health_points = 100000;
        instance.insert_npc(target, dummy);

        let world = Arc::new(Mutex::new(WorldServer {
            instances: vec![instance],
            ..Default::default()
        }));
        let network = Arc::new(Mutex::new(NetworkState::default()));
        let game_data = Arc::new(Mutex::new(GameData::new()));
        let mut lua = KawariLua::new();
        lua.init(game_data.clone()).unwrap();
        let lua = Arc::new(Mutex::new(lua));

        let request = |action_id| ActionRequest {
            action_type: ActionType::Action,
            action_id,
            target: ObjectTypeId {
                object_id: target,
                ..Default::default()
            },
            ..Default::default()
        };
        for (action_id, expected_mp) in [
            (36921, 4000),
            (16459, 3000),
            (25748, 2000),
            (25749, 1000),
            (25750, 0),
        ] {
            let mut request = request(if action_id == 36921 { 36921 } else { 16459 });
            {
                let world = world.lock();
                let actor = world.instances[0].find_actor(caster).unwrap();
                assert_eq!(
                    resolve_player_action_id(actor, caster, &request, &mut game_data.lock(), false),
                    Some(action_id)
                );
            }
            request.action_id = action_id;
            execute_action(
                network.clone(),
                world.clone(),
                game_data.clone(),
                lua.clone(),
                client,
                caster,
                request,
                None,
            );
            assert_eq!(
                world.lock().instances[0]
                    .find_actor(caster)
                    .unwrap()
                    .get_common_spawn()
                    .resource_points,
                expected_mp
            );
        }
        execute_action(
            network.clone(),
            world.clone(),
            game_data.clone(),
            lua,
            client,
            caster,
            request(23),
            None,
        );
        let mut world = world.lock();
        let instance = &mut world.instances[0];
        assert!(
            instance
                .find_actor(target)
                .unwrap()
                .status_effects()
                .unwrap()
                .get(248)
                .is_some()
        );
        assert_eq!(
            super::super::effect::expire_effects(
                &network,
                instance,
                Instant::now() + Duration::from_secs(16)
            ),
            vec![(target, 248)]
        );
        assert!(
            instance
                .find_actor(target)
                .unwrap()
                .status_effects()
                .unwrap()
                .get(248)
                .is_none()
        );

        let mut game_data = game_data.lock();
        assert_eq!(
            job_adjusted_sheet_mp_cost(&mut game_data, 19, 63, 3541),
            4000
        );
        assert_eq!(
            job_adjusted_sheet_mp_cost(&mut game_data, 19, 64, 3541),
            2000
        );
    }

    #[tokio::test]
    #[ignore = "需要从工作区根目录读取配置中的国服 SqPack"]
    async fn cn_ley_lines_ground_request_sends_action_result_and_visible_circle() {
        use binrw::{BinRead, BinWrite};
        use kawari::ipc::zone::{ClientZoneIpcData, ClientZoneIpcSegment, ObjectKind};
        use std::io::Cursor;

        let caster = ObjectId(0x1000_0001);
        let client = ClientId::default();
        let mut wire = [0_u8; 40];
        wire[..4].copy_from_slice(&[0x14, 0, 0x6f, 0x02]);
        wire[16..28].copy_from_slice(&[0xf5, 0x0d, 0, 0, 0, 1, 3, 0, 0xff, 0xf8, 0xff, 0xf8]);
        let position = Vec3::new(-68.4, -194.0, -41.44);
        for (bytes, coordinate) in wire[28..].chunks_exact_mut(4).zip(position.to_array()) {
            bytes.copy_from_slice(&coordinate.to_le_bytes());
        }
        let ipc = ClientZoneIpcSegment::read_le_args(&mut Cursor::new(wire), (&24,)).unwrap();
        let ClientZoneIpcData::ActionRequestGroundTargeted(request) = ipc.data else {
            panic!("国服地面技能请求未解码");
        };

        let mut instance = Instance::default();
        instance.insert_empty_actor(caster);
        let common = instance
            .find_actor_mut(caster)
            .unwrap()
            .get_common_spawn_mut();
        common.class_job = 25;
        common.level = 100;
        common.health_points = 1000;
        common.position.0 = position;
        common.rotation = 1.25;
        let world = Arc::new(Mutex::new(WorldServer {
            instances: vec![instance],
            ..Default::default()
        }));
        let network = Arc::new(Mutex::new(NetworkState::default()));
        let (sender, mut messages) = tokio::sync::mpsc::channel(32);
        network.lock().clients.insert(
            client,
            (
                crate::ClientHandle {
                    id: client,
                    channel: sender,
                    actor_id: caster,
                    content_id: 0,
                    account_id: 0,
                },
                Default::default(),
            ),
        );
        let game_data = Arc::new(Mutex::new(GameData::new()));
        let mut lua = KawariLua::new();
        lua.init(game_data.clone()).unwrap();
        assert!(handle_action_messages(
            world.clone(),
            game_data,
            network,
            Arc::new(Mutex::new(lua)),
            &ToServer::ActionRequestGroundTargeted(client, caster, request),
        ));
        let (has_result, circle) = tokio::time::timeout(Duration::from_secs(3), async {
            let mut has_result = false;
            loop {
                match messages.recv().await.unwrap() {
                    FromServer::PacketSegment(packet, source) => {
                        if let ServerZoneIpcData::ActionEffect8(result) = packet.data {
                            assert_eq!(source, caster);
                            assert_eq!(result.header.action_id, 3573);
                            assert_eq!(result.header.source_sequence, 3);
                            assert_eq!(result.target_ids[0].object_id, caster);
                            has_result = true;
                        }
                    }
                    FromServer::SpawnObject(circle) => break (has_result, circle),
                    _ => {}
                }
            }
        })
        .await
        .expect("黑魔纹没有生成");
        assert!(has_result, "黑魔纹应该在技能结算后生成");
        assert_eq!(circle.kind, ObjectKind::AreaObject);
        assert_eq!(circle.base_id, 377);
        assert_eq!(circle.owner_id, caster);
        assert_eq!(circle.position.0, position);
        assert_eq!(circle.radius, 3.0);
        assert_eq!(circle.entity_id.0 >> 28, 4);
        let mut encoded = Cursor::new(Vec::new());
        circle.write_le(&mut encoded).unwrap();
        let bytes = encoded.into_inner();
        assert_eq!(&bytes[1..8], &[0x0b, 0x04, 0, 0x79, 1, 0, 0]);
        assert_eq!(&bytes[34..36], &[0xff, 0x7f]);
        let world = world.lock();
        let actor = world
            .find_actor_instance(caster)
            .unwrap()
            .find_actor(caster)
            .unwrap();
        assert!(
            actor
                .status_effects()
                .unwrap()
                .get(black_mage::STATUS_LEY_LINES)
                .is_some()
        );
    }

    #[test]
    fn legacy_damage_scripts_produce_magical_damage_through_the_action_runner() {
        use bitflags::Flags;
        use kawari::ipc::zone::SceneFlags;
        use std::{fs, path::Path};

        let scripts = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../resources/scripts");
        let lua = mlua::Lua::new();
        for flag in SceneFlags::FLAGS {
            lua.globals().set(flag.name(), flag.value().bits()).unwrap();
        }
        lua.globals()
            .set("DAMAGE_TYPE_MAGIC", DamageType::Magic)
            .unwrap();
        lua.globals()
            .set(
                "EffectsBuilder",
                lua.create_function(|_, ()| Ok(EffectsBuilder::default()))
                    .unwrap(),
            )
            .unwrap();
        lua.load(fs::read(scripts.join("Global.lua")).unwrap())
            .exec()
            .unwrap();
        let mut state = KawariLuaState::default();
        for group in fs::read_dir(scripts.join("actions")).unwrap() {
            for script in fs::read_dir(group.unwrap().path()).unwrap() {
                let path = script.unwrap().path();
                let contents = fs::read_to_string(&path).unwrap();
                if contents.contains(":damage(DAMAGE_KIND_NORMAL,") {
                    let (_, id) = path
                        .file_stem()
                        .unwrap()
                        .to_str()
                        .unwrap()
                        .rsplit_once('_')
                        .unwrap();
                    state.action_scripts.insert(
                        id.parse::<u32>().unwrap(),
                        path.to_str().unwrap().to_owned(),
                    );
                }
            }
        }
        assert!(state.action_scripts.contains_key(&152));
        let mut actions: Vec<_> = state.action_scripts.keys().copied().collect();
        actions.sort_unstable();
        lua.set_app_data(state);
        let lua = Arc::new(Mutex::new(KawariLua(lua)));
        let mut player = LuaPlayer {
            level: 100,
            base_parameters: BaseParameters {
                classjob_id: 25,
                level: 100,
                intelligence: 1000,
                magic_damage: 100,
                ..Default::default()
            },
            ..Default::default()
        };
        for action_id in actions {
            let request = ActionRequest {
                action_id,
                ..Default::default()
            };
            let result = execute_normal_action(lua.clone(), &request, &mut player, false)
                .unwrap_or_else(|| panic!("skill {action_id} should execute"));
            let damage = result
                .effects
                .iter()
                .find_map(|effect| match effect.0 {
                    TargetEffectKind::Damage {
                        damage_type: DamageType::Magic,
                        amount,
                        ..
                    } => Some(amount),
                    _ => None,
                })
                .unwrap_or_else(|| panic!("skill {action_id} should produce magical damage"));
            assert!(damage > 0, "skill {action_id} should deal positive damage");
            if action_id == 152 {
                assert_eq!(damage, player.base_parameters.calc_magical_damage(290));
            }
        }
    }

    #[test]
    fn lua_damage_rejects_bad_types_without_panicking() {
        let lua = mlua::Lua::new();
        lua.globals()
            .set("effects", EffectsBuilder::default())
            .unwrap();
        lua.globals().set("magic", DamageType::Magic).unwrap();
        lua.load("effects:damage(magic, 150); effects:damage(0, magic, 290)")
            .exec()
            .unwrap();
        for call in [
            "effects:damage(nil, 50)",
            "effects:damage(256, 50)",
            "effects:damage(-1, 50)",
            "effects:damage(5, magic, 50)",
        ] {
            assert!(lua.load(call).exec().is_err(), "{call}");
        }
        let effects = lua.globals().get::<mlua::AnyUserData>("effects").unwrap();
        let effects = effects.borrow::<EffectsBuilder>().unwrap();
        assert_eq!(effects.effects.len(), 2);
    }

    const BLAST_ARROW_READY: u16 = 2692;
    const BLAST_ARROW_READY_ALT: u16 = 3142;

    fn lose(effect_id: u16) -> TargetEffect {
        TargetEffect(TargetEffectKind::LoseEffect {
            param: 0,
            unk: [0; 3],
            effect_id,
        })
    }

    fn gain_target(effect_id: u16) -> TargetEffect {
        TargetEffect(TargetEffectKind::GainEffect {
            unk1: 0,
            unk2: 0,
            unk3: 0,
            effect_id,
            param: 0,
            duration: 30.0,
        })
    }

    fn gain_self(effect_id: u16) -> TargetEffect {
        TargetEffect(TargetEffectKind::GainEffectSelf {
            unk1: 0,
            unk2: 0,
            unk3: 0,
            effect_id,
            param: 0,
            duration: 30.0,
        })
    }

    /// Status gains have to survive into the array, or the client never plays the buff animation
    /// or writes the log line — songs and Raging Strikes were silent because the whole kind was
    /// filtered out. The kind itself is preserved: it encodes who the entry is for.
    #[test]
    fn status_gains_reach_the_client() {
        let effects = target_action_result_effects(&[gain_target(1821), gain_self(3867)]);

        assert!(matches!(
            effects[0].0,
            TargetEffectKind::GainEffect {
                effect_id: 1821,
                ..
            }
        ));
        assert!(matches!(
            effects[1].0,
            TargetEffectKind::GainEffectSelf {
                effect_id: 3867,
                ..
            }
        ));
    }

    /// A removal is announced over its own ActorControl, so it must not take a slot in here: the
    /// client writes each entry to the slot its `index` names, and a blank entry wipes slot 0.
    #[test]
    fn removals_take_no_entry() {
        let effects = target_action_result_effects(&[lose(2692)]);

        // The lose effect is filtered out, so slot 0 stays the default (no effect).
        assert_eq!(effects[0].0, TargetEffectKind::None);
    }

    /// The flags byte has to say "at source", or the client credits the buff to the action's
    /// target: Apex Arrow on a striking dummy announced the dummy gaining Blast Arrow Ready.
    #[test]
    fn a_gain_on_the_caster_is_flagged_at_source() {
        let effects = target_action_result_effects(&[gain_self(2692)]);

        let TargetEffectKind::GainEffectSelf { unk3, .. } = effects[0].0 else {
            panic!(
                "expected the gain to stay GainEffectSelf, got {:?}",
                effects[0].0
            );
        };
        assert_eq!(unk3 & EFFECT_FLAG_AT_SOURCE, EFFECT_FLAG_AT_SOURCE);
    }

    /// The wire layout Kawari writes must line up with the one the client reads. Field-for-field
    /// against a retail Sprint capture: `0E 00 00 14 00 00 AF 04`, which BossMod decodes as
    /// Type=14, Param2=20, Param4=0 (flags), Value=1199.
    #[test]
    fn a_gain_effect_serializes_to_the_retail_byte_layout() {
        use binrw::BinWrite;
        use std::io::Cursor;

        let effect = TargetEffect(TargetEffectKind::GainEffect {
            unk1: 0,
            unk2: 0,
            unk3: 0,
            effect_id: 1199,
            param: 20,
            duration: 30.0,
        });

        let mut cursor = Cursor::new(Vec::new());
        effect.write_le(&mut cursor).unwrap();

        assert_eq!(
            cursor.into_inner(),
            vec![0x0E, 0, 0, 0x14, 0, 0, 0xAF, 0x04]
        );
    }

    #[test]
    fn ice_spell_mp_gain_reaches_single_target_and_aoe_packets() {
        use binrw::BinWrite;
        use std::io::Cursor;

        let gain = TargetEffect(TargetEffectKind::MpGain {
            params: [0, 0, 0, 0, EFFECT_FLAG_AT_SOURCE],
            amount: 2500,
        });
        let effects = target_action_result_effects(&[gain]);
        let mut wire = Cursor::new(Vec::new());
        effects[0].write_le(&mut wire).unwrap();
        assert_eq!(wire.into_inner(), [0x0b, 0, 0, 0, 0, 0x80, 0xc4, 0x09]);

        let targets = [(ObjectTypeId::default(), TargetEffect::default()); 2];
        let Some(ServerZoneIpcData::ActionEffect8(aoe)) = build_aoe_effect_packet(
            ActionEffectHeader::default(),
            &targets,
            Default::default(),
            Some(gain),
        ) else {
            panic!("expected ActionEffect8");
        };
        assert_eq!(aoe.effects[0][1].0, gain.0);
        assert_eq!(aoe.effects[1][1].0, TargetEffectKind::None);
    }

    #[test]
    fn between_the_lines_effect_and_ground_position_match_the_replay_layout() {
        use binrw::BinWrite;
        use std::io::Cursor;

        let caster = ObjectTypeId {
            object_id: ObjectId(1),
            ..Default::default()
        };
        let effect = TargetEffect(TargetEffectKind::Teleport {
            unk: [0; 5],
            territory: 0,
        });
        let header = ActionEffectHeader {
            target_count: 1,
            ..Default::default()
        };
        let center = kawari::common::Position(glam::Vec3::ZERO);
        let packet = build_aoe_effect_packet(header, &[(caster, effect)], center, None).unwrap();
        let mut wire = Cursor::new(Vec::new());
        packet.write_le(&mut wire).unwrap();
        let wire = wire.into_inner();
        assert_eq!(&wire[42..50], &[61, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(&wire[560..568], &[1, 0, 0, 0, 0, 0, 0, 0]);
        assert_eq!(&wire[624..630], &[0xff, 0x7f, 0xff, 0x7f, 0xff, 0x7f]);
    }

    /// Only the ids the caster really holds are reported, so the client is not told twice about
    /// one removal. Blast Arrow declares both of its Ready ids, but only one is ever present.
    #[test]
    fn held_lost_statuses_skip_ids_the_actor_does_not_have() {
        let mut instance = Instance::default();
        let actor_id = ObjectId(1);
        instance.insert_empty_actor(actor_id);

        if let Some(actor) = instance.find_actor_mut(actor_id)
            && let Some(status_effects) = actor.status_effects_mut()
        {
            status_effects.add(BLAST_ARROW_READY, 0, 10.0);
        }

        let effects = [lose(BLAST_ARROW_READY), lose(BLAST_ARROW_READY_ALT)];
        let held = collect_held_lost_statuses(&instance, actor_id, &effects);

        assert_eq!(held, vec![BLAST_ARROW_READY]);
    }

    fn grant(recipient: ObjectId, effect_id: u16) -> StatusGrant {
        StatusGrant {
            recipient,
            effect_id,
            param: 0,
            duration: 30.0,
        }
    }

    /// A gain aimed at the action's target is attributed to that target, so the recipient is already
    /// covered by the effect array (path 1) and must not also get a cat 23.
    #[test]
    fn a_targeted_gain_is_reported_as_notified() {
        let (target, caster) = (ObjectId(10), ObjectId(20));
        let effects = [gain_target(1821)];
        let notified = wire_notified_status_pairs(&effects, 1, target, caster);
        assert_eq!(notified, vec![(target, 1821)]);
    }

    /// A self gain is credited to the caster, not the target. A naive implementation that credited
    /// the target would then also cat-23 the caster, double-notifying.
    #[test]
    fn a_self_gain_is_credited_to_the_caster() {
        let (target, caster) = (ObjectId(10), ObjectId(20));
        let effects = [gain_self(3867)];
        let notified = wire_notified_status_pairs(&effects, 1, target, caster);
        assert_eq!(notified, vec![(caster, 3867)]);
    }

    /// When the action is self-targeted (target == caster), a single gain yields exactly one pair,
    /// so it can never double-notify however the entry was authored.
    #[test]
    fn a_self_targeted_action_yields_one_pair_per_status() {
        let caster = ObjectId(20);
        let effects = [gain_target(1821)];
        let notified = wire_notified_status_pairs(&effects, 1, caster, caster);
        assert_eq!(notified, vec![(caster, 1821)]);
    }

    /// Only the first `wire_effect_count` slots reach the wire. A 9th gain dropped by the 8-slot cap
    /// is not notified via path 1, so it must fall through to path 2.
    #[test]
    fn an_entry_dropped_by_the_slot_cap_is_not_notified() {
        let (target, caster) = (ObjectId(10), ObjectId(20));
        let effects: Vec<TargetEffect> = (0..9).map(|i| gain_target(100 + i)).collect();
        let notified = wire_notified_status_pairs(&effects, 8, target, caster);
        assert_eq!(notified.len(), 8);
        assert!(!notified.contains(&(target, 108)));
    }

    /// A grant to a third party (not in the wire's notified set) needs a cat 23 to reach them.
    #[test]
    fn a_grant_to_a_third_party_needs_an_actor_control() {
        let partner = ObjectId(30);
        let grants = [grant(partner, 1821)];
        let notified = vec![(ObjectId(10), 1821)];
        let kept = grants_needing_actor_control(&grants, &notified);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].recipient, partner);
        assert_eq!(kept[0].effect_id, 1821);
    }

    /// A grant whose pair is already in the outgoing effect array must be dropped, or the recipient
    /// is notified twice. This is the regression test for the rolled-back `inform_players` flip.
    #[test]
    fn a_grant_already_covered_by_the_packet_is_dropped() {
        let target = ObjectId(10);
        let grants = [grant(target, 1821)];
        let notified = vec![(target, 1821)];
        let kept = grants_needing_actor_control(&grants, &notified);
        assert!(kept.is_empty());
    }

    /// The same grant twice (a script buffing one actor with one status in one action) notifies once.
    #[test]
    fn duplicate_grants_notify_once() {
        let partner = ObjectId(30);
        let grants = [grant(partner, 1821), grant(partner, 1821)];
        let kept = grants_needing_actor_control(&grants, &[]);
        assert_eq!(kept.len(), 1);
    }

    fn player_id_set(ids: &[ObjectId]) -> std::collections::HashSet<ObjectId> {
        ids.iter().copied().collect()
    }

    /// Recipients are the party members present as Players in the caster's instance, in party order,
    /// with the caster excluded.
    #[test]
    fn party_recipients_are_present_players_excluding_caster() {
        let caster = ObjectId(1);
        let members = [caster, ObjectId(2), ObjectId(3)];
        let present = player_id_set(&[caster, ObjectId(2), ObjectId(3)]);
        let recipients = party_player_recipients(caster, &members, &present);
        assert_eq!(recipients, vec![ObjectId(2), ObjectId(3)]);
    }

    /// A member who is not present in the caster's instance (offline / in another instance / an NPC,
    /// i.e. absent from the Player id set) is excluded.
    #[test]
    fn party_recipients_exclude_members_not_in_instance() {
        let caster = ObjectId(1);
        let members = [caster, ObjectId(2), ObjectId(3)];
        // Member 3 is not a present Player.
        let present = player_id_set(&[caster, ObjectId(2)]);
        let recipients = party_player_recipients(caster, &members, &present);
        assert_eq!(recipients, vec![ObjectId(2)]);
    }

    /// Party order is preserved and duplicate member entries collapse to one recipient.
    #[test]
    fn party_recipients_preserve_order_and_dedup() {
        let caster = ObjectId(1);
        let members = [ObjectId(3), ObjectId(2), ObjectId(3)];
        let present = player_id_set(&[ObjectId(2), ObjectId(3)]);
        let recipients = party_player_recipients(caster, &members, &present);
        assert_eq!(recipients, vec![ObjectId(3), ObjectId(2)]);
    }

    /// A solo caster (empty party) yields no recipients.
    #[test]
    fn party_recipients_empty_when_no_party() {
        let caster = ObjectId(1);
        let present = player_id_set(&[caster]);
        let recipients = party_player_recipients(caster, &[], &present);
        assert!(recipients.is_empty());
    }

    /// A 2964 status with param=6 yields +6% damage regardless of the actor's own Bard combat_state
    /// (which is 0 for a fresh Player). This pins the read-site sourcing the bonus from the status
    /// param, so a propagated Radiant Finale scales for a non-caster.
    #[test]
    fn radiant_finale_bonus_comes_from_status_param() {
        let mut instance = Instance::default();
        let actor_id = ObjectId(1);
        instance.insert_empty_actor(actor_id);
        if let Some(actor) = instance.find_actor_mut(actor_id)
            && let Some(status_effects) = actor.status_effects_mut()
        {
            status_effects.add(STATUS_RADIANT_FINALE, 6, 20.0);
        }

        let actor = instance.find_actor(actor_id);
        let modifiers = action_damage_modifiers(actor);
        // 1000 base damage * (100 + 6)% = 1060.
        assert_eq!(modifiers.apply_base_damage(1000), 1060);
    }

    #[test]
    fn encounter_damage_down_uses_its_percentage() {
        let mut instance = Instance::default();
        let id = ObjectId(1);
        instance.insert_empty_actor(id);
        let effects = instance.find_actor_mut(id).unwrap().status_effects_mut().unwrap();
        effects.add(2911, 50, 30.0);
        assert_eq!(action_damage_modifiers(instance.find_actor(id)).apply_base_damage(1000), 500);
    }
}
