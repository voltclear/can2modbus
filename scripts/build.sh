#!/usr/bin/env bash
# Chooses the build-time options, then checks, generates, tests and builds:
#
#   1. CAN interface: the default the CLI and the app open (`--can-interface`
#      still overrides it at run time): a real adapter or a simulator.
#   2. Modbus map: which dbc/<name>.csv (with its dbc/<name>.dbc) is compiled in.
#   3. Modbus address: where the Modbus TCP server listens by default
#      (`--modbus-bind` still overrides it at run time), address and port: all
#      interfaces, localhost, or the address of one interface (Ethernet, Wi-Fi, ...).
#
# The choices are saved in build-options.env (not committed) and read by
# crates/can2modbus-core/build.rs; the saved ones are offered as defaults the
# next time. Then:
#
#   - check the map against the DBC file, generate the code and run the tests
#     (cargo test -p can2modbus-core -p can2modbus-cli);
#   - build the core and the CLI (release);
#   - build the desktop app (Tauri), unless --no-app.
#
# Usage: scripts/build.sh                     # asks
#        scripts/build.sh --can-interface sim --modbus-map inverter.csv --yes
# Same as scripts/build.ps1 on Windows.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

OPTIONS_FILE=build-options.env
# The Modbus map when none is saved (as in build.rs).
DEFAULT_MAP=SimpBMS.csv

die() {
  echo "error: $*" >&2
  exit 1
}

usage() {
  cat <<'EOF'
Usage: scripts/build.sh [options]

  --can-interface IF   default CAN interface: can0 (SocketCAN, Linux), slcan
                       (first CANable found), slcan:<port>, or a simulator:
                       sim (sweeps the map's signals), bms-sim (SimpBMS),
                       inv-sim (DTI HV500 inverter)
  --modbus-map FILE    Modbus map in dbc/, e.g. SimpBMS.csv (the default), or none
  --modbus-bind ADDR:PORT
                       default Modbus TCP address with its port: 0.0.0.0:502
                       (the default, all interfaces), 127.0.0.1:502 (this
                       computer only) or one interface's, e.g. 192.168.1.20:502
  -y, --yes            don't ask: use the options given, else the saved ones
  --no-app             don't build the desktop app
  -h, --help           this help
EOF
}

can_interface=""
modbus_map=""
modbus_bind=""
ask=true
build_app=true
while [[ $# -gt 0 ]]; do
  case "$1" in
    --can-interface) can_interface="${2:?--can-interface needs a value}"; shift 2 ;;
    --modbus-map) modbus_map="${2:?--modbus-map needs a value}"; shift 2 ;;
    --modbus-bind) modbus_bind="${2:?--modbus-bind needs a value}"; shift 2 ;;
    -y | --yes) ask=false; shift ;;
    --no-app) build_app=false; shift ;;
    -h | --help) usage; exit 0 ;;
    *) usage >&2; die "unknown option: $1" ;;
  esac
done
# Nobody to ask (e.g. CI): use what is given or saved.
if [[ ! -t 0 ]]; then
  ask=false
fi

# --- saved options -----------------------------------------------------------

saved() {
  [[ -f "$OPTIONS_FILE" ]] || return 0
  sed -n "s/^[[:space:]]*$1[[:space:]]*=[[:space:]]*//p" "$OPTIONS_FILE" | tail -n 1 | tr -d '"\r'
}

is_linux=false
if [[ "$(uname -s)" == Linux ]]; then
  is_linux=true
fi

if $is_linux; then
  platform_default=can0
else
  platform_default=slcan
fi
saved_can="$(saved CAN_INTERFACE)"
saved_map="$(saved MODBUS_MAP)"
saved_bind="$(saved MODBUS_BIND)"
# The Modbus address when none is saved (as in build.rs).
DEFAULT_BIND=0.0.0.0:502

is_wsl=false
if grep -qi microsoft /proc/sys/kernel/osrelease 2>/dev/null; then
  is_wsl=true
fi

# Map files that have a DBC file next to them.
maps=()
for csv in dbc/*.csv; do
  if [[ -f "$csv" && -f "${csv%.csv}.dbc" ]]; then
    maps+=("$(basename "$csv")")
  fi
done

# Every DBC file needs its Modbus map file (dbc/<name>.csv), even if another
# map is chosen: stop here rather than leave it out without a word.
missing_maps=()
for dbc in dbc/*.dbc; do
  if [[ -f "$dbc" && ! -f "${dbc%.dbc}.csv" ]]; then
    missing_maps+=("${dbc%.dbc}.csv")
  fi
done
if [[ ${#missing_maps[@]} -gt 0 ]]; then
  echo "notice: Modbus map file does not exist:" >&2
  for csv in "${missing_maps[@]}"; do
    echo "  $csv (for ${csv%.csv}.dbc)" >&2
  done
  echo "Write it (format: README.md \"Modbus map\"; examples: the other dbc/*.csv), then run scripts/build.sh again." >&2
  exit 1
fi

# --- questions ---------------------------------------------------------------

# Asks `$1`; prints the answer, or `$2` if the answer is empty.
prompt() {
  local answer
  read -r -p "$1 [$2]: " answer
  echo "${answer:-$2}"
}

choose_can_interface() {
  local current="${saved_can:-$platform_default}"
  echo
  echo "CAN interface (the default; --can-interface still overrides it at run time)"
  local options=() labels=()
  if $is_linux; then
    options+=(socketcan)
    labels+=("SocketCAN, e.g. can0")
  fi
  options+=(slcan slcan-port sim bms-sim inv-sim)
  labels+=("SLCAN: the first CANable adapter found" "SLCAN on a given serial port"
    "Simulated traffic: every signal of the map sweeps through a range (no hardware)"
    "Simulated SimpBMS (no hardware; use map SimpBMS.csv)"
    "Simulated DTI HV500 inverter, obeys Modbus commands (no hardware; use map inverter.csv)")
  local kind
  case "$current" in
    sim | bms-sim | inv-sim) kind="$current" ;;
    slcan) kind=slcan ;;
    slcan:*) kind=slcan-port ;;
    *) kind=socketcan ;;
  esac
  local i default_choice=""
  for i in "${!options[@]}"; do
    echo "  $((i + 1))) ${labels[$i]}"
    if [[ "${options[$i]}" == "$kind" ]]; then
      default_choice=$((i + 1))
    fi
  done
  echo "  (now: $current)"
  local choice
  while true; do
    choice="$(prompt "Choice" "${default_choice:-1}")"
    if [[ "$choice" =~ ^[0-9]+$ ]] && ((choice >= 1 && choice <= ${#options[@]})); then
      break
    fi
    echo "Enter a number from 1 to ${#options[@]}."
  done
  case "${options[$((choice - 1))]}" in
    socketcan)
      local name_default=can0
      if [[ "$current" != slcan* && "$current" != *sim ]]; then
        name_default="$current"
      fi
      ip -brief link show type can 2>/dev/null | awk '{print "  found: " $1 " (" $2 ")"}' || true
      can_interface="$(prompt "SocketCAN interface" "$name_default")"
      ;;
    slcan) can_interface=slcan ;;
    slcan-port)
      local port_default=""
      if [[ "$current" == slcan:* ]]; then
        port_default="${current#slcan:}"
      fi
      local ports
      ports="$(ls /dev/ttyACM* /dev/ttyUSB* /dev/cu.usbmodem* 2>/dev/null || true)"
      if [[ -n "$ports" ]]; then
        echo "  serial ports here: $(echo "$ports" | tr '\n' ' ')"
      fi
      local port=""
      while [[ -z "$port" ]]; do
        port="$(prompt "Serial port (e.g. /dev/ttyACM0, COM5)" "$port_default")"
      done
      can_interface="slcan:$port"
      ;;
    sim | bms-sim | inv-sim) can_interface="${options[$((choice - 1))]}" ;;
  esac
}

# The map whose device a simulator simulates, if any.
simulator_map() {
  case "$1" in
    bms-sim) echo SimpBMS.csv ;;
    inv-sim) echo inverter.csv ;;
  esac
}

choose_modbus_map() {
  # A simulator's own map first, then the saved one, then the default.
  local current
  current="$(simulator_map "$can_interface")"
  current="${current:-${saved_map:-$DEFAULT_MAP}}"
  echo
  echo "Modbus map (dbc/<name>.csv, checked against dbc/<name>.dbc)"
  local i default_choice=$((${#maps[@]} + 1))
  for i in "${!maps[@]}"; do
    local rows
    # Rows that aren't blank or # comments, less the header.
    rows=$(($(grep -cvE '^[[:space:]]*(#|$)' "dbc/${maps[$i]}") - 1))
    echo "  $((i + 1))) ${maps[$i]} ($rows signals)"
    if [[ "${maps[$i]}" == "${current#dbc/}" || "${maps[$i]}" == "${current#dbc/}.csv" ]]; then
      default_choice=$((i + 1))
    fi
  done
  echo "  $((${#maps[@]} + 1))) none (heartbeat registers only)"
  local choice
  while true; do
    choice="$(prompt "Choice" "$default_choice")"
    if [[ "$choice" =~ ^[0-9]+$ ]] && ((choice >= 1 && choice <= ${#maps[@]} + 1)); then
      break
    fi
    echo "Enter a number from 1 to $((${#maps[@]} + 1))."
  done
  if ((choice == ${#maps[@]} + 1)); then
    modbus_map=none
  else
    modbus_map="${maps[$((choice - 1))]}"
  fi
}

# What kind of network an interface is on: Wi-Fi, Ethernet, Virtual (VMs,
# containers, VPNs) or WSL (the virtual network of WSL 2).
interface_kind() {
  local name="$1"
  if [[ -d "/sys/class/net/$name/wireless" || -e "/sys/class/net/$name/phy80211" ]]; then
    echo Wi-Fi
    return
  fi
  case "$name" in
    docker* | br-* | virbr* | veth* | vnet* | tun* | tap* | wg* | zt* | tailscale* | lxc* | cni* | vmnet* | utun* | bridge*)
      echo Virtual
      return
      ;;
  esac
  if $is_wsl && [[ "$name" == eth* ]]; then
    echo WSL
    return
  fi
  if [[ "$(uname -s)" == Darwin ]] && command -v networksetup >/dev/null; then
    local port
    port="$(networksetup -listallhardwareports 2>/dev/null |
      awk -v dev="$name" '/^Hardware Port: /{p = substr($0, 16)} $0 == "Device: " dev {print p}')"
    case "$port" in
      Wi-Fi | AirPort) echo Wi-Fi ;;
      "" | *Ethernet* | *LAN*) echo Ethernet ;;
      *) echo "$port" ;;
    esac
    return
  fi
  echo Ethernet
}

# The IPv4 addresses of this computer's network interfaces (not loopback or
# link-local), as "kind|interface|address" lines.
network_addresses() {
  if command -v ip >/dev/null; then
    local _num ifname _family cidr _rest
    ip -4 -o addr show scope global 2>/dev/null |
      while read -r _num ifname _family cidr _rest; do
        # Loopback (WSL gives it an extra address): already offered as 127.0.0.1.
        if [[ "$ifname" == lo* ]]; then
          continue
        fi
        echo "$(interface_kind "$ifname")|$ifname|${cidr%/*}"
      done
  elif command -v ifconfig >/dev/null; then
    local line ifname=""
    ifconfig 2>/dev/null | while IFS= read -r line; do
      if [[ "$line" =~ ^([A-Za-z0-9]+): ]]; then
        ifname="${BASH_REMATCH[1]}"
      elif [[ "$line" =~ inet\ ([0-9.]+) && "${BASH_REMATCH[1]}" != 127.* && "${BASH_REMATCH[1]}" != 169.254.* ]]; then
        echo "$(interface_kind "$ifname")|$ifname|${BASH_REMATCH[1]}"
      fi
    done
  fi
}

# Who can reach the Modbus server on an interface of this kind.
kind_description() {
  case "$1" in
    Wi-Fi) echo "clients on this Wi-Fi network" ;;
    Ethernet) echo "clients on this wired network" ;;
    Virtual) echo "a virtual network (VM, container or VPN)" ;;
    WSL) echo "WSL's virtual network: Windows on this PC only (127.0.0.1 also reaches it)" ;;
    *) echo "clients on this network" ;;
  esac
}

choose_modbus_bind() {
  local current="${saved_bind:-$DEFAULT_BIND}"
  local current_ip="${current%:*}" current_port="${current##*:}"
  echo
  echo "Modbus TCP address (where clients such as ModScan connect; --modbus-bind still overrides it at run time)"
  local localhost_note="this computer only"
  if $is_wsl; then
    localhost_note="this computer only; Windows programs too (WSL forwards localhost)"
  fi
  local ips=(0.0.0.0 127.0.0.1)
  local labels=("0.0.0.0        all interfaces: every network below and localhost; keeps working when addresses change"
    "127.0.0.1      localhost: $localhost_note")
  local kind ifname ip
  while IFS='|' read -r kind ifname ip; do
    ips+=("$ip")
    labels+=("$(printf '%-14s %s (%s): %s' "$ip" "$kind" "$ifname" "$(kind_description "$kind")")")
  done < <(network_addresses)
  local i default_choice=""
  for i in "${!ips[@]}"; do
    if [[ "${ips[$i]}" == "$current_ip" ]]; then
      default_choice=$((i + 1))
    fi
  done
  # A saved address this computer no longer has (e.g. another network).
  if [[ -z "$default_choice" ]]; then
    ips+=("$current_ip")
    labels+=("$(printf '%-14s %s' "$current_ip" "saved, but not an address of this computer now")")
    default_choice=${#ips[@]}
  fi
  for i in "${!ips[@]}"; do
    echo "  $((i + 1))) ${labels[$i]}"
  done
  if [[ ${#ips[@]} -gt 2 ]]; then
    echo "  (an interface's address can change, e.g. with DHCP; 0.0.0.0 doesn't)"
  fi
  local choice
  while true; do
    choice="$(prompt "Choice" "$default_choice")"
    if [[ "$choice" =~ ^[0-9]+$ ]] && ((choice >= 1 && choice <= ${#ips[@]})); then
      break
    fi
    echo "Enter a number from 1 to ${#ips[@]}."
  done
  local port
  while true; do
    port="$(prompt "Port (502 is the Modbus TCP standard)" "$current_port")"
    if [[ "$port" =~ ^[0-9]+$ ]] && ((port >= 1 && port <= 65535)); then
      break
    fi
    echo "Enter a port from 1 to 65535."
  done
  modbus_bind="${ips[$((choice - 1))]}:$port"
}

if [[ -z "$can_interface" ]]; then
  if $ask; then
    choose_can_interface
  else
    can_interface="${saved_can:-$platform_default}"
  fi
fi
if [[ -z "$modbus_map" ]]; then
  if $ask; then
    choose_modbus_map
  elif [[ -n "$saved_map" ]]; then
    modbus_map="$saved_map"
  elif [[ ${#maps[@]} -eq 1 ]]; then
    modbus_map="${maps[0]}"
  elif [[ ${#maps[@]} -eq 0 ]]; then
    modbus_map=none
  elif [[ " ${maps[*]} " == *" $DEFAULT_MAP "* ]]; then
    modbus_map="$DEFAULT_MAP"
  else
    die "several Modbus maps (${maps[*]}): choose one with --modbus-map"
  fi
fi
if [[ -z "$modbus_bind" ]]; then
  if $ask; then
    choose_modbus_bind
  else
    modbus_bind="${saved_bind:-$DEFAULT_BIND}"
  fi
fi

# The same checks as build.rs, before saving, so a typo isn't offered as the
# default next time.
case "$can_interface" in
  sim | bms-sim | inv-sim | slcan) ;;
  slcan:) die "no serial port after slcan:" ;;
  slcan:*) ;;
  *)
    if [[ ! "$can_interface" =~ ^[A-Za-z0-9._-]{1,15}$ ]]; then
      die "CAN interface '$can_interface': expected can0 etc., slcan, slcan:<port>, sim, bms-sim or inv-sim"
    fi
    if ! $is_linux; then
      die "CAN interface '$can_interface': SocketCAN is only available on Linux; use slcan or a simulator (sim, bms-sim, inv-sim)"
    fi
    ;;
esac
modbus_map="${modbus_map#dbc/}"
if [[ "$modbus_map" != none && "$modbus_map" != *.csv ]]; then
  modbus_map="$modbus_map.csv"
fi
if [[ "$modbus_map" != none && " ${maps[*]} " != *" $modbus_map "* ]]; then
  die "Modbus map '$modbus_map': no dbc/$modbus_map with a DBC file next to it (choose from: ${maps[*]} none)"
fi
# The address always includes the port.
if [[ "$modbus_bind" =~ ^[0-9.]+$ || "$modbus_bind" =~ ^\[.*\]$ ]]; then
  die "Modbus address '$modbus_bind': no port; add it, e.g. $modbus_bind:502"
fi
if [[ ! "$modbus_bind" =~ ^([0-9]{1,3}\.){3}[0-9]{1,3}:([0-9]{1,5})$ && ! "$modbus_bind" =~ ^\[[0-9A-Fa-f:.]+\]:([0-9]{1,5})$ ]]; then
  die "Modbus address '$modbus_bind': expected an address and port, e.g. 0.0.0.0:502 or 127.0.0.1:502"
fi
bind_port="${modbus_bind##*:}"
if ((bind_port < 1 || bind_port > 65535)); then
  die "Modbus address '$modbus_bind': the port must be 1 to 65535"
fi
if $is_linux && ((bind_port < 1024)); then
  echo
  echo "note: on Linux, port $bind_port (below 1024) needs root or the CAP_NET_BIND_SERVICE capability, e.g."
  echo "  sudo setcap 'cap_net_bind_service=+ep' target/release/can2modbus"
  echo "  (again after each build), or run with --modbus-bind <address>:1502"
fi

# The desktop app on Linux needs the WebKitGTK/GTK development libraries
# (https://tauri.app/start/prerequisites/). Check now rather than failing in
# the middle of the app build.
APP_PACKAGES="libwebkit2gtk-4.1-dev libappindicator3-dev librsvg2-dev patchelf pkg-config"
missing_app_libraries() {
  if ! command -v pkg-config >/dev/null; then
    echo pkg-config
    return
  fi
  local module
  for module in webkit2gtk-4.1 gtk+-3.0 libsoup-3.0 librsvg-2.0; do
    if ! pkg-config --exists "$module"; then
      echo "$module"
    fi
  done
  if ! command -v patchelf >/dev/null; then
    echo patchelf
  fi
}
if $build_app && $is_linux; then
  missing="$(missing_app_libraries | tr '\n' ' ')"
  if [[ -n "$missing" ]]; then
    echo
    echo "The desktop app needs system libraries that are not installed: $missing"
    echo "On Debian/Ubuntu install them with:"
    echo "  sudo apt install $APP_PACKAGES"
    if $ask; then
      answer="$(prompt "Build without the desktop app? (y/n)" y)"
      if [[ ! "$answer" =~ ^[Yy] ]]; then
        die "install the libraries above, then run scripts/build.sh again"
      fi
      build_app=false
    else
      die "install the libraries above, or build without the app with --no-app"
    fi
  fi
fi

sim_map="$(simulator_map "$can_interface")"
if [[ -n "$sim_map" && "$modbus_map" != "$sim_map" ]]; then
  echo
  echo "warning: $can_interface simulates the device of $sim_map; with $modbus_map its frames won't show in the Modbus map"
fi

echo
echo "Build options:"
echo "  CAN interface : $can_interface"
echo "  Modbus map    : $modbus_map"
echo "  Modbus address: $modbus_bind"
echo "  Desktop app   : $($build_app && echo yes || echo no)"
if $ask; then
  answer="$(prompt "Build with these options? (y/n)" y)"
  if [[ ! "$answer" =~ ^[Yy] ]]; then
    die "cancelled; nothing was changed"
  fi
fi

cat >"$OPTIONS_FILE" <<EOF
# Build-time options, written by scripts/build.sh or scripts/build.ps1 and read
# by crates/can2modbus-core/build.rs. Not committed; run the script again to
# change them (or edit this file).
CAN_INTERFACE=$can_interface
MODBUS_MAP=$modbus_map
MODBUS_BIND=$modbus_bind
EOF
echo "Saved to $OPTIONS_FILE."

# --- check, generate, test, build ----------------------------------------------

steps=2
if $build_app; then
  steps=3
fi

step() {
  echo
  echo "==> [$1/$steps] $2"
}

tools=(cargo)
if $build_app; then
  tools+=(npm)
fi
for tool in "${tools[@]}"; do
  if ! command -v "$tool" >/dev/null; then
    if [[ "$tool" == cargo ]]; then
      hint="install Rust from https://rustup.rs"
    else
      hint="install Node.js from https://nodejs.org"
    fi
    die "$tool not found: $hint (the options are saved; run the script again with --yes)"
  fi
done

# build.rs checks the map (and stops the build on a mistake) and generates the
# code; the generated DBC round-trip tests and the map tests run here.
step 1 "Check the Modbus map, generate code and run the tests"
cargo test -p can2modbus-core -p can2modbus-cli

step 2 "Build the core and the CLI (release)"
cargo build --release -p can2modbus-core -p can2modbus-cli

if $build_app; then
  step 3 "Build the desktop app (Tauri; builds the frontend too)"
  if [[ ! -d node_modules ]]; then
    npm ci
  fi
  npm run app:build
fi

target_dir="${CARGO_TARGET_DIR:-target}"
echo
echo "Done:"
echo "  CLI : $target_dir/release/can2modbus"
if $build_app; then
  echo "  App : $target_dir/release/bundle/"
fi
