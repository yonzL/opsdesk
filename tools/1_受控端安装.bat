@echo off
chcp 936 >nul
setlocal enabledelayedexpansion
cd /d "%~dp0"

set "SVC=opsdesk-host"
set "EXE=%~dp0opsdesk-host.exe"
set "KEYS=%~dp0keys"
set "PORT=21118"

echo === 1) 受控端安装（绿色：只注册服务） ===
echo.

rem ---------- 0. 必须管理员 ----------
net session >nul 2>&1
if errorlevel 1 goto :noadmin

if not exist "%EXE%" goto :noexe
if not exist "%KEYS%" mkdir "%KEYS%"

rem ---------- 1. 停并删旧服务 ----------
sc.exe query %SVC% >nul 2>&1
if errorlevel 1 (
    echo [1/6] 没有旧服务，跳过
    goto :afterstop
)
echo [1/6] 停止并删除旧服务
sc.exe stop %SVC% >nul 2>&1
set /a n=0
:waitstop
sc.exe query %SVC% | findstr /c:"STOPPED" >nul 2>&1
if not errorlevel 1 goto :stopped
set /a n+=1
if !n! geq 20 goto :stopped
ping -n 2 127.0.0.1 >nul
goto :waitstop
:stopped
taskkill /f /im opsdesk-host.exe >nul 2>&1
ping -n 3 127.0.0.1 >nul
sc.exe delete %SVC% >nul 2>&1
ping -n 2 127.0.0.1 >nul

:afterstop
rem ---------- 2. 主机身份 ----------
echo [2/6] 检查主机身份证书
set "IP="
for /f "usebackq delims=" %%i in (`"%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe" -NoProfile -Command "$a=Get-NetIPAddress -AddressFamily IPv4 -ErrorAction SilentlyContinue ^| Where-Object { $_.IPAddress -notlike '127.*' -and $_.IPAddress -notlike '169.254.*' } ^| Select-Object -First 1; if ($a) { $a.IPAddress }"`) do set "IP=%%i"
if "%IP%"=="" set "IP=noip"
set "IDENT=%COMPUTERNAME%_%IP%"
set "IDKEY=%KEYS%\%IDENT%.key"
if exist "%IDKEY%" (
    echo      已存在：%IDENT%
) else (
    echo      生成：%IDENT%
    "%EXE%" --gen-role "%IDKEY%" >nul
)
if not exist "%KEYS%\%IDENT%.pub" goto :idfail

rem ---------- 3. 授权文件（按指纹换行合并） ----------
echo [3/6] 合并授权文件
set "CONTROL_AUTH=%KEYS%\control_authorized_keys"
set "MONITOR_AUTH=%KEYS%\monitor_authorized_keys"
rem 按指纹换行 + 按注释丢弃旧行：重跑 0_ 换了默认密钥、或上一台机的身份公钥，
rem 都能被替换掉；第三方公钥与 # 注释原样保留。
"%EXE%" --authorize "%CONTROL_AUTH%" --drop-comment opsdesk-host@installer --drop-comment defaultControl --add "%KEYS%\%IDENT%.pub"
if exist "%KEYS%\defaultControl.pub" "%EXE%" --authorize "%CONTROL_AUTH%" --drop-comment defaultControl --add "%KEYS%\defaultControl.pub"
if exist "%KEYS%\defaultMonitor.pub" "%EXE%" --authorize "%MONITOR_AUTH%" --drop-comment defaultMonitor --add "%KEYS%\defaultMonitor.pub"

rem ---------- 4. 目录权限：服务（LocalSystem）要能写自己目录 ----------
echo [4/6] 目录权限
icacls "%~dp0." /grant *S-1-5-18:(OI)(CI)F /T /Q >nul 2>&1

rem ---------- 5. 注册并启动服务 ----------
echo [5/6] 注册服务 %SVC%
sc.exe create %SVC% binPath= "\"%EXE%\" --service --bind 0.0.0.0 --port %PORT% --state \"%~dp0state\" --inbox \"%~dp0inbox\"" start= auto obj= LocalSystem DisplayName= "opsDesk 被控端" >nul
if errorlevel 1 goto :createfail
sc.exe description %SVC% "opsDesk 被控端（绿色安装，仅注册服务）" >nul 2>&1
sc.exe failure %SVC% reset= 86400 actions= restart/5000/restart/10000/restart/30000 >nul 2>&1
sc.exe start %SVC% >nul
if errorlevel 1 goto :startfail

rem ---------- 6. 防火墙：按程序放行 ----------
echo [6/6] 防火墙规则
netsh advfirewall firewall delete rule name="opsDesk host in" >nul 2>&1
netsh advfirewall firewall delete rule name="opsDesk host out" >nul 2>&1
netsh advfirewall firewall add rule name="opsDesk host in" dir=in action=allow program="%EXE%" profile=any enable=yes >nul
netsh advfirewall firewall add rule name="opsDesk host out" dir=out action=allow program="%EXE%" profile=any enable=yes >nul

echo.
echo 安装完成。
echo   服务名   : %SVC%   端口: %PORT%
echo   主机身份 : %IDENT%
echo   控制授权 : %CONTROL_AUTH%
echo   监视授权 : %MONITOR_AUTH%
echo.
echo 控制端要把自己的 .pub 追加到「控制授权」，监视端追加到「监视授权」；
echo 默认密钥（defaultControl / defaultMonitor）已经自动写进去了。
echo 卸载：执行 1_受控端卸载.bat（只停止并删除服务，程序目录与密钥全部保留）。
exit /b 0

:noadmin
echo [错误] 需要管理员权限：右键本脚本 → 以管理员身份运行。
exit /b 5

:noexe
echo [错误] 同目录下找不到 opsdesk-host.exe。
exit /b 2

:idfail
echo [错误] 主机身份公钥没生成出来：%KEYS%\%IDENT%.pub
exit /b 3

:createfail
echo [错误] sc.exe create 失败。
exit /b 4

:startfail
echo [错误] 服务注册了但没起来，查：sc.exe query %SVC%
exit /b 6
