# Installs the release build to %LOCALAPPDATA%\Programs\ClaudeCrab and starts it.
# Run `cargo build --release` first.
$ErrorActionPreference = 'Stop'
$exe = Join-Path $PSScriptRoot 'target\release\claude-taskbar.exe'
if (-not (Test-Path $exe)) { throw 'Build first: cargo build --release' }
$dir = Join-Path $env:LOCALAPPDATA 'Programs\ClaudeCrab'
New-Item -ItemType Directory -Force $dir | Out-Null
Get-Process ClaudeCrab -ErrorAction SilentlyContinue | Stop-Process -Force
Start-Sleep -Milliseconds 700
Copy-Item $exe (Join-Path $dir 'ClaudeCrab.exe') -Force
# The Studio window (wry) links WebView2Loader.dll: it must sit next to the exe or the crab won't start.
Copy-Item (Get-ChildItem (Join-Path $PSScriptRoot 'target\release\build') -Recurse -Filter WebView2Loader.dll | ? { $_.Directory.Name -eq 'x64' } | Select-Object -First 1).FullName $dir -Force
Start-Process (Join-Path $dir 'ClaudeCrab.exe')
Write-Host "Installed to $dir. Look for the crab at the left of your taskbar."
