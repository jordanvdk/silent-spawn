# Build the silent-spawn launcher binary on Windows.
#
# Prerequisites:
#   - rustup installed (https://rustup.rs/ or `winget install Rustlang.Rustup`)
#   - A Windows Rust target. The script tries x86_64-pc-windows-gnu first
#     (mingw-w64 toolchain — produces the smallest self-contained binary).
#     If the GNU linker isn't present, fall back to x86_64-pc-windows-msvc
#     (requires VS Build Tools, but it's already installed if you have rustup
#     working with default settings).
#
# Output: bin\win32-x64\silent-spawn.exe (~110-250 KB, GUI-subsystem)

$ErrorActionPreference = 'Stop'

$scriptDir = Split-Path -Parent $MyInvocation.MyCommand.Path
$repoRoot  = $scriptDir

Write-Host "[silent-spawn build] repo root: $repoRoot"

# Pick a target. Prefer GNU (smaller binary, no MSVCRT dep); fall back to MSVC.
$preferredTarget = 'x86_64-pc-windows-gnu'
$fallbackTarget  = 'x86_64-pc-windows-msvc'
$target = $preferredTarget

Write-Host "[silent-spawn build] ensuring $target target is installed..."
rustup target add $target | Out-Null

Write-Host "[silent-spawn build] running cargo build --release --target $target ..."
$buildLog = cargo build --release --target $target --manifest-path (Join-Path $repoRoot 'Cargo.toml') 2>&1
$buildExit = $LASTEXITCODE

if ($buildExit -ne 0) {
    Write-Host ""
    Write-Host "[silent-spawn build] $target build failed; trying $fallbackTarget ..."
    rustup target add $fallbackTarget | Out-Null
    cargo build --release --target $fallbackTarget --manifest-path (Join-Path $repoRoot 'Cargo.toml')
    if ($LASTEXITCODE -ne 0) {
        Write-Host $buildLog
        throw "Both $preferredTarget and $fallbackTarget builds failed."
    }
    $target = $fallbackTarget
}

$builtExe = Join-Path $repoRoot "target\$target\release\silent-spawn.exe"
if (-not (Test-Path $builtExe)) {
    throw "Build succeeded but expected output not found: $builtExe"
}

$destDir = Join-Path $repoRoot 'bin\win32-x64'
if (-not (Test-Path $destDir)) {
    New-Item -ItemType Directory -Path $destDir -Force | Out-Null
}
$destExe = Join-Path $destDir 'silent-spawn.exe'
Copy-Item -Force $builtExe $destExe

$size = (Get-Item $destExe).Length
$sizeKB = [math]::Round($size / 1024, 1)
Write-Host ""
Write-Host "[silent-spawn build] OK. Wrote $destExe ($sizeKB KB, target=$target)"
Write-Host "[silent-spawn build] Verify subsystem (must show WINDOWS):"
Write-Host "    dumpbin /headers $destExe | findstr SUBSYSTEM"
