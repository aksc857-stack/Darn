# TrueKeys 外置原生键鼠工具（含自制中文改键工具）

原作者：FiveNine — [TrueKeys](https://github.com/FiveNine/truekeys)（GPL-3.0）

本目录里的中文改键工具（`TrueKeys-改键工具.exe`，源码 `TrueKeysEditor.cs`）由本项目自行制作，不是 TrueKeys 原作者提供的组件。`truekeys-installer.exe`、`truekeys.dll` 等官方文件属于原作者发布包，未提交到本仓库。

## 为什么这里没有 exe / dll

Darner 仓库不允许提交二进制文件（见 `CONTRIBUTING.md` 第 6 条）。本目录只保存：

- `TrueKeysEditor.cs` — 我们自制的中文改键工具源码（WinForms，单文件，无第三方依赖）；
- `一键安装.cmd` / `一键卸载.cmd` — 面向外置工具的安装、卸载脚本（手动粘贴游戏目录，不依赖 Darner）；
- `安装说明.txt` — 完整中文说明（安装、Darner 设置、改键工具、卸载、常见问题）；
- `LICENSE.txt` / `THIRD-PARTY.txt` — TrueKeys 上游的许可与第三方声明；
- `build.ps1` — 下载并校验 TrueKeys 0.5.2 官方包，编译我们的改键工具，拼出可直接分发的文件夹。

## 本地打包

在 Windows 上执行（PowerShell 7 或 Windows PowerShell 5.1）：

```powershell
# 在线下载 TrueKeys 0.5.2 官方 release 并组成完整文件夹
pwsh -File tools/truekeys-kbm/build.ps1 -OutDir E:\path\to\原生键鼠+改键爽的老二起飞

# 或者使用已下载的官方 zip（SHA-256 仍会校验）
pwsh -File tools/truekeys-kbm/build.ps1 -OutDir E:\path\to\原生键鼠+改键爽的老二起飞 `
  -OfficialZip E:\path\to\truekeys-0.5.2-windows.zip
```

脚本会校验：

- 官方包 `truekeys-0.5.2-windows.zip` SHA-256：`21E37BF870FC0165CCBC5699D61FB36391C9F2A971F9324008293352552C73B7`
- `truekeys-installer.exe` SHA-256：`CE28C28BB1ED2DBF0F3AAA1DFF4B94DC8DA5BE0B96BC3E41CDDD1C3431031962`
- `truekeys.dll` SHA-256：`60FDE579C5A2B7540BEC883C79323C69C034DC9CE3788BF27F12D8E8D6233CA9`

然后用系统自带的 .NET Framework 4.x `csc.exe` 编译 `TrueKeysEditor.cs`，输出 `TrueKeys-改键工具.exe`。

## 使用

完整步骤见 `安装说明.txt`。简要说明：

1. 运行 `一键安装.cmd`，粘贴包含 `game_scarlett_master.exe` 的游戏目录（支持直接回车读剪贴板，或把游戏文件夹拖到脚本上）。
2. 使用 Darner 启动器时保持 `controls.ini` 的 `enabled = 0` 和 `data\7952987A\menu_style.ini` 的 `prompts = xbox`，避免和 TrueKeys 抢输入/提示。
3. 双击 `TrueKeys-改键工具.exe` 改键：自动读取 Darner 根目录 `game-dir.txt`；陌生环境点「选择配置」手动选 `truekeys.ini`，或把 `truekeys.ini` 拖进窗口，也可用 `--ini <路径>`。
4. `[native]` 段修改后需重启游戏；其他段落保存后约 1 秒生效。

## 呼出鼠标说明

**没有做单独的「呼出鼠标」功能或快捷键。** 游戏中鼠标用于控制镜头，指针默认锁定；需要指针时在游戏中按 **Esc** 进入暂停菜单（或按 `M` 地图、`N` 手机等进入菜单界面），进入菜单后鼠标指针会自动出现，关闭菜单自动回到视角锁定。`Alt+Tab` 可以把指针放出去到桌面。

## 上游与许可

- TrueKeys 原作者：FiveNine — https://github.com/FiveNine/truekeys
- TrueKeys 版本：0.5.2（对应游戏 `game_scarlett_master.exe` 1.0.2.1）
- 上游与第三方许可见 `LICENSE.txt`、`THIRD-PARTY.txt`。