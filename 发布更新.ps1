# 准备一次更新：核对版本，生成 TimeGem.exe 和 latest.txt。
#   .\发布更新.ps1            只在本机生成文件，不上传
#   .\发布更新.ps1 -Upload -Notes "修复了……"   生成后发布到 GitHub，所有用户会收到这次更新
param([switch]$Upload, [string]$Notes = "")
$ErrorActionPreference = 'Stop'
$repo = 'Renly1994/TimeGem'
$root = Split-Path (Split-Path $PSScriptRoot)
$exe = Join-Path $root '01_软件\时间宝石.exe'
# 单独检出源码时，直接使用 build.cmd 的输出，发布文件也留在项目内。
if (-not (Test-Path -LiteralPath $exe -PathType Leaf)) {
    $root = Join-Path $PSScriptRoot 'target'
    $exe = Join-Path $root 'release\timegem.exe'
}
$cargo = [IO.File]::ReadAllText((Join-Path $PSScriptRoot 'Cargo.toml'))
$version = [regex]::Match($cargo, '(?m)^version = "(\d+\.\d+\.\d+)"').Groups[1].Value
$actual = (Get-Item -LiteralPath $exe).VersionInfo.FileVersion
# 版本号对不上时，用户会反复下载同一个文件，所以必须拦住。
if (-not $version -or $actual -ne $version) { throw "程序是 $actual，源码是 $version，请重新编译后检查 $exe。" }
$out = Join-Path $root '05_发布'
New-Item -ItemType Directory -Force $out | Out-Null
$file = Join-Path $out 'TimeGem.exe'
Copy-Item -LiteralPath $exe $file -Force
$hash = (Get-FileHash -LiteralPath $file -Algorithm SHA256).Hash.ToLower()
$list = Join-Path $out 'latest.txt'
[IO.File]::WriteAllText($list, "$version $((Get-Item -LiteralPath $file).Length) $hash`n")
"已生成：$out"
if ($Upload) {
    if (-not $Notes) { throw '请用 -Notes 写一句这次更新了什么。' }
    gh release create "v$version" $file $list -R $repo --title "时间宝石 v$version" --notes $Notes --latest
    if ($LASTEXITCODE) { throw '发布失败，用户不会收到这次更新。' }
}
