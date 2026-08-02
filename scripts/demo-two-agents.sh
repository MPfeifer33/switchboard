#!/usr/bin/env bash
set -euo pipefail

SERVER="${SWITCHBOARD_SERVER:-http://127.0.0.1:7373}"
ROOM="${1:-a2a-lab}"

cargo run --quiet -- --server "$SERVER" demo --room "$ROOM"
cargo run --quiet -- --server "$SERVER" events "$ROOM" --pretty

