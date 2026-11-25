@echo off
chcp 936 >nul
setlocal enabledelayedexpansion

REM ===========================================================================
REM  opsDesk 被控端安装脚本
REM  用法（管理员命令提示符）：install.bat [安装目录]
REM  默认安装到 C:\opsDesk；要装到 D 盘就写 install.bat D:\opsDesk
REM
REM  做的事情：停旧服务 -> 拷文件 -> 生成主机身份证书 -> 生成控制角色密钥
REM            -> 写服务 -> 注册卸载项 -> 按程序加防火墙规则 -> 启动
REM ===========================================================================

set "SERVICE=opsdesk-host"
set "DEST=%~1"
if "%DEST%"=="" set "DEST=C:\opsDesk"

echo ==== opsDesk 被控端安装 ====
echo   安装目录 : %DEST%

REM ---------- 0. 必须管理员 ----------
net session >nul 2>&1
if errorlevel 1 (
    echo [错误] 本脚本需要管理员权限。请右键“以管理员身份运行”。
    if not "%OPSDESK_SILENT%"=="1" pause
    exit /b 1
)

REM ---------- 1. 停旧服务 ----------
sc.exe query %SERVICE% >nul 2>&1
if not errorlevel 1 (
    echo [1/7] 停止并删除已有服务 %SERVICE%
    sc.exe stop %SERVICE% >nul 2>&1
    for /l %%i in (1,1,15) do (
        sc.exe query %SERVICE% | find /i "STOPPED" >nul && goto :stopped
        ping -n 2 127.0.0.1 >nul
    )
    :stopped
    sc.exe delete %SERVICE% >nul 2>&1
    ping -n 2 127.0.0.1 >nul
) else (
    echo [1/7] 没有已安装的服务，跳过
)

REM ---------- 2. 拷文件 ----------
echo [2/7] 复制程序到 %DEST%
rem 目录已存在时 mkdir 会返回 1，所以必须把 errorlevel 判定放进 if 里面，
rem 否则会继承上一条命令（sc query）的退出码，误报"无法创建"。
if not exist "%DEST%" (
    mkdir "%DEST%" >nul 2>&1
    if errorlevel 1 (
        echo [错误] 无法创建 %DEST%
        if not "%OPSDESK_SILENT%"=="1" pause
        exit /b 1
    )
)
rem 源和目标是同一目录时 xcopy 会报 "cyclic copy"，先规范化路径比一下。
for %%i in ("%~dp0.") do set "SRC=%%~fi"
for %%i in ("%DEST%") do set "DSTN=%%~fi"
if /i "%SRC%"=="%DSTN%" (
    echo       就地从 %DEST% 安装，跳过复制
) else (
    xcopy "%~dp0*" "%DEST%\" /E /I /Y /Q >nul
    if errorlevel 1 (
        echo [错误] 复制文件失败。如果刚才的服务没停干净，请重启后再试。
        if not "%OPSDESK_SILENT%"=="1" pause
        exit /b 1
    )
)

REM ---------- 3. 生成主机身份与证书 ----------
rem --print-fingerprint 会 bind 一次端口，所以必须在服务停掉之后跑。
echo [3/7] 生成主机身份证书（已存在则沿用）
"%DEST%\opsdesk-host.exe" --print-fingerprint --state "%DEST%\state" --inbox "%DEST%\inbox" > "%TEMP%\opsdesk-fp.txt" 2>&1
if errorlevel 1 (
    echo [错误] 生成主机证书失败，输出如下：
    type "%TEMP%\opsdesk-fp.txt"
    if not "%OPSDESK_SILENT%"=="1" pause
    exit /b 1
)
set "HOST_CERT="
for /f "tokens=2 delims==" %%a in ('findstr /b "hostcert=" "%TEMP%\opsdesk-fp.txt"') do set "HOST_CERT=%%a"
if "%HOST_CERT%"=="" (
    echo [错误] 没能从输出里读到主机证书指纹
    type "%TEMP%\opsdesk-fp.txt"
    if not "%OPSDESK_SILENT%"=="1" pause
    exit /b 1
)
echo       主机证书指纹（控制端首次连接时核对）: %HOST_CERT%

REM ---------- 4. 生成控制角色密钥 ----------
rem 每个装站点一把控制密钥。重复安装时读回同一把，指纹不变。
rem 不用 for /f 抓命令输出：带引号的路径放进 for 的命令区会被 cmd 拆坏。
echo [4/7] 生成控制角色密钥
"%DEST%\opsdesk-host.exe" --gen-role "%DEST%\state\control.key" > "%TEMP%\opsdesk-role.txt" 2>nul
if errorlevel 1 (
    echo [错误] 生成控制角色密钥失败
    if not "%OPSDESK_SILENT%"=="1" pause
    exit /b 1
)
set "CTRL_FP="
set /p CTRL_FP=<"%TEMP%\opsdesk-role.txt"
if "%CTRL_FP%"=="" (
    echo [错误] 没能读到控制角色指纹
    if not "%OPSDESK_SILENT%"=="1" pause
    exit /b 1
)
echo       控制角色指纹（控制端 --control 用）: %CTRL_FP%

REM ---------- 5. 写服务 ----------
echo [5/7] 注册并启动服务 %SERVICE%
set "BINPATH=\"%DEST%\opsdesk-host.exe\" --service --bind 0.0.0.0 --port 21118 --inbox \"%DEST%\inbox\" --state \"%DEST%\state\" --control %CTRL_FP%"
sc.exe create %SERVICE% binPath= "%BINPATH%" start= auto obj= LocalSystem DisplayName= "opsDesk 被控端" >nul
if errorlevel 1 (
    echo [错误] sc create 失败
    if not "%OPSDESK_SILENT%"=="1" pause
    exit /b 1
)
sc.exe description %SERVICE% "opsDesk 被控端：接受控制端连接，抓屏/输入/文件" >nul
sc.exe failure %SERVICE% reset= 86400 actions= restart/5000/restart/10000/restart/30000 >nul
sc.exe start %SERVICE% >nul
if errorlevel 1 (
    echo [错误] 服务启动失败。用 sc.exe query %SERVICE% 看状态。
    if not "%OPSDESK_SILENT%"=="1" pause
    exit /b 1
)

REM ---------- 6. 卸载项 ----------
echo [6/7] 注册卸载项
reg add "HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\opsDesk" /v DisplayName /t REG_SZ /d "opsDesk 被控端" /f >nul
reg add "HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\opsDesk" /v DisplayVersion /t REG_SZ /d "1.1.0" /f >nul
reg add "HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\opsDesk" /v Publisher /t REG_SZ /d "opsDesk" /f >nul
reg add "HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\opsDesk" /v InstallLocation /t REG_SZ /d "%DEST%" /f >nul
reg add "HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\opsDesk" /v DisplayIcon /t REG_SZ /d "%DEST%\opsdesk-host.exe" /f >nul
reg add "HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\opsDesk" /v UninstallString /t REG_SZ /d "\"%DEST%\uninstall.bat\"" /f >nul
reg add "HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\opsDesk" /v NoModify /t REG_DWORD /d 1 /f >nul
reg add "HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\opsDesk" /v NoRepair /t REG_DWORD /d 1 /f >nul

REM ---------- 7. 防火墙：按程序放行 ----------
rem 用程序规则而不是端口规则：端口改了也不用重配，且只放行这一个 exe。
echo [7/7] 添加防火墙程序规则
netsh advfirewall firewall delete rule name="opsDesk 被控端" >nul 2>&1
netsh advfirewall firewall add rule name="opsDesk 被控端" dir=in action=allow program="%DEST%\opsdesk-host.exe" enable=yes profile=any description="允许控制端接入 opsDesk 被控端" >nul
netsh advfirewall firewall add rule name="opsDesk 被控端 出站" dir=out action=allow program="%DEST%\opsdesk-host.exe" enable=yes profile=any description="opsDesk 被控端出站" >nul

echo.
echo ==== 安装完成 ====
echo   安装目录   : %DEST%
echo   服务名     : %SERVICE%
echo   监听       : udp 0.0.0.0:21118
echo   主机证书   : %HOST_CERT%
echo   控制角色   : %CTRL_FP%
echo.
echo 控制端怎么填：
echo   通讯录里加主机  地址 这台机器的IP:21118
echo   首次连接核对上面的“主机证书”指纹，点“接受并记住”
echo.
echo 卸载：以管理员运行 %DEST%\uninstall.bat
echo.
if not "%OPSDESK_SILENT%"=="1" pause
