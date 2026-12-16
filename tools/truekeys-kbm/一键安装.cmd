@echo off
chcp 65001 >nul
setlocal EnableExtensions
set "HERE=%~dp0"
if "%HERE:~-1%"=="\" set "HERE=%HERE:~0,-1%"
set "GAME=%~1"
set "FROM_CLIP=0"
if defined GAME goto normalize

:prompt
echo.
echo ============================================================
echo   TrueKeys 0.5.2 原生键鼠 - 安装
echo ============================================================
echo 请先复制「游戏目录」路径，也就是包含 game_scarlett_master.exe
echo 的那个文件夹（例如 E:\GTA6.Xbox.v1.0.2.1-CYBERLEEK）。
echo.
echo 复制好后，在下面右键粘贴 / Ctrl+V，再按回车。
echo 如果路径已经复制到剪贴板，可以直接按回车自动读取。
echo 也可以关掉窗口，把游戏文件夹直接拖到「一键安装.cmd」上。
echo 输入 Q 回车退出。
echo.
set "GAME="
set "FROM_CLIP=0"
set /p "GAME=游戏目录: "
if not defined GAME call :read_clipboard
if not defined GAME (
  echo.
  echo 没有输入路径，也没有从剪贴板读到路径，请重试。
  goto prompt
)
if /i "%GAME%"=="Q" exit /b 0
if /i "%GAME%"=="quit" exit /b 0
goto normalize

:normalize
set "GAME=%GAME:"=%"
if "%GAME:~-1%"=="\" set "GAME=%GAME:~0,-1%"
if /i "%GAME:~-25%"=="\game_scarlett_master.exe" set "GAME=%GAME:~0,-25%"
if not exist "%GAME%\game_scarlett_master.exe" (
  echo.
  if "%FROM_CLIP%"=="1" (
    echo 剪贴板里的内容不是有效的游戏目录（里面没有 game_scarlett_master.exe）。
    echo 请手动复制包含 game_scarlett_master.exe 的文件夹路径并粘贴，或按 Q 退出。
  ) else (
    echo 这个路径里没有找到 game_scarlett_master.exe：
    echo   "%GAME%"
    echo 请确认复制的是游戏根目录，而不是子文件夹。
  )
  if not "%~1"=="" (
    echo 拖入的路径无效，按任意键退出。
    pause >nul
    exit /b 1
  )
  goto prompt
)

echo.
echo 已确认游戏目录："%GAME%"
echo 正在安装 TrueKeys 0.5.2 原生键鼠...
echo.
"%HERE%\truekeys-installer.exe" --install "%GAME%"
if errorlevel 1 goto install_fail
echo.
"%HERE%\truekeys-installer.exe" --status "%GAME%"
echo.
echo 安装完成。
echo 提醒 1：如果是 Darner 整合包，启动器根目录 controls.ini 请保持 enabled = 0。
echo 提醒 2：Darner 的 data\7952987A\menu_style.ini 请保持 prompts = xbox。
echo 提醒 3：以后要改键，双击本文件夹里的「TrueKeys-改键工具.exe」。
echo.
pause
exit /b 0

:install_fail
echo.
echo 安装器返回错误。请查看上方提示；如果游戏刚更新过，TrueKeys 0.5.2 可能需要等新版支持。
echo 也可以直接运行 truekeys-installer.exe，用界面里的 Browse / Install 再试一次。
echo.
pause
exit /b 1

:read_clipboard
where powershell >nul 2>nul
if errorlevel 1 exit /b 0
for /f "usebackq delims=" %%C in (`powershell -NoProfile -Command "[Console]::OutputEncoding=[Text.Encoding]::UTF8; $ErrorActionPreference='SilentlyContinue'; Get-Clipboard -Raw"`) do (
  if not defined GAME (
    set "GAME=%%C"
    set "FROM_CLIP=1"
  )
)
exit /b 0