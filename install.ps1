$ErrorActionPreference = "Stop"

$Repo = "skillpass-id/filepass"
$BinDir = Join-Path $env:LOCALAPPDATA "FilePass\bin"
$BinPath = Join-Path $BinDir "filepass.exe"
$ConfigDir = Join-Path $env:USERPROFILE ".config\filepass"
$EnvPath = Join-Path $ConfigDir ".env"
$Archive = "filepass-x86_64-pc-windows-msvc.zip"
$Url = "https://github.com/$Repo/releases/latest/download/$Archive"

$TmpDir = Join-Path $env:TEMP ("filepass_install_" + [Guid]::NewGuid().ToString("N"))
New-Item -ItemType Directory -Force -Path $TmpDir | Out-Null

try {
    Write-Host ">>> FilePass letoltese (Windows x86_64)..."
    $ZipPath = Join-Path $TmpDir $Archive
    Invoke-WebRequest -Uri $Url -OutFile $ZipPath -UseBasicParsing

    New-Item -ItemType Directory -Force -Path $BinDir | Out-Null
    Expand-Archive -Path $ZipPath -DestinationPath $TmpDir -Force

    # Stop any running filepass.exe so overwriting the binary succeeds cleanly
    Get-Process -Name "filepass" -ErrorAction SilentlyContinue | Stop-Process -Force -ErrorAction SilentlyContinue
    for ($i = 0; $i -lt 15; $i++) {
        if (-not (Get-Process -Name "filepass" -ErrorAction SilentlyContinue)) { break }
        Start-Sleep -Milliseconds 200
    }

    Copy-Item -Path (Join-Path $TmpDir "filepass.exe") -Destination $BinPath -Force

    # Add BinDir to User PATH if missing
    $UserPath = [Environment]::GetEnvironmentVariable("Path", "User")
    if (-not $UserPath) { $UserPath = "" }
    if ($UserPath -notlike "*$BinDir*") {
        $NewUserPath = if ($UserPath.Trim() -eq "") { $BinDir } else { "$UserPath;$BinDir" }
        [Environment]::SetEnvironmentVariable("Path", $NewUserPath, "User")
    }
    if ($env:Path -notlike "*$BinDir*") {
        $env:Path = "$env:Path;$BinDir"
    }

    if (-not (Test-Path $EnvPath)) {
        & $BinPath init --auto
    } else {
        Write-Host ">>> Meglevo konfiguracio megtartva: $EnvPath"
    }

    Write-Host ">>> Mappa kituzese a Gyors eleresbe (Quick Access)..."
    & $BinPath pin-folder

    Write-Host ">>> Automatikus hatterinditas beallitasa..."
    & $BinPath install-autostart

    $CurrentKey = (& $BinPath key 2>$null)
    Write-Host ""
    Write-Host "=================================================="
    Write-Host " FilePass sikeresen telepitve es elinditva!"
    Write-Host "=================================================="
    if ($CurrentKey) {
        Write-Host " Szinkron kulcs  : $CurrentKey"
    }
    Write-Host " Szinkron mappa  : $env:USERPROFILE\FilePass"
    Write-Host " Konfiguracio    : $EnvPath"
    Write-Host ""
    Write-Host " Masik gephez csatlakozas:"
    Write-Host "   Nyisd meg a webes feluletet (`filepass ui` vagy a talca ikon),"
    Write-Host "   es kattints a 'Kulcs beallitasa' gombra!"
    Write-Host " Eltavolitas:"
    Write-Host "   irm https://raw.githubusercontent.com/$Repo/main/uninstall.ps1 | iex"
    Write-Host ""
    Write-Host " Tovabbi Windows gepre telepites:"
    Write-Host "   irm https://raw.githubusercontent.com/$Repo/main/install.ps1 | iex"
    Write-Host " Mac / Linux gepre telepites:"
    Write-Host "   curl -fsSL https://raw.githubusercontent.com/$Repo/main/install.sh | sh"
    Write-Host "=================================================="
} finally {
    Remove-Item -Path $TmpDir -Recurse -Force -ErrorAction SilentlyContinue
}
