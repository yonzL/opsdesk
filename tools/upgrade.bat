@echo off
rem 入口：真正的升级逻辑在 upgrade.ps1 里（bat 只负责选对解释器并脱离父进程）。
chcp 936 >nul
set "HERE=%~dp0"
if not exist "%HERE%upgrade.ps1" (
    echo 缺少 upgrade.ps1，无法升级 >> "%HERE%upgrade.log"
    exit /b 1
)
start "" /b powershell.exe -NoProfile -ExecutionPolicy Bypass -File "%HERE%upgrade.ps1"
exit /b 0
