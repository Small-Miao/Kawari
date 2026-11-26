// 为原有时间轴回归临时解包清理前的快照。
using System.IO.Compression;

internal sealed class ArchivedEncounters : IDisposable
{
    private readonly DirectoryInfo directory = Directory.CreateTempSubdirectory("kawari-encounter-history-");
    public string Definitions => Path.Combine(directory.FullName, "Definitions");

    public ArchivedEncounters()
    {
        try { ZipFile.ExtractToDirectory("tools/archive/20261126_csharp_encounters.zip", directory.FullName); }
        catch { Dispose(); throw; }
    }

    public void Dispose() => directory.Delete(recursive: true);
}
