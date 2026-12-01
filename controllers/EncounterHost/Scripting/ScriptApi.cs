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
    // 战斗中的每次宿主更新，先处理事件和到期回调，再执行 Tick。
    void Tick(IEncounterScope battle, double deltaSeconds) { }
}

public interface IEncounterScope : IDisposable
{
    void TurnTo(IScriptActor actor, Position target, TimeSpan duration, Action? onFinish = null);
    /// <summary>原地沿最短方向转到绝对朝向，单位为弧度。</summary>
    void TurnTo(IScriptActor actor, double facing, TimeSpan duration, Action? onFinish = null);
    void MoveTo(IScriptActor actor, Position destination, TimeSpan duration, Action? onFinish = null);
    Random Random { get; }
    IEntityFactory Entities { get; }
    IScene Scene { get; }
    IEvents Events { get; }
    IParty Party { get; }
    IChecks Check { get; }
    ICombat Combat { get; }
    // 默认以自身为目标。omenDelay 以 0.1 秒为单位。作用域取消或读条中断时，跳过完成回调。
    ICast Cast(IScriptActor caster, ActionKey action, TimeSpan duration, Action onFinish,
        IActor? target = null, Position? castPosition = null, byte omenDelay = 0);
    ICast CastAnimation(IScriptActor caster, ActionKey action, TimeSpan duration,
        TimeSpan resultDelay, float animationLock);
    IEncounterScope Child(string name);
    void Complete();
    void Debug(string message);
    IDisposable After(TimeSpan delay, Action callback);
    // 按副本时钟延后执行一次。返回值可用于提前取消。
    IDisposable After(double seconds, Action callback)
    {
        if (!double.IsFinite(seconds) || seconds < 0 || seconds > TimeSpan.FromDays(7).TotalSeconds)
            throw new ArgumentOutOfRangeException(nameof(seconds));
        return After(TimeSpan.FromSeconds(seconds), callback);
    }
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

public sealed record CastResultOptions(TimeSpan Delay, float AnimationLock = 0.6f,
    bool ContinueAction = false, IReadOnlyList<TimeSpan>? HpConfirmationDelays = null);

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
    /// <summary>当前面向的弧度，0 为 +Z，π/2 为 +X。</summary>
    double Facing { get; }
}

public interface IPlayer : IActor
{
    bool IsTank { get; }
    bool IsHealer { get; }
    IDisposable MultiplyIncomingDamage(EncounterDamageType type, double multiplier, StatusApplicationId? whileStatus = null);
    IDisposable ReduceOutgoingDamage(double percent, StatusApplicationId? whileStatus = null);
}

public enum EncounterDamageType
{
    Unique = 0, Slashing = 1, Piercing = 2, Blunt = 3, Shot = 4,
    Magic = 5, Breath = 6, Physical = 7, LimitBreak = 8, All = 255
}

public interface IScriptActor : IActor
{
    void SetAiEnabled(bool enabled);
    void SetAutoAttackEnabled(bool enabled);
    void SetModelState(byte state);
    bool Visible { get; set; }
    bool Targetable { get; set; }
    void MoveTo(Position destination, double speed);
    void Teleport(Position destination, double facing);
    void Face(Position target);
    ICast Cast(ActionKey action, IActor target, TimeSpan duration);
    void PlayAction(ActionKey visual);
    void PlayAction(ActionKey visual, Position destination);
    void Despawn();
}

public interface ICast { bool Cancel(); }
public interface IBoss : IScriptActor
{
    void StartBattleOnHit();
    IReadOnlyList<IPlayer> Enmity();
}
public interface INpc : IScriptActor { }
public interface IHelper : IScriptActor { }
public interface IEventObject : IEntity
{
    void SetEventState(byte state);
    void Animate(uint state, uint timeline);
    void Despawn();
}

public abstract record Area;
public sealed record Circle(Position Center, double Radius) : Area;
public sealed record Donut(Position Center, double InnerRadius, double OuterRadius) : Area;
public sealed record Cone(Position Origin, double Facing, double Radius, double HalfAngle) : Area;
public static class AngleExtensions
{
    public static double ToRadians(this double degrees) => degrees * (Math.PI / 180.0);
    public static double ToRadians(this float degrees) => ((double)degrees).ToRadians();
}

public sealed record Rectangle(Position Origin, double Facing, double Length, double Width) : Area;
// ArmLength 从中心量到单臂端点，Width 为每条臂的全宽。转动 π/4 即为 X 字。
public sealed record Cross(Position Center, double Facing, double ArmLength, double Width) : Area;
// 与 Cone 相同，HalfAngle 是弧度制半角。
public sealed record DonutSector(Position Center, double Facing, double InnerRadius, double OuterRadius, double HalfAngle) : Area;
// Length 和 Width 都是全长，中心两侧各占一半。
public sealed record CenteredRectangle(Position Center, double Facing, double Length, double Width) : Area;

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
    void SetEventObjectState(uint layoutId, byte state);
}

// 世界事件和脚本可发布的事件共用订阅接口。
public interface IEncounterEvent { }
public interface IScriptEvent : IEncounterEvent { }
public interface IEvents
{
    IDisposable On<T>(Func<T, bool> filter, Action<T> handler) where T : IEncounterEvent;
    IDisposable Once<T>(Func<T, bool> filter, Action<T> handler) where T : IEncounterEvent;
    void Publish<T>(T value) where T : IScriptEvent;
    IDisposable OnStatusTick(StatusApplicationId application, TimeSpan interval, Action<StatusTick> handler);
    IDisposable OnStatusTick(StatusApplicationId application, double seconds, Action<StatusTick> handler) =>
        OnStatusTick(application, TimeSpan.FromSeconds(seconds), handler);
}

public static class StatusSubscriptions
{
    public static IDisposable OnStatusGained(this IEvents events, StatusApplicationId application,
        Action<StatusGained> handler) => events.Once<StatusGained>(e => e.Application == application, handler);

    public static IDisposable OnStatusExpired(this IEvents events, StatusApplicationId application,
        Action<StatusRemoved> handler) =>
        events.Once<StatusRemoved>(e => e.Application == application && e.Reason == RemoveReason.Expired, handler);
}

public sealed record StatusTick(StatusApplicationId Application, StatusKey Status, IPlayer Target,
    EntityId Source, int Count, int Stacks);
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
public sealed record PartyCutscenesFinished : IEncounterEvent;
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
    // 查询 World 在当前帧确认的状态，任意来源均匹配。
    bool HasStatus(IActor actor, StatusKey status);
    bool Contains(Area area, Position point);
    IReadOnlyList<IPlayer> Inside(Area area, IReadOnlyList<IPlayer> candidates);
    TowerResult Tower(Area area, IReadOnlyList<IPlayer> candidates, int min, int? max = null);
    StackResult Stack(IPlayer anchor, double radius, IReadOnlyList<IPlayer> candidates, int min);
    SpreadResult Spread(IReadOnlyList<IPlayer> marked, double minDistance);
}

public interface ICombat
{
    void Hit(IActor source, ActionKey action, IReadOnlyList<IPlayer> targets, uint amount,
        bool physical = false, bool split = false, StatusKey? status = null, double duration = 0,
        bool punishRepeat = false, ushort statusParam = 0, IActor? animationTarget = null);
    void Knockback(IActor source, ActionKey action, IReadOnlyList<IPlayer> targets, ushort row, bool resistible = true);
    // omenDelay 以 0.1 秒为单位，仅影响地面预兆的出现时间。
    ICast CastCircle(IScriptActor caster, ActionKey action, Circle area, TimeSpan duration, uint amount,
        byte omenDelay = 0, bool physical = false, CastResultOptions? result = null);
    void DamageInside(IActor source, Area area, uint amount);
    void Damage(IActor source, IReadOnlyList<IPlayer> targets, uint amount);
    void Damage(IActor source, ActionKey action, IReadOnlyList<IPlayer> targets, uint amount);
}
