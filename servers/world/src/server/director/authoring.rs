//! 原生 C# 作者接口使用的世界服操作，在当前副本的已验证批次中执行。
use super::*;
use crate::server::actor::EncounterDamageModifier;
use crate::server::effect::{remove_source_with_reason, send_effects_list_with};
use kawari::ipc::zone::{ServerNoticeFlags, ServerNoticeMessage};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum EventObjectSelector {
    Actor(ObjectId),
    Layout(u32),
}

#[derive(Debug, Clone, PartialEq)]
pub enum ScriptTask {
    SetPlayerDamageModifier { actor: ObjectId, token: u64, modifier: EncounterDamageModifier },
    RemovePlayerDamageModifier { actor: ObjectId, token: u64 },
    ClearPlayerDamageModifiers,
    Notice { player: Option<ObjectId>, text: String },
    SetAutoAttackEnabled { actor: ObjectId, enabled: bool },
    SetEventObjectState {
        target: EventObjectSelector,
        state: EventState,
    },
    Apply {
        actor: ObjectId,
        id: u16,
        source: ObjectId,
        stacks: u16,
        duration: f32,
        token: u64,
    },
    Refresh {
        token: u64,
        duration: f32,
        stacks: Option<u16>,
    },
    Remove {
        token: u64,
    },
    Damage {
        source: ObjectId,
        action: Option<u32>,
        amount: u32,
        targets: Vec<ObjectId>,
        origin: Position,
    },
}

pub(super) fn register(methods: &mut impl UserDataMethods<LuaDirector>) {
    methods.add_method_mut(
        "set_player_damage_modifier",
        |_, this, (actor, token, kind, multiplier, outgoing, status): (u32, u64, Option<DamageType>, f64, bool, Option<u64>)| {
            if token == 0 || !multiplier.is_finite() || multiplier < 0.0
                || (outgoing && (kind.is_some() || multiplier > 1.0))
            {
                return Err(mlua::Error::runtime("玩家伤害倍率无效"));
            }
            this.tasks.push(LuaDirectorTask::Authored(ScriptTask::SetPlayerDamageModifier {
                actor: ObjectId(actor), token,
                modifier: EncounterDamageModifier { kind, multiplier, outgoing, status },
            }));
            Ok(())
        },
    );
    methods.add_method_mut("remove_player_damage_modifier", |_, this, (actor, token): (u32, u64)| {
        this.tasks.push(LuaDirectorTask::Authored(ScriptTask::RemovePlayerDamageModifier {
            actor: ObjectId(actor), token,
        }));
        Ok(())
    });
    methods.add_method_mut("set_auto_attack_enabled", |_, this, (actor, enabled): (u32, bool)| {
        this.tasks.push(LuaDirectorTask::Authored(ScriptTask::SetAutoAttackEnabled {
            actor: ObjectId(actor),
            enabled,
        }));
        Ok(())
    });
    methods.add_method_mut("debug_message", |_, this, message: String| {
        let message = message.replace(['\0', '\x02', '\x03'], " ");
        let mut text = format!("[DEBUG] {message}");
        // ServerNotice 的固定文本字段为 775 字节，留一字节给结尾的 NUL。
        text.truncate(text.floor_char_boundary(774));
        this.tasks.push(LuaDirectorTask::Authored(ScriptTask::Notice { player: None, text }));
        Ok(())
    });
    methods.add_method_mut("set_event_object_state", |_, this, (actor, state): (u32, u8)| {
        this.tasks.push(LuaDirectorTask::Authored(ScriptTask::SetEventObjectState {
            target: EventObjectSelector::Actor(ObjectId(actor)),
            state: EventState::from_bits_retain(state),
        }));
        Ok(())
    });
    methods.add_method_mut("set_event_object_state_by_layout", |_, this, (layout, state): (u32, u8)| {
        if layout == 0 {
            return Err(mlua::Error::runtime("EObj 的 Layout ID 必须大于零"));
        }
        this.tasks.push(LuaDirectorTask::Authored(ScriptTask::SetEventObjectState {
            target: EventObjectSelector::Layout(layout),
            state: EventState::from_bits_retain(state),
        }));
        Ok(())
    });
    methods.add_method_mut(
        "cast_circle",
        |lua, this, (actor, action, center, radius, seconds, damage, token, omen_delay, physical, result): (
            u32, u32, Value, f32, f32, u32, u64, Option<u8>, Option<bool>, Option<Table>,
        )| {
            validate_seconds(seconds)?;
            let cast_result = result.as_ref().map(scripted::CastResultPresentation::from_lua).transpose()?;
            let impact_at = seconds + cast_result.as_ref().map_or(0.0, |result| result.delay);
            validate_seconds(impact_at)?;
            if cast_result.as_ref().is_some_and(|result| result.animation_only && (damage != 0 || !result.continue_action)) {
                return Err(mlua::Error::runtime("纯演出读条须使用动作衔接并且伤害为零"));
            }
            let origin: Position = lua.from_value(center)?;
            if action == 0 || !origin.0.is_finite() || !radius.is_finite() || radius < 0.0 {
                return Err(mlua::Error::runtime("圆形读条的技能、中心或半径无效"));
            }
            let source = ObjectId(actor);
            let rotation = this.actor(actor).map_or(0.0, |actor| actor.rotation);
            this.tasks.push(LuaDirectorTask::CastBar {
                source_id: source,
                application: Some(token),
                action_id: action,
                cast_time: seconds,
                omen_delay: omen_delay.unwrap_or(0),
                target_id: source,
                spell_id: None,
                position: Some(origin),
            });
            // 同一批次启动读条和世界服计时。取消读条或重置会使伤害任务的令牌失效。
            this.tasks.push(LuaDirectorTask::ResolveAoe(PendingAoe {
                rules: scripted::HitRules {
                    animation_target: Some(source),
                    physical: physical.unwrap_or(false),
                    cast_result,
                    ..Default::default()
                },
                guard: None,
                completes_cast: true,
                cast_token: None,
                omen_caster: None,
                omen_token: None,
                shape: AoeShape::Circle { radius },
                origin,
                rotation,
                delay: impact_at,
                action_id: action,
                damage,
                source_id: source,
                effect_source: None,
            }));
            Ok(())
        },
    );
    methods.add_method_mut("arm_damage_trigger", |_, this, actor: u32| {
        this.tasks.push(LuaDirectorTask::ArmDamageTrigger(ObjectId(actor)));
        Ok(())
    });
    methods.add_method_mut(
        "map_effect_once",
        |_, this, (index, timeline_id, state): (u8, u16, u16)| {
            this.tasks.push(LuaDirectorTask::MapEffect {
                index,
                timeline_id,
                state,
                persistent: false,
            });
            Ok(())
        },
    );
    methods.add_method_mut(
        "apply_script_status",
        |_, this, (actor, id, stacks, duration, source, token): (u32, u16, u16, f32, u32, u64)| {
            validate_seconds(duration)?;
            if duration == 0.0 || token == 0 || id == 0 {
                return Err(mlua::Error::runtime("状态参数无效"));
            }
            this.tasks
                .push(LuaDirectorTask::Authored(ScriptTask::Apply {
                    actor: ObjectId(actor),
                    id,
                    stacks,
                    duration,
                    source: ObjectId(source),
                    token,
                }));
            Ok(())
        },
    );
    methods.add_method_mut(
        "refresh_script_status",
        |_, this, (token, duration, stacks): (u64, f32, Option<u16>)| {
            validate_seconds(duration)?;
            if duration == 0.0 {
                return Err(mlua::Error::runtime("刷新时间必须大于零"));
            }
            this.tasks
                .push(LuaDirectorTask::Authored(ScriptTask::Refresh {
                    token,
                    duration,
                    stacks,
                }));
            Ok(())
        },
    );
    methods.add_method_mut("remove_script_status", |_, this, token: u64| {
        this.tasks
            .push(LuaDirectorTask::Authored(ScriptTask::Remove { token }));
        Ok(())
    });
    methods.add_method_mut("damage_targets", |lua, this, p: Table| {
        let mut targets = p.get::<Vec<u32>>("targets")?;
        targets.sort_unstable();
        targets.dedup();
        let origin: Position = lua.from_value(p.get("pos")?)?;
        if !origin.0.is_finite() {
            return Err(mlua::Error::runtime("伤害位置无效"));
        }
        this.tasks
            .push(LuaDirectorTask::Authored(ScriptTask::Damage {
                source: ObjectId(p.get("source")?),
                action: p.get("action")?,
                amount: p.get("damage")?,
                targets: targets.into_iter().map(ObjectId).collect(),
                origin,
            }));
        Ok(())
    });
}

impl DirectorData {
    pub(super) fn matches_cast(&self, actor: ObjectId, application: Option<u64>) -> bool {
        application.is_none()
            || self
                .runtime
                .active_casts
                .get(&actor)
                .and_then(|c| c.application)
                == application
    }
    pub(in crate::server) fn report_cast(&mut self, caster: ObjectId, completed: bool) {
        if let Some(token) = self
            .runtime
            .active_casts
            .get_mut(&caster)
            .and_then(|c| c.application.take())
        {
            self.script_event(
                serde_json::json!({"kind":"script_cast","application":token,"completed":completed}),
            );
        }
    }
    pub(in crate::server) fn remaining_cast(
        &self,
        caster: ObjectId,
        now: Instant,
    ) -> Option<ServerZoneIpcSegment> {
        let cast = self.runtime.active_casts.get(&caster)?;
        let remaining = cast.expires.checked_duration_since(now)?;
        if remaining.is_zero() || self.runtime.casts.get(&caster)?.0 != cast.token {
            return None;
        }
        Some(ServerZoneIpcSegment::new(ServerZoneIpcData::ActorCast {
            spell_id: cast.spell,
            action_type: ActionType::Action,
            omen_delay: cast.omen_at.saturating_duration_since(now).as_nanos()
                .div_ceil(100_000_000).min(u8::MAX as u128) as u8,
            action_id: cast.action,
            cast_time: remaining.as_secs_f32(),
            target: cast.target,
            rotation: cast.rotation,
            interruptible: false,
            ballista_entity_id: ObjectId::default(),
            position: cast.position,
        }))
    }
    pub(in crate::server) fn record_status_change(
        &mut self,
        change: StatusChange,
        token: Option<u64>,
        reason: &str,
        pos: Position,
    ) {
        if self.external.is_some() {
            let effect = change.effect;
            let revision = token.and_then(|id| {
                if change.gained {
                    let revision = self.runtime.status_revisions.entry(id).or_default();
                    *revision += 1;
                    Some(*revision)
                } else {
                    self.runtime.status_revisions.remove(&id)
                }
            });
            self.script_event(serde_json::json!({
                "kind":"status","gained":change.gained,"actor":change.actor.0,"id":effect.effect_id,
                "param":effect.param,"duration":effect.duration,"source":effect.source_actor_id.0,
                "application":token,"revision":revision,"reason":reason,"pos":pos.0.to_array()
            }));
        } else if self.battle_started_at.is_some() {
            self.runtime.status_changes.push(change);
            self.world_changed();
        }
    }
    pub(in crate::server) fn script_event(&mut self, mut event: serde_json::Value) {
        if let Some(controller) = &mut self.external {
            event["time"] = controller.event_time(self.battle_started_at).into();
            controller.event(event);
        }
    }

    pub(super) fn reject_script_status(&mut self, token: u64) {
        self.script_event(serde_json::json!({"kind":"script_status_rejected","application":token}));
    }

    pub(super) fn release_script_statuses(&mut self) {
        self.runtime.status_revisions.clear();
        // 清理任务可能被同一轮次的再次重置替换，执行后才清除此标记。
        if self.runtime.has_player_damage_modifiers {
            self.tasks.push(LuaDirectorTask::Authored(ScriptTask::ClearPlayerDamageModifiers));
        }
        for ((actor_id, id, source), _) in self.runtime.script_statuses.drain() {
            self.tasks.push(LuaDirectorTask::RemoveEffect {
                actor_id,
                id,
                source: Some(source),
            });
        }
    }
}

pub(super) fn execute(
    task: &ScriptTask,
    network: Arc<Mutex<NetworkState>>,
    instance: &mut Instance,
) {
    use ScriptTask::*;
    let key_for = |instance: &Instance, token: u64| {
        instance
            .director
            .as_ref()?
            .runtime
            .script_statuses
            .iter()
            .find_map(|(&key, &value)| (value == token).then_some(key))
    };
    match *task {
        SetPlayerDamageModifier { actor, token, modifier } => {
            let bound_status_active = modifier.status.is_none_or(|status| {
                instance.director.as_ref().is_some_and(|director| director.runtime.script_statuses
                    .iter().any(|((target, _, _), id)| *target == actor && *id == status))
            });
            if bound_status_active && let Some(NetworkedActor::Player { spawn, encounter_damage, .. }) =
                instance.find_actor_mut(actor)
                && spawn.common.health_points > 0
            {
                encounter_damage.insert(token, modifier);
                instance.director.as_mut().unwrap().runtime.has_player_damage_modifiers = true;
            }
        }
        RemovePlayerDamageModifier { actor, token } => {
            if let Some(NetworkedActor::Player { encounter_damage, .. }) = instance.find_actor_mut(actor) {
                encounter_damage.remove(&token);
            }
        }
        ClearPlayerDamageModifiers => {
            for actor in instance.actors.values_mut() {
                if let NetworkedActor::Player { encounter_damage, .. } = actor {
                    encounter_damage.clear();
                }
            }
            instance.director.as_mut().unwrap().runtime.has_player_damage_modifiers = false;
        }
        SetAutoAttackEnabled { actor, enabled } => {
            if let Some(NetworkedActor::Npc { auto_attack_enabled, .. }) = instance.find_actor_mut(actor) {
                *auto_attack_enabled = enabled;
            }
        }
        Notice { player, ref text } => {
            let notice = ServerZoneIpcSegment::new(ServerZoneIpcData::ServerNoticeMessage(
                ServerNoticeMessage {
                    flags: ServerNoticeFlags::CHAT_LOG,
                    message: text.clone(),
                },
            ));
            let mut network = network.lock();
            for (&id, actor) in &instance.actors {
                if player.is_none_or(|requester| requester == id) && actor.get_player_spawn().is_some() {
                    network.send_to_by_actor_id(
                        id,
                        FromServer::PacketSegment(notice.clone(), id),
                        DestinationNetwork::ZoneClients,
                    );
                }
            }
        }
        SetEventObjectState { target, state } => {
            let actor_id = match target {
                EventObjectSelector::Actor(id) => id,
                EventObjectSelector::Layout(layout) => {
                    let mut matching = instance.actors.iter().filter_map(|(&id, actor)| match actor {
                        NetworkedActor::Object { object, .. }
                            if object.kind == ObjectKind::EventObj && object.layout_id == layout => Some(id),
                        _ => None,
                    });
                    let (Some(id), None) = (matching.next(), matching.next()) else {
                        tracing::warn!(layout, "当前副本内无法通过 Layout ID 唯一定位 EObj");
                        return;
                    };
                    id
                }
            };
            let Some(NetworkedActor::Object { object, .. }) = instance.find_actor_mut(actor_id) else {
                return;
            };
            if object.kind != ObjectKind::EventObj {
                return;
            }
            object.event_state = state;
            network.lock().send_ac_in_range_instance(
                instance,
                actor_id,
                ActorControlCategory::SetEventState { state },
            );
        }
        Apply {
            actor,
            id,
            source,
            stacks,
            duration,
            token,
        } => {
            let key = (actor, id, source);
            if key_for(instance, token).is_some()
                || instance.find_actor(source).is_none()
                || !instance.find_actor(actor).is_some_and(|a| {
                    a.status_effects().is_some() && a.get_common_spawn().health_points > 0
                })
            {
                instance.director.as_mut().unwrap().reject_script_status(token);
                return;
            }
            if instance
                .director
                .as_ref()
                .unwrap()
                .runtime
                .script_statuses
                .contains_key(&key)
            {
                remove_source_with_reason(&network, instance, actor, id, source, "Replaced");
            }
            instance
                .director
                .as_mut()
                .unwrap()
                .runtime
                .script_statuses
                .insert(key, token);
            instance
                .find_actor_mut(actor)
                .unwrap()
                .status_effects_mut()
                .unwrap()
                .scope_authored_status(id, true);
            gain_effect_instance(network, instance, actor, id, stacks, duration, source, true);
            if instance
                .find_actor(actor)
                .and_then(|a| a.status_effects())
                .and_then(|s| s.get_from(id, source))
                .is_none()
            {
                let director = instance.director.as_mut().unwrap();
                director.runtime.script_statuses.remove(&key);
                director.reject_script_status(token);
                update_status_scope(instance, actor, id);
            }
        }
        Refresh {
            token,
            duration,
            stacks,
        } => {
            if let Some((actor, id, source)) = key_for(instance, token)
                && let Some(effect) = instance
                    .find_actor(actor)
                    .and_then(|a| a.status_effects())
                    .and_then(|s| s.get_from(id, source))
            {
                gain_effect_instance(
                    network,
                    instance,
                    actor,
                    id,
                    stacks.unwrap_or(effect.param),
                    duration,
                    source,
                    true,
                );
            }
        }
        Remove { token } => {
            if let Some((actor, id, source)) = key_for(instance, token)
                && remove_source_with_reason(&network, instance, actor, id, source, "Script")
                    .is_some()
            {
                send_effects_list_with(&mut network.lock(), instance, actor);
            }
        }
        Damage {
            source,
            action,
            amount,
            ref targets,
            origin,
        } => {
            // 同一批次随后可以回收来源 Helper，必须在下一条命令之前完成即时伤害。
            let guard = instance
                .director
                .as_ref()
                .unwrap()
                .runtime
                .guard(source, source);
            resolve_aoe_with_presentation(
                network,
                instance,
                PendingAoe {
                    rules: scripted::HitRules {
                        targets: Some(targets.clone()),
                        ..Default::default()
                    },
                    guard: Some(guard),
                    completes_cast: false,
                    cast_token: None,
                    omen_caster: None,
                    omen_token: None,
                    shape: AoeShape::Everyone,
                    origin,
                    rotation: 0.0,
                    delay: 0.0,
                    action_id: action.unwrap_or_default(),
                    damage: amount,
                    source_id: source,
                    effect_source: None,
                },
                action.is_some(),
            );
        }
    }
}

pub(in crate::server) fn update_status_scope(instance: &mut Instance, actor: ObjectId, id: u16) {
    let owned = instance.director.as_ref().is_some_and(|d| {
        d.runtime
            .script_statuses
            .keys()
            .any(|&(target, effect, _)| target == actor && effect == id)
    });
    if let Some(statuses) = instance
        .find_actor_mut(actor)
        .and_then(|a| a.status_effects_mut())
    {
        statuses.scope_authored_status(id, owned);
    }
}
