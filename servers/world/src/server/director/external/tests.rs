//! C# 桥接的批次原子性、协议边界和真实子进程回归。
use super::*;

// 历史副本只解包到独立测试目录。运行中的世界服读取 manifest 指向的正式源码。
struct ArchivedEncounters(std::path::PathBuf);

impl ArchivedEncounters {
    fn load(root: &Path) -> Self {
        let path = std::env::temp_dir().join(format!("kawari-history-{}-{}", std::process::id(), fastrand::u64(..)));
        std::fs::create_dir(&path).unwrap();
        let directory = Self(path);
        let file = std::fs::File::open(root.join("tools/archive/20261126_csharp_encounters.zip")).unwrap();
        zip::ZipArchive::new(file).unwrap().extract(&directory.0).unwrap();
        directory
    }
    fn definitions(&self) -> std::path::PathBuf {
        self.0.join("Definitions")
    }
}

impl Drop for ArchivedEncounters {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn director() -> DirectorData {
    super::super::tests::director()
}
fn op(method: &str, args: Json) -> Operation {
    Operation {
        method: method.into(),
        args: args.as_array().unwrap().clone(),
    }
}
fn spawn() -> Operation {
    op(
        "spawn_actor",
        json!(["actor",{"base":9020,"name":1,"hp":10000,"pos":{"x":100,"y":0,"z":100}}]),
    )
}

#[test]
fn batch_validation_is_atomic_and_resolves_new_actors() {
    let mut d = director();
    let batch = vec![
        spawn(),
        op("set_targetable", json!([{"actor":"actor"},true])),
    ];
    let draft = prepare(&d, &batch, false).unwrap();
    assert!(d.helpers.is_empty() && d.tasks.is_empty());
    d.apply_lua_director(draft);
    assert!(d.helpers.contains_key("actor"));
    let before = d.helpers.clone();
    let tasks = d.tasks.len();
    assert!(
        prepare(
            &d,
            &[
                spawn(),
                op("set_targetable", json!([{"actor":"missing"},true]))
            ],
            false
        )
        .is_err()
    );
    assert_eq!(d.helpers, before);
    assert_eq!(d.tasks.len(), tasks);
    assert!(
        prepare(
            &d,
            &[op("move_actor", json!([1,{"x":1e99,"y":0,"z":0},0,true]))],
            false
        )
        .is_err()
    );
}

#[test]
fn reply_rejects_wrong_sequence_unbounded_or_unknown_operations() {
    let mut reply = Reply {
        version: 1,
        seq: 2,
        commands: vec![],
        state: Json::Null,
    };
    assert!(validate_reply(&reply, 1).is_err());
    reply.seq = 1;
    reply.commands.push(op("execute_lua", json!(["invalid"])));
    assert!(validate_reply(&reply, 1).is_err());
    reply.commands = vec![spawn(); 4097];
    assert!(validate_reply(&reply, 1).is_err());
    reply.commands = vec![spawn()];
    assert!(validate_reply(&reply, 1).is_ok());
}

#[test]
fn reset_discards_old_reply_and_stop_drops_queues() {
    let mut c = Controller::new(Config {
        executable: "missing".into(),
        args: vec![],
        flag: 0,
    });
    c.event(json!({"kind":"death"}));
    c.stop();
    assert!(c.events.is_empty() && c.pending.is_none() && c.stopped);
    c.event(json!({"kind":"death"}));
    assert!(c.events.is_empty());
    c.reset();
    assert!(!c.stopped && !c.ready);
    for _ in 0..4097 { c.event(json!({"kind":"test"})); }
    assert_eq!(c.events.len(), 4096);
    assert!(c.error.is_some());
}

#[test]
fn encounter_tick_polls_external_before_battle() {
    let mut d = director();
    // 显式错误能确认外层真实 tick 已调用控制器，避免仅测试内部轮询遗漏启动门槛。
    d.external = Some(Controller::disabled("entry-poll-probe".into()));
    let mut instance = Instance {
        director: Some(d),
        ..Default::default()
    };
    let player = ObjectId(1);
    instance.insert_empty_actor(player);
    let common = instance
        .find_actor_mut(player)
        .unwrap()
        .get_common_spawn_mut();
    common.health_points = 1000;
    common.max_health_points = 1000;
    encounter_tick(&mut instance, Instant::now());
    let d = instance.director.as_ref().unwrap();
    assert!(
        matches!(d.vars.get("controller.error"), Some(EncounterVar::Str(value)) if value == "entry-poll-probe")
    );
    assert!(d.battle_started_at.is_none());
}

#[test]
fn authored_statuses_keep_independent_sources_and_world_reasons() {
    use kawari::common::CharacterMode;
    use super::super::authoring::{execute, ScriptTask};
    let mut d = director();
    d.external = Some(Controller::new(Config { executable: String::new(), args: vec![], flag: 0 }));
    let mut i = Instance { director: Some(d), ..Default::default() };
    let net = Arc::new(Mutex::new(NetworkState::default()));
    let target = ObjectId(5);
    for actor in [target, ObjectId(9), ObjectId(11)] {
        i.insert_empty_actor(actor);
        i.find_actor_mut(actor).unwrap().get_common_spawn_mut().health_points = 60;
    }
    let apply = |instance: &mut Instance, source, token| execute(&ScriptTask::Apply {
        actor: target, id: 18, source: ObjectId(source), stacks: 1, duration: 8., token,
    }, net.clone(), instance);
    apply(&mut i, 9, 1);
    apply(&mut i, 11, 2);
    apply(&mut i, 9, 3);
    execute(&ScriptTask::Refresh { token: 3, duration: 60., stacks: Some(2) }, net.clone(), &mut i);
    assert_eq!(i.find_actor(target).unwrap().status_effects().unwrap().get_from(18,ObjectId(9)).unwrap().param, 2);
    assert_eq!(crate::server::effect::expire_effects(&net, &mut i, Instant::now() + Duration::from_secs(10)), [(target, 18)]);
    let pos = Position(Vec3::new(42., 3., 58.));
    i.find_actor_mut(target).unwrap().get_common_spawn_mut().position = pos;
    crate::server::effect::remove_source_with_reason(&net, &mut i, target, 18, ObjectId(9), "Dispelled").unwrap();
    apply(&mut i, 9, 4);
    crate::server::set_character_mode(&mut i, &mut net.lock(), target, CharacterMode::Dead, 0);
    crate::server::set_character_mode(&mut i, &mut net.lock(), target, CharacterMode::Dead, 0);
    crate::server::set_character_mode(&mut i, &mut net.lock(), target, CharacterMode::Normal, 0);
    apply(&mut i, 9, 5);
    net.lock().remove_actor(&mut i, target);
    let d = i.director.as_ref().unwrap();
    let events = &d.external.as_ref().unwrap().events;
    let removed: Vec<_> = events.iter().filter(|e| e["gained"] == false)
        .map(|e| (e["application"].as_u64().unwrap(), e["reason"].as_str().unwrap())).collect();
    assert_eq!(removed, [(1,"Replaced"),(2,"Expired"),(3,"Dispelled"),(4,"Death"),(5,"Left")]);
    assert_eq!(events.iter().find(|e| e["reason"] == "Dispelled").unwrap()["pos"], json!([42.,3.,58.]));
    for kind in ["player_died", "player_revived", "player_left"] {
        assert_eq!(events.iter().filter(|e| e["kind"] == kind).count(), 1);
    }
    assert!(events.windows(2).all(|e| e[1]["eventSeq"].as_u64().unwrap() == 1 + e[0]["eventSeq"].as_u64().unwrap()));
    assert!(d.runtime.script_statuses.is_empty());
}

#[test]
#[ignore = "需要 Release C# 宿主；从真实 encounter_tick 验证五绝入场木桩"]
fn real_instance_entry_initializes_all_five_dummies_before_combat() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let history = ArchivedEncounters::load(&root);
    for content in ["d2az", "z3oy", "r1fz", "n4gw", "z3oz"] {
        let config = Config {
            executable: root
                .join("controllers/EncounterHost/bin/Release/net10.0/EncounterHost.exe")
                .to_string_lossy()
                .into(),
            args: vec![
                "--definitions".into(),
                history.definitions()
                    .to_string_lossy()
                    .into(),
                "--content".into(),
                content.into(),
            ],
            flag: 1,
        };
        let mut d = director();
        d.external = Some(Controller::new(config));
        let mut instance = Instance {
            director: Some(d),
            ..Default::default()
        };
        encounter_tick(&mut instance, Instant::now());
        assert!(
            instance
                .director
                .as_ref()
                .unwrap()
                .external
                .as_ref()
                .unwrap()
                .worker
                .is_none(),
            "空实例不得启动进程"
        );
        let player = ObjectId(1);
        instance.insert_empty_actor(player);
        {
            let common = instance
                .find_actor_mut(player)
                .unwrap()
                .get_common_spawn_mut();
            common.health_points = 10000;
            common.max_health_points = 10000;
            common.position = Position(Vec3::new(100.0, 0.0, 80.0));
        }
        encounter_tick(&mut instance, Instant::now());
        assert!(
            instance
                .director
                .as_ref()
                .unwrap()
                .external
                .as_ref()
                .unwrap()
                .worker
                .is_some(),
            "{content} 入场没有启动 C#，不能等待尚未生成的木桩开战"
        );
        let wait_for_dummy = |instance: &mut Instance| {
            let deadline = Instant::now() + Duration::from_secs(30);
            loop {
                encounter_tick(instance, Instant::now());
                let d = instance.director.as_ref().unwrap();
                assert!(
                    !d.vars.contains_key("controller.error"),
                    "{content}: {:?}",
                    d.vars
                );
                if let Some(id) = d.helpers.get("trigger") {
                    return *id;
                }
                assert!(Instant::now() < deadline, "{content} 木桩生成超时");
                std::thread::sleep(Duration::from_millis(10));
            }
        };
        let dummy = wait_for_dummy(&mut instance);
        let d = instance.director.as_ref().unwrap();
        assert!(d.battle_started_at.is_none());
        assert_eq!(d.elapsed_secs, 0.0);
        assert!(d.tasks.iter().any(|task| matches!(task, LuaDirectorTask::SpawnScriptActor(actor) if actor.id == dummy && actor.base == 11744 && actor.visible && actor.targetable && actor.hp > 0)));
        assert!(
            d.tasks
                .iter()
                .any(|task| matches!(task, LuaDirectorTask::ArmHitTrigger(id) if *id == dummy))
        );
        assert!(
            d.tasks
                .iter()
                .any(|task| matches!(task, LuaDirectorTask::SetupMapEffects { .. }))
        );
        // 重置后仍未开战，也必须继续轮询以创建新木桩；手动停止则不得自行重启。
        if content == "d2az" {
            instance
                .director
                .as_mut()
                .unwrap()
                .controller_command("reset");
            assert_ne!(wait_for_dummy(&mut instance), dummy);
            instance
                .director
                .as_mut()
                .unwrap()
                .controller_command("stop");
            encounter_tick(&mut instance, Instant::now());
            let d = instance.director.as_ref().unwrap();
            assert!(d.helpers.is_empty() && d.external.as_ref().unwrap().worker.is_none());
        }
    }
}

#[test]
#[ignore = "先运行 EncounterHost.Tests，验证生成的所有实际原生批次"]
fn validate_csharp_full_encounter_trace() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../target/ultimate-analysis/csharp-commands.jsonl");
    let mut d = director();
    let mut count = 0;
    for (line, text) in BufReader::new(std::fs::File::open(path).unwrap())
        .lines()
        .enumerate()
    {
        let text = text.unwrap();
        if text.is_empty() {
            d = director();
            continue;
        }
        let reply: Reply = serde_json::from_str(&text).unwrap();
        validate_reply(&reply, reply.seq).unwrap();
        let draft = prepare(&d, &reply.commands, false)
            .unwrap_or_else(|e| panic!("第 {} 行原生批次无效: {e}", line + 1));
        d.apply_lua_director(draft);
        d.tasks.clear();
        count += 1;
    }
    assert!(count > 50000, "应完整验证所有单人及八人时间轴");
}

fn until(d: &mut DirectorData, condition: impl Fn(&DirectorData) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(45);
    loop {
        d.advance_external(Instant::now());
        if condition(d) {
            return;
        }
        assert!(
            !d.vars.contains_key("controller.error"),
            "控制器失败: {:?}",
            d.vars
        );
        assert!(Instant::now() < deadline, "等待 C# 实例超时");
        std::thread::sleep(Duration::from_millis(10));
    }
}

#[test]
#[ignore = "需要 Release C# 宿主和 config.yaml 指向的客户端数据，独立从仓库根目录执行"]
fn marked_tower_through_real_world_and_host() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let history = ArchivedEncounters::load(&root);
    let definitions = history.definitions();
    run_tower_world(&root, &definitions, false);
    let temp = std::env::temp_dir().join(format!("kawari-tower-{}-{}",std::process::id(),fastrand::u64(..)));
    std::fs::create_dir(&temp).unwrap();
    let source = temp.join("MarkedTower.cs");
    let scene = temp.join("Presentation.cs");
    std::fs::copy(definitions.join("Training/MarkedTower.cs"), &source).unwrap();
    std::fs::copy(root.join("controllers/EncounterHost.Tests/Fixtures/MarkedTowerPresentation.cs.txt"), &scene).unwrap();
    run_tower_world(&root, &temp, true);
    std::fs::remove_file(scene).unwrap();
    std::fs::remove_file(source).unwrap();
    std::fs::remove_dir(temp).unwrap();
}

fn run_tower_world(root: &Path, definitions: &Path, show: bool) {
    let config = Config {
        executable: root.join("controllers/EncounterHost/bin/Release/net10.0/EncounterHost.exe").to_string_lossy().into(),
        args: vec!["--definitions".into(), definitions.to_string_lossy().into(),
            "--content".into(), "training.marked-tower".into()],
        flag: 1,
    };
    let game = Arc::new(Mutex::new(GameData::new()));
    {
        let mut data = game.lock();
        assert!(data.find_bnpc(19506).is_some() && data.find_bnpc(9020).is_some());
        let mark = data.status_sheet.row(18).unwrap();
        assert!(mark.CanDispel && mark.StatusCategory == 2, "点名应可由康复驱散");
        if show {
            let ring = data.action_sheet.row(29452).unwrap();
            assert_eq!(ring.EffectRange, 4);
            assert!(ring.Omen != 0 || ring.OmenAlt != 0, "测试作者所选技能需要可显示的预兆资源");
        }
    }
    let net = Arc::new(Mutex::new(NetworkState::default()));
    let mut d = director();
    d.external = Some(Controller::new(config));
    let mut instance = Instance { director: Some(d), ..Default::default() };
    let player = ObjectId(1);
    instance.insert_empty_actor(player);
    let common = instance.find_actor_mut(player).unwrap().get_common_spawn_mut();
    common.health_points = 60000;
    common.max_health_points = 60000;
    common.position = Position(Vec3::new(100., 0., 100.));
    let pump = |step: &str, instance: &mut Instance, condition: &dyn Fn(&Instance) -> bool| {
        let deadline = Instant::now() + Duration::from_secs(45);
        loop {
            encounter_tick(instance, Instant::now());
            director_tick(net.clone(), game.clone(), instance);
            let d = instance.director.as_ref().unwrap();
            assert!(!d.vars.contains_key("controller.error"), "子进程错误 {:?}", d.vars);
            assert!(!d.vars.contains_key("controller.reload_error"), "切换定义失败 {:?}", d.vars);
            if condition(instance) { break; }
            assert!(Instant::now() < deadline,
                "等待{step}超时，手动配置演出={show}，演员={:?}，宿主={:?}", d.helpers, d.external.as_ref().unwrap().state);
            std::thread::sleep(Duration::from_millis(10));
        }
    };
    for soak in [false, true] {
        pump("开战条件", &mut instance, &|i| i.director.as_ref().unwrap().runtime.hit_trigger.is_some());
        let boss = instance.director.as_ref().unwrap().runtime.hit_trigger.unwrap();
        instance.commenced_actors.insert(player);
        encounter_tick(&mut instance, Instant::now());
        assert!(instance.director.as_ref().unwrap().battle_started_at.is_none(), "仅靠近不触发点名首领");
        notify_attack_hit(&mut instance, player, boss, 1);
        pump("首领点名", &mut instance, &|i| !i.director.as_ref().unwrap().runtime.script_statuses.is_empty());
        let start = Instant::now() - Duration::from_secs(8);
        instance.director.as_mut().unwrap().battle_started_at = Some(start);
        let center = Position(Vec3::new(84., 0., 92.));
        instance.find_actor_mut(player).unwrap().get_common_spawn_mut().position = center;
        let removed = crate::server::effect::expire_effects(&net, &mut instance, Instant::now() + Duration::from_secs(9));
        assert_eq!(removed, [(player, 18)]);
        pump("到期落塔", &mut instance, &|i| i.director.as_ref().unwrap().helpers.len() == if show { 3 } else { 2 });
        let d = instance.director.as_ref().unwrap();
        for helper in d.helpers.values().filter(|&&id| id != boss) {
            assert_eq!(instance.find_actor(*helper).unwrap().position(), center);
        }
        assert_eq!(d.runtime.active_casts.len(), usize::from(show));
        if show {
            let (&caster, cast) = d.runtime.active_casts.iter().next().unwrap();
            assert_eq!(cast.position, center);
            assert!(d.remaining_cast(caster, Instant::now() + Duration::from_secs(1)).is_some());
            assert!(d.remaining_cast(caster, Instant::now() + Duration::from_secs(4)).is_none());
        }
        let before_hit = net.lock().global_action_sequence;
        let hp = instance.find_actor(player).unwrap().get_common_spawn().health_points;
        if !soak {
            instance.find_actor_mut(player).unwrap().get_common_spawn_mut().position = Position(Vec3::new(110., 0., 110.));
        }
        instance.director.as_mut().unwrap().battle_started_at = Some(start - Duration::from_secs(4));
        pump("踩塔结算", &mut instance, &|i| i.director.as_ref().unwrap().helpers.len() == 1);
        let d = instance.director.as_ref().unwrap();
        assert!(d.runtime.active_casts.is_empty() && d.runtime.script_statuses.is_empty());
        let expected = if soak { (1, 2) } else { (4, 8) };
        if show { assert_eq!(d.runtime.map_effects, [(1, expected)]); }
        else { assert!(d.runtime.map_effects.is_empty() && d.runtime.map_setup.is_none()); }
        assert_eq!(net.lock().global_action_sequence, before_hit, "纯结算不发送技能表现");
        assert_eq!(instance.find_actor(player).unwrap().get_common_spawn().health_points, if soak { hp } else { hp - 20000 });
        instance.director.as_mut().unwrap().controller_command("reset");
    }
    pump("重开", &mut instance, &|i| i.director.as_ref().unwrap().runtime.hit_trigger.is_some());
    let standby = ObjectId(2);
    instance.insert_empty_actor(standby);
    let common = instance.find_actor_mut(standby).unwrap().get_common_spawn_mut();
    common.health_points = 60000;
    common.max_health_points = 60000;
    let boss = instance.director.as_ref().unwrap().runtime.hit_trigger.unwrap();
    notify_attack_hit(&mut instance, player, boss, 1);
    pump("死亡用例点名", &mut instance, &|i| !i.director.as_ref().unwrap().runtime.script_statuses.is_empty());
    let victim = instance.director.as_ref().unwrap().runtime.script_statuses.keys().next().unwrap().0;
    instance.find_actor_mut(victim).unwrap().get_common_spawn_mut().health_points = 0;
    crate::server::set_character_mode(&mut instance, &mut net.lock(), victim, kawari::common::CharacterMode::Dead, 0);
    instance.director.as_mut().unwrap().battle_started_at = Some(Instant::now() - Duration::from_secs(12));
    pump("点名死亡后推进战斗时间", &mut instance, &|i| i.director.as_ref().unwrap().external.as_ref().unwrap().state["time"].as_f64().is_some_and(|t| t >= 12.));
    let d = instance.director.as_ref().unwrap();
    assert!(d.runtime.script_statuses.is_empty() && d.runtime.active_casts.is_empty() && d.helpers.len() == 1);
    if show {
        assert_eq!(d.runtime.map_effects, [(1,(4,8))]);
        return;
    }
    assert!(d.runtime.map_effects.is_empty());
    // 避免玩家靠近旧定义木桩时开战，使断言能稳定观察到待机轮次。
    for actor in [player, standby] {
        instance.find_actor_mut(actor).unwrap().get_common_spawn_mut().position = Position(Vec3::new(120., 0., 120.));
    }
    instance.director.as_mut().unwrap().controller_command("default");
    // 验证候选编译中遇到团灭/脱战重置：用新一轮快照继续此前的切换请求。
    encounter_tick(&mut instance, Instant::now());
    instance.director.as_mut().unwrap().reset_encounter();
    pump("恢复默认副本", &mut instance, &|i| i.director.as_ref().unwrap().helpers.contains_key("trigger"));
    let original_floor = instance.director.as_ref().unwrap().runtime.map_effects.clone();
    instance.director.as_mut().unwrap().controller_command("tower");
    pump("切回落塔练习", &mut instance, &|i| {
        let d = i.director.as_ref().unwrap();
        d.helpers.len() == 1 && d.helpers.keys().all(|key| key.starts_with("script.")) && d.runtime.hit_trigger.is_some()
    });
    let d = instance.director.as_ref().unwrap();
    assert_eq!(d.runtime.map_effects, original_floor, "练习未配置演出时不改写场地");
    let caster = d.runtime.hit_trigger.unwrap().0;
    let commands = [
        op("begin_cast", json!([caster, 29452, 3, caster, 0, null, null, 300])),
        op("begin_cast", json!([caster, 29452, 3, caster, 0, null, null, 301])),
        op("interrupt_cast", json!([{"target":caster, "application":300}])),
        op("end_cast", json!([caster, 29452, 300])),
        op("end_cast", json!([caster, 29452, 301])),
    ];
    let draft = prepare(d, &commands, false).unwrap();
    instance.director.as_mut().unwrap().apply_lua_director(draft);
    director_tick(net.clone(), game.clone(), &mut instance);
    let d = instance.director.as_ref().unwrap();
    let results: Vec<_> = d.external.as_ref().unwrap().events.iter().filter(|e| e["kind"] == "script_cast")
        .map(|e| (e["application"].as_u64().unwrap(), e["completed"].as_bool().unwrap())).collect();
    assert_eq!(results, [(300, false), (301, true)]);
}

#[test]
#[ignore = "需要 Release C# 宿主；使用独立归档定义验证重载、重置和停止"]
fn real_host_initializes_resets_and_keeps_old_worker_on_bad_reload() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let history = ArchivedEncounters::load(&root);
    let mut d = director();
    d.external = Some(Controller::new(Config {
        executable: root.join("controllers/EncounterHost/bin/Release/net10.0/EncounterHost.exe").to_string_lossy().into(),
        args: vec!["--definitions".into(), history.definitions().to_string_lossy().into(), "--content".into(), "z3oz".into()],
        flag: 1,
    }));
    until(&mut d, |d| d.external.as_ref().unwrap().ready);
    assert!(d.helpers.contains_key("trigger"));
    let original = d
        .external
        .as_ref()
        .unwrap()
        .worker
        .as_ref()
        .unwrap()
        .child
        .lock()
        .id();
    let actors = d.helpers.clone();
    // 无效目录只影响候选进程，当前实例应继续响应。
    let mut invalid = d.external.as_ref().unwrap().config.clone();
    invalid.args[1] = root.join("target/does-not-exist").to_string_lossy().into();
    d.external.as_mut().unwrap().candidate = Some(Box::new(Controller::new(invalid)));
    until(&mut d, |d| d.vars.contains_key("controller.reload_error"));
    assert_eq!(
        d.external
            .as_ref()
            .unwrap()
            .worker
            .as_ref()
            .unwrap()
            .child
            .lock()
            .id(),
        original
    );
    assert_eq!(actors, d.helpers);
    assert!(d.controller_command("status").contains("重载失败"));
    d.controller_command("reset");
    assert!(!d.helpers.contains_key("trigger"));
    until(&mut d, |d| d.helpers.contains_key("trigger"));
    assert_ne!(actors.get("trigger"), d.helpers.get("trigger"));
    d.controller_command("reload");
    until(&mut d, |d| d.external.as_ref().unwrap().candidate.is_none());
    assert_ne!(
        d.external
            .as_ref()
            .unwrap()
            .worker
            .as_ref()
            .unwrap()
            .child
            .lock()
            .id(),
        original
    );
    assert!(d.helpers.contains_key("trigger"));
    d.controller_command("stop");
    assert!(d.helpers.is_empty());
    assert!(d.external.as_ref().unwrap().worker.is_none());
}
