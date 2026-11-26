@echo off
chcp 936 >nul
setlocal
rem ===========================================================================
rem  opsDesk 控制端清理：删掉 install-client.bat 写的三份配置，程序本体留着。
rem
rem    uninstall-client.bat          只删配置（book.json / autoconnect.txt / known_hosts.json）
rem    uninstall-client.bat /all     连程序目录一起删（脚本自己先拷到 %TEMP% 再删）
rem ===========================================================================

set "HERE=%~dp0"
for %%i in ("%HERE%.") do set "DEST=%%~fi"

echo [1/2] delete the config files
if exist "%DEST%\book.json" del /q "%DEST%\book.json" && echo     book.json
if exist "%DEST%\autoconnect.txt" del /q "%DEST%\autoconnect.txt" && echo     autoconnect.txt
if exist "%DEST%\known_hosts.json" del /q "%DEST%\known_hosts.json" && echo     known_hosts.json

if /i not "%~1"=="/all" (
    echo [2/2] keep the program files; pass /all to remove them too
    goto :done
)

echo [2/2] remove the program folder
copy /y "%~f0" "%TEMP%\opsdesk-uninstall-client.bat" >nul
start "" /b cmd /c "timeout /t 2 >nul & rd /s /q ""%DEST%"" & del /q ""%TEMP%\opsdesk-uninstall-client.bat"""
exit /b 0

:done
echo.
echo done.
exit /b 0
