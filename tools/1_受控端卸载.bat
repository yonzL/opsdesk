@echo off
chcp 936 >nul
setlocal enabledelayedexpansion
cd /d "%~dp0"

set "SVC=opsdesk-host"
set "EXE=%~dp0opsdesk-host.exe"

echo === 1) 受控端卸载（绿色：只卸载服务） ===
echo.

net session >nul 2>&1
if errorlevel 1 goto :noadmin

echo [1/4] 停止服务
sc.exe query %SVC% >nul 2>&1
if errorlevel 1 (
    echo      没有已注册的服务，跳过
    goto :deleted
)
sc.exe stop %SVC% >nul 2>&1
set /a n=0
:waitstop
sc.exe query %SVC% | findstr /c:"STOPPED" >nul 2>&1
if not errorlevel 1 goto :killed
set /a n+=1
if !n! geq 30 goto :killed
ping -n 2 127.0.0.1 >nul
goto :waitstop

:killed
echo [2/4] 结束残留的代理进程
taskkill /f /im opsdesk-host.exe >nul 2>&1

echo [3/4] 删除服务
sc.exe delete %SVC% >nul 2>&1

:deleted
echo [4/4] 删除防火墙规则
netsh advfirewall firewall delete rule name="opsDesk host in" >nul 2>&1
netsh advfirewall firewall delete rule name="opsDesk host out" >nul 2>&1
rem 旧版本（install.bat）与早期演示留下过别的规则名：opsDesk 被控端 / opsDesk 被控端 出站 /
rem opsdesk-lan-9443…9451、opsdesk-realtime-9472。按显示名前缀清一遍，语言无关。
powershell -NoProfile -Command "Get-NetFirewallRule | Where-Object { $_.DisplayName -like 'opsDesk*' -or $_.DisplayName -like 'opsdesk-*' } | Remove-NetFirewallRule" >nul 2>&1

echo.
echo 卸载完成：服务与防火墙规则已移除。
echo 程序目录、keys\（主机身份与控制端密钥）、state\（含审计日志）全部保留，
echo 需要彻底清理就手工删掉这个目录。
exit /b 0

:noadmin
echo [错误] 需要管理员权限：右键本脚本 → 以管理员身份运行。
exit /b 5
