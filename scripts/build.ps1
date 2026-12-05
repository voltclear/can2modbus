<#
.SYNOPSIS
Chooses the build-time options, then checks, generates, tests and builds.

.DESCRIPTION
1. CAN interface: the default the CLI and the app open (--can-interface still
   overrides it at run time).
2. Modbus map: which dbc\<name>.csv (with its dbc\<name>.dbc) is compiled in.
3. Modbus address: where the Modbus TCP server listens by default
   (--modbus-bind still overrides it at run time), address and port: all
   interfaces, localhost, or the address of one interface (Ethernet, Wi-Fi, ...).

The choices are saved in build-options.env (not committed) and read by
crates\can2modbus-core\build.rs; the saved ones are offered as defaults the
next time. Then:

- check the map against the DBC file, generate the code and run the tests
  (cargo test -p can2modbus-core -p can2modbus-cli);
- build the core and the CLI (release);
- build the desktop app (Tauri), unless -NoApp.

Same as scripts/build.sh on Linux and macOS.

.PARAMETER CanInterface
Default CAN interface: slcan (first CANable found), slcan:<port> (e.g.
slcan:COM5), or a simulator: sim (sweeps the map's signals), bms-sim
(SimpBMS), inv-sim (DTI HV500 inverter). SocketCAN (can0) is Linux only.

.PARAMETER ModbusBind
Default Modbus TCP address with its port: 0.0.0.0:502 (the default, all
interfaces), 127.0.0.1:502 (this computer only) or one interface's address,
e.g. 192.168.1.20:502.

.PARAMETER ModbusMap
Modbus map in dbc\, e.g. SimpBMS.csv (the default), or none.

.PARAMETER Yes
Don't ask: use the options given, else the saved ones.

.PARAMETER NoApp
Don't build the desktop app.

.EXAMPLE
scripts\build.ps1

.EXAMPLE
scripts\build.ps1 -CanInterface sim -ModbusMap inverter.csv -Yes
#>
param(
    [string]$CanInterface = "",
    [string]$ModbusMap = "",
    [string]$ModbusBind = "",
    [switch]$Yes,
    [switch]$NoApp
)

$ErrorActionPreference = "Stop"
Set-Location (Join-Path $PSScriptRoot "..")

$OptionsFile = "build-options.env"
# The Modbus map when none is saved (as in build.rs).
$DefaultMap = "SimpBMS.csv"
$Ask = -not $Yes
# Nobody to ask (e.g. CI): use what is given or saved.
if ([Console]::IsInputRedirected) {
    $Ask = $false
}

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

# Asks $Question; returns the answer, or $Default if the answer is empty.
function Read-Answer([string]$Question, [string]$Default) {
    $answer = Read-Host "$Question [$Default]"
    if ([string]::IsNullOrWhiteSpace($answer)) {
        return $Default
    }
    return $answer.Trim()
}

# Asks for a number from 1 to $Count.
function Read-Choice([int]$Count, [int]$Default) {
    while ($true) {
        $answer = Read-Answer "Choice" "$Default"
        $number = 0
        if ([int]::TryParse($answer, [ref]$number) -and $number -ge 1 -and $number -le $Count) {
            return $number
        }
        Write-Host "Enter a number from 1 to $Count."
    }
}

# --- saved options -----------------------------------------------------------

$saved = @{}
if (Test-Path $OptionsFile) {
    foreach ($line in Get-Content $OptionsFile) {
        if ($line -match '^\s*([A-Z_]+)\s*=\s*(.*)$') {
            $saved[$Matches[1]] = $Matches[2].Trim().Trim('"')
        }
    }
}
$savedCan = $saved["CAN_INTERFACE"]
$savedMap = $saved["MODBUS_MAP"]
$savedBind = $saved["MODBUS_BIND"]
# The Modbus address when none is saved (as in build.rs).
$DefaultBind = "0.0.0.0:502"

# This script runs on Windows (or PowerShell on Linux/macOS).
$onLinux = $false
if ($PSVersionTable.PSVersion.Major -ge 6) {
    $onLinux = $IsLinux
}
$platformDefault = if ($onLinux) { "can0" } else { "slcan" }

# Map files that have a DBC file next to them.
$maps = @(Get-ChildItem -Path "dbc" -Filter "*.csv" -File |
    Where-Object { Test-Path ([IO.Path]::ChangeExtension($_.FullName, ".dbc")) } |
    Sort-Object Name |
    ForEach-Object { $_.Name })

# Every DBC file needs its Modbus map file (dbc\<name>.csv), even if another
# map is chosen: stop here rather than leave it out without a word.
$missingMaps = @(Get-ChildItem -Path "dbc" -Filter "*.dbc" -File |
    Where-Object { -not (Test-Path ([IO.Path]::ChangeExtension($_.FullName, ".csv"))) } |
    Sort-Object Name |
    ForEach-Object { "dbc\$([IO.Path]::ChangeExtension($_.Name, '.csv'))" })
if ($missingMaps.Count -gt 0) {
    Write-Host "notice: Modbus map file does not exist:" -ForegroundColor Yellow
    foreach ($csv in $missingMaps) {
        Write-Host "  $csv (for $([IO.Path]::ChangeExtension($csv, '.dbc')))"
    }
    Write-Host "Write it (format: README.md `"Modbus map`"; examples: the other dbc\*.csv), then run scripts\build.ps1 again."
    exit 1
}

# --- questions ---------------------------------------------------------------

function Select-CanInterface {
    $current = if ($savedCan) { $savedCan } else { $platformDefault }
    Write-Host ""
    Write-Host "CAN interface (the default; --can-interface still overrides it at run time)"
    $options = @()
    $labels = @()
    if ($onLinux) {
        $options += "socketcan"
        $labels += "SocketCAN, e.g. can0"
    }
    $options += "slcan", "slcan-port", "sim", "bms-sim", "inv-sim"
    $labels += "SLCAN: the first CANable adapter found", "SLCAN on a given serial port (COM port)",
        "Simulated traffic: every signal of the map sweeps through a range (no hardware)",
        "Simulated SimpBMS (no hardware; use map SimpBMS.csv)",
        "Simulated DTI HV500 inverter, obeys Modbus commands (no hardware; use map inverter.csv)"
    $kind = switch -Wildcard ($current) {
        "sim" { "sim" }
        "bms-sim" { "bms-sim" }
        "inv-sim" { "inv-sim" }
        "slcan" { "slcan" }
        "slcan:*" { "slcan-port" }
        default { "socketcan" }
    }
    $default = 1
    for ($i = 0; $i -lt $options.Count; $i++) {
        Write-Host "  $($i + 1)) $($labels[$i])"
        if ($options[$i] -eq $kind) {
            $default = $i + 1
        }
    }
    Write-Host "  (now: $current)"
    $choice = Read-Choice $options.Count $default
    switch ($options[$choice - 1]) {
        "socketcan" {
            $nameDefault = if ($kind -eq "socketcan") { $current } else { "can0" }
            return Read-Answer "SocketCAN interface" $nameDefault
        }
        "slcan" {
            return "slcan"
        }
        "slcan-port" {
            $portDefault = if ($current -like "slcan:*") { $current.Substring(6) } else { "" }
            # @(): an array even for one port.
            $ports = @([System.IO.Ports.SerialPort]::GetPortNames() | Sort-Object)
            if ($ports.Count -gt 0) {
                Write-Host "  serial ports here: $($ports -join ' ')"
                if (-not $portDefault) {
                    $portDefault = $ports[0]
                }
            }
            $port = ""
            while (-not $port) {
                $port = Read-Answer "Serial port (e.g. COM5)" $portDefault
            }
            return "slcan:$port"
        }
        default {
            # sim, bms-sim, inv-sim
            return $options[$choice - 1]
        }
    }
}

# The map whose device a simulator simulates, if any.
function Get-SimulatorMap([string]$Interface) {
    switch ($Interface) {
        "bms-sim" { return "SimpBMS.csv" }
        "inv-sim" { return "inverter.csv" }
    }
    return ""
}

function Select-ModbusMap {
    # A simulator's own map first, then the saved one, then the default.
    $current = Get-SimulatorMap $CanInterface
    if (-not $current) {
        $current = if ($savedMap) { $savedMap -replace '^dbc[\\/]', '' } else { $DefaultMap }
    }
    if ($current -ne "none" -and -not $current.EndsWith(".csv")) {
        $current = "$current.csv"
    }
    Write-Host ""
    Write-Host "Modbus map (dbc\<name>.csv, checked against dbc\<name>.dbc)"
    $default = $maps.Count + 1
    for ($i = 0; $i -lt $maps.Count; $i++) {
        # Rows that aren't blank or # comments, less the header.
        $rows = @(Get-Content (Join-Path "dbc" $maps[$i]) | Where-Object { $_.Trim() -and -not $_.Trim().StartsWith("#") }).Count - 1
        Write-Host "  $($i + 1)) $($maps[$i]) ($rows signals)"
        if ($maps[$i] -eq $current) {
            $default = $i + 1
        }
    }
    Write-Host "  $($maps.Count + 1)) none (heartbeat registers only)"
    $choice = Read-Choice ($maps.Count + 1) $default
    if ($choice -eq $maps.Count + 1) {
        return "none"
    }
    return $maps[$choice - 1]
}

if (-not $CanInterface) {
    if ($Ask) {
        $CanInterface = Select-CanInterface
    } elseif ($savedCan) {
        $CanInterface = $savedCan
    } else {
        $CanInterface = $platformDefault
    }
}
# The IPv4 addresses of this computer's network interfaces (not loopback or
# link-local), with the kind of network: Wi-Fi, Ethernet, WSL or Virtual.
function Get-NetworkAddresses {
    if (-not (Get-Command Get-NetIPAddress -ErrorAction SilentlyContinue)) {
        return @()
    }
    $result = @()
    $addresses = Get-NetIPAddress -AddressFamily IPv4 -ErrorAction SilentlyContinue |
        Where-Object { $_.IPAddress -notlike "127.*" -and $_.IPAddress -notlike "169.254.*" } |
        Sort-Object InterfaceIndex
    foreach ($address in $addresses) {
        $adapter = Get-NetAdapter -InterfaceIndex $address.InterfaceIndex -ErrorAction SilentlyContinue
        $alias = $address.InterfaceAlias
        $description = if ($adapter) { $adapter.InterfaceDescription } else { "" }
        $kind = "Ethernet"
        if ($alias -match "WSL") {
            $kind = "WSL"
        } elseif (-not $adapter -or $adapter.Virtual -or "$alias $description" -match "Hyper-V|vEthernet|VirtualBox|VMware|TAP|WireGuard|Tailscale|ZeroTier|VPN") {
            $kind = "Virtual"
        } elseif ($adapter.PhysicalMediaType -match "802\.11|Wireless" -or $alias -match "Wi-?Fi|Wireless|WLAN") {
            $kind = "Wi-Fi"
        }
        $result += [pscustomobject]@{ Kind = $kind; Interface = $alias; Address = $address.IPAddress }
    }
    return $result
}

# Who can reach the Modbus server on an interface of this kind.
function Get-KindDescription([string]$Kind) {
    switch ($Kind) {
        "Wi-Fi" { return "clients on this Wi-Fi network" }
        "Ethernet" { return "clients on this wired network" }
        "WSL" { return "the WSL virtual network: Linux in WSL on this PC" }
        "Virtual" { return "a virtual network (VM, container or VPN)" }
    }
    return "clients on this network"
}

function Select-ModbusBind {
    $current = if ($savedBind) { $savedBind } else { $DefaultBind }
    $split = $current.LastIndexOf(":")
    $currentIp = $current.Substring(0, $split)
    $currentPort = $current.Substring($split + 1)
    Write-Host ""
    Write-Host "Modbus TCP address (where clients such as ModScan connect; --modbus-bind still overrides it at run time)"
    $ips = @("0.0.0.0", "127.0.0.1")
    $labels = @(
        "0.0.0.0         all interfaces: every network below and localhost; keeps working when addresses change",
        "127.0.0.1       localhost: this computer only"
    )
    foreach ($network in Get-NetworkAddresses) {
        $ips += $network.Address
        $labels += "{0,-15} {1} ({2}): {3}" -f $network.Address, $network.Kind, $network.Interface, (Get-KindDescription $network.Kind)
    }
    $default = [array]::IndexOf($ips, $currentIp) + 1
    # A saved address this computer no longer has (e.g. another network).
    if ($default -eq 0) {
        $ips += $currentIp
        $labels += "{0,-15} saved, but not an address of this computer now" -f $currentIp
        $default = $ips.Count
    }
    for ($i = 0; $i -lt $ips.Count; $i++) {
        Write-Host "  $($i + 1)) $($labels[$i])"
    }
    if ($ips.Count -gt 2) {
        Write-Host "  (an interface's address can change, e.g. with DHCP; 0.0.0.0 doesn't)"
    }
    $choice = Read-Choice $ips.Count $default
    while ($true) {
        $port = Read-Answer "Port (502 is the Modbus TCP standard)" $currentPort
        $number = 0
        if ([int]::TryParse($port, [ref]$number) -and $number -ge 1 -and $number -le 65535) {
            break
        }
        Write-Host "Enter a port from 1 to 65535."
    }
    return "$($ips[$choice - 1]):$number"
}

if (-not $ModbusMap) {
    if ($Ask) {
        $ModbusMap = Select-ModbusMap
    } elseif ($savedMap) {
        $ModbusMap = $savedMap
    } elseif ($maps.Count -eq 1) {
        $ModbusMap = $maps[0]
    } elseif ($maps.Count -eq 0) {
        $ModbusMap = "none"
    } elseif ($maps -contains $DefaultMap) {
        $ModbusMap = $DefaultMap
    } else {
        Fail "several Modbus maps ($($maps -join ', ')): choose one with -ModbusMap"
    }
}
if (-not $ModbusBind) {
    if ($Ask) {
        $ModbusBind = Select-ModbusBind
    } elseif ($savedBind) {
        $ModbusBind = $savedBind
    } else {
        $ModbusBind = $DefaultBind
    }
}

# The same checks as build.rs, before saving, so a typo isn't offered as the
# default next time.
if ($CanInterface -eq "slcan:") {
    Fail "no serial port after slcan:"
}
if ($CanInterface -notin @("sim", "bms-sim", "inv-sim", "slcan") -and $CanInterface -notlike "slcan:*") {
    if ($CanInterface -notmatch '^[A-Za-z0-9._-]{1,15}$') {
        Fail "CAN interface '$CanInterface': expected slcan, slcan:<port> (e.g. slcan:COM5), sim, bms-sim, inv-sim, or can0 etc. on Linux"
    }
    if (-not $onLinux) {
        Fail "CAN interface '$CanInterface': SocketCAN is only available on Linux; use slcan or a simulator (sim, bms-sim, inv-sim)"
    }
}
$ModbusMap = $ModbusMap -replace '^dbc[\\/]', ''
if ($ModbusMap -ne "none" -and -not $ModbusMap.EndsWith(".csv")) {
    $ModbusMap = "$ModbusMap.csv"
}
if ($ModbusMap -ne "none" -and $maps -notcontains $ModbusMap) {
    Fail "Modbus map '$ModbusMap': no dbc\$ModbusMap with a DBC file next to it (choose from: $($maps -join ', '), none)"
}

# The address always includes the port.
if ($ModbusBind -match '^[0-9.]+$' -or $ModbusBind -match '^\[.*\]$') {
    Fail "Modbus address '$ModbusBind': no port; add it, e.g. $($ModbusBind):502"
}
if ($ModbusBind -notmatch '^([0-9]{1,3}\.){3}[0-9]{1,3}:([0-9]{1,5})$' -and $ModbusBind -notmatch '^\[[0-9A-Fa-f:.]+\]:([0-9]{1,5})$') {
    Fail "Modbus address '$ModbusBind': expected an address and port, e.g. 0.0.0.0:502 or 127.0.0.1:502"
}
$bindPort = [int]$ModbusBind.Substring($ModbusBind.LastIndexOf(":") + 1)
if ($bindPort -lt 1 -or $bindPort -gt 65535) {
    Fail "Modbus address '$ModbusBind': the port must be 1 to 65535"
}
if (-not $ModbusBind.StartsWith("127.0.0.1:") -and -not $onLinux) {
    Write-Host ""
    Write-Host "note: Windows asks to allow the program through the firewall the first time it listens on the network."
}

$simMap = Get-SimulatorMap $CanInterface
if ($simMap -and $ModbusMap -ne $simMap) {
    Write-Host ""
    Write-Host "warning: $CanInterface simulates the device of $simMap; with $ModbusMap its frames won't show in the Modbus map" -ForegroundColor Yellow
}

$buildApp = -not $NoApp
Write-Host ""
Write-Host "Build options:"
Write-Host "  CAN interface : $CanInterface"
Write-Host "  Modbus map    : $ModbusMap"
Write-Host "  Modbus address: $ModbusBind"
Write-Host "  Desktop app   : $(if ($buildApp) { 'yes' } else { 'no' })"
if ($Ask) {
    $answer = Read-Answer "Build with these options? (y/n)" "y"
    if ($answer -notmatch '^[Yy]') {
        Fail "cancelled; nothing was changed"
    }
}

$content = @(
    "# Build-time options, written by scripts/build.sh or scripts/build.ps1 and read"
    "# by crates/can2modbus-core/build.rs. Not committed; run the script again to"
    "# change them (or edit this file)."
    "CAN_INTERFACE=$CanInterface"
    "MODBUS_MAP=$ModbusMap"
    "MODBUS_BIND=$ModbusBind"
)
# UTF-8 without a byte order mark, \n line ends (as build.sh writes it).
[IO.File]::WriteAllText((Join-Path (Get-Location) $OptionsFile), ($content -join "`n") + "`n")
Write-Host "Saved to $OptionsFile."

# --- check, generate, test, build ----------------------------------------------

$steps = if ($buildApp) { 3 } else { 2 }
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
        Fail "$tool not found: $hint (the options are saved; run the script again with -Yes)"
    }
}

# build.rs checks the map (and stops the build on a mistake) and generates the
# code; the generated DBC round-trip tests and the map tests run here.
Write-StepTitle 1 "Check the Modbus map, generate code and run the tests"
Invoke-Step "cargo" @("test", "-p", "can2modbus-core", "-p", "can2modbus-cli")

Write-StepTitle 2 "Build the core and the CLI (release)"
Invoke-Step "cargo" @("build", "--release", "-p", "can2modbus-core", "-p", "can2modbus-cli")

if ($buildApp) {
    Write-StepTitle 3 "Build the desktop app (Tauri; builds the frontend too)"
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
