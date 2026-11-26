//! 原生 C# 作者接口使用的世界服操作，在当前副本的已验证批次中执行。
use super::*;
use crate::server::effect::{remove_source_with_reason, send_effects_list_with};

#[derive(Debug, Clone, PartialEq)]
pub enum ScriptTask {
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
            omen_delay: 0,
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
        }
    }
    pub(in crate::server) fn script_event(&mut self, mut event: serde_json::Value) {
        if let Some(controller) = &mut self.external {
            event["time"] = self
                .battle_started_at
                .map_or(0.0, |t| t.elapsed().as_secs_f64())
                .into();
            controller.event(event);
        }
    }

    pub(super) fn release_script_statuses(&mut self) {
        self.runtime.status_revisions.clear();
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
                instance.director.as_mut().unwrap().script_event(
                    serde_json::json!({"kind":"script_status_rejected","application":token}),
                );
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
                director.script_event(
                    serde_json::json!({"kind":"script_status_rejected","application":token}),
                );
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
