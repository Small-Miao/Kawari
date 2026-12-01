namespace Kawari.Encounters.Scripting;

internal sealed partial class ScriptRuntime : IParty
{
    private readonly Dictionary<Type, List<Action<IEncounterEvent>>> listeners = [];
    private readonly Queue<IEncounterEvent> events = new();
    private readonly Dictionary<uint, PlayerHandle> players = [];
    private int dispatchCount;
    private bool partyReady;

    internal EncounterContext Context { get; }
    internal ScriptResources Resources => Context.Definition.Resources!;
    internal ScriptScope Round { get; }
    internal Checks Checks { get; }
    internal Dictionary<string, SpawnedEntity> Named { get; } = new(StringComparer.Ordinal);
    internal Dictionary<(EntityId, byte), ResourceLease> Tethers { get; } = [];
    internal Dictionary<ulong, Action<bool>> CastResults { get; } = [];
    internal Dictionary<string, SpawnedEntity> Spawned { get; } = new(StringComparer.Ordinal);
    internal EntityId NewId() => new(Context.InstanceId, Context.RoundId, Context.NewSerial());

    internal ScriptRuntime(EncounterContext context)
    {
        Context = context;
        Round = new(this);
        Checks = new(this);
    }

    internal ScriptEntity RequireLocal(IEntity entity)
    {
        if (entity is not ScriptEntity handle || handle.Runtime != this)
            throw new InvalidOperationException("对象属于其他副本或轮次");
        return handle;
    }

    internal PlayerHandle Player(uint wireId)
    {
        if (!players.TryGetValue(wireId, out var player))
            players.Add(wireId, player = new PlayerHandle(this, wireId));
        return player;
    }
    public IReadOnlyList<IPlayer> Living() => Context.D.Players().Select(p => Player(p.Id)).ToArray();
    public IPlayer? RandomLiving()
    {
        var living = Living();
        return living.Count == 0 ? null : living[Context.Random.Next(living.Count)];
    }

    internal IDisposable Subscribe<T>(ScriptScope scope, bool once, Func<T,bool> filter, Action<T> handler)
        where T : IEncounterEvent
    {
        ArgumentNullException.ThrowIfNull(filter);
        ArgumentNullException.ThrowIfNull(handler);
        if (!listeners.TryGetValue(typeof(T), out var group)) listeners.Add(typeof(T), group = []);
        ResourceLease? lease = null;
        void Receive(IEncounterEvent message)
        {
            if (!scope.Active || !lease!.Active) return;
            scope.Invoke(typeof(T).Name, () =>
            {
                if (!filter((T)message)) return;
                if (once) lease.Dispose();
                handler((T)message);
            });
        }
        lease = scope.Own(() => group.Remove(Receive));
        group.Add(Receive);
        return lease;
    }

    internal void Enqueue(IEncounterEvent value)
    {
        ArgumentNullException.ThrowIfNull(value);
        if (events.Count >= 4096) throw new InvalidOperationException("副本事件队列超过上限");
        events.Enqueue(value);
    }
    internal void BeginFrame()
    {
        dispatchCount = 0;
        foreach (var actor in Spawned.Values)
        {
            if (Context.D.Resolve(actor.Wire) is var id && id != 0) actor.LastWireId = id;
            if (actor is ScriptActor controlled && Context.D.Snapshot(actor.Wire) is {} snapshot)
                controlled.Read(snapshot);
        }
    }
    internal void ReadPartyReady(bool ready)
    {
        if (ready && !partyReady && Round.Active)
            Enqueue(new PartyCutscenesFinished());
        partyReady = ready;
    }
    internal void Dispatch()
    {
        while (Round.Active && events.TryDequeue(out var message))
        {
            if (++dispatchCount > 10000) throw new InvalidOperationException("单帧事件超过上限");
            if (listeners.TryGetValue(message.GetType(), out var group))
                foreach (var receive in group.ToArray()) receive(message);
        }
    }
}
