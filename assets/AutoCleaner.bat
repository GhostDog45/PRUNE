@echo off
setlocal EnableExtensions
chcp 65001 >nul 2>&1

:: PRUNE Embedded AutoCleaner.bat
:: Safely cleans ONLY Windows caches and temporary files.
:: Never touches personal files, Recent/Quick Access history, Recycle Bin,
:: browser logins/bookmarks, installed apps, or dev environments.

:: 1. Windows System Temp (%SystemRoot%\Temp)
if defined SystemRoot (
    if /I not "%SystemRoot%"=="%SystemDrive%\" (
        call :CleanFolderContents "%SystemRoot%\Temp"
    )
)

:: 2. User Temp (%TEMP%) - guard against empty or profile/drive root
if defined TEMP (
    if /I not "%TEMP%"=="%SystemDrive%\" (
        if /I not "%TEMP%"=="%USERPROFILE%" (
            call :CleanFolderContents "%TEMP%"
        )
    )
)

:: 3. Windows Prefetch Cache (%SystemRoot%\Prefetch)
if defined SystemRoot (
    call :CleanFolderContents "%SystemRoot%\Prefetch"
)

:: 4. Windows Update Download Cache (%SystemRoot%\SoftwareDistribution\Download)
if defined SystemRoot (
    call :CleanFolderContents "%SystemRoot%\SoftwareDistribution\Download"
)

:: 5. Windows Temporary Internet Cache & Shader Caches (%LOCALAPPDATA%)
if defined LOCALAPPDATA (
    call :CleanFolderContents "%LOCALAPPDATA%\Microsoft\Windows\INetCache"
    call :CleanFolderContents "%LOCALAPPDATA%\D3DSCache"
    call :CleanFolderContents "%LOCALAPPDATA%\NVIDIA\DXCache"
    call :CleanFolderContents "%LOCALAPPDATA%\NVIDIA\GLCache"
    call :CleanFolderContents "%LOCALAPPDATA%\AMD\DxCache"
    call :CleanFolderContents "%LOCALAPPDATA%\CrashDumps"
    call :CleanFolderContents "%LOCALAPPDATA%\Microsoft\Windows\WER"
    if exist "%LOCALAPPDATA%\Microsoft\Windows\Explorer\thumbcache_*.db" (
        del /f /q "%LOCALAPPDATA%\Microsoft\Windows\Explorer\thumbcache_*.db" >nul 2>&1
    )
)

:: 6. System Error Reporting Temp/Cache (%ProgramData%)
if defined ProgramData (
    call :CleanFolderContents "%ProgramData%\Microsoft\Windows\WER"
)

exit /b 0

:CleanFolderContents
set "TARGET=%~1"
if "%TARGET%"=="" goto :eof
if not exist "%TARGET%\" goto :eof
:: Delete non-reparse files inside target folder
del /f /q /a:-l "%TARGET%\*" >nul 2>&1
:: Remove only real subdirectories (/a:d-l excludes junctions/symlinks)
for /f "delims=" %%D in ('dir /b /a:d-l "%TARGET%" 2^>nul') do (
    rmdir /s /q "%TARGET%\%%D" >nul 2>&1
)
goto :eof
