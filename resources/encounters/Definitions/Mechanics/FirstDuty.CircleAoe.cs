using System;
using Kawari.Encounters.Scripting;

// 与主文件保持相同的命名空间和类名，就能直接使用主文件中的 CircleAoe 技能键。
namespace Script.Definitions;

public partial class FirstDuty
{
    private static void CastCircleAoe(IEncounterScope battle, IBoss boss)
    {
        // 开始读条时锁定圆心。玩家在读条期间仍可进出范围。
        var area = new Circle(boss.Position, 4);

        // 本次读条成功后，按当时站位对圈内存活玩家造成伤害。
        battle.Cast(boss, CircleAoe, TimeSpan.FromSeconds(3),
            onFinish: () => battle.Combat.DamageInside(boss, area, 1_000));
    }
}
