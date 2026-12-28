# Standalone offline fallback dependency updater for Speccy
# Usage: .\scripts\update_deps.ps1 [-Rebuild]

param(
    [switch]$Rebuild
)

$ErrorActionPreference = "Stop"
$AppDir = Split-Path -Parent $PSScriptRoot
Push-Location $AppDir

try {
    Write-Host "=== Speccy Dependency & Library Updater ===" -ForegroundColor Cyan

    Write-Host "`n[1/3] Updating ModernUI (ModernRust) from asteng88/ModernUI..." -ForegroundColor Yellow
    cargo update -p modernrust

    Write-Host "`n[2/3] Updating workspace Cargo dependencies..." -ForegroundColor Yellow
    cargo update

    Write-Host "`n[3/3] Checking / updating sjasmplus (ZX Spectrum Next assembler)..." -ForegroundColor Yellow
    $destDir = Join-Path $env:USERPROFILE ".local\bin"
    $destExe = Join-Path $destDir "sjasmplus.exe"
    try {
        $rel = Invoke-RestMethod -Headers @{'User-Agent'='Speccy/1.0'} 'https://api.github.com/repos/z00m128/sjasmplus/releases/latest'
        $tag = $rel.tag_name
        $tagNum = $tag.TrimStart('v')
        $curVer = if (Test-Path $destExe) { (& $destExe --version 2>&1 | Select-Object -First 1) } else { "" }
        if ($curVer -like "*$tagNum*") {
            Write-Host "  [UP TO DATE] sjasmplus $tag ($destExe)" -ForegroundColor Green
        } else {
            $asset = $rel.assets | Where-Object { $_.name -like '*.win.zip' } | Select-Object -First 1
            if ($asset) {
                $tmpZip = Join-Path $env:TEMP $asset.name
                $tmpDir = Join-Path $env:TEMP 'sjasmplus_update'
                Invoke-WebRequest -UseBasicParsing -Headers @{'User-Agent'='Speccy/1.0'} -Uri $asset.browser_download_url -OutFile $tmpZip
                if (Test-Path $tmpDir) { Remove-Item -Recurse -Force $tmpDir }
                Expand-Archive -Path $tmpZip -DestinationPath $tmpDir -Force
                $exe = Get-ChildItem -Recurse $tmpDir -Filter 'sjasmplus.exe' | Select-Object -First 1
                New-Item -ItemType Directory -Force -Path $destDir | Out-Null
                Copy-Item -Force $exe.FullName $destExe
                Remove-Item -Force $tmpZip
                Remove-Item -Recurse -Force $tmpDir
                Write-Host "  [UPDATED] sjasmplus $tag -> $destExe" -ForegroundColor Green
            }
        }
    } catch {
        Write-Host "  [WARNING] Could not check sjasmplus release: $($_.Exception.Message)" -ForegroundColor DarkYellow
    }

    if ($Rebuild) {
        Write-Host "`nRebuilding Speccy release binary..." -ForegroundColor Cyan
        cargo build --release
    }

    Write-Host "`nDone! Restart Speccy to use updated libraries." -ForegroundColor Green
} finally {
    Pop-Location
}
