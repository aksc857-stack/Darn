// TrueKeys 中文改键工具（TrueKeysEditor）—— 本项目自行编写的辅助工具，不是 TrueKeys 上游组件。
// TrueKeys 原作者：FiveNine — https://github.com/FiveNine/truekeys（GPL-3.0）
// 本文件按 GPL-3.0-or-later 授权。
using System;
using System.Collections.Generic;
using System.Diagnostics;
using System.Drawing;
using System.Drawing.Drawing2D;
using System.IO;
using System.Linq;
using System.Runtime.InteropServices;
using System.Text;
using System.Text.RegularExpressions;
using System.Windows.Forms;

namespace TrueKeysEditor
{
    internal static class UiColors
    {
        public static readonly Color Bg = Color.FromArgb(20, 17, 28);
        public static readonly Color BgDeep = Color.FromArgb(15, 12, 22);
        public static readonly Color Panel = Color.FromArgb(30, 25, 43);
        public static readonly Color Panel2 = Color.FromArgb(38, 32, 54);
        public static readonly Color Stroke = Color.FromArgb(74, 62, 96);
        public static readonly Color Text = Color.FromArgb(240, 235, 248);
        public static readonly Color Muted = Color.FromArgb(178, 166, 198);
        public static readonly Color Accent = Color.FromArgb(198, 132, 255);
        public static readonly Color AccentStrong = Color.FromArgb(124, 58, 237);
        public static readonly Color Warning = Color.FromArgb(238, 209, 128);
        public const string UiFont = "Microsoft YaHei UI";
    }

    internal static class KeyNames
    {
        private static readonly Dictionary<string, string> Canon = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase);
        private static readonly Dictionary<int, string> VkMap = new Dictionary<int, string>();

        static KeyNames()
        {
            string[] names = new string[] {
                "Mouse1", "Mouse2", "Mouse3", "Mouse4", "Mouse5", "WheelUp", "WheelDown",
                "Backspace", "Tab", "Enter", "Pause", "CapsLock", "Esc", "Space",
                "PageUp", "PageDown", "End", "Home", "Left", "Up", "Right", "Down",
                "Insert", "Delete", "Num0", "Num1", "Num2", "Num3", "Num4", "Num5", "Num6", "Num7", "Num8", "Num9",
                "NumMul", "NumAdd", "NumSub", "NumDecimal", "NumDiv",
                "LShift", "RShift", "LCtrl", "RCtrl", "LAlt", "RAlt",
                "Semicolon", "Equals", "Comma", "Minus", "Period", "Slash", "Grave",
                "LBracket", "Backslash", "RBracket", "Quote"
            };
            foreach (string n in names) Canon[n] = n;

            VkMap[0x08] = "Backspace";
            VkMap[0x09] = "Tab";
            VkMap[0x0D] = "Enter";
            VkMap[0x13] = "Pause";
            VkMap[0x14] = "CapsLock";
            VkMap[0x1B] = "Esc";
            VkMap[0x20] = "Space";
            VkMap[0x21] = "PageUp";
            VkMap[0x22] = "PageDown";
            VkMap[0x23] = "End";
            VkMap[0x24] = "Home";
            VkMap[0x25] = "Left";
            VkMap[0x26] = "Up";
            VkMap[0x27] = "Right";
            VkMap[0x28] = "Down";
            VkMap[0x2D] = "Insert";
            VkMap[0x2E] = "Delete";
            for (int i = 0; i <= 9; i++) VkMap[0x60 + i] = "Num" + i;
            VkMap[0x6A] = "NumMul";
            VkMap[0x6B] = "NumAdd";
            VkMap[0x6D] = "NumSub";
            VkMap[0x6E] = "NumDecimal";
            VkMap[0x6F] = "NumDiv";
            VkMap[0xA0] = "LShift";
            VkMap[0xA1] = "RShift";
            VkMap[0xA2] = "LCtrl";
            VkMap[0xA3] = "RCtrl";
            VkMap[0xA4] = "LAlt";
            VkMap[0xA5] = "RAlt";
            VkMap[0xBA] = "Semicolon";
            VkMap[0xBB] = "Equals";
            VkMap[0xBC] = "Comma";
            VkMap[0xBD] = "Minus";
            VkMap[0xBE] = "Period";
            VkMap[0xBF] = "Slash";
            VkMap[0xC0] = "Grave";
            VkMap[0xDB] = "LBracket";
            VkMap[0xDC] = "Backslash";
            VkMap[0xDD] = "RBracket";
            VkMap[0xDE] = "Quote";
            for (int c = '0'; c <= '9'; c++) VkMap[c] = ((char)c).ToString();
            for (int c = 'A'; c <= 'Z'; c++) VkMap[c] = ((char)c).ToString();
            for (int i = 1; i <= 24; i++) VkMap[0x6F + i] = "F" + i;
        }

        public static bool TryCanonical(string raw, out string canonical)
        {
            canonical = null;
            if (raw == null) return false;
            string s = raw.Trim();
            if (s.Length == 0) return false;
            if (s.Length == 1)
            {
                char c = s[0];
                if ((c >= 'a' && c <= 'z') || (c >= 'A' && c <= 'Z') || (c >= '0' && c <= '9'))
                {
                    canonical = char.ToUpperInvariant(c).ToString();
                    return true;
                }
                return false;
            }
            string mapped;
            if (Canon.TryGetValue(s, out mapped))
            {
                canonical = mapped;
                return true;
            }
            if (s[0] == 'F' || s[0] == 'f')
            {
                int n;
                if (int.TryParse(s.Substring(1), out n) && n >= 1 && n <= 24)
                {
                    canonical = "F" + n;
                    return true;
                }
            }
            return false;
        }

        public static bool IsValid(string raw)
        {
            string c;
            return TryCanonical(raw, out c);
        }

        public static string FromVirtualKey(int vk)
        {
            string name;
            if (VkMap.TryGetValue(vk, out name)) return name;
            return null;
        }

        public static string Pretty(string key)
        {
            if (string.IsNullOrEmpty(key)) return "（无）";
            string c;
            string k = TryCanonical(key, out c) ? c : key;
            switch (k)
            {
                case "Mouse1": return "Mouse1（鼠标左键）";
                case "Mouse2": return "Mouse2（鼠标右键）";
                case "Mouse3": return "Mouse3（鼠标中键）";
                case "Mouse4": return "Mouse4（鼠标侧键 4）";
                case "Mouse5": return "Mouse5（鼠标侧键 5）";
                case "WheelUp": return "WheelUp（滚轮向上）";
                case "WheelDown": return "WheelDown（滚轮向下）";
                case "Space": return "Space（空格）";
                case "LShift": return "LShift（左 Shift）";
                case "RShift": return "RShift（右 Shift）";
                case "LCtrl": return "LCtrl（左 Ctrl）";
                case "RCtrl": return "RCtrl（右 Ctrl）";
                case "LAlt": return "LAlt（左 Alt）";
                case "RAlt": return "RAlt（右 Alt）";
                case "Tab": return "Tab（制表键）";
                case "Esc": return "Esc（退出键）";
                case "Enter": return "Enter（回车）";
                case "Backspace": return "Backspace（退格）";
                case "CapsLock": return "CapsLock（大写锁定）";
                case "Up": return "Up（方向键上）";
                case "Down": return "Down（方向键下）";
                case "Left": return "Left（方向键左）";
                case "Right": return "Right（方向键右）";
                case "PageUp": return "PageUp（上页）";
                case "PageDown": return "PageDown（下页）";
                case "Home": return "Home（行首）";
                case "End": return "End（行尾）";
                case "Insert": return "Insert（插入）";
                case "Delete": return "Delete（删除）";
                case "Semicolon": return "Semicolon（分号 ;）";
                case "Equals": return "Equals（等号 =）";
                case "Comma": return "Comma（逗号 ,）";
                case "Minus": return "Minus（减号 -）";
                case "Period": return "Period（句点 .）";
                case "Slash": return "Slash（斜杠 /）";
                case "Grave": return "Grave（反引号 `）";
                case "LBracket": return "LBracket（左中括号 [）";
                case "Backslash": return "Backslash（反斜杠 \\）";
                case "RBracket": return "RBracket（右中括号 ]）";
                case "Quote": return "Quote（引号 '）";
                case "NumMul": return "NumMul（小键盘 *）";
                case "NumAdd": return "NumAdd（小键盘 +）";
                case "NumSub": return "NumSub（小键盘 -）";
                case "NumDecimal": return "NumDecimal（小键盘 .）";
                case "NumDiv": return "NumDiv（小键盘 /）";
            }
            if (k.StartsWith("Num") && k.Length == 4) return k + "（小键盘 " + k.Substring(3) + "）";
            return k;
        }
    }

    internal class BindingLine
    {
        public int Index;
        public string RawLine;
        public string SectionRaw;
        public string SectionBase;
        public string Key;
        public string Value;
        public string ValueNoComment;
        public string FirstToken;
        public string Desc;
    }

    internal class IniDoc
    {
        private static readonly Regex HeaderRegex = new Regex(@"^\s*\[(.+?)\]\s*$", RegexOptions.Compiled);
        private static readonly Regex BindRegex = new Regex(@"^(\s*)([^=#;][^=]*?)(\s*=\s*)(.*)$", RegexOptions.Compiled);
        private static readonly HashSet<string> NonKeySections = new HashSet<string>(StringComparer.OrdinalIgnoreCase) { "options", "mouse", "groups" };

        private static readonly Dictionary<string, string> SectionNames = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase) {
            { "native", "原生键盘（全局）" },
            { "common", "通用别名" },
            { "foot", "步行" },
            { "aim", "瞄准状态" },
            { "wheel", "武器轮盘" },
            { "pool_ball", "台球（摆球）" },
            { "pool_cue", "台球（击球）" },
            { "vehicle", "载具通用" },
            { "car", "汽车" },
            { "motorbike", "摩托车" },
            { "bicycle", "自行车" },
            { "boat", "船只" },
            { "heli", "直升机" },
            { "plane", "飞机" },
            { "passenger", "乘客" },
            { "menu", "菜单 / 暂停" },
            { "map", "地图" },
            { "radio", "车载电台" },
            { "radio_episodes", "电台节目" },
            { "talk", "载具对话" },
            { "radio_tabs", "电台分页" }
        };

        public string Path;
        public List<string> Lines = new List<string>();
        public List<BindingLine> Parsed = new List<BindingLine>();
        public List<BindingLine> Editable = new List<BindingLine>();
        public bool OriginalBom;
        public string NewLine = "\r\n";

        public IniDoc(string path)
        {
            Path = path;
        }

        public void Load()
        {
            byte[] bytes = File.ReadAllBytes(Path);
            OriginalBom = bytes.Length >= 3 && bytes[0] == 0xEF && bytes[1] == 0xBB && bytes[2] == 0xBF;
            string text = OriginalBom ? Encoding.UTF8.GetString(bytes, 3, bytes.Length - 3) : Encoding.UTF8.GetString(bytes);
            NewLine = text.Contains("\r\n") ? "\r\n" : "\n";
            string normalized = text.Replace("\r\n", "\n").Replace('\r', '\n');
            Lines = new List<string>(normalized.Split(new char[] { '\n' }));
            Rebuild();
        }

        public static string BaseName(string sectionRaw)
        {
            if (sectionRaw == null) return "";
            int p = sectionRaw.IndexOf(':');
            string s = p >= 0 ? sectionRaw.Substring(0, p) : sectionRaw;
            return s.Trim().ToLowerInvariant();
        }

        public static string ChineseSection(string sectionRaw)
        {
            string b = BaseName(sectionRaw);
            string n;
            if (SectionNames.TryGetValue(b, out n)) return n;
            return sectionRaw;
        }

        public static string ValueWithoutComment(string value)
        {
            if (value == null) return "";
            int p = value.IndexOf('#');
            string s = p >= 0 ? value.Substring(0, p) : value;
            return s.Trim();
        }

        public static string FirstTokenOf(string valueNoComment)
        {
            if (string.IsNullOrEmpty(valueNoComment)) return "";
            string[] parts = valueNoComment.Split(new char[] { ' ', '\t' }, StringSplitOptions.RemoveEmptyEntries);
            return parts.Length == 0 ? "" : parts[0];
        }

        public void Rebuild()
        {
            Parsed = new List<BindingLine>();
            Editable = new List<BindingLine>();
            string secRaw = "";
            string secBase = "";
            for (int i = 0; i < Lines.Count; i++)
            {
                string ln = Lines[i];
                Match hm = HeaderRegex.Match(ln);
                if (hm.Success)
                {
                    secRaw = hm.Groups[1].Value.Trim();
                    secBase = BaseName(secRaw);
                    continue;
                }
                if (secRaw.Length == 0) continue;
                Match bm = BindRegex.Match(ln);
                if (!bm.Success) continue;
                string key = bm.Groups[2].Value.Trim();
                if (key.Length == 0) continue;
                string val = bm.Groups[4].Value;
                string noComment = ValueWithoutComment(val);
                BindingLine bl = new BindingLine();
                bl.Index = i;
                bl.RawLine = ln;
                bl.SectionRaw = secRaw;
                bl.SectionBase = secBase;
                bl.Key = key;
                bl.Value = val;
                bl.ValueNoComment = noComment;
                bl.FirstToken = FirstTokenOf(noComment);
                bl.Desc = ActionZh.Describe(noComment);
                Parsed.Add(bl);
                if (!NonKeySections.Contains(secBase)) Editable.Add(bl);
            }
        }

        public BindingLine FindLine(string sectionBase, string match, bool byKey)
        {
            foreach (BindingLine b in Parsed)
            {
                if (!string.Equals(b.SectionBase, sectionBase, StringComparison.OrdinalIgnoreCase)) continue;
                if (byKey)
                {
                    if (string.Equals(b.Key, match, StringComparison.OrdinalIgnoreCase)) return b;
                }
                else
                {
                    if (string.Equals(b.FirstToken, match, StringComparison.OrdinalIgnoreCase)) return b;
                }
            }
            return null;
        }

        public bool ReplaceKeyAt(int lineIndex, string newKey, string sectionBase)
        {
            if (lineIndex < 0 || lineIndex >= Lines.Count) return false;
            string canonical;
            if (!KeyNames.TryCanonical(newKey, out canonical)) return false;
            Match bm = BindRegex.Match(Lines[lineIndex]);
            if (!bm.Success) return false;
            if (string.Equals(sectionBase, "options", StringComparison.OrdinalIgnoreCase) || string.Equals(sectionBase, "mouse", StringComparison.OrdinalIgnoreCase))
            {
                Match vm = Regex.Match(bm.Groups[4].Value, @"^(\s*)(\S+)(.*)$");
                if (!vm.Success) return false;
                if (string.Equals(vm.Groups[2].Value, canonical, StringComparison.OrdinalIgnoreCase)) return false;
                Lines[lineIndex] = bm.Groups[1].Value + bm.Groups[2].Value + bm.Groups[3].Value + vm.Groups[1].Value + canonical + vm.Groups[3].Value;
                return true;
            }
            string oldKey = bm.Groups[2].Value.Trim();
            if (string.Equals(oldKey, canonical, StringComparison.OrdinalIgnoreCase)) return false;
            Lines[lineIndex] = bm.Groups[1].Value + canonical + bm.Groups[3].Value + bm.Groups[4].Value;
            return true;
        }

        public string Save()
        {
            string backup = null;
            if (File.Exists(Path))
            {
                string baseName = Path + ".bak-" + DateTime.Now.ToString("yyyyMMdd-HHmmss");
                backup = baseName;
                int n = 1;
                while (File.Exists(backup))
                {
                    backup = baseName + "-" + n;
                    n++;
                }
                File.Copy(Path, backup);
            }
            string text = string.Join(NewLine, Lines.ToArray());
            byte[] body = Encoding.UTF8.GetBytes(text);
            byte[] data;
            if (OriginalBom)
            {
                data = new byte[body.Length + 3];
                data[0] = 0xEF; data[1] = 0xBB; data[2] = 0xBF;
                Buffer.BlockCopy(body, 0, data, 3, body.Length);
            }
            else
            {
                data = body;
            }
            File.WriteAllBytes(Path, data);
            return backup;
        }
    }

    internal static class ActionZh
    {
        private static readonly Dictionary<string, string> Primary = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase) {
            { "JUMP", "跳跃" },
            { "SPRINT", "冲刺 / 自行车冲刺" },
            { "DUCK", "蹲下 / 下潜" },
            { "COVER", "进入掩体" },
            { "RELOAD", "换弹 / 近战（含抓取）" },
            { "OPEN_WHEEL_MENU", "打开武器轮盘" },
            { "ATTACK", "攻击 / 拔枪 / 近战攻击" },
            { "AIM", "瞄准 / 互动锁定 / 近战横移" },
            { "QUICK_THROW", "快速投掷 / 投掷瞄准" },
            { "DETONATE", "引爆" },
            { "PING", "标记" },
            { "PHONE", "手机" },
            { "LOOK_BEHIND", "回头看" },
            { "MAP", "地图" },
            { "VEH_HORN", "载具喇叭" },
            { "VEH_HANDBRAKE", "载具手刹 / 自行车跳跃" },
            { "VEH_EXIT", "下车 / 离开载具" },
            { "ENTER", "进入载具 / 快速换武器 / 脱离伞" }
        };

        private static readonly Dictionary<string, string> Words = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase) {
            { "JUMP", "跳跃" }, { "SPRINT", "冲刺" }, { "DUCK", "蹲下" }, { "DIVE", "下潜" }, { "COVER", "掩体" },
            { "RELOAD", "换弹" }, { "MELEE_FIRE", "近战开火" }, { "MELEE_FIRE_HOLD_ON", "近战开火（长按）" },
            { "MELEE_ATTACK", "近战攻击" }, { "MELEE_ATTACK_HOLD_ON", "近战攻击（长按）" },
            { "MELEE_ATTACK_LIGHT", "轻近战" }, { "MELEE_ATTACK_HEAVY", "重近战" }, { "MELEE_ATTACK_COMBO", "近战连击" },
            { "MELEE_BLOCK", "近战格挡" }, { "MELEE_BLOCK_HOLD_ON", "近战格挡（长按）" }, { "MELEE_GRAPPLE", "近战抓取" },
            { "MELEE_GRAPPLE_HOLD_ON", "近战抓取（长按）" }, { "MELEE_GRAPPLE_AUTO_GRAB", "自动抓取" },
            { "MELEE_GRAPPLE_RELEASE", "松开抓取" }, { "MELEE_STRAFE", "近战横移" },
            { "ATTACK", "攻击" }, { "DRAW_WEAPON", "拔出武器" }, { "AIM", "瞄准" }, { "INTERACT_LOCKON", "互动锁定" },
            { "INTERACT", "互动" }, { "INTERACT_LOCKON_VEH", "载具互动" }, { "INTERACT_LOCKON_POS", "互动（正）" },
            { "INTERACT_LOCKON_NEG", "互动（负）" }, { "INTERACT_POS", "互动（正）" }, { "INTERACT_NEG", "互动（负）" },
            { "INTERACT_OPTION1", "互动选项 1" }, { "INTERACT_OPTION2", "互动选项 2" },
            { "OPEN_WHEEL_MENU", "打开武器轮盘" }, { "QUICK_THROW", "快速投掷" }, { "QUICK_THROW_AIM", "投掷瞄准" },
            { "DETONATE", "引爆" }, { "PING", "标记" }, { "PHONE", "手机" }, { "PHONE_RESPOND", "接听电话" },
            { "PHONE_CAMERA_TAP", "手机相机" }, { "PHONE_NOTIFICATION_ACCEPT", "接受手机通知" }, { "PHONE_NOTIFICATION_REJECT", "拒绝手机通知" },
            { "LOOK_BEHIND", "回头看" }, { "MAP", "地图" }, { "MAP_MENU_ACCEPT", "地图确认" }, { "MAP_MENU_CANCEL", "地图返回" },
            { "MAP_MENU_LEFT", "地图向左" }, { "MAP_MENU_RIGHT", "地图向右" }, { "MAP_MENU_UP", "地图向上" }, { "MAP_MENU_DOWN", "地图向下" },
            { "ENTER", "进入" }, { "QUICK_SWAP_WEAPON", "快速切换武器" }, { "PARACHUTE_DETACH", "脱离降落伞" }, { "PARACHUTE", "降落伞" },
            { "VEH_EXIT", "下车" }, { "VEH_HORN", "载具喇叭" }, { "VEH_HANDBRAKE", "手刹" }, { "VEH_HANDBRAKE_ALT", "手刹（备用）" },
            { "VEH_PUSHBIKE_JUMP", "自行车跳跃" }, { "VEH_PUSHBIKE_SPRINT_ALT", "自行车冲刺" }, { "VEH_PUSHBIKE_REAR_BRAKE", "自行车后刹" },
            { "VEH_ACCELERATE", "油门" }, { "VEH_CAR_ACCELERATE", "汽车油门" }, { "VEH_BRAKE", "刹车" },
            { "VEH_SELECT_PREV_WEAPON", "上一载具武器" }, { "VEH_SELECT_NEXT_WEAPON", "下一载具武器" },
            { "VEH_HEADLIGHT_NEXT", "切换车灯" }, { "VEH_DUCK", "载具内俯身" }, { "VEH_CAR_BOOST", "汽车加速" },
            { "VEH_ATTACK", "载具攻击" }, { "VEH_AIM", "载具瞄准" }, { "VEH_BOAT_ACCELERATE", "船只加速" },
            { "VEH_FLY_VERTICAL_FLIGHT_MODE", "切换垂直飞行模式" }, { "VEH_FLY_ASCEND", "直升机上升" }, { "VEH_FLY_DESCEND", "直升机下降" },
            { "SPECIAL_ABILITY", "特殊能力" }, { "SWITCH_SHOULDER", "切换左右肩" }, { "SNIPER_ZOOM_IN", "狙击镜放大" }, { "DYNAMIC_REST_SCENARIO", "动态站立恢复（防止蹲姿卡住）" },
            { "SNIPER_ZOOM_OUT", "狙击镜缩小" }, { "ACCURATE_AIM", "精确瞄准" }, { "NEXT_CAMERA", "切换视角" },
            { "PICKUP", "拾取" }, { "CONTEXT", "互动（上下文）" }, { "CONTEXT_Y", "上下文动作 Y" },
            { "LOOT", "搜刮" }, { "TALK", "对话" }, { "SELECT_RADAR_MODE", "切换雷达模式" },
            { "MAINTAIN_RADAR_MODE", "保持雷达模式" }, { "REVEAL_HUD", "显示 HUD" }, { "CONSUMABLE_INFO_CARD", "消耗品信息卡" },
            { "MINIGAME_USE_PLUNGER", "小游戏：使用皮搋子" }, { "MINIGAME_QUIT", "退出小游戏" },
            { "HUD_QUICK_SELECT_PREV_ITEM", "快速选择：上一物品" }, { "HUD_QUICK_SELECT_NEXT_ITEM", "快速选择：下一物品" },
            { "HUD_QUICK_SELECT_QUICK_USE_RDOWN", "快速使用物品" }, { "HUD_QUICK_SELECT_ENTER_MODIFY_MODE", "进入改装模式" },
            { "HUD_QUICK_SELECT_QUICK_USE_PRIMARY", "使用主物品（药丸等）" }, { "HUD_QUICK_SELECT_TOGGLE_SUPPRESSOR", "切换消音器" },
            { "HUD_QUICK_SELECT_QUICK_USE_SECONDARY", "使用次要物品（肾上腺素）" }, { "HUD_QUICK_SELECT_NEXT_WHEEL", "切换到装备 / 物品栏" },
            { "HUD_QUICK_SELECT_AUDIO_SELECTION_PREV", "音频选择：上一个" }, { "HUD_QUICK_SELECT_AUDIO_SELECTION_NEXT", "音频选择：下一个" },
            { "LOCKPICK_LEFT_UD", "开锁 / 载具纵向控制" }, { "GAME_MENU_LEFT_AXIS_X", "游戏菜单水平轴" },
            { "ID_302", "视角 / 横移轴" }, { "ID_34B", "轮盘保持键" }
        };

        private static readonly Dictionary<string, string> Aliases = new Dictionary<string, string>(StringComparer.OrdinalIgnoreCase) {
            { "@LS_UP", "左摇杆上" }, { "@LS_DOWN", "左摇杆下" }, { "@LS_LEFT", "左摇杆左" }, { "@LS_RIGHT", "左摇杆右" },
            { "@STEER_LEFT", "转向左" }, { "@STEER_RIGHT", "转向右" }
        };

        public static string Describe(string valueNoComment)
        {
            if (string.IsNullOrEmpty(valueNoComment)) return "空（此层禁用，不再向父级查询）";
            string[] parts = valueNoComment.Split(new char[] { ' ', '\t' }, StringSplitOptions.RemoveEmptyEntries);
            if (parts.Length == 0) return "空（此层禁用，不再向父级查询）";
            string prim;
            if (Primary.TryGetValue(parts[0], out prim)) return prim;
            List<string> pieces = new List<string>();
            foreach (string p in parts)
            {
                string t = TranslateToken(p);
                if (!string.IsNullOrEmpty(t) && !pieces.Contains(t)) pieces.Add(t);
            }
            if (pieces.Count == 0) return "未翻译动作";
            if (pieces.Count <= 3) return string.Join("、", pieces.ToArray());
            return pieces[0] + "、" + pieces[1] + "、" + pieces[2] + " 等 " + pieces.Count + " 项";
        }

        private static string TranslateToken(string raw)
        {
            if (string.IsNullOrEmpty(raw)) return "";
            if (raw[0] == '@')
            {
                string a;
                if (Aliases.TryGetValue(raw, out a)) return a;
                return "按键组 " + raw.Substring(1);
            }
            Match mm = Regex.Match(raw, @"^(tap|short|hold|toggle)(\([^)]*\))?:(.*)$", RegexOptions.IgnoreCase);
            if (mm.Success)
            {
                string kind = mm.Groups[1].Value.ToLowerInvariant();
                string span = mm.Groups[2].Success ? mm.Groups[2].Value : "";
                string rest = TranslateToken(mm.Groups[3].Value);
                if (kind == "hold") return "按住：" + rest;
                if (kind == "toggle") return "切换：" + rest;
                string timing = span.Length > 2 ? span.Substring(1, span.Length - 2).Replace("-", "–") + "ms " : "";
                return (kind == "tap" ? "轻按 " : "短按 ") + timing + rest;
            }
            if (raw.StartsWith("layer:", StringComparison.OrdinalIgnoreCase))
            {
                string l = raw.Substring(6).ToLowerInvariant();
                if (l == "radio") return "切换到电台层";
                if (l == "talk") return "切换到对话层";
                if (l == "menu") return "切换到菜单层";
                return "切换到 " + l + " 层";
            }
            if (raw.StartsWith("key:", StringComparison.OrdinalIgnoreCase))
            {
                string k = raw.Substring(4);
                string c;
                if (KeyNames.TryCanonical(k, out c)) k = c;
                return KeyAliasZh(k);
            }
            if (raw.StartsWith("weapon:", StringComparison.OrdinalIgnoreCase))
            {
                string w = raw.Substring(7).ToLowerInvariant();
                if (w == "prev") return "上一把武器 / 物品";
                if (w == "next") return "下一把武器 / 物品";
                if (w == "1") return "武器 1";
                if (w == "2") return "武器 2";
                if (w == "3") return "武器 3";
                if (w == "4") return "武器 4";
                if (w == "5") return "武器 5";
                if (w == "6") return "武器 6";
                if (w == "7") return "武器 7";
                if (w == "8") return "武器 8";
                if (w == "9") return "武器 9";
                return "武器槽 " + w;
            }
            if (raw.StartsWith("pad:", StringComparison.OrdinalIgnoreCase))
            {
                string p = raw.Substring(4);
                if (p == "LS_UP") return "手柄左摇杆上";
                if (p == "LS_DOWN") return "手柄左摇杆下";
                if (p == "LS_LEFT") return "手柄左摇杆左";
                if (p == "LS_RIGHT") return "手柄左摇杆右";
                return "手柄按键 " + p;
            }
            string token = raw;
            string star = "";
            int sp = raw.IndexOf('*');
            if (sp > 0)
            {
                token = raw.Substring(0, sp);
                star = "（模拟量）";
            }
            string zh;
            if (Words.TryGetValue(token, out zh)) return zh + star;
            return token + star;
        }

        private static string KeyAliasZh(string key)
        {
            if (key == "F13") return "映射到 F13（武器轮盘别名）";
            if (key == "F14") return "映射到 F14（专注模式）";
            if (key == "F15") return "映射到 F15（电台 / 音频）";
            if (key == "F16") return "映射到 F16（切换左右肩）";
            if (key == "F17") return "映射到 F17（瞄准镜放大）";
            if (key == "F18") return "映射到 F18（开镜）";
            if (key == "F19") return "映射到 F19（机瞄 / 精确瞄准）";
            if (key == "F20") return "映射到 F20（切换视角）";
            if (key == "F21") return "映射到 F21（互动短按）";
            if (key == "F22") return "映射到 F22（互动 / 拾取）";
            if (key == "Space") return "映射到 Space（确认）";
            if (key == "LCtrl") return "映射到 LCtrl（返回）";
            if (key == "Tab") return "映射到 Tab（收枪）";
            if (key == "C") return "映射到 C（回头看）";
            if (key == "R") return "映射到 R（地图标记）";
            if (key == "E") return "映射到 E（地图下一页）";
            if (key == "Esc") return "映射到 Esc（暂停）";
            if (key == "Y") return "映射到 Y";
            if (key == "Up") return "映射到方向键上";
            if (key == "Down") return "映射到方向键下";
            return "映射到按键 " + key;
        }
    }

    internal class Selector
    {
        public string Section;
        public string Match;
        public bool ByKey;
        public Selector(string section, string match, bool byKey)
        {
            Section = section;
            Match = match;
            ByKey = byKey;
        }
    }

    internal class CommonDef
    {
        public string Title;
        public string Hint;
        public Selector[] Selectors;
        public CommonDef(string title, string hint, params Selector[] selectors)
        {
            Title = title;
            Hint = hint;
            Selectors = selectors;
        }
    }

    internal class CommonRow
    {
        public CommonDef Def;
        public List<BindingLine> Lines = new List<BindingLine>();
        public string KeysDisplay;
        public string RawSummary;
    }

    internal static class CommonDefs
    {
        public static List<CommonDef> Definitions()
        {
            List<CommonDef> list = new List<CommonDef>();
            list.Add(new CommonDef("跳跃", "步行跳跃。Space 同时还绑定了菜单确认与载具手刹，那些不会被连带修改。", new Selector("native", "JUMP", false)));
            list.Add(new CommonDef("冲刺", "步行与自行车冲刺。", new Selector("native", "SPRINT", false)));
            list.Add(new CommonDef("蹲下 / 下潜", "地面蹲下与游泳下潜。", new Selector("native", "DUCK", false)));
            list.Add(new CommonDef("进入掩体", "贴近掩体时使用。", new Selector("native", "COVER", false)));
            list.Add(new CommonDef("换弹 / 近战", "换弹、徒手近战与抓取相关动作。", new Selector("native", "RELOAD", false)));
            list.Add(new CommonDef("打开武器轮盘", "打开武器 / 物品轮盘。", new Selector("native", "OPEN_WHEEL_MENU", false)));
            list.Add(new CommonDef("开火 / 近战攻击", "射击、拔枪与徒手近战攻击。", new Selector("native", "ATTACK", false)));
            list.Add(new CommonDef("瞄准（右键）", "同时修改 [options] 的 aim_key 与原生瞄准动作，确保瞄准层和瞄准动作一致。", new Selector("options", "aim_key", true), new Selector("native", "AIM", false)));
            list.Add(new CommonDef("快速投掷", "快速投掷与投掷瞄准。", new Selector("native", "QUICK_THROW", false)));
            list.Add(new CommonDef("引爆", "引爆炸药 / 遥控炸弹。", new Selector("native", "DETONATE", false)));
            list.Add(new CommonDef("标记", "标记目标 / 地点。", new Selector("native", "PING", false)));
            list.Add(new CommonDef("手机", "打开手机。", new Selector("native", "PHONE", false)));
            list.Add(new CommonDef("回头看", "按住回头看。", new Selector("native", "LOOK_BEHIND", false)));
            list.Add(new CommonDef("地图", "打开地图。", new Selector("native", "MAP", false)));
            list.Add(new CommonDef("进入载具 / 换枪", "进入载具、快速换武器、脱离降落伞共用。", new Selector("native", "ENTER", false)));
            list.Add(new CommonDef("下车 / 离开载具", "下车或离开载具。", new Selector("native", "VEH_EXIT", false)));
            list.Add(new CommonDef("载具喇叭", "按喇叭。", new Selector("native", "VEH_HORN", false)));
            list.Add(new CommonDef("载具手刹 / 自行车跳跃", "载具手刹与自行车跳跃。原键 Space 与步行跳跃共用，但这里只改载具功能。", new Selector("native", "VEH_HANDBRAKE", false)));
            list.Add(new CommonDef("滚轮：上一把武器", "步行时滚轮向上切换上一把武器 / 物品。", new Selector("foot", "weapon:prev", false)));
            list.Add(new CommonDef("滚轮：下一把武器", "步行时滚轮向下切换下一把武器 / 物品。", new Selector("foot", "weapon:next", false)));
            list.Add(new CommonDef("瞄准时开镜 / 机瞄", "瞄准状态下按 V 开镜（F19 别名）。", new Selector("aim", "key:F19", false)));
            list.Add(new CommonDef("瞄准时切换左右肩", "瞄准状态下按 X 切换左右肩（F16 别名）。", new Selector("aim", "key:F16", false)));
            return list;
        }

        public static List<CommonRow> Build(IniDoc doc)
        {
            List<CommonRow> rows = new List<CommonRow>();
            foreach (CommonDef def in Definitions())
            {
                CommonRow row = new CommonRow();
                row.Def = def;
                bool ok = true;
                foreach (Selector sel in def.Selectors)
                {
                    BindingLine bl = doc.FindLine(sel.Section, sel.Match, sel.ByKey);
                    if (bl == null)
                    {
                        ok = false;
                        break;
                    }
                    row.Lines.Add(bl);
                }
                if (!ok) continue;
                List<string> keys = new List<string>();
                foreach (BindingLine bl in row.Lines)
                {
                    bool isOption = string.Equals(bl.SectionBase, "options", StringComparison.OrdinalIgnoreCase) || string.Equals(bl.SectionBase, "mouse", StringComparison.OrdinalIgnoreCase);
                    string actualKey = isOption ? bl.ValueNoComment : bl.Key;
                    if (!keys.Contains(actualKey, StringComparer.OrdinalIgnoreCase)) keys.Add(actualKey);
                }
                List<string> prettyKeys = new List<string>();
                foreach (string k in keys) prettyKeys.Add(KeyNames.Pretty(k));
                row.KeysDisplay = string.Join(" / ", prettyKeys.ToArray());
                List<string> raws = new List<string>();
                foreach (BindingLine bl in row.Lines) raws.Add(bl.RawLine.Trim());
                row.RawSummary = "第 " + string.Join("、", row.Lines.Select(x => (x.Index + 1).ToString()).ToArray()) + " 行：" + string.Join("    |    ", raws.ToArray());
                rows.Add(row);
            }
            return rows;
        }
    }

    internal class CaptureBox : Control
    {
        [DllImport("user32.dll")]
        private static extern short GetKeyState(int nVirtKey);

        public event Action<string> Captured;
        private string currentKey;

        public string CurrentKey { get { return currentKey; } }

        public CaptureBox()
        {
            SetStyle(ControlStyles.Selectable | ControlStyles.UserPaint | ControlStyles.AllPaintingInWmPaint | ControlStyles.OptimizedDoubleBuffer | ControlStyles.ResizeRedraw, true);
            TabStop = true;
            BackColor = Color.FromArgb(24, 20, 36);
            Cursor = Cursors.Hand;
        }

        public void SetKey(string key)
        {
            string c;
            if (!KeyNames.TryCanonical(key, out c)) return;
            currentKey = c;
            Invalidate();
            if (Captured != null) Captured(c);
        }

        protected override void OnMouseDown(MouseEventArgs e)
        {
            Focus();
            string k = null;
            if (e.Button == MouseButtons.Left) k = "Mouse1";
            else if (e.Button == MouseButtons.Right) k = "Mouse2";
            else if (e.Button == MouseButtons.Middle) k = "Mouse3";
            else if (e.Button == MouseButtons.XButton1) k = "Mouse4";
            else if (e.Button == MouseButtons.XButton2) k = "Mouse5";
            if (k != null) SetKey(k);
            base.OnMouseDown(e);
        }

        protected override void OnMouseWheel(MouseEventArgs e)
        {
            Focus();
            SetKey(e.Delta > 0 ? "WheelUp" : "WheelDown");
            base.OnMouseWheel(e);
        }

        protected override void WndProc(ref Message m)
        {
            const int WM_KEYDOWN = 0x0100;
            const int WM_SYSKEYDOWN = 0x0104;
            if ((m.Msg == WM_KEYDOWN || m.Msg == WM_SYSKEYDOWN) && Focused)
            {
                int vk = m.WParam.ToInt32();
                if (vk == 0x10)
                {
                    vk = (GetKeyState(0xA0) & 0x8000) != 0 ? 0xA0 : 0xA1;
                }
                else if (vk == 0x11)
                {
                    vk = (GetKeyState(0xA2) & 0x8000) != 0 ? 0xA2 : 0xA3;
                }
                else if (vk == 0x12)
                {
                    vk = (GetKeyState(0xA4) & 0x8000) != 0 ? 0xA4 : 0xA5;
                }
                string key = KeyNames.FromVirtualKey(vk);
                if (key != null)
                {
                    SetKey(key);
                    return;
                }
                return;
            }
            base.WndProc(ref m);
        }

        protected override void OnGotFocus(EventArgs e) { Invalidate(); base.OnGotFocus(e); }
        protected override void OnLostFocus(EventArgs e) { Invalidate(); base.OnLostFocus(e); }

        protected override void OnPaint(PaintEventArgs e)
        {
            Graphics g = e.Graphics;
            g.SmoothingMode = SmoothingMode.AntiAlias;
            g.Clear(BackColor);
            Rectangle border = new Rectangle(1, 1, Width - 3, Height - 3);
            Color bc = Focused ? UiColors.Accent : UiColors.Stroke;
            using (Pen p = new Pen(bc, Focused ? 2f : 1f))
            {
                p.Alignment = PenAlignment.Inset;
                g.DrawRectangle(p, border);
            }
            using (SolidBrush b = new SolidBrush(Focused ? UiColors.Accent : UiColors.Muted))
            using (Font f = new Font(UiColors.UiFont, 9f))
            {
                StringFormat sf = new StringFormat();
                sf.Alignment = StringAlignment.Center;
                g.DrawString("点击此处，然后按下键盘按键或鼠标按钮", f, b, new RectangleF(12, 14, Width - 24, 24), sf);
            }
            if (currentKey == null)
            {
                using (SolidBrush b = new SolidBrush(Color.FromArgb(140, 128, 160)))
                using (Font f = new Font(UiColors.UiFont, 15f))
                {
                    StringFormat sf = new StringFormat();
                    sf.Alignment = StringAlignment.Center;
                    sf.LineAlignment = StringAlignment.Center;
                    g.DrawString("等待输入…", f, b, new RectangleF(12, 42, Width - 24, Height - 58), sf);
                }
            }
            else
            {
                string pretty = KeyNames.Pretty(currentKey);
                string display = pretty == currentKey ? currentKey : currentKey + "\n" + pretty;
                using (SolidBrush b = new SolidBrush(UiColors.Text))
                using (Font f = new Font(UiColors.UiFont, pretty == currentKey ? 24f : 17f, FontStyle.Bold))
                {
                    StringFormat sf = new StringFormat();
                    sf.Alignment = StringAlignment.Center;
                    sf.LineAlignment = StringAlignment.Center;
                    g.DrawString(display, f, b, new RectangleF(12, 40, Width - 24, Height - 56), sf);
                }
            }
        }
    }

    internal class CaptureForm : Form
    {
        private CaptureBox box;
        private Button btnOk;
        private Button btnCancel;
        private RadioButton rbSingle;
        private RadioButton rbSection;
        private RadioButton rbAll;
        private bool showScope;
        private int sectionCount;
        private int allCount;
        private string selectedKey;
        private string oldKey;

        public string SelectedKey { get { return selectedKey; } }
        public int SelectedScope
        {
            get
            {
                if (!showScope) return 0;
                if (rbAll != null && rbAll.Checked) return 2;
                if (rbSection != null && rbSection.Checked) return 1;
                return 0;
            }
        }

        public CaptureForm(string oldKey, int sectionCount, int allCount, bool showScope)
        {
            this.oldKey = oldKey;
            this.sectionCount = sectionCount;
            this.allCount = allCount;
            this.showScope = showScope;
            BuildUi();
        }

        private void BuildUi()
        {
            Text = "修改按键";
            Font = new Font(UiColors.UiFont, 9.5f);
            BackColor = UiColors.Bg;
            ForeColor = UiColors.Text;
            FormBorderStyle = FormBorderStyle.FixedDialog;
            MaximizeBox = false;
            MinimizeBox = false;
            StartPosition = FormStartPosition.CenterParent;
            ClientSize = new Size(580, showScope ? 486 : 430);
            Padding = new Padding(18);

            TableLayoutPanel root = new TableLayoutPanel();
            root.Dock = DockStyle.Fill;
            root.ColumnCount = 1;
            root.RowCount = 6;
            root.BackColor = UiColors.Bg;
            root.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            root.RowStyles.Add(new RowStyle(SizeType.Absolute, 34));
            root.RowStyles.Add(new RowStyle(SizeType.Absolute, 168));
            root.RowStyles.Add(new RowStyle(SizeType.Absolute, 48));
            root.RowStyles.Add(new RowStyle(SizeType.Absolute, 44));
            root.RowStyles.Add(new RowStyle(SizeType.Absolute, showScope ? 108 : 42));
            root.RowStyles.Add(new RowStyle(SizeType.Percent, 100));

            Label lblOld = new Label();
            lblOld.Dock = DockStyle.Fill;
            lblOld.TextAlign = ContentAlignment.MiddleLeft;
            lblOld.Text = "当前按键：" + KeyNames.Pretty(oldKey);
            lblOld.ForeColor = UiColors.Muted;
            root.Controls.Add(lblOld, 0, 0);

            box = new CaptureBox();
            box.Dock = DockStyle.Fill;
            box.Margin = new Padding(0, 2, 0, 8);
            box.Captured += delegate(string k) { selectedKey = k; btnOk.Enabled = true; };
            root.Controls.Add(box, 0, 1);

            FlowLayoutPanel quick = new FlowLayoutPanel();
            quick.Dock = DockStyle.Fill;
            quick.FlowDirection = FlowDirection.LeftToRight;
            quick.WrapContents = false;
            quick.BackColor = UiColors.Bg;
            Label ql = new Label();
            ql.Text = "滚轮快捷：";
            ql.AutoSize = true;
            ql.ForeColor = UiColors.Muted;
            ql.Margin = new Padding(0, 8, 4, 0);
            quick.Controls.Add(ql);
            Button bUp = MakeSmallButton("WheelUp（滚轮上）");
            bUp.Click += delegate(object s, EventArgs e) { box.SetKey("WheelUp"); box.Focus(); };
            quick.Controls.Add(bUp);
            Button bDown = MakeSmallButton("WheelDown（滚轮下）");
            bDown.Click += delegate(object s, EventArgs e) { box.SetKey("WheelDown"); box.Focus(); };
            quick.Controls.Add(bDown);
            root.Controls.Add(quick, 0, 2);

            TableLayoutPanel manual = new TableLayoutPanel();
            manual.Dock = DockStyle.Fill;
            manual.ColumnCount = 3;
            manual.RowCount = 1;
            manual.ColumnStyles.Add(new ColumnStyle(SizeType.Absolute, 118));
            manual.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            manual.ColumnStyles.Add(new ColumnStyle(SizeType.Absolute, 104));
            manual.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            manual.BackColor = UiColors.Bg;
            Label ml = new Label();
            ml.Text = "手动输入键名：";
            ml.Dock = DockStyle.Fill;
            ml.TextAlign = ContentAlignment.MiddleLeft;
            ml.ForeColor = UiColors.Muted;
            manual.Controls.Add(ml, 0, 0);
            TextBox tb = new TextBox();
            tb.Dock = DockStyle.Fill;
            tb.BackColor = UiColors.Panel2;
            tb.ForeColor = UiColors.Text;
            tb.BorderStyle = BorderStyle.FixedSingle;
            tb.Margin = new Padding(0, 8, 6, 8);
            manual.Controls.Add(tb, 1, 0);
            Button bManual = MakeSmallButton("使用此键名");
            bManual.Dock = DockStyle.Fill;
            bManual.Margin = new Padding(0, 5, 0, 7);
            bManual.Click += delegate(object s, EventArgs e)
            {
                string c;
                if (!KeyNames.TryCanonical(tb.Text, out c))
                {
                    MessageBox.Show(this, "无法识别键名。\n可用的例子：Space、Tab、C、Mouse4、WheelUp、NumAdd、Semicolon、F13。", "键名无效", MessageBoxButtons.OK, MessageBoxIcon.Warning);
                    return;
                }
                box.SetKey(c);
                box.Focus();
            };
            manual.Controls.Add(bManual, 2, 0);
            root.Controls.Add(manual, 0, 3);

            Panel scopePanel = new Panel();
            scopePanel.Dock = DockStyle.Fill;
            scopePanel.BackColor = UiColors.Bg;
            if (showScope)
            {
                Label sl = new Label();
                sl.Text = "修改范围（会把旧键 " + oldKey + " 替换成新键）：";
                sl.Location = new Point(0, 0);
                sl.AutoSize = true;
                sl.ForeColor = UiColors.Muted;
                scopePanel.Controls.Add(sl);
                rbSingle = new RadioButton();
                rbSingle.Text = "只改当前这一条";
                rbSingle.Location = new Point(0, 26);
                rbSingle.AutoSize = true;
                rbSingle.Checked = true;
                rbSingle.ForeColor = UiColors.Text;
                rbSingle.BackColor = UiColors.Bg;
                scopePanel.Controls.Add(rbSingle);
                rbSection = new RadioButton();
                rbSection.Text = "改本分区内所有 " + oldKey + " 的绑定（" + sectionCount + " 条）";
                rbSection.Location = new Point(220, 26);
                rbSection.AutoSize = true;
                rbSection.ForeColor = UiColors.Text;
                rbSection.BackColor = UiColors.Bg;
                scopePanel.Controls.Add(rbSection);
                rbAll = new RadioButton();
                rbAll.Text = "改整个文件里所有 " + oldKey + " 的绑定（" + allCount + " 条）";
                rbAll.Location = new Point(0, 58);
                rbAll.AutoSize = true;
                rbAll.ForeColor = UiColors.Text;
                rbAll.BackColor = UiColors.Bg;
                scopePanel.Controls.Add(rbAll);
            }
            else
            {
                Label tip = new Label();
                tip.Text = "提示：按 Esc 会被当作按键绑定；要取消请点「取消」按钮。";
                tip.Dock = DockStyle.Fill;
                tip.TextAlign = ContentAlignment.MiddleLeft;
                tip.ForeColor = UiColors.Muted;
                scopePanel.Controls.Add(tip);
            }
            root.Controls.Add(scopePanel, 0, 4);

            FlowLayoutPanel bottom = new FlowLayoutPanel();
            bottom.Dock = DockStyle.Fill;
            bottom.FlowDirection = FlowDirection.RightToLeft;
            bottom.WrapContents = false;
            bottom.BackColor = UiColors.Bg;
            btnCancel = MakeDialogButton("取消", false);
            btnCancel.Click += delegate(object s, EventArgs e) { DialogResult = DialogResult.Cancel; };
            bottom.Controls.Add(btnCancel);
            btnOk = MakeDialogButton("确定应用", true);
            btnOk.Enabled = false;
            btnOk.Click += delegate(object s, EventArgs e)
            {
                if (selectedKey == null) return;
                DialogResult = DialogResult.OK;
            };
            bottom.Controls.Add(btnOk);
            if (showScope)
            {
                Label tip2 = new Label();
                tip2.Text = "Esc 会被当作按键；取消请点「取消」";
                tip2.AutoSize = true;
                tip2.ForeColor = UiColors.Muted;
                tip2.Margin = new Padding(0, 10, 12, 0);
                bottom.Controls.Add(tip2);
            }
            root.Controls.Add(bottom, 0, 5);

            Controls.Add(root);
            Shown += delegate(object s, EventArgs e) { box.Focus(); };
        }

        private Button MakeSmallButton(string text)
        {
            Button b = new Button();
            b.Text = text;
            b.AutoSize = true;
            b.Height = 30;
            b.MinimumSize = new Size(96, 30);
            b.FlatStyle = FlatStyle.Flat;
            b.BackColor = UiColors.Panel2;
            b.ForeColor = UiColors.Text;
            b.Font = new Font(UiColors.UiFont, 9f);
            b.FlatAppearance.BorderSize = 1;
            b.FlatAppearance.BorderColor = UiColors.Stroke;
            b.FlatAppearance.MouseOverBackColor = Color.FromArgb(56, 45, 78);
            b.Cursor = Cursors.Hand;
            b.TabStop = false;
            return b;
        }

        private Button MakeDialogButton(string text, bool primary)
        {
            Button b = new Button();
            b.Text = text;
            b.Width = primary ? 124 : 92;
            b.Height = 36;
            b.FlatStyle = FlatStyle.Flat;
            b.Font = new Font(UiColors.UiFont, 9.5f, primary ? FontStyle.Bold : FontStyle.Regular);
            b.Cursor = Cursors.Hand;
            b.TabStop = false;
            if (primary)
            {
                b.BackColor = UiColors.AccentStrong;
                b.ForeColor = Color.White;
                b.FlatAppearance.BorderSize = 0;
                b.FlatAppearance.MouseOverBackColor = Color.FromArgb(147, 86, 255);
            }
            else
            {
                b.BackColor = UiColors.Panel2;
                b.ForeColor = UiColors.Text;
                b.FlatAppearance.BorderSize = 1;
                b.FlatAppearance.BorderColor = UiColors.Stroke;
                b.FlatAppearance.MouseOverBackColor = Color.FromArgb(56, 45, 78);
            }
            b.EnabledChanged += delegate
            {
                if (!b.Enabled)
                {
                    b.BackColor = Color.FromArgb(58, 43, 84);
                    b.ForeColor = Color.FromArgb(132, 118, 156);
                }
                else if (primary)
                {
                    b.BackColor = UiColors.AccentStrong;
                    b.ForeColor = Color.White;
                }
                else
                {
                    b.BackColor = UiColors.Panel2;
                    b.ForeColor = UiColors.Text;
                }
            };
            return b;
        }
    }

    internal class BufferedDGV : DataGridView
    {
        public BufferedDGV()
        {
            DoubleBuffered = true;
        }
    }

    internal class DarkTabControl : TabControl
    {
        public DarkTabControl()
        {
            Appearance = TabAppearance.FlatButtons;
            DrawMode = TabDrawMode.OwnerDrawFixed;
            SizeMode = TabSizeMode.Fixed;
            ItemSize = new Size(168, 38);
            Font = new Font(UiColors.UiFont, 10f, FontStyle.Bold);
            Padding = new Point(14, 6);
        }

        protected override void OnDrawItem(DrawItemEventArgs e)
        {
            Rectangle r = GetTabRect(e.Index);
            bool selected = e.Index == SelectedIndex;
            using (SolidBrush b = new SolidBrush(selected ? Color.FromArgb(54, 38, 78) : Color.FromArgb(26, 22, 38)))
            {
                e.Graphics.FillRectangle(b, r);
            }
            if (selected)
            {
                using (SolidBrush b = new SolidBrush(UiColors.Accent))
                {
                    e.Graphics.FillRectangle(b, new Rectangle(r.Left + 10, r.Bottom - 3, r.Width - 20, 3));
                }
            }
            Color tc = selected ? Color.White : UiColors.Muted;
            TextRenderer.DrawText(e.Graphics, TabPages[e.Index].Text, Font, r, tc,
                TextFormatFlags.HorizontalCenter | TextFormatFlags.VerticalCenter | TextFormatFlags.EndEllipsis);
        }
    }

    internal class SectionItem
    {
        public string Raw;
        public string Display;
        public override string ToString() { return Display; }
    }

    internal class MainForm : Form
    {
        [DllImport("user32.dll", CharSet = CharSet.Unicode)]
        private static extern IntPtr SendMessage(IntPtr hWnd, int msg, IntPtr wParam, string lParam);
        private const int EM_SETCUEBANNER = 0x1501;

        private string initialPath;
        private IniDoc doc;
        private List<BindingLine> allBindings = new List<BindingLine>();
        private List<CommonRow> commonRows = new List<CommonRow>();
        private bool dirty;
        private int changeCount;
        private bool editedNative;
        private string baseStatus = "";

        private Label lblPath;
        private Label lblStatus;
        private Label lblCommonCount;
        private Label lblAllCount;
        private Label lblDetailCommon;
        private Label lblDetailAll;
        private TextBox txtCommonSearch;
        private TextBox txtAllSearch;
        private ComboBox cboSection;
        private BufferedDGV dgvCommon;
        private BufferedDGV dgvAll;
        private Button btnSave;
        private Button btnUndo;
        private Button btnChoose;
        private Button btnReload;
        private Button btnOpenDir;
        private Button btnEditCommon;
        private Button btnEditAll;
        private Button btnOpenIni;
        private Panel pageCommon;
        private Panel pageAll;
        private Button btnTabCommon;
        private Button btnTabAll;
        private int activeTab;
        private bool loadingUi;

        public MainForm(string path)
        {
            initialPath = path;
            BuildUi();
            LoadPath(initialPath);
        }

        private Button MakeButton(string text, bool primary, int width)
        {
            Button b = new Button();
            b.Text = text;
            b.Width = width;
            b.Height = 34;
            b.FlatStyle = FlatStyle.Flat;
            b.Font = new Font(UiColors.UiFont, 9.5f, primary ? FontStyle.Bold : FontStyle.Regular);
            b.Cursor = Cursors.Hand;
            b.UseVisualStyleBackColor = false;
            if (primary)
            {
                b.BackColor = UiColors.AccentStrong;
                b.ForeColor = Color.White;
                b.FlatAppearance.BorderSize = 0;
                b.FlatAppearance.MouseOverBackColor = Color.FromArgb(147, 86, 255);
                b.FlatAppearance.MouseDownBackColor = Color.FromArgb(102, 45, 200);
            }
            else
            {
                b.BackColor = UiColors.Panel2;
                b.ForeColor = UiColors.Text;
                b.FlatAppearance.BorderSize = 1;
                b.FlatAppearance.BorderColor = UiColors.Stroke;
                b.FlatAppearance.MouseOverBackColor = Color.FromArgb(55, 45, 77);
                b.FlatAppearance.MouseDownBackColor = Color.FromArgb(44, 36, 62);
            }
            b.EnabledChanged += delegate
            {
                if (!b.Enabled)
                {
                    b.BackColor = Color.FromArgb(43, 34, 60);
                    b.ForeColor = Color.FromArgb(126, 114, 146);
                }
                else if (primary)
                {
                    b.BackColor = UiColors.AccentStrong;
                    b.ForeColor = Color.White;
                }
                else
                {
                    b.BackColor = UiColors.Panel2;
                    b.ForeColor = UiColors.Text;
                }
            };
            return b;
        }

        private Button MakeTabButton(string text)
        {
            Button b = new Button();
            b.Text = text;
            b.Size = new Size(166, 38);
            b.FlatStyle = FlatStyle.Flat;
            b.FlatAppearance.BorderSize = 0;
            b.Font = new Font(UiColors.UiFont, 10f, FontStyle.Bold);
            b.Cursor = Cursors.Hand;
            b.TabStop = false;
            b.UseVisualStyleBackColor = false;
            return b;
        }

        private void StyleTabButton(Button b, bool active)
        {
            b.BackColor = active ? Color.FromArgb(56, 40, 82) : Color.FromArgb(25, 21, 36);
            b.ForeColor = active ? Color.White : UiColors.Muted;
            b.FlatAppearance.MouseOverBackColor = active ? Color.FromArgb(64, 46, 92) : Color.FromArgb(36, 29, 52);
            b.FlatAppearance.MouseDownBackColor = active ? Color.FromArgb(64, 46, 92) : Color.FromArgb(36, 29, 52);
        }

        private void SwitchTab(int index)
        {
            activeTab = index;
            if (pageCommon != null) pageCommon.Visible = index == 0;
            if (pageAll != null) pageAll.Visible = index == 1;
            StyleTabButton(btnTabCommon, index == 0);
            StyleTabButton(btnTabAll, index == 1);
        }

        private void SetCue(TextBox tb, string text)
        {
            tb.HandleCreated += delegate
            {
                SendMessage(tb.Handle, EM_SETCUEBANNER, new IntPtr(1), text);
            };
            if (tb.IsHandleCreated)
            {
                SendMessage(tb.Handle, EM_SETCUEBANNER, new IntPtr(1), text);
            }
        }

        private TextBox MakeSearchBox(string cue)
        {
            TextBox tb = new TextBox();
            tb.Width = 280;
            tb.Height = 30;
            tb.BackColor = Color.FromArgb(33, 27, 48);
            tb.ForeColor = UiColors.Text;
            tb.BorderStyle = BorderStyle.FixedSingle;
            tb.Font = new Font(UiColors.UiFont, 9.5f);
            tb.Margin = new Padding(0, 5, 10, 5);
            SetCue(tb, cue);
            return tb;
        }

        private void StyleGrid(BufferedDGV g)
        {
            g.BackgroundColor = Color.FromArgb(23, 19, 34);
            g.BorderStyle = BorderStyle.None;
            g.CellBorderStyle = DataGridViewCellBorderStyle.SingleHorizontal;
            g.GridColor = Color.FromArgb(48, 42, 64);
            g.EnableHeadersVisualStyles = false;
            g.ColumnHeadersBorderStyle = DataGridViewHeaderBorderStyle.None;
            g.ColumnHeadersDefaultCellStyle.BackColor = Color.FromArgb(40, 32, 57);
            g.ColumnHeadersDefaultCellStyle.ForeColor = Color.FromArgb(212, 198, 236);
            g.ColumnHeadersDefaultCellStyle.Font = new Font(UiColors.UiFont, 9.5f, FontStyle.Bold);
            g.ColumnHeadersDefaultCellStyle.SelectionBackColor = Color.FromArgb(40, 32, 57);
            g.ColumnHeadersHeight = 38;
            g.ColumnHeadersHeightSizeMode = DataGridViewColumnHeadersHeightSizeMode.DisableResizing;
            g.DefaultCellStyle.BackColor = Color.FromArgb(26, 22, 38);
            g.DefaultCellStyle.ForeColor = UiColors.Text;
            g.DefaultCellStyle.SelectionBackColor = Color.FromArgb(78, 46, 114);
            g.DefaultCellStyle.SelectionForeColor = Color.White;
            g.DefaultCellStyle.Font = new Font(UiColors.UiFont, 9.5f);
            g.DefaultCellStyle.WrapMode = DataGridViewTriState.False;
            g.RowTemplate.Height = 36;
            g.RowHeadersVisible = false;
            g.AllowUserToAddRows = false;
            g.AllowUserToDeleteRows = false;
            g.AllowUserToResizeRows = false;
            g.AllowUserToResizeColumns = false;
            g.MultiSelect = false;
            g.ReadOnly = true;
            g.SelectionMode = DataGridViewSelectionMode.FullRowSelect;
            g.AutoSizeColumnsMode = DataGridViewAutoSizeColumnsMode.Fill;
            g.ScrollBars = ScrollBars.Vertical;
            g.StandardTab = true;
        }

        private void BuildUi()
        {
            Text = "TrueKeys 改键工具（中文版）";
            Font = new Font(UiColors.UiFont, 9.5f);
            BackColor = UiColors.Bg;
            ForeColor = UiColors.Text;
            StartPosition = FormStartPosition.CenterScreen;
            ClientSize = new Size(1180, 790);
            MinimumSize = new Size(1000, 660);

            TableLayoutPanel root = new TableLayoutPanel();
            root.Dock = DockStyle.Fill;
            root.ColumnCount = 1;
            root.RowCount = 4;
            root.BackColor = UiColors.Bg;
            root.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            root.RowStyles.Add(new RowStyle(SizeType.Absolute, 104));
            root.RowStyles.Add(new RowStyle(SizeType.Absolute, 38));
            root.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            root.RowStyles.Add(new RowStyle(SizeType.Absolute, 64));

            // Header
            Panel header = new Panel();
            header.Dock = DockStyle.Fill;
            header.BackColor = Color.FromArgb(28, 23, 41);
            header.Margin = new Padding(0);
            header.Padding = new Padding(22, 8, 18, 6);

            TableLayoutPanel ht = new TableLayoutPanel();
            ht.Dock = DockStyle.Fill;
            ht.ColumnCount = 2;
            ht.RowCount = 2;
            ht.BackColor = Color.Transparent;
            ht.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            ht.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            ht.RowStyles.Add(new RowStyle(SizeType.Absolute, 60));
            ht.RowStyles.Add(new RowStyle(SizeType.Absolute, 26));

            Panel titlePanel = new Panel();
            titlePanel.Dock = DockStyle.Fill;
            titlePanel.BackColor = Color.Transparent;
            Label title = new Label();
            title.Text = "TrueKeys 原生键鼠 · 改键工具";
            title.Font = new Font(UiColors.UiFont, 17f, FontStyle.Bold);
            title.ForeColor = UiColors.Accent;
            title.AutoSize = true;
            title.Location = new Point(0, 2);
            Label subtitle = new Label();
            subtitle.Text = "可视化修改游戏目录下的 truekeys.ini · 保存自动备份 · 常用改键 / 全部高级绑定";
            subtitle.ForeColor = UiColors.Muted;
            subtitle.Font = new Font(UiColors.UiFont, 9f);
            subtitle.AutoSize = true;
            subtitle.Location = new Point(2, 37);
            titlePanel.Controls.Add(subtitle);
            titlePanel.Controls.Add(title);
            ht.Controls.Add(titlePanel, 0, 0);

            FlowLayoutPanel headerButtons = new FlowLayoutPanel();
            headerButtons.AutoSize = true;
            headerButtons.WrapContents = false;
            headerButtons.FlowDirection = FlowDirection.LeftToRight;
            headerButtons.Anchor = AnchorStyles.Top | AnchorStyles.Right;
            headerButtons.BackColor = Color.Transparent;
            headerButtons.Margin = new Padding(0, 6, 0, 0);
            btnChoose = MakeButton("选择配置", false, 98);
            btnOpenDir = MakeButton("打开目录", false, 90);
            btnReload = MakeButton("重新载入", false, 94);
            btnChoose.Margin = new Padding(6, 0, 0, 0);
            btnOpenDir.Margin = new Padding(8, 0, 0, 0);
            btnReload.Margin = new Padding(8, 0, 0, 0);
            headerButtons.Controls.Add(btnChoose);
            headerButtons.Controls.Add(btnOpenDir);
            headerButtons.Controls.Add(btnReload);
            ht.Controls.Add(headerButtons, 1, 0);

            lblPath = new Label();
            lblPath.Dock = DockStyle.Fill;
            lblPath.TextAlign = ContentAlignment.MiddleLeft;
            lblPath.ForeColor = UiColors.Muted;
            lblPath.Font = new Font(UiColors.UiFont, 9f);
            lblPath.AutoEllipsis = true;
            lblPath.Text = "";
            ht.Controls.Add(lblPath, 0, 1);
            ht.SetColumnSpan(lblPath, 2);
            header.Controls.Add(ht);
            root.Controls.Add(header, 0, 0);

            // Info strip
            Panel infoPanel = new Panel();
            infoPanel.Dock = DockStyle.Fill;
            infoPanel.BackColor = Color.FromArgb(42, 33, 59);
            infoPanel.Margin = new Padding(0);
            Panel bar = new Panel();
            bar.Dock = DockStyle.Left;
            bar.Width = 5;
            bar.BackColor = UiColors.Accent;
            Label info = new Label();
            info.Dock = DockStyle.Fill;
            info.TextAlign = ContentAlignment.MiddleLeft;
            info.Padding = new Padding(16, 0, 12, 0);
            info.ForeColor = UiColors.Warning;
            info.Text = "提示：修改 [native] 段后需完全退出游戏再启动才会生效；其他段落保存后约 1 秒热生效。保存前会自动备份，右键误改可撤销。";
            info.AutoEllipsis = true;
            infoPanel.Controls.Add(info);
            infoPanel.Controls.Add(bar);
            root.Controls.Add(infoPanel, 0, 1);

            // Tabs host (custom flat tabs to keep the dark theme clean)
            Panel tabHost = new Panel();
            tabHost.Dock = DockStyle.Fill;
            tabHost.BackColor = UiColors.Bg;
            tabHost.Padding = new Padding(16, 10, 16, 8);
            TableLayoutPanel tabLayout = new TableLayoutPanel();
            tabLayout.Dock = DockStyle.Fill;
            tabLayout.ColumnCount = 1;
            tabLayout.RowCount = 2;
            tabLayout.BackColor = UiColors.Bg;
            tabLayout.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            tabLayout.RowStyles.Add(new RowStyle(SizeType.Absolute, 44));
            tabLayout.RowStyles.Add(new RowStyle(SizeType.Percent, 100));

            Panel tabBar = new Panel();
            tabBar.Dock = DockStyle.Fill;
            tabBar.BackColor = UiColors.Bg;
            btnTabCommon = MakeTabButton("常用改键");
            btnTabCommon.Location = new Point(0, 4);
            btnTabCommon.Click += delegate { SwitchTab(0); };
            btnTabAll = MakeTabButton("全部绑定（高级）");
            btnTabAll.Location = new Point(172, 4);
            btnTabAll.Click += delegate { SwitchTab(1); };
            tabBar.Controls.Add(btnTabCommon);
            tabBar.Controls.Add(btnTabAll);
            tabLayout.Controls.Add(tabBar, 0, 0);

            Panel pageHost = new Panel();
            pageHost.Dock = DockStyle.Fill;
            pageHost.BackColor = UiColors.Bg;
            pageCommon = new Panel();
            pageCommon.Dock = DockStyle.Fill;
            pageCommon.BackColor = UiColors.Bg;
            pageCommon.Padding = new Padding(0, 6, 0, 0);
            BuildCommonPage(pageCommon);
            pageHost.Controls.Add(pageCommon);
            pageAll = new Panel();
            pageAll.Dock = DockStyle.Fill;
            pageAll.BackColor = UiColors.Bg;
            pageAll.Padding = new Padding(0, 6, 0, 0);
            pageAll.Visible = false;
            BuildAllPage(pageAll);
            pageHost.Controls.Add(pageAll);
            tabLayout.Controls.Add(pageHost, 0, 1);
            tabHost.Controls.Add(tabLayout);
            root.Controls.Add(tabHost, 0, 2);
            activeTab = 0;
            StyleTabButton(btnTabCommon, true);
            StyleTabButton(btnTabAll, false);

            // Bottom bar
            Panel bottom = new Panel();
            bottom.Dock = DockStyle.Fill;
            bottom.BackColor = UiColors.BgDeep;
            bottom.Margin = new Padding(0);
            bottom.Padding = new Padding(20, 12, 18, 12);
            TableLayoutPanel bt = new TableLayoutPanel();
            bt.Dock = DockStyle.Fill;
            bt.ColumnCount = 2;
            bt.RowCount = 1;
            bt.BackColor = Color.Transparent;
            bt.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            bt.ColumnStyles.Add(new ColumnStyle(SizeType.AutoSize));
            bt.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            lblStatus = new Label();
            lblStatus.Dock = DockStyle.Fill;
            lblStatus.TextAlign = ContentAlignment.MiddleLeft;
            lblStatus.ForeColor = UiColors.Muted;
            lblStatus.AutoEllipsis = true;
            bt.Controls.Add(lblStatus, 0, 0);
            FlowLayoutPanel bts = new FlowLayoutPanel();
            bts.AutoSize = true;
            bts.WrapContents = false;
            bts.FlowDirection = FlowDirection.LeftToRight;
            bts.BackColor = Color.Transparent;
            bts.Anchor = AnchorStyles.Right;
            btnOpenIni = MakeButton("打开 INI 文本", false, 116);
            btnUndo = MakeButton("撤销修改", false, 94);
            btnSave = MakeButton("保存修改", true, 128);
            btnOpenIni.Margin = new Padding(0, 0, 8, 0);
            btnUndo.Margin = new Padding(0, 0, 8, 0);
            btnSave.Margin = new Padding(0);
            bts.Controls.Add(btnOpenIni);
            bts.Controls.Add(btnUndo);
            bts.Controls.Add(btnSave);
            bt.Controls.Add(bts, 1, 0);
            bottom.Controls.Add(bt);
            root.Controls.Add(bottom, 0, 3);

            Controls.Add(root);

            btnChoose.Click += delegate { ChooseFile(); };
            btnReload.Click += delegate { if (ConfirmDiscard()) LoadPath(initialPath); };
            btnOpenDir.Click += delegate { OpenContainingFolder(); };
            btnOpenIni.Click += delegate { OpenInNotepad(); };
            btnSave.Click += delegate { SaveChanges(); };
            btnUndo.Click += delegate { if (dirty && ConfirmDiscard()) LoadPath(initialPath); };
            btnEditCommon.Click += delegate { EditSelectedCommon(); };
            btnEditAll.Click += delegate { EditSelectedAdvanced(); };

            FormClosing += delegate(object s, FormClosingEventArgs e)
            {
                if (dirty)
                {
                    DialogResult r = MessageBox.Show(this, "当前还有未保存的修改，确定退出吗？", "TrueKeys 改键工具", MessageBoxButtons.YesNo, MessageBoxIcon.Warning);
                    if (r != DialogResult.Yes) e.Cancel = true;
                }
            };
            AllowDrop = true;
            DragEnter += delegate(object s, DragEventArgs e)
            {
                if (e.Data.GetDataPresent(DataFormats.FileDrop)) e.Effect = DragDropEffects.Copy;
            };
            DragDrop += delegate(object s, DragEventArgs e)
            {
                string[] files = e.Data.GetData(DataFormats.FileDrop) as string[];
                if (files != null && files.Length > 0 && File.Exists(files[0]))
                {
                    if (ConfirmDiscard()) LoadPath(files[0]);
                }
            };
        }

        private void BuildCommonPage(Control page)
        {
            TableLayoutPanel t = new TableLayoutPanel();
            t.Dock = DockStyle.Fill;
            t.ColumnCount = 1;
            t.RowCount = 3;
            t.BackColor = UiColors.Bg;
            t.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            t.RowStyles.Add(new RowStyle(SizeType.Absolute, 44));
            t.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            t.RowStyles.Add(new RowStyle(SizeType.Absolute, 50));

            TableLayoutPanel top = new TableLayoutPanel();
            top.Dock = DockStyle.Fill;
            top.ColumnCount = 1;
            top.RowCount = 1;
            top.BackColor = UiColors.Bg;
            top.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            top.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            FlowLayoutPanel left = new FlowLayoutPanel();
            left.Dock = DockStyle.Fill;
            left.WrapContents = false;
            left.FlowDirection = FlowDirection.LeftToRight;
            left.BackColor = UiColors.Bg;
            Label sl = new Label();
            sl.Text = "搜索：";
            sl.AutoSize = true;
            sl.ForeColor = UiColors.Muted;
            sl.Margin = new Padding(0, 9, 4, 0);
            left.Controls.Add(sl);
            txtCommonSearch = MakeSearchBox("搜索：跳跃 / Mouse2 / 说明");
            txtCommonSearch.Width = 330;
            left.Controls.Add(txtCommonSearch);
            btnEditCommon = MakeButton("修改选中按键…", true, 150);
            btnEditCommon.Margin = new Padding(2, 4, 0, 4);
            left.Controls.Add(btnEditCommon);
            lblCommonCount = new Label();
            lblCommonCount.AutoSize = true;
            lblCommonCount.ForeColor = UiColors.Muted;
            lblCommonCount.Margin = new Padding(16, 10, 0, 0);
            lblCommonCount.Text = "";
            left.Controls.Add(lblCommonCount);
            top.Controls.Add(left, 0, 0);
            t.Controls.Add(top, 0, 0);

            dgvCommon = new BufferedDGV();
            StyleGrid(dgvCommon);
            dgvCommon.Dock = DockStyle.Fill;
            dgvCommon.SelectionMode = DataGridViewSelectionMode.FullRowSelect;
            DataGridViewTextBoxColumn c1 = new DataGridViewTextBoxColumn();
            c1.Name = "colTitle";
            c1.HeaderText = "动作（中文）";
            c1.FillWeight = 26;
            c1.ReadOnly = true;
            c1.SortMode = DataGridViewColumnSortMode.NotSortable;
            DataGridViewTextBoxColumn c2 = new DataGridViewTextBoxColumn();
            c2.Name = "colKey";
            c2.HeaderText = "当前按键";
            c2.FillWeight = 28;
            c2.ReadOnly = true;
            c2.SortMode = DataGridViewColumnSortMode.NotSortable;
            DataGridViewTextBoxColumn c3 = new DataGridViewTextBoxColumn();
            c3.Name = "colHint";
            c3.HeaderText = "说明";
            c3.FillWeight = 46;
            c3.ReadOnly = true;
            c3.SortMode = DataGridViewColumnSortMode.NotSortable;
            dgvCommon.Columns.Add(c1);
            dgvCommon.Columns.Add(c2);
            dgvCommon.Columns.Add(c3);
            t.Controls.Add(dgvCommon, 0, 1);

            lblDetailCommon = new Label();
            lblDetailCommon.Dock = DockStyle.Fill;
            lblDetailCommon.TextAlign = ContentAlignment.MiddleLeft;
            lblDetailCommon.ForeColor = UiColors.Muted;
            lblDetailCommon.AutoEllipsis = true;
            lblDetailCommon.Padding = new Padding(2, 0, 2, 0);
            lblDetailCommon.Text = "选择一行后点击「修改选中按键…」；也可以直接双击那一行。";
            t.Controls.Add(lblDetailCommon, 0, 2);

            page.Controls.Add(t);
            txtCommonSearch.TextChanged += delegate { PopulateCommon(); };
            dgvCommon.SelectionChanged += delegate { UpdateCommonDetail(); };
            dgvCommon.CellDoubleClick += delegate(object s, DataGridViewCellEventArgs e)
            {
                if (e.RowIndex >= 0) EditSelectedCommon();
            };
        }

        private void BuildAllPage(Control page)
        {
            TableLayoutPanel t = new TableLayoutPanel();
            t.Dock = DockStyle.Fill;
            t.ColumnCount = 1;
            t.RowCount = 3;
            t.BackColor = UiColors.Bg;
            t.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            t.RowStyles.Add(new RowStyle(SizeType.Absolute, 44));
            t.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            t.RowStyles.Add(new RowStyle(SizeType.Absolute, 58));

            TableLayoutPanel top = new TableLayoutPanel();
            top.Dock = DockStyle.Fill;
            top.ColumnCount = 1;
            top.RowCount = 1;
            top.BackColor = UiColors.Bg;
            top.ColumnStyles.Add(new ColumnStyle(SizeType.Percent, 100));
            top.RowStyles.Add(new RowStyle(SizeType.Percent, 100));
            FlowLayoutPanel left = new FlowLayoutPanel();
            left.Dock = DockStyle.Fill;
            left.WrapContents = false;
            left.FlowDirection = FlowDirection.LeftToRight;
            left.BackColor = UiColors.Bg;
            Label sl = new Label();
            sl.Text = "分区：";
            sl.AutoSize = true;
            sl.ForeColor = UiColors.Muted;
            sl.Margin = new Padding(0, 9, 4, 0);
            left.Controls.Add(sl);
            cboSection = new ComboBox();
            cboSection.Width = 230;
            cboSection.DropDownStyle = ComboBoxStyle.DropDownList;
            cboSection.FlatStyle = FlatStyle.Flat;
            cboSection.BackColor = Color.FromArgb(33, 27, 48);
            cboSection.ForeColor = UiColors.Text;
            cboSection.Font = new Font(UiColors.UiFont, 9.5f);
            cboSection.Margin = new Padding(0, 5, 10, 5);
            left.Controls.Add(cboSection);
            Label s2 = new Label();
            s2.Text = "搜索：";
            s2.AutoSize = true;
            s2.ForeColor = UiColors.Muted;
            s2.Margin = new Padding(0, 9, 4, 0);
            left.Controls.Add(s2);
            txtAllSearch = MakeSearchBox("搜索：Space / 动作 / 原始串");
            txtAllSearch.Width = 230;
            left.Controls.Add(txtAllSearch);
            btnEditAll = MakeButton("修改选中按键…", true, 150);
            btnEditAll.Margin = new Padding(2, 4, 0, 4);
            left.Controls.Add(btnEditAll);
            lblAllCount = new Label();
            lblAllCount.AutoSize = true;
            lblAllCount.ForeColor = UiColors.Muted;
            lblAllCount.Margin = new Padding(16, 10, 0, 0);
            lblAllCount.Text = "";
            left.Controls.Add(lblAllCount);
            top.Controls.Add(left, 0, 0);
            t.Controls.Add(top, 0, 0);

            dgvAll = new BufferedDGV();
            StyleGrid(dgvAll);
            dgvAll.Dock = DockStyle.Fill;
            DataGridViewTextBoxColumn c1 = new DataGridViewTextBoxColumn();
            c1.Name = "colKey";
            c1.HeaderText = "按键";
            c1.FillWeight = 17;
            c1.ReadOnly = true;
            c1.SortMode = DataGridViewColumnSortMode.NotSortable;
            DataGridViewTextBoxColumn c2 = new DataGridViewTextBoxColumn();
            c2.Name = "colDesc";
            c2.HeaderText = "动作说明（中文）";
            c2.FillWeight = 34;
            c2.ReadOnly = true;
            c2.SortMode = DataGridViewColumnSortMode.NotSortable;
            DataGridViewTextBoxColumn c3 = new DataGridViewTextBoxColumn();
            c3.Name = "colRaw";
            c3.HeaderText = "原始动作串";
            c3.FillWeight = 42;
            c3.ReadOnly = true;
            c3.SortMode = DataGridViewColumnSortMode.NotSortable;
            DataGridViewTextBoxColumn c4 = new DataGridViewTextBoxColumn();
            c4.Name = "colLine";
            c4.HeaderText = "行";
            c4.FillWeight = 7;
            c4.ReadOnly = true;
            c4.SortMode = DataGridViewColumnSortMode.NotSortable;
            dgvAll.Columns.Add(c1);
            dgvAll.Columns.Add(c2);
            dgvAll.Columns.Add(c3);
            dgvAll.Columns.Add(c4);
            t.Controls.Add(dgvAll, 0, 1);

            lblDetailAll = new Label();
            lblDetailAll.Dock = DockStyle.Fill;
            lblDetailAll.TextAlign = ContentAlignment.MiddleLeft;
            lblDetailAll.ForeColor = UiColors.Muted;
            lblDetailAll.AutoEllipsis = true;
            lblDetailAll.Padding = new Padding(2, 0, 2, 0);
            lblDetailAll.Text = "这里列出全部分区绑定；选中一行后点击「修改选中按键…」，可只改当前行，或批量替换本分区 / 整个文件中的同键绑定。";
            t.Controls.Add(lblDetailAll, 0, 2);

            page.Controls.Add(t);
            cboSection.SelectedIndexChanged += delegate { if (!loadingUi) PopulateAll(); };
            txtAllSearch.TextChanged += delegate { if (!loadingUi) PopulateAll(); };
            dgvAll.SelectionChanged += delegate { UpdateAllDetail(); };
            dgvAll.CellDoubleClick += delegate(object s, DataGridViewCellEventArgs e)
            {
                if (e.RowIndex >= 0) EditSelectedAdvanced();
            };
        }

        private bool ConfirmDiscard()
        {
            if (!dirty) return true;
            DialogResult r = MessageBox.Show(this, "当前有未保存的修改，确定放弃这些修改吗？", "TrueKeys 改键工具", MessageBoxButtons.YesNo, MessageBoxIcon.Warning);
            return r == DialogResult.Yes;
        }

        private void LoadPath(string path)
        {
            initialPath = path;
            doc = null;
            allBindings = new List<BindingLine>();
            commonRows = new List<CommonRow>();
            dirty = false;
            changeCount = 0;
            editedNative = false;
            loadingUi = true;
            dgvCommon.Rows.Clear();
            dgvAll.Rows.Clear();
            cboSection.Items.Clear();
            loadingUi = false;
            lblPath.Text = path ?? "";
            initialPath = path;

            if (string.IsNullOrEmpty(path) || !File.Exists(path))
            {
                btnEditCommon.Enabled = false;
                btnEditAll.Enabled = false;
                btnSave.Enabled = false;
                btnUndo.Enabled = false;
                cboSection.Items.Add("（未找到配置文件）");
                cboSection.SelectedIndex = 0;
                lblDetailCommon.Text = "未找到 truekeys.ini：请先安装 TrueKeys（运行本文件夹里的「一键安装.cmd」），或点击右上角「选择配置」。";
                lblDetailAll.Text = "未找到 truekeys.ini：请先安装 TrueKeys，或点击右上角「选择配置」选择游戏目录里的 truekeys.ini。";
                lblCommonCount.Text = "0 项";
                lblAllCount.Text = "0 条";
                baseStatus = "未加载配置：请先安装 TrueKeys，或点击右上角「选择配置」。";
                lblStatus.Text = baseStatus;
                Text = "TrueKeys 改键工具（中文版）";
                return;
            }

            try
            {
                IniDoc d = new IniDoc(path);
                d.Load();
                doc = d;
                allBindings = doc.Editable;
                commonRows = CommonDefs.Build(doc);

                loadingUi = true;
                cboSection.Items.Clear();
                cboSection.Items.Add("全部分区（共 " + allBindings.Count + " 条）");
                List<string> seen = new List<string>();
                foreach (BindingLine b in allBindings)
                {
                    if (seen.Contains(b.SectionRaw)) continue;
                    seen.Add(b.SectionRaw);
                    int count = 0;
                    foreach (BindingLine x in allBindings) if (x.SectionRaw == b.SectionRaw) count++;
                    SectionItem si = new SectionItem();
                    si.Raw = b.SectionRaw;
                    si.Display = IniDoc.ChineseSection(b.SectionRaw) + " [" + b.SectionRaw + "]（" + count + "）";
                    cboSection.Items.Add(si);
                }
                cboSection.SelectedIndex = 0;
                loadingUi = false;

                btnEditCommon.Enabled = true;
                btnEditAll.Enabled = true;
                btnSave.Enabled = false;
                btnUndo.Enabled = false;
                PopulateCommon();
                PopulateAll();
                baseStatus = "已加载：常用可改键 " + commonRows.Count + " 项 · 全部分区绑定 " + allBindings.Count + " 条";
                lblStatus.Text = baseStatus;
                Text = "TrueKeys 改键工具（中文版）";
            }
            catch (Exception ex)
            {
                doc = null;
                btnEditCommon.Enabled = false;
                btnEditAll.Enabled = false;
                btnSave.Enabled = false;
                btnUndo.Enabled = false;
                MessageBox.Show(this, "读取 truekeys.ini 失败：\n" + ex.Message, "TrueKeys 改键工具", MessageBoxButtons.OK, MessageBoxIcon.Error);
                baseStatus = "读取配置失败：" + ex.Message;
                lblStatus.Text = baseStatus;
            }
        }

        private static bool ContainsText(string source, string query)
        {
            if (string.IsNullOrEmpty(query)) return true;
            if (source == null) return false;
            return source.IndexOf(query, StringComparison.OrdinalIgnoreCase) >= 0;
        }

        private void PopulateCommon()
        {
            if (dgvCommon == null) return;
            string q = txtCommonSearch.Text.Trim();
            dgvCommon.Rows.Clear();
            int shown = 0;
            foreach (CommonRow cr in commonRows)
            {
                string raw = cr.RawSummary ?? "";
                if (q.Length > 0 && !ContainsText(cr.Def.Title, q) && !ContainsText(cr.KeysDisplay, q) && !ContainsText(cr.Def.Hint, q) && !ContainsText(raw, q)) continue;
                int idx = dgvCommon.Rows.Add(cr.Def.Title, cr.KeysDisplay, cr.Def.Hint);
                DataGridViewRow row = dgvCommon.Rows[idx];
                row.Tag = cr;
                row.Cells[2].ToolTipText = cr.Def.Hint + "\n" + raw;
                shown++;
            }
            lblCommonCount.Text = "显示 " + shown + " / 共 " + commonRows.Count + " 项";
            UpdateCommonDetail();
        }

        private void PopulateAll()
        {
            if (dgvAll == null) return;
            string q = txtAllSearch.Text.Trim();
            string sec = null;
            SectionItem si = cboSection.SelectedItem as SectionItem;
            if (si != null) sec = si.Raw;
            dgvAll.Rows.Clear();
            int shown = 0;
            foreach (BindingLine b in allBindings)
            {
                if (sec != null && b.SectionRaw != sec) continue;
                if (q.Length > 0 && !ContainsText(b.Key, q) && !ContainsText(KeyNames.Pretty(b.Key), q) && !ContainsText(b.Desc, q) && !ContainsText(b.Value, q) && !ContainsText(IniDoc.ChineseSection(b.SectionRaw), q)) continue;
                int idx = dgvAll.Rows.Add(KeyNames.Pretty(b.Key), b.Desc, b.Value, (b.Index + 1).ToString());
                DataGridViewRow row = dgvAll.Rows[idx];
                row.Tag = b;
                row.Cells[2].ToolTipText = b.RawLine.Trim();
                row.Cells[1].ToolTipText = b.Desc;
                shown++;
            }
            lblAllCount.Text = "显示 " + shown + " / 共 " + allBindings.Count + " 条";
            UpdateAllDetail();
        }

        private void UpdateCommonDetail()
        {
            if (lblDetailCommon == null || dgvCommon == null) return;
            if (dgvCommon.CurrentRow == null || dgvCommon.CurrentRow.Tag == null)
            {
                lblDetailCommon.Text = "选择一行后点击「修改选中按键…」；也可以直接双击那一行。";
                return;
            }
            CommonRow cr = dgvCommon.CurrentRow.Tag as CommonRow;
            if (cr == null) return;
            lblDetailCommon.Text = cr.RawSummary;
        }

        private void UpdateAllDetail()
        {
            if (lblDetailAll == null || dgvAll == null) return;
            if (dgvAll.CurrentRow == null || dgvAll.CurrentRow.Tag == null)
            {
                lblDetailAll.Text = "选中一行后点击「修改选中按键…」；可只改当前行，或批量替换本分区 / 整个文件中的同键绑定。";
                return;
            }
            BindingLine b = dgvAll.CurrentRow.Tag as BindingLine;
            if (b == null) return;
            lblDetailAll.Text = "第 " + (b.Index + 1) + " 行 · [" + b.SectionRaw + "] · " + b.RawLine.Trim();
        }

        private void EditSelectedCommon()
        {
            if (doc == null || dgvCommon.CurrentRow == null) return;
            CommonRow cr = dgvCommon.CurrentRow.Tag as CommonRow;
            if (cr == null) return;
            BindingLine firstLine = cr.Lines[0];
            bool firstIsOption = string.Equals(firstLine.SectionBase, "options", StringComparison.OrdinalIgnoreCase) || string.Equals(firstLine.SectionBase, "mouse", StringComparison.OrdinalIgnoreCase);
            string oldKey = firstIsOption ? firstLine.ValueNoComment : firstLine.Key;
            using (CaptureForm cf = new CaptureForm(oldKey, 0, 0, false))
            {
                if (cf.ShowDialog(this) != DialogResult.OK) return;
                string newKey = cf.SelectedKey;
                if (newKey == null) return;
                bool any = false;
                foreach (BindingLine bl in cr.Lines)
                {
                    if (doc.ReplaceKeyAt(bl.Index, newKey, bl.SectionBase))
                    {
                        any = true;
                        bool isNative = string.Equals(bl.SectionBase, "native", StringComparison.OrdinalIgnoreCase);
                        if (isNative) editedNative = true;
                    }
                }
                if (!any) return;
                AfterEdits(1, "已修改常用按键：" + cr.Def.Title + " → " + KeyNames.Pretty(newKey));
            }
        }

        private void EditSelectedAdvanced()
        {
            if (doc == null || dgvAll.CurrentRow == null) return;
            BindingLine b = dgvAll.CurrentRow.Tag as BindingLine;
            if (b == null) return;
            string oldKey = b.Key;
            int sectionCount = 0;
            int allCount = 0;
            foreach (BindingLine x in allBindings)
            {
                if (string.Equals(x.Key, oldKey, StringComparison.OrdinalIgnoreCase))
                {
                    allCount++;
                    if (x.SectionRaw == b.SectionRaw) sectionCount++;
                }
            }
            bool showScope = sectionCount > 1 || allCount > 1;
            using (CaptureForm cf = new CaptureForm(oldKey, sectionCount, allCount, showScope))
            {
                if (cf.ShowDialog(this) != DialogResult.OK) return;
                string newKey = cf.SelectedKey;
                if (newKey == null) return;
                int scope = cf.SelectedScope;
                List<BindingLine> targets = new List<BindingLine>();
                foreach (BindingLine x in allBindings)
                {
                    bool match = false;
                    if (scope == 0) match = x.Index == b.Index;
                    else if (scope == 1) match = x.SectionRaw == b.SectionRaw && string.Equals(x.Key, oldKey, StringComparison.OrdinalIgnoreCase);
                    else match = string.Equals(x.Key, oldKey, StringComparison.OrdinalIgnoreCase);
                    if (match) targets.Add(x);
                }
                int changed = 0;
                foreach (BindingLine x in targets)
                {
                    if (doc.ReplaceKeyAt(x.Index, newKey, x.SectionBase))
                    {
                        changed++;
                        if (string.Equals(x.SectionBase, "native", StringComparison.OrdinalIgnoreCase)) editedNative = true;
                    }
                }
                if (changed == 0) return;
                string msg = "已修改 " + changed + " 条绑定：" + oldKey + " → " + KeyNames.Pretty(newKey);
                if (scope == 1) msg += "（本分区）";
                else if (scope == 2) msg += "（全文件）";
                AfterEdits(changed, msg);
            }
        }

        private void AfterEdits(int changedCount, string message)
        {
            doc.Rebuild();
            allBindings = doc.Editable;
            commonRows = CommonDefs.Build(doc);
            dirty = true;
            changeCount += changedCount;
            btnSave.Enabled = true;
            btnUndo.Enabled = true;
            Text = "TrueKeys 改键工具（中文版） *（未保存）";
            loadingUi = true;
            string q1 = txtCommonSearch.Text;
            string q2 = txtAllSearch.Text;
            int secIdx = cboSection.SelectedIndex;
            txtCommonSearch.Text = q1;
            txtAllSearch.Text = q2;
            loadingUi = false;
            PopulateCommon();
            PopulateAll();
            lblStatus.Text = "有 " + changeCount + " 处未保存修改 · " + message + " · 请点右下角「保存修改」";
        }

        private void SaveChanges()
        {
            if (doc == null || !dirty) return;
            try
            {
                string backup = doc.Save();
                bool wasNative = editedNative;
                dirty = false;
                changeCount = 0;
                editedNative = false;
                btnSave.Enabled = false;
                btnUndo.Enabled = false;
                Text = "TrueKeys 改键工具（中文版）";
                lblStatus.Text = baseStatus + " · 已保存";
                string lines = "已保存到 truekeys.ini。";
                if (!string.IsNullOrEmpty(backup))
                {
                    lines += "\n\n原文件备份：\n" + Path.GetFileName(backup) + "（与 truekeys.ini 在同一目录）";
                }
                lines += "\n\n";
                if (wasNative)
                {
                    lines += "你修改了 [native] 段：请完全退出游戏后重新启动，才能生效。\n其他段落（如 [foot]、[menu]）保存后约 1 秒内热生效。";
                }
                else
                {
                    lines += "本次没有改 [native] 段：保存后约 1 秒内应热生效；如果游戏里没反应，可重启游戏。";
                }
                MessageBox.Show(this, lines, "保存成功", MessageBoxButtons.OK, MessageBoxIcon.Information);
            }
            catch (Exception ex)
            {
                MessageBox.Show(this, "保存失败：\n" + ex.Message, "TrueKeys 改键工具", MessageBoxButtons.OK, MessageBoxIcon.Error);
            }
        }

        private void ChooseFile()
        {
            if (!ConfirmDiscard()) return;
            using (OpenFileDialog ofd = new OpenFileDialog())
            {
                ofd.Title = "选择游戏目录里的 truekeys.ini";
                ofd.Filter = "TrueKeys 配置 (truekeys.ini)|truekeys.ini|INI 文件 (*.ini)|*.ini|所有文件 (*.*)|*.*";
                ofd.CheckFileExists = true;
                if (!string.IsNullOrEmpty(initialPath))
                {
                    string dir = Path.GetDirectoryName(initialPath);
                    if (!string.IsNullOrEmpty(dir) && Directory.Exists(dir)) ofd.InitialDirectory = dir;
                }
                if (ofd.ShowDialog(this) == DialogResult.OK)
                {
                    LoadPath(ofd.FileName);
                }
            }
        }

        private void OpenContainingFolder()
        {
            try
            {
                if (!string.IsNullOrEmpty(initialPath) && File.Exists(initialPath))
                {
                    Process.Start("explorer.exe", "/select,\"" + initialPath + "\"");
                }
                else
                {
                    string dir = Path.GetDirectoryName(Application.ExecutablePath);
                    if (!string.IsNullOrEmpty(dir)) Process.Start("explorer.exe", "\"" + dir + "\"");
                }
            }
            catch (Exception ex)
            {
                MessageBox.Show(this, "无法打开文件夹：\n" + ex.Message, "TrueKeys 改键工具", MessageBoxButtons.OK, MessageBoxIcon.Warning);
            }
        }

        private void OpenInNotepad()
        {
            if (doc == null || string.IsNullOrEmpty(initialPath) || !File.Exists(initialPath))
            {
                MessageBox.Show(this, "还没有加载 truekeys.ini。", "TrueKeys 改键工具", MessageBoxButtons.OK, MessageBoxIcon.Information);
                return;
            }
            try
            {
                Process.Start("notepad.exe", "\"" + initialPath + "\"");
                lblStatus.Text = "已用记事本打开 truekeys.ini：在记事本里改完并保存后，请点右上角「重新载入」刷新本工具。";
            }
            catch (Exception ex)
            {
                MessageBox.Show(this, "无法打开记事本：\n" + ex.Message, "TrueKeys 改键工具", MessageBoxButtons.OK, MessageBoxIcon.Warning);
            }
        }
    }

    internal static class Program
    {
        [STAThread]
        private static int Main(string[] args)
        {
            if (args.Length > 0 && args[0] == "--selftest")
            {
                return SelfTest(args.Length > 1 ? args[1] : null, args.Length > 2 ? args[2] : null);
            }
            if (args.Length > 0 && args[0] == "--capturetest")
            {
                Application.EnableVisualStyles();
                Application.SetCompatibleTextRenderingDefault(false);
                bool showScope = args.Length < 2 || args[1] != "simple";
                Application.Run(new CaptureForm("Space", 5, 20, showScope));
                return 0;
            }
            Application.EnableVisualStyles();
            Application.SetCompatibleTextRenderingDefault(false);
            string path = DetectIniPath(args);
            Application.Run(new MainForm(path));
            return 0;
        }

        private static string DetectIniPath(string[] args)
        {
            string explicitPath = null;
            for (int i = 0; i < args.Length; i++)
            {
                if (args[i] == "--ini" && i + 1 < args.Length)
                {
                    explicitPath = args[i + 1];
                    break;
                }
            }
            if (!string.IsNullOrEmpty(explicitPath))
            {
                if (Directory.Exists(explicitPath)) return Path.Combine(explicitPath, "truekeys.ini");
                return explicitPath;
            }

            string exeDir = AppDomain.CurrentDomain.BaseDirectory.TrimEnd('\\', '/');
            List<string> dirs = new List<string>();
            string cur = exeDir;
            for (int depth = 0; depth < 4 && !string.IsNullOrEmpty(cur); depth++)
            {
                if (!dirs.Contains(cur)) dirs.Add(cur);
                DirectoryInfo parent = Directory.GetParent(cur);
                if (parent == null) break;
                cur = parent.FullName;
            }

            // 1) any ancestor with truekeys.ini directly in it
            foreach (string d in dirs)
            {
                string p = Path.Combine(d, "truekeys.ini");
                if (File.Exists(p)) return p;
            }
            // 2) game-dir.txt in exe dir or parent (launcher root)
            string fallback = null;
            foreach (string d in dirs)
            {
                string gdFile = Path.Combine(d, "game-dir.txt");
                if (File.Exists(gdFile))
                {
                    try
                    {
                        string[] lines = File.ReadAllLines(gdFile);
                        foreach (string line in lines)
                        {
                            string gd = line.Trim().Trim('"');
                            if (gd.Length == 0) continue;
                            string ini = Directory.Exists(gd) ? Path.Combine(gd, "truekeys.ini") : Path.Combine(gd, "truekeys.ini");
                            if (File.Exists(ini)) return ini;
                            if (fallback == null) fallback = ini;
                        }
                    }
                    catch { }
                }
            }
            if (fallback != null) return fallback;
            return Path.Combine(exeDir, "truekeys.ini");
        }

        private static int SelfTest(string srcIni, string workDir)
        {
            string log = Path.Combine(Path.GetTempPath(), "truekeys_editor_selftest.txt");
            StringBuilder sb = new StringBuilder();
            try
            {
                if (string.IsNullOrEmpty(srcIni) || !File.Exists(srcIni)) throw new Exception("source truekeys.ini missing");
                string dir = string.IsNullOrEmpty(workDir) ? Path.Combine(Path.GetTempPath(), "tkselftest") : workDir;
                Directory.CreateDirectory(dir);
                string tmpIni = Path.Combine(dir, "truekeys.ini");
                File.Copy(srcIni, tmpIni, true);

                IniDoc d = new IniDoc(tmpIni);
                d.Load();
                sb.AppendLine("editable=" + d.Editable.Count);
                if (d.Editable.Count < 100) throw new Exception("editable binding count too small");

                BindingLine jump = d.FindLine("native", "JUMP", false);
                if (jump == null) throw new Exception("JUMP native line not found");
                bool changed = d.ReplaceKeyAt(jump.Index, "c", jump.SectionBase);
                if (!changed) throw new Exception("single replace failed");
                if (!d.Lines[jump.Index].StartsWith("C = JUMP")) throw new Exception("single replace wrong: " + d.Lines[jump.Index]);
                d.Rebuild();

                BindingLine duck = d.FindLine("native", "DUCK", false);
                if (duck == null) throw new Exception("DUCK native line not found");
                bool changed2 = d.ReplaceKeyAt(duck.Index, "V", duck.SectionBase);
                if (!changed2) throw new Exception("duck replace failed");
                if (!d.Lines[duck.Index].Contains("# DIVE: swimming")) throw new Exception("comment was not preserved: " + d.Lines[duck.Index]);
                if (d.ReplaceKeyAt(duck.Index, "NotAValidKey", duck.SectionBase)) throw new Exception("invalid key accepted");
                d.Rebuild();

                List<CommonRow> common = CommonDefs.Build(d);
                sb.AppendLine("common=" + common.Count);
                if (common.Count < 15) throw new Exception("too few common actions matched");
                CommonRow aim = null;
                foreach (CommonRow cr in common) if (cr.Def.Title == "瞄准（右键）") aim = cr;
                if (aim == null || aim.Lines.Count != 2) throw new Exception("aim def should match aim_key + native AIM");
                if (aim.KeysDisplay != "Mouse2（鼠标右键）") throw new Exception("aim key display wrong: " + aim.KeysDisplay);
                int aimChanged = 0;
                foreach (BindingLine bl in aim.Lines)
                {
                    if (d.ReplaceKeyAt(bl.Index, "V", bl.SectionBase)) aimChanged++;
                }
                if (aimChanged != 2) throw new Exception("aim option/native replace count = " + aimChanged);
                if (!d.Lines[aim.Lines[0].Index].StartsWith("aim_key = V")) throw new Exception("options aim_key line broken: " + d.Lines[aim.Lines[0].Index]);
                if (!d.Lines[aim.Lines[1].Index].StartsWith("V = AIM")) throw new Exception("native AIM line wrong: " + d.Lines[aim.Lines[1].Index]);
                d.Rebuild();
                List<CommonRow> commonAfterAim = CommonDefs.Build(d);
                if (commonAfterAim.Count != common.Count) throw new Exception("common count changed after aim edit: " + commonAfterAim.Count);
                CommonRow aimAfter = null;
                foreach (CommonRow cr in commonAfterAim) if (cr.Def.Title == "瞄准（右键）") aimAfter = cr;
                if (aimAfter == null || aimAfter.KeysDisplay != "V") throw new Exception("aim row not synced after edit: " + (aimAfter == null ? "null" : aimAfter.KeysDisplay));

                string backup = d.Save();
                if (string.IsNullOrEmpty(backup) || !File.Exists(backup)) throw new Exception("backup not created");
                IniDoc d2 = new IniDoc(tmpIni);
                d2.Load();
                BindingLine jump2 = d2.FindLine("native", "JUMP", false);
                if (jump2 == null || jump2.Key != "C") throw new Exception("saved change not persisted");
                string canon;
                if (!KeyNames.TryCanonical("mouse1", out canon) || canon != "Mouse1") throw new Exception("key canonicalization failed");
                if (!KeyNames.TryCanonical("f13", out canon) || canon != "F13") throw new Exception("F-key canonicalization failed");
                if (KeyNames.FromVirtualKey(0x20) != "Space") throw new Exception("VK map Space failed");
                if (KeyNames.FromVirtualKey(0xA0) != "LShift") throw new Exception("VK map LShift failed");
                sb.AppendLine("backup=" + Path.GetFileName(backup));
                sb.AppendLine("SELFTEST OK");
                File.WriteAllText(log, sb.ToString(), new UTF8Encoding(false));
                return 0;
            }
            catch (Exception ex)
            {
                sb.AppendLine("SELFTEST FAIL: " + ex);
                File.WriteAllText(log, sb.ToString(), new UTF8Encoding(false));
                return 1;
            }
        }
    }
}