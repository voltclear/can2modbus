<#
.SYNOPSIS
Builds with the options saved in build-options.env (choose them with
scripts\config.ps1 first).

.DESCRIPTION
1. The core and the CLI (cargo build --release).
2. The desktop app (Tauri), unless -NoApp.

Same as scripts/build.sh on Linux and macOS.

.PARAMETER NoApp
Don't build the desktop app.

.EXAMPLE
scripts\build.ps1

.EXAMPLE
scripts\build.ps1 -NoApp
#>
param(
    [switch]$NoApp
)

$ErrorActionPreference = "Stop"
Set-Location (Join-Path $PSScriptRoot "..")

$OptionsFile = "build-options.env"

function Fail([string]$Message) {
    Write-Host "error: $Message" -ForegroundColor Red
    exit 1
}

# Runs a native command and stops the script if it fails.
function Invoke-Step([string]$Command, [string[]]$Arguments) {
    Write-Host "> $Command $($Arguments -join ' ')"
    & $Command @Arguments
    if ($LASTEXITCODE -ne 0) {
        Fail "$Command failed (exit code $LASTEXITCODE)"
    }
}

if (-not (Test-Path $OptionsFile)) {
    Write-Host "notice: $OptionsFile does not exist." -ForegroundColor Yellow
    Write-Host "Choose the build options with scripts\config.ps1, then run scripts\build.ps1 again."
    exit 1
}
$saved = @{}
foreach ($line in Get-Content $OptionsFile) {
    if ($line -match '^\s*([A-Z_]+)\s*=\s*(.*)$') {
        $saved[$Matches[1]] = $Matches[2].Trim().Trim('"')
    }
}

# This script runs on Windows (or PowerShell on Linux/macOS).
$onLinux = $false
if ($PSVersionTable.PSVersion.Major -ge 6) {
    $onLinux = $IsLinux
}

$buildApp = -not $NoApp
Write-Host "Build options ($OptionsFile; scripts\config.ps1 changes them):"
Write-Host "  CAN interface : $($saved['CAN_INTERFACE'])"
Write-Host "  Modbus map    : $($saved['MODBUS_MAP'])"
Write-Host "  Modbus address: $($saved['MODBUS_BIND'])"
Write-Host "  Desktop app   : $(if ($buildApp) { 'yes' } else { 'no' })"

$steps = if ($buildApp) { 2 } else { 1 }
function Write-StepTitle([int]$Number, [string]$Title) {
    Write-Host ""
    Write-Host "==> [$Number/$steps] $Title" -ForegroundColor Cyan
}

$tools = @("cargo")
if ($buildApp) {
    $tools += "npm"
}
foreach ($tool in $tools) {
    if (-not (Get-Command $tool -ErrorAction SilentlyContinue)) {
        $hint = if ($tool -eq "cargo") { "install Rust from https://rustup.rs" } else { "install Node.js from https://nodejs.org" }
        Fail "$tool not found: $hint"
    }
}

# build.rs checks the map again (it stops the build on a mistake) and
# regenerates the code if the options or database\ changed.
Write-StepTitle 1 "Build the core and the CLI (release)"
Invoke-Step "cargo" @("build", "--release", "-p", "can2modbus-core", "-p", "can2modbus-cli")

if ($buildApp) {
    Write-StepTitle 2 "Build the desktop app (Tauri; builds the frontend too)"
    if (-not (Test-Path "node_modules")) {
        Invoke-Step "npm" @("ci")
    }
    Invoke-Step "npm" @("run", "app:build")
}

$targetDir = if ($env:CARGO_TARGET_DIR) { $env:CARGO_TARGET_DIR } else { "target" }
$exe = if ($onLinux -or ($PSVersionTable.PSVersion.Major -ge 6 -and $IsMacOS)) { "can2modbus" } else { "can2modbus.exe" }
Write-Host ""
Write-Host "Done:"
Write-Host "  CLI : $(Join-Path $targetDir "release\$exe")"
if ($buildApp) {
    Write-Host "  App : $(Join-Path $targetDir 'release\bundle')"
}
