namespace Kawari.Encounters.Scripting;

internal sealed class ResourceLease(Action cleanup) : IDisposable
{
    private Action? release = cleanup;
    public bool Active => release is not null;
    public void Dispose() => Interlocked.Exchange(ref release, null)?.Invoke();
}

internal sealed partial class ScriptScope : IEncounterScope, IEvents, IEntityFactory, IScene, ICombat
{
    private readonly LinkedList<IDisposable> owned = new();
    internal ScriptRuntime Runtime { get; }
    private readonly ResourceLease? parentLink;
    internal bool Active { get; private set; } = true;
    private readonly string path;

    internal ScriptScope(ScriptRuntime runtime, ScriptScope? parent = null, string name = "轮次")
    {
        Runtime = runtime;
        path = parent is null ? name : $"{parent.path}/{name}";
        parentLink = parent?.Own(Dispose);
    }

    private void EnsureActive() => ObjectDisposedException.ThrowIf(!Active, this);
    internal ResourceLease Own(Action cleanup)
    {
        EnsureActive();
        LinkedListNode<IDisposable>? node = null;
        var lease = new ResourceLease(() => { owned.Remove(node!); cleanup(); });
        node = owned.AddLast(lease);
        return lease;
    }

    public IEncounterScope Child(string name)
    {
        ArgumentException.ThrowIfNullOrWhiteSpace(name);
        return new ScriptScope(Runtime, this, name);
    }
    public void Complete() { EnsureActive(); Runtime.Context.Complete(); }

    public void Debug(string message)
    {
        EnsureActive();
        ArgumentNullException.ThrowIfNull(message);
        // World 会按 UTF-8 字节截断。先限制长度，避免大段日志撑满宿主响应帧。
        const int maxMessageLength = 774;
        if (message.Length > maxMessageLength)
        {
            var length = char.IsHighSurrogate(message[maxMessageLength - 1])
                ? maxMessageLength - 1 : maxMessageLength;
            message = message[..length];
        }
        Runtime.Context.D.Emit("debug_message", message);
    }

    internal void Invoke(string operation, Action callback)
    {
        try { callback(); }
        catch (Exception ex)
        {
            var c = Runtime.Context;
            throw new InvalidOperationException($"副本 {c.Definition.TimeLineName} 第 {c.RoundId} 轮 {c.EventTime:F3}s，{path} 的{operation}失败", ex);
        }
    }

    public void Dispose()
    {
        if (!Active) return;
        Active = false;
        parentLink?.Dispose();
        while (owned.Last is { } last) last.Value.Dispose();
    }

    public IDisposable After(TimeSpan delay, Action callback)
    {
        EnsureActive();
        ArgumentNullException.ThrowIfNull(callback);
        if (delay < TimeSpan.Zero || delay.TotalDays > 7) throw new ArgumentOutOfRangeException(nameof(delay));
        Action? cancel = null;
        var lease = Own(() => cancel?.Invoke());
        cancel = Runtime.Context.ScheduleOwned(delay.TotalSeconds, _ =>
        {
            cancel = null;
            lease.Dispose();
            Invoke("延时回调", callback);
        });
        return lease;
    }

    public void TurnTo(IScriptActor actor, Position target, TimeSpan duration, Action? onFinish = null) =>
        StartMotion(actor, target, duration, true, onFinish);

    public void TurnTo(IScriptActor actor, double facing, TimeSpan duration, Action? onFinish = null)
    {
        if (!double.IsFinite(facing)) throw new ArgumentOutOfRangeException(nameof(facing));
        StartMotion(actor, actor.Position, duration, true, onFinish, facing);
    }

    public void MoveTo(IScriptActor actor, Position destination, TimeSpan duration, Action? onFinish = null) =>
        StartMotion(actor, destination, duration, false, onFinish);

    private void StartMotion(IScriptActor actor, Position target, TimeSpan duration, bool turnOnly, Action? onFinish,
        double? targetFacing = null)
    {
        EnsureActive();
        Checks.Validate(new Circle(target, 0));
        if (duration <= TimeSpan.Zero || duration.TotalDays > 7) throw new ArgumentOutOfRangeException(nameof(duration));
        var entity = Runtime.RequireLocal(actor);
        Runtime.Context.Motion.Interpolate(entity.Require(), target, turnOnly, duration.TotalSeconds,
            () => Active && entity.Exists, () =>
            {
                if (onFinish == null) return;
                Invoke("运动完成", onFinish);
                Runtime.Dispatch();
            }, targetFacing);
    }

    public IDisposable On<T>(Func<T,bool> filter, Action<T> handler) where T : IEncounterEvent =>
        Runtime.Subscribe(this, false, filter, handler);
    public IDisposable Once<T>(Func<T,bool> filter, Action<T> handler) where T : IEncounterEvent =>
        Runtime.Subscribe(this, true, filter, handler);
    public void Publish<T>(T value) where T : IScriptEvent { EnsureActive(); Runtime.Enqueue(value); }

    public IEvents Events => this;
    public Random Random => Runtime.Context.Random;
    public IEntityFactory Entities => this;
    public IScene Scene => this;
    public IParty Party { get { EnsureActive(); return Runtime; } }
    public IChecks Check { get { EnsureActive(); return Runtime.Checks; } }
    public ICombat Combat => this;
}
