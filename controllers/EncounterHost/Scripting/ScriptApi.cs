// 副本脚本的类型化作者接口，回调由当前实例直接调用。
#nullable enable
using System;
using System.Collections.Generic;

namespace Kawari.Encounters.Scripting;

public interface IEncounterScript : ITimeLineDefinition
{
    void Configure(ScriptResources resources);
    TimeLineDef ITimeLineDefinition.Build()
    {
        var resources = new ScriptResources();
        Configure(resources);
        resources.Validate();
        return new TimeLineDef { TimeLineName = DefinitionId, Script = this, Resources = resources };
    }
    void OnSetup(IEncounterScope round);
    void OnBattleStart(IEncounterScope battle);
}

public interface IEncounterScope : IDisposable
{
    IEntityFactory Entities { get; }
    IScene Scene { get; }
    IEvents Events { get; }
    IParty Party { get; }
    IChecks Check { get; }
    ICombat Combat { get; }
    // 默认以自身为目标。作用域取消或读条中断时，跳过完成回调。
    ICast Cast(IScriptActor caster, ActionKey action, TimeSpan duration, Action onFinish, IActor? target = null);
    IEncounterScope Child(string name);
    void Complete();
    IDisposable After(TimeSpan delay, Action callback);
    StatusApplicationId ApplyStatus(IPlayer target, StatusKey status, IActor source, TimeSpan duration, ushort stacks = 0);
    bool RefreshStatus(StatusApplicationId application, TimeSpan duration, ushort? stacks = null);
    bool RemoveStatus(StatusApplicationId application);
}

// Key 对应副本资源表中的符号名。各种资源独立校验。
public readonly record struct BossTemplate(string Key);
public readonly record struct NpcTemplate(string Key);
public readonly record struct HelperTemplate(string Key);
public readonly record struct ObjectTemplate(string Key);
public readonly record struct OmenStyle(string Key);
public readonly record struct StatusKey(string Key);
public readonly record struct ActionKey(string Key);
public readonly record struct MapEffectKey(string Key);
public readonly record struct EntityId(ulong Instance, ulong Round, ulong Serial);
public readonly record struct StatusApplicationId(ulong Instance, ulong Round, ulong Serial);

public sealed record SpawnAt(Position Position, double Facing = 0,
    bool? Visible = null, bool? Targetable = null);

public interface IEntityFactory
{
    IBoss SpawnBoss(string key, BossTemplate template, SpawnAt at);
    INpc SpawnNpc(string key, NpcTemplate template, SpawnAt at);
    IHelper SpawnHelper(HelperTemplate template, SpawnAt at, IActor? owner = null);
    IEventObject SpawnEventObject(string key, ObjectTemplate template, Position at);
    IBoss RequireBoss(string key);
}

public interface IEntity
{
    EntityId Id { get; }
    bool Exists { get; }
    Position Position { get; }
}

public interface IActor : IEntity
{
    bool IsAlive { get; }
}

public interface IPlayer : IActor { }

public interface IScriptActor : IActor
{
    bool Visible { get; set; }
    bool Targetable { get; set; }
    void MoveTo(Position destination, double speed);
    void Teleport(Position destination, double facing);
    void Face(Position target);
    ICast Cast(ActionKey action, IActor target, TimeSpan duration);
    void PlayAction(ActionKey visual);
    void Despawn();
}

public interface ICast { bool Cancel(); }
public interface IBoss : IScriptActor { void StartBattleOnHit(); }
public interface INpc : IScriptActor { }
public interface IHelper : IScriptActor { }
public interface IEventObject : IEntity
{
    void Animate(uint state, uint timeline);
    void Despawn();
}

public abstract record Area;
public sealed record Circle(Position Center, double Radius) : Area;
public sealed record Donut(Position Center, double InnerRadius, double OuterRadius) : Area;
public sealed record Cone(Position Origin, double Facing, double Radius, double HalfAngle) : Area;
public sealed record Rectangle(Position Origin, double Facing, double Length, double Width) : Area;

public interface IOmen { void Hide(); }
public enum MapEffectMode { Persistent, OneShot }
public interface IScene
{
    void InitializeMap(IReadOnlyList<ushort> states, ushort flags);
    void Weather(byte weather, TimeSpan fade);
    void Music(uint bgm);
    void Cutscene(uint cutscene);
    void Icon(IActor actor, uint icon);
    IDisposable Tether(IActor from, IActor to, uint channel, byte slot = 0);
    void PlayTogether(params (IScriptActor Actor, ushort Timeline)[] entries);
    IOmen SpawnOmen(Area area, OmenStyle style, TimeSpan duration);
    void MapEffect(MapEffectKey effect);
    void MapEffect(byte index, ushort state, ushort timeline, MapEffectMode mode);
}

// 世界事件和脚本可发布的事件共用订阅接口。
public interface IEncounterEvent { }
public interface IScriptEvent : IEncounterEvent { }
public interface IEvents
{
    IDisposable On<T>(Func<T, bool> filter, Action<T> handler) where T : IEncounterEvent;
    IDisposable Once<T>(Func<T, bool> filter, Action<T> handler) where T : IEncounterEvent;
    void Publish<T>(T value) where T : IScriptEvent;
}

public static class StatusSubscriptions
{
    public static IDisposable OnStatusExpired(this IEvents events, StatusApplicationId application,
        Action<StatusRemoved> handler) =>
        events.On<StatusRemoved>(e => e.Application == application && e.Reason == RemoveReason.Expired, handler);
}

public enum RemoveReason { Expired, Dispelled, Death, Script, Replaced, Reset, Left, Unknown }
public sealed record StatusGained(StatusApplicationId Application, StatusKey Status, EntityId Target,
    EntityId Source, uint Revision = 1) : IEncounterEvent;
public sealed record StatusRejected(StatusApplicationId Application, StatusKey Status, EntityId Target,
    EntityId Source) : IEncounterEvent;
public sealed record StatusRefreshed(StatusApplicationId Application, TimeSpan Duration, uint Revision = 1) : IEncounterEvent;
public sealed record StatusStacksChanged(StatusApplicationId Application, int Before, int After, uint Revision = 1) : IEncounterEvent;
public sealed record StatusRemoved(StatusApplicationId Application, StatusKey Status, EntityId Target,
    EntityId Source, Position TargetPosition, RemoveReason Reason, uint Revision = 1) : IEncounterEvent;
public sealed record PlayerDied(EntityId Player) : IEncounterEvent;
public sealed record PlayerRevived(EntityId Player) : IEncounterEvent;
public sealed record PlayerLeft(EntityId Player) : IEncounterEvent;
public sealed record NpcDied(EntityId Npc) : IEncounterEvent;
public sealed record ObjectInteracted(EntityId Object, EntityId Player) : IEncounterEvent;
public sealed record CastFinished(EntityId Caster, ActionKey Action) : IEncounterEvent;
public sealed record CastInterrupted(EntityId Caster, ActionKey Action) : IEncounterEvent;

public interface IParty
{
    IReadOnlyList<IPlayer> Living();
    IPlayer? RandomLiving();
}

public sealed record TowerResult(IReadOnlyList<IPlayer> Occupants, bool Passed);
public sealed record StackResult(IReadOnlyList<IPlayer> Participants, bool Passed);
public sealed record SpreadResult(IReadOnlyList<IPlayer> OverlappingPlayers, bool Passed);
public interface IChecks
{
    IReadOnlyList<IPlayer> Inside(Area area, IReadOnlyList<IPlayer> candidates);
    TowerResult Tower(Area area, IReadOnlyList<IPlayer> candidates, int min, int? max = null);
    StackResult Stack(IPlayer anchor, double radius, IReadOnlyList<IPlayer> candidates, int min);
    SpreadResult Spread(IReadOnlyList<IPlayer> marked, double minDistance);
}

public interface ICombat
{
    void DamageInside(IActor source, Area area, uint amount);
    void Damage(IActor source, IReadOnlyList<IPlayer> targets, uint amount);
    void Damage(IActor source, ActionKey action, IReadOnlyList<IPlayer> targets, uint amount);
}
