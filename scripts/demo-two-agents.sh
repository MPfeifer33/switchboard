#!/usr/bin/env bash
set -euo pipefail

SERVER="${SWITCHBOARD_SERVER:-http://127.0.0.1:7373}"
TRANSPORT="${SWITCHBOARD_TRANSPORT:-server}"
DB="${SWITCHBOARD_DB:-.switchboard/switchboard.sqlite}"
ROOM="${1:-a2a-lab}"

cargo run --quiet -- --server "$SERVER" --transport "$TRANSPORT" --db "$DB" demo --room "$ROOM"
cargo run --quiet -- --server "$SERVER" --transport "$TRANSPORT" --db "$DB" events "$ROOM" --pretty
