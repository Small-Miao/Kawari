using System.Text.Json;
using Kawari.Encounters;
using Kawari.Encounters.Scripting;

internal static class AuthorApiRegression
{
    private sealed record Signal(int Value) : IScriptEvent;

    private sealed class Fixture : IEncounterScript
    {
        public string DefinitionId => "测试";
        public IEncounterScope Round = null!;
        public IEncounterScope Battle = null!;
        public Action<IEncounterScope, double>? TickHandler;
        public Action<IEncounterScope>? SetupHandler;
        public StatusBehavior? MarkBehavior;
        public void Configure(ScriptResources r)
        {
            r.Npcs[new("npc")] = new(9020, 1, AutoAttackDamage: 12_000);
            r.Bosses[new("boss")] = new(9020, 1, AutoAttackRange: 3.5, EngageRange: 18);
            r.Helpers[new("helper")] = new(9020, 1);
            r.Objects[new("prop")] = new(2015019, 0);
            r.Actions[new("cast")] = 29452;
            if (MarkBehavior is {} behavior) r.RegisterStatus(new("mark"), 18, behavior);
            else r.Statuses[new("mark")] = 18;
            r.Omens[new("registered")] = new(new("helper"), new("cast"), new Circle(Position.Zero, 4));
            r.Omens[new("十字")] = new(new("helper"), new("cast"), new Cross(Position.Zero, 0, 4, 2));
            r.MapEffects[new("registered")] = new(1, 1, 2);
        }
        public void OnSetup(IEncounterScope round)
        {
            Round = round;
            SetupHandler?.Invoke(round);
        }
        public void OnBattleStart(IEncounterScope battle) => Battle = battle;
        public void Tick(IEncounterScope battle, double deltaSeconds) => TickHandler?.Invoke(battle, deltaSeconds);
    }

    internal static void Run(Action<bool, string> check)
    {
        var temp = Directory.CreateTempSubdirectory("kawari-script-tests-");
        var duplicate = Path.Combine(temp.FullName, "Duplicate.cs");
        try
        {
            File.WriteAllText(duplicate, """
                using Kawari.Encounters;
                public class First : ITimeLineDefinition {
                    public string DefinitionId => "duplicate";
                    public TimeLineDef Build() => new() { TimeLineName = "测试" };
                }
                public class Second : First { }
                """);
            var diagnosed = false;
            try { using var invalid = new DefinitionLoader(temp.FullName); }
            catch (InvalidDataException ex) { diagnosed = ex.Message.Contains("duplicate") && ex.Message.Contains("重复"); }
            check(diagnosed, "定义加载器定位重复 ID");
        }
        finally { File.Delete(duplicate); Directory.Delete(temp.FullName); }
        (Fixture Script, EncounterContext Context, Simulation Sim) Create(StatusBehavior? markBehavior = null)
        {
            var script = new Fixture { MarkBehavior = markBehavior };
            var c = new EncounterContext(((ITimeLineDefinition)script).Build());
            var sim = new Simulation(3);
            c.Initialize(sim.Frame(1, 0, false));
            return (script, c, sim);
        }
        static bool Rejected(Action action)
        {
            try { action(); return false; }
            catch (InvalidOperationException) { return true; }
        }

        var (statusScript, statusContext, statusSim) = Create();
        var roundCheck = statusScript.Round.Check;
        var statusBoss = statusScript.Round.Entities.SpawnBoss("状态测试", new("boss"), new(Position.Center));
        statusSim.Apply(statusContext.D.Commands);
        var players = statusScript.Round.Party.Living();
        var mark = new StatusKey("mark");
        statusContext.Advance(statusSim.Frame(2, 0, true) with {
            statuses = [new(1, 18, 0, 8, 2), new(statusSim.Bindings.Values.Single(), 18, 0, 8, 3)]
        });
        check(roundCheck.HasStatus(players[0], mark) && !roundCheck.HasStatus(players[1], mark)
            && roundCheck.HasStatus(statusBoss, mark), "按演员与状态查询当前快照，匹配任意来源");
        statusContext.Advance(statusSim.Frame(3, 1, true));
        check(!roundCheck.HasStatus(players[0], mark) && !roundCheck.HasStatus(statusBoss, mark),
            "World 清除状态后查询返回 false");

        var (tickScript, tickContext, tickSim) = Create();
        var (motionScript, motionContext, motionSim) = Create();
        var origin = new Position(3, 0, 4);
        var motionBoss = motionScript.Round.Entities.SpawnBoss("转向测试", new("boss"), new(origin, Math.PI * 0.9));
        check(motionBoss.Facing == Math.PI * 0.9, "生成当帧可以读取首领初始面向");
        motionSim.Apply(motionContext.D.Commands);
        motionContext.Advance(motionSim.Frame(2, 0, true));
        check(motionBoss.Facing == Math.PI * 0.9, "从 World 快照读取首领面向");
        var destination = new Position(origin.x + Math.Sin(-Math.PI * 0.9) * 10, 0, origin.z + Math.Cos(-Math.PI * 0.9) * 10);
        var completedMoves = 0;
        motionScript.Battle.TurnTo(motionBoss, destination, TimeSpan.FromSeconds(0.2), () =>
        {
            motionBoss.PlayAction(new("cast"), destination);
            motionScript.Battle.MoveTo(motionBoss, destination, TimeSpan.FromSeconds(0.6), () => completedMoves++);
        });
        motionContext.Advance(motionSim.Frame(3, 0.1, true));
        var turn = motionContext.D.Commands.Single(op => op.method == "slide_actor");
        check(motionBoss.Facing == (double)turn.args[2]!, "转向当帧读取已推进的角度");
        check(motionBoss.Position == origin && Math.Abs(Math.Abs((double)turn.args[2]!) - Math.PI) < 1e-8,
            "原地转向沿最短角跨越正负 π，中点不改变坐标");
        motionSim.Apply(motionContext.D.Commands);
        motionContext.Advance(motionSim.Frame(4, 0.2, true));
        var messages = motionContext.D.Commands.Select(op => op.method).ToList();
        check(messages.IndexOf("slide_actor") >= 0 && messages.IndexOf("slide_actor") < messages.IndexOf("play_action") &&
            Equals(motionContext.D.Commands.Single(op => op.method == "play_action").args[2], destination),
            "抵达目标朝向后才发送带场中落点的动作");
        motionSim.Apply(motionContext.D.Commands);
        motionContext.Advance(motionSim.Frame(5, 0.5, true));
        check(Math.Abs(motionBoss.Position.DistanceSquared(origin) - 25) < 1e-7 && completedMoves == 0,
            "位移中途只走一半距离");
        motionSim.Apply(motionContext.D.Commands);
        motionContext.Advance(motionSim.Frame(6, 0.8, true));
        check(motionBoss.Position == destination && completedMoves == 1 && motionContext.D.Commands.All(op => op.method != "move_actor"),
            "抵达落点只触发一次完成回调，全程使用普通移动包");
        motionSim.Apply(motionContext.D.Commands);
        var cancelledMove = motionScript.Battle.Child("中断位移");
        cancelledMove.MoveTo(motionBoss, origin, TimeSpan.FromSeconds(1), () => completedMoves++);
        cancelledMove.Dispose();
        motionContext.Advance(motionSim.Frame(7, 2, true));
        check(completedMoves == 1 && motionBoss.Position == destination, "作用域取消时放弃未完成位移和回调");
        var turnsFinished = 0;
        motionScript.Battle.TurnTo(motionBoss, 2.9 * Math.PI, TimeSpan.FromSeconds(0.5), () => turnsFinished++);
        motionContext.Advance(motionSim.Frame(8, 2.25, true));
        check(turnsFinished == 0 && Math.Abs(Math.Abs(motionBoss.Facing) - Math.PI) < 1e-8
            && motionBoss.Position == destination, "按绝对角度跨越正北时原地走最短弧");
        motionSim.Apply(motionContext.D.Commands);
        motionContext.Advance(motionSim.Frame(9, 2.5, true));
        check(turnsFinished == 1 && Math.Abs(motionBoss.Facing - 0.9 * Math.PI) < 1e-8
            && motionBoss.Position == destination, "指定角度归一化并在转向完成时回调");
        var (timerScript, timerContext, timerSim) = Create();
        var timerOrder = new List<string>();
        double? ReportedTime() => JsonSerializer.SerializeToElement(timerContext.Report())
            .GetProperty("nextAt").Deserialize<double?>();
        timerContext.Advance(timerSim.Frame(2, 3, false));
        timerScript.Round.After(0.5, () => timerOrder.Add("入场延时"));
        check(ReportedTime() == 3.5, "入场倒计时报告真实的下一截止时间");
        timerScript.TickHandler = (_, _) =>
        {
            timerScript.TickHandler = null;
            timerOrder.Add("进战");
            timerScript.Battle.After(0, () => timerOrder.Add("同批"));
        };
        timerContext.Advance(timerSim.Frame(3, 0, true) with { prepullDuration = 3.25 });
        check(timerOrder.SequenceEqual(new[] { "进战", "同批" }) && ReportedTime() == 0.25,
            "进战后保留入场回调的剩余时间，Tick 注册的零延时回调同批执行");
        timerContext.Advance(timerSim.Frame(4, 0.25, true));
        check(timerOrder.Last() == "入场延时" && ReportedTime() is null, "回调到期后空闲实例不申请下一帧");
        var ticks = new List<double>();
        var order = new List<string>();
        tickScript.TickHandler = (battle, delta) =>
        {
            check(ReferenceEquals(battle, tickScript.Battle), "Tick 重用开战作用域");
            ticks.Add(delta);
            order.Add("Tick");
        };
        tickContext.Advance(tickSim.Frame(2, 0, false));
        tickContext.Advance(tickSim.Frame(3, 0, true));
        tickScript.Battle.After(TimeSpan.FromSeconds(0.25), () => order.Add("延时回调"));
        tickContext.Advance(tickSim.Frame(4, 0.5, true));
        check(ticks.SequenceEqual(new[] { 0.0, 0.5 }) && order.SequenceEqual(new[] { "Tick", "延时回调", "Tick" }),
            "等待阶段不运行 Tick，开战后每帧调用一次且晚于到期回调");
        var delayed = new List<string>();
        tickScript.Battle.After(0.5, () => delayed.Add("到期"));
        var cancelledDelay = tickScript.Battle.After(0.25, () => delayed.Add("已取消"));
        cancelledDelay.Dispose();
        tickContext.Advance(tickSim.Frame(5, 0.75, true));
        check(delayed.Count == 0, "按秒延时不会提前执行，释放句柄可取消回调");
        tickContext.Advance(tickSim.Frame(6, 1, true));
        check(delayed.SequenceEqual(new[] { "到期" }), "按秒延时到点执行");
        tickScript.Battle.After(0.25, () => delayed.Add("旧轮次"));
        var tickCount = ticks.Count;
        tickContext.BeforeReplace();
        tickContext.Advance(tickSim.Frame(7, 2, true));
        check(ticks.Count == tickCount && delayed.SequenceEqual(new[] { "到期" }),
            "替换轮次后旧 Tick 和待执行延时均停止");

        var (fastScript, fastContext, fastSim) = Create();
        var regularDeltas = new List<double>();
        fastScript.TickHandler = (_, delta) => regularDeltas.Add(delta);
        var fastBoss = fastScript.Round.Entities.SpawnBoss("加速测试首领", new("boss"), new(Position.Zero));
        fastSim.Apply(fastContext.D.Commands);
        fastContext.Advance(fastSim.Frame(2, 0, true));
        var hitsResolved = 0;
        fastScript.Battle.Cast(fastBoss, new("cast"), TimeSpan.FromSeconds(0.25), () =>
        {
            hitsResolved++;
            fastBoss.MoveTo(new(10, 0, 0), 4);
            fastScript.Battle.Combat.Damage(fastBoss, new("cast"), fastScript.Battle.Party.Living(), 100);
        });
        var fastToken = JsonSerializer.SerializeToElement(
            fastContext.D.Commands.Single(op => op.method == "begin_cast").args)[7].GetUInt64();
        fastContext.Advance(fastSim.Frame(3, 0.25, true));
        check(fastContext.D.Commands.Any(op => op.method == "end_cast") && hitsResolved == 0,
            "按原时间轴结束读条，等待 World 确认后才结算");
        var fastResult = JsonSerializer.SerializeToElement(new { kind = "script_cast", application = fastToken, completed = true });
        fastContext.Advance(fastSim.Frame(4, 0.275, true, [fastResult]) with { eventOnly = true });
        check(fastContext.D.Commands.Any(op => op.method == "damage_targets") &&
            hitsResolved == 1 && regularDeltas.Count == 2, "加速帧运行伤害回调，并维持普通 Tick 次数");
        check(Math.Abs(fastBoss.Position.x - 0.1) < 1e-8 &&
            fastContext.D.Commands.Any(op => op.method == "slide_actor"), "事件回调发起 MoveTo 当帧就接管并迈出第一步");
        fastSim.Apply(fastContext.D.Commands);
        fastContext.Advance(fastSim.Frame(5, 0.5, true));
        check(Math.Abs(fastBoss.Position.x - 1) < 1e-8, "普通帧只走事件帧后剩余的时间");
        var center = Position.Center;
        fastBoss.Teleport(center, Math.PI);
        fastBoss.SetAiEnabled(true);
        fastSim.Apply(fastContext.D.Commands);
        fastContext.Advance(fastSim.Frame(6, 0.525, true) with { eventOnly = true });
        check(fastBoss.Position == center && !fastContext.D.Commands.Any(op => op.method == "slide_actor"),
            "同一回调瞬移并交还 AI 后，旧 MoveTo 不再更新位置");
        fastBoss.MoveTo(Position.Zero, 6);
        fastBoss.SetAiEnabled(true);
        fastSim.Apply(fastContext.D.Commands);
        fastContext.Advance(fastSim.Frame(7, 0.55, true) with { eventOnly = true });
        check(!fastContext.D.Commands.Any(op => op.method == "slide_actor"), "交还 AI 立即取消刚发起的移动");
        check(regularDeltas.SequenceEqual(new[] { 0.0, 0.25, 0.25 }) && hitsResolved == 1,
            "加速帧不改变正常帧的时间增量，读条只结算一次");

        var entryScript = new Fixture();
        var entrySim = new Simulation(1);
        var entryContext = new EncounterContext(((ITimeLineDefinition)entryScript).Build());
        var readyCount = 0;
        var onceCount = 0;
        var readyBeforeBattle = false;
        entryScript.SetupHandler = round =>
        {
            round.Entities.SpawnBoss("首领", new("boss"), new(Position.Zero));
            round.Events.On<PartyCutscenesFinished>(_ => true, _ =>
            {
                readyCount++;
                if (readyCount == 1) readyBeforeBattle = entryScript.Battle is null;
            });
            round.Events.Once<PartyCutscenesFinished>(_ => true, _ => onceCount++);
        };
        entryContext.Initialize(entrySim.Frame(1, 0, false));
        var bossSpec = JsonSerializer.SerializeToElement(
            entryContext.D.Commands.Single(op => op.method == "spawn_actor").args)[1];
        check(bossSpec.GetProperty("auto_attack_range").GetDouble() == 3.5 &&
            bossSpec.GetProperty("engage_range").GetDouble() == 18, "Boss 的普攻与进战距离独立提交");
        check(readyCount == 0, "未就绪的首帧不会报告过场结束");
        entryContext.Advance(entrySim.Frame(2, 1, true) with { partyReady = true });
        check(readyBeforeBattle, "全队过场结束事件先于同帧的 OnBattleStart");
        entryContext.Advance(entrySim.Frame(3, 2, true) with { partyReady = true });
        entryContext.Advance(entrySim.Frame(4, 3, true));
        entryContext.Advance(entrySim.Frame(5, 4, true) with { partyReady = true });
        check(readyCount == 2 && onceCount == 1, "全员就绪只在变为就绪时触发，Once 仅执行一次");
        var readyContext = new EncounterContext(((ITimeLineDefinition)entryScript).Build());
        readyContext.Initialize(entrySim.Frame(1, 0, false) with { partyReady = true });
        check(readyCount == 3 && onceCount == 2, "新轮次首帧就绪时也会通知 OnSetup 订阅");

        var templateGains = new List<StatusContext>();
        var templateTicks = new List<StatusTick>();
        var templateExpiry = new List<StatusRemoved>();
        var (periodicScript, periodicContext, periodicSim) = Create(new(
            OnGained: templateGains.Add,
            Periodic: new(3, (_, tick) => templateTicks.Add(tick)),
            OnExpired: (_, removed) => templateExpiry.Add(removed)));
        var statusRound = periodicScript.Round;
        var markedPlayer = statusRound.Party.Living()[0];
        var timedMark = statusRound.ApplyStatus(markedPlayer, new("mark"), markedPlayer, TimeSpan.FromSeconds(9));
        var gained = 0;
        var expired = 0;
        var periodic = new List<StatusTick>();
        statusRound.Events.OnStatusGained(timedMark, _ => gained++);
        statusRound.Events.OnStatusExpired(timedMark, _ => expired++);
        statusRound.Events.OnStatusTick(timedMark, 3, periodic.Add);
        markedPlayer.MultiplyIncomingDamage(EncounterDamageType.Magic, 1.5, timedMark);
        markedPlayer.ReduceOutgoingDamage(30, timedMark);
        var modifierCommands = periodicContext.D.Commands
            .Where(op => op.method == "set_player_damage_modifier").ToArray();
        check(modifierCommands.Length == 2 && modifierCommands[0].args[2] is 5 &&
            modifierCommands[0].args[3] is 1.5 && modifierCommands[1].args[3] is 0.7 &&
            modifierCommands.All(op => op.args[5] is ulong serial && serial == timedMark.Serial),
            "玩家伤害倍率带状态身份和类型提交");
        object Status(bool active, uint revision, ushort stacks, StatusApplicationId? registered = null,
            string removalReason = "Expired") => new
        {
            kind = "status", gained = active, application = (registered ?? timedMark).Serial, revision,
            actor = 1, id = 18, source = 1, param = stacks, duration = 9.0,
            pos = new[] { 0.0, 0.0, 0.0 }, reason = removalReason,
        };
        ulong statusSequence = 1;
        void StatusStep(double time, params object[] events) => periodicContext.Advance(
            periodicSim.Frame(++statusSequence, time, true,
                events.Select(e => JsonSerializer.SerializeToElement(e)).ToArray()));
        StatusStep(0);
        StatusStep(1, Status(true, 1, 1), Status(true, 1, 1));
        StatusStep(3.99);
        check(gained == 1 && periodic.Count == 0, "状态确认后只触发一次施加事件，首个周期从确认开始");
        StatusStep(4);
        StatusStep(5, Status(true, 2, 2));
        StatusStep(7);
        StatusStep(10, Status(false, 2, 2), Status(false, 2, 2));
        check(expired == 1 && periodic.Select(e => (e.Count, e.Stacks)).SequenceEqual(new[] { (1, 1), (2, 2) })
            && periodic.All(e => e.Target == markedPlayer), "刷新保留周期，到期优先于同帧周期并且只回调一次");
        check(periodicContext.D.Commands.Count(op => op.method == "remove_player_damage_modifier") == 2,
            "状态结束释放两个绑定倍率");
        check(templateGains is [{ Application: var templateId }] && templateId == timedMark
            && templateTicks.SequenceEqual(periodic) && templateExpiry is [{ Reason: RemoveReason.Expired }],
            "注册行为自动匹配每次施加的获得、周期和到期");
        var reapplied = statusRound.ApplyStatus(markedPlayer, new("mark"), markedPlayer, TimeSpan.FromSeconds(9));
        StatusStep(11, Status(true, 1, 1, reapplied));
        StatusStep(12, Status(false, 1, 1, reapplied, "Dispelled"));
        StatusStep(15);
        check(templateGains.Count == 2 && templateGains[1].Application == reapplied &&
            templateExpiry.Count == 1 && templateTicks.Count == 2,
            "同一注册可重复施加，提前驱散取消周期且不触发到期");
        var hitTargets = statusRound.Party.Living().Take(2).ToArray();
        statusRound.Combat.Hit(markedPlayer, new("cast"), hitTargets, 100, status: new("mark"), duration: 9);
        var hitCommand = periodicContext.D.Commands.Single(op => op.method == "raidwide");
        var hitApplications = JsonSerializer.SerializeToElement(hitCommand.args)[0].GetProperty("status_applications");
        var hitMark = new StatusApplicationId(timedMark.Instance, timedMark.Round, hitApplications[0][1].GetUInt64());
        var rejectedSerial = hitApplications[1][1].GetUInt64();
        check(hitApplications.GetArrayLength() == 2 && hitMark.Serial != rejectedSerial &&
            !periodicContext.D.Commands.Any(op => op.method == "apply_script_status"),
            "带注册状态的命中为每名目标分配状态身份，并随伤害原子提交");
        StatusStep(16, Status(true, 1, 1, hitMark), new { kind = "script_status_rejected", application = rejectedSerial });
        StatusStep(19);
        StatusStep(20, Status(false, 1, 1, hitMark));
        check(templateGains.Count == 3 && templateGains[^1].Target == hitTargets[0]
            && templateTicks.Count == 3 && templateTicks[^1].Application == hitMark
            && templateExpiry.Count == 2 && templateExpiry[^1].Application == hitMark,
            "命中确认自动触发生命周期，被拒绝目标不执行注册回调");
        check(Math.Abs(90.0.ToRadians() - Math.PI / 2) < 1e-12 &&
            Math.Abs(90f.ToRadians() - Math.PI / 2) < 1e-12 &&
            Math.Abs((-180.0).ToRadians() + Math.PI) < 1e-12, "角度保留正负方向并转换为弧度");

        var (script, c, sim) = Create();
        var (second, _, _) = Create();
        var round = script.Round;
        _ = round.Check.Tower(new Circle(Position.Center, 4), round.Party.Living(), 1);
        check(c.D.Commands.Count == 0, "仅注册预兆、地板并调用判定，不产生任何演出或实体命令");
        var scope = round.Child("阶段");
        var point = new Position(0, 1, 0);
        var npc = scope.Entities.SpawnNpc("演员", new("npc"), new(point));
        npc.SetAutoAttackEnabled(false);
        npc.SetAiEnabled(true);
        var spawnCommand = c.D.Commands.Single(op => op.method == "spawn_actor");
        check(JsonSerializer.SerializeToElement(spawnCommand.args)[1].GetProperty("auto_attack_damage").GetUInt32() == 12_000,
            "普攻基础伤害随演员模板提交");
        check(c.D.Commands.Single(op => op.method == "set_auto_attack_enabled").args[1] is false &&
            c.D.Commands.Last(op => op.method == "set_ai_enabled").args[1] is true,
            "脚本分别控制普攻与 AI");
        var helper = scope.Entities.SpawnHelper(new("helper"), new(point), npc);
        var other = scope.Entities.SpawnHelper(new("helper"), new(point), npc);
        check(helper.Id != other.Id && npc.Position == point, "同帧双 Helper 与位置读回");
        check(Rejected(() => scope.Entities.SpawnNpc("演员", new("npc"), new(point))), "拒绝具名对象冲突");
        check(Rejected(() => second.Round.Entities.SpawnHelper(new("helper"), new(point), npc)), "拒绝跨实例归属");
        npc.Visible = false;
        npc.Targetable = true;
        npc.Teleport(new(0, 0, 2), 0);
        check(!npc.Visible && npc.Targetable && npc.Position.z == 2, "演员属性与移动读回");
        var obj = scope.Entities.SpawnEventObject("物件", new("prop"), point);
        obj.SetEventState(0x07);
        scope.Scene.SetEventObjectState(11133014, 0x00);
        var objectState = JsonSerializer.SerializeToElement(c.D.Commands.Single(op => op.method == "set_event_object_state").args);
        check(objectState[0].GetProperty("actor").GetString() is { Length: > 0 } && objectState[1].GetByte() == 0x07,
            "脚本物件句柄提交独立的事件状态");
        var layoutState = JsonSerializer.SerializeToElement(c.D.Commands.Single(op => op.method == "set_event_object_state_by_layout").args);
        check(layoutState[0].GetUInt32() == 11133014 && layoutState[1].GetByte() == 0x00,
            "地图物件按 Layout ID 提交事件状态");
        obj.Animate(1, 2);
        scope.Scene.Weather(1, TimeSpan.Zero);
        scope.Scene.Music(951);
        scope.Scene.Cutscene(1);
        scope.Scene.PlayTogether((npc, 1), (helper, 2));
        scope.Scene.Icon(npc, 1);
        var tether = scope.Scene.Tether(npc, helper, 1);
        scope.Scene.Tether(npc, other, 1);
        tether.Dispose();
        scope.Scene.MapEffect(1, 2, 4, MapEffectMode.OneShot);
        scope.Debug("已进入电网判定");
        check(c.D.Commands.Single(op => op.method == "debug_message").args is ["已进入电网判定"],
            "调试消息提交保留中文内容");
        var signals = new List<int>();
        scope.Events.Once<Signal>(_ => true, e => { signals.Add(e.Value); scope.Events.Publish(new Signal(2)); });
        var listen = scope.Events.On<Signal>(_ => true, e => signals.Add(10 + e.Value));
        scope.Events.Publish(new Signal(1));
        var actions = new List<string>();
        scope.Events.On<CastInterrupted>(e => e.Caster == npc.Id, _ => actions.Add("中断"));
        scope.Events.On<CastFinished>(e => e.Caster == npc.Id, _ => actions.Add("结束"));
        npc.Cast(new("cast"), helper, TimeSpan.FromSeconds(1));
        var token = JsonSerializer.SerializeToElement(c.D.Commands.Single(o => o.method == "begin_cast").args)[7].GetUInt64();
        sim.Apply(c.D.Commands);
        ulong seq = 1;
        void Step(double time, params object[] events)
        {
            c.Advance(sim.Frame(++seq, time, true, events.Select(e => JsonSerializer.SerializeToElement(e)).ToArray()));
            sim.Apply(c.D.Commands);
        }
        Step(0);
        check(signals.SequenceEqual(new[] { 1, 11, 12 }), "Once 回调内发布排在当前事件订阅之后");
        check(obj.Position == point && npc.Position.z == 2, "物件与演员跨帧位置");
        var actorId = sim.Bindings.Values.First();
        check(sim.Actors[actorId] is { visible: false, targetable: true }, "同帧 setter 已执行到模拟世界");
        sim.Actors[actorId] = sim.Actors[actorId] with { visible = true, targetable = false };
        check(sim.Counts.GetValueOrDefault("tether_cancel") == 1, "同槽连线替换只解除旧连接一次");
        check(sim.Counts.ContainsKey("play_actor_timelines") && sim.Counts.ContainsKey("map_effect_once"), "演出函数提交");
        var interacted = 0;
        scope.Events.On<ObjectInteracted>(e => e.Object == obj.Id, _ => interacted++);
        Step(0.1, new { kind = "gimmick", actor = 1, id = 2015019, @object = sim.Bindings.Values.Last(), eventSeq = 10 });
        check(npc.Visible && !npc.Targetable, "外部显隐变化从下一帧世界快照读回");
        var interrupt = new { kind = "script_cast", application = token, completed = false, eventSeq = 11 };
        Step(2, interrupt, interrupt);
        check(interacted == 1 && actions.SequenceEqual(new[] { "中断" }) && !sim.Counts.ContainsKey("end_cast"), "物件交互和权威打断先于旧读条截止时间");
        var party = round.Party.Living();
        var resolutions = new List<int>();
        ulong Start(IEncounterScope owner, int attempt)
        {
            owner.Cast(npc, new("cast"), TimeSpan.FromSeconds(1), () => resolutions.Add(attempt));
            return Convert.ToUInt64(c.D.Commands.Last(op => op.method == "begin_cast").args[7]);
        }
        var firstCast = Start(scope, 1);
        var nextCast = Start(scope, 2);
        object Result(ulong id, bool completed) => new { kind = "script_cast", application = id, completed };
        Step(2, Result(firstCast, false), Result(nextCast, true), Result(nextCast, true));
        var cancelled = scope.Child("取消读条回调");
        var discarded = Start(cancelled, 3);
        cancelled.Dispose();
        Step(2, Result(discarded, true));
        check(resolutions.SequenceEqual(new[] { 2 }), "同技能重读、重复回执和作用域取消只结算有效施法一次");
        var p = party[0];
        var pos = p.Position;
        check(scope.Check.Inside(new Donut(pos, 2, 4), party).Count == 2, "环形两端边界");
        check(scope.Check.Inside(new Rectangle(pos, Math.PI / 2, 4, 1), party).Count == 3, "矩形朝向与末端");
        check(scope.Check.Inside(new Cone(pos, -Math.PI / 2, 4, 0.1), party).Count == 1, "扇形反向排除");
        var cross = new Cross(pos, 0, 4, 2);
        Position At(double x, double z) => new(pos.x + x, pos.y, pos.z + z);
        bool Hit(Area area, double x, double z) => scope.Check.Contains(area, At(x, z));
        check(Hit(cross, 4, 1) && Hit(cross, -4, 0) && Hit(cross, 0, 4) && Hit(cross, -1, -4)
            && !Hit(cross, 2, 2) && !Hit(cross, 0, 4.01), "十字四臂含端点和侧边，臂间空隙安全");
        var diagonal = cross with { Facing = Math.PI / 4 };
        check(Hit(diagonal, 2, 2) && Hit(diagonal, -2, 2) && !Hit(diagonal, 4, 0), "十字旋转为 X 字");
        check(scope.Check.Tower(cross, [p, p, party[1]], 2, 2).Passed, "十字中心与重复候选都只计一次");
        var sector = new DonutSector(pos, 0, 2, 4, Math.PI / 4);
        check(Hit(sector, 0, 2) && Hit(sector, 0, 4) && Hit(sector, 2, 2)
            && !Hit(sector, 0, 0) && !Hit(sector, 0, -3) && !Hit(sector, 0, 4.01), "环扇的内外弧、角边与空心");
        check(Hit(sector with { Facing = Math.PI + 0.1 }, 0, -3), "环扇跨越正负 π");
        var centered = new CenteredRectangle(pos, 0, 8, 2);
        check(Hit(centered, 1, 4) && Hit(centered, -1, -4) && !Hit(centered, 1.01, 0)
            && Hit(centered with { Facing = Math.PI / 2 }, -4, 0), "居中矩形沿前后各延伸半长");
        foreach (Area invalid in new Area[] { cross with { Width = -1 }, centered with { Facing = double.NaN },
            sector with { InnerRadius = 5 }, sector with { HalfAngle = Math.PI + 0.1 } })
        {
            bool rejected = false;
            try { scope.Check.Contains(invalid, pos); }
            catch (ArgumentOutOfRangeException) { rejected = true; }
            check(rejected, "拒绝无效的范围尺寸或朝向");
        }
        var omen = scope.Scene.SpawnOmen(diagonal, new("十字"), TimeSpan.FromSeconds(1));
        var omenSpawn = JsonSerializer.SerializeToElement(c.D.Commands.Last(op => op.method == "spawn_actor").args)[1];
        check(omenSpawn.GetProperty("rotation").GetDouble() == diagonal.Facing &&
            Rejected(() => scope.Scene.SpawnOmen(cross with { Width = 3 }, new("十字"), TimeSpan.FromSeconds(1))),
            "十字预兆使用放置朝向并拒绝宽度不匹配的资源");
        omen.Hide();
        check(scope.Check.Stack(p, 2, [p, p, party[1]], 2).Passed && !scope.Check.Spread(party, 3).Passed, "分摊去重与分散距离");
        var status = new List<string>();
        scope.Events.On<StatusGained>(_ => true, _ => status.Add("获得"));
        scope.Events.On<StatusRefreshed>(_ => true, _ => status.Add("刷新"));
        scope.Events.On<StatusStacksChanged>(_ => true, _ => status.Add("层数"));
        object Gain(int stack, int sequence) => new { kind = "status", actor = 1, source = 2, id = 18, gained = true, param = stack, duration = 8, eventSeq = sequence };
        Step(2, Gain(1, 12), Gain(2, 13));
        check(status.SequenceEqual(new[] { "获得", "刷新", "层数" }), "非脚本来源状态的刷新与层数事件");
        listen.Dispose();
        scope.Dispose();
        scope.Dispose();
        check(!helper.Exists && !obj.Exists && Rejected(() => npc.Face(pos)), "作用域回收所有对象且拒绝过期句柄");
        var replacement = round.Entities.SpawnNpc("演员", new("npc"), new(point));
        check(replacement.Id != npc.Id, "同名重建拥有独立身份");
        var next = new Fixture();
        var nextContext = c.NextRound(((ITimeLineDefinition)next).Build(), 1);
        nextContext.Initialize(new Simulation(1).Frame(1, 0, false));
        var fresh = next.Round.Entities.SpawnNpc("演员", new("npc"), new(point));
        check(fresh.Id.Instance == npc.Id.Instance && fresh.Id.Round == npc.Id.Round + 1 &&
            Rejected(() => next.Round.Scene.Icon(npc, 1)), "重开保留实例身份、递增轮次并拒绝旧引用");
        check(Rejected(() => scope.Events.Publish(new Signal(3))), "作用域关闭后拒绝发布");
        c = nextContext;
        var logicalGap = false;
        try { Step(1, new { kind = "test", eventSeq = 1 }, new { kind = "test", eventSeq = 3 }); }
        catch (InvalidDataException e) { logicalGap = e.Message.Contains("事件缺失"); }
        check(logicalGap, "权威事件发生序有缺口时提供诊断");
    }
}
