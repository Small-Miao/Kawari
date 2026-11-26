namespace Kawari.Encounters.Scripting;

public sealed record ActorTemplate(uint Base, uint Name, uint Hp = 1, byte Level = 100,
    ushort? Model = null, bool Visible = true, bool Targetable = false, bool Ai = false);
public sealed record EventObjectTemplate(uint Base, uint Layout, byte State = 0, byte Flags = 0, uint Args1 = 0, uint Args2 = 0);
public sealed record MapCue(byte Index, ushort State, ushort Timeline, MapEffectMode Mode = MapEffectMode.Persistent);
public sealed record OmenTemplate(HelperTemplate Caster, ActionKey Action, Area Footprint);

public sealed class ScriptResources
{
    public Dictionary<BossTemplate, ActorTemplate> Bosses { get; } = [];
    public Dictionary<NpcTemplate, ActorTemplate> Npcs { get; } = [];
    public Dictionary<HelperTemplate, ActorTemplate> Helpers { get; } = [];
    public Dictionary<ObjectTemplate, EventObjectTemplate> Objects { get; } = [];
    public Dictionary<StatusKey, ushort> Statuses { get; } = [];
    public Dictionary<ActionKey, uint> Actions { get; } = [];
    public Dictionary<MapEffectKey, MapCue> MapEffects { get; } = [];
    public Dictionary<OmenStyle, OmenTemplate> Omens { get; } = [];
    internal Dictionary<ushort, StatusKey> StatusNames { get; } = [];

    internal void Validate()
    {
        foreach (var actor in Bosses.Values.Concat(Npcs.Values).Concat(Helpers.Values))
            if (actor.Base == 0 || actor.Hp == 0) throw new InvalidDataException("演员模板缺少基础 ID 或生命值");
        foreach (var (key, id) in Statuses)
            if (id == 0 || !StatusNames.TryAdd(id, key)) throw new InvalidDataException($"状态绑定无效或重复 {key.Key} = {id}");
        foreach (var (key, id) in Actions)
            if (id == 0) throw new InvalidDataException($"技能绑定无效 {key.Key}");
        foreach (var (key, omen) in Omens)
        {
            if (!Helpers.ContainsKey(omen.Caster) || !Actions.ContainsKey(omen.Action))
                throw new InvalidDataException($"预兆缺少 Helper 或技能绑定 {key.Key}");
            Checks.Validate(omen.Footprint);
        }
        foreach (var (key, cue) in MapEffects)
            if (!Enum.IsDefined(cue.Mode)) throw new InvalidDataException($"地图效果模式无效 {key.Key}");
    }
}
