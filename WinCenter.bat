@echo off
rem 正常启动：用 pythonw，不弹控制台窗口
where pythonw >nul 2>nul
if errorlevel 1 (
    echo.
    echo   没找到 pythonw。
    echo   请先安装 Python 3.9 或更高版本，安装时记得勾选 "Add Python to PATH"。
    echo   然后安装依赖： pip install -r requirements.txt
    echo.
    pause
    exit /b 1
)
start "" pythonw "%~dp0wincenter.py"
