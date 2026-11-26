@echo off
rem opsDesk 升级看门狗。只在"新版本连日志都没写出来就死了"时出手：
rem 停服务、杀掉残留进程、把 .old 换回现役、再把服务拉起来。
rem 正常情况下新版本自己会写 UPGRADE OK / UPGRADE FAILED，本脚本看一眼标记就退。
rem
rem 刻意不用 PowerShell：这条链路要经过 cmd -> powershell -> ps1 三层别人的程序，
rem 任何一层被 PATH、执行策略或组策略挡住都是静默失败。
chcp 936 >nul
setlocal EnableExtensions

set "HERE=%~dp0"
set "LOG=%HERE%upgrade.log"
set "DEST=%HERE%..\..\opsdesk-host.exe"
set "OLD=%DEST%.old"
set "SVC=opsdesk-host"
set /a WAITED=0

:wait
if exist "%LOG%" (
    findstr /c:"UPGRADE OK" "%LOG%" >nul 2>nul && goto finished
    findstr /c:"UPGRADE FAILED" "%LOG%" >nul 2>nul && goto finished
)
if %WAITED% GEQ 90 goto rescue
ping -n 4 127.0.0.1 >nul 2>nul
set /a WAITED+=3
goto wait

:finished
rem 新版本自己走完了（成功由它删入口，失败由它回滚），这里什么都不做。
exit /b 0

:rescue
ver >nul
echo [watchdog] 90 秒内没有看到 UPGRADE OK / UPGRADE FAILED，按新版本启动失败处理 >> "%LOG%" 2>&1
"%SystemRoot%\System32\sc.exe" stop "%SVC%" >> "%LOG%" 2>&1
"%SystemRoot%\System32\taskkill.exe" /f /im opsdesk-host.exe >> "%LOG%" 2>&1
ping -n 6 127.0.0.1 >nul 2>nul

if not exist "%OLD%" (
    echo [watchdog] 没有 .old 可回退，只能把服务起来 >> "%LOG%" 2>&1
    goto start
)

echo [watchdog] 换回旧版本 >> "%LOG%" 2>&1
if exist "%DEST%" del /f /q "%DEST%" >> "%LOG%" 2>&1
move /y "%OLD%" "%DEST%" >> "%LOG%" 2>&1
if exist "%DEST%" (
    echo [watchdog] 已换回旧版本 >> "%LOG%" 2>&1
) else (
    echo [watchdog] 换回失败：%DEST% 不存在 >> "%LOG%" 2>&1
)

:start
set /a TRY=0
:startretry
"%SystemRoot%\System32\sc.exe" start "%SVC%" >> "%LOG%" 2>&1
set /a TRY+=1
if %TRY% GEQ 3 goto done
ping -n 4 127.0.0.1 >nul 2>nul
goto startretry

:done
echo [watchdog] UPGRADE FAILED >> "%LOG%" 2>&1
exit /b 1
