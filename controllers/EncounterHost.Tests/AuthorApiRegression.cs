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
        public void Configure(ScriptResources r)
        {
            r.Npcs[new("npc")] = new(9020, 1);
            r.Helpers[new("helper")] = new(9020, 1);
            r.Objects[new("prop")] = new(2015019, 0);
            r.Actions[new("cast")] = 29452;
            r.Statuses[new("mark")] = 18;
            r.Omens[new("registered")] = new(new("helper"), new("cast"), new Circle(Position.Zero, 4));
            r.MapEffects[new("registered")] = new(1, 1, 2);
        }
        public void OnSetup(IEncounterScope round) => Round = round;
        public void OnBattleStart(IEncounterScope battle) { }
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
        (Fixture Script, EncounterContext Context, Simulation Sim) Create()
        {
            var script = new Fixture();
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
        var (script, c, sim) = Create();
        var (second, _, _) = Create();
        var round = script.Round;
        _ = round.Check.Tower(new Circle(Position.Center, 4), round.Party.Living(), 1);
        check(c.D.Commands.Count == 0, "仅注册预兆、地板并调用判定，不产生任何演出或实体命令");
        var scope = round.Child("阶段");
        var point = new Position(0, 1, 0);
        var npc = scope.Entities.SpawnNpc("演员", new("npc"), new(point));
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
