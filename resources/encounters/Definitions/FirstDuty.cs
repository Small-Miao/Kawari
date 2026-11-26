using Kawari.Encounters;
using Kawari.Encounters.Scripting;

namespace Script.Definitions;

public partial class FirstDuty : IEncounterScript
{
    public string DefinitionId => "dev.firstduty";
    private static readonly BossTemplate MainBoss = new("mainboss");
    private static readonly ActionKey CircleAoe = new("circle-aoe");

    public void Configure(ScriptResources resources)
    {
        resources.Bosses[MainBoss] = new(19506, 7131, 10000, 100, 4967, Targetable: true);
        // 手动指定读条使用的技能。29452 对应半径 4 的圆形技能。
        resources.Actions[CircleAoe] = 29452;
    }

    public void OnBattleStart(IEncounterScope battle)
    {
        // 开战时调用一次。机制的具体写法在 Mechanics/FirstDuty.CircleAoe.cs。
        var boss = battle.Entities.RequireBoss("mainboss");
        CastCircleAoe(battle, boss);
    }

    public void OnSetup(IEncounterScope round)
    {
        var boss = round.Entities.SpawnBoss("mainboss", MainBoss, new(Position.Center));
        boss.StartBattleOnHit();
    }
}
