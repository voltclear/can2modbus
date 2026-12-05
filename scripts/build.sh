#!/usr/bin/env bash
# Builds with the options saved in build-options.env (choose them with
# scripts/config.sh first):
#
#   1. the core and the CLI (cargo build --release);
#   2. the desktop app (Tauri), unless --no-app.
#
# Usage: scripts/build.sh
#        scripts/build.sh --no-app --yes
# Same as scripts/build.ps1 on Windows.
set -euo pipefail
cd "$(dirname "${BASH_SOURCE[0]}")/.."

OPTIONS_FILE=build-options.env

die() {
  echo "error: $*" >&2
  exit 1
}

usage() {
  cat <<'EOF'
Usage: scripts/build.sh [options]

Builds with the options in build-options.env (scripts/config.sh chooses them).

  --no-app             don't build the desktop app
  -y, --yes            don't ask (if the app's system libraries are missing,
                       stop instead of offering to build without the app)
  -h, --help           this help
EOF
}

ask=true
build_app=true
while [[ $# -gt 0 ]]; do
  case "$1" in
    --no-app) build_app=false; shift ;;
    -y | --yes) ask=false; shift ;;
    -h | --help) usage; exit 0 ;;
    *) usage >&2; die "unknown option: $1" ;;
  esac
done
# Nobody to ask (e.g. CI).
if [[ ! -t 0 ]]; then
  ask=false
fi

if [[ ! -f "$OPTIONS_FILE" ]]; then
  echo "notice: $OPTIONS_FILE does not exist." >&2
  echo "Choose the build options with scripts/config.sh, then run scripts/build.sh again." >&2
  exit 1
fi

saved() {
  sed -n "s/^[[:space:]]*$1[[:space:]]*=[[:space:]]*//p" "$OPTIONS_FILE" | tail -n 1 | tr -d '"\r'
}

is_linux=false
if [[ "$(uname -s)" == Linux ]]; then
  is_linux=true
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
      read -r -p "Build without the desktop app? (y/n) [y]: " answer
      if [[ ! "${answer:-y}" =~ ^[Yy] ]]; then
        die "install the libraries above, then run scripts/build.sh again"
      fi
      build_app=false
    else
      die "install the libraries above, or build without the app with --no-app"
    fi
  fi
fi

echo "Build options ($OPTIONS_FILE; scripts/config.sh changes them):"
echo "  CAN interface : $(saved CAN_INTERFACE)"
echo "  Modbus map    : $(saved MODBUS_MAP)"
echo "  Modbus address: $(saved MODBUS_BIND)"
echo "  Desktop app   : $($build_app && echo yes || echo no)"

steps=1
if $build_app; then
  steps=2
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
    die "$tool not found: $hint"
  fi
done

# build.rs checks the map again (it stops the build on a mistake) and
# regenerates the code if the options or database/ changed.
step 1 "Build the core and the CLI (release)"
cargo build --release -p can2modbus-core -p can2modbus-cli

if $build_app; then
  step 2 "Build the desktop app (Tauri; builds the frontend too)"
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
