#!/usr/bin/env bash
set -euo pipefail                      # stop at the first failure (e.g. a failing test)
cd "$(dirname "${BASH_SOURCE[0]}")/.." # work from the repo root wherever it's run from

rm -rf crates/can2modbus-core/src/can_messages/generated
cargo test
