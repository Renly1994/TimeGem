@echo off
setlocal
pushd "%~dp0"
rem Keep the builder's user name out of the released program.
cargo +stable-x86_64-pc-windows-msvc build --locked --release -j 4 --config "target.x86_64-pc-windows-msvc.rustflags=['--remap-path-prefix=%USERPROFILE%\.cargo=cargo']"
set "rc=%ERRORLEVEL%"
popd
exit /b %rc%
