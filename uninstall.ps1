param(
    [switch]$Purge
)

$ErrorActionPreference = "Stop"

$BinDir = Join-Path $env:LOCALAPPDATA "FilePass\bin"
$BinPath = Join-Path $BinDir "filepass.exe"
$VbsPath = Join-Path $env:LOCALAPPDATA "FilePass\launch-filepass.vbs"
$ConfigDir = Join-Path $env:USERPROFILE ".config\filepass"

Write-Host ">>> FilePass leallitasa es eltavolitasa..."
Get-Process -Name "filepass" -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
Start-Sleep -Milliseconds 400

reg delete "HKCU\Software\Microsoft\Windows\CurrentVersion\Run" /v "FilePass" /f 2>$null | Out-Null
if (Test-Path $VbsPath) { Remove-Item -Path $VbsPath -Force -ErrorAction SilentlyContinue }
if (Test-Path $BinPath) { Remove-Item -Path $BinPath -Force -ErrorAction SilentlyContinue }

if ($Purge -and (Test-Path $ConfigDir)) {
    Remove-Item -Path $ConfigDir -Recurse -Force -ErrorAction SilentlyContinue
    Write-Host ">>> Konfiguracio torolve: $ConfigDir"
}

Write-Host "=================================================="
Write-Host " FilePass sikeresen eltavolitva!"
Write-Host "=================================================="
Write-Host " A szinkronizalt fajljaid megmaradtak: $env:USERPROFILE\FilePass"
if (-not $Purge) {
    Write-Host " (A konfiguracio megtartva: $ConfigDir — teljes torleshez: -Purge)"
}
