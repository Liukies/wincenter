@echo off
rem 排查问题用：保留控制台，能看到报错信息
where python >nul 2>nul
if errorlevel 1 (
    echo.
    echo   没找到 python。
    echo   请先安装 Python 3.9 或更高版本，安装时记得勾选 "Add Python to PATH"。
    echo.
    pause
    exit /b 1
)
python "%~dp0wincenter.py"
echo.
echo ---- 程序已退出 ----
pause
