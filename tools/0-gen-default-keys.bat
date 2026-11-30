@echo off
chcp 936 >nul
setlocal enabledelayedexpansion
cd /d "%~dp0"

echo === 0) 生成默认密钥对（覆盖式重建） ===

set "KEYS=%~dp0keys"
set "EXE_C=%~dp0opsdesk-client.exe"
set "EXE_H=%~dp0opsdesk-host.exe"

if not exist "%EXE_H%" goto :noexe
if not exist "%KEYS%" mkdir "%KEYS%"

rem 覆盖式重建：先删旧的，再生成。旧默认公钥在受控端授权文件里的那几行，
rem 由 1-install-host.bat 按指纹替换掉。
del /q "%KEYS%\defaultControl.key" 2>nul
del /q "%KEYS%\defaultControl.pub" 2>nul
del /q "%KEYS%\defaultMonitor.key" 2>nul
del /q "%KEYS%\defaultMonitor.pub" 2>nul

if exist "%EXE_C%" (
    "%EXE_C%" --keygen --out "%KEYS%\defaultControl.key" --comment defaultControl >nul
    "%EXE_C%" --keygen --out "%KEYS%\defaultMonitor.key" --comment defaultMonitor >nul
) else (
    rem 回退分支也要带 --comment：安装脚本按注释 defaultControl/defaultMonitor
    rem 换行，注释不对的话重跑 0-gen-default-keys 后旧公钥行留在授权文件里没被替掉。
    "%EXE_H%" --gen-role "%KEYS%\defaultControl.key" --comment defaultControl >nul
    "%EXE_H%" --gen-role "%KEYS%\defaultMonitor.key" --comment defaultMonitor >nul
)

if not exist "%KEYS%\defaultControl.pub" goto :failed
if not exist "%KEYS%\defaultMonitor.pub" goto :failed

echo.
echo 已重建：
echo   %KEYS%\defaultControl.key  + .pub
echo   %KEYS%\defaultMonitor.key  + .pub
echo.
echo 两个 pub 是默认密钥的公开部分，受控端安装时会自动写进授权文件。
echo.
echo 建议把 0-gen-default-keys 和 exe 放在一个单独目录里跑（不要在分发包目录里跑）：本脚本写在
echo 自己所在的 keys\。跑完只把两个 .pub 拷进分发目录的 keys\，.key 留在这台运维机：
echo 同一份包铺 200 台时，包里带私钥就等于每台都存了一份全机队控制权。
echo 分发包里留着 .key 时，安装脚本会在第 1 步打印警告；私钥不要随包分发。
echo 受控端执行 1-install-host.bat 会自动授权 keys\defaultControl.pub。
exit /b 0

:noexe
echo [错误] 同目录下找不到 opsdesk-host.exe。
exit /b 2

:failed
echo [错误] 生成失败（密钥文件没出来）。用管理员权限重试，或检查目录是否可写。
exit /b 3
