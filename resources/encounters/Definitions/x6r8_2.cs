using Kawari.Encounters;
using Kawari.Encounters.Scripting;

namespace Script.Definitions;

public partial class X6r8Encounter : IEncounterScript
{
    private const string MainBossName = "HowingBlade.main";

    private static readonly BossTemplate MainBossTemplate = new(MainBossName);
    private static readonly HelperTemplate MechanicHelperTemplate = new("HowingBlade.helper");
    private static readonly HelperTemplate WolfShadowTemplate = new("HowingBlade.shadow");
    private static readonly HelperTemplate WindWolfTemplate = new("HowingBlade.wind-wolf");
    private static readonly HelperTemplate GleamingFangTemplate = new("HowingBlade.fang");

    private bool _fenceReady;

    public string DefinitionId => "x6r8_2.new";

    public void Configure(ScriptResources resources)
    {
        resources.Bosses[MainBossTemplate] = new(
            Base: 18215,
            Name: 13843,
            Hp: 67_582_753,
            Level: 100,
            Visible: true,
            Targetable: true,
            Ai: true,
            EngageRange: 5,
            AutoAttackRange: 7,
            AutoAttackDamage: 0);
        resources.Helpers[MechanicHelperTemplate] = new(
            Base: 9020, Name: 13843, Visible: true, Targetable: false, ShowInEnemyList: false);
        resources.Helpers[WolfShadowTemplate] = new(18216, 13843);
        resources.Helpers[WindWolfTemplate] = new(18218, 13846);
        resources.Helpers[GleamingFangTemplate] = new(18221, 13850);

        RegisterActionKeys(resources);
        RegisterStatusKeys(resources);
    }

    public void OnSetup(IEncounterScope round)
    {
        round.Scene.SetEventObjectState(11133014, 0x00);
        var boss = round.Entities.SpawnBoss(MainBossName, MainBossTemplate, new(ArenaCenter));
        boss.StartBattleOnHit();
        round.Events.Once<PartyCutscenesFinished>(
            _ => true,
            _ => round.Scene.SetEventObjectState(11133014, 0x07));
        round.Scene.MapEffect(0, 0x0004, 0x0002, MapEffectMode.Persistent);
    }

    public void OnBattleStart(IEncounterScope battle)
    {
        _fenceReady = true;
        var boss = battle.Entities.RequireBoss(MainBossName);
        // 开怪时先创建助手，两个读条开始前客户端已经收到该演员。
        var spaceSlashHelper = battle.Entities.SpawnHelper(MechanicHelperTemplate, new(ArenaCenter), boss);
        battle.After(10, () => CastSpaceSlash(boss, spaceSlashHelper, battle));
        battle.After(20, () => ReturnToCenter(boss, battle));
        battle.After(40, () => ReturnToCenter(boss, battle));
    }

    public void Tick(IEncounterScope battle, double deltaSeconds)
    {
        if (!_fenceReady)
        {
            return;
        }

        var boss = battle.Entities.RequireBoss(MainBossName);
        var fence = new Donut(ArenaCenter, 12, 999);
        var hits = battle.Check.Inside(fence, battle.Party.Living());
        if (hits.Count == 0)
        {
            return;
        }

        // 电墙每秒最多结算八次。
        _fenceReady = false;
        battle.After(0.125, () => _fenceReady = true);
        battle.Combat.Damage(boss, FenceTickAction, hits, 10_000);
    }
}
