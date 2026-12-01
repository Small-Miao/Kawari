using Kawari.Encounters;
using Kawari.Encounters.Scripting;

namespace Script.Definitions;

public partial class X6raEncounter : IEncounterScript
{
    private const string BlueBossName = "main_blue";
    private const string RedBossName = "main_red";

    private static readonly BossTemplate BlueBossTemplate = new(BlueBossName);
    private static readonly BossTemplate RedBossTemplate = new(RedBossName);

    public string DefinitionId => "x6ra_2.new";

    public void Configure(ScriptResources resources)
    {
        resources.Bosses[BlueBossTemplate] = new(
            Base: 19288, Name: 14369, Hp: 1_000_000, Level: 100, Visible: false, Targetable: true);
        resources.Bosses[RedBossTemplate] = new(
            Base: 19287, Name: 14370, Hp: 1_000_000, Level: 100, Visible: true, Targetable: true);
    }

    public void OnSetup(IEncounterScope round)
    {
        round.Entities.SpawnBoss(BlueBossName, BlueBossTemplate, new(Position.Center));
        round.Entities.SpawnBoss(RedBossName, RedBossTemplate, new(Position.Center));
    }

    public void OnBattleStart(IEncounterScope battle)
    {
    }
}
