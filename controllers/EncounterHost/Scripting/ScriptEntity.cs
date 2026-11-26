namespace Kawari.Encounters.Scripting;

internal abstract class ScriptEntity(ScriptRuntime runtime, ActorRef wire) : IEntity
{
    internal ScriptRuntime Runtime { get; } = runtime;
    internal ActorRef Wire { get; } = wire;
    public EntityId Id { get; } = runtime.NewId();
    public abstract bool Exists { get; }
    public virtual Position Position => Runtime.Context.D.Position(Require());
    internal ActorRef Require() => Exists ? Wire : throw new InvalidOperationException($"副本对象已失效 {Id}");
}

internal sealed class PlayerHandle(ScriptRuntime runtime, uint actor) : ScriptEntity(runtime, actor), IPlayer
{
    internal bool Left { get; set; }
    public override bool Exists => !Left && Runtime.Round.Active && Runtime.Context.D.Snapshot(Wire) is { player: true };
    public bool IsAlive => Exists && Runtime.Context.D.Alive(Wire);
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
    public ICast Cast(ActionKey action, IActor target, TimeSpan duration) => Cast(action, target, duration, null);
    internal ICast Cast(ActionKey action, IActor target, TimeSpan duration, Action<bool>? onResult)
    {
        var source = Require();
        var destination = Runtime.RequireLocal(target).Require();
        var id = Runtime.Resources.Actions[action];
        if (duration < TimeSpan.Zero || duration.TotalDays > 7) throw new ArgumentOutOfRangeException(nameof(duration));
        casting?.Cancel();
        var token = Runtime.NewId().Serial;
        Runtime.Context.D.Emit("begin_cast", source, id, duration.TotalSeconds, destination, 0, null, null, token);
        var cast = new ScriptCast(this, action, id, token, onResult);
        Runtime.CastResults.Add(token, cast.Report);
        casting = cast;
        cast.Timer = Scope.After(duration, cast.Finish);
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
}
internal sealed class NpcHandle(ScriptScope scope, string key, string name, bool visible, bool targetable)
    : ScriptActor(scope, key, name, visible, targetable), INpc;
internal sealed class HelperHandle(ScriptScope scope, string key, bool visible, bool targetable)
    : ScriptActor(scope, key, null, visible, targetable), IHelper;
internal sealed class ObjectHandle(ScriptScope scope, string key, string name, Position placedAt)
    : SpawnedEntity(scope, key, name), IEventObject
{
    public override Position Position { get { Require(); return placedAt; } }
    public void Animate(uint state, uint timeline) => Runtime.Context.D.ObjectAnimation(Require(), state, timeline);
}
