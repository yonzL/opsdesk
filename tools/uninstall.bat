@echo off
chcp 936 >nul
setlocal enabledelayedexpansion

REM ===========================================================================
REM  opsDesk 被控端卸载脚本
REM  用法（管理员）：uninstall.bat [/keep]
REM    /keep  只停服务、删服务和注册项，保留程序目录与身份证书
REM ===========================================================================

set "SERVICE=opsdesk-host"
set "DEST=%~dp0"
if "%DEST:~-1%"=="\" set "DEST=%DEST:~0,-1%"
set "KEEP=%~1"

echo ==== opsDesk 被控端卸载 ====
echo   目录 : %DEST%

net session >nul 2>&1
if errorlevel 1 goto :noadmin

REM ---------- 1. 停服务 ----------
REM 先存 errorlevel 再线性 goto：括号块里的 `if not errorlevel 1` 和块内 goto
REM 在 cmd 里都不可靠（实测会把整段跳过，服务明明在跑却报"未安装"）。
sc.exe query %SERVICE% >nul 2>&1
set "HAS=0"
if not errorlevel 1 set "HAS=1"
if "%HAS%"=="0" goto :noservice

echo [1/4] 停止服务
sc.exe stop %SERVICE% >nul 2>&1
set /a WAIT=0
:waitstop
sc.exe query %SERVICE% | find /i "STOPPED" >nul && goto :stopped
ping -n 2 127.0.0.1 >nul
set /a WAIT+=1
if %WAIT% lss 20 goto :waitstop
:stopped
echo [2/4] 删除服务
sc.exe delete %SERVICE% >nul 2>&1
ping -n 2 127.0.0.1 >nul
goto :fwall

:noservice
echo       服务未安装，跳过

REM ---------- 2. 防火墙与注册项 ----------
:fwall
echo [3/4] 删除防火墙规则与卸载项
netsh advfirewall firewall delete rule name="opsDesk 被控端" >nul 2>&1
netsh advfirewall firewall delete rule name="opsDesk 被控端 出站" >nul 2>&1
reg delete "HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\opsDesk" /f >nul 2>&1

REM ---------- 3. 删目录 ----------
if /i "%KEEP%"=="/keep" goto :keepdir
echo [4/4] 删除程序目录 %DEST%
REM 先把自己复制到 TEMP 再删，否则 bat 删不掉自己所在的目录。
copy "%~f0" "%TEMP%\opsdesk-uninstall.bat" >nul 2>&1
cd /d "%TEMP%"
rd /s /q "%DEST%" 2>nul
if exist "%DEST%" echo       [提示] 目录没能完全删除（可能有进程还占用文件），重启后手工删除即可。
del "%TEMP%\opsdesk-uninstall.bat" >nul 2>&1
goto :done

:keepdir
echo [4/4] 按 /keep 保留程序与身份：%DEST%
echo       下次安装会沿用同一张主机证书和同一把控制密钥。

:done
echo.
echo ==== 卸载完成 ====
echo.
if not "%OPSDESK_SILENT%"=="1" pause
exit /b 0

:noadmin
echo [错误] 本脚本需要管理员权限。请右键"以管理员身份运行"。
if not "%OPSDESK_SILENT%"=="1" pause
exit /b 1
