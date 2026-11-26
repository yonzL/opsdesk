@echo off
chcp 936 >nul
setlocal enabledelayedexpansion
rem ===========================================================================
rem  opsDesk 控制端一键配置：把「这台机器连哪台被控端、用哪把钥匙」写进目录，双击即连。
rem
rem    install-client.bat <ip:port> [证书指纹]
rem
rem  会做四件事：
rem    1. 写 book.json（通讯录：只有一台主机）
rem    2. 写 autoconnect.txt（启动即连）
rem    3. 生成 keys\control.key 并写 keys.json 把它设为默认密钥
rem    4. 给了证书指纹就写 known_hosts.json（跳过首次连接的确认）
rem
rem  第 3 步打印出的**私钥指纹**要绑到被控端上：
rem    opsdesk-host.exe --control SHA256:xxxx
rem  或被控端 install.bat 的那个参数。不绑的话被控端会拒绝这把钥匙。
rem ===========================================================================

set "HERE=%~dp0"
for %%i in ("%HERE%.") do set "DEST=%%~fi"
set "EXE=%DEST%\opsdesk-client.exe"
set "ADDR=%~1"
set "FP=%~2"

echo [1/6] check the folder
if not exist "%EXE%" (
    echo     missing %EXE%
    echo     put install-client.bat next to opsdesk-client.exe and run it again.
    goto :fail
)
echo     %DEST%

echo [2/6] check the address
if "%ADDR%"=="" (
    echo     usage: install-client.bat ^<ip:port^> [fingerprint]
    goto :fail
)
echo %ADDR%|findstr /r /c:"^[0-9][0-9.]*:[0-9][0-9]*$" >nul
if errorlevel 1 (
    echo     the address must look like ip:port, e.g. 192.168.78.134:21118
    goto :fail
)
echo     %ADDR%

echo [3/6] write book.json
> "%DEST%\book.json" echo {
>>"%DEST%\book.json" echo   "groups": [
>>"%DEST%\book.json" echo     {
>>"%DEST%\book.json" echo       "name": "Default",
>>"%DEST%\book.json" echo       "hosts": [
>>"%DEST%\book.json" echo         { "name": "Host", "addr": "%ADDR%", "note": "" }
>>"%DEST%\book.json" echo       ]
>>"%DEST%\book.json" echo     }
>>"%DEST%\book.json" echo   ]
>>"%DEST%\book.json" echo }
echo     %DEST%\book.json

echo [4/6] write autoconnect.txt
> "%DEST%\autoconnect.txt" echo # written by install-client.bat (keep this file ASCII)
>>"%DEST%\autoconnect.txt" echo %ADDR%
echo     %DEST%\autoconnect.txt

echo [5/6] client key
if not exist "%DEST%\keys" mkdir "%DEST%\keys"
rem --if-missing：已经有钥匙就复用（换钥匙等于换身份，被控端的 --control 会失效）
rem --fp-only：只打印指纹，装机脚本要的就是这一行
rem 输出先落文件再读：带引号的 exe 路径直接塞进 for /f 的反引号里会被拆开
"%EXE%" --keygen --out "%DEST%\keys\control.key" --if-missing --fp-only > "%TEMP%\opsdesk-fp.txt" 2>nul
set "CTRL_FP="
for /f "usebackq delims=" %%f in ("%TEMP%\opsdesk-fp.txt") do set "CTRL_FP=%%f"
del /q "%TEMP%\opsdesk-fp.txt" >nul 2>&1
if "!CTRL_FP!"=="" (
    echo     could not read the fingerprint back; run: opsdesk-client.exe --keygen --out keys\control.key
    goto :fail
)

> "%DEST%\keys.json" echo {
>>"%DEST%\keys.json" echo   "default": "control",
>>"%DEST%\keys.json" echo   "keys": [
>>"%DEST%\keys.json" echo     { "name": "control", "path": "keys\\control.key", "note": "" }
>>"%DEST%\keys.json" echo   ],
>>"%DEST%\keys.json" echo   "known_hosts": []
>>"%DEST%\keys.json" echo }
echo     keys\control.key
echo     keys.json ^(default = control^)

if "%FP%"=="" (
    echo [6/6] no host certificate fingerprint: the first connection will ask you to confirm
    goto :report
)
echo [6/6] write known_hosts.json
for /f %%t in ('powershell -NoProfile -Command "[int64]((Get-Date).ToUniversalTime()-[datetime]::new(1970,1,1,0,0,0,[DateTimeKind]::Utc)).TotalMilliseconds" 2^>nul') do set "NOWMS=%%t"
if "%NOWMS%"=="" set "NOWMS=0"
> "%DEST%\known_hosts.json" echo {
>>"%DEST%\known_hosts.json" echo   "hosts": {
>>"%DEST%\known_hosts.json" echo     "%ADDR%": {
>>"%DEST%\known_hosts.json" echo       "cert_fp": "%FP%",
>>"%DEST%\known_hosts.json" echo       "first_seen_ms": %NOWMS%,
>>"%DEST%\known_hosts.json" echo       "last_seen_ms": %NOWMS%,
>>"%DEST%\known_hosts.json" echo       "note": ""
>>"%DEST%\known_hosts.json" echo     }
>>"%DEST%\known_hosts.json" echo   }
>>"%DEST%\known_hosts.json" echo }
echo     %DEST%\known_hosts.json

:report
echo.
echo ==========================================================
echo  这台控制端的私钥指纹（要绑到被控端上）：
echo    %CTRL_FP%
echo.
echo  被控端命令行的写法：
echo    opsdesk-host.exe --bind 0.0.0.0 --port 21118 --control %CTRL_FP%
echo  或用被控端的 install.bat，把它填到 --control 那个位置。
echo ==========================================================
echo.
echo done. next launch connects to %ADDR%.
exit /b 0

:fail
echo.
echo configuration not finished.
exit /b 1
