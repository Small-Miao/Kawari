// 编译可编辑 C# 定义，错误保留文件和行号；每个候选宿主具有独立加载上下文。
using System.Reflection;
using System.Runtime.Loader;
using Microsoft.CodeAnalysis;
using Microsoft.CodeAnalysis.CSharp;
using Microsoft.CodeAnalysis.Text;
using System.Text;
namespace Kawari.Encounters;
public sealed class DefinitionLoader : IDisposable
{
    public sealed class Registration(Type type)
    {
        public TimeLineDef Build() => ((ITimeLineDefinition)Activator.CreateInstance(type)!).Build();
    }
    private readonly AssemblyLoadContext loadContext=new($"Encounter-{Guid.NewGuid():N}",isCollectible:true);
    public IReadOnlyDictionary<string,Registration> Definitions { get; }
    public DefinitionLoader(string root)
    {
        var files=Directory.GetFiles(Path.GetFullPath(root),"*.cs",SearchOption.AllDirectories).Order(StringComparer.Ordinal).ToArray();
        if(files.Length==0)throw new InvalidDataException("定义目录没有 C# 源文件");
        var trees=files.Select(file=>CSharpSyntaxTree.ParseText(SourceText.From(File.ReadAllText(file),Encoding.UTF8),new CSharpParseOptions(LanguageVersion.Latest),file)).ToArray();
        var paths=((string?)AppContext.GetData("TRUSTED_PLATFORM_ASSEMBLIES")??"").Split(Path.PathSeparator,StringSplitOptions.RemoveEmptyEntries).Append(typeof(ITimeLineDefinition).Assembly.Location).Distinct(StringComparer.OrdinalIgnoreCase);
        var references=paths.Select(p=>MetadataReference.CreateFromFile(p));
        var compilation=CSharpCompilation.Create($"EncounterDefinitions_{Guid.NewGuid():N}",trees,references,new CSharpCompilationOptions(OutputKind.DynamicallyLinkedLibrary,optimizationLevel:OptimizationLevel.Release,nullableContextOptions:NullableContextOptions.Enable));
        using var stream=new MemoryStream();
        var result=compilation.Emit(stream);
        foreach(var diagnostic in result.Diagnostics.Where(d=>d.Severity>=DiagnosticSeverity.Warning))Console.Error.WriteLine(diagnostic);
        if (!result.Success)
        {
            var errors = result.Diagnostics
                .Where(d => d.Severity == DiagnosticSeverity.Error)
                .Take(3)
                .Select(d =>
                {
                    var span = d.Location.GetLineSpan();
                    var detail = $"{d.Id} {d.GetMessage()}";
                    if (!span.IsValid || string.IsNullOrEmpty(span.Path)) return detail;
                    var source = Path.GetRelativePath(Path.GetFullPath(root), span.Path);
                    var start = span.StartLinePosition;
                    return $"{source}({start.Line + 1},{start.Character + 1}) {detail}";
                });
            throw new InvalidDataException($"C# 定义编译失败：{string.Join(" | ", errors)}");
        }
        stream.Position=0;var assembly=loadContext.LoadFromStream(stream);
        var types=assembly.GetTypes().Where(t=>!t.IsAbstract).ToArray();
        var definitions=types.Where(t=>typeof(ITimeLineDefinition).IsAssignableFrom(t))
            .Select(t=>(ITimeLineDefinition)Activator.CreateInstance(t)!).ToArray();
        var registrations = new Dictionary<string, Registration>(StringComparer.Ordinal);
        foreach (var definition in definitions)
        {
            var type = definition.GetType();
            if (string.IsNullOrWhiteSpace(definition.DefinitionId) || !registrations.TryAdd(definition.DefinitionId, new(type)))
                throw new InvalidDataException($"副本定义 ID 为空或重复 {definition.DefinitionId}（{type.FullName}）");
            try { _ = new TimelineRunner(definition.Build()); }
            catch (Exception e) { throw new InvalidDataException($"副本 {definition.DefinitionId}（{type.FullName}）初始化失败", e); }
        }
        Definitions = registrations;
        if(definitions.Length==0)throw new InvalidDataException("没有注册 ITimeLineDefinition");
        Console.Error.WriteLine($"C# 定义加载成功：{files.Length} 个文件，{definitions.Length} 个时间轴。");
    }
    public void Dispose()=>loadContext.Unload();
}
