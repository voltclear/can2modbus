#!/usr/bin/env bash
# Update the CAN2Modbus version in all places that carry it:
#   Cargo.toml (workspace.package), src-tauri/tauri.conf.json, package.json
# (plus the matching entries in Cargo.lock / package-lock.json, so CI's
# `--locked` / `npm ci` keep working).
#
# Usage: scripts/bump-version.sh            # prompts for the new version
#        scripts/bump-version.sh 1.2.3      # non-interactive
# shellcheck disable=SC2016  # awk programs are intentionally single-quoted
set -euo pipefail

ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
CARGO_TOML="$ROOT/Cargo.toml"
TAURI_CONF="$ROOT/src-tauri/tauri.conf.json"
PACKAGE_JSON="$ROOT/package.json"
CARGO_LOCK="$ROOT/Cargo.lock"
PACKAGE_LOCK="$ROOT/package-lock.json"

# MAJOR.MINOR.PATCH, each a non-negative integer without leading zeros.
VERSION_RE='^(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)$'

die() { echo "error: $*" >&2; exit 1; }

for f in "$CARGO_TOML" "$TAURI_CONF" "$PACKAGE_JSON"; do
  [[ -f "$f" ]] || die "missing file: $f"
done

# --- read current versions -------------------------------------------------

# `version = "x"` inside the [workspace.package] table of Cargo.toml.
cargo_version() {
  awk '
    /^\[/ { in_pkg = ($0 == "[workspace.package]") }
    in_pkg && /^version[[:space:]]*=/ {
      sub(/^[^"]*"/, ""); sub(/".*$/, ""); print; exit
    }' "$CARGO_TOML"
}

# Top-level `"version": "x"` of a JSON file (2-space indented key).
json_version() {
  awk '/^  "version"[[:space:]]*:/ {
      sub(/^[^:]*:[[:space:]]*"/, ""); sub(/".*$/, ""); print; exit
    }' "$1"
}

v_cargo="$(cargo_version)"
v_tauri="$(json_version "$TAURI_CONF")"
v_npm="$(json_version "$PACKAGE_JSON")"

printf '%-28s %s\n' "Cargo.toml" "${v_cargo:-<not found>}" \
                    "src-tauri/tauri.conf.json" "${v_tauri:-<not found>}" \
                    "package.json" "${v_npm:-<not found>}"

[[ -n "$v_cargo" && -n "$v_tauri" && -n "$v_npm" ]] \
  || die "could not read the version from every file"
[[ "$v_cargo" == "$v_tauri" && "$v_cargo" == "$v_npm" ]] \
  || die "versions do not match; fix them by hand before bumping"

current="$v_cargo"
echo "Current version: $current"

# --- get and validate the new version -------------------------------------

if [[ $# -ge 1 ]]; then
  new="$1"
else
  read -r -p "New version (MAJOR.MINOR.PATCH): " new
fi
new="${new#v}"   # tolerate a leading "v"

[[ "$new" =~ $VERSION_RE ]] \
  || die "invalid version '$new': expected MAJOR.MINOR.PATCH, each an integer (e.g. 1.4.0)"
[[ "$new" != "$current" ]] || die "new version is the same as the current one ($current)"

# --- update files ----------------------------------------------------------

# Run awk on a file and replace it in place (portable: no `sed -i`).
rewrite() {
  local file="$1"; shift
  local tmp
  tmp="$(mktemp "${file}.XXXXXX")"
  if awk "$@" "$file" >"$tmp"; then
    cat "$tmp" >"$file"   # keep the original file's permissions
    rm -f "$tmp"
  else
    rm -f "$tmp"
    die "failed to update $file"
  fi
}

rewrite "$CARGO_TOML" -v new="$new" '
  /^\[/ { in_pkg = ($0 == "[workspace.package]") }
  in_pkg && !done && /^version[[:space:]]*=/ { sub(/"[^"]*"/, "\"" new "\""); done = 1 }
  { print }'

for f in "$TAURI_CONF" "$PACKAGE_JSON"; do
  rewrite "$f" -v new="$new" '
    !done && /^  "version"[[:space:]]*:/ { sub(/: *"[^"]*"/, ": \"" new "\""); done = 1 }
    { print }'
done

# Cargo.lock: the version line following each workspace crate's name.
if [[ -f "$CARGO_LOCK" ]]; then
  rewrite "$CARGO_LOCK" -v new="$new" -v old="$current" '
    /^name = "can2modbus-(core|cli|app)"$/ { ours = 1; print; next }
    ours && $0 == "version = \"" old "\"" { $0 = "version = \"" new "\"" }
    { ours = 0; print }'
fi

# package-lock.json: the root project entries (before any node_modules entry).
if [[ -f "$PACKAGE_LOCK" ]]; then
  rewrite "$PACKAGE_LOCK" -v new="$new" -v old="$current" '
    /"node_modules\// { deps = 1 }
    !deps && $0 ~ "^ *\"version\": \"" old "\"," { sub("\"" old "\"", "\"" new "\"") }
    { print }'
fi

# --- verify ----------------------------------------------------------------

[[ "$(cargo_version)" == "$new" && "$(json_version "$TAURI_CONF")" == "$new" \
   && "$(json_version "$PACKAGE_JSON")" == "$new" ]] \
  || die "verification failed; check the files with 'git diff'"

echo "Updated $current -> $new in Cargo.toml, src-tauri/tauri.conf.json, package.json (and lock files)."
echo "Next: git commit -am \"Release v$new\" && git tag v$new"
