namespace Kawari.Encounters.Scripting;

internal abstract class ScriptEntity(ScriptRuntime runtime, ActorRef wire) : IEntity
{
    internal ScriptRuntime Runtime { get; } = runtime;
    internal ActorRef Wire { get; } = wire;
    public EntityId Id { get; } = runtime.NewId();
    public abstract bool Exists { get; }
    public virtual Position Position => Runtime.Context.D.Position(Require());
    public double Facing => Runtime.Context.D.Rotation(Require());
    internal ActorRef Require() => Exists ? Wire : throw new InvalidOperationException($"副本对象已失效 {Id}");
}

internal sealed class PlayerHandle(ScriptRuntime runtime, uint actor) : ScriptEntity(runtime, actor), IPlayer
{
    internal bool Left { get; set; }
    public bool IsTank => Targets.Tank(Runtime.Context.D, Require());
    public bool IsHealer => Targets.Healer(Runtime.Context.D, Require());
    public override bool Exists => !Left && Runtime.Round.Active && Runtime.Context.D.Snapshot(Wire) is { player: true };
    public bool IsAlive => Exists && Runtime.Context.D.Alive(Wire);
    public IDisposable MultiplyIncomingDamage(EncounterDamageType type, double multiplier, StatusApplicationId? whileStatus = null)
    {
        if (!Enum.IsDefined(type)) throw new ArgumentOutOfRangeException(nameof(type));
        if (!double.IsFinite(multiplier) || multiplier < 0)
            throw new ArgumentOutOfRangeException(nameof(multiplier));
        return AddDamageModifier(type, multiplier, false, whileStatus);
    }

    public IDisposable ReduceOutgoingDamage(double percent, StatusApplicationId? whileStatus = null)
    {
        if (!double.IsFinite(percent) || percent is < 0 or > 100)
            throw new ArgumentOutOfRangeException(nameof(percent));
        return AddDamageModifier(EncounterDamageType.All, (100 - percent) / 100, true, whileStatus);
    }

    private IDisposable AddDamageModifier(EncounterDamageType type, double multiplier, bool outgoing,
        StatusApplicationId? whileStatus)
    {
        var actor = Require();
        var scope = Runtime.Round;
        ScriptRuntime.Application? application = null;
        if (whileStatus is {} status)
        {
            if (!Runtime.Applications.TryGetValue(status.Serial, out application) ||
                application.Id != status || application.Target != Id || application.Removing)
                throw new ArgumentException("伤害倍率需要该玩家身上有效的脚本状态", nameof(whileStatus));
            scope = application.Owner;
        }
        var token = Runtime.NewId().Serial;
        Runtime.Context.D.Emit("set_player_damage_modifier", actor, token,
            type == EncounterDamageType.All ? null : (int)type, multiplier, outgoing, whileStatus?.Serial);
        ResourceLease? lease = null;
        lease = scope.Own(() =>
        {
            application?.Modifiers.Remove(lease!);
            Runtime.Context.D.Emit("remove_player_damage_modifier", actor, token);
        });
        application?.Modifiers.Add(lease);
        return lease;
    }
}

internal abstract class SpawnedEntity(ScriptScope scope, string wireKey, string? name)
    : ScriptEntity(scope.Runtime, new ActorRef(0, wireKey))
{
    internal ScriptScope Scope { get; } = scope;
    internal uint LastWireId { get; set; }
    private ResourceLease? lifetime;
    public override bool Exists => lifetime is { Active: true } && Runtime.Context.D.Find(Wire.Key) is not null;
    internal void Bind()
    {
        Runtime.Spawned.Add(wireKey, this);
        if (name is not null) Runtime.Named.Add(name, this);
        lifetime = Scope.Own(() =>
        {
            if (Runtime.Context.D.Find(wireKey) is not null) BeforeDespawn();
            Runtime.Context.D.Despawn(wireKey);
            Runtime.Spawned.Remove(wireKey);
            if (name is not null) Runtime.Named.Remove(name);
        });
    }
    protected virtual void BeforeDespawn() { }
    public void Despawn() => lifetime?.Dispose();
    internal void Lost() { Runtime.Context.D.Forget(wireKey); Despawn(); }
}

internal abstract class ScriptActor(ScriptScope scope, string wireKey, string? name, bool visible, bool targetable)
    : SpawnedEntity(scope, wireKey, name), IScriptActor
{
    public void SetAiEnabled(bool enabled)
    {
        var actor = Require();
        if (enabled)
            Runtime.Context.Motion.Stop(actor, resumeAi: true);
        else
            Runtime.Context.D.Ai(actor, false);
    }

    public void SetAutoAttackEnabled(bool enabled) =>
        Runtime.Context.D.Emit("set_auto_attack_enabled", Require(), enabled);
    public void SetModelState(byte state) => Runtime.Context.D.Model(Require(), state);
    private ScriptCast? casting;
    internal void Read(ActorSnapshot snapshot)
    {
        visible = snapshot.visible ?? visible;
        targetable = snapshot.targetable ?? targetable;
    }
    public bool IsAlive => Exists && Runtime.Context.D.Alive(Wire);
    public bool Visible
    {
        get { Require(); return visible; }
        set { Runtime.Context.D.Visible(Require(), value); visible = value; }
    }
    public bool Targetable
    {
        get { Require(); return targetable; }
        set { Runtime.Context.D.Targetable(Require(), value); targetable = value; }
    }
    public void MoveTo(Position destination, double speed)
    {
        Checks.Validate(new Circle(destination, 0));
        if (!double.IsFinite(speed) || speed <= 0) throw new ArgumentOutOfRangeException(nameof(speed));
        Runtime.Context.Motion.MoveTo(Require(), destination, speed);
    }
    public void Teleport(Position destination, double facing)
    {
        Checks.Validate(new Circle(destination, 0));
        if (!double.IsFinite(facing)) throw new ArgumentOutOfRangeException(nameof(facing));
        Runtime.Context.Motion.Teleport(Require(), destination, facing);
    }
    public void Face(Position target)
    {
        Checks.Validate(new Circle(target, 0));
        Runtime.Context.D.Move(Require(), Position, Position.AngleTo(target));
    }
    public void PlayAction(ActionKey visual) => Runtime.Context.D.PlayAction(Require(), Runtime.Resources.Actions[visual]);
    public void PlayAction(ActionKey visual, Position destination)
    {
        Checks.Validate(new Circle(destination, 0));
        Runtime.Context.D.Emit("play_action", Require(), Runtime.Resources.Actions[visual], destination);
    }
    public ICast Cast(ActionKey action, IActor target, TimeSpan duration) => Cast(action, target, duration, null);
    internal ICast Cast(ActionKey action, IActor? target, TimeSpan duration, Action<bool>? onResult,
        Circle? circle = null, uint amount = 0, Position? castPosition = null, byte omenDelay = 0,
        bool physical = false, Params? presentation = null)
    {
        var source = Require();
        // 地面读条用无目标 ID，客户端据此读取落点坐标。
        var destination = target != null ? Runtime.RequireLocal(target).Require()
            : castPosition != null ? new ActorRef(0xE0000000) : source;
        var id = Runtime.Resources.Actions[action];
        if (duration < TimeSpan.Zero || duration.TotalDays > 7) throw new ArgumentOutOfRangeException(nameof(duration));
        casting?.Cancel();
        var token = Runtime.NewId().Serial;
        var cast = new ScriptCast(this, action, id, token, onResult);
        Runtime.CastResults.Add(token, cast.Report);
        casting = cast;
        if (circle is null)
        {
            Runtime.Context.D.Emit("begin_cast", source, id, duration.TotalSeconds, destination, omenDelay, castPosition, null, token);
            cast.Timer = Scope.After(duration, cast.Finish);
        }
        else
            Runtime.Context.D.Emit("cast_circle", source, id, circle.Center, circle.Radius,
                duration.TotalSeconds, amount, token, omenDelay, physical, presentation);
        return cast;
    }
    protected override void BeforeDespawn() => casting?.Cancel();

    private sealed class ScriptCast(ScriptActor actor, ActionKey action, uint native, ulong token, Action<bool>? onResult) : ICast
    {
        internal IDisposable? Timer;
        public bool Cancel()
        {
            if (actor.casting != this) return false;
            actor.casting = null;
            Timer?.Dispose();
            actor.Runtime.Context.D.Emit("interrupt_cast", new Params { ["target"] = actor.Wire, ["application"] = token });
            return true;
        }
        internal void Finish()
        {
            if (actor.casting != this || !actor.Exists) return;
            actor.Runtime.Context.D.Emit("end_cast", actor.Wire, native, token);
        }
        internal void Report(bool completed)
        {
            if (actor.casting == this) actor.casting = null;
            Timer?.Dispose();
            actor.Runtime.Enqueue(completed ? new CastFinished(actor.Id, action) : new CastInterrupted(actor.Id, action));
            onResult?.Invoke(completed);
        }
    }
}

internal sealed class BossHandle(ScriptScope scope, string key, string name, bool visible, bool targetable)
    : ScriptActor(scope, key, name, visible, targetable), IBoss
{
    public void StartBattleOnHit() => Runtime.Context.D.Emit("arm_damage_trigger", Require());
    public IReadOnlyList<IPlayer> Enmity() => Runtime.Context.D.Enmity(Require())
        .Where(a => Runtime.Context.D.Snapshot(a) is { player: true })
        .Select(a => Runtime.Player(a.Id)).ToArray();
}
internal sealed class NpcHandle(ScriptScope scope, string key, string name, bool visible, bool targetable)
    : ScriptActor(scope, key, name, visible, targetable), INpc;
internal sealed class HelperHandle(ScriptScope scope, string key, bool visible, bool targetable)
    : ScriptActor(scope, key, null, visible, targetable), IHelper;
internal sealed class ObjectHandle(ScriptScope scope, string key, string name, Position placedAt)
    : SpawnedEntity(scope, key, name), IEventObject
{
    public override Position Position { get { Require(); return placedAt; } }
    public void SetEventState(byte state) => Runtime.Context.D.Emit("set_event_object_state", Require(), state);
    public void Animate(uint state, uint timeline) => Runtime.Context.D.ObjectAnimation(Require(), state, timeline);
}
