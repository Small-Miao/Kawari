namespace Kawari.Encounters.Scripting;

internal sealed class Checks(ScriptRuntime runtime) : IChecks
{
    public bool HasStatus(IActor actor, StatusKey status)
    {
        var target = runtime.RequireLocal(actor);
        var id = runtime.Resources.Statuses[status];
        return target.Exists && runtime.Context.D.Status(target.Wire, id) is not null;
    }

    internal static Position Origin(Area area) => area switch
    {
        Circle c => c.Center, Donut d => d.Center, Cone c => c.Origin, Rectangle r => r.Origin,
        Cross c => c.Center, DonutSector s => s.Center, CenteredRectangle r => r.Center,
        _ => throw new ArgumentException("未知判定形状", nameof(area))
    };

    internal static void Validate(Area area)
    {
        var origin = Origin(area);
        static bool Length(double n) => double.IsFinite(n) && n >= 0;
        var valid = area switch
        {
            Circle c => Length(c.Radius),
            Donut d => Radii(d.InnerRadius, d.OuterRadius),
            Rectangle r => double.IsFinite(r.Facing) && Length(r.Width) && Length(r.Length),
            Cone c => Sector(c.Facing, c.HalfAngle) && Length(c.Radius),
            Cross c => double.IsFinite(c.Facing) && Length(c.ArmLength) && Length(c.Width),
            CenteredRectangle r => double.IsFinite(r.Facing) && Length(r.Width) && Length(r.Length),
            DonutSector s => Sector(s.Facing, s.HalfAngle) && Radii(s.InnerRadius, s.OuterRadius),
            _ => false
        };
        if (!valid || !double.IsFinite(origin.x) || !double.IsFinite(origin.y) || !double.IsFinite(origin.z))
            throw new ArgumentOutOfRangeException(nameof(area), "判定范围或坐标无效");

        static bool Radii(double inner, double outer) => Length(inner) && Length(outer) && inner <= outer;
        static bool Sector(double facing, double halfAngle) => double.IsFinite(facing) && halfAngle is >= 0 and <= Math.PI;
    }

    public bool Contains(Area area, Position point)
    {
        Validate(area);
        if (!double.IsFinite(point.x) || !double.IsFinite(point.y) || !double.IsFinite(point.z))
            throw new ArgumentOutOfRangeException(nameof(point), "坐标无效");
        return ContainsPoint(area, point);
    }

    private static bool ContainsPoint(Area area, Position p)
    {
        var origin = Origin(area);
        var distance = origin.DistanceSquared(p);
        var dx = p.x - origin.x;
        var dz = p.z - origin.z;
        switch (area)
        {
            case Circle c: return distance <= c.Radius * c.Radius;
            case Donut d: return distance >= d.InnerRadius * d.InnerRadius && distance <= d.OuterRadius * d.OuterRadius;
            case Cone c:
                return distance <= c.Radius * c.Radius && InAngle(c.Facing, c.HalfAngle);
            case DonutSector s:
                return distance >= s.InnerRadius * s.InnerRadius && distance <= s.OuterRadius * s.OuterRadius
                    && InAngle(s.Facing, s.HalfAngle);
            case Rectangle r:
                var (forward, side) = Local(r.Facing);
                return forward >= 0 && forward <= r.Length && Math.Abs(side) <= r.Width / 2;
            case CenteredRectangle r:
                var (along, across) = Local(r.Facing);
                return Math.Abs(along) <= r.Length / 2 && Math.Abs(across) <= r.Width / 2;
            case Cross c:
                var (a, b) = Local(c.Facing);
                return (Math.Abs(a) <= c.ArmLength && Math.Abs(b) <= c.Width / 2)
                    || (Math.Abs(b) <= c.ArmLength && Math.Abs(a) <= c.Width / 2);
            default: throw new ArgumentException("未知判定形状", nameof(area));
        }

        (double Forward, double Side) Local(double facing)
        {
            var (sin, cos) = Math.SinCos(facing);
            return (dx * sin + dz * cos, dx * cos - dz * sin);
        }

        bool InAngle(double facing, double halfAngle)
        {
            var angle = origin.AngleTo(p) - facing;
            return distance == 0 || Math.Abs(Math.Atan2(Math.Sin(angle), Math.Cos(angle))) <= halfAngle;
        }
    }

    private IPlayer[] Players(IReadOnlyList<IPlayer> candidates)
    {
        foreach (var player in candidates) runtime.RequireLocal(player);
        return candidates.Where(p => p.Exists && p.IsAlive).DistinctBy(p => p.Id).OrderBy(p => p.Id.Serial).ToArray();
    }

    public IReadOnlyList<IPlayer> Inside(Area area, IReadOnlyList<IPlayer> candidates)
    {
        Validate(area);
        return Players(candidates).Where(p => ContainsPoint(area, p.Position)).ToArray();
    }

    public TowerResult Tower(Area area, IReadOnlyList<IPlayer> candidates, int min, int? max = null)
    {
        if (min < 0 || max < min) throw new ArgumentOutOfRangeException(nameof(min));
        var occupants = Inside(area, candidates);
        return new(occupants, occupants.Count >= min && (max is null || occupants.Count <= max));
    }

    public StackResult Stack(IPlayer anchor, double radius, IReadOnlyList<IPlayer> candidates, int min)
    {
        runtime.RequireLocal(anchor);
        var result = Tower(new Circle(anchor.Position, radius), candidates, min);
        return new(result.Occupants, result.Passed);
    }

    public SpreadResult Spread(IReadOnlyList<IPlayer> marked, double minDistance)
    {
        if (!double.IsFinite(minDistance) || minDistance < 0) throw new ArgumentOutOfRangeException(nameof(minDistance));
        var players = Players(marked);
        var overlaps = players.Where(p => players.Any(other => p.Id != other.Id &&
            p.Position.DistanceSquared(other.Position) < minDistance * minDistance)).ToArray();
        return new(overlaps, overlaps.Length == 0);
    }
}
