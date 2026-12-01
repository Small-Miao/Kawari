using System.Text.Json;

namespace Kawari.Encounters.Scripting;

internal sealed partial class ScriptScope
{
    public StatusApplicationId ApplyStatus(IPlayer target, StatusKey status, IActor source, TimeSpan duration, ushort stacks = 0)
    {
        EnsureActive();
        var receiver = (PlayerHandle)Runtime.RequireLocal(target);
        var caster = Runtime.RequireLocal(source);
        var native = Runtime.Resources.Statuses[status];
        if (native == 0) throw new InvalidDataException($"无效状态 {status.Key}");
        ScriptRuntime.ValidateDuration(duration);
        var targetRef = receiver.Require();
        var sourceRef = caster.Require();
        var id = TrackStatusApplication(receiver, status, source);
        Runtime.Context.D.Emit("apply_script_status", targetRef, native, stacks, duration.TotalSeconds, sourceRef, id.Serial);
        return id;
    }

    private StatusApplicationId TrackStatusApplication(PlayerHandle target, StatusKey status, IActor source)
    {
        var serial = Runtime.NewId();
        var id = new StatusApplicationId(serial.Instance, serial.Round, serial.Serial);
        var pending = new ScriptRuntime.Application(id, status, target.Id, source.Id, this)
        {
            Recipient = target
        };
        Runtime.Applications.Add(id.Serial, pending);
        pending.Lease = Own(() =>
        {
            pending.StopPeriodic();
            while (pending.Modifiers.Count != 0) pending.Modifiers[^1].Dispose();
            if (Runtime.Applications.Remove(id.Serial))
                Runtime.Context.D.Emit("remove_script_status", id.Serial);
        });
        if (Runtime.Resources.StatusBehaviors.TryGetValue(status, out var behavior))
        {
            var context = new StatusContext(this, id, status, target, source);
            pending.BehaviorContext = context;
            if (behavior.Periodic is {} periodic)
                OnStatusTick(id, TimeSpan.FromSeconds(periodic.Seconds), tick => periodic.Handler(context, tick));
        }
        return id;
    }

    public bool RefreshStatus(StatusApplicationId application, TimeSpan duration, ushort? stacks = null)
    {
        EnsureActive();
        ScriptRuntime.ValidateDuration(duration);
        if (!Matches(application)) return false;
        Runtime.Context.D.Emit("refresh_script_status", application.Serial, duration.TotalSeconds, stacks);
        return true;
    }
    public bool RemoveStatus(StatusApplicationId application)
    {
        EnsureActive();
        if (!Matches(application)) return false;
        Runtime.Applications[application.Serial].Removing = true;
        Runtime.Applications[application.Serial].StopPeriodic();
        Runtime.Context.D.Emit("remove_script_status", application.Serial);
        return true;
    }
    private bool Matches(StatusApplicationId id) => Runtime.Applications.TryGetValue(id.Serial, out var entry)
        && entry.Id == id && entry.Owner == this && !entry.Removing;

    public IDisposable OnStatusTick(StatusApplicationId application, TimeSpan interval, Action<StatusTick> handler)
    {
        EnsureActive();
        ArgumentNullException.ThrowIfNull(handler);
        ScriptRuntime.ValidateDuration(interval);
        if (!Matches(application))
            throw new ArgumentException("周期判定需要本作用域施加的有效状态", nameof(application));
        var entry = Runtime.Applications[application.Serial];
        var target = entry.Recipient!;
        IDisposable? timer = null;
        ResourceLease? subscription = null;
        var count = 0;
        void Schedule() => timer = After(interval, () =>
        {
            if (!target.IsAlive)
            {
                subscription!.Dispose();
                return;
            }
            handler(new StatusTick(entry.Id, entry.Status, target, entry.Source, ++count, entry.Stack));
            if (subscription!.Active) Schedule();
        });
        subscription = Own(() =>
        {
            entry.StartPeriodic -= Schedule;
            entry.Periodic.Remove(subscription!);
            timer?.Dispose();
        });
        entry.Periodic.Add(subscription);
        if (entry.Seen) Schedule();
        else entry.StartPeriodic += Schedule;
        return subscription;
    }
}

internal sealed partial class ScriptRuntime
{
    internal sealed record Application(StatusApplicationId Id, StatusKey Status, EntityId Target, EntityId Source, ScriptScope Owner)
    {
        public ResourceLease? Lease;
        public bool Seen;
        public bool Removing;
        public int Stack;
        public uint Revision;
        public PlayerHandle? Recipient;
        public StatusContext? BehaviorContext;
        public Action? StartPeriodic;
        public List<ResourceLease> Periodic { get; } = [];
        public List<ResourceLease> Modifiers { get; } = [];
        public void StopPeriodic()
        {
            while (Periodic.Count != 0) Periodic[^1].Dispose();
        }
    }
    internal Dictionary<ulong, Application> Applications { get; } = [];
    private readonly Dictionary<(uint Actor, ushort Status, uint Source), Application> observed = [];
    private readonly Dictionary<uint, EntityId> otherActors = [];
    private ulong? previousEvent;
    internal static void ValidateDuration(TimeSpan duration)
    {
        if (duration <= TimeSpan.Zero || duration.TotalDays > 7) throw new ArgumentOutOfRangeException(nameof(duration));
    }

    internal void Input(JsonElement e)
    {
        if (e.TryGetProperty("eventSeq", out var sequence))
        {
            var current = sequence.GetUInt64();
            if (previousEvent is {} previous)
            {
                if (current <= previous) return;
                if (current != previous + 1) throw new InvalidDataException($"世界服事件缺失 {previous + 1}..{current - 1}");
            }
            previousEvent = current;
        }
        switch (e.GetProperty("kind").GetString())
        {
            case "player_died": Enqueue(new PlayerDied(Player(e.GetProperty("actor").GetUInt32()).Id)); break;
            case "player_revived": Enqueue(new PlayerRevived(Player(e.GetProperty("actor").GetUInt32()).Id)); break;
            case "player_left":
                var leaving = e.GetProperty("actor").GetUInt32();
                var left = Player(leaving);
                players.Remove(leaving);
                left.Left = true;
                Enqueue(new PlayerLeft(left.Id));
                break;
            case "death":
                if (FindSpawn(e.GetProperty("actor").GetUInt32()) is {} npc) Enqueue(new NpcDied(npc.Id));
                break;
            case "script_entity_gone":
                if (Spawned.TryGetValue(e.GetProperty("key").GetString()!, out var gone)) gone.Lost();
                break;
            case "gimmick":
                if (e.TryGetProperty("object", out var objectId) && FindSpawn(objectId.GetUInt32()) is ObjectHandle obj)
                    Enqueue(new ObjectInteracted(obj.Id, Player(e.GetProperty("actor").GetUInt32()).Id));
                break;
            case "status": ReadStatus(e); break;
            case "script_cast":
                if (CastResults.Remove(e.GetProperty("application").GetUInt64(), out var finish))
                    finish(e.GetProperty("completed").GetBoolean());
                break;
            case "script_status_rejected":
                if (Applications.Remove(e.GetProperty("application").GetUInt64(), out var rejected))
                {
                    rejected.Lease?.Dispose();
                    Enqueue(new StatusRejected(rejected.Id, rejected.Status, rejected.Target, rejected.Source));
                }
                break;
        }
    }

    private SpawnedEntity? FindSpawn(uint actor) => actor == 0 ? null : Spawned.Values.FirstOrDefault(s =>
        s.LastWireId == actor || Context.D.Resolve(s.Wire) == actor);
    private EntityId Identity(uint actor)
    {
        if (FindSpawn(actor) is {} spawn) return spawn.Id;
        if (players.TryGetValue(actor, out var player)) return player.Id;
        if (Context.D.Snapshot(actor) is { player: true }) return Player(actor).Id;
        if (!otherActors.TryGetValue(actor, out var id)) otherActors.Add(actor, id = NewId());
        return id;
    }
    private void ReadStatus(JsonElement e)
    {
        var gained = e.GetProperty("gained").GetBoolean();
        Application? entry;
        if (e.TryGetProperty("application", out var token) && token.ValueKind == JsonValueKind.Number)
        {
            var id = token.GetUInt64();
            if (!Applications.TryGetValue(id, out entry)) return;
            if (e.TryGetProperty("revision", out var revision) && revision.ValueKind == JsonValueKind.Number)
            {
                var current = revision.GetUInt32();
                if (current < entry.Revision || gained && current == entry.Revision) return;
                entry.Revision = current;
            }
            else if (gained) entry.Revision++;
            if (!gained) Applications.Remove(id);
        }
        else
        {
            var key = (e.GetProperty("actor").GetUInt32(), e.GetProperty("id").GetUInt16(), e.GetProperty("source").GetUInt32());
            if (!Resources.StatusNames.TryGetValue(key.Item2, out var status)) return;
            if (!observed.TryGetValue(key, out entry))
            {
                var identity = NewId();
                entry = new(new(identity.Instance, identity.Round, identity.Serial), status, Identity(key.Item1), Identity(key.Item3), Round);
                if (gained) observed.Add(key, entry);
            }
            if (!gained) observed.Remove(key);
            else entry.Revision++;
        }
        if (gained)
        {
            int stack = e.GetProperty("param").GetUInt16();
            if (!entry.Seen)
            {
                entry.Seen = true;
                entry.Stack = stack;
                Enqueue(new StatusGained(entry.Id, entry.Status, entry.Target, entry.Source, entry.Revision));
                var start = entry.StartPeriodic;
                entry.StartPeriodic = null;
                start?.Invoke();
                if (!entry.Removing && entry.BehaviorContext is {} context &&
                    Resources.StatusBehaviors[entry.Status].OnGained is {} onGained)
                    entry.Owner.Invoke("状态获得", () => onGained(context));
            }
            else
            {
                Enqueue(new StatusRefreshed(entry.Id, TimeSpan.FromSeconds(e.GetProperty("duration").GetDouble()), entry.Revision));
                if (entry.Stack != stack) Enqueue(new StatusStacksChanged(entry.Id, entry.Stack, stack, entry.Revision));
            }
            entry.Stack = stack;
            return;
        }
        entry.Lease?.Dispose();
        var position = e.GetProperty("pos");
        var reason = Enum.TryParse<RemoveReason>(e.GetProperty("reason").GetString(), true, out var parsed)
            ? parsed : RemoveReason.Unknown;
        var removed = new StatusRemoved(entry.Id, entry.Status, entry.Target, entry.Source,
            new Position(position[0].GetDouble(), position[1].GetDouble(), position[2].GetDouble()), reason, entry.Revision);
        Enqueue(removed);
        if (reason == RemoveReason.Expired && entry.Seen && entry.BehaviorContext is {} expiredContext &&
            Resources.StatusBehaviors[entry.Status].OnExpired is {} onExpired)
            entry.Owner.Invoke("状态到期", () => onExpired(expiredContext, removed));
    }
}
