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
        if (!template.ShowInEnemyList) spec["show_in_enemy_list"] = false;
        if (template.AutoAttackDamage is {} autoAttackDamage) spec["auto_attack_damage"] = autoAttackDamage;
        if (template.AutoAttackRange is double autoAttackRange) spec["auto_attack_range"] = autoAttackRange;
        if (template.EngageRange is double engageRange) spec["engage_range"] = engageRange;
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

    public void SetEventObjectState(uint layoutId, byte state)
    {
        EnsureActive();
        ArgumentOutOfRangeException.ThrowIfZero(layoutId);
        Runtime.Context.D.Emit("set_event_object_state_by_layout", layoutId, state);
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
            (CenteredRectangle a, CenteredRectangle b) => (a.Width == b.Width && a.Length == b.Length, a.Facing),
            (Cross a, Cross b) => (a.Width == b.Width && a.ArmLength == b.ArmLength, a.Facing),
            (DonutSector a, DonutSector b) => (a.InnerRadius == b.InnerRadius && a.OuterRadius == b.OuterRadius
                && a.HalfAngle == b.HalfAngle, a.Facing),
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

    public ICast Cast(IScriptActor caster, ActionKey action, TimeSpan duration, Action onFinish,
        IActor? target = null, Position? castPosition = null, byte omenDelay = 0)
    {
        EnsureActive();
        ArgumentNullException.ThrowIfNull(onFinish);
        var actor = (ScriptActor)Runtime.RequireLocal(caster);
        if (castPosition != null) Checks.Validate(new Circle(castPosition, 0));
        return OwnCast(actor, result => actor.Cast(action, target, duration, result,
            castPosition: castPosition, omenDelay: omenDelay), onFinish);
    }

    private ICast OwnCast(ScriptActor actor, Func<Action<bool>, ICast> start, Action? onFinish = null)
    {
        ResourceLease? lease = null;
        var cast = start(completed =>
        {
            if (lease is not { Active: true }) return;
            lease.Dispose();
            if (completed && onFinish is not null && actor.IsAlive) Invoke("读条完成", onFinish);
        });
        lease = Own(() => cast.Cancel());
        return cast;
    }

    public ICast CastCircle(IScriptActor caster, ActionKey action, Circle area, TimeSpan duration, uint amount,
        byte omenDelay = 0, bool physical = false, CastResultOptions? result = null) =>
        StartCircleCast(caster, action, area, duration, amount, omenDelay, physical, result);

    public ICast CastAnimation(IScriptActor caster, ActionKey action, TimeSpan duration,
        TimeSpan resultDelay, float animationLock) =>
        StartCircleCast(caster, action, new Circle(caster.Position, 0), duration, 0, 0, false,
            new CastResultOptions(resultDelay, animationLock, ContinueAction: true), animationOnly: true);

    private ICast StartCircleCast(IScriptActor caster, ActionKey action, Circle area, TimeSpan duration, uint amount,
        byte omenDelay, bool physical, CastResultOptions? result, bool animationOnly = false)
    {
        EnsureActive();
        Checks.Validate(area);
        ScriptRuntime.ValidateDuration(duration);
        Params? presentation = null;
        if (result is not null)
        {
            if (result.Delay < TimeSpan.Zero || duration.TotalSeconds + result.Delay.TotalSeconds > 604800 ||
                !float.IsFinite(result.AnimationLock) || result.AnimationLock < 0)
                throw new ArgumentOutOfRangeException(nameof(result));
            if (result.HpConfirmationDelays is { } confirmationDelays &&
                (confirmationDelays.Count is < 1 or > 8 ||
                    confirmationDelays.Any(delay => delay < TimeSpan.Zero || delay.TotalDays > 7)))
                throw new ArgumentOutOfRangeException(nameof(result));
            presentation = new Params
            {
                ["delay"] = result.Delay.TotalSeconds,
                ["animation_lock"] = result.AnimationLock,
                ["continue_action"] = result.ContinueAction,
                ["animation_only"] = animationOnly,
                ["hp_confirmation_delays"] = result.HpConfirmationDelays?.Select(delay => delay.TotalSeconds).ToArray()
            };
        }
        var actor = (ScriptActor)Runtime.RequireLocal(caster);
        return OwnCast(actor, completed => actor.Cast(action, caster, duration, completed, area, amount,
            omenDelay: omenDelay, physical: physical, presentation: presentation));
    }

    public void DamageInside(IActor source, Area area, uint amount) =>
        Damage(source, Check.Inside(area, Party.Living()), amount);

    // 使用 World 的即时范围伤害规则，在同一批命中内处理减伤、分摊与重复易伤。
    public void Hit(IActor source, ActionKey action, IReadOnlyList<IPlayer> targets, uint amount,
        bool physical = false, bool split = false, StatusKey? status = null, double duration = 0,
        bool punishRepeat = false, ushort statusParam = 0, IActor? animationTarget = null)
    {
        EnsureActive();
        if (!double.IsFinite(duration) || duration < 0 || duration > 604800)
            throw new ArgumentOutOfRangeException(nameof(duration));
        var actor = Runtime.RequireLocal(source);
        var victims = targets.Select(target => (PlayerHandle)Runtime.RequireLocal(target))
            .Where(target => target.IsAlive).Distinct().ToArray();
        var effect = status is {} key ? Runtime.Resources.Statuses[key] : (ushort)0;
        var hit = new Params
        {
            ["source"] = actor.Require(), ["pos"] = actor.Position,
            ["targets"] = victims.Select(target => target.Wire).ToArray(),
            ["rotation"] = Runtime.Context.D.Rotation(actor.Wire),
            ["action"] = Runtime.Resources.Actions[action], ["damage"] = amount,
            ["physical"] = physical, ["split"] = split, ["status"] = effect, ["status_duration"] = duration,
            ["punish_status"] = punishRepeat ? effect : 0, ["status_param"] = statusParam,
            ["target"] = animationTarget == null ? (ActorRef?)null : Runtime.RequireLocal(animationTarget).Require()
        };
        if (status is {} tracked && Runtime.Resources.StatusBehaviors.ContainsKey(tracked) && victims.Length != 0)
        {
            hit["status_applications"] = victims.Select(target => new object[]
            {
                target.Wire, TrackStatusApplication(target, tracked, source).Serial
            }).ToArray();
        }
        Runtime.Context.D.Raid(hit);
    }

    public void Knockback(IActor source, ActionKey action, IReadOnlyList<IPlayer> targets, ushort row, bool resistible = true)
    {
        EnsureActive();
        var director = Runtime.Context.D;
        var origin = Runtime.RequireLocal(source).Require();
        foreach (var victim in targets.Select(Runtime.RequireLocal).Distinct())
        {
            if (!victim.Exists || !director.Alive(victim.Wire)) continue;
            if (resistible && (director.Status(victim.Wire, 160) != null || director.Status(victim.Wire, 1209) != null)) continue;
            director.Emit("knockback", new Params { ["source"] = origin, ["target"] = victim.Wire,
                ["action"] = Runtime.Resources.Actions[action], ["knockback_id"] = row });
        }
    }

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
