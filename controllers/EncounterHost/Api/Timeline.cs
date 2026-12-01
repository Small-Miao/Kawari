// 副本定义、阶段和节点，所有回调在实例时钟上串行执行。
using System.Text.Json;
using Kawari.Encounters.Scripting;
namespace Kawari.Encounters;

public interface ITimeLineDefinition { string DefinitionId { get; } TimeLineDef Build(); }
public sealed record TimelineEvent(double At, int Order, Action<EncounterContext> Run);
public sealed class TimeLineNode
{
    // 节点等待结束后启动轨道。轨道中的事件可以跨越后续节点。
    public static TimeLineNode After(string name, double delay, params TimelineEvent[][] tracks)
    {
        var cues = tracks.SelectMany(track => track).OrderBy(cue => cue.At).ThenBy(cue => cue.Order).ToArray();
        if (cues.Any(cue => !double.IsFinite(cue.At) || cue.At < 0 || cue.At > 604800))
            throw new InvalidDataException($"节点 {name} 含无效的事件时间");
        return new TimeLineNode
        {
            NodeName = name,
            Duration = delay,
            Events = cues.Length == 0 ? [] : [new TimelineEvent(delay, 0, context => context.StartTrack(cues))]
        };
    }

    public required string NodeName { get; init; }
    public double Duration { get; init; }
    public TimelineEvent[] Events { get; init; } = [];
    public Action<EncounterContext>? OnEnter { get; init; }
    public Action<EncounterContext>? OnUpdate { get; init; }
    public Action<EncounterContext>? OnExit { get; init; }
    public Func<EncounterContext,bool>? WaitUntil { get; init; }
    public double? Timeout { get; init; }
    public Action<EncounterContext>? OnTimeout { get; init; }
}
public sealed record TimeLinePhase(string PhaseName, TimeLineNode[] TimeLineNodes);
public sealed class TimeLineDef
{
    public IEncounterScript? Script { get; init; }
    public ScriptResources? Resources { get; init; }
    public required string TimeLineName { get; init; }
    public TimeLinePhase[] TimeLinePhaseList { get; set; } = [];
    public Action<EncounterContext>? OnTimeLineInit { get; set; }
    public Action<EncounterContext>? OnBattleStart { get; set; }
    public Action<EncounterContext>? OnTick { get; set; }
    public Action<EncounterContext>? OnStop { get; set; }
    public bool PreserveStateOnReset { get; init; }
    public Action<EncounterContext>? OnReset { get; set; }
    public Action<EncounterContext,JsonElement>? OnEvent { get; set; }
    public ActorCatalog? Actors { get; init; }
    public ActionDefinition[] Actions { get; init; } = [];
    public double ArenaRadius { get; init; } = 21;
    public double? ArenaSquare { get; init; }
    public double ArenaRotation { get; init; }
    public uint EnrageCast { get; init; }
    public double EnrageDelay { get; init; }
    public Action<EncounterContext>? InitialScene { get; init; }
    public Action<EncounterContext>? InitialObjects { get; init; }
    public uint[] DebugShortcuts { get; init; } = [];
}

public sealed class TimelineRunner
{
    private readonly (string Phase, TimeLineNode Node, TimelineEvent[] Events)[] nodes;
    private int index, cursor;
    private double start;
    private bool entered;
    public bool Running { get; private set; }
    public string Phase => index<nodes.Length?nodes[index].Phase:"";
    public string Node => index<nodes.Length?nodes[index].Node.NodeName:"已结束";
    public TimelineRunner(TimeLineDef definition)
    {
        nodes=definition.TimeLinePhaseList.SelectMany(p=>p.TimeLineNodes.Select(n=>(p.PhaseName,n,n.Events.OrderBy(e=>e.At).ThenBy(e=>e.Order).ToArray()))).ToArray();
        foreach(var (_,n,events) in nodes)
        {
            if(!double.IsFinite(n.Duration)||n.Duration<0) throw new InvalidDataException($"节点 {n.NodeName} 时长无效");
            if(n.WaitUntil is not null && (n.Timeout is null||!double.IsFinite(n.Timeout.Value)||n.Timeout<=0)) throw new InvalidDataException($"条件节点 {n.NodeName} 必须指定有限超时");
            if(events.Any(e=>!double.IsFinite(e.At)||e.At<0||e.At>n.Duration+1e-8)) throw new InvalidDataException($"节点 {n.NodeName} 存在越界事件");
        }
    }
    public void Start() { Running=true; index=cursor=0; start=0; entered=false; }
    public void Cancel() => Running=false;
    internal double? NextDeadline(double now)
    {
        if (!Running || index >= nodes.Length) return null;
        var (_, node, events) = nodes[index];
        if (cursor < events.Length) return start + events[cursor].At;
        var end = start + node.Duration;
        return node.WaitUntil != null && now + 1e-8 >= end ? end + node.Timeout : end;
    }
    public void Update(EncounterContext context)
    {
        while(Running && index<nodes.Length)
        {
            var (_,n,events)=nodes[index];
            if(!entered) { entered=true; context.EventTime=start; n.OnEnter?.Invoke(context); }
            while(Running&&cursor<events.Length&&start+events[cursor].At<=context.Time+1e-8)
            { var e=events[cursor++]; context.EventTime=start+e.At; e.Run(context); }
            context.EventTime=context.Time;
            if(!Running) break;
            n.OnUpdate?.Invoke(context);
            if(context.Time+1e-8<start+n.Duration) break;
            if(n.WaitUntil is not null&&!n.WaitUntil(context))
            {
                if(context.Time-start<n.Duration+n.Timeout) break;
                n.OnTimeout?.Invoke(context); context.Stop($"节点超时：{n.NodeName}"); break;
            }
            n.OnExit?.Invoke(context); start=n.WaitUntil is null?start+n.Duration:context.Time;
            index++; cursor=0; entered=false;
        }
        if(index>=nodes.Length) Running=false;
        context.EventTime=context.Time;
    }
}

public sealed class EncounterContext
{
    private readonly PriorityQueue<(long Epoch,Action<EncounterContext> Run),(double At,long Order)> schedule=new();
    private long epoch, order;
    private bool started;
    private double lastTimelineTime;
    private double lastMotionTime;
    private ScriptRuntime? script;
    private ScriptScope? battleScope;
    private static long nextInstance;
    internal ulong InstanceId { get; }
    internal ulong RoundId { get; }
    private ulong lastSerial;
    internal ulong NewSerial() => checked(++lastSerial);
    public NativeDirector D { get; } = new();
    public TimeLineDef Definition { get; }
    public TimelineRunner Timeline { get; }
    public ActorMotion Motion { get; }
    public SceneController Scene { get; }
    public ActorControl Actors { get; }
    public MechanicEngine Mechanics { get; }
    public Random Random { get; }
    public Dictionary<string,object> State { get; }=[];
    public Dictionary<string,Params> Geometry { get; }=[];
    public string Phase { get; set; }="waiting";
    public string Status { get; private set; }="等待开战";
    public double Time { get; private set; }
    public double Delta { get; private set; }
    public double EventTime { get; set; }
    public ActorRef? Boss => D.Find(Definition.Actors?.Boss);
    public double? EnrageAt { get; set; }
    public EncounterContext(TimeLineDef definition,int seed=1974)
        : this(definition, seed, (ulong)Interlocked.Increment(ref nextInstance), 1) { }
    private EncounterContext(TimeLineDef definition, int seed, ulong instance, ulong round)
    { InstanceId=instance; RoundId=round; Definition=definition; Timeline=new(definition); Motion=new(this); Scene=new(this); Actors=new(this); Mechanics=new(this); Random=new(seed); }
    public EncounterContext NextRound(TimeLineDef definition, int seed)
    {
        BeforeReplace();
        return new EncounterContext(definition, seed, InstanceId, checked(RoundId + 1)) { lastSerial = lastSerial };
    }
    public T Get<T>(string key,Func<T> create) where T:notnull
    { if(!State.TryGetValue(key,out var value)) State[key]=value=create(); return (T)value; }
    public T? Find<T>(string key) where T:class => State.GetValueOrDefault(key) as T;
    public void Initialize(InputFrame frame)
    {
        D.Read(frame);
        Time = EventTime = frame.time;
        Definition.OnTimeLineInit?.Invoke(this);
        if (Definition.Script is {} author)
        {
            script = new ScriptRuntime(this);
            author.OnSetup(script.Round);
            script.ReadPartyReady(frame.partyReady);
            script.Dispatch();
            var count = 0;
            RunDue(ref count);
        }
    }
    public void Reset(InputFrame frame)
    { Cancel(); started=false; lastMotionTime=lastTimelineTime=Time=Delta=EventTime=0; Phase="waiting"; Status="等待开战"; D.ClearLocal(); D.Read(frame); Definition.OnReset?.Invoke(this); }
    public void BeforeReplace()
    { Cancel(); Definition.OnReset?.Invoke(this); Cancel(); }
    public void Advance(InputFrame frame)
    {
        if (frame.battle && !started && frame.prepullDuration is double offset)
        {
            // 战斗从零计时；已在入场阶段注册的回调保留其绝对到期时间和注册顺序。
            var queued = schedule.UnorderedItems.ToArray();
            schedule.Clear();
            foreach (var (entry, due) in queued)
                schedule.Enqueue(entry, (Math.Max(0, due.At - offset), due.Order));
            Motion.Rebase(offset);
            Time = lastTimelineTime = lastMotionTime = 0;
        }
        if(!double.IsFinite(frame.time)||frame.time<0||frame.time+1e-8<Time) throw new InvalidDataException("实例时钟倒退或无效");
        if (!frame.eventOnly)
        {
            Delta = frame.time - lastTimelineTime;
            lastTimelineTime = frame.time;
        }
        Time=frame.time; EventTime=Time; D.Read(frame);
        script?.BeginFrame();
        foreach(var e in frame.events)
        {
            if (script is not null && script.Round.Active)
            {
                EventTime = e.TryGetProperty("time", out var at) ? Math.Clamp(at.GetDouble(), 0, Time) : Time;
                script.Input(e);
                script.Dispatch();
                EventTime = Time;
            }
            Definition.OnEvent?.Invoke(this,e);
        }
        if (frame.eventOnly)
        {
            if (started && Phase is not ("complete" or "stopped")) UpdateMotion();
            return;
        }
        if (script is not null)
        {
            script.ReadPartyReady(frame.partyReady);
            script.Dispatch();
        }
        if(Phase is "complete" or "stopped") return;
        if(frame.battle&&!started)
        {
            started=true; Status="运行中"; Definition.OnBattleStart?.Invoke(this);
            if (script is not null)
            {
                Phase = "battle";
                battleScope = new ScriptScope(script, script.Round, "战斗");
                Definition.Script!.OnBattleStart(battleScope);
                script.Dispatch();
            }
            Timeline.Start();
        }
        if(Phase is "complete" or "stopped") return;
        var count=0;
        RunDue(ref count);
        if (frame.battle && Phase is not ("complete" or "stopped") &&
            battleScope is { Active: true } battle && script is not null)
        {
            Definition.Script!.Tick(battle, Delta);
            script.Dispatch();
        }
        Definition.OnTick?.Invoke(this);
        if(started) { Timeline.Update(this); RunDue(ref count); UpdateMotion(); }
        else { Motion.UpdateTimed(Time); lastMotionTime = Time; }
    }
    private void RunDue(ref int count)
    {
        while(schedule.TryPeek(out var pending,out var due)&&due.At<=Time+1e-8)
        {
            if(++count>10000) throw new InvalidOperationException("本帧延时回调超过上限");
            schedule.Dequeue(); if(pending.Epoch==epoch) { EventTime=due.At; pending.Run(this); script?.Dispatch(); }
        }
        EventTime=Time;
    }
    private void UpdateMotion()
    {
        Motion.Update(Time - lastMotionTime, Time);
        lastMotionTime = Time;
    }
    public void Schedule(double seconds,Action<EncounterContext> callback)
    { if(!double.IsFinite(seconds)||seconds<0||seconds>604800) throw new ArgumentOutOfRangeException(nameof(seconds)); schedule.Enqueue((epoch,callback),(EventTime+seconds,++order)); }
    internal Action ScheduleOwned(double seconds, Action<EncounterContext> callback)
    {
        var entry = (epoch, callback);
        Schedule(seconds, callback);
        return () => schedule.Remove(entry, out _, out _);
    }
    internal void StartTrack(TimelineEvent[] cues)
    {
        var start = EventTime;
        var generation = epoch;
        try
        {
            foreach (var cue in cues)
            {
                if (epoch != generation) break;
                EventTime = start;
                if (start + cue.At > Time + 1e-8)
                    Schedule(cue.At, cue.Run);
                else
                {
                    EventTime = start + cue.At;
                    cue.Run(this);
                }
            }
        }
        finally { EventTime = start; }
    }
    public void Cancel() { epoch++; schedule.Clear(); Timeline.Cancel(); Motion.Clear(); script?.Round.Dispose(); battleScope = null; }
    public void Complete() { Phase="complete"; Status="已通关"; Cancel(); D.CancelPending(); D.Complete(); }
    public void Stop(string reason) { Phase="stopped"; Status=reason; Cancel(); Definition.OnStop?.Invoke(this); D.Stop(reason); }
    public object Report()
    {
        double? nextAt = schedule.TryPeek(out _, out var due) ? due.At : null;
        if (Timeline.NextDeadline(Time) is double cue) nextAt = Math.Min(nextAt ?? cue, cue);
        if (Motion.NextSample(Time) is double sample) nextAt = Math.Min(nextAt ?? sample, sample);
        return Definition.Script is null
            ? new { name=Definition.TimeLineName,phase=Timeline.Phase,node=Timeline.Node,status=Status,time=Time,debugShortcuts=Definition.DebugShortcuts,nextAt }
            : new { name=Definition.TimeLineName,phase=Phase,node=Timeline.Node,status=Status,time=Time,debugShortcuts=Definition.DebugShortcuts,nativeScript=true,fastCastEvents=true,round=RoundId,nextAt };
    }
}
