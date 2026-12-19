@echo off
setlocal
pushd "%~dp0"
cargo +stable-x86_64-pc-windows-msvc build --locked --release -j 1
set "rc=%ERRORLEVEL%"
popd
exit /b %rc%
