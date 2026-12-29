# Полная сборка Snipping.T:
#  1. Release SnippingT.exe (основная программа)
#  2. Отдельный SnippingT-Uninstall.exe (маленький деинсталлятор без Slint)
#  3. SnippingT-Setup.exe (сетап, встраивает ТОЛЬКО свежие SnippingT.exe и SnippingT-Uninstall.exe)
# Результат: dist\SnippingT-Setup.exe и dist\SnippingT-Uninstall.exe
param(
    [switch]$SkipTests,
    [switch]$Offline
)

$ErrorActionPreference = 'Stop'
$root = Split-Path -Parent $MyInvocation.MyCommand.Path
$installerDir = Join-Path $root 'installer'
$embedDir = Join-Path $installerDir 'app'
$distDir = Join-Path $root 'dist'

$offlineArgs = @()
if ($Offline) { $offlineArgs += '--offline' }

Push-Location $root
try {
    if (-not $SkipTests) {
        Write-Host '==> Running app unit tests...' -ForegroundColor Cyan
        & cargo test --bin SnippingT @offlineArgs
        if ($LASTEXITCODE -ne 0) { throw 'App tests failed' }
    }

    Write-Host '==> Building SnippingT.exe (release)...' -ForegroundColor Cyan
    & cargo build --release @offlineArgs
    if ($LASTEXITCODE -ne 0) { throw 'App release build failed' }
} finally {
    Pop-Location
}

Push-Location $installerDir
try {
    if (-not $SkipTests) {
        Write-Host '==> Running installer/uninstaller unit tests...' -ForegroundColor Cyan
        & cargo test --bin SnippingT-Uninstall @offlineArgs
        if ($LASTEXITCODE -ne 0) { throw 'Uninstaller tests failed' }
        Write-Host '==> Running setup/live-update (offline) unit tests...' -ForegroundColor Cyan
        & cargo test --bin SnippingT-Setup @offlineArgs
        if ($LASTEXITCODE -ne 0) { throw 'Setup unit tests failed' }
    }

    Write-Host '==> Building SnippingT-Uninstall.exe (release)...' -ForegroundColor Cyan
    & cargo build --release --bin SnippingT-Uninstall @offlineArgs
    if ($LASTEXITCODE -ne 0) { throw 'Uninstaller release build failed' }

    New-Item -ItemType Directory -Force $embedDir | Out-Null
    Copy-Item -Force (Join-Path $root 'target\release\SnippingT.exe') (Join-Path $embedDir 'SnippingT.exe')
    Copy-Item -Force (Join-Path $installerDir 'target\release\SnippingT-Uninstall.exe') (Join-Path $embedDir 'SnippingT-Uninstall.exe')

    # Verify embedded copies match the freshly built release binaries byte-for-byte.
    $appHash1 = (Get-FileHash (Join-Path $root 'target\release\SnippingT.exe') -Algorithm SHA256).Hash
    $appHash2 = (Get-FileHash (Join-Path $embedDir 'SnippingT.exe') -Algorithm SHA256).Hash
    if ($appHash1 -ne $appHash2) { throw 'Embedded SnippingT.exe does not match release build' }

    Write-Host '==> Building SnippingT-Setup.exe (release)...' -ForegroundColor Cyan
    & cargo build --release --bin SnippingT-Setup @offlineArgs
    if ($LASTEXITCODE -ne 0) { throw 'Setup release build failed' }

    New-Item -ItemType Directory -Force $distDir | Out-Null
    Copy-Item -Force (Join-Path $installerDir 'target\release\SnippingT-Setup.exe') (Join-Path $distDir 'SnippingT-Setup.exe')
    Copy-Item -Force (Join-Path $installerDir 'target\release\SnippingT-Uninstall.exe') (Join-Path $distDir 'SnippingT-Uninstall.exe')

    # SHA-256 sidecar for the update verifier; CI uploads it next to the setup asset.
    $setupHash = (Get-FileHash (Join-Path $distDir 'SnippingT-Setup.exe') -Algorithm SHA256).Hash.ToLowerInvariant()
    Set-Content -Path (Join-Path $distDir 'SnippingT-Setup.exe.sha256') -Value "$setupHash *SnippingT-Setup.exe" -Encoding ASCII
} finally {
    Pop-Location
}

Write-Host ''
Write-Host 'Built successfully:' -ForegroundColor Green
Get-ChildItem (Join-Path $distDir 'SnippingT-*') | ForEach-Object {
    Write-Host ("  {0}  ({1:N1} KB)" -f $_.FullName, ($_.Length / 1KB))
}
exit 0
