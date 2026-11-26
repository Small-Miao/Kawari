using Kawari.Encounters;

internal static class NativeTrackRegression
{
    public static void Run(Action<bool, string> check)
    {
        var seen = new List<(string Name, double Time)>();
        TimelineEvent[] battle =
        [
            new(0, 2, c => seen.Add(("读条", c.EventTime))),
            new(3, 4, c => seen.Add(("伤害", c.EventTime)))
        ];
        TimelineEvent[] scene =
        [
            new(0, 1, c => seen.Add(("画圈", c.EventTime))),
            new(3, 3, c => seen.Add(("收圈", c.EventTime)))
        ];
        var definition = new TimeLineDef
        {
            TimeLineName = "轨道时序",
            TimeLinePhaseList = [new("开战", [TimeLineNode.After("开塔", 2, battle, scene)])]
        };
        var simulation = new Simulation(1);
        var context = new EncounterContext(definition);
        context.Initialize(simulation.Frame(1, 0, false));
        context.Advance(simulation.Frame(2, 1, true));
        check(seen.Count == 0, "节点等待期间不能提前执行");
        context.Advance(simulation.Frame(3, 3, true));
        check(seen.SequenceEqual([("画圈", 2d), ("读条", 2d)]), "跨帧补跑保留计划时间和跨轨道同帧顺序");
        context.Advance(simulation.Frame(4, 6, true));
        check(seen.Skip(2).SequenceEqual([("收圈", 5d), ("伤害", 5d)]), "跨节点尾部事件保留计划时间");
        seen.Clear();
        context = new EncounterContext(definition);
        context.Initialize(simulation.Frame(5, 0, false));
        context.Advance(simulation.Frame(6, 2, true));
        context.BeforeReplace();
        context.Advance(simulation.Frame(7, 6, false));
        check(seen.Count == 2, "重载后旧轨道尾部任务不得触发");
    }
}
