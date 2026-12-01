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

#[tokio::test]
#[ignore = "从仓库根目录运行，需要本机游戏数据和真实的空间斩计时"]
async fn recorded_space_slash_separates_animation_damage_and_hp_confirmation() {
    use crate::server::{WorldServer, schedule_pending_aoes};

    let mut instance = Instance { director: Some(director()), ..Default::default() };
    let game = Arc::new(Mutex::new(GameData::new()));
    let network = Arc::new(Mutex::new(NetworkState::default()));
    let setup = [
        op("spawn_actor", json!(["boss", {"base":18215,"name":13843,"boss":true,"pos":{"x":100,"y":0,"z":100}}])),
        op("spawn_actor", json!(["helper", {"base":9020,"name":13843,"targetable":false,"pos":{"x":100,"y":0,"z":100}}])),
    ];
    let director = instance.director.as_mut().unwrap();
    let draft = prepare(director, &setup, false).unwrap();
    let boss = draft.helpers["boss"];
    let helper = draft.helpers["helper"];
    director.apply_lua_director(draft);
    director_tick(network.clone(), game.clone(), &mut instance);

    let players = [ObjectId(20), ObjectId(21)];
    for player in players {
        instance.insert_empty_actor(player);
        let spawn = instance.find_actor_mut(player).unwrap().get_common_spawn_mut();
        spawn.health_points = 500_000;
        spawn.max_health_points = 500_000;
        spawn.position = Position(Vec3::new(100., 0., 100.));
    }
    let (channel, mut packets) = tokio::sync::mpsc::channel(32);
    let mut client = crate::server::ClientState::default();
    for source in [boss, helper, players[1]] {
        client.actor_allocator.reserve(source).unwrap();
    }
    network.lock().clients.insert(ClientId::default(), (crate::ClientHandle {
        id: ClientId::default(), channel, actor_id: players[0], content_id: 0, account_id: 0,
    }, client));

    let casts = [
        op("cast_circle", json!([boss.0, 41946, {"x":100,"y":0,"z":100}, 0, 1.3, 0, 91, 0, false,
            {"delay":0.265,"animation_lock":3.1,"continue_action":true,"animation_only":true}])),
        op("cast_circle", json!([helper.0, 42831, {"x":100,"y":0,"z":100}, 100, 3.7, 180000, 92, 0, true,
            {"delay":0.263,"animation_lock":3.1,"continue_action":true,"animation_only":false,
             "hp_confirmation_delays":[0.181,0.233,0.273,0.323,0.366,0.413,0.473,0.509]}])),
    ];
    let director = instance.director.as_mut().unwrap();
    director.apply_lua_director(prepare(director, &casts, false).unwrap());
    let pending = director_tick(network.clone(), game, &mut instance);
    for (caster, action, duration) in [(boss, 41946, 1.3), (helper, 42831, 3.7)] {
        assert!(matches!(packets.try_recv().unwrap(), FromServer::PacketSegment(packet, actor)
            if actor == caster && matches!(packet.data, ServerZoneIpcData::ActorCast { action_id, cast_time, target, .. }
                if action_id == action && cast_time == duration && target == caster)));
    }
    let world = Arc::new(Mutex::new(WorldServer { instances: vec![instance], ..Default::default() }));
    let start = Instant::now();
    schedule_pending_aoes(world.clone(), network.clone(), pending);

    let packet = tokio::time::timeout(Duration::from_secs(3), packets.recv()).await.unwrap().unwrap();
    let visual_elapsed = start.elapsed();
    assert!(visual_elapsed >= Duration::from_millis(1565));
    assert!(matches!(packet, FromServer::PacketSegment(packet, actor)
        if actor == boss && matches!(packet.data, ServerZoneIpcData::ActionEffect1(ref effect)
            if effect.action_id == 41946 && effect.animation_lock == 3.1 && effect.target_count == 1
                && effect.target_id_again.object_id == boss
                && matches!(effect.effects[0].0, TargetEffectKind::ExecuteCombo { action_id: 41946, unk5: 0x80, .. })
                && matches!(effect.effects[1].0, TargetEffectKind::None))));
    assert_eq!(world.lock().instances[0].find_actor(players[0]).unwrap().get_common_spawn().health_points, 500_000);

    let result = tokio::time::timeout(Duration::from_secs(4), packets.recv()).await.unwrap().unwrap();
    let damage_elapsed = start.elapsed();
    assert!(damage_elapsed >= Duration::from_millis(3963));
    let FromServer::PacketSegment(packet, caster) = result else { panic!("缺少空间斩伤害包"); };
    let ServerZoneIpcData::ActionEffect8(effect) = packet.data else { panic!("空间斩伤害须走 ActionEffect8"); };
    assert_eq!((caster, effect.header.action_id, effect.header.target_count), (helper, 42831, 2));
    assert_eq!(effect.header.animation_lock, 3.1);
    assert_eq!(effect.header.animation_target_id.object_id, helper);
    for (index, player) in players.into_iter().enumerate() {
        assert_eq!(effect.target_ids[index].object_id, player);
        assert!(matches!(effect.effects[index][0].0, TargetEffectKind::Damage { damage_type: DamageType::Slashing, amount, .. } if amount > 0));
        assert!(matches!(effect.effects[index][1].0, TargetEffectKind::ExecuteCombo { action_id: 42831, unk5: 0x80, .. }));
    }
    assert!(packets.try_recv().is_err(), "完整确认必须延后");
    let mut tasks = std::mem::take(&mut world.lock().instances[0].queued_task);
    tasks.sort_by_key(|task| task.point);
    assert_eq!(tasks.len(), 2);
    let stagger = tasks[1].point.duration_since(tasks[0].point);
    assert!((Duration::from_millis(50)..Duration::from_millis(90)).contains(&stagger));
    for (index, task) in tasks.into_iter().enumerate() {
        let QueuedTaskData::ScriptHitConfirmation { guard, global_sequence, target_index } = task.data
            else { panic!("须排入空间斩确认任务"); };
        assert_eq!((global_sequence, target_index), (effect.header.global_sequence, index as u8));
        tokio::time::sleep_until(task.point.into()).await;
        let mut world = world.lock();
        let instance = &mut world.instances[0];
        let target = players[index];
        confirm_script_hit(network.clone(), instance, target, guard, global_sequence, target_index);
        let hp = instance.find_actor(target).unwrap().get_common_spawn().health_points;
        assert!(matches!(packets.try_recv().unwrap(), FromServer::PacketSegment(packet, actor)
            if actor == target && matches!(packet.data, ServerZoneIpcData::EffectResult(ref result)
                if result.global_sequence == global_sequence && result.target_id == target
                    && result.target_index == target_index && result.health_points == hp && hp < 500_000)));
        assert!(matches!(packets.try_recv().unwrap(), FromServer::PacketSegment(packet, actor)
            if actor == target && matches!(packet.data, ServerZoneIpcData::UpdateHpMpTp { .. })));
    }
    eprintln!("空间斩本体动作 {:.3}s，助手伤害 {:.3}s，前两目标确认间隔 {:.3}s",
        visual_elapsed.as_secs_f64(), damage_elapsed.as_secs_f64(), stagger.as_secs_f64());
}

#[tokio::test]
#[ignore = "从仓库根目录运行，需要本机游戏数据和真实的 3.7 秒计时"]
async fn space_slash_sends_damage_only_after_its_full_cast_duration() {
    use crate::server::{WorldServer, schedule_pending_aoes};

    let mut instance = Instance { director: Some(director()), ..Default::default() };
    let source = ObjectId(10);
    let player = ObjectId(20);
    let origin = Position(Vec3::new(100., 0., 100.));
    for id in [source, player] {
        instance.insert_empty_actor(id);
        let spawn = instance.find_actor_mut(id).unwrap().get_common_spawn_mut();
        spawn.health_points = 500_000;
        spawn.max_health_points = 500_000;
        spawn.position = origin;
    }

    let network = Arc::new(Mutex::new(NetworkState::default()));
    let game = Arc::new(Mutex::new(GameData::new()));
    {
        let mut data = game.lock();
        eprintln!("国服 Action 表基础读条（0.1 秒）: 41946={:?}, 42831={:?}",
            data.get_casttime(41946), data.get_casttime(42831));
    }
    let (channel, mut packets) = tokio::sync::mpsc::channel(16);
    let mut client = crate::server::ClientState::default();
    client.actor_allocator.reserve(source).unwrap();
    network.lock().clients.insert(ClientId::default(), (crate::ClientHandle {
        id: ClientId::default(), channel, actor_id: player, content_id: 0, account_id: 0,
    }, client));

    let cast = op("cast_circle", json!([
        source.0, 41946, {"x":100,"y":0,"z":100}, 50, 3.7, 180000, 91, 0, true
    ]));
    let director = instance.director.as_mut().unwrap();
    director.apply_lua_director(prepare(director, &[cast], false).unwrap());
    let pending = director_tick(network.clone(), game, &mut instance);
    assert!(matches!(packets.try_recv().unwrap(), FromServer::PacketSegment(packet, actor)
        if actor == source && matches!(packet.data, ServerZoneIpcData::ActorCast { action_id: 41946, cast_time: 3.7, .. })));

    let started = Instant::now();
    let world = Arc::new(Mutex::new(WorldServer { instances: vec![instance], ..Default::default() }));
    schedule_pending_aoes(world.clone(), network, pending);
    tokio::time::sleep(Duration::from_millis(3000)).await;
    assert!(packets.try_recv().is_err());
    assert_eq!(world.lock().instances[0].find_actor(player).unwrap().get_common_spawn().health_points, 500_000);

    let result = tokio::time::timeout(Duration::from_secs(3), packets.recv()).await.unwrap().unwrap();
    let elapsed = started.elapsed();
    assert!(elapsed >= Duration::from_millis(3700));
    let FromServer::PacketSegment(packet, actor) = result else {
        panic!("缺少空间斩效果包");
    };
    let ServerZoneIpcData::ActionEffect8(effect) = packet.data else {
        panic!("空间斩没有走 ActionEffect8");
    };
    assert_eq!((actor, effect.header.action_id), (source, 41946));
    let target_index = effect.target_ids[..usize::from(effect.header.target_count)]
        .iter().position(|id| id.object_id == player).expect("效果包须包含受击玩家");
    assert!(matches!(effect.effects[target_index][0].0, TargetEffectKind::Damage { damage_type: DamageType::Slashing, .. }));
    assert!(world.lock().instances[0].find_actor(player).unwrap().get_common_spawn().health_points < 500_000);
    eprintln!("空间斩从读条到伤害包经过 {:.3} 秒", elapsed.as_secs_f64());
}

#[test]
fn scripted_hit_writes_a_concrete_physical_damage_type() {
    use binrw::BinWrite;

    let mut instance = Instance { director: Some(director()), ..Default::default() };
    let source = ObjectId(10);
    let player = ObjectId(20);
    for id in [source, player] {
        instance.insert_empty_actor(id);
        let spawn = instance.find_actor_mut(id).unwrap().get_common_spawn_mut();
        spawn.health_points = 500_000;
        spawn.max_health_points = 500_000;
    }
    let network = Arc::new(Mutex::new(NetworkState::default()));
    let game = Arc::new(Mutex::new(GameData::new()));
    let (channel, mut packets) = tokio::sync::mpsc::channel(16);
    let mut client = crate::server::ClientState::default();
    client.actor_allocator.reserve(source).unwrap();
    network.lock().clients.insert(ClientId::default(), (crate::ClientHandle {
        id: ClientId::default(), channel, actor_id: player, content_id: 0, account_id: 0,
    }, client));

    for (action, physical, expected_param1) in [(42831, true, 0x71), (41888, false, 0x75)] {
        let hit = op("raidwide", json!([{
            "source": source.0, "targets": [player.0], "action": action,
            "damage": 180000, "physical": physical
        }]));
        let director = instance.director.as_mut().unwrap();
        director.apply_lua_director(prepare(director, &[hit], false).unwrap());
        director_tick(network.clone(), game.clone(), &mut instance);

        let FromServer::PacketSegment(packet, actor) = packets.try_recv().unwrap() else {
            panic!("缺少脚本技能效果包");
        };
        let ServerZoneIpcData::ActionEffect8(effect) = packet.data else {
            panic!("脚本技能没有走 ActionEffect8");
        };
        assert_eq!((actor, effect.header.action_id, effect.target_ids[0].object_id), (source, action, player));
        let mut bytes = std::io::Cursor::new(Vec::new());
        effect.effects[0][0].write_le(&mut bytes).unwrap();
        assert_eq!(bytes.get_ref()[2], expected_param1);
        while packets.try_recv().is_ok() {}
    }
}

#[test]
fn ground_action_playback_has_no_targets_even_at_the_destination() {
    let mut instance = Instance { director: Some(director()), ..Default::default() };
    let source = ObjectId(10);
    let viewer = ObjectId(20);
    let destination = Position(Vec3::new(100., 0., 92.5));
    for (id, position) in [(source, Position(Vec3::new(100., 0., 100.))), (viewer, destination)] {
        instance.insert_empty_actor(id);
        let spawn = instance.find_actor_mut(id).unwrap().get_common_spawn_mut();
        spawn.health_points = 1000;
        spawn.max_health_points = 1000;
        spawn.position = position;
    }

    let network = Arc::new(Mutex::new(NetworkState::default()));
    let (channel, mut packets) = tokio::sync::mpsc::channel(16);
    let mut client = crate::server::ClientState::default();
    client.actor_allocator.reserve(source).unwrap();
    network.lock().clients.insert(ClientId::default(), (crate::ClientHandle {
        id: ClientId::default(), channel, actor_id: viewer, content_id: 0, account_id: 0,
    }, client));

    let director = instance.director.as_mut().unwrap();
    let action = op("play_action", json!([source.0, 43312, {"x": 100, "y": 0, "z": 92.5}]));
    director.apply_lua_director(prepare(director, &[action], false).unwrap());
    director_tick(network, Arc::new(Mutex::new(GameData::new())), &mut instance);

    assert!(matches!(packets.try_recv().unwrap(), FromServer::PacketSegment(packet, actor)
        if actor == source && matches!(packet.data, ServerZoneIpcData::ActionEffect8(ref effect)
            if effect.header.action_id == 43312 && effect.header.target_count == 0 && effect.position == destination)));
    assert!(packets.try_recv().is_err());
    assert_eq!(instance.find_actor(viewer).unwrap().get_common_spawn().health_points, 1000);
}

#[test]
fn hit_tracks_status_only_for_surviving_hit_targets() {
    let mut d = director();
    d.external = Some(Controller::disabled("测试期间不启动宿主".into()));
    let mut i = Instance { director: Some(d), ..Default::default() };
    let source = ObjectId(1);
    let surviving = ObjectId(2);
    let lethal = ObjectId(3);
    let absent = ObjectId(4);
    for (id, hp) in [(source, 1000), (surviving, 1000), (lethal, 100)] {
        i.insert_empty_actor(id);
        let common = i.find_actor_mut(id).unwrap().get_common_spawn_mut();
        common.health_points = hp;
        common.max_health_points = hp;
    }
    let hit = op("raidwide", json!([{
        "source": source.0, "targets": [surviving.0, lethal.0, absent.0],
        "action": 29452, "damage": 200, "status": 18, "status_duration": 1.0,
        "status_applications": [[surviving.0, 11], [lethal.0, 12], [absent.0, 13]]
    }]));
    let d = i.director.as_mut().unwrap();
    d.apply_lua_director(prepare(d, &[hit], false).unwrap());
    let network = Arc::new(Mutex::new(NetworkState::default()));
    director_tick(network.clone(), Arc::new(Mutex::new(GameData::new())), &mut i);
    let d = i.director.as_ref().unwrap();
    assert_eq!(d.runtime.script_statuses.get(&(surviving, 18, source)), Some(&11));
    assert!(d.external.as_ref().unwrap().events.iter().any(|e| {
        e["kind"] == "status" && e["gained"] == true && e["application"] == 11
    }));
    for token in [12, 13] {
        assert!(d.external.as_ref().unwrap().events.iter().any(|e| {
            e["kind"] == "script_status_rejected" && e["application"] == token
        }));
    }
    crate::server::effect::remove_source_with_reason(&network, &mut i, surviving, 18, source, "Expired").unwrap();
    let d = i.director.as_ref().unwrap();
    assert!(d.runtime.script_statuses.is_empty());
    assert!(d.external.as_ref().unwrap().events.iter().any(|e| {
        e["kind"] == "status" && e["gained"] == false && e["application"] == 11 && e["reason"] == "Expired"
    }));
}

#[tokio::test]
#[ignore = "从项目根目录运行测试程序，以读取正式 manifest、游戏数据配置及 Release C# 宿主"]
async fn m8s_opening_space_slash_uses_formal_manifest() {
    let mut d = director();
    d.external = Some(Controller::for_content("x6r8_2").unwrap().unwrap().0);
    if let Ok(host) = std::env::var("KAWARI_CAST_TEST_HOST") {
        d.external.as_mut().unwrap().config.executable = host;
    }
    let mut instance = Instance { director: Some(d), duty_commenced: true, ..Default::default() };
    let game = Arc::new(Mutex::new(GameData::new()));
    let net = Arc::new(Mutex::new(NetworkState::default()));
    let player = ObjectId(1);
    instance.insert_empty_actor(player);
    instance.commenced_actors.insert(player);
    let spawn = instance.find_actor_mut(player).unwrap().get_common_spawn_mut();
    spawn.health_points = 200_000;
    spawn.max_health_points = 200_000;
    spawn.position = Position(Vec3::new(106., 0., 106.));
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let (aoes, next) = drive_encounter(&net, &game, &mut instance, Instant::now());
            let d = instance.director.as_ref().unwrap();
            assert!(!d.vars.contains_key("controller.error"), "{:?}", d.vars);
            if let Some(boss) = d.runtime.hit_trigger {
                notify_attack_hit(&mut instance, player, boss, 1);
            }
            if !aoes.is_empty() {
                let [animation, damage] = aoes.as_slice() else { panic!("空间斩应同批提交两次读条") };
                let boss = instance.director.as_ref().unwrap().bosses.values().next().unwrap().actor_id;
                assert_eq!((animation.action_id, animation.source_id, animation.damage), (41946, boss, 0));
                assert!((animation.delay - 1.6).abs() < 0.001);
                assert!(animation.rules.cast_result.as_ref().unwrap().animation_only);
                assert_ne!(damage.source_id, boss);
                assert_eq!((damage.action_id, damage.damage), (42831, 180_000));
                assert!((damage.delay - 3.7).abs() < 0.001);
                assert!(damage.rules.physical && damage.rules.cast_result.as_ref().unwrap().continue_action);
                return;
            }
            crate::server::wait_for_work(&ENCOUNTER_WAKE, next).await;
        }
    }).await.expect("等待 M8S 开场空间斩超时");
}

#[tokio::test]
#[ignore = "需要 Release C# 宿主和本机游戏数据；仅等待通知和真实截止时间"]
async fn real_duty_driven_only_by_events_and_deadlines() {
    use crate::server::wait_for_work;
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let temp = ArchivedEncounters(std::env::temp_dir().join(format!("kawari-deadlines-{}", fastrand::u64(..))));
    std::fs::create_dir(&temp.0).unwrap();
    std::fs::copy(root.join("controllers/EncounterHost.Tests/Fixtures/EventDeadlines.cs.txt"), temp.0.join("Probe.cs")).unwrap();
    let host = std::env::var_os("KAWARI_DEADLINE_HOST").map(std::path::PathBuf::from)
        .unwrap_or_else(|| root.join("controllers/EncounterHost/bin/Release/net10.0/EncounterHost.exe"));
    let mut d = director();
    d.external = Some(Controller::new(Config { executable:host.to_string_lossy().into(),
        args:vec!["--definitions".into(), temp.0.to_string_lossy().into(), "--content".into(), "deadlines".into()], flag:1 }));
    let net = Arc::new(Mutex::new(NetworkState::default()));
    let game = Arc::new(Mutex::new(GameData::new()));
    let mut instance = Instance { director: Some(d), duty_commenced: true, ..Default::default() };
    let player = ObjectId(1);
    instance.insert_empty_actor(player);
    instance.commenced_actors.insert(player);
    let p = instance.find_actor_mut(player).unwrap().get_common_spawn_mut();
    p.health_points = 10000; p.max_health_points = 10000;
    p.position = Position(Vec3::ZERO);
    let (channel, mut packets) = tokio::sync::mpsc::channel(128);
    tokio::time::timeout(Duration::from_secs(20), async {
        let mut entered = false;
        loop {
            let (aoes, next) = drive_encounter(&net, &game, &mut instance, Instant::now());
            assert!(aoes.is_empty());
            let d = instance.director.as_ref().unwrap();
            assert!(!d.vars.contains_key("controller.error"), "{:?}", d.vars);
            if let Some(boss) = d.bosses.values().next().map(|b| b.actor_id) {
                let spawn = instance.find_actor(boss).unwrap().get_common_spawn();
                if !entered && spawn.model_state == 7 {
                    assert!(d.battle_started_at.is_none());
                    let mut client = crate::server::ClientState::default();
                    client.actor_allocator.reserve(boss).unwrap();
                    net.lock().clients.insert(ClientId::default(), (crate::ClientHandle {
                        id: ClientId::default(), channel: channel.clone(), actor_id: player, content_id: 0, account_id: 0,
                    }, client));
                    instance.find_actor_mut(player).unwrap().get_common_spawn_mut().position = Position(Vec3::new(100., 0., 100.));
                    encounter_position_changed(&mut instance);
                    assert!(instance.director.as_ref().unwrap().battle_started_at.is_some());
                    instance.find_actor_mut(player).unwrap().get_common_spawn_mut().position = Position(Vec3::new(115., 0., 115.));
                    encounter_position_changed(&mut instance);
                    entered = true;
                } else if instance.find_actor(player).unwrap().get_common_spawn().health_points < 10000 {
                    assert!(entered && d.battle_started_at.is_some());
                    assert_eq!(spawn.position, Position(Vec3::new(97., 0., 103.)));
                    let mut received = Vec::new();
                    while let Ok(packet) = packets.try_recv() {
                        if let FromServer::PacketSegment(segment, actor) = packet && actor == boss {
                            match segment.data {
                                ServerZoneIpcData::ActorSetPos(_) => received.push("瞬移"),
                                ServerZoneIpcData::ActionEffect8(effect) if effect.header.action_id == 29452 => {
                                    assert_eq!(effect.position, spawn.position);
                                    received.push(if effect.header.target_count == 0 { "动作" } else { "伤害" });
                                }
                                _ => {}
                            }
                        }
                    }
                    assert_eq!(received, ["瞬移", "动作", "伤害"]);
                    break;
                }
            }
            wait_for_work(&ENCOUNTER_WAKE, next).await;
        }
    }).await.expect("副本在无轮询时应完成入场计时、距离开战和定时伤害");
}

#[test]
fn script_deadlines_yield_to_input_inflight_and_reset() {
    let mut c = Controller::new(Config { executable: String::new(), args: vec![], flag: 0 });
    let start = Instant::now();
    c.ready = true;
    c.state = json!({"nextAt":0.037});
    c.round_origin = Some(start);
    assert_eq!(c.script_deadline(None), Some(start + Duration::from_millis(37)));
    c.pending = Some((1, start));
    assert_eq!(c.script_deadline(Some(start)), None);
    assert_eq!(c.reply_deadline(), Some(start + Duration::from_secs(2)));
    c.pending = None;
    c.event(json!({"kind":"status"}));
    assert!(c.has_input());
    assert_eq!(c.script_deadline(Some(start)), None);
    c.events.clear();
    c.state = json!({});
    assert!(c.can_send() && !c.has_input());
    assert_eq!(c.script_deadline(Some(start)), None);
}

#[test]
fn manifest_reads_optional_duty_spawn_points() {
    let manifest: Manifest = serde_json::from_value(json!({
        "host": "EncounterHost.exe",
        "definitions": "Definitions",
        "contents": {
            "legacy": { "definition": "legacy", "flag": 0 },
            "entry_only": {
                "definition": "entry_only", "flag": 0,
                "EntrySpawn": { "x": 2, "y": -3, "z": 4 }
            },
            "both": {
                "definition": "both", "flag": 0,
                "EntrySpawn": { "x": -10, "y": 2, "z": 13, "facing": 1.5 },
                "WipeRespawn": { "x": 6, "y": 2, "z": -5, "facing": -0.75 }
            }
        }
    }))
    .unwrap();

    let legacy = manifest.contents["legacy"].spawn_points("legacy").unwrap();
    assert_eq!((legacy.entry, legacy.wipe), (None, None));
    let entry_only = manifest.contents["entry_only"]
        .spawn_points("entry_only")
        .unwrap();
    assert_eq!(entry_only.entry, Some((Position(Vec3::new(2., -3., 4.)), 0.)));
    assert_eq!(entry_only.wipe, None);
    let both = manifest.contents["both"].spawn_points("both").unwrap();
    assert_eq!(both.entry, Some((Position(Vec3::new(-10., 2., 13.)), 1.5)));
    assert_eq!(both.wipe, Some((Position(Vec3::new(6., 2., -5.)), -0.75)));
}

#[tokio::test]
#[ignore = "从仓库根目录运行，需要 Release C# 宿主和国服资源"]
async fn circle_cast_sends_damage_without_polling_host_after_start() {
    use crate::server::{ClientState, WorldServer, schedule_pending_aoes};
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let temp = ArchivedEncounters(std::env::temp_dir().join(format!("kawari-circle-cast-{}", fastrand::u64(..))));
    std::fs::create_dir(&temp.0).unwrap();
    std::fs::copy(root.join("controllers/EncounterHost.Tests/Fixtures/CircleCast.cs.txt"), temp.0.join("CircleCast.cs")).unwrap();
    let host = std::env::var_os("KAWARI_CAST_TEST_HOST").map(std::path::PathBuf::from)
        .unwrap_or_else(|| root.join("controllers/EncounterHost/bin/Release/net10.0/EncounterHost.exe"));
    let mut d = director();
    d.external = Some(Controller::new(Config { executable: host.to_string_lossy().into(),
        args: vec!["--definitions".into(), temp.0.to_string_lossy().into(), "--content".into(), "circle-cast-fixture".into()], flag: 0 }));
    let mut instance = Instance { director: Some(d), ..Default::default() };
    let network = Arc::new(Mutex::new(NetworkState::default()));
    let game = Arc::new(Mutex::new(GameData::new()));
    let player = ObjectId(1);
    instance.insert_empty_actor(player);
    let spawn = instance.find_actor_mut(player).unwrap().get_common_spawn_mut();
    spawn.health_points = 50_000;
    spawn.max_health_points = 50_000;
    // 起手在圈外，结算前再走入，确保 World 按结算时的位置判定。
    spawn.position = Position(Vec3::new(300., 0., 300.));
    let deadline = Instant::now() + Duration::from_secs(30);
    let boss = loop {
        encounter_tick(&mut instance, Instant::now());
        director_tick(network.clone(), game.clone(), &mut instance);
        let d = instance.director.as_ref().unwrap();
        if let Some(boss) = d.runtime.hit_trigger { break boss; }
        assert!(Instant::now() < deadline && !d.vars.contains_key("controller.error"), "{:?}", d.vars);
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let (channel, mut receiver) = tokio::sync::mpsc::channel(64);
    let mut client = ClientState::default();
    client.actor_allocator.reserve(boss).unwrap();
    network.lock().clients.insert(ClientId::default(), (crate::ClientHandle {
        id: ClientId::default(), channel, actor_id: player, content_id: 0, account_id: 0,
    }, client));
    notify_attack_hit(&mut instance, player, boss, 1);
    let pending = loop {
        encounter_tick(&mut instance, Instant::now());
        let pending = director_tick(network.clone(), game.clone(), &mut instance);
        if !pending.is_empty() { break pending; }
        assert!(Instant::now() < deadline && !instance.director.as_ref().unwrap().vars.contains_key("controller.error"));
        tokio::time::sleep(Duration::from_millis(10)).await;
    };
    let opening_packets: Vec<_> = std::iter::from_fn(|| receiver.try_recv().ok()).collect();
    assert!(opening_packets.iter().any(|message| matches!(message, FromServer::PacketSegment(packet, caster)
        if *caster == boss && matches!(packet.data, ServerZoneIpcData::ActorCast { action_id: 29452, cast_time: 3.0, .. }))));
    let world = Arc::new(Mutex::new(WorldServer { instances: vec![instance], ..Default::default() }));
    let started = Instant::now();
    schedule_pending_aoes(world.clone(), network.clone(), pending);
    tokio::time::sleep(Duration::from_millis(500)).await;
    world.lock().instances[0].find_actor_mut(player).unwrap().get_common_spawn_mut().position = Position(Vec3::new(102., 0., 100.));
    let message = tokio::time::timeout(Duration::from_secs(5), receiver.recv()).await.unwrap().unwrap();
    let elapsed = started.elapsed();
    assert!(elapsed >= Duration::from_secs(3));
    eprintln!("World 在 {:.3} 秒将技能效果包交给客户端队列", elapsed.as_secs_f64());
    assert!(matches!(message, FromServer::PacketSegment(packet, caster)
        if caster == boss && matches!(packet.data, ServerZoneIpcData::ActionEffect8(ref effect)
            if effect.header.action_id == 29452 && effect.header.animation_target_id.object_id == boss
                && effect.target_ids[0].object_id == player)));
    let hp = world.lock().instances[0].find_actor(player).unwrap().get_common_spawn().health_points;
    assert!(hp < 50_000);
    assert!(matches!(receiver.try_recv().unwrap(), FromServer::PacketSegment(packet, _)
        if matches!(packet.data, ServerZoneIpcData::EffectResultBasic { target_id, current_hp, .. }
            if target_id == player && current_hp == hp)));
}
fn op(method: &str, args: Json) -> Operation {
    Operation {
        method: method.into(),
        args: args.as_array().unwrap().clone(),
    }
}

#[test]
#[ignore = "从仓库根目录运行，需要本机游戏数据"]
fn circle_omen_delay_reaches_cast_packet_without_delaying_damage() {
    let caster = ObjectId(2);
    let player = ObjectId(1);
    let mut instance = Instance { director: Some(director()), ..Default::default() };
    instance.insert_empty_actor(caster);
    instance.insert_empty_actor(player);
    let network = Arc::new(Mutex::new(NetworkState::default()));
    let game = Arc::new(Mutex::new(GameData::new()));
    let (channel, mut receiver) = tokio::sync::mpsc::channel(8);
    let mut client = crate::server::ClientState::default();
    client.actor_allocator.reserve(caster).unwrap();
    network.lock().clients.insert(ClientId::default(), (crate::ClientHandle {
        id: ClientId::default(), channel, actor_id: player, content_id: 0, account_id: 0,
    }, client));
    for (delay, physical) in [
        (None, false), (Some(0), false), (Some(48), false),
        (Some(255), false), (Some(0), true),
    ] {
        let mut command = op("cast_circle", json!([2, 41904, {"x":100,"y":0,"z":100}, 8, 5.7, 80000, 17]));
        if let Some(value) = delay {
            command.args.push(json!(value));
        }
        if physical {
            command.args.push(json!(true));
        }
        let d = instance.director.as_mut().unwrap();
        let draft = prepare(d, &[command], false).unwrap();
        d.apply_lua_director(draft);
        let pending = director_tick(network.clone(), game.clone(), &mut instance);
        assert!(matches!(&pending[..], [p] if p.action_id == 41904 && p.damage == 80000
            && p.delay == 5.7 && p.rules.physical == physical));
        assert!(matches!(receiver.try_recv().unwrap(), FromServer::PacketSegment(packet, source)
            if source == caster && matches!(packet.data, ServerZoneIpcData::ActorCast {
                action_id: 41904, cast_time: 5.7, omen_delay, ..
            } if omen_delay == delay.unwrap_or(0))));
    }
}
fn spawn() -> Operation {
    op(
        "spawn_actor",
        json!(["actor",{"base":9020,"name":1,"hp":10000,"pos":{"x":100,"y":0,"z":100}}]),
    )
}

#[test]
#[ignore = "从仓库根目录运行，需要本机游戏数据"]
fn hidden_helper_keeps_hate_without_enemy_list_entry() {
    use crate::server::enmity::{collect_haters, send_lists};
    let mut d = director();
    let draft = prepare(&d, &[
        op("spawn_actor", json!(["boss", {"base":18215,"name":13843,"boss":true,"pos":{"x":100,"y":0,"z":100}}])),
        op("spawn_actor", json!(["helper", {"base":9020,"name":13843,"show_in_enemy_list":false,"pos":{"x":100,"y":0,"z":100}}])),
    ], false).unwrap();
    let boss = draft.helpers["boss"];
    let helper = draft.helpers["helper"];
    d.apply_lua_director(draft);
    let mut instance = Instance { director: Some(d), ..Default::default() };
    let network = Arc::new(Mutex::new(NetworkState::default()));
    director_tick(network.clone(), Arc::new(Mutex::new(GameData::new())), &mut instance);
    let viewer = ObjectId(1);
    instance.insert_empty_actor(viewer);
    let (channel, mut packets) = tokio::sync::mpsc::channel(8);
    network.lock().clients.insert(ClientId::default(), (crate::ClientHandle {
        id: ClientId::default(), channel, actor_id: viewer, content_id: 0, account_id: 0,
    }, Default::default()));
    for actor in [boss, helper] {
        instance.find_actor_mut(actor).unwrap().npc_hate_list_mut().unwrap().insert(viewer, 100);
    }
    let haters = collect_haters(&instance);
    assert_eq!(haters[&viewer], [(boss, 100)]);
    send_lists(&mut instance, &mut network.lock(), viewer, &haters[&viewer]);
    assert!(matches!(packets.try_recv().unwrap(), FromServer::PacketSegment(p, _)
        if matches!(&p.data, ServerZoneIpcData::HaterList(h) if h.count == 1 && h.list[0].actor_id == boss)));
    instance.find_actor_mut(boss).unwrap().npc_hate_list_mut().unwrap().clear();
    assert!(collect_haters(&instance)[&viewer].is_empty());
    assert_eq!(instance.find_actor(helper).unwrap().npc_hate_list().unwrap()[&viewer], 100);
}

#[test]
fn event_object_state_updates_exact_objects_and_spawn_state() {
    let map_object = ObjectId(10);
    let scripted_object = ObjectId(11);
    let other_object = ObjectId(12);
    let mut d = director();
    d.helpers.insert("script.gate".into(), scripted_object);
    let reply = Reply {
        version: 1,
        seq: 1,
        commands: vec![
            op("set_event_object_state_by_layout", json!([11133014, 7])),
            op("set_event_object_state", json!([{"actor": "script.gate"}, 0x82])),
        ],
        state: Json::Null,
    };
    validate_reply(&reply, 1).unwrap();
    let draft = prepare(&d, &reply.commands, false).unwrap();
    d.apply_lua_director(draft);
    let tasks = std::mem::take(&mut d.tasks);
    assert_eq!(tasks.len(), 2);
    let mut instance = Instance { director: Some(d), ..Default::default() };
    for (id, layout_id) in [(map_object, 11133014), (scripted_object, 0), (other_object, 11133016)] {
        instance.insert_object(id, kawari::ipc::zone::SpawnObject {
            entity_id: id,
            kind: ObjectKind::EventObj,
            base_id: 2007475,
            layout_id,
            ..Default::default()
        }, String::new());
    }

    let player = ObjectId(1);
    instance.insert_empty_actor(player);
    let network = Arc::new(Mutex::new(NetworkState::default()));
    let (channel, mut receiver) = tokio::sync::mpsc::channel(4);
    let client_id = ClientId::default();
    let mut state = crate::server::ClientState::default();
    let _ = state.object_allocator.reserve(map_object);
    let _ = state.object_allocator.reserve(scripted_object);
    network.lock().clients.insert(client_id, (
        crate::ClientHandle { id: client_id, channel, actor_id: player, content_id: 0, account_id: 0 }, state,
    ));
    for task in &tasks {
        let LuaDirectorTask::Authored(operation) = task else { panic!("应排入 EObj 状态操作") };
        super::super::authoring::execute(operation, network.clone(), &mut instance);
    }

    for (id, expected) in [(map_object, 7), (scripted_object, 0x82)] {
        assert!(matches!(receiver.try_recv().unwrap(), FromServer::ActorControl(source,
            ActorControlCategory::SetEventState { state }) if source == id && state.bits() == expected));
    }
    assert!(receiver.try_recv().is_err());
    for (id, expected) in [(map_object, 7), (scripted_object, 0x82), (other_object, 0)] {
        let NetworkedActor::Object { object, .. } = instance.find_actor(id).unwrap() else { panic!("应保留物件") };
        assert_eq!(object.event_state.bits(), expected);
    }
}

#[test]
fn scripted_debug_notice_is_scoped_to_instance_and_fits_wire_field() {
    use binrw::BinWrite;
    use kawari::ipc::zone::ServerNoticeFlags;
    use std::io::Cursor;

    let reply = Reply {
        version: 1,
        seq: 1,
        commands: vec![op("debug_message", json!([format!("坐标\0{}", "测".repeat(300))]))],
        state: Json::Null,
    };
    validate_reply(&reply, 1).unwrap();
    let mut d = director();
    let draft = prepare(&d, &reply.commands, false).unwrap();
    d.apply_lua_director(draft);
    let tasks = std::mem::take(&mut d.tasks);
    let [LuaDirectorTask::Authored(task)] = tasks.as_slice() else {
        panic!("调试消息应排入一条脚本操作");
    };
    let mut instance = Instance { director: Some(d), ..Default::default() };
    let network = Arc::new(Mutex::new(NetworkState::default()));
    let (world_tx, _world_rx) = tokio::sync::mpsc::channel(1);
    let ids = crate::common::ServerHandle {
        chan: world_tx,
        next_id: Arc::new(std::sync::atomic::AtomicUsize::new(1)),
    };
    let mut add_client = |id, in_instance| {
        let actor_id = ObjectId(id);
        if in_instance {
            instance.insert_empty_actor(actor_id);
        }
        let client_id = ids.next_id();
        let (channel, receiver) = tokio::sync::mpsc::channel(2);
        network.lock().clients.insert(client_id, (
            crate::ClientHandle { id: client_id, channel, actor_id, content_id: 0, account_id: 0 },
            Default::default(),
        ));
        receiver
    };
    let mut first = add_client(1, true);
    let mut second = add_client(2, true);
    let mut elsewhere = add_client(3, false);

    super::super::authoring::execute(task, network.clone(), &mut instance);

    for (id, receiver) in [(ObjectId(1), &mut first), (ObjectId(2), &mut second)] {
        let FromServer::PacketSegment(packet, sender) = receiver.try_recv().unwrap() else {
            panic!("调试消息应通过系统通知包发送");
        };
        assert_eq!(sender, id);
        let ServerZoneIpcData::ServerNoticeMessage(notice) = packet.data else {
            panic!("调试消息应通过系统通知包发送");
        };
        assert_eq!(notice.flags, ServerNoticeFlags::CHAT_LOG);
        assert!(notice.message.starts_with("[DEBUG] 坐标 "));
        assert!((772..=774).contains(&notice.message.len()));
        let mut wire = Cursor::new(Vec::new());
        notice.write_le(&mut wire).unwrap();
        assert_eq!(wire.into_inner().len(), 776);
        assert!(receiver.try_recv().is_err());
    }
    assert!(elsewhere.try_recv().is_err());
    let notice = authoring::ScriptTask::Notice {
        player: Some(ObjectId(1)),
        text: controller_error_notice(RELOAD_FAILURE_PREFIX, &format!("Broken.cs(1,1) CS0103\n{}", "错".repeat(300))),
    };
    super::super::authoring::execute(&notice, network, &mut instance);
    let FromServer::PacketSegment(packet, sender) = first.try_recv().unwrap() else {
        panic!("重载失败应发给发起者");
    };
    let ServerZoneIpcData::ServerNoticeMessage(notice) = packet.data else {
        panic!("重载失败应通过系统通知包发送");
    };
    assert_eq!(sender, ObjectId(1));
    assert!(notice.message.contains("Broken.cs(1,1) CS0103"));
    assert!(!notice.message.contains('\n') && notice.message.ends_with('…'));
    assert!(notice.message.len() <= 774 && second.try_recv().is_err() && elsewhere.try_recv().is_err());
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
    reply.commands.clear();
    reply.state = json!({"fatalError":"Broken.cs(1,1) CS0103"});
    assert_eq!(validate_reply(&reply, 1).unwrap_err(), "Broken.cs(1,1) CS0103");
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
                .controller_command("reset", None);
            assert_ne!(wait_for_dummy(&mut instance), dummy);
            instance
                .director
                .as_mut()
                .unwrap()
                .controller_command("stop", None);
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
        instance.director.as_mut().unwrap().controller_command("reset", None);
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
    instance.director.as_mut().unwrap().controller_command("default", None);
    // 验证候选编译中遇到团灭/脱战重置：用新一轮快照继续此前的切换请求。
    encounter_tick(&mut instance, Instant::now());
    instance.director.as_mut().unwrap().reset_encounter();
    pump("恢复默认副本", &mut instance, &|i| i.director.as_ref().unwrap().helpers.contains_key("trigger"));
    let original_floor = instance.director.as_ref().unwrap().runtime.map_effects.clone();
    instance.director.as_mut().unwrap().controller_command("tower", None);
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
    let executable = std::env::var("KAWARI_RELOAD_TEST_HOST").unwrap_or_else(|_| {
        root.join("controllers/EncounterHost/bin/Release/net10.0/EncounterHost.exe")
            .to_string_lossy().into_owned()
    });
    d.external = Some(Controller::new(Config {
        executable,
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
    // 编译错误必须回传文件和诊断编号，并保留原控制器和演员。
    let invalid_dir = history.0.join("BrokenDefinitions");
    std::fs::create_dir(&invalid_dir).unwrap();
    std::fs::write(invalid_dir.join("Broken.cs"), "public class Broken { public int Value = MissingSymbol; }").unwrap();
    let mut invalid = d.external.as_ref().unwrap().config.clone();
    invalid.args[1] = invalid_dir.to_string_lossy().into();
    let requester = ObjectId(123);
    d.external.as_mut().unwrap().start_candidate(invalid, Some(requester));
    until(&mut d, |d| d.vars.contains_key("controller.reload_error"));
    assert!(d.tasks.iter().any(|task| matches!(task,
        LuaDirectorTask::Authored(authoring::ScriptTask::Notice { player: Some(player), text })
        if *player == requester && text.contains("Broken.cs(1,") && text.contains("CS0103")
    )));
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
    assert!(d.controller_command("status", None).contains("重载失败"));
    d.controller_command("reset", None);
    assert!(!d.helpers.contains_key("trigger"));
    until(&mut d, |d| d.helpers.contains_key("trigger"));
    assert_ne!(actors.get("trigger"), d.helpers.get("trigger"));
    d.controller_command("reload", None);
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
    d.controller_command("stop", None);
    assert!(d.helpers.is_empty());
    assert!(d.external.as_ref().unwrap().worker.is_none());
}
