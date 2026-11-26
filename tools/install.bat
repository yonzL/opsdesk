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
if errorlevel 1 goto :noadmin

REM ---------- 0.5 记录环境（出问题时先看这几行） ----------
echo [环境] 系统版本与依赖
ver
if exist "%SystemRoot%\System32\WindowsPowerShell\v1.0\powershell.exe" (
    echo       PowerShell : 有（升级链路已不再依赖它，仅作参考）
) else (
    echo       PowerShell : 无（升级链路不再依赖它，不影响安装）
)

REM ---------- 1. 停旧服务 ----------
REM 不用 `if not errorlevel 1 (...)` 包住这一段：括号块里的 errorlevel 判定和 goto
REM 在 cmd 里都不可靠（会把整块跳过）。改成先存变量、再线性 goto。下同。
sc.exe query %SERVICE% >nul 2>&1
set "HAS=0"
if not errorlevel 1 set "HAS=1"
if "%HAS%"=="0" goto :nobeforeservice

echo [1/7] 停止并删除已有服务 %SERVICE%
sc.exe stop %SERVICE% >nul 2>&1
set /a WAIT=0
:waitstop
sc.exe query %SERVICE% | find /i "STOPPED" >nul && goto :stopped
ping -n 2 127.0.0.1 >nul
set /a WAIT+=1
if %WAIT% lss 20 goto :waitstop
:stopped
sc.exe delete %SERVICE% >nul 2>&1
ping -n 2 127.0.0.1 >nul
goto :copystep

:nobeforeservice
echo [1/7] 没有已安装的服务，跳过

REM ---------- 2. 拷文件 ----------
:copystep
echo [2/7] 复制程序到 %DEST%
if exist "%DEST%" goto :havedir
mkdir "%DEST%" >nul 2>&1
if errorlevel 1 (
    echo [错误] 无法创建 %DEST%
    goto :fail
)
:havedir
REM 服务以 LocalSystem 身份跑：它要能改自己的 exe、写 state 与 inbox\upgrade。
REM 非系统盘上默认 ACL 可能只留给 Administrators，这里显式补一条，否则替换
REM 文件会被拒（升级失败最常见的原因）。
icacls "%DEST%" /grant *S-1-5-18:(OI)(CI)F /T /Q >nul 2>&1
if errorlevel 1 echo       [提示] 无法为 SYSTEM 授权 %DEST%，升级与状态写入可能失败

REM 源和目标是同一目录时 xcopy 会报 "cyclic copy"，先规范化路径比一下。
for %%i in ("%~dp0.") do set "SRC=%%~fi"
for %%i in ("%DEST%") do set "DSTN=%%~fi"
if /i "%SRC%"=="%DSTN%" (
    echo       就地从 %DEST% 安装，跳过复制
    goto :idstep
)
xcopy "%~dp0*" "%DEST%\" /E /I /Y /Q >nul
if errorlevel 1 (
    echo [错误] 复制文件失败。如果刚才的服务没停干净，请重启后再试。
    goto :fail
)

REM ---------- 3. 生成主机身份与证书 ----------
:idstep
echo [3/7] 生成主机身份证书（已存在则沿用）
REM --print-fingerprint 会 bind 一次端口，所以必须在服务停掉之后跑。
"%DEST%\opsdesk-host.exe" --print-fingerprint --state "%DEST%\state" --inbox "%DEST%\inbox" > "%TEMP%\opsdesk-fp.txt" 2>&1
if errorlevel 1 (
    echo [错误] 生成主机证书失败，输出如下：
    type "%TEMP%\opsdesk-fp.txt"
    goto :fail
)
set "HOST_CERT="
for /f "tokens=2 delims==" %%a in ('findstr /b "hostcert=" "%TEMP%\opsdesk-fp.txt"') do set "HOST_CERT=%%a"
if "%HOST_CERT%"=="" (
    echo [错误] 没能从输出里读到主机证书指纹
    type "%TEMP%\opsdesk-fp.txt"
    goto :fail
)
echo       主机证书指纹（控制端首次连接时核对）: %HOST_CERT%

REM ---------- 4. 生成控制角色密钥 ----------
REM 每个装站点一把控制密钥。重复安装时读回同一把，指纹不变。
REM 不用 for /f 抓命令输出：带引号的路径放进 for 的命令区会被 cmd 拆坏。
echo [4/7] 生成控制角色密钥
"%DEST%\opsdesk-host.exe" --gen-role "%DEST%\state\control.key" > "%TEMP%\opsdesk-role.txt" 2>nul
if errorlevel 1 (
    echo [错误] 生成控制角色密钥失败
    goto :fail
)
set "CTRL_FP="
set /p CTRL_FP=<"%TEMP%\opsdesk-role.txt"
if "%CTRL_FP%"=="" (
    echo [错误] 没能读到控制角色指纹
    goto :fail
)
echo       控制角色指纹（控制端 --control 用）: %CTRL_FP%
REM ---------- 4b. 两个用户的 authorized_keys ----------
REM control / monitor 是被控端的两个用户，一个用户一个目录一份 authorized_keys。
REM 一行一把公钥（OpenSSH 格式：ssh-ed25519 AAAA... 备注），与 ~/.ssh/authorized_keys 同理。
echo [4b/7] 准备 control / monitor 两个用户的授权文件
if not exist "%DEST%\state\users\control" mkdir "%DEST%\state\users\control" >nul 2>&1
if not exist "%DEST%\state\users\monitor" mkdir "%DEST%\state\users\monitor" >nul 2>&1
if not exist "%DEST%\state\users\control\authorized_keys" echo # opsDesk control user: one public key per line>>"%DEST%\state\users\control\authorized_keys"
if not exist "%DEST%\state\users\monitor\authorized_keys" echo # opsDesk monitor user: one public key per line>>"%DEST%\state\users\monitor\authorized_keys"
if not exist "%DEST%\state\control.key.pub" goto :haveusers
findstr /b /c:"ssh-ed25519 " "%DEST%\state\users\control\authorized_keys" >nul 2>&1
if not errorlevel 1 goto :haveusers
REM 本次安装生成的控制密钥也授权：把 state\control.key 分发给控制端即可直接连。
type "%DEST%\state\control.key.pub" >>"%DEST%\state\users\control\authorized_keys"
:haveusers
echo       授权文件：%DEST%\state\users\<user>\authorized_keys
echo       追加一把钥匙：type 公钥.pub ^>^> "%DEST%\state\users\control\authorized_keys"

REM ---------- 5. 写服务 ----------
echo [5/7] 注册并启动服务 %SERVICE%
set "BINPATH=\"%DEST%\opsdesk-host.exe\" --service --bind 0.0.0.0 --port 21118 --inbox \"%DEST%\inbox\" --state \"%DEST%\state\" --control %CTRL_FP%"
sc.exe create %SERVICE% binPath= "%BINPATH%" start= auto obj= LocalSystem DisplayName= "opsDesk 被控端" >nul
if errorlevel 1 (
    echo [错误] sc create 失败
    goto :fail
)
sc.exe description %SERVICE% "opsDesk 被控端：接受控制端连接，抓屏/输入/文件" >nul
sc.exe failure %SERVICE% reset= 86400 actions= restart/5000/restart/10000/restart/30000 >nul
sc.exe start %SERVICE% >nul
if errorlevel 1 (
    echo [错误] 服务启动失败。用 sc.exe query %SERVICE% 看状态。
    goto :fail
)

REM ---------- 6. 卸载项 ----------
echo [6/7] 注册卸载项
reg add "HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\opsDesk" /v DisplayName /t REG_SZ /d "opsDesk 被控端" /f >nul
reg add "HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\opsDesk" /v DisplayVersion /t REG_SZ /d "1.2.0" /f >nul
reg add "HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\opsDesk" /v Publisher /t REG_SZ /d "opsDesk" /f >nul
reg add "HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\opsDesk" /v InstallLocation /t REG_SZ /d "%DEST%" /f >nul
reg add "HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\opsDesk" /v DisplayIcon /t REG_SZ /d "%DEST%\opsdesk-host.exe" /f >nul
reg add "HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\opsDesk" /v UninstallString /t REG_SZ /d "\"%DEST%\uninstall.bat\"" /f >nul
reg add "HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\opsDesk" /v NoModify /t REG_DWORD /d 1 /f >nul
reg add "HKLM\SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\opsDesk" /v NoRepair /t REG_DWORD /d 1 /f >nul

REM ---------- 7. 防火墙：按程序放行 ----------
REM 用程序规则而不是端口规则：端口改了也不用重配，且只放行这一个 exe。
echo [7/7] 添加防火墙程序规则
netsh advfirewall firewall delete rule name="opsDesk 被控端" >nul 2>&1
netsh advfirewall firewall add rule name="opsDesk 被控端" dir=in action=allow program="%DEST%\opsdesk-host.exe" enable=yes profile=any description="允许控制端接入 opsDesk 被控端" >nul
netsh advfirewall firewall delete rule name="opsDesk 被控端 出站" >nul 2>&1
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
echo   首次连接核对上面的"主机证书"指纹，点"接受并记住"
echo.
echo 卸载：以管理员运行 %DEST%\uninstall.bat
echo.
if not "%OPSDESK_SILENT%"=="1" pause
exit /b 0

:noadmin
echo [错误] 本脚本需要管理员权限。请右键"以管理员身份运行"。
if not "%OPSDESK_SILENT%"=="1" pause
exit /b 1

:fail
if not "%OPSDESK_SILENT%"=="1" pause
exit /b 1
