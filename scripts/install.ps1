# Builds macbridge in release mode, copies it to ~\macbridge and refreshes the desktop shortcut.
$ErrorActionPreference = "Stop"
$root = Split-Path $PSScriptRoot -Parent
$dir = Join-Path $env:USERPROFILE "macbridge"
Push-Location $root
try {
    cargo build --release --locked
    if ($LASTEXITCODE -ne 0) { throw "macbridge build failed (exit $LASTEXITCODE)" }
} finally { Pop-Location }
Get-Process macbridge -ErrorAction SilentlyContinue | Where-Object { $_.Path -like "$dir\*" } | Stop-Process
New-Item -ItemType Directory -Force $dir | Out-Null
Copy-Item (Join-Path $root "target\release\macbridge.exe") (Join-Path $dir "macbridge.exe") -Force
Copy-Item (Join-Path $root "assets\macbridge.ico") (Join-Path $dir "macbridge.ico") -Force
$lnk = (New-Object -ComObject WScript.Shell).CreateShortcut((Join-Path ([Environment]::GetFolderPath("Desktop")) "macbridge.lnk"))
$lnk.TargetPath = Join-Path $dir "macbridge.exe"
$lnk.WorkingDirectory = $dir
$lnk.IconLocation = "$(Join-Path $dir 'macbridge.ico'),0"
$lnk.Save()
"Installed to $dir, shortcut on the desktop."
