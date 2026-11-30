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

rem ---------- 1. 前置检查（不碰现有安装） ----------
rem 先把公钥、私钥这类能一眼看出的问题查完；查不过就退出，
rem 不要先把一台本来在跑的服务停掉。
echo [1/6] 检查前置条件
set "PUB=%~1"
if "%PUB%"=="" set "PUB=%KEYS%\defaultControl.pub"
if not exist "%PUB%" goto :nopub
echo      控制公钥：%PUB%
rem 私钥跟着包走等于每台机器都存了一份全机队控制权。已经在跑的机器升级时
rem （keys\ 里已经有授权文件）只警告，不能把“重跑安装脚本”变成手工挪文件；
rem 分发目录自身不干净这件事由 package.ps1 在打包时就拦住。
if exist "%KEYS%\defaultControl.key" echo [警告] keys\ 里有私钥 defaultControl.key：确认分发目录不带它，装完把本机这份移走。
if exist "%KEYS%\defaultMonitor.key" echo [警告] keys\ 里有私钥 defaultMonitor.key：同上。

rem ---------- 2. 停并删旧服务 ----------
sc.exe query %SVC% >nul 2>&1
if errorlevel 1 (
    echo [2/6] 没有旧服务，跳过
    goto :afterstop
)
echo [2/6] 停止并删除旧服务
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
rem ---------- 3. 授权文件（按指纹换行合并） ----------
echo [3/6] 合并授权文件
set "CONTROL_AUTH=%KEYS%\control_authorized_keys"
set "MONITOR_AUTH=%KEYS%\monitor_authorized_keys"
rem 按指纹换行 + 按注释丢弃旧行：重跑 0-gen-default-keys 换了默认密钥、或换了运维机，
rem 都能被替换掉；第三方公钥与 # 注释原样保留。
"%EXE%" --authorize "%CONTROL_AUTH%" --drop-comment defaultControl --drop-comment opsdesk-host@installer --add "%PUB%"
if errorlevel 1 goto :authfail
if exist "%KEYS%\defaultMonitor.pub" (
    "%EXE%" --authorize "%MONITOR_AUTH%" --drop-comment defaultMonitor --add "%KEYS%\defaultMonitor.pub"
    if errorlevel 1 goto :authfail
)

rem ---------- 4. 目录权限：只留 SYSTEM 与 Administrators ----------
echo [4/6] 目录权限（只留 SYSTEM 与 Administrators）
rem 只“追加 SYSTEM 权限”不够：从 C:\ 解压出来的目录带 Authenticated Users 可写，
rem 本地任意用户能换掉 opsdesk-host.exe，SCM 再拉起就是 SYSTEM 执行。
rem 而且只改 DACL 也不够：NTFS 的 owner 永远隐含 WRITE_DAC，原来的创建者能把自己
rem 加回去。先把 owner 换成 Administrators，再断继承重设权限。
icacls "%~dp0." /setowner *S-1-5-32-544 /T /C /Q >nul 2>&1
if errorlevel 1 goto :aclfail
rem 根目录：断继承，只留 SYSTEM 与 Administrators（OI/CI 让将来新建的文件继承）。
icacls "%~dp0." /inheritance:r /grant:r *S-1-5-18:(OI)(CI)F *S-1-5-32-544:(OI)(CI)F /Q >nul 2>&1
if errorlevel 1 goto :aclfail
rem 已有子项：重置成从根继承。不能在上一条里带 /T——icacls 把带对象继承位
rem 的授权用在**文件**上时不生效，结果每个文件拿到空 DACL，连管理员都读不了
rem （VM 上实测：脚本跑到下一行就 “Access is denied.”，服务没装成）。
icacls "%~dp0*" /reset /T /C /Q >nul 2>&1
if errorlevel 1 goto :aclfail

rem ---------- 5. 注册并启动服务 ----------
echo [5/6] 注册服务 %SVC%
sc.exe create %SVC% binPath= "\"%EXE%\" --service --bind 0.0.0.0 --port %PORT% --state \"%~dp0state\" --inbox \"%~dp0inbox\"" start= auto obj= LocalSystem DisplayName= "opsDesk 被控端" >nul
if errorlevel 1 goto :createfail
sc.exe description %SVC% "opsDesk 被控端（绿色安装，仅注册服务）" >nul 2>&1
sc.exe failure %SVC% reset= 86400 actions= restart/5000/restart/10000/restart/30000 >nul 2>&1
sc.exe start %SVC% >nul
if errorlevel 1 goto :startfail

rem ---------- 6. 防火墙：按程序 + UDP 放行 ----------
echo [6/6] 防火墙规则
rem 只按程序放行等于“这个程序的所有协议、所有端口、所有网卡都能进”；
rem 这里再收窄到 UDP + 本机端口（出站只限程序 + UDP）。
rem profile=any：工控机网卡常被 Windows 归为「公用」，只给 domain,private
rem 会装完连不上（安装成功但不可达，现场排查很贵）。
netsh advfirewall firewall delete rule name="opsDesk host in" >nul 2>&1
netsh advfirewall firewall delete rule name="opsDesk host out" >nul 2>&1
netsh advfirewall firewall add rule name="opsDesk host in" dir=in action=allow program="%EXE%" protocol=UDP localport=%PORT% profile=any enable=yes >nul
if errorlevel 1 goto :fwfail
netsh advfirewall firewall add rule name="opsDesk host out" dir=out action=allow program="%EXE%" protocol=UDP profile=any enable=yes >nul
if errorlevel 1 goto :fwfail

echo.
echo 安装完成。
echo   服务名   : %SVC%   端口: %PORT%
echo   控制授权 : %CONTROL_AUTH%
echo   监视授权 : %MONITOR_AUTH%
echo   控制公钥 : %PUB%
echo.
echo 控制端用运维机上的 keys\defaultControl.key 连接（它的 .pub 已写进「控制授权」）。
echo 若用 install-client.bat 另生成了一把 control.key，先把它对应的 .pub 追加进来：
echo   opsdesk-host.exe --authorize "%CONTROL_AUTH%" --add control.pub
echo 再加一把钥匙：opsdesk-host.exe --authorize "%CONTROL_AUTH%" --add 新公钥.pub
echo 私钥不随发布包分发：默认密钥对在运维机上用 0-gen-default-keys.bat 生成，
echo 只把 keys\defaultControl.pub / defaultMonitor.pub 拷进分发目录的 keys\ 再装。
echo 卸载：执行 1-uninstall-host.bat（只停止并删除服务，程序目录与密钥全部保留）。
exit /b 0

:noadmin
echo [错误] 需要管理员权限：右键本脚本 → 以管理员身份运行。
exit /b 5

:noexe
echo [错误] 同目录下找不到 opsdesk-host.exe。
exit /b 2

:nopub
echo [错误] 找不到控制公钥：%PUB%
echo         先在运维机上跑 0-gen-default-keys.bat，把 keys\defaultControl.pub
echo         拷进本目录的 keys\ 再重跑；或直接传一个 .pub 路径：
echo         1-install-host.bat D:\keys\controller.pub
exit /b 7

:authfail
echo [错误] 写授权文件失败：%CONTROL_AUTH% / %MONITOR_AUTH%
echo         查目录是否可写、公钥文件是否是 opsdesk-host.exe 生成的 .pub。
exit /b 9

:aclfail
echo [错误] 收紧目录权限失败（owner 或 DACL）。
echo         服务以 LocalSystem 跑，程序目录必须只留给 SYSTEM 与 Administrators；
echo         这一步失败就不要继续装（否则本地用户能替换 exe）。
exit /b 8

:createfail
echo [错误] sc.exe create 失败。
exit /b 4

:startfail
echo [错误] 服务注册了但没起来，查：sc.exe query %SVC%
exit /b 6

:fwfail
echo [错误] 防火墙规则加不上（opsDesk host in / out）。
echo         控制端会一直连不上；查组策略是否禁止本地规则，或手工执行：
echo         netsh advfirewall firewall add rule name="opsDesk host in" dir=in action=allow program="%EXE%" protocol=UDP localport=%PORT%
exit /b 11
