// 本地实例宿主：标准输出仅承载版本化协议，脚本日志写入标准错误。
using System.Text;
using System.Text.Json;
using Kawari.Encounters;

Console.OutputEncoding = new UTF8Encoding(false);
var transport=Console.Out;
Console.SetOut(Console.Error);
Console.InputEncoding=Encoding.UTF8;
var options=new JsonSerializerOptions{PropertyNameCaseInsensitive=false};
var check = args.Contains("--check");
ulong previous = 0;
var replying = false;
try
{
    string Argument(string name,string fallback)
    {var at=Array.IndexOf(args,name);return at>=0&&at+1<args.Length?args[at+1]:fallback;}
    var root=Argument("--definitions","resources/encounters/Definitions");
    // 候选编译前先读取请求，以便编译失败也能按同一序号返回。
    var frame = check ? null : ReadFrame();
    if (!check && frame is null) return 0;
    using var loader=new DefinitionLoader(root);
    if(check) { foreach(var pair in loader.Definitions)Console.Error.WriteLine($"{pair.Key}: {pair.Value.Build().TimeLineName}"); return 0; }
    var id=Argument("--content","");
    if(!loader.Definitions.TryGetValue(id,out var definition))throw new InvalidDataException($"未注册副本 {id}");
    var context=new EncounterContext(definition.Build(),Random.Shared.Next());
    var first=true;
    while(frame is not null)
    {
        if(first){context.Initialize(frame);first=false;}
        else if(frame.events.Any(e=>e.TryGetProperty("kind",out var kind)&&kind.GetString()=="reset"))
        {
            if(context.Definition.PreserveStateOnReset)context.Reset(frame);
            else { context=context.NextRound(definition.Build(),Random.Shared.Next());context.Initialize(frame); }
            // 团灭的客户端过渡由 World 协调，宿主只初始化新一轮。
            if(!frame.events.Any(e=>e.TryGetProperty("dutyWipe",out var wipe)&&wipe.ValueKind==JsonValueKind.True))
                context.D.Commands.Insert(0,new Operation("director_event",[0x8000001Bu,new uint[]{1,0,0,0}]));
        }
        else context.Advance(frame);
        if(context.D.Commands.Count>4096)throw new InvalidDataException("单帧原生操作超过上限");
        var line=JsonSerializer.Serialize(new OutputFrame(1,frame.seq,context.D.Commands,context.Report()),options);
        if(Encoding.UTF8.GetByteCount(line)>1024*1024)throw new InvalidDataException("响应帧过大");
        transport.WriteLine(line);transport.Flush();
        replying = false;
        frame = ReadFrame();
    }
    return 0;
}
catch(Exception error)
{
    Console.Error.WriteLine(error);
    if (replying)
    {
        var reason = error.Message;
        var cause = error.GetBaseException();
        if (cause.Message != reason) reason = $"{reason}。{cause.Message}";
        if (reason.Length > 4096) reason = reason[..4096];
        try
        {
            transport.WriteLine(JsonSerializer.Serialize(new OutputFrame(1, previous, [],
                new { fatalError = reason }), options));
            transport.Flush();
        }
        catch (IOException) { /* 父进程已关闭管道，完整异常已留在日志中。 */ }
    }
    return 1;
}

InputFrame? ReadFrame()
{
    // 限制分配大小，损坏或超长帧不能无限占用内存。
    var buffer = new StringBuilder();
    while (true)
    {
        var next = Console.In.Read();
        if (next < 0)
        {
            if (buffer.Length == 0) return null;
            throw new EndOfStreamException("不完整请求帧");
        }
        if (next == '\n') break;
        if (buffer.Length >= 1024 * 1024) throw new InvalidDataException("请求帧过大");
        buffer.Append((char)next);
    }
    var frame = JsonSerializer.Deserialize<InputFrame>(buffer.ToString(), options)
        ?? throw new InvalidDataException("空请求");
    if (frame.version != 1 || frame.seq <= previous)
        throw new InvalidDataException("请求版本或序号无效");
    previous = frame.seq;
    replying = true;
    return frame;
}
