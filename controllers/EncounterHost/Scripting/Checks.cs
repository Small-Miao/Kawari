namespace Kawari.Encounters.Scripting;

internal sealed class Checks(ScriptRuntime runtime) : IChecks
{
    internal static Position Origin(Area area) => area switch
    {
        Circle c => c.Center, Donut d => d.Center, Cone c => c.Origin, Rectangle r => r.Origin,
        _ => throw new ArgumentException("未知判定形状", nameof(area))
    };

    internal static void Validate(Area area)
    {
        var origin = Origin(area);
        static bool Length(double n) => double.IsFinite(n) && n >= 0;
        var valid = area switch
        {
            Circle c => Length(c.Radius),
            Donut d => Length(d.InnerRadius) && Length(d.OuterRadius) && d.InnerRadius <= d.OuterRadius,
            Rectangle r => double.IsFinite(r.Facing) && Length(r.Width) && Length(r.Length),
            Cone c => double.IsFinite(c.Facing) && Length(c.Radius) && c.HalfAngle is >= 0 and <= Math.PI,
            _ => false
        };
        if (!valid || !double.IsFinite(origin.x) || !double.IsFinite(origin.y) || !double.IsFinite(origin.z))
            throw new ArgumentOutOfRangeException(nameof(area), "判定范围或坐标无效");
    }

    private static bool Contains(Area area, Position p)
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
                var angle = origin.AngleTo(p) - c.Facing;
                return distance <= c.Radius * c.Radius && (distance == 0 ||
                    Math.Abs(Math.Atan2(Math.Sin(angle), Math.Cos(angle))) <= c.HalfAngle);
            case Rectangle r:
                var (sin, cos) = Math.SinCos(r.Facing);
                var forward = dx * sin + dz * cos;
                return forward >= 0 && forward <= r.Length && Math.Abs(dx * cos - dz * sin) <= r.Width / 2;
            default: throw new ArgumentException("未知判定形状", nameof(area));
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
        return Players(candidates).Where(p => Contains(area, p.Position)).ToArray();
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
