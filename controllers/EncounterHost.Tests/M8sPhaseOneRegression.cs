using System.Text.Json;
using Kawari.Encounters;

internal static class M8sPhaseOneRegression
{
    private const uint SpaceSlashAnimation = 41946;
    private const uint SpaceSlashDamage = 42831;
    private const uint ReturnToCenter = 41871;

    internal static void Run(Action<bool, string> check, Action<EncounterContext, Simulation> submit, Action newTrace)
    {
        using var loader = new DefinitionLoader("resources/encounters/Definitions");
        var definition = loader.Definitions["x6r8_2.new"];
        var sim = new Simulation(8);
        var context = new EncounterContext(definition.Build());
        newTrace();
        context.Initialize(sim.Frame(1, 0, false));
        submit(context, sim);
        var boss = sim.Bindings.Keys.Single();
        var commands = new List<(double Time, string Method, JsonElement Args)>();
        var castResults = new Dictionary<ulong, double>();

        for (int frame = 0; frame <= 1100; ++frame)
        {
            double time = frame * 0.05;
            var ready = castResults.Where(cast => cast.Value <= time + 0.000001).Select(cast => cast.Key).ToArray();
            var feedback = ready.Select(token => JsonSerializer.SerializeToElement(new
                { kind = "script_cast", application = token, completed = true })).ToArray();
            foreach (var token in ready) castResults.Remove(token);

            context.Advance(sim.Frame((ulong)frame + 2, time, true, feedback));
            if (context.D.Commands.Count == 0) continue;
            submit(context, sim);
            foreach (var op in context.D.Commands)
            {
                var args = JsonSerializer.SerializeToElement(op.args);
                commands.Add((time, op.method, args));
                if (op.method == "end_cast")
                    castResults.Add(args[2].GetUInt64(), time);
                if (op.method == "cast_circle")
                {
                    // 模拟 World 报告预定技能已结算，触发挂在圆形读条上的完成事件。
                    double delay = args[9].ValueKind == JsonValueKind.Object
                        ? args[9].GetProperty("delay").GetDouble()
                        : 0;
                    castResults.Add(args[6].GetUInt64(), time + args[4].GetDouble() + delay);
                }
            }
        }

        static string Source(JsonElement actor) => actor.GetProperty("actor").GetString()!;
        var spawnTimes = commands.Where(c => c.Method == "spawn_actor")
            .ToDictionary(c => c.Args[0].GetString()!, c => c.Time);
        var spaceSlash = commands.Where(c => c.Method == "cast_circle"
            && c.Args[1].GetUInt32() is SpaceSlashAnimation or SpaceSlashDamage).ToArray();
        check(spaceSlash.Length == 2, "空间斩同时使用本体与助手两次读条");
        var (animation, damage) = (spaceSlash.Single(c => c.Args[1].GetUInt32() == SpaceSlashAnimation),
            spaceSlash.Single(c => c.Args[1].GetUInt32() == SpaceSlashDamage));
        check(animation.Time == damage.Time && Math.Abs(animation.Time - 10) < 0.051, "空间斩在开战十秒同帧起手");
        check(Source(animation.Args[0]) == boss && animation.Args[4].GetDouble() == 1.3
            && animation.Args[5].GetUInt32() == 0 && animation.Args[9].GetProperty("animation_only").GetBoolean(),
            "本体读条只播放动作");
        var slashHelper = Source(damage.Args[0]);
        check(slashHelper != boss && spawnTimes[slashHelper] < damage.Time && damage.Args[4].GetDouble() == 3.7
            && damage.Args[5].GetUInt32() == 180_000 && damage.Args[8].GetBoolean(),
            "空间斩由提前生成的助手在读条后结算物理伤害");

        var returns = commands.Where(c => c.Method == "play_action" && c.Args[1].GetUInt32() == ReturnToCenter).ToArray();
        var elementalCasts = commands.Where(c => c.Method == "begin_cast"
            && c.Args[1].GetUInt32() is 41885 or 41886 or 41889 or 41890).ToArray();
        check(returns.Length == 2 && elementalCasts.Length == 2, "当前时间轴在两次回中后各读条一次风或土之魔技");
        for (int i = 0; i < elementalCasts.Length; ++i)
        {
            var cast = elementalCasts[i];
            bool wind = cast.Args[1].GetUInt32() is 41885 or 41886;
            check(returns[i].Time < cast.Time && Source(cast.Args[0]) == boss
                && cast.Args[2].GetDouble() == 5.7 && cast.Args[4].GetByte() == 48,
                "回中后由首领读条 5.7 秒，预兆按配置延迟");
            var companion = commands.Where(c => c.Time == cast.Time && (wind
                ? c.Method == "begin_cast" && c.Args[1].GetUInt32() == 41887
                : c.Method == "cast_circle" && c.Args[1].GetUInt32() == 41904)).ToArray();
            check(companion.Length == 1 && Source(companion[0].Args[0]) != boss,
                "月环或钢铁由助手与首领同帧读条");

            double nextReturn = i + 1 < returns.Length ? returns[i + 1].Time : double.PositiveInfinity;
            var fans = commands.Where(c => c.Time >= cast.Time && c.Time < nextReturn && c.Method == "raidwide"
                && c.Args[0].GetProperty("action").GetUInt32() == (wind ? 41888u : 41905u)).ToArray();
            check(fans.Length == (wind ? 4 : 8)
                && fans.Select(c => Source(c.Args[0].GetProperty("source"))).Distinct().Count() == fans.Length,
                "扇形使用独立的发包助手");
            check(fans.All(c =>
            {
                var hit = c.Args[0];
                return c.Time >= cast.Time + 5.699 && spawnTimes[Source(hit.GetProperty("source"))] < c.Time
                    && hit.GetProperty("split").GetBoolean() == wind
                    && hit.GetProperty("damage").GetUInt32() == (wind ? 380_000u : 160_000u);
            }), "扇形在读条后用已生成的助手结算，风扇形使用两人分摊总量");
        }

        newTrace();
        var next = context.NextRound(definition.Build(), 2);
        sim.ClearEncounter();
        next.Initialize(sim.Frame(1200, 0, false));
        submit(next, sim);
        next.Advance(sim.Frame(1201, 0, true));
        submit(next, sim);
        next.Advance(sim.Frame(1202, 10, true));
        check(next.D.Commands.Count(op => op.method == "cast_circle") == 2,
            "团灭重开只启动新一轮的空间斩");
    }
}
