@echo off
setlocal

set "LLAMA_EXE=C:\Users\user\Desktop\llama-b11553-bin-win-cuda-12.4-x64\llama-server.exe"
set "MODEL=C:\Users\user\.cache\huggingface\hub\models--jc-builds--Qwen3.5-9B-Q4_K_M-GGUF\snapshots\633bbf7e94e0cfa510b019bf18ea0bdfcb16f98a\Qwen3.5-9B-Q4_K_M.gguf"
set "PROJECT_DIR=C:\Users\user\Desktop\Jarvis v4"

echo [1/3] Starting llama-server...
start "llama-server" "%LLAMA_EXE%" -m "%MODEL%" -ngl 99 -c 8192 --port 8080 -fa on

echo Waiting 5s for llama-server to boot...
timeout /t 5 /nobreak >nul

echo [2/3] Starting: cargo run -- serve
start "jarvis-serve" /D "%PROJECT_DIR%" cmd /k cargo run -- serve

echo Waiting 3s...
timeout /t 3 /nobreak >nul

echo [3/3] Starting overlay GUI...
start "jarvis-overlay" /D "%PROJECT_DIR%" cmd /k cargo run --manifest-path overlay/src-tauri/Cargo.toml --features gui

echo.
echo All processes started in separate windows.
pause