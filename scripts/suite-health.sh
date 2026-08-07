#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
DEFAULT_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"
ROOT="${ROOT:-$DEFAULT_ROOT}"
SWITCHBOARD_DB="${SWITCHBOARD_DB:-$ROOT/switchboard/.switchboard/switchboard.sqlite}"

need() {
  if ! command -v "$1" >/dev/null 2>&1; then
    printf 'missing binary: %s\n' "$1" >&2
    exit 1
  fi
}

check_json() {
  local label="$1"
  local file="$2"
  local filter="$3"
  if ! jq -e "$filter" "$file" >/dev/null; then
    printf 'failed: %s\n' "$label" >&2
    printf 'json was:\n' >&2
    cat "$file" >&2
    exit 1
  fi
  printf 'ok: %s\n' "$label"
}

make_git_repo() {
  local repo="$1"
  git -C "$repo" init -q
  git -C "$repo" config user.email suite-health@test.local
  git -C "$repo" config user.name "Suite Health"
}

TMP="$(mktemp -d)"
trap 'rm -rf "$TMP"' EXIT

for tool in probe latch atlas sentinel witness switchboard jq git; do
  need "$tool"
done

for tool in probe latch atlas sentinel witness switchboard; do
  "$tool" --version >/dev/null
  printf 'ok: %s --version\n' "$tool"
done

probe_repo="$TMP/probe-repo"
mkdir -p "$probe_repo"
printf '[package]\nname = "suite_probe"\nversion = "0.1.0"\nedition = "2021"\n' > "$probe_repo/Cargo.toml"
printf '# lock\n' > "$probe_repo/Cargo.lock"
probe --repo "$probe_repo" --format json scan > "$TMP/probe-scan.json"
check_json "probe scan contract" "$TMP/probe-scan.json" \
  '.ok == true and .scan.schema_version == "probe.scan.v1" and (.scan.suite_tools | length) >= 6 and (.scan.suggested_commands[0] | has("argv") and has("reason"))'
probe --repo "$probe_repo" --format json doctor > "$TMP/probe-doctor.json"
check_json "probe doctor contract" "$TMP/probe-doctor.json" \
  '.ok == true and .doctor.schema_version == "probe.doctor.v1" and (.doctor.status | type) == "string" and (.doctor.action_level | type) == "string" and (.doctor.gates | type) == "array"'

latch_repo="$TMP/latch-repo"
mkdir -p "$latch_repo"
latch --repo "$latch_repo" --actor suite --format json init > "$TMP/latch-init.json"
check_json "latch init contract" "$TMP/latch-init.json" '.ok == true'
latch --repo "$latch_repo" --actor suite --format json task add --to suite --title "suite health" --priority normal > "$TMP/latch-task.json"
check_json "latch task contract" "$TMP/latch-task.json" '.ok == true and (.task.id | type) == "string"'
latch --repo "$latch_repo" --actor suite --format json doctor --for suite > "$TMP/latch-doctor.json"
check_json "latch doctor contract" "$TMP/latch-doctor.json" \
  '.ok == true and .doctor.schema_version == "latch.doctor.v1" and (.doctor.status | type) == "string" and (.doctor.action_level | type) == "string" and (.doctor.gates | type) == "object" and (.doctor.recommended_commands | type) == "array"'
latch --repo "$latch_repo" --actor suite --format json context --for suite > "$TMP/latch-context.json"
check_json "latch context contract" "$TMP/latch-context.json" '.ok == true and (.context.actor == "suite")'

atlas_repo="$TMP/atlas-repo"
mkdir -p "$atlas_repo/src"
printf '[package]\nname = "suite_atlas"\nversion = "0.1.0"\nedition = "2021"\n' > "$atlas_repo/Cargo.toml"
printf 'pub mod util;\npub fn run() { util::helper(); }\n' > "$atlas_repo/src/lib.rs"
printf 'pub fn helper() {}\n' > "$atlas_repo/src/util.rs"
atlas --repo "$atlas_repo" --format json scan > "$TMP/atlas-scan.json"
check_json "atlas scan contract" "$TMP/atlas-scan.json" \
  '.ok == true and .index.schema_version == 2 and .stats.total_files >= 2'
atlas --repo "$atlas_repo" --format json doctor > "$TMP/atlas-doctor.json"
check_json "atlas doctor contract" "$TMP/atlas-doctor.json" \
  '.ok == true and (.health.status | type) == "string" and (.index.stale | type) == "boolean"'

sentinel_repo="$TMP/sentinel-repo"
mkdir -p "$sentinel_repo/src" "$sentinel_repo/tests"
printf '[package]\nname = "suite_sentinel"\nversion = "0.1.0"\nedition = "2021"\n' > "$sentinel_repo/Cargo.toml"
printf 'pub fn add(a:i32,b:i32)->i32{a+b}\n' > "$sentinel_repo/src/lib.rs"
printf '#[test]\nfn t(){assert_eq!(suite_sentinel::add(1,2),3)}\n' > "$sentinel_repo/tests/add.rs"
make_git_repo "$sentinel_repo"
git -C "$sentinel_repo" add -A
git -C "$sentinel_repo" commit -q -m init
sentinel --repo "$sentinel_repo" --format json scan > "$TMP/sentinel-scan.json"
check_json "sentinel scan contract" "$TMP/sentinel-scan.json" \
  '.ok == true and (.matrix.files | length) >= 1 and (.matrix_health.confidence | type) == "string"'
sentinel --repo "$sentinel_repo" --format json doctor > "$TMP/sentinel-doctor.json"
check_json "sentinel doctor contract" "$TMP/sentinel-doctor.json" \
  '.ok == true and .doctor.schema_version == "sentinel.doctor.v1" and (.doctor.status | type) == "string" and (.doctor.action_level | type) == "string" and (.doctor.gates | type) == "object" and (.doctor.recommendations | type) == "array"'

witness_repo="$TMP/witness-repo"
mkdir -p "$witness_repo"
make_git_repo "$witness_repo"
printf '# witness suite health\n' > "$witness_repo/README.md"
git -C "$witness_repo" add -A
git -C "$witness_repo" commit -q -m init
witness --repo "$witness_repo" --format json run --tag suite-health -- echo witness-ok > "$TMP/witness-run.json"
check_json "witness run contract" "$TMP/witness-run.json" \
  '.ok == true and (.evidence_id | type) == "string" and .passed == true'
witness_id="$(jq -r '.evidence_id' "$TMP/witness-run.json")"
witness --repo "$witness_repo" --format json verify "$witness_id" > "$TMP/witness-verify.json"
check_json "witness verify contract" "$TMP/witness-verify.json" \
  '.ok == true and .verified == true and .reason == "valid"'
witness --repo "$witness_repo" --format json doctor > "$TMP/witness-doctor.json"
check_json "witness doctor contract" "$TMP/witness-doctor.json" \
  '.ok == true and .doctor.schema_version == "witness.doctor.v1" and (.doctor.status | type) == "string" and (.doctor.action_level | type) == "string" and (.doctor.gates | type) == "object" and (.doctor.recommended_commands | type) == "array"'

switch_db="$TMP/switchboard.sqlite"
switchboard --db "$switch_db" --transport store send project.suite-health \
  --from agent.builder --display Builder --type finding --thread suite-health --to agent.reviewer \
  "suite health smoke" > "$TMP/switchboard-send.json"
check_json "switchboard send contract" "$TMP/switchboard-send.json" \
  '.seq == 1 and .room_id == "project.suite-health" and .type == "finding"'
switchboard --db "$switch_db" --transport store project bind project.suite-health "$latch_repo" \
  --latch-bin "$(command -v latch)" > "$TMP/switchboard-bind.json"
check_json "switchboard project bind contract" "$TMP/switchboard-bind.json" \
  '.room_id == "project.suite-health" and (.repo_path | type) == "string"'
switchboard --db "$switch_db" --transport store project actor-map project.suite-health agent.builder suite > "$TMP/switchboard-map.json"
check_json "switchboard actor map contract" "$TMP/switchboard-map.json" \
  '.switchboard_identity_id == "agent.builder" and .latch_actor == "suite"'
switchboard --db "$switch_db" --transport store history export \
  --project project.suite-health --thread suite-health --for agent.builder --format json > "$TMP/switchboard-history.json"
check_json "switchboard history contract" "$TMP/switchboard-history.json" \
  '.ok == true and .schema_version == "switchboard.project_history.v1" and .event_window.included == 1 and .event_window.truncated == false and .context_status.status == "live"'

if systemctl --user is-enabled switchboard >/dev/null 2>&1; then
  systemctl --user is-active switchboard >/dev/null
  printf 'ok: switchboard user service enabled and active\n'
else
  printf 'warn: switchboard user service is not enabled\n' >&2
fi

printf 'suite-health: ok\n'
