using Kawari.Encounters.Scripting;

namespace Script.Definitions;

public partial class X6r8Encounter
{
    private static readonly ActionKey FenceTickAction = new("howling-blade.fence-tick");
    private static readonly ActionKey 普通攻击 = new("howling-blade.普通攻击");
    private static readonly ActionKey 空间斩起手 = new("howling-blade.空间斩起手");
    private static readonly ActionKey 空间斩 = new("howling-blade.空间斩");
    private static readonly ActionKey 回中 = new("howling-blade.回中");
    private static readonly ActionKey 土之魔技 = new("howling-blade.土之魔技");
    private static readonly ActionKey 土之魔技_斜 = new("howling-blade.土之魔技_斜");
    private static readonly ActionKey 土之魔技_钢铁 = new("howling-blade.土之魔技.Circle");
    private static readonly ActionKey 土之魔技_扇形 = new("howling-blade.土之魔技.Fan");
    private static readonly ActionKey 风之魔技 = new("howling-blade.风之魔技");
    private static readonly ActionKey 风之魔技_斜 = new("howling-blade.风之魔技_斜");
    private static readonly ActionKey 风之魔技_月环 = new("howling-blade.风之魔技_月环");
    private static readonly ActionKey 风之魔技_扇形 = new("howling-blade.风之魔技_扇形");
    private static readonly ActionKey 扫击群狼剑 = new("howling-blade.扫击群狼剑");
    private static readonly ActionKey 扫击群狼剑_倒 = new("howling-blade.扫击群狼剑_倒");
    private static readonly ActionKey 旋击群狼剑 = new("howling-blade.旋击群狼剑");
    private static readonly ActionKey 旋击群狼剑_倒 = new("howling-blade.旋击群狼剑_倒");
    private static readonly ActionKey 扫击瞬移 = new("howling-blade.扫击瞬移");
    private static readonly ActionKey 旋击瞬移 = new("howling-blade.旋击瞬移");
    private static readonly ActionKey 幻影一 = new("howling-blade.幻影一");
    private static readonly ActionKey 幻影二 = new("howling-blade.幻影二");
    private static readonly ActionKey 幻影三 = new("howling-blade.幻影三");
    private static readonly ActionKey 群狼圆一 = new("howling-blade.群狼圆一");
    private static readonly ActionKey 群狼圆二 = new("howling-blade.群狼圆二");
    private static readonly ActionKey 群狼圆三 = new("howling-blade.群狼圆三");
    private static readonly ActionKey 扫击落点 = new("howling-blade.扫击落点");
    private static readonly ActionKey 旋击落点 = new("howling-blade.旋击落点");
    private static readonly ActionKey 扫击冲刺 = new("howling-blade.扫击冲刺");
    private static readonly ActionKey 旋击冲刺 = new("howling-blade.旋击冲刺");
    private static readonly ActionKey 扫击直线 = new("howling-blade.扫击直线");
    private static readonly ActionKey 旋击直线 = new("howling-blade.旋击直线");
    private static readonly ActionKey 扫击挥剑 = new("howling-blade.扫击挥剑");
    private static readonly ActionKey 旋击挥剑 = new("howling-blade.旋击挥剑");
    private static readonly ActionKey 扫击扇形 = new("howling-blade.扫击扇形");
    private static readonly ActionKey 旋击圆形 = new("howling-blade.旋击圆形");
    private static readonly ActionKey 群狼斩波 = new("howling-blade.群狼斩波");
    private static readonly ActionKey 重冲波 = new("howling-blade.重冲波");
    private static readonly ActionKey 千年风化 = new("howling-blade.千年风化");
    private static readonly ActionKey 暴风 = new("howling-blade.暴风");
    private static readonly ActionKey 暴风击退 = new("howling-blade.暴风击退");
    private static readonly ActionKey 千年风啸 = new("howling-blade.千年风啸");
    private static readonly ActionKey 狂风 = new("howling-blade.狂风");
    private static readonly ActionKey 风狼阵 = new("howling-blade.风狼阵");
    private static readonly ActionKey 千年狂风 = new("howling-blade.千年狂风");
    private static readonly ActionKey 大龙卷风 = new("howling-blade.大龙卷风");
    private static readonly ActionKey 连震击 = new("howling-blade.连震击");
    private static readonly ActionKey 连震击分摊 = new("howling-blade.连震击分摊");
    private static readonly ActionKey 一刀两断 = new("howling-blade.一刀两断");
    private static readonly ActionKey 大地的呼唤 = new("howling-blade.大地的呼唤");
    private static readonly ActionKey 石柱隆起 = new("howling-blade.石柱隆起");
    private static readonly ActionKey 石柱崩塌 = new("howling-blade.石柱崩塌");
    private static readonly ActionKey 斩空剑起手 = new("howling-blade.斩空剑起手");
    private static readonly ActionKey 斩空剑 = new("howling-blade.斩空剑");
    private static readonly ActionKey 展开光牙一 = new("howling-blade.展开光牙一");
    private static readonly ActionKey 展开光牙二 = new("howling-blade.展开光牙二");
    private static readonly ActionKey 十字光牙 = new("howling-blade.十字光牙");
    private static readonly StatusKey 魔法易伤 = new("魔法易伤");
    private static readonly StatusKey 物理易伤 = new("物理易伤");
    private static readonly StatusKey 伤害降低 = new("伤害降低");
    private static readonly StatusKey 持续伤害 = new("持续伤害");

    private static void RegisterActionKeys(ScriptResources resources)
    {
        resources.Actions[FenceTickAction] = 51390;
        resources.Actions[普通攻击] = 42222;
        resources.Actions[空间斩起手] = 41946;
        resources.Actions[空间斩] = 42831;
        resources.Actions[回中] = 41871;
        resources.Actions[土之魔技] = 41889;
        resources.Actions[土之魔技_斜] = 41890;
        resources.Actions[土之魔技_钢铁] = 41904;
        resources.Actions[土之魔技_扇形] = 41905;
        resources.Actions[风之魔技] = 41885;
        resources.Actions[风之魔技_斜] = 41886;
        resources.Actions[风之魔技_月环] = 41887;
        resources.Actions[风之魔技_扇形] = 41888;
        resources.Actions[扫击群狼剑] = 43281;
        resources.Actions[扫击群狼剑_倒] = 43282;
        resources.Actions[旋击群狼剑] = 43283;
        resources.Actions[旋击群狼剑_倒] = 43284;
        resources.Actions[扫击瞬移] = 43297;
        resources.Actions[旋击瞬移] = 43298;
        resources.Actions[幻影一] = 43305;
        resources.Actions[幻影二] = 43306;
        resources.Actions[幻影三] = 43307;
        resources.Actions[群狼圆一] = 43308;
        resources.Actions[群狼圆二] = 43309;
        resources.Actions[群狼圆三] = 43310;
        resources.Actions[扫击落点] = 43312;
        resources.Actions[旋击落点] = 43313;
        resources.Actions[扫击冲刺] = 41880;
        resources.Actions[旋击冲刺] = 42927;
        resources.Actions[扫击直线] = 43369;
        resources.Actions[旋击直线] = 43370;
        resources.Actions[扫击挥剑] = 41881;
        resources.Actions[旋击挥剑] = 41882;
        resources.Actions[扫击扇形] = 42929;
        resources.Actions[旋击圆形] = 42930;
        resources.Actions[群狼斩波] = 41883;
        resources.Actions[重冲波] = 41884;
        resources.Actions[千年风化] = 41906;
        resources.Actions[暴风] = 41911;
        resources.Actions[暴风击退] = 41912;
        resources.Actions[千年风啸] = 41908;
        resources.Actions[狂风] = 41907;
        resources.Actions[风狼阵] = 41910;
        resources.Actions[千年狂风] = 41909;
        resources.Actions[大龙卷风] = 41957;
        resources.Actions[连震击] = 41913;
        resources.Actions[连震击分摊] = 41915;
        resources.Actions[一刀两断] = 41944;
        resources.Actions[大地的呼唤] = 41924;
        resources.Actions[石柱隆起] = 41925;
        resources.Actions[石柱崩塌] = 41926;
        resources.Actions[斩空剑起手] = 41927;
        resources.Actions[斩空剑] = 42833;
        resources.Actions[展开光牙一] = 42187;
        resources.Actions[展开光牙二] = 42188;
        resources.Actions[十字光牙] = 41943;
    }

    private static void RegisterStatusKeys(ScriptResources resources)
    {
        resources.Statuses[物理易伤] = 2940;
        resources.Statuses[伤害降低] = 2911;
        resources.Statuses[持续伤害] = 2935;

        resources.RegisterStatus(魔法易伤, 2941, new(
            OnGained: (status) =>
            {
                status.Target.MultiplyIncomingDamage(EncounterDamageType.Magic, 3, status.Application);
            }
        ));
    }
}
