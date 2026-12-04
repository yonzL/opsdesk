@echo off
chcp 936 >nul
setlocal enabledelayedexpansion
cd /d "%~dp0"

set "SVC=opsdesk-host"

echo === 1) 受控端卸载（绿色：只注销服务） ===
echo.

rem ---------- 0. 必须管理员 ----------
net session >nul 2>&1
if errorlevel 1 goto :noadmin

rem ---------- 1. 停止服务 ----------
echo [1/4] 停止服务
sc.exe query %SVC% >nul 2>&1
if errorlevel 1 goto :afterstop
sc.exe stop %SVC% >nul 2>&1
rem 最多等 30 秒。`sc query` 的状态符号（RUNNING/STOPPED）在中文系统上也是英文，
rem 只有前面的标题会本地化，所以按符号匹配是稳的；等不到就靠下面的 taskkill 兜底。
set /a n=0
:waitstop
sc.exe query %SVC% | findstr /c:"STOPPED" >nul 2>&1
if not errorlevel 1 goto :afterstop
set /a n+=1
if !n! geq 30 goto :afterstop
ping -n 2 127.0.0.1 >nul
goto :waitstop

:afterstop
echo [2/4] 结束残留的会话代理
taskkill /f /im opsdesk-host.exe >nul 2>&1
ping -n 2 127.0.0.1 >nul

echo [3/4] 删除服务
sc.exe query %SVC% >nul 2>&1
if errorlevel 1 goto :svcgone
sc.exe delete %SVC% >nul 2>&1
rem SCM 对刚停下的服务有自己的退避，delete 之后最多等几秒才真消失。
ping -n 4 127.0.0.1 >nul
sc.exe query %SVC% >nul 2>&1
if not errorlevel 1 goto :deletefail

:svcgone
echo [4/4] 删除防火墙规则
call :delrule "opsDesk host in"
if errorlevel 1 goto :fwfail
call :delrule "opsDesk host out"
if errorlevel 1 goto :fwfail
rem 1.1.0 时代的显示名：从旧版升级过来的主机上还在，卸载时按原名一起清掉。
call :delrule "opsDesk 被控端"
if errorlevel 1 goto :fwfail
call :delrule "opsDesk 被控端 出站"
if errorlevel 1 goto :fwfail

echo.
echo 卸载完成：服务已删除，防火墙规则已移除（含 1.1.0 的两条旧名）。
echo 程序目录、keys\（授权文件与密钥）、state\（身份与审计日志）全部保留，
echo 要彻底清理就手工删掉这个目录。
echo 早期演示留下的 opsdesk-lan-* / opsdesk-realtime-* 规则不在本脚本范围，
echo 用 netsh advfirewall firewall show rule name=all 自己认。
exit /b 0

rem 删一条规则：不存在算成功；删完再查一次，还在就算失败。
rem 不能用 powershell 清 opsDesk*：有的主机禁脚本执行，卸载不能依赖它。
:delrule
netsh advfirewall firewall show rule name="%~1" >nul 2>&1
if errorlevel 1 exit /b 0
netsh advfirewall firewall delete rule name="%~1" >nul 2>&1
netsh advfirewall firewall show rule name="%~1" >nul 2>&1
if not errorlevel 1 exit /b 1
exit /b 0

:noadmin
echo [错误] 需要管理员权限：右键本脚本 → 以管理员身份运行。
exit /b 5

:deletefail
echo [错误] 服务删不掉：sc.exe query %SVC% 仍能查到它。
echo         等一两分钟再跑一次；仍不行就看事件日志里的 SCM 报错。
exit /b 6

:fwfail
echo [错误] 防火墙规则删不掉（opsDesk host in/out 或 1.1.0 的两个旧名）。
echo         手工删：netsh advfirewall firewall delete rule name="opsDesk host in"
exit /b 7
