namespace Kawari.Encounters.Scripting;

internal sealed partial class ScriptScope
{
    private string WireKey(string? name = null)
    {
        EnsureActive();
        if (name is not null)
        {
            ArgumentException.ThrowIfNullOrWhiteSpace(name);
            if (Runtime.Named.ContainsKey(name)) throw new InvalidOperationException($"副本对象名称重复 {name}");
        }
        var id = Runtime.NewId();
        return $"script.{id.Round}.{id.Serial}";
    }

    private T Spawn<T>(T actor, ActorTemplate template, SpawnAt at, bool boss = false) where T : ScriptActor
    {
        Checks.Validate(new Circle(at.Position, 0));
        if (!double.IsFinite(at.Facing) || template.Base == 0 || template.Hp == 0)
            throw new ArgumentException("演员模板或朝向无效");
        var spec = new Params
        {
            ["base"] = template.Base, ["name"] = template.Name, ["hp"] = template.Hp, ["level"] = template.Level,
            ["pos"] = at.Position, ["rotation"] = at.Facing, ["visible"] = at.Visible ?? template.Visible,
            ["targetable"] = at.Targetable ?? template.Targetable, ["boss"] = boss
        };
        if (template.Model is {} model) spec["model"] = model;
        Runtime.Context.D.Spawn(actor.Wire.Key!, spec);
        actor.Bind();
        Runtime.Context.D.Ai(actor.Wire, template.Ai);
        return actor;
    }

    public IBoss SpawnBoss(string key, BossTemplate template, SpawnAt at)
    {
        var spec = Runtime.Resources.Bosses[template];
        return Spawn(new BossHandle(this, WireKey(key), key, at.Visible ?? spec.Visible, at.Targetable ?? spec.Targetable), spec, at, true);
    }
    public INpc SpawnNpc(string key, NpcTemplate template, SpawnAt at)
    {
        var spec = Runtime.Resources.Npcs[template];
        return Spawn(new NpcHandle(this, WireKey(key), key, at.Visible ?? spec.Visible, at.Targetable ?? spec.Targetable), spec, at);
    }
    public IHelper SpawnHelper(HelperTemplate template, SpawnAt at, IActor? owner = null)
    {
        var parent = owner is null ? (ActorRef?)null : Runtime.RequireLocal(owner).Require();
        var spec = Runtime.Resources.Helpers[template];
        var actor = Spawn(new HelperHandle(this, WireKey(), at.Visible ?? spec.Visible, at.Targetable ?? spec.Targetable), spec, at);
        if (parent.HasValue) Runtime.Context.D.Owner(actor.Wire, parent);
        return actor;
    }
    public IEventObject SpawnEventObject(string key, ObjectTemplate template, Position at)
    {
        Checks.Validate(new Circle(at, 0));
        var spec = Runtime.Resources.Objects[template];
        var wire = WireKey(key);
        Runtime.Context.D.SpawnEObj(wire, new Params
        {
            ["base"] = spec.Base, ["layout"] = spec.Layout, ["state"] = spec.State, ["pos"] = at, ["rotation"] = 0,
            ["flags"] = spec.Flags, ["args1"] = spec.Args1, ["args2"] = spec.Args2
        });
        var result = new ObjectHandle(this, wire, key, at);
        result.Bind();
        return result;
    }
    public IBoss RequireBoss(string key)
    {
        EnsureActive();
        return Runtime.Named.GetValueOrDefault(key) is BossHandle { Exists: true } boss
            ? boss : throw new KeyNotFoundException($"找不到副本首领 {key}");
    }

    public void MapEffect(MapEffectKey effect)
    {
        var cue = Runtime.Resources.MapEffects[effect];
        MapEffect(cue.Index, cue.State, cue.Timeline, cue.Mode);
    }
    public void InitializeMap(IReadOnlyList<ushort> states, ushort flags)
    {
        EnsureActive();
        if (states.Count is not (64 or 128)) throw new ArgumentException("场地初始状态需要 64 或 128 个值", nameof(states));
        Runtime.Context.D.SetupMapEffects(states.ToArray(), flags);
    }
    public void Weather(byte weather, TimeSpan fade)
    {
        EnsureActive();
        if (fade < TimeSpan.Zero || fade.TotalDays > 7) throw new ArgumentOutOfRangeException(nameof(fade));
        Runtime.Context.D.Weather(weather, fade.TotalSeconds);
    }
    public void Music(uint bgm) { EnsureActive(); Runtime.Context.D.SetBgm(bgm); }
    public void Cutscene(uint cutscene) { EnsureActive(); Runtime.Context.D.Emit("play_cutscene", cutscene); }
    public void Icon(IActor actor, uint icon) { EnsureActive(); Runtime.Context.D.Icon(Runtime.RequireLocal(actor).Require(), icon); }
    public IDisposable Tether(IActor from, IActor to, uint channel, byte slot = 0)
    {
        EnsureActive();
        var source = Runtime.RequireLocal(from);
        var destination = Runtime.RequireLocal(to);
        var sourceWire = source.Require();
        var destinationWire = destination.Require();
        var key = (source.Id, slot);
        if (Runtime.Tethers.TryGetValue(key, out var previous)) previous.Dispose();
        Runtime.Context.D.Tether(sourceWire, destinationWire, channel, slot);
        var lease = Own(() =>
        {
            Runtime.Tethers.Remove(key);
            if (source.Exists) Runtime.Context.D.Untether(source.Wire, channel, slot);
        });
        Runtime.Tethers.Add(key, lease);
        return lease;
    }
    public void PlayTogether(params (IScriptActor Actor, ushort Timeline)[] entries)
    {
        EnsureActive();
        if (entries.Length is < 1 or > 10 || entries.Any(e => e.Timeline == 0))
            throw new ArgumentException("同步演出需要 1 至 10 个有效动画", nameof(entries));
        var cues = entries.Select(e => new object[] { Runtime.RequireLocal(e.Actor).Require(), e.Timeline }).ToArray();
        Runtime.Context.D.Emit("play_actor_timelines", (object)cues);
    }
    public void MapEffect(byte index, ushort state, ushort timeline, MapEffectMode mode)
    {
        EnsureActive();
        switch (mode)
        {
            case MapEffectMode.Persistent: Runtime.Context.D.MapEffect(index, state, timeline); break;
            case MapEffectMode.OneShot: Runtime.Context.D.Emit("map_effect_once", index, timeline, state); break;
            default: throw new ArgumentOutOfRangeException(nameof(mode));
        }
    }

    public IOmen SpawnOmen(Area area, OmenStyle style, TimeSpan duration)
    {
        EnsureActive();
        Checks.Validate(area);
        if (duration <= TimeSpan.Zero || duration.TotalDays > 7) throw new ArgumentOutOfRangeException(nameof(duration));
        var template = Runtime.Resources.Omens[style];
        var (compatible, facing) = (area, template.Footprint) switch
        {
            (Circle a, Circle b) => (a.Radius == b.Radius, 0d),
            (Donut a, Donut b) => (a.InnerRadius == b.InnerRadius && a.OuterRadius == b.OuterRadius, 0d),
            (Cone a, Cone b) => (a.Radius == b.Radius && a.HalfAngle == b.HalfAngle, a.Facing),
            (Rectangle a, Rectangle b) => (a.Width == b.Width && a.Length == b.Length, a.Facing),
            _ => (false, 0d)
        };
        if (!compatible) throw new InvalidOperationException($"预兆 {style.Key} 的资源范围与判定不符");
        var omen = new ScriptScope(Runtime, this, style.Key);
        var remaining = Runtime.Context.EventTime + duration.TotalSeconds - Runtime.Context.Time;
        if (remaining <= 0)
        {
            omen.Dispose();
            return new Omen(omen);
        }
        var pos = Checks.Origin(area);
        var actor = (HelperHandle)omen.SpawnHelper(template.Caster, new SpawnAt(pos, facing));
        Runtime.Context.D.BeginCast(actor.Wire, Runtime.Resources.Actions[template.Action], remaining, actor.Wire, castPos: pos);
        omen.Own(() => Runtime.Context.D.Emit("interrupt_cast", new Params { ["target"] = actor.Wire }));
        omen.After(duration, omen.Dispose);
        return new Omen(omen);
    }
    private sealed class Omen(ScriptScope scope) : IOmen { public void Hide() => scope.Dispose(); }

    public ICast Cast(IScriptActor caster, ActionKey action, TimeSpan duration, Action onFinish, IActor? target = null)
    {
        EnsureActive();
        ArgumentNullException.ThrowIfNull(onFinish);
        var actor = (ScriptActor)Runtime.RequireLocal(caster);
        ResourceLease? lease = null;
        var cast = actor.Cast(action, target ?? caster, duration, completed =>
        {
            if (lease is not { Active: true }) return;
            lease.Dispose();
            if (completed && actor.IsAlive) Invoke("读条完成", onFinish);
        });
        lease = Own(() => cast.Cancel());
        return cast;
    }

    public void DamageInside(IActor source, Area area, uint amount) =>
        Damage(source, Check.Inside(area, Party.Living()), amount);

    public void Damage(IActor source, IReadOnlyList<IPlayer> targets, uint amount) =>
        DamageTargets(source, null, targets, amount);
    public void Damage(IActor source, ActionKey action, IReadOnlyList<IPlayer> targets, uint amount) =>
        DamageTargets(source, Runtime.Resources.Actions[action], targets, amount);
    private void DamageTargets(IActor source, uint? action, IReadOnlyList<IPlayer> targets, uint amount)
    {
        EnsureActive();
        var actor = Runtime.RequireLocal(source);
        var wire = actor.Require();
        var victims = targets.Select(Runtime.RequireLocal).Where(t => t.Exists && Runtime.Context.D.Alive(t.Wire))
            .Select(t => t.Wire).Distinct().ToArray();
        if (victims.Length == 0) return;
        Runtime.Context.D.Emit("damage_targets", new Params
        {
            ["source"] = wire, ["action"] = action, ["targets"] = victims,
            ["damage"] = amount, ["pos"] = actor.Position
        });
    }
}
