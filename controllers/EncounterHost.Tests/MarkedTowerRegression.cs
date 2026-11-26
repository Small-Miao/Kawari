using System.Text.Json;
using Kawari.Encounters;

internal static class MarkedTowerRegression
{
    internal static void Run(DefinitionLoader loader, string root, Action<bool, string> check,
        Action<EncounterContext, Simulation> submit, Action beginTrace)
    {
        const string id = "training.marked-tower";
        Scenarios(loader.Definitions[id], false, check, submit, beginTrace);
        var temp = Directory.CreateTempSubdirectory("kawari-authored-scene-");
        var script = Path.Combine(temp.FullName, "MarkedTower.cs");
        var author = Path.Combine(temp.FullName, "Presentation.cs");
        try
        {
            File.Copy(Path.Combine(root, "Training", "MarkedTower.cs"), script);
            File.Copy("controllers/EncounterHost.Tests/Fixtures/MarkedTowerPresentation.cs.txt", author);
            using var configured = new DefinitionLoader(temp.FullName);
            Scenarios(configured.Definitions[id], true, check, submit, beginTrace);
        }
        finally { File.Delete(author); File.Delete(script); Directory.Delete(temp.FullName); }
    }

    private static void Scenarios(DefinitionLoader.Registration definition, bool show,
        Action<bool, string> check, Action<EncounterContext, Simulation> submit, Action beginTrace)
    {
        foreach (var scenario in new[] { "踩塔", "空塔", "驱散", "刷新", "死亡", "落塔后离场", "重置", "迟到" })
        {
            beginTrace();
            var sim = new Simulation(3);
            var c = new EncounterContext(definition.Build());
            ulong seq = 0;
            void Step(double time, params object[] input)
            {
                var events = input.Select(e => JsonSerializer.SerializeToElement(e)).ToArray();
                c.Advance(sim.Frame(++seq, time, true, events));
                submit(c, sim);
            }
            int Count(string method) => sim.Counts.GetValueOrDefault(method);
            c.Initialize(sim.Frame(++seq, 0, false));
            submit(c, sim);
            Step(0);
            var args = JsonSerializer.SerializeToElement(c.D.Commands.Single(op => op.method == "apply_script_status").args);
            var target = args[0].GetUInt32();
            var token = args[5].GetUInt64();
            var center = new double[] { 86, 0, 103 };
            object Lost(string reason, ulong application, double time) => new
            { kind = "status", gained = false, reason, application, pos = center, time };
            Step(1, Lost("Expired", token + 100, 1));
            check(Count("begin_cast") == 0, $"{scenario} 收到其他施加身份不落塔");
            if (scenario == "重置")
            {
                var initial = sim.Bindings.Keys.Single();
                c = c.NextRound(definition.Build(), 11);
                sim.ClearEncounter();
                beginTrace();
                c.Initialize(sim.Frame(++seq, 0, false));
                submit(c, sim);
                check(sim.Bindings.Keys.Single() != initial, "重置后不再复用旧对象绑定");
                c.Advance(sim.Frame(++seq, 20, false));
                check(!c.D.Commands.Any(), "重置收回旧计时器");
                continue;
            }
            if (scenario == "驱散" || scenario == "死亡")
            {
                if (scenario == "死亡")
                {
                    sim.Actors[target] = sim.Actors[target] with { hp = 0 };
                    Step(8, new { kind = "player_died", actor = target }, Lost("Death", token, 8));
                }
                else Step(8, Lost("Dispelled", token, 8));
                Step(20, Lost("Expired", token, 8));
                check(Count("spawn_actor") == 1 && Count("damage_targets") == 0, $"{scenario} 取消点名");
                continue;
            }
            var expiry = scenario == "刷新" ? 13d : 8d;
            if (scenario == "刷新")
            {
                object Gain(int stacks) => new { kind = "status", application = token, gained = true, param = stacks, duration = 8 };
                Step(2, Gain(0));
                Step(5, Gain(1));
                Step(8);
                check(Count("spawn_actor") == 1, "刷新后原截止时间不落塔");
            }
            foreach (var player in sim.Actors.Values.Where(p => p.player).ToArray())
                sim.Actors[player.id] = player with { pos = [112, 0, 112] };
            Step(expiry + (scenario == "迟到" ? 4 : 0), Lost("Expired", token, expiry));
            if (scenario == "迟到")
            {
                check(Count("begin_cast") == 0 && Count("damage_targets") == 1, "迟到的到期事件直接结算已过期的塔");
                continue;
            }
            if (show)
            {
                var cast = JsonSerializer.SerializeToElement(c.D.Commands.Single(op => op.method == "begin_cast").args);
                check(cast[2].GetDouble() == 3 && cast[5].GetProperty("x").GetDouble() == center[0],
                    $"{scenario} 手动配置的预兆取权威到期位置和时间");
            }
            else check(Count("begin_cast") == 0 && Count("spawn_actor") == 2,
                $"{scenario} 默认只创建结算 Helper");
            Step(expiry + 1, Lost("Expired", token, expiry));
            if (scenario == "落塔后离场") Step(expiry + 2, new { kind = "player_left", actor = target });
            if (scenario == "踩塔" || scenario == "刷新")
            {
                var other = sim.Actors.Values.First(p => p.player && p.id != target);
                sim.Actors[other.id] = other with { pos = [90, 5, 103] };
            }
            if (scenario == "空塔") sim.Actors[3] = sim.Actors[3] with { hp = 0, pos = center };
            Step(expiry + 3);
            if (scenario == "空塔")
            {
                var damage = c.D.Commands.Single(op => op.method == "damage_targets");
                var hit = JsonSerializer.SerializeToElement(damage.args)[0];
                check(hit.GetProperty("targets").EnumerateArray().Select(v => v.GetUInt32()).SequenceEqual(new uint[] { 1, 2 })
                    && hit.GetProperty("damage").GetUInt32() == 20000 && hit.GetProperty("action").ValueKind == JsonValueKind.Null,
                    "失败伤害只结算存活目标各一次，并且没有请求技能表现");
            }
            check(Count("damage_targets") == (scenario == "空塔" ? 1 : 0), $"{scenario} 伤害分支");
            var maps = show ? (scenario == "踩塔" || scenario == "刷新" ? 2 : 1) : 0;
            check(Count("map_effect") == maps && Count("setup_map_effects") == 0, $"{scenario} 地板只由作者调用修改");
            check(sim.Bindings.Count == 1 && Count("begin_cast") == (show ? 1 : 0), $"{scenario} 清理预兆和 Helper，重复到期只落一次塔");
            Step(expiry + 20);
            check(!c.D.Commands.Any(), $"{scenario} 机制结束后无残留回调");
        }
    }
}
