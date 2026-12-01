using System;
using System.Linq;
using Kawari.Encounters;
using Kawari.Encounters.Scripting;

namespace Script.Definitions;

public partial class X6r8Encounter
{
    private static readonly Position ArenaCenter = Position.Center;

    private static TimeSpan Seconds(double seconds) => TimeSpan.FromSeconds(seconds);

    private void ReturnToCenter(IBoss boss, IEncounterScope battle)
    {
        boss.SetAutoAttackEnabled(false);
        battle.TurnTo(boss, ArenaCenter, Seconds(0.20), PlayReturn);

        void PlayReturn()
        {
            boss.PlayAction(回中, ArenaCenter);
            // 旧录像中动作后约 0.15 秒仍在原地，约 0.89 秒已到场中。
            battle.Debug("Return");
            battle.After(0.15, () =>
            {
                if (boss.IsAlive)
                {
                    battle.MoveTo(boss, ArenaCenter, Seconds(0.74), OnArrival);
                }
            });
        }

        void OnArrival()
        {
            var useWindMagic = Random.Shared.Next(2) == 0;
            if (!boss.IsAlive)
            {
                return;
            }

            battle.TurnTo(boss, 3.1416, Seconds(1), () =>
            {
                if (useWindMagic)
                {
                    CastWindMagic(boss, battle);
                }
                else
                {
                    CastEarthMagic(boss, battle);
                }
            });
        }
    }

    private void CastSpaceSlash(IBoss boss, IHelper helper, IEncounterScope battle)
    {
        boss.SetAiEnabled(false);
        boss.SetAutoAttackEnabled(false);
        var origin = boss.Position;
        helper.Teleport(origin, boss.Facing);

        // 本体包内 1.3 秒加客户端技能表 2.4 秒，原生读条显示 3.7 秒。
        battle.CastAnimation(boss, 空间斩起手, Seconds(1.3), Seconds(0.3), animationLock: 3.1f);
        // 两个读条同帧开始。助手的读条到期时按实时站位结算并立即确认 HP。
        battle.Combat.CastCircle(helper, 空间斩, new Circle(origin, 100),
            Seconds(3.7), 180_000, physical: true,
            result: new CastResultOptions(Seconds(0), AnimationLock: 3.1f, ContinueAction: true));
        battle.After(6.7, () =>
        {
            boss.SetAiEnabled(true);
            boss.SetAutoAttackEnabled(true);
        });
    }

    private void CastEarthMagic(IBoss boss, IEncounterScope battle)
    {
        boss.SetAiEnabled(false);
        boss.SetAutoAttackEnabled(false);
        var crossAction = new Random().Next(0, 2) <= 1 ? 土之魔技 : 土之魔技_斜;
        battle.Cast(
            boss, crossAction, Seconds(5.7),
            () =>
            {
                var crossFacing = crossAction == 土之魔技_斜 ? boss.Facing + 45d.ToRadians() : boss.Facing;
                var cross = new Cross(boss.Position, crossFacing, 15, 6);
                var crossHits = battle.Check.Inside(cross, battle.Party.Living());
                battle.Combat.Hit(
                    boss, crossAction, crossHits, 80_000, status: 魔法易伤, duration: 3, animationTarget: boss);
            },
            boss,
            omenDelay: 48);

        var circleHelper = battle.Entities.SpawnHelper(MechanicHelperTemplate, new(boss.Position), boss);
        battle.Combat.CastCircle(
            circleHelper, 土之魔技_钢铁, new(boss.Position, 8), Seconds(5.7), 80_000, omenDelay: 48);

        const uint FanDamage = 160_000;
        var fanAssignments = battle.Party.Living()
            .Select(target => (Target: target, Helper: battle.Entities.SpawnHelper(
                MechanicHelperTemplate, new(boss.Position), boss)))
            .ToArray();

        battle.Events.Once<CastFinished>(
            finished => finished.Caster == circleHelper.Id && finished.Action == 土之魔技_钢铁,
            _ => battle.After(0.1, () =>
            {
                var players = battle.Party.Living();
                foreach (var (target, helper) in fanAssignments)
                {
                    if (!target.IsAlive || !helper.Exists)
                    {
                        continue;
                    }

                    helper.Face(target.Position);
                    var cone = new Cone(helper.Position, helper.Facing, 40, Math.PI / 12);
                    var fanHits = battle.Check.Inside(cone, players);
                    battle.Combat.Hit(helper, 土之魔技_扇形, fanHits, FanDamage,
                        animationTarget: helper, status: 魔法易伤, duration: 1);
                }

                battle.After(1.5, () =>
                {
                    boss.SetAiEnabled(true);
                    boss.SetAutoAttackEnabled(true);
                });
            }));
    }

    private void CastWindMagic(IBoss boss, IEncounterScope battle)
    {
        boss.SetAiEnabled(false);
        boss.SetAutoAttackEnabled(false);
        var crossAction = new Random().Next(0, 2) <= 1 ? 风之魔技 : 风之魔技_斜;
        battle.Cast(
            boss, crossAction, Seconds(5.7),
            () =>
            {
                var crossFacing = crossAction == 风之魔技_斜 ? boss.Facing + 45d.ToRadians() : boss.Facing;
                var cross = new Cross(boss.Position, crossFacing, 15, 6);
                var crossHits = battle.Check.Inside(cross, battle.Party.Living());
                battle.Combat.Hit(
                    boss, crossAction, crossHits, 80_000, status: 魔法易伤, duration: 3, animationTarget: boss);
            },
            boss,
            omenDelay: 48);

        var donutHelper = battle.Entities.SpawnHelper(MechanicHelperTemplate, new(boss.Position), boss);
        // 提前创建发包演员，让客户端有时间收到它们。扇形目标仍在结算时选择。
        var fanHelpers = Enumerable.Range(0, 4)
            .Select(_ => battle.Entities.SpawnHelper(MechanicHelperTemplate, new(boss.Position), boss))
            .ToArray();

        battle.Cast(donutHelper, 风之魔技_月环, Seconds(5.7), () =>
        {
            var donut = new Donut(boss.Position, 8, 20);
            var donutHits = battle.Check.Inside(donut, battle.Party.Living());
            battle.Combat.Hit(
                boss, 风之魔技_月环, donutHits, 80_000, status: 魔法易伤,duration:1, animationTarget: donutHelper);

            const uint FanDamagePerPlayer = 190_000;
            var targetDps = Random.Shared.Next(2) == 0;
            targetDps =false;
            var players = battle.Party.Living();
            var fanAssignments = players
                .Where(player => targetDps
                    ? !player.IsTank && !player.IsHealer
                    : player.IsTank || player.IsHealer)
                .Zip(fanHelpers);

            foreach (var (target, helper) in fanAssignments)
            {
                if (!target.IsAlive || !helper.Exists)
                {
                    continue;
                }
                helper.Face(target.Position);
                var cone = new Cone(helper.Position, helper.Facing, 40, 12.5.ToRadians());
                var fanHits = battle.Check.Inside(cone, players);
                battle.Combat.Hit(helper, 风之魔技_扇形, fanHits, FanDamagePerPlayer * 2,
                    physical: false, split: true, status: 魔法易伤, duration: 1, animationTarget: helper);
            }

            battle.After(1.5, () =>
            {
                boss.SetAiEnabled(true);
                boss.SetAutoAttackEnabled(true);
            });
        }, omenDelay: 48);
    }
}
