@echo off
rem Installs DLSS, Ray Reconstruction and frame generation from NVIDIA in nvidia-sdk\.
powershell -NoProfile -ExecutionPolicy Bypass -File "%~dp0scripts\get-nvidia-sdks.ps1" %*
echo.
pause
