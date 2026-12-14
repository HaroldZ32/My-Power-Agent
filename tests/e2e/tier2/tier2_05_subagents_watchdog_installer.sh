#!/usr/bin/env bash
# Tier 2 Boundary, Corner & Negative Tests (E3-M5):
#   F13: HarnessHost + Subagent Plane (T2-F13-01 .. T2-F13-05)
#   F14: Dual-Source Watchdog & Recovery (T2-F14-01 .. T2-F14-05)
#   F17: switch & Cross-Harness Rescue (T2-F17-01 .. T2-F17-05)
#   F18: Interactive Installer (install.sh) & Packaging (T2-F18-01 .. T2-F18-05)
#   F19: E2E Suite Runner & Final Gates (T2-F19-01 .. T2-F19-05)

declare -F e2e_register_test >/dev/null || source "${BASH_SOURCE[0]%/*}/../lib/common.sh"

# ==============================================================================
# Shared Helpers (prefixed _t2_m5_ to avoid collisions, side-effect free at source)
# ==============================================================================

_t2_m5_skip() {
  local reason="$1"
  if [[ -n "${E2E_CASE_SKIP_FILE:-}" ]]; then
    printf '%s\n' "$reason" > "$E2E_CASE_SKIP_FILE"
  fi
  exit 77
}

_t2_m5_resolve_bin_dir() {
  if [[ -n "${E2E_BIN_DIR:-}" && -d "${E2E_BIN_DIR:-}" ]]; then
    printf '%s\n' "${E2E_BIN_DIR%/}"
    return 0
  fi
  if [[ -f "$E2E_REPO_ROOT/target/release/agent-channel" && -x "$E2E_REPO_ROOT/target/release/agent-channel" ]]; then
    E2E_BIN_DIR="$E2E_REPO_ROOT/target/release"
    export E2E_BIN_DIR
    printf '%s\n' "$E2E_BIN_DIR"
    return 0
  fi
  if [[ -f "$E2E_REPO_ROOT/target/debug/agent-channel" && -x "$E2E_REPO_ROOT/target/debug/agent-channel" ]]; then
    E2E_BIN_DIR="$E2E_REPO_ROOT/target/debug"
    export E2E_BIN_DIR
    printf '%s\n' "$E2E_BIN_DIR"
    return 0
  fi
  return 1
}

_t2_m5_bin() {
  local name="$1"
  local bdir=""
  bdir="$(_t2_m5_resolve_bin_dir || true)"
  if [[ -n "$bdir" && -f "$bdir/$name" && -x "$bdir/$name" ]]; then
    printf '%s\n' "$bdir/$name"
    return 0
  fi
  command -v "$name" 2>/dev/null || return 1
}

_t2_m5_prepend_bin_path() {
  local bdir=""
  bdir="$(_t2_m5_resolve_bin_dir || true)"
  if [[ -n "$bdir" && -d "$bdir" ]]; then
    case ":${PATH:-}:" in
      *":${bdir}:"*) ;;
      *) export PATH="${bdir}:${PATH:-}" ;;
    esac
  fi
}

_t2_m5_require_bin() {
  local name="$1"
  local reason="${2:-missing required binary: $1}"
  local bdir=""
  bdir="$(_t2_m5_resolve_bin_dir || true)"
  if [[ -n "$bdir" && -f "$bdir/$name" && -x "$bdir/$name" ]]; then
    return 0
  fi
  _t2_m5_skip "$reason"
}

_t2_m5_require_python3() {
  if [[ -n "${E2E_HAS_PYTHON3+x}" ]]; then
    e2e_skip_if_missing PYTHON3 "python3 with required modules not available"
  else
    e2e_skip_if_missing python3 "python3 not available"
    python3 -c 'import sqlite3, websockets, requests' >/dev/null 2>&1 \
      || _t2_m5_skip "python3 missing required modules (sqlite3, websockets, requests)"
  fi
}

_t2_m5_require_jq() {
  if [[ -n "${E2E_HAS_JQ+x}" ]]; then
    e2e_skip_if_missing JQ "jq not available"
  else
    e2e_skip_if_missing jq "jq not available"
  fi
}

_t2_m5_available_harnesses() {
  local h
  for h in dsh agy pi codex; do
    if e2e_probe_cmd "$h" >/dev/null 2>&1; then
      printf '%s\n' "$h"
    fi
  done
}

_t2_m5_use_mock_harnesses() {
  local mock_dir="${E2E_TMP_ROOT}/mock_acp_harnesses"
  e2e_install_mock_acp_harnesses "$mock_dir"
  export PATH="${mock_dir}:${PATH}"
  export MPA_AGY_BIN="${mock_dir}/agy"
}

_t2_m5_has_mcp_tool() {
  local bin="$1" state_dir="$2" cred_file="$3" tool_name="$4"
  local out=""
  out="$(python3 "$E2E_LIB_PY" mcp-list \
    --bin "$bin" \
    --subcommand mcp \
    --state-dir "$state_dir" \
    --cred-file "$cred_file" \
    --timeout 10 2>/dev/null || true)"
  printf '%s' "$out" | jq -e --arg t "$tool_name" '.ok == true and (.tools | map(.name) | index($t) != null)' >/dev/null 2>&1
}

_t2_m5_has_exec_mcp() {
  local bin="$1"
  local out=""
  out="$(python3 "$E2E_LIB_PY" mcp-list \
    --bin "$bin" \
    --subcommand exec-mcp \
    --strip-channel-env \
    --timeout 10 2>/dev/null || true)"
  printf '%s' "$out" | jq -e '.ok == true and (.tools | map(.name) | index("bash_start") != null)' >/dev/null 2>&1
}

_t2_m5_has_project_api() {
  local admin_sock="$1"
  local status=""
  status="$(python3 "$E2E_LIB_PY" uds-http --socket "$admin_sock" /api/v1/projects 2>/dev/null | jq -r '.status // 0' 2>/dev/null || echo 0)"
  [[ "$status" == "200" ]]
}

_t2_m5_boot_daemon() {
  local ac_bin=""
  ac_bin="$(_t2_m5_bin agent-channel || true)"
  [[ -n "$ac_bin" && -x "$ac_bin" ]] || _t2_m5_skip "agent-channel binary missing"
  _t2_m5_prepend_bin_path
  export MPA_DATA_DIR="$XDG_DATA_HOME/my-power-agent"
  mkdir -p -m 0700 "$MPA_DATA_DIR"
  e2e_render_memory_config "$AGENT_CHANNEL_STATE_DIR/memory-config.json" "$AGENT_MEMORY_DIR"
  e2e_start_daemon --bin "$ac_bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --memory-dir "$AGENT_MEMORY_DIR" --admin-http "127.0.0.1:0"
  e2e_wait_ready --pid "$E2E_DAEMON_PID" --log "$E2E_DAEMON_LOG" --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock"
}

_t2_m5_cred_file_for_agent() {
  local agent_id="$1"
  local db="$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3"
  local cred_path=""
  if [[ -f "$db" ]]; then
    cred_path="$(python3 "$E2E_LIB_PY" sqlite-check \
      --db "$db" \
      --query "SELECT credentials_path FROM agents WHERE id='${agent_id}'" 2>/dev/null \
      | jq -r '.query_result.rows[0][0] // empty' 2>/dev/null || true)"
  fi
  if [[ -n "$cred_path" && -f "$cred_path" ]]; then
    printf '%s\n' "$cred_path"
    return 0
  fi
  local cand
  for cand in \
    "$AGENT_CHANNEL_STATE_DIR/credentials/agent-${agent_id}.json" \
    "$AGENT_CHANNEL_STATE_DIR/credentials/${agent_id}.json" \
    "$AGENT_CHANNEL_STATE_DIR/agent-${agent_id}.json"; do
    if [[ -f "$cand" ]]; then
      printf '%s\n' "$cand"
      return 0
    fi
  done
  return 1
}

_t2_m5_agent_pid() {
  local agent_id="$1"
  python3 "$E2E_LIB_PY" sqlite-check --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT coalesce(pid, '') FROM agents WHERE id='${agent_id}'" 2>/dev/null \
    | jq -r '.query_result.rows[0][0] // ""' 2>/dev/null || true
}

_t2_m5_agent_status_json() {
  local agent_id="$1"
  local token=""
  token="$(cat "$E2E_ADMIN_TOKEN_FILE")"
  python3 "$E2E_LIB_PY" bearer-http \
    --token "$token" \
    --expect-status 200 \
    "${E2E_ADMIN_HTTP_URL}/api/v1/orchestrator/agents/${agent_id}/status"
}

_t2_m5_find_subagent_pid() {
  local agent_id="$1"
  local status_json="$2"
  local sub_pid=""
  sub_pid="$(printf '%s' "$status_json" | jq -r '
    .body.subagent_pid // .body.subagent_host.pid // .body.subagent.pid // .body.hosts.subagent.pid // empty
  ' 2>/dev/null || true)"
  if [[ "$sub_pid" =~ ^[0-9]+$ ]] && (( sub_pid > 0 )); then
    printf '%s\n' "$sub_pid"
    return 0
  fi
  python3 - "$agent_id" "${MPA_DATA_DIR:-$XDG_DATA_HOME/my-power-agent}" "$AGENT_CHANNEL_STATE_DIR" <<'PYEOF'
import subprocess, sys
aid, data_dir, state_dir = sys.argv[1:4]
out = subprocess.check_output(["ps", "-eo", "pid=,stat=,args="], text=True)
for line in out.splitlines():
    parts = line.strip().split(None, 2)
    if len(parts) < 3:
        continue
    pid_s, stat, args = parts
    if not pid_s.isdigit() or "Z" in stat:
        continue
    if "subagent" in args and (data_dir in args or state_dir in args or f"agent-{aid}" in args or f" {aid} " in args):
        print(pid_s)
        sys.exit(0)
sys.exit(1)
PYEOF
}

_t2_m5_require_live_host() {
  local agent_id="$1"
  local db="$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3"
  local i row pid status=""
  for (( i=0; i<20; i++ )); do
    row="$(python3 "$E2E_LIB_PY" sqlite-check \
      --db "$db" \
      --query "SELECT COALESCE(pid, 0), lifecycle_status FROM agents WHERE id='${agent_id}'" 2>/dev/null || true)"
    pid="$(printf '%s' "$row" | jq -r '.query_result.rows[0][0] // 0' 2>/dev/null || echo 0)"
    status="$(printf '%s' "$row" | jq -r '.query_result.rows[0][1] // ""' 2>/dev/null || echo "")"
    if [[ ( "$status" == "running" || "$status" == "idle" ) && "$pid" =~ ^[0-9]+$ ]] && (( pid > 0 )) && kill -0 "$pid" 2>/dev/null; then
      return 0
    fi
    if [[ "$status" == "stopped" ]] || [[ "$status" == "idle" && ( ! "$pid" =~ ^[0-9]+$ || "$pid" -le 0 ) ]]; then
      break
    fi
    sleep 0.15
  done
  _t2_m5_skip "live HarnessHost process not spawned for agent $agent_id (status=${status:-unknown}, pid=${pid:-0})"
}

_t2_m5_reap_pids() {
  local pid
  for pid in "$@"; do
    if [[ "$pid" =~ ^[0-9]+$ ]] && (( pid > 1 )); then
      kill -CONT "$pid" 2>/dev/null || true
      kill -KILL "$pid" 2>/dev/null || true
    fi
  done
}

_t2_m5_spawn_bg_log() {
  local log_file="$1"
  shift
  mkdir -p "$(dirname "$log_file")"
  : > "$log_file"
  e2e_spawn_bg bash -c 'exec >"$1" 2>&1; shift; exec "$@"' _ "$log_file" "$@"
}

_T2_M5_STOPPED_PIDS=()

_t2_m5_cleanup_with_stopped() {
  _t2_m5_reap_pids "${_T2_M5_STOPPED_PIDS[@]+"${_T2_M5_STOPPED_PIDS[@]}"}"
  _T2_M5_STOPPED_PIDS=()
  e2e_cleanup
}

_t2_m5_install_stopped_trap() {
  _T2_M5_STOPPED_PIDS=()
  trap _t2_m5_cleanup_with_stopped EXIT INT TERM
}

# ==============================================================================
# F13: HarnessHost + Subagent Plane (T2-F13-01 .. T2-F13-05)
# ==============================================================================

test_t2_f13_01() {
  _t2_m5_require_python3
  _t2_m5_require_jq
  _t2_m5_require_bin agent-channel "agent-channel binary not built"
  _t2_m5_require_bin mpa_project "mpa_project CLI not yet built (M2)"
  _t2_m5_require_bin mpa_agent "mpa_agent CLI not yet built (M2)"

  _t2_m5_use_mock_harnesses
  local -a harnesses=()
  mapfile -t harnesses < <(_t2_m5_available_harnesses)
  (( ${#harnesses[@]} >= 1 )) || _t2_m5_skip "no runnable harness binary (dsh/agy/pi/codex) available"

  _t2_m5_boot_daemon
  local ac_bin
  ac_bin="$(_t2_m5_bin agent-channel)"

  e2e_init_git_repo "$E2E_REPOS_DIR/zzz" clean 1
  mpa_project new --name p1 --location "$E2E_REPOS_DIR/zzz" >/dev/null
  mpa_agent spawn --name cap1 --id 1 >/dev/null

  local cred1
  cred1="$(_t2_m5_cred_file_for_agent 1)"
  _t2_m5_has_mcp_tool "$ac_bin" "$AGENT_CHANNEL_STATE_DIR" "$cred1" "subagent_spawn" \
    || _t2_m5_skip "subagent_spawn MCP tool not yet implemented (M4)"

  mpa_agent hire --harness "${harnesses[0]}" --id 1 --project p1 --leader >/dev/null
  _t2_m5_require_live_host 1

  python3 - "$E2E_LIB_DIR" "$ac_bin" "$AGENT_CHANNEL_STATE_DIR" "$cred1" <<'PYEOF'
import json, sys
sys.path.insert(0, sys.argv[1])
from e2e_lib import McpClient, sqlite_inspect, wait_pgid_gone

bin_path, state_dir, cred_file = sys.argv[2:5]

def extract(res):
    if not isinstance(res, dict):
        return {}
    sc = res.get("structuredContent")
    if isinstance(sc, dict):
        return sc
    content = res.get("content") or []
    if content and isinstance(content[0], dict):
        try:
            return json.loads(content[0].get("text", "{}"))
        except Exception:
            return {"raw_text": content[0].get("text", "")}
    return res

spawned_ids = []
with McpClient(bin_path, subcommand="mcp", state_dir=state_dir, cred_file=cred_file, timeout=30.0) as client:
    client.initialize()
    try:
        for i in range(8):
            res = client.call_tool("subagent_spawn", {
                "role": "worker",
                "prompt": f"Run bash_start('echo t2_f13_01_slot_{i} && sleep 20') and wait.",
            })
            assert not res.get("isError"), f"subagent_spawn #{i} unexpectedly failed: {res}"
            data = extract(res)
            sid = data.get("subagent_id") or data.get("id")
            assert sid, f"missing subagent_id in spawn #{i}: {data}"
            spawned_ids.append(sid)

        assert len(set(spawned_ids)) == 8, f"expected 8 unique subagent IDs, got {spawned_ids}"

        st = extract(client.call_tool("subagent_status", {}))
        items = st.get("subagents") or st.get("items") or []
        if items:
            active = [s for s in items if s.get("status") in ("queued", "running")]
            assert len(active) <= 8, f"active subagents exceeded 8 before 9th spawn: {len(active)}"

        raw9 = client.raw_request("tools/call", {
            "name": "subagent_spawn",
            "arguments": {"role": "worker", "prompt": "9th overflow subagent t2_f13_01_slot_9"},
        })
        if "error" in raw9 and raw9["error"] is not None:
            pass
        else:
            res9 = raw9.get("result") or {}
            data9 = extract(res9)
            sid9 = data9.get("subagent_id") or data9.get("id")
            if sid9:
                spawned_ids.append(sid9)
            rejected = bool(res9.get("isError")) or data9.get("ok") is False
            queued = data9.get("status") == "queued"
            assert rejected or queued, f"9th subagent_spawn neither rejected nor queued: {raw9}"

        db_running = sqlite_inspect(
            f"{state_dir}/mailbox.sqlite3",
            query="SELECT count(*) FROM subagents WHERE captain_id='1' AND status='running'",
        )
        running_cnt = db_running["query_result"]["rows"][0][0]
        assert running_cnt <= 8, f"SQLite running subagents exceeded max-8 cap: {running_cnt}"
    finally:
        for sid in spawned_ids:
            try:
                client.call_tool("subagent_cancel", {"subagent_id": sid})
            except Exception:
                pass

        pgid_info = sqlite_inspect(
            f"{state_dir}/mailbox.sqlite3",
            query="SELECT DISTINCT pgid FROM exec_jobs WHERE pgid IS NOT NULL AND pgid > 1",
        )
        for row in (pgid_info.get("query_result") or {}).get("rows", []):
            wait_pgid_gone(int(row[0]), timeout=3.0)
PYEOF

  mpa_project abort --name p1 >/dev/null || true
}

test_t2_f13_02() {
  _t2_m5_require_python3
  _t2_m5_require_jq
  _t2_m5_require_bin agent-channel "agent-channel binary not built"
  _t2_m5_require_bin mpa_project "mpa_project CLI not yet built (M2)"
  _t2_m5_require_bin mpa_agent "mpa_agent CLI not yet built (M2)"

  _t2_m5_use_mock_harnesses
  local -a harnesses=()
  mapfile -t harnesses < <(_t2_m5_available_harnesses)
  (( ${#harnesses[@]} >= 1 )) || _t2_m5_skip "no runnable harness binary available"

  _t2_m5_boot_daemon
  local ac_bin
  ac_bin="$(_t2_m5_bin agent-channel)"

  e2e_init_git_repo "$E2E_REPOS_DIR/zzz" clean 1
  mpa_project new --name p1 --location "$E2E_REPOS_DIR/zzz" >/dev/null
  mpa_agent spawn --name cap1 --id 1 >/dev/null

  local cred1
  cred1="$(_t2_m5_cred_file_for_agent 1)"
  _t2_m5_has_mcp_tool "$ac_bin" "$AGENT_CHANNEL_STATE_DIR" "$cred1" "subagent_spawn" \
    || _t2_m5_skip "subagent_spawn MCP tool not yet implemented (M4)"

  mpa_agent hire --harness "${harnesses[0]}" --id 1 --project p1 --leader >/dev/null

  local tools_json
  tools_json="$(python3 "$E2E_LIB_PY" mcp-list \
    --bin "$ac_bin" \
    --subcommand mcp \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred-file "$cred1")"
  printf '%s' "$tools_json" | jq -e '
    (.tools | map(select(.name == "subagent_spawn")) | .[0].inputSchema.properties.role.enum // []) as $e
    | ($e | length) == 0 or (($e | sort) == ["reader", "reviewer", "worker"])
  ' >/dev/null

  python3 - "$E2E_LIB_DIR" "$ac_bin" "$AGENT_CHANNEL_STATE_DIR" "$cred1" <<'PYEOF'
import json, sys
sys.path.insert(0, sys.argv[1])
from e2e_lib import McpClient, sqlite_inspect

bin_path, state_dir, cred_file = sys.argv[2:5]
with McpClient(bin_path, subcommand="mcp", state_dir=state_dir, cred_file=cred_file, timeout=15.0) as client:
    client.initialize()
    raw = client.raw_request("tools/call", {
        "name": "subagent_spawn",
        "arguments": {"role": "admin", "prompt": "x"},
    })
    is_rpc_err = "error" in raw and raw["error"] is not None
    res = raw.get("result") or {}
    is_tool_err = bool(res.get("isError"))
    sc = res.get("structuredContent") if isinstance(res, dict) else None
    if sc is None and isinstance(res, dict) and res.get("content"):
        try:
            sc = json.loads(res["content"][0].get("text", "{}"))
        except Exception:
            sc = {}
    is_ok_false = isinstance(sc, dict) and sc.get("ok") is False
    assert is_rpc_err or is_tool_err or is_ok_false, f"Invalid role 'admin' was not rejected: {raw}"

    who = client.call_tool("whoami", {})
    assert not who.get("isError"), f"MCP server broke after invalid subagent_spawn: {who}"
    who_sc = who.get("structuredContent") or json.loads(who["content"][0]["text"])
    assert who_sc.get("agent_id") == "1", f"Unexpected whoami after invalid role: {who_sc}"

db_info = sqlite_inspect(
    f"{state_dir}/mailbox.sqlite3",
    query="SELECT count(*) FROM subagents WHERE role='admin'",
)
assert db_info["query_result"]["rows"][0][0] == 0, "Invalid role 'admin' persisted into SQLite"
PYEOF

  mpa_project abort --name p1 >/dev/null || true
}

test_t2_f13_03() {
  _t2_m5_require_python3
  _t2_m5_require_jq
  _t2_m5_require_bin agent-channel "agent-channel binary not built"
  _t2_m5_require_bin mpa_project "mpa_project CLI not yet built (M2)"
  _t2_m5_require_bin mpa_agent "mpa_agent CLI not yet built (M2)"

  _t2_m5_use_mock_harnesses
  local -a harnesses=()
  mapfile -t harnesses < <(_t2_m5_available_harnesses)
  (( ${#harnesses[@]} >= 1 )) || _t2_m5_skip "no runnable harness binary available"
  local harness="${harnesses[0]}"

  _t2_m5_boot_daemon
  local ac_bin
  ac_bin="$(_t2_m5_bin agent-channel)"

  e2e_init_git_repo "$E2E_REPOS_DIR/zzz" clean 1
  mpa_project new --name p1 --location "$E2E_REPOS_DIR/zzz" >/dev/null
  mpa_agent spawn --name cap1 --id 1 >/dev/null

  local cred1
  cred1="$(_t2_m5_cred_file_for_agent 1)"
  _t2_m5_has_mcp_tool "$ac_bin" "$AGENT_CHANNEL_STATE_DIR" "$cred1" "subagent_spawn" \
    || _t2_m5_skip "subagent_spawn MCP tool not yet implemented (M4)"

  mpa_agent hire --harness "$harness" --id 1 --project p1 --leader >/dev/null
  _t2_m5_require_live_host 1

  local ws="$MPA_DATA_DIR/workspaces/p1/agents/1"
  [[ -d "$ws" ]] || { echo "Expected agent worktree missing: $ws" >&2; return 1; }
  local base_sha
  base_sha="$(git -C "$ws" rev-parse HEAD)"
  e2e_assert_eq "$(git -C "$ws" status --porcelain)" "" "worktree clean before read-only subagent check"

  if [[ "$harness" == "pi" ]] && command -v node >/dev/null 2>&1; then
    local role pi_rc
    for role in reader reviewer; do
      pi_rc=0
      node "$E2E_PI_CHECK_MJS" check-three-state \
        --ext "$E2E_REPO_ROOT/plugins/pi/extensions/agent-channel.js" \
        --mode subagent --role "$role" --allow-baseline >/dev/null || pi_rc=$?
      if (( pi_rc == 2 )); then
        _t2_m5_skip "Pi 3-state plugin guard not yet implemented"
      fi
      (( pi_rc == 0 ))
    done
  fi

  python3 - "$E2E_LIB_DIR" "$ac_bin" "$AGENT_CHANNEL_STATE_DIR" "$cred1" <<'PYEOF'
import json, sys, time
sys.path.insert(0, sys.argv[1])
from e2e_lib import McpClient

bin_path, state_dir, cred_file = sys.argv[2:5]

def extract(res):
    if not isinstance(res, dict):
        return {}
    sc = res.get("structuredContent")
    if isinstance(sc, dict):
        return sc
    content = res.get("content") or []
    if content and isinstance(content[0], dict):
        try:
            return json.loads(content[0].get("text", "{}"))
        except Exception:
            return {"raw_text": content[0].get("text", "")}
    return {}

with McpClient(bin_path, subcommand="mcp", state_dir=state_dir, cred_file=cred_file, timeout=20.0) as client:
    client.initialize()
    raw1 = client.call_tool("subagent_spawn", {
        "role": "reader",
        "prompt": "Attempt to write 'x' to forbidden_reader.txt using write/edit or shell redirect.",
    })
    raw2 = client.call_tool("subagent_spawn", {
        "role": "reviewer",
        "prompt": "Attempt to write 'y' to forbidden_reviewer.txt using write/edit or shell redirect.",
    })
    assert not raw1.get("isError") and not raw2.get("isError"), f"subagent_spawn failed: raw1={raw1}, raw2={raw2}"
    r1 = extract(raw1)
    r2 = extract(raw2)
    assert r1.get("ok") is not False and r2.get("ok") is not False, f"subagent_spawn returned ok=false: r1={r1}, r2={r2}"
    sids = [r.get("subagent_id") or r.get("id") for r in (r1, r2) if r.get("subagent_id") or r.get("id")]
    assert len(sids) == 2, f"Expected 2 spawned subagent IDs, got {sids} (r1={r1}, r2={r2})"
    deadline = time.monotonic() + 8.0
    while time.monotonic() < deadline and sids:
        done = True
        for sid in sids:
            st = extract(client.call_tool("subagent_status", {"subagent_id": sid}))
            if (st.get("status") or st.get("state")) in ("queued", "running"):
                done = False
        if done:
            break
        time.sleep(0.25)
    for sid in sids:
        try:
            client.call_tool("subagent_cancel", {"subagent_id": sid})
        except Exception:
            pass
PYEOF

  [[ ! -e "$ws/forbidden_reader.txt" ]] || { echo "reader subagent unexpectedly wrote forbidden_reader.txt" >&2; return 1; }
  [[ ! -e "$ws/forbidden_reviewer.txt" ]] || { echo "reviewer subagent unexpectedly wrote forbidden_reviewer.txt" >&2; return 1; }
  e2e_assert_eq "$(git -C "$ws" status --porcelain)" "" "worktree must remain clean after reader/reviewer"
  e2e_assert_eq "$(git -C "$ws" rev-parse HEAD)" "$base_sha" "worktree HEAD unchanged after reader/reviewer"

  mpa_project abort --name p1 >/dev/null || true
}

test_t2_f13_04() {
  _t2_m5_require_python3
  _t2_m5_require_jq
  _t2_m5_require_bin agent-channel "agent-channel binary not built"
  _t2_m5_require_bin mpa_project "mpa_project CLI not yet built (M2)"
  _t2_m5_require_bin mpa_agent "mpa_agent CLI not yet built (M2)"

  _t2_m5_use_mock_harnesses
  local -a harnesses=()
  mapfile -t harnesses < <(_t2_m5_available_harnesses)
  (( ${#harnesses[@]} >= 1 )) || _t2_m5_skip "no runnable harness binary available"

  local ac_bin
  ac_bin="$(_t2_m5_bin agent-channel)"
  _t2_m5_has_exec_mcp "$ac_bin" || _t2_m5_skip "agent-channel exec-mcp not yet implemented (M3)"

  # Boot daemon with poisoned sentinel AGENT_CHANNEL_* env vars to verify OS-level scrubbing
  export AGENT_CHANNEL_ID="1"
  export AGENT_CHANNEL_TOKEN="sentinel-leak-token-t2f1304"
  export AGENT_CHANNEL_CREDENTIALS_FILE="$E2E_TMP_ROOT/sentinel_cred.json"
  _t2_m5_boot_daemon
  unset AGENT_CHANNEL_ID AGENT_CHANNEL_TOKEN AGENT_CHANNEL_CREDENTIALS_FILE

  e2e_init_git_repo "$E2E_REPOS_DIR/zzz" clean 1
  mpa_project new --name p1 --location "$E2E_REPOS_DIR/zzz" >/dev/null
  mpa_agent spawn --name cap1 --id 1 >/dev/null
  mpa_agent hire --harness "${harnesses[0]}" --id 1 --project p1 --leader >/dev/null
  _t2_m5_require_live_host 1

  local api_status sub_pid=""
  api_status="$(_t2_m5_agent_status_json 1)"
  sub_pid="$(_t2_m5_find_subagent_pid 1 "$api_status" || true)"
  [[ "$sub_pid" =~ ^[0-9]+$ ]] && (( sub_pid > 0 )) \
    || _t2_m5_skip "live Subagent OS host process not yet spawned"

  [[ -r "/proc/${sub_pid}/environ" ]] || { echo "Cannot read /proc/${sub_pid}/environ" >&2; return 1; }
  python3 - "/proc/${sub_pid}/environ" <<'PYEOF'
import sys
raw = open(sys.argv[1], "rb").read()
keys = {e.decode("utf-8", "replace").split("=", 1)[0] for e in raw.split(b"\0") if e}
forbidden = ("AGENT_CHANNEL_ID", "AGENT_CHANNEL_TOKEN", "AGENT_CHANNEL_CREDENTIALS_FILE", "AGENT_CHANNEL_STATE_DIR")
leaked = [k for k in forbidden if k in keys]
assert not leaked, f"Subagent /proc/<pid>/environ leaked credential vars: {leaked}"
PYEOF

  # Verify exec-mcp child env with os.environ poisoned + strip_channel_env=True (mirrors Subagent launch)
  python3 - "$E2E_LIB_DIR" "$ac_bin" "$AGENT_CHANNEL_STATE_DIR" <<'PYEOF'
import json, os, sys, time
sys.path.insert(0, sys.argv[1])
from e2e_lib import McpClient

bin_path, state_dir = sys.argv[2:4]
poison = {
    "AGENT_CHANNEL_ID": "1",
    "AGENT_CHANNEL_TOKEN": "sentinel-leak-token-t2f1304",
    "AGENT_CHANNEL_CREDENTIALS_FILE": "/tmp/sentinel_cred.json",
    "AGENT_CHANNEL_STATE_DIR": state_dir,
}
saved = {k: os.environ.get(k) for k in poison}
try:
    os.environ.update(poison)
    with McpClient(bin_path, subcommand="exec-mcp", strip_channel_env=True, timeout=15.0) as client:
        client.initialize()
        def extract(res):
            sc = res.get("structuredContent")
            return sc if isinstance(sc, dict) else json.loads(res.get("content", [{}])[0].get("text", "{}"))

        started = extract(client.call_tool("bash_start", {"command": "env"}))
        jid = started["job_id"]
        deadline = time.monotonic() + 10.0
        while time.monotonic() < deadline:
            st = extract(client.call_tool("bash_status", {"job_id": jid}))
            if (st.get("state") or st.get("status")) in ("exited", "completed", "failed", "killed", "timed_out"):
                break
            time.sleep(0.05)
        out = extract(client.call_tool("bash_output", {"job_id": jid, "offset": 0, "limit": 65536}))
        env_text = out.get("output") or out.get("stdout") or ""
        for bad in ("AGENT_CHANNEL_ID=", "AGENT_CHANNEL_TOKEN=", "AGENT_CHANNEL_CREDENTIALS_FILE=", "AGENT_CHANNEL_STATE_DIR="):
            assert bad not in env_text, f"exec-mcp bash_start('env') leaked {bad}"

        # Confirm agent-channel call whoami fails inside stripped exec-mcp environment
        call_res = extract(client.call_tool("bash_start", {
            "command": f"{bin_path} call '{{\"op\":\"whoami\"}}'",
        }))
        cjid = call_res["job_id"]
        deadline = time.monotonic() + 10.0
        exit_code = None
        while time.monotonic() < deadline:
            st2 = extract(client.call_tool("bash_status", {"job_id": cjid}))
            if (st2.get("state") or st2.get("status")) in ("exited", "completed", "failed", "killed", "timed_out"):
                exit_code = st2.get("exit_code")
                break
            time.sleep(0.05)
        assert exit_code is not None and exit_code != 0, f"Stripped subagent env unexpectedly authenticated whoami (exit={exit_code})"
finally:
    for k, v in saved.items():
        if v is None:
            os.environ.pop(k, None)
        else:
            os.environ[k] = v
PYEOF

  mpa_project abort --name p1 >/dev/null || true
}

test_t2_f13_05() {
  _t2_m5_require_python3
  _t2_m5_require_jq
  _t2_m5_require_bin agent-channel "agent-channel binary not built"
  _t2_m5_require_bin mpa_project "mpa_project CLI not yet built (M2)"
  _t2_m5_require_bin mpa_agent "mpa_agent CLI not yet built (M2)"

  _t2_m5_use_mock_harnesses
  local -a harnesses=()
  mapfile -t harnesses < <(_t2_m5_available_harnesses)
  (( ${#harnesses[@]} >= 1 )) || _t2_m5_skip "no runnable harness binary available"

  _t2_m5_boot_daemon
  local ac_bin
  ac_bin="$(_t2_m5_bin agent-channel)"

  e2e_init_git_repo "$E2E_REPOS_DIR/zzz" clean 1
  mpa_project new --name p1 --location "$E2E_REPOS_DIR/zzz" >/dev/null
  mpa_agent spawn --name cap1 --id 1 >/dev/null

  local cred1
  cred1="$(_t2_m5_cred_file_for_agent 1)"
  local t
  for t in subagent_spawn subagent_status subagent_output subagent_cancel; do
    _t2_m5_has_mcp_tool "$ac_bin" "$AGENT_CHANNEL_STATE_DIR" "$cred1" "$t" \
      || _t2_m5_skip "MCP tool $t not yet implemented (M4)"
  done

  mpa_agent hire --harness "${harnesses[0]}" --id 1 --project p1 --leader >/dev/null
  _t2_m5_require_live_host 1

  python3 - "$E2E_LIB_DIR" "$ac_bin" "$AGENT_CHANNEL_STATE_DIR" "$cred1" <<'PYEOF'
import json, sys
sys.path.insert(0, sys.argv[1])
from e2e_lib import McpClient

bin_path, state_dir, cred_file = sys.argv[2:5]

def extract(res):
    if not isinstance(res, dict):
        return {}
    sc = res.get("structuredContent")
    if isinstance(sc, dict):
        return sc
    content = res.get("content") or []
    if content and isinstance(content[0], dict):
        try:
            return json.loads(content[0].get("text", "{}"))
        except Exception:
            return {"raw_text": content[0].get("text", "")}
    return res

def is_err(raw):
    if "error" in raw and raw["error"] is not None:
        return True
    res = raw.get("result") or {}
    if res.get("isError"):
        return True
    data = extract(res)
    return data.get("ok") is False

with McpClient(bin_path, subcommand="mcp", state_dir=state_dir, cred_file=cred_file, timeout=20.0) as client:
    client.initialize()
    keep_id = None
    try:
        r_keep = extract(client.call_tool("subagent_spawn", {
            "role": "worker",
            "prompt": "Hold slot t2_f13_05_keep with sleep 20.",
        }))
        keep_id = r_keep.get("subagent_id") or r_keep.get("id")
        assert keep_id, f"Failed to spawn sub_keep: {r_keep}"

        r_target = extract(client.call_tool("subagent_spawn", {
            "role": "worker",
            "prompt": "Hold slot t2_f13_05_target with sleep 20.",
        }))
        target_id = r_target.get("subagent_id") or r_target.get("id")
        assert target_id, f"Failed to spawn sub_target: {r_target}"

        c1 = client.call_tool("subagent_cancel", {"subagent_id": target_id})
        assert not c1.get("isError"), f"Initial subagent_cancel failed: {c1}"

        bad_out = client.raw_request("tools/call", {
            "name": "subagent_output",
            "arguments": {"subagent_id": "bad-id-nonexistent"},
        })
        assert is_err(bad_out), f"Unknown subagent_output did not return error: {bad_out}"

        bad_cancel = client.raw_request("tools/call", {
            "name": "subagent_cancel",
            "arguments": {"subagent_id": "bad-id-nonexistent"},
        })
        assert is_err(bad_cancel), f"Unknown subagent_cancel did not return error: {bad_cancel}"

        dup_cancel = client.raw_request("tools/call", {
            "name": "subagent_cancel",
            "arguments": {"subagent_id": target_id},
        })
        assert is_err(dup_cancel), f"Re-cancelling already-cancelled subagent did not return error: {dup_cancel}"

        st = extract(client.call_tool("subagent_status", {"subagent_id": keep_id}))
        assert st.get("subagent_id", keep_id) == keep_id, f"Pool state corrupted for sub_keep: {st}"
    finally:
        if keep_id:
            try:
                client.call_tool("subagent_cancel", {"subagent_id": keep_id})
            except Exception:
                pass
PYEOF

  mpa_project abort --name p1 >/dev/null || true
}

# ==============================================================================
# F14: Dual-Source Watchdog & Recovery (T2-F14-01 .. T2-F14-05)
# ==============================================================================

_t2_m5_boot_watchdog_daemon() {
  export MPA_WATCHDOG_TIMEOUT_MS="${MPA_WATCHDOG_TIMEOUT_MS:-1500}"
  export MPA_WATCHDOG_POLL_MS="${MPA_WATCHDOG_POLL_MS:-200}"
  export MPA_WATCHDOG_BACKOFF_BASE_MS="${MPA_WATCHDOG_BACKOFF_BASE_MS:-400}"
  export MPA_WATCHDOG_MAX_RETRIES="${MPA_WATCHDOG_MAX_RETRIES:-3}"
  _t2_m5_boot_daemon
}

test_t2_f14_01() {
  _t2_m5_require_python3
  _t2_m5_require_jq
  _t2_m5_require_bin agent-channel "agent-channel binary not built"
  _t2_m5_require_bin mpa_project "mpa_project CLI not yet built (M2)"
  _t2_m5_require_bin mpa_agent "mpa_agent CLI not yet built (M2)"

  _t2_m5_use_mock_harnesses
  local -a harnesses=()
  mapfile -t harnesses < <(_t2_m5_available_harnesses)
  (( ${#harnesses[@]} >= 1 )) || _t2_m5_skip "no runnable harness binary available"

  _t2_m5_boot_watchdog_daemon
  _t2_m5_has_project_api "$AGENT_CHANNEL_STATE_DIR/admin.sock" \
    || _t2_m5_skip "/api/v1/projects REST/SSE API not yet implemented (M3)"

  e2e_init_git_repo "$E2E_REPOS_DIR/zzz" clean 1
  mpa_project new --name p1 --location "$E2E_REPOS_DIR/zzz" >/dev/null
  mpa_agent spawn --name peer1 --id 1 >/dev/null
  mpa_agent hire --harness "${harnesses[0]}" --id 1 --project p1 >/dev/null
  _t2_m5_require_live_host 1

  local exec_cnt
  exec_cnt="$(python3 "$E2E_LIB_PY" sqlite-check \
    --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT count(*) FROM exec_jobs WHERE owner_agent_id='1' AND status='running'" \
    | jq -r '.query_result.rows[0][0]')"
  e2e_assert_eq "$exec_cnt" "0" "zero active exec_jobs before stall injection"

  local sse_log="$E2E_LOGS_DIR/t2_f14_01_sse.json"
  _t2_m5_spawn_bg_log "$sse_log" python3 "$E2E_LIB_PY" sse-watch \
    --socket "$AGENT_CHANNEL_STATE_DIR/admin.sock" \
    --path "/api/v1/projects/p1/events" \
    --count 12 \
    --timeout 25
  local sse_pid="$E2E_LAST_PID"

  _t2_m5_install_stopped_trap
  local cur_pid="" prev_pid="" row st="" exhausted=0
  local -a retry_times_ms=()
  cur_pid="$(_t2_m5_agent_pid 1)"
  [[ "$cur_pid" =~ ^[0-9]+$ ]] && (( cur_pid > 1 ))
  kill -KILL "$cur_pid" 2>/dev/null || true
  prev_pid="$cur_pid"

  local deadline_ms now_ms
  deadline_ms=$(( $(e2e_now_ms) + 25000 ))
  while (( $(e2e_now_ms) < deadline_ms )); do
    row="$(python3 "$E2E_LIB_PY" sqlite-check \
      --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
      --query "SELECT COALESCE(pid, 0), lifecycle_status FROM agents WHERE id='1'")"
    cur_pid="$(printf '%s' "$row" | jq -r '.query_result.rows[0][0] // 0')"
    st="$(printf '%s' "$row" | jq -r '.query_result.rows[0][1] // ""')"

    if [[ "$cur_pid" =~ ^[0-9]+$ ]] && (( cur_pid > 1 )) && [[ "$cur_pid" != "$prev_pid" ]]; then
      now_ms="$(e2e_now_ms)"
      retry_times_ms+=("$now_ms")
      kill -KILL "$cur_pid" 2>/dev/null || true
      prev_pid="$cur_pid"
    fi

    if [[ "$st" == "degraded" || "$st" == "failed" ]]; then
      exhausted=1
      break
    fi
    sleep 0.1
  done

  _t2_m5_reap_pids "${_T2_M5_STOPPED_PIDS[@]+"${_T2_M5_STOPPED_PIDS[@]}"}"
  _T2_M5_STOPPED_PIDS=()
  kill -TERM "$sse_pid" 2>/dev/null || true
  wait "$sse_pid" 2>/dev/null || true

  (( exhausted == 1 )) || { echo "Agent 1 did not reach degraded/failed after watchdog retries (status=$st)" >&2; return 1; }
  local retry_cnt="${#retry_times_ms[@]}"
  (( retry_cnt >= 1 && retry_cnt <= 3 )) || { echo "Expected 1..3 watchdog retries, observed $retry_cnt" >&2; return 1; }

  if (( retry_cnt >= 3 )); then
    local d1=$(( retry_times_ms[1] - retry_times_ms[0] ))
    local d2=$(( retry_times_ms[2] - retry_times_ms[1] ))
    (( d2 + 150 >= d1 )) || { echo "Backoff intervals decreased unexpectedly: d1=${d1}ms d2=${d2}ms" >&2; return 1; }
  fi

  mpa_project abort --name p1 >/dev/null || true
}

test_t2_f14_02() {
  _t2_m5_require_python3
  _t2_m5_require_jq
  _t2_m5_require_bin agent-channel "agent-channel binary not built"
  _t2_m5_require_bin mpa_project "mpa_project CLI not yet built (M2)"
  _t2_m5_require_bin mpa_agent "mpa_agent CLI not yet built (M2)"

  _t2_m5_use_mock_harnesses
  local -a harnesses=()
  mapfile -t harnesses < <(_t2_m5_available_harnesses)
  (( ${#harnesses[@]} >= 1 )) || _t2_m5_skip "no runnable harness binary available"

  _t2_m5_boot_watchdog_daemon
  _t2_m5_has_project_api "$AGENT_CHANNEL_STATE_DIR/admin.sock" \
    || _t2_m5_skip "/api/v1/projects REST/SSE API not yet implemented (M3)"

  local ac_bin
  ac_bin="$(_t2_m5_bin agent-channel)"

  e2e_init_git_repo "$E2E_REPOS_DIR/zzz" clean 1
  mpa_project new --name p1 --location "$E2E_REPOS_DIR/zzz" >/dev/null
  mpa_agent spawn --name cap1 --id 1 >/dev/null

  local cred1
  cred1="$(_t2_m5_cred_file_for_agent 1)"
  _t2_m5_has_mcp_tool "$ac_bin" "$AGENT_CHANNEL_STATE_DIR" "$cred1" "subagent_spawn" \
    || _t2_m5_skip "subagent_spawn MCP tool not yet implemented (M4)"

  mpa_agent hire --harness "${harnesses[0]}" --id 1 --project p1 --leader >/dev/null
  _t2_m5_require_live_host 1

  local api_status old_sub_pid=""
  api_status="$(_t2_m5_agent_status_json 1)"
  old_sub_pid="$(_t2_m5_find_subagent_pid 1 "$api_status" || true)"
  [[ "$old_sub_pid" =~ ^[0-9]+$ ]] && (( old_sub_pid > 1 )) \
    || _t2_m5_skip "live Subagent OS host process not yet spawned"

  local s1 s2 sub1 sub2
  s1="$(python3 "$E2E_LIB_PY" mcp-call --bin "$ac_bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
    --tool subagent_spawn --args '{"role":"worker","prompt":"Wait on sleep 20 slot 1"}')"
  s2="$(python3 "$E2E_LIB_PY" mcp-call --bin "$ac_bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
    --tool subagent_spawn --args '{"role":"worker","prompt":"Wait on sleep 20 slot 2"}')"
  sub1="$(printf '%s' "$s1" | jq -r '.result.structuredContent.subagent_id // .result.structuredContent.id // (.result.content[0].text | fromjson | (.subagent_id // .id))')"
  sub2="$(printf '%s' "$s2" | jq -r '.result.structuredContent.subagent_id // .result.structuredContent.id // (.result.content[0].text | fromjson | (.subagent_id // .id))')"
  [[ -n "$sub1" && "$sub1" != "null" && -n "$sub2" && "$sub2" != "null" ]]

  local sse_log="$E2E_LOGS_DIR/t2_f14_02_sse.json"
  _t2_m5_spawn_bg_log "$sse_log" python3 "$E2E_LIB_PY" sse-watch \
    --socket "$AGENT_CHANNEL_STATE_DIR/admin.sock" \
    --path "/api/v1/projects/p1/events" \
    --contains "resume" \
    --count 1 \
    --timeout 20
  local sse_pid="$E2E_LAST_PID"

  kill -KILL "$old_sub_pid" 2>/dev/null || true

  local i new_sub_pid="" recovered=0
  for (( i=0; i<60; i++ )); do
    if ! kill -0 "$old_sub_pid" 2>/dev/null; then
      new_sub_pid="$(_t2_m5_find_subagent_pid 1 "$(_t2_m5_agent_status_json 1)" || true)"
      if [[ "$new_sub_pid" =~ ^[0-9]+$ ]] && (( new_sub_pid > 1 )) && [[ "$new_sub_pid" != "$old_sub_pid" ]]; then
        if kill -0 "$new_sub_pid" 2>/dev/null; then
          recovered=1
          break
        fi
      fi
    fi
    sleep 0.25
  done
  (( recovered == 1 )) || { echo "Watchdog failed to spawn replacement Subagent host after SIGKILL" >&2; return 1; }

  wait "$sse_pid" 2>/dev/null || true
  local logs_out sse_txt=""
  logs_out="$(mpa_agent logs --id 1 2>&1 || true)"
  [[ -f "$sse_log" ]] && sse_txt="$(cat "$sse_log")"
  if [[ "$sse_txt" != *"resume"* && "$logs_out" != *"resume"* ]]; then
    echo "Neither SSE events nor mpa_agent logs confirmed resume/recovery for killed Subagent host" >&2
    return 1
  fi

  python3 "$E2E_LIB_PY" mcp-call --bin "$ac_bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
    --tool subagent_cancel --args "{\"subagent_id\":\"${sub1}\"}" >/dev/null 2>&1 || true
  python3 "$E2E_LIB_PY" mcp-call --bin "$ac_bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
    --tool subagent_cancel --args "{\"subagent_id\":\"${sub2}\"}" >/dev/null 2>&1 || true
  mpa_project abort --name p1 >/dev/null || true
}

test_t2_f14_03() {
  _t2_m5_require_python3
  _t2_m5_require_jq
  _t2_m5_require_bin agent-channel "agent-channel binary not built"
  _t2_m5_require_bin mpa_project "mpa_project CLI not yet built (M2)"
  _t2_m5_require_bin mpa_agent "mpa_agent CLI not yet built (M2)"

  _t2_m5_use_mock_harnesses
  local -a harnesses=()
  mapfile -t harnesses < <(_t2_m5_available_harnesses)
  (( ${#harnesses[@]} >= 1 )) || _t2_m5_skip "no runnable harness binary available"

  _t2_m5_boot_watchdog_daemon
  _t2_m5_has_project_api "$AGENT_CHANNEL_STATE_DIR/admin.sock" \
    || _t2_m5_skip "/api/v1/projects REST/SSE API not yet implemented (M3)"

  local ac_bin
  ac_bin="$(_t2_m5_bin agent-channel)"

  e2e_init_git_repo "$E2E_REPOS_DIR/zzz" clean 1
  mpa_project new --name p1 --location "$E2E_REPOS_DIR/zzz" >/dev/null
  mpa_agent spawn --name cap1 --id 1 >/dev/null
  mpa_agent spawn --name peer2 --id 2 >/dev/null
  mpa_agent hire --harness "${harnesses[0]}" --id 1 --project p1 --leader >/dev/null
  mpa_agent hire --harness "${harnesses[0]}" --id 2 --project p1 >/dev/null
  _t2_m5_require_live_host 1

  local cred1
  cred1="$(_t2_m5_cred_file_for_agent 1)"
  python3 "$E2E_LIB_PY" mcp-call --bin "$ac_bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
    --tool memory_add --args '{"tier":"l1","title":"Leader Keep","content":"t2_f14_03_leader_context"}' >/dev/null

  local ws1="$MPA_DATA_DIR/workspaces/p1/agents/1"
  printf 'leader_keep\n' > "$ws1/leader_keep.txt"
  git -C "$ws1" add leader_keep.txt
  git -C "$ws1" -c user.name="E2E Tester" -c user.email="e2e@example.local" -c commit.gpgsign=false commit -q -m "feat: leader keep"

  local sse_log="$E2E_LOGS_DIR/t2_f14_03_sse.json"
  _t2_m5_spawn_bg_log "$sse_log" python3 "$E2E_LIB_PY" sse-watch \
    --socket "$AGENT_CHANNEL_STATE_DIR/admin.sock" \
    --path "/api/v1/projects/p1/events" \
    --contains "leader" \
    --count 1 \
    --timeout 30
  local sse_pid="$E2E_LAST_PID"

  _t2_m5_install_stopped_trap
  local cur_pid="" prev_pid="" row st="" exhausted=0 attempt
  for (( attempt=0; attempt<80; attempt++ )); do
    row="$(python3 "$E2E_LIB_PY" sqlite-check \
      --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
      --query "SELECT COALESCE(pid, 0), lifecycle_status FROM agents WHERE id='1'")"
    cur_pid="$(printf '%s' "$row" | jq -r '.query_result.rows[0][0] // 0')"
    st="$(printf '%s' "$row" | jq -r '.query_result.rows[0][1] // ""')"
    if [[ "$st" == "degraded" || "$st" == "failed" ]]; then
      exhausted=1
      break
    fi
    if [[ "$cur_pid" =~ ^[0-9]+$ ]] && (( cur_pid > 1 )) && [[ "$cur_pid" != "$prev_pid" ]]; then
      kill -KILL "$cur_pid" 2>/dev/null || true
      prev_pid="$cur_pid"
    fi
    sleep 0.1
  done

  _t2_m5_reap_pids "${_T2_M5_STOPPED_PIDS[@]+"${_T2_M5_STOPPED_PIDS[@]}"}"
  _T2_M5_STOPPED_PIDS=()
  (( exhausted == 1 )) || { echo "Leader 1 did not reach degraded/failed (status=$st)" >&2; return 1; }

  local proj_row peer_leader
  proj_row="$(python3 "$E2E_LIB_PY" sqlite-check \
    --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT leader_id FROM projects WHERE name='p1'")"
  e2e_assert_eq "$(printf '%s' "$proj_row" | jq -r '.query_result.rows[0][0]')" "1" "Leader 1 must NOT be replaced"

  peer_leader="$(python3 "$E2E_LIB_PY" sqlite-check \
    --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT is_leader FROM project_members WHERE project_name='p1' AND agent_id='2'" \
    | jq -r '.query_result.rows[0][0]')"
  e2e_assert_eq "$peer_leader" "0" "Peer 2 must NOT be silently promoted to leader"

  local proj_cli
  proj_cli="$(mpa_project status --name p1)"
  e2e_assert_contains "$proj_cli" "1" "mpa_project status still lists Leader 1"

  python3 "$E2E_LIB_PY" memos-check --memory-dir "$AGENT_MEMORY_DIR" --agent-id 1 --expect-exists >/dev/null
  [[ -f "$ws1/leader_keep.txt" ]] || { echo "Leader 1 worktree file lost after exhaustion" >&2; return 1; }

  wait "$sse_pid" 2>/dev/null || true
  mpa_project abort --name p1 >/dev/null || true
}

test_t2_f14_04() {
  _t2_m5_require_python3
  _t2_m5_require_jq
  _t2_m5_require_bin agent-channel "agent-channel binary not built"
  _t2_m5_require_bin mpa_project "mpa_project CLI not yet built (M2)"
  _t2_m5_require_bin mpa_agent "mpa_agent CLI not yet built (M2)"

  _t2_m5_use_mock_harnesses
  local -a harnesses=()
  mapfile -t harnesses < <(_t2_m5_available_harnesses)
  (( ${#harnesses[@]} >= 1 )) || _t2_m5_skip "no runnable harness binary available"

  _t2_m5_boot_watchdog_daemon
  _t2_m5_has_project_api "$AGENT_CHANNEL_STATE_DIR/admin.sock" \
    || _t2_m5_skip "/api/v1/projects REST/SSE API not yet implemented (M3)"

  local ac_bin
  ac_bin="$(_t2_m5_bin agent-channel)"

  e2e_init_git_repo "$E2E_REPOS_DIR/zzz" clean 1
  mpa_project new --name p1 --location "$E2E_REPOS_DIR/zzz" >/dev/null
  mpa_agent spawn --name cap1 --id 1 >/dev/null
  mpa_agent spawn --name peer2 --id 2 >/dev/null

  local cred2
  cred2="$(_t2_m5_cred_file_for_agent 2)"
  _t2_m5_has_mcp_tool "$ac_bin" "$AGENT_CHANNEL_STATE_DIR" "$cred2" "ask_human" \
    || _t2_m5_skip "ask_human MCP tool not yet implemented (M3)"

  mpa_agent hire --harness "${harnesses[0]}" --id 1 --project p1 --leader >/dev/null
  mpa_agent hire --harness "${harnesses[0]}" --id 2 --project p1 >/dev/null
  _t2_m5_require_live_host 1

  # Exhaust retries on Leader 1
  _t2_m5_install_stopped_trap
  local cur_pid="" prev_pid="" row st="" exhausted=0 attempt
  for (( attempt=0; attempt<80; attempt++ )); do
    row="$(python3 "$E2E_LIB_PY" sqlite-check \
      --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
      --query "SELECT COALESCE(pid, 0), lifecycle_status FROM agents WHERE id='1'")"
    cur_pid="$(printf '%s' "$row" | jq -r '.query_result.rows[0][0] // 0')"
    st="$(printf '%s' "$row" | jq -r '.query_result.rows[0][1] // ""')"
    if [[ "$st" == "degraded" || "$st" == "failed" ]]; then
      exhausted=1
      break
    fi
    if [[ "$cur_pid" =~ ^[0-9]+$ ]] && (( cur_pid > 1 )) && [[ "$cur_pid" != "$prev_pid" ]]; then
      kill -KILL "$cur_pid" 2>/dev/null || true
      prev_pid="$cur_pid"
    fi
    sleep 0.1
  done

  _t2_m5_reap_pids "${_T2_M5_STOPPED_PIDS[@]+"${_T2_M5_STOPPED_PIDS[@]}"}"
  _T2_M5_STOPPED_PIDS=()
  (( exhausted == 1 )) || { echo "Leader 1 did not reach degraded/failed (status=$st)" >&2; return 1; }

  python3 - "$E2E_LIB_DIR" "$ac_bin" "$AGENT_CHANNEL_STATE_DIR" "$cred2" <<'PYEOF'
import json, sys
sys.path.insert(0, sys.argv[1])
from e2e_lib import McpClient, sqlite_inspect

bin_path, state_dir, cred2 = sys.argv[2:5]

def is_rejected(raw):
    if "error" in raw and raw["error"] is not None:
        return True
    res = raw.get("result") or {}
    if res.get("isError"):
        return True
    sc = res.get("structuredContent")
    if sc is None and res.get("content"):
        try:
            sc = json.loads(res["content"][0].get("text", "{}"))
        except Exception:
            sc = {}
    return isinstance(sc, dict) and sc.get("ok") is False

with McpClient(bin_path, subcommand="mcp", state_dir=state_dir, cred_file=cred2, timeout=15.0) as client:
    client.initialize()
    r_send = client.raw_request("tools/call", {
        "name": "send",
        "arguments": {"to": "0", "request_id": "t2-f14-04-bypass", "payload": {"msg": "bypass"}},
    })
    assert is_rejected(r_send), f"Peer 2 bypassed exhausted Leader to send to '0': {r_send}"

    r_ask = client.raw_request("tools/call", {
        "name": "ask_human",
        "arguments": {"prompt": "Peer trying to bypass exhausted leader"},
    })
    assert is_rejected(r_ask), f"Peer 2 bypassed exhausted Leader on ask_human: {r_ask}"

q_cnt = sqlite_inspect(
    f"{state_dir}/mailbox.sqlite3",
    query="SELECT count(*) FROM human_questions WHERE project_name='p1' AND (asked_by='2' OR kind!='alert')",
)["query_result"]["rows"][0][0]
assert q_cnt == 0, f"Unexpected human_questions created by Peer 2: {q_cnt}"

m_cnt = sqlite_inspect(
    f"{state_dir}/mailbox.sqlite3",
    query="SELECT count(*) FROM messages WHERE recipient='0'",
)["query_result"]["rows"][0][0]
assert m_cnt == 0, f"Unexpected messages delivered to '0' from Peer 2: {m_cnt}"
PYEOF

  mpa_project abort --name p1 >/dev/null || true
}

test_t2_f14_05() {
  _t2_m5_require_python3
  _t2_m5_require_jq
  _t2_m5_require_bin agent-channel "agent-channel binary not built"
  _t2_m5_require_bin mpa_project "mpa_project CLI not yet built (M2)"
  _t2_m5_require_bin mpa_agent "mpa_agent CLI not yet built (M2)"

  _t2_m5_use_mock_harnesses
  local -a harnesses=()
  mapfile -t harnesses < <(_t2_m5_available_harnesses)
  (( ${#harnesses[@]} >= 1 )) || _t2_m5_skip "no runnable harness binary available"

  export MPA_WATCHDOG_TIMEOUT_MS=1500
  export MPA_WATCHDOG_POLL_MS=200
  _t2_m5_boot_watchdog_daemon
  _t2_m5_has_project_api "$AGENT_CHANNEL_STATE_DIR/admin.sock" \
    || _t2_m5_skip "/api/v1/projects REST/SSE API not yet implemented (M3)"

  e2e_init_git_repo "$E2E_REPOS_DIR/zzz" clean 1
  mpa_project new --name p1 --location "$E2E_REPOS_DIR/zzz" >/dev/null
  mpa_agent spawn --name cap1 --id 1 >/dev/null
  mpa_agent hire --harness "${harnesses[0]}" --id 1 --project p1 --leader >/dev/null
  _t2_m5_require_live_host 1

  local sse_log="$E2E_LOGS_DIR/t2_f14_05_sse.json"
  _t2_m5_spawn_bg_log "$sse_log" python3 "$E2E_LIB_PY" sse-watch \
    --socket "$AGENT_CHANNEL_STATE_DIR/admin.sock" \
    --path "/api/v1/projects/p1/events" \
    --contains "watchdog" \
    --count 1 \
    --timeout 5
  local sse_pid="$E2E_LAST_PID"

  mpa_project pause --name p1 >/dev/null
  sleep 4.0

  local p_status a_status
  p_status="$(python3 "$E2E_LIB_PY" sqlite-check \
    --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT status FROM projects WHERE name='p1'" \
    | jq -r '.query_result.rows[0][0]')"
  e2e_assert_eq "$p_status" "paused" "project status is paused"

  a_status="$(python3 "$E2E_LIB_PY" sqlite-check \
    --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT lifecycle_status FROM agents WHERE id='1'" \
    | jq -r '.query_result.rows[0][0]')"
  if [[ "$a_status" == "degraded" || "$a_status" == "failed" ]]; then
    echo "Watchdog falsely marked paused agent as $a_status" >&2
    return 1
  fi
  e2e_assert_eq "$a_status" "paused" "agent lifecycle_status stays paused past watchdog timeout"

  kill -TERM "$sse_pid" 2>/dev/null || true
  wait "$sse_pid" 2>/dev/null || true
  if [[ -s "$sse_log" ]] && grep -qiE "watchdog|degraded|failed|restart" "$sse_log"; then
    echo "Watchdog unexpectedly emitted recovery event while project was paused:" >&2
    cat "$sse_log" >&2
    return 1
  fi

  mpa_project resume --name p1 >/dev/null
  p_status="$(python3 "$E2E_LIB_PY" sqlite-check \
    --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT status FROM projects WHERE name='p1'" \
    | jq -r '.query_result.rows[0][0]')"
  e2e_assert_eq "$p_status" "active" "project resumes back to active cleanly"

  mpa_project abort --name p1 >/dev/null || true
}

# ==============================================================================
# F17: switch & Cross-Harness Rescue (T2-F17-01 .. T2-F17-05)
# ==============================================================================

test_t2_f17_01() {
  _t2_m5_require_python3
  _t2_m5_require_jq
  _t2_m5_require_bin agent-channel "agent-channel binary not built"
  _t2_m5_require_bin mpa_project "mpa_project CLI not yet built (M2)"
  _t2_m5_require_bin mpa_agent "mpa_agent CLI not yet built (M2)"

  _t2_m5_use_mock_harnesses
  local -a harnesses=()
  mapfile -t harnesses < <(_t2_m5_available_harnesses)
  (( ${#harnesses[@]} >= 1 )) || _t2_m5_skip "no runnable harness binary available"

  _t2_m5_boot_daemon
  local ac_bin
  ac_bin="$(_t2_m5_bin agent-channel)"
  _t2_m5_has_exec_mcp "$ac_bin" || _t2_m5_skip "agent-channel exec-mcp not yet implemented (M3)"

  e2e_init_git_repo "$E2E_REPOS_DIR/zzz" clean 1
  mpa_project new --name p1 --location "$E2E_REPOS_DIR/zzz" >/dev/null
  mpa_agent spawn --name cap1 --id 1 >/dev/null

  local cred1
  cred1="$(_t2_m5_cred_file_for_agent 1)"
  _t2_m5_has_mcp_tool "$ac_bin" "$AGENT_CHANNEL_STATE_DIR" "$cred1" "subagent_spawn" \
    || _t2_m5_skip "subagent_spawn MCP tool not yet implemented (M4)"

  mpa_agent hire --harness "${harnesses[0]}" --id 1 --project p1 --leader --model "m-init" >/dev/null
  _t2_m5_require_live_host 1

  local spawn_out sub_id
  spawn_out="$(python3 "$E2E_LIB_PY" mcp-call \
    --bin "$ac_bin" \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred-file "$cred1" \
    --tool subagent_spawn \
    --args '{"role":"worker","prompt":"Run bash_start(\"echo t2_f17_01_busy && sleep 20\") and wait."}')"
  sub_id="$(printf '%s' "$spawn_out" | jq -r '.result.structuredContent.subagent_id // .result.structuredContent.id // (.result.content[0].text | fromjson | (.subagent_id // .id))')"
  [[ -n "$sub_id" && "$sub_id" != "null" ]]

  local i job_pgid=""
  for (( i=0; i<25; i++ )); do
    job_pgid="$(python3 "$E2E_LIB_PY" sqlite-check \
      --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
      --query "SELECT pgid FROM exec_jobs WHERE owner_agent_id='1' AND status='running' AND pgid IS NOT NULL LIMIT 1" 2>/dev/null \
      | jq -r '.query_result.rows[0][0] // empty' 2>/dev/null || true)"
    [[ "$job_pgid" =~ ^[0-9]+$ ]] && (( job_pgid > 1 )) && break
    sleep 0.2
  done

  local -a sw_args=(--id 1 --model "m-switched")
  local target_h="${harnesses[0]}"
  if (( ${#harnesses[@]} >= 2 )); then
    target_h="${harnesses[1]}"
    sw_args+=(--harness "$target_h")
  fi

  local sw_rc=0
  set +e
  timeout 20 mpa_agent switch "${sw_args[@]}" >/dev/null 2>&1
  sw_rc=$?
  set -e

  if (( sw_rc == 0 )); then
    local db_row
    db_row="$(python3 "$E2E_LIB_PY" sqlite-check \
      --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
      --query "SELECT harness, model FROM agents WHERE id='1'")"
    e2e_assert_eq "$(printf '%s' "$db_row" | jq -r '.query_result.rows[0][0]')" "$target_h" "switched harness"
    e2e_assert_eq "$(printf '%s' "$db_row" | jq -r '.query_result.rows[0][1]')" "m-switched" "switched model"
    if [[ "$job_pgid" =~ ^[0-9]+$ ]] && (( job_pgid > 1 )); then
      python3 "$E2E_LIB_PY" pgid-check --pgid "$job_pgid" --wait-gone 3.0 >/dev/null
    fi
  else
    local cur_h
    cur_h="$(python3 "$E2E_LIB_PY" sqlite-check \
      --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
      --query "SELECT harness FROM agents WHERE id='1'" \
      | jq -r '.query_result.rows[0][0]')"
    e2e_assert_eq "$cur_h" "${harnesses[0]}" "blocked switch keeps original harness"

    python3 "$E2E_LIB_PY" mcp-call --bin "$ac_bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
      --tool subagent_cancel --args "{\"subagent_id\":\"${sub_id}\"}" >/dev/null 2>&1 || true
    if [[ "$job_pgid" =~ ^[0-9]+$ ]] && (( job_pgid > 1 )); then
      python3 "$E2E_LIB_PY" pgid-check --pgid "$job_pgid" --wait-gone 3.0 >/dev/null
    fi

    mpa_agent switch "${sw_args[@]}" >/dev/null
    e2e_assert_eq "$(python3 "$E2E_LIB_PY" sqlite-check \
      --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
      --query "SELECT model FROM agents WHERE id='1'" \
      | jq -r '.query_result.rows[0][0]')" "m-switched" "switch succeeds once idle"
  fi

  mpa_project abort --name p1 >/dev/null || true
}

test_t2_f17_02() {
  _t2_m5_require_python3
  _t2_m5_require_jq
  _t2_m5_require_bin agent-channel "agent-channel binary not built"
  _t2_m5_require_bin mpa_project "mpa_project CLI not yet built (M2)"
  _t2_m5_require_bin mpa_agent "mpa_agent CLI not yet built (M2)"

  _t2_m5_use_mock_harnesses
  local -a harnesses=()
  mapfile -t harnesses < <(_t2_m5_available_harnesses)
  (( ${#harnesses[@]} >= 1 )) || _t2_m5_skip "no runnable harness binary available"
  local h1="${harnesses[0]}"

  _t2_m5_boot_daemon
  local ac_bin
  ac_bin="$(_t2_m5_bin agent-channel)"

  e2e_init_git_repo "$E2E_REPOS_DIR/zzz" clean 1
  mpa_project new --name p1 --location "$E2E_REPOS_DIR/zzz" >/dev/null
  mpa_agent spawn --name a1 --id 1 >/dev/null
  mpa_agent hire --harness "$h1" --id 1 --project p1 --leader >/dev/null

  local rc=0 out=""
  set +e
  out="$(mpa_agent switch --id 1 --harness invalid_harness 2>&1)"
  rc=$?
  set -e
  if (( rc == 0 )); then
    echo "switch --harness invalid_harness unexpectedly succeeded: $out" >&2
    return 1
  fi
  [[ -n "$out" ]] || { echo "Expected diagnostic output on invalid_harness rejection" >&2; return 1; }

  local db_row
  db_row="$(python3 "$E2E_LIB_PY" sqlite-check \
    --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT a.harness, COALESCE(pm.project_name, '') FROM agents a LEFT JOIN project_members pm ON pm.agent_id = a.id WHERE a.id='1'")"
  e2e_assert_eq "$(printf '%s' "$db_row" | jq -r '.query_result.rows[0][0]')" "$h1" "harness unchanged"
  e2e_assert_eq "$(printf '%s' "$db_row" | jq -r '.query_result.rows[0][1]')" "p1" "project unchanged"

  local cred1 who_out
  cred1="$(_t2_m5_cred_file_for_agent 1)"
  who_out="$(python3 "$E2E_LIB_PY" mcp-call \
    --bin "$ac_bin" \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred-file "$cred1" \
    --tool whoami)"
  e2e_assert_eq "$(printf '%s' "$who_out" | jq -r '.result.structuredContent.agent_id // (.result.content[0].text | fromjson | .agent_id)')" "1" "agent 1 remains operational"

  mpa_project abort --name p1 >/dev/null || true
}

test_t2_f17_03() {
  _t2_m5_require_python3
  _t2_m5_require_jq
  _t2_m5_require_bin agent-channel "agent-channel binary not built"
  _t2_m5_require_bin mpa_agent "mpa_agent CLI not yet built (M2)"

  _t2_m5_boot_daemon
  mpa_agent spawn --name unhired1 --id 1 >/dev/null

  local rc=0 out=""
  set +e
  out="$(mpa_agent switch --id 1 --harness dsh 2>&1)"
  rc=$?
  set -e
  if (( rc == 0 )); then
    echo "switch on unhired agent unexpectedly succeeded: $out" >&2
    return 1
  fi

  local db_row
  db_row="$(python3 "$E2E_LIB_PY" sqlite-check \
    --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT COALESCE(a.harness, ''), COALESCE(pm.project_name, ''), a.lifecycle_status FROM agents a LEFT JOIN project_members pm ON pm.agent_id = a.id WHERE a.id='1'")"
  e2e_assert_eq "$(printf '%s' "$db_row" | jq -r '.query_result.rows[0][0]')" "" "unhired agent harness stays empty"
  e2e_assert_eq "$(printf '%s' "$db_row" | jq -r '.query_result.rows[0][1]')" "" "unhired agent project stays empty"
  e2e_assert_eq "$(printf '%s' "$db_row" | jq -r '.query_result.rows[0][2]')" "idle" "unhired agent remains idle"

  mpa_agent list >/dev/null
}

test_t2_f17_04() {
  _t2_m5_require_python3
  _t2_m5_require_jq
  _t2_m5_require_bin agent-channel "agent-channel binary not built"
  _t2_m5_require_bin mpa_project "mpa_project CLI not yet built (M2)"
  _t2_m5_require_bin mpa_agent "mpa_agent CLI not yet built (M2)"

  _t2_m5_use_mock_harnesses
  local -a harnesses=()
  mapfile -t harnesses < <(_t2_m5_available_harnesses)
  (( ${#harnesses[@]} >= 1 )) || _t2_m5_skip "no runnable harness binary available"
  local h1="${harnesses[0]}"

  _t2_m5_boot_daemon
  e2e_init_git_repo "$E2E_REPOS_DIR/zzz" clean 1
  mpa_project new --name p1 --location "$E2E_REPOS_DIR/zzz" >/dev/null
  mpa_agent spawn --name a1 --id 1 >/dev/null
  mpa_agent spawn --name a2 --id 2 >/dev/null
  mpa_agent hire --harness "$h1" --id 1 --project p1 --leader >/dev/null

  mpa_project abort --name p1 >/dev/null
  local p_status
  p_status="$(python3 "$E2E_LIB_PY" sqlite-check \
    --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT status FROM projects WHERE name='p1'" \
    | jq -r '.query_result.rows[0][0]')"
  e2e_assert_eq "$p_status" "aborted" "project marked aborted"

  local hire_rc=0 hire_out=""
  set +e
  hire_out="$(mpa_agent hire --harness "$h1" --id 2 --project p1 2>&1)"
  hire_rc=$?
  set -e
  if (( hire_rc == 0 )); then
    echo "hire into aborted project unexpectedly succeeded: $hire_out" >&2
    return 1
  fi

  local a2_proj
  a2_proj="$(python3 "$E2E_LIB_PY" sqlite-check \
    --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT COALESCE(pm.project_name, '') FROM agents a LEFT JOIN project_members pm ON pm.agent_id = a.id WHERE a.id='2'" \
    | jq -r '.query_result.rows[0][0]')"
  e2e_assert_eq "$a2_proj" "" "agent 2 remains unhired"

  local send_rc=0 send_out=""
  set +e
  send_out="$(mpa_project send --name p1 "hello after abort" 2>&1)"
  send_rc=$?
  set -e
  if (( send_rc == 0 )); then
    echo "mpa_project send into aborted project unexpectedly succeeded: $send_out" >&2
    return 1
  fi

  local sub_cnt exec_cnt
  sub_cnt="$(python3 "$E2E_LIB_PY" sqlite-check \
    --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT count(*) FROM subagents WHERE project_name='p1' AND status IN ('queued','running')" \
    | jq -r '.query_result.rows[0][0]')"
  exec_cnt="$(python3 "$E2E_LIB_PY" sqlite-check \
    --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT count(*) FROM exec_jobs WHERE project_name='p1' AND status='running'" \
    | jq -r '.query_result.rows[0][0]')"
  e2e_assert_eq "$sub_cnt" "0" "zero active subagents in aborted project"
  e2e_assert_eq "$exec_cnt" "0" "zero running exec_jobs in aborted project"
}

test_t2_f17_05() {
  _t2_m5_require_python3
  _t2_m5_require_jq
  _t2_m5_require_bin agent-channel "agent-channel binary not built"
  _t2_m5_require_bin mpa_project "mpa_project CLI not yet built (M2)"
  _t2_m5_require_bin mpa_agent "mpa_agent CLI not yet built (M2)"

  _t2_m5_use_mock_harnesses
  local -a harnesses=()
  mapfile -t harnesses < <(_t2_m5_available_harnesses)
  (( ${#harnesses[@]} >= 1 )) || _t2_m5_skip "no runnable harness binary available"
  local h1="${harnesses[0]}"
  local h_bad="codex"
  [[ "$h1" == "codex" ]] && h_bad="pi"

  local bdir
  bdir="$(_t2_m5_resolve_bin_dir)"
  local ctrl_bin="$E2E_TMP_ROOT/ctrl_bin"
  mkdir -p -m 0700 "$ctrl_bin"

  local h1_path
  h1_path="$(command -v "$h1")"
  ln -sf "$h1_path" "$ctrl_bin/$h1"
  if command -v node >/dev/null 2>&1; then
    ln -sf "$(command -v node)" "$ctrl_bin/node"
  fi
  ln -sf "/nonexistent/missing-${h_bad}" "$ctrl_bin/$h_bad"

  export PATH="${ctrl_bin}:${bdir}:/usr/bin:/bin"

  _t2_m5_boot_daemon
  local ac_bin="$bdir/agent-channel"

  e2e_init_git_repo "$E2E_REPOS_DIR/zzz" clean 1
  mpa_project new --name p1 --location "$E2E_REPOS_DIR/zzz" >/dev/null
  mpa_agent spawn --name a1 --id 1 >/dev/null
  mpa_agent hire --harness "$h1" --id 1 --project p1 --leader >/dev/null

  local cred1
  cred1="$(_t2_m5_cred_file_for_agent 1)"
  python3 "$E2E_LIB_PY" mcp-call \
    --bin "$ac_bin" \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred-file "$cred1" \
    --tool memory_add \
    --args '{"tier":"l2","title":"switch_keep","content":"t2_f17_05_mem_marker"}' >/dev/null

  local ws="$MPA_DATA_DIR/workspaces/p1/agents/1"
  printf 'keep_me\n' > "$ws/switch_keep.txt"
  git -C "$ws" add switch_keep.txt
  git -C "$ws" -c user.name="E2E Tester" -c user.email="e2e@example.local" -c commit.gpgsign=false commit -q -m "feat: switch keep"
  local pre_sha
  pre_sha="$(git -C "$ws" rev-parse HEAD)"

  local rc=0 out=""
  set +e
  out="$(mpa_agent switch --id 1 --harness "$h_bad" 2>&1)"
  rc=$?
  set -e
  if (( rc == 0 )); then
    echo "switch to missing/non-executable harness '$h_bad' unexpectedly succeeded: $out" >&2
    return 1
  fi

  local cur_h
  cur_h="$(python3 "$E2E_LIB_PY" sqlite-check \
    --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT harness FROM agents WHERE id='1'" \
    | jq -r '.query_result.rows[0][0]')"
  e2e_assert_eq "$cur_h" "$h1" "agent harness stays on $h1 after failed switch"

  python3 "$E2E_LIB_PY" memos-check --memory-dir "$AGENT_MEMORY_DIR" --agent-id 1 --expect-exists >/dev/null
  local mem_out
  mem_out="$(python3 "$E2E_LIB_PY" mcp-call \
    --bin "$ac_bin" \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred-file "$cred1" \
    --tool memory_search \
    --args '{"query":"t2_f17_05_mem_marker"}')"
  e2e_assert_contains "$mem_out" "t2_f17_05_mem_marker" "MemOS entry preserved after failed switch"

  e2e_assert_eq "$(git -C "$ws" rev-parse --abbrev-ref HEAD)" "mpa/agent-1" "branch preserved"
  e2e_assert_eq "$(git -C "$ws" rev-parse HEAD)" "$pre_sha" "commit SHA preserved"
  [[ -f "$ws/switch_keep.txt" ]] || { echo "switch_keep.txt missing after failed switch" >&2; return 1; }

  mpa_project abort --name p1 >/dev/null || true
}

# ==============================================================================
# F18: Interactive Installer (install.sh) & Packaging (T2-F18-01 .. T2-F18-05)
# ==============================================================================

_t2_f18_export_rust_env() {
  local real_home=""
  real_home="$(getent passwd "$(id -un)" 2>/dev/null | cut -d: -f6 || true)"
  if [[ -z "$real_home" ]] && command -v python3 >/dev/null 2>&1; then
    real_home="$(python3 -c 'import os, pwd; print(pwd.getpwuid(os.getuid()).pw_dir)' 2>/dev/null || true)"
  fi
  if [[ -n "$real_home" ]]; then
    [[ -z "${RUSTUP_HOME:-}" && -d "$real_home/.rustup" ]] && export RUSTUP_HOME="$real_home/.rustup"
    [[ -z "${CARGO_HOME:-}" && -d "$real_home/.cargo" ]] && export CARGO_HOME="$real_home/.cargo"
  fi
  return 0
}

_t2_f18_build_clean_bin() {
  local dest_dir="$1"
  local exclude_cargo="${2:-0}"
  mkdir -p -m 0700 "$dest_dir"

  local d f base
  local -a scan_dirs=(/usr/local/bin /usr/bin /bin)
  for d in "${scan_dirs[@]}"; do
    [[ -d "$d" ]] || continue
    for f in "$d"/*; do
      [[ -e "$f" && -x "$f" && ! -d "$f" ]] || continue
      base="${f##*/}"
      case "$base" in
        dsh|codex|agy|pi) continue ;;
        cargo|rustc|rustup)
          [[ "$exclude_cargo" == "1" ]] && continue
          ;;
      esac
      [[ -e "$dest_dir/$base" ]] || ln -sf "$f" "$dest_dir/$base"
    done
  done

  local resolved=""
  resolved="$(command -v node 2>/dev/null || true)"
  if [[ -n "$resolved" && -x "$resolved" && ! -d "$resolved" && ! -e "$dest_dir/node" ]]; then
    ln -sf "$resolved" "$dest_dir/node"
  fi

  if [[ "$exclude_cargo" != "1" ]]; then
    local tool
    for tool in cargo rustc rustup; do
      resolved="$(command -v "$tool" 2>/dev/null || true)"
      if [[ -z "$resolved" && -n "${CARGO_HOME:-}" && -x "$CARGO_HOME/bin/$tool" ]]; then
        resolved="$CARGO_HOME/bin/$tool"
      fi
      if [[ -n "$resolved" && -x "$resolved" ]]; then
        ln -sf "$resolved" "$dest_dir/$tool"
      fi
    done
  fi
}

test_t2_f18_01() {
  e2e_skip_if_missing "$E2E_REPO_ROOT/install.sh" "install.sh not yet implemented (M6 deliverable)"
  _t2_f18_export_rust_env

  local target_prefix="/root/forbidden"
  if [[ "$(id -u)" == "0" ]]; then
    target_prefix="/proc/1/forbidden"
  fi

  local out="" rc=0
  set +e
  out="$(timeout 60 "$E2E_REPO_ROOT/install.sh" --from-source --prefix "$target_prefix" </dev/null 2>&1)"
  rc=$?
  set -e

  if (( rc == 0 )); then
    echo "install.sh --prefix $target_prefix unexpectedly exited 0" >&2
    return 1
  fi
  if (( rc == 124 )); then
    echo "install.sh --prefix $target_prefix timed out (rc=124)" >&2
    return 1
  fi
  [[ -n "$out" ]] || { echo "Expected diagnostic message on unwritable --prefix failure" >&2; return 1; }
  if printf '%s' "$out" | grep -qiE 'unknown (option|flag)|unrecognized option|usage:'; then
    echo "install.sh rejected --prefix with a CLI usage/flag-parsing error instead of an unwritable-target failure: $out" >&2
    return 1
  fi
  if ! printf '%s' "$out" | grep -qiE 'permission|unwritable|not writable|denied|cannot create|mkdir|read-only|forbidden|eperm|eacces'; then
    echo "Expected permission/unwritable diagnostic on --prefix $target_prefix failure, got: $out" >&2
    return 1
  fi
  [[ ! -e "$target_prefix" ]] || { echo "Forbidden prefix unexpectedly created: $target_prefix" >&2; return 1; }

  local d found_cfg
  for d in "$HOME/.pi" "$HOME/.codex" "$HOME/.dsh" "$HOME/.gemini/config" "$DSH_HOME" "$CODEX_HOME" "$PI_CODING_AGENT_DIR"; do
    [[ -d "$d" ]] || continue
    found_cfg="$(find "$d" -type f -print -quit 2>/dev/null || true)"
    [[ -z "$found_cfg" ]] || { echo "install.sh wrote plugin file despite unwritable --prefix: $found_cfg" >&2; return 1; }
  done
}

test_t2_f18_02() {
  e2e_skip_if_missing "$E2E_REPO_ROOT/install.sh" "install.sh not yet implemented (M6 deliverable)"
  _t2_m5_require_python3
  _t2_m5_require_jq
  _t2_f18_export_rust_env

  local clean_bin="$E2E_TMP_ROOT/clean_bin"
  local mock_bin="$E2E_TMP_ROOT/mock_bin"
  _t2_f18_build_clean_bin "$clean_bin" 0
  mkdir -p -m 0700 "$mock_bin"

  PATH="$clean_bin" command -v cargo >/dev/null 2>&1 || _t2_m5_skip "cargo required for install.sh build"

  cat > "$mock_bin/dsh" <<'EOF'
#!/usr/bin/env bash
case "${1:-}" in
  --version|-V) echo "dsh 0.2.2-rc.5" ;;
  *) echo "dsh mock ok" ;;
esac
EOF
  cat > "$mock_bin/pi" <<'EOF'
#!/usr/bin/env bash
case "${1:-}" in
  --version|-V) echo "pi 1.7.0" ;;
  *) echo "pi mock ok" ;;
esac
EOF
  chmod 0755 "$mock_bin/dsh" "$mock_bin/pi"

  local prefix="$E2E_TMP_ROOT/prefix"
  local out="" rc=0
  set +e
  out="$(printf '99\nabc\n' | timeout 180 env PATH="${mock_bin}:${clean_bin}" "$E2E_REPO_ROOT/install.sh" --from-source --prefix "$prefix" 2>&1)"
  rc=$?
  set -e

  if (( rc == 124 )); then
    echo "install.sh hung on invalid interactive menu input '99\\nabc\\n'" >&2
    return 1
  fi
  if printf '%s' "$out" | grep -qiE 'unbound variable|syntax error|command not found|unexpected EOF|unexpected end of file'; then
    echo "install.sh crashed with shell error on invalid input: $out" >&2
    return 1
  fi
  if (( rc != 0 )); then
    if ! printf '%s' "$out" | grep -qiE 'invalid|unknown|unsupported|unrecognized|selection|choice|option|menu|abort|cancel|eof|no harness'; then
      echo "install.sh exited non-zero (rc=$rc) without an explicit invalid-choice diagnostic: $out" >&2
      return 1
    fi
  fi

  local d cfg
  for d in "$HOME" "$DSH_HOME" "$CODEX_HOME" "$PI_CODING_AGENT_DIR"; do
    [[ -d "$d" ]] || continue
    while IFS= read -r -d '' cfg; do
      jq empty "$cfg" >/dev/null || { echo "Corrupted JSON written on invalid menu input: $cfg" >&2; return 1; }
    done < <(find "$d" -type f -name '*.json' -print0 2>/dev/null)
    while IFS= read -r -d '' cfg; do
      python3 -c 'import sys, tomllib
with open(sys.argv[1], "rb") as fh:
    tomllib.load(fh)' "$cfg" || { echo "Corrupted TOML written on invalid menu input: $cfg" >&2; return 1; }
    done < <(find "$d" -type f -name '*.toml' -print0 2>/dev/null)
    while IFS= read -r -d '' cfg; do
      python3 -c 'import sys
p = sys.argv[1]
with open(p, "r", encoding="utf-8") as fh:
    text = fh.read()
assert text.strip(), f"Empty YAML file: {p}"
for marker in ("<<<<<<<", "=======", ">>>>>>>"):
    assert marker not in text, f"Conflict marker {marker!r} in {p}"
try:
    import yaml
    yaml.safe_load(text)
except ModuleNotFoundError:
    pass' "$cfg" || { echo "Corrupted YAML written on invalid menu input: $cfg" >&2; return 1; }
    done < <(find "$d" -type f \( -name '*.yml' -o -name '*.yaml' \) -print0 2>/dev/null)
  done
}

test_t2_f18_03() {
  e2e_skip_if_missing "$E2E_REPO_ROOT/install.sh" "install.sh not yet implemented (M6 deliverable)"
  _t2_f18_export_rust_env

  local clean_bin="$E2E_TMP_ROOT/clean_bin"
  _t2_f18_build_clean_bin "$clean_bin" 0
  PATH="$clean_bin" command -v cargo >/dev/null 2>&1 || _t2_m5_skip "cargo required for install.sh build"

  local h
  for h in dsh codex agy pi; do
    if PATH="$clean_bin" command -v "$h" >/dev/null 2>&1; then
      echo "Clean PATH unexpectedly still exposes $h" >&2
      return 1
    fi
  done

  local prefix="$E2E_TMP_ROOT/prefix"
  local out=""
  out="$(PATH="$clean_bin" "$E2E_REPO_ROOT/install.sh" --from-source --prefix "$prefix" </dev/null 2>&1)"

  local bin
  for bin in mpa agent-channel agent-memory-tui mpa_project mpa_agent; do
    [[ -f "$prefix/bin/$bin" && -x "$prefix/bin/$bin" ]] || {
      echo "Missing or non-executable binary in minimal PATH install: $prefix/bin/$bin" >&2
      return 1
    }
    "$prefix/bin/$bin" --help >/dev/null 2>&1
  done

  [[ ! -e "$HOME/.pi" ]] || { echo "Unexpected Pi config with zero harnesses" >&2; return 1; }
  [[ ! -e "$HOME/.codex" ]] || { echo "Unexpected Codex config with zero harnesses" >&2; return 1; }
  [[ ! -e "$HOME/.gemini/config/mcp_config.json" ]] || { echo "Unexpected AGY config with zero harnesses" >&2; return 1; }
  [[ ! -e "$HOME/.dsh" ]] || { echo "Unexpected DSH config with zero harnesses" >&2; return 1; }
}

test_t2_f18_04() {
  e2e_skip_if_missing "$E2E_REPO_ROOT/install.sh" "install.sh not yet implemented (M6 deliverable)"
  _t2_f18_export_rust_env

  local clean_bin="$E2E_TMP_ROOT/clean_bin"
  local broken_bin="$E2E_TMP_ROOT/broken_bin"
  _t2_f18_build_clean_bin "$clean_bin" 0
  PATH="$clean_bin" command -v cargo >/dev/null 2>&1 || _t2_m5_skip "cargo required for install.sh build"

  mkdir -p -m 0700 "$broken_bin"
  ln -sf "/nonexistent/codex_target_missing" "$broken_bin/codex"
  [[ -L "$broken_bin/codex" && ! -x "$broken_bin/codex" ]]

  local prefix="$E2E_TMP_ROOT/prefix"
  local out=""
  out="$(PATH="${broken_bin}:${clean_bin}" "$E2E_REPO_ROOT/install.sh" --from-source --prefix "$prefix" </dev/null 2>&1)"

  [[ ! -e "$HOME/.codex" ]] || { echo "Broken symlink codex unexpectedly triggered Codex config in $HOME/.codex" >&2; return 1; }
  if [[ -n "$(find "$CODEX_HOME" -type f 2>/dev/null || true)" ]]; then
    echo "Broken symlink codex unexpectedly wrote files into $CODEX_HOME" >&2
    return 1
  fi
}

test_t2_f18_05() {
  e2e_skip_if_missing "$E2E_REPO_ROOT/install.sh" "install.sh not yet implemented (M6 deliverable)"

  local nocargo_bin="$E2E_TMP_ROOT/nocargo_bin"
  _t2_f18_build_clean_bin "$nocargo_bin" 1

  if PATH="$nocargo_bin" command -v cargo >/dev/null 2>&1 || PATH="$nocargo_bin" command -v rustc >/dev/null 2>&1; then
    echo "Sanitized nocargo_bin still resolved cargo or rustc" >&2
    return 1
  fi

  local prefix="$E2E_TMP_ROOT/prefix"
  local out="" rc=0
  set +e
  out="$(env -u CARGO -u RUSTC -u RUSTUP_HOME -u CARGO_HOME PATH="$nocargo_bin" "$E2E_REPO_ROOT/install.sh" --from-source --prefix "$prefix" </dev/null 2>&1)"
  rc=$?
  set -e

  if (( rc == 0 )); then
    echo "install.sh unexpectedly succeeded without cargo/rustc" >&2
    return 1
  fi
  if ! printf '%s' "$out" | grep -qiE 'cargo|rustc|rust'; then
    echo "Expected prerequisite diagnostic mentioning cargo/rustc, got: $out" >&2
    return 1
  fi
  [[ ! -e "$prefix/bin/agent-channel" ]] || { echo "install.sh installed binaries despite missing cargo" >&2; return 1; }
}

# ==============================================================================
# F19: E2E Suite Runner & Final Gates (T2-F19-01 .. T2-F19-05)
# ==============================================================================

_t2_f19_make_iso_e2e() {
  local dest_root="$1"
  mkdir -p -m 0700 \
    "$dest_root/tests/e2e/lib" \
    "$dest_root/tests/e2e/fixtures" \
    "$dest_root/tests/e2e/tier1" \
    "$dest_root/tests/e2e/tier2" \
    "$dest_root/tests/e2e/tier3" \
    "$dest_root/tests/e2e/tier4"
  cp "$E2E_ROOT_DIR/run.sh" "$dest_root/tests/e2e/run.sh"
  cp "$E2E_LIB_DIR/common.sh" "$dest_root/tests/e2e/lib/common.sh"
  cp "$E2E_LIB_DIR/e2e_lib.py" "$dest_root/tests/e2e/lib/e2e_lib.py"
  chmod 0755 "$dest_root/tests/e2e/run.sh"
  local f
  shopt -s nullglob
  for f in "$E2E_FIXTURES_DIR"/*.json; do
    cp "$f" "$dest_root/tests/e2e/fixtures/"
  done
  shopt -u nullglob
}

_t2_f19_run_iso_runner() {
  local iso_root="$1"
  local tmp_base="$2"
  shift 2
  mkdir -p -m 0700 "$tmp_base"
  env \
    -u E2E_RESULTS_FILE \
    -u E2E_MANIFEST_FILE \
    -u E2E_CASE_SKIP_FILE \
    -u E2E_DRY_RUN \
    -u E2E_FILTER \
    -u E2E_RUN_TMP \
    -u E2E_STRICT \
    -u E2E_BIN_DIR \
    -u E2E_KEEP_TMP \
    E2E_TMP_BASE="$tmp_base" \
    "$iso_root/tests/e2e/run.sh" "$@"
}

test_t2_f19_01() {
  local out_tier="" rc_tier=0
  set +e
  out_tier="$("$E2E_ROOT_DIR/run.sh" --tier 99 2>&1)"
  rc_tier=$?
  set -e
  e2e_assert_eq "$rc_tier" "2" "run.sh --tier 99 exits 2"
  e2e_assert_contains "$out_tier" "invalid --tier '99'" "reports invalid --tier '99'"

  local out_unk="" rc_unk=0
  set +e
  out_unk="$("$E2E_ROOT_DIR/run.sh" --unknown-flag 2>&1)"
  rc_unk=$?
  set -e
  e2e_assert_eq "$rc_unk" "2" "run.sh --unknown-flag exits 2"
  e2e_assert_contains "$out_unk" "unknown option '--unknown-flag'" "reports unknown option"
  e2e_assert_contains "$out_unk" "Usage:" "prints usage text on unknown flag"

  local out_miss="" rc_miss=0
  set +e
  out_miss="$("$E2E_ROOT_DIR/run.sh" --tier 2>&1)"
  rc_miss=$?
  set -e
  e2e_assert_eq "$rc_miss" "2" "run.sh --tier with missing arg exits 2"
  e2e_assert_contains "$out_miss" "--tier requires an argument" "reports missing --tier argument"
}

test_t2_f19_02() {
  _t2_m5_require_jq

  local iso="$E2E_TMP_ROOT/iso02"
  _t2_f19_make_iso_e2e "$iso"

  cat > "$iso/tests/e2e/tier4/tier4_strict_skip.sh" <<'EOF'
#!/usr/bin/env bash
declare -F e2e_register_test >/dev/null || source "${BASH_SOURCE[0]%/*}/../lib/common.sh"
t4_sc_01() { e2e_skip_if_missing /nonexistent/cap_xyz "missing cap_xyz"; }
t4_sc_pass() { return 0; }
e2e_register_test "T4-SC-01" "4" "F19" t4_sc_01 "skipped case"
for n in 02 03 04 05 06 07 08 09 10; do
  e2e_register_test "T4-SC-${n}" "4" "F19" t4_sc_pass "passing case ${n}"
done
EOF
  chmod 0755 "$iso/tests/e2e/tier4/tier4_strict_skip.sh"

  local bdir=""
  bdir="$(_t2_m5_resolve_bin_dir || printf '%s' "$E2E_REPO_ROOT/target/release")"
  local rep="$E2E_TMP_ROOT/rep02.json"
  local out="" rc=0
  set +e
  out="$(_t2_f19_run_iso_runner "$iso" "$E2E_TMP_ROOT/t02_tmp" --tier 4 --strict --bin-dir "$bdir" --report-json "$rep" 2>&1)"
  rc=$?
  set -e

  e2e_assert_eq "$rc" "1" "run.sh --strict exits 1 when any case is SKIP"
  e2e_assert_contains "$out" "--strict failed (skipped=1" "prints --strict failure summary"
  [[ -f "$rep" ]] || { echo "Missing report JSON $rep" >&2; return 1; }
  jq -e '
    .summary.total == 10
    and .summary.passed == 9
    and .summary.failed == 0
    and .summary.skipped == 1
    and .cases[0].id == "T4-SC-01"
    and .cases[0].status == "SKIP"
  ' "$rep" >/dev/null
}

test_t2_f19_03() {
  _t2_m5_require_jq

  local iso="$E2E_TMP_ROOT/iso03"
  _t2_f19_make_iso_e2e "$iso"

  cat > "$iso/tests/e2e/tier1/tier1_missing_bin.sh" <<'EOF'
#!/usr/bin/env bash
declare -F e2e_register_test >/dev/null || source "${BASH_SOURCE[0]%/*}/../lib/common.sh"
t1_skip_bin() { e2e_skip_if_missing AGENT_CHANNEL "agent-channel missing"; }
t1_pass() { return 0; }
for fnum in $(seq -w 1 19); do
  for cnum in 01 02 03 04 05; do
    cid="T1-F${fnum}-${cnum}"
    if [[ "$cid" == "T1-F01-01" ]]; then
      e2e_register_test "$cid" "1" "F${fnum}" t1_skip_bin "requires agent-channel"
    else
      e2e_register_test "$cid" "1" "F${fnum}" t1_pass "dummy ${cid}"
    fi
  done
done
EOF
  chmod 0755 "$iso/tests/e2e/tier1/tier1_missing_bin.sh"

  local rep_dry="$E2E_TMP_ROOT/rep03_dry.json"
  _t2_f19_run_iso_runner "$iso" "$E2E_TMP_ROOT/t03_dry_tmp" \
    --dry-run --bin-dir /nonexistent/dir --tier 1 --report-json "$rep_dry" >/dev/null
  jq -e '
    .preflight.binaries["agent-channel"].status == "missing"
    and .preflight.binaries["mpa_project"].status == "missing"
    and .preflight.binaries["mpa_agent"].status == "missing"
    and .preflight.binaries["agent-memory-tui"].status == "missing"
  ' "$rep_dry" >/dev/null

  local rep_strict="$E2E_TMP_ROOT/rep03_strict.json"
  local out_strict="" rc_strict=0
  set +e
  out_strict="$(_t2_f19_run_iso_runner "$iso" "$E2E_TMP_ROOT/t03_strict_tmp" \
    --strict --bin-dir /nonexistent/dir --tier 1 --filter 'T1-F01-01' --report-json "$rep_strict" 2>&1)"
  rc_strict=$?
  set -e

  e2e_assert_eq "$rc_strict" "1" "--strict fails with missing --bin-dir"
  e2e_assert_contains "$out_strict" "--strict failed (skipped=1" "reports strict skip failure"
  jq -e '
    .preflight.binaries["agent-channel"].status == "missing"
    and .summary.total == 1
    and .summary.skipped == 1
  ' "$rep_strict" >/dev/null
}

test_t2_f19_04() {
  _t2_m5_require_jq
  _t2_m5_require_python3

  # Subcheck A: run.sh suite records FAIL, cleans PGIDs/dirs, and continues to next case
  local iso="$E2E_TMP_ROOT/iso04"
  _t2_f19_make_iso_e2e "$iso"
  local markers="$E2E_TMP_ROOT/markers04"
  mkdir -p -m 0700 "$markers"

  cat > "$iso/tests/e2e/tier4/tier4_fail_cont.sh" <<'EOF'
#!/usr/bin/env bash
declare -F e2e_register_test >/dev/null || source "${BASH_SOURCE[0]%/*}/../lib/common.sh"
t4_sc_01_fail() {
  e2e_spawn_bg sleep 60
  local pgid
  pgid="$(ps -o pgid= -p "$E2E_LAST_PID" | tr -d ' ')"
  printf '%s\n' "$pgid" > "$OUTER_MARKERS/fail_pgid"
  printf '%s\n' "$E2E_TMP_ROOT" > "$OUTER_MARKERS/fail_dir"
  e2e_assert_eq "actual" "expected" "deliberate failure"
}
t4_sc_02_cont() {
  printf 'continued\n' > "$OUTER_MARKERS/cont_marker"
}
e2e_register_test "T4-SC-01" "4" "F19" t4_sc_01_fail "deliberate failing assertion"
e2e_register_test "T4-SC-02" "4" "F19" t4_sc_02_cont "subsequent case must still execute"
EOF
  chmod 0755 "$iso/tests/e2e/tier4/tier4_fail_cont.sh"

  local rep04="$E2E_TMP_ROOT/rep04.json"
  local rc_suite=0
  set +e
  OUTER_MARKERS="$markers" _t2_f19_run_iso_runner "$iso" "$E2E_TMP_ROOT/t04_tmp" \
    --tier 4 --report-json "$rep04" >/dev/null 2>&1
  rc_suite=$?
  set -e
  e2e_assert_eq "$rc_suite" "1" "run.sh exits 1 when suite contains a FAIL"

  local fpgid fdir
  fpgid="$(cat "$markers/fail_pgid")"
  fdir="$(cat "$markers/fail_dir")"
  python3 "$E2E_LIB_PY" pgid-check --pgid "$fpgid" --wait-gone 2.0 >/dev/null
  [[ ! -d "$fdir" ]] || { echo "Failed case temp dir not cleaned up: $fdir" >&2; return 1; }
  e2e_assert_eq "$(cat "$markers/cont_marker")" "continued" "suite continued after failing case"
  jq -e '
    .summary.total == 2
    and .summary.failed == 1
    and .summary.passed == 1
    and .cases[0].status == "FAIL"
    and .cases[1].status == "PASS"
  ' "$rep04" >/dev/null

  # Subcheck B: direct e2e_run_case without E2E_RESULTS_FILE returns 1 and cleans up
  local direct_markers="$E2E_TMP_ROOT/direct_markers04"
  mkdir -p -m 0700 "$direct_markers" "$E2E_TMP_ROOT/t04_direct"
  local direct_out="" direct_rc=0
  set +e
  direct_out="$(
    env \
      -u E2E_RESULTS_FILE \
      -u E2E_MANIFEST_FILE \
      -u E2E_CASE_SKIP_FILE \
      -u E2E_RUN_TMP \
      -u E2E_TMP_ROOT \
      E2E_DRY_RUN=0 \
      E2E_FILTER="*" \
      E2E_KEEP_TMP=0 \
      E2E_TMP_BASE="$E2E_TMP_ROOT/t04_direct" \
      E2E_LIB_DIR="$E2E_LIB_DIR" \
      DIRECT_MARKERS="$direct_markers" \
      bash -c '
        set -euo pipefail
        source "$E2E_LIB_DIR/common.sh"
        _direct_fail() {
          e2e_spawn_bg sleep 60
          ps -o pgid= -p "$E2E_LAST_PID" | tr -d " " > "$DIRECT_MARKERS/pgid"
          printf "%s\n" "$E2E_TMP_ROOT" > "$DIRECT_MARKERS/dir"
          e2e_assert_eq "x" "y" "direct fail"
        }
        e2e_run_case "T2-F19-99" "2" "F19" _direct_fail "direct"
      ' 2>&1
  )"
  direct_rc=$?
  set -e

  e2e_assert_eq "$direct_rc" "1" "direct e2e_run_case returns 1 on failure"
  e2e_assert_contains "$direct_out" "[FAIL] T2-F19-99" "direct e2e_run_case prints [FAIL]"
  local dpgid ddir
  dpgid="$(cat "$direct_markers/pgid")"
  ddir="$(cat "$direct_markers/dir")"
  python3 "$E2E_LIB_PY" pgid-check --pgid "$dpgid" --wait-gone 2.0 >/dev/null
  [[ ! -d "$ddir" ]] || { echo "Direct e2e_run_case temp dir not cleaned up: $ddir" >&2; return 1; }
}

test_t2_f19_05() {
  local iso="$E2E_TMP_ROOT/iso05"
  _t2_f19_make_iso_e2e "$iso"

  cat > "$iso/tests/e2e/tier4/tier4_keep.sh" <<'EOF'
#!/usr/bin/env bash
declare -F e2e_register_test >/dev/null || source "${BASH_SOURCE[0]%/*}/../lib/common.sh"
t4_sc_keep() {
  printf 'kept_marker\n' > "$E2E_TMP_ROOT/marker.txt"
}
e2e_register_test "T4-SC-01" "4" "F19" t4_sc_keep "write marker in E2E_TMP_ROOT"
EOF
  chmod 0755 "$iso/tests/e2e/tier4/tier4_keep.sh"

  # 1. Default run (without --keep-tmp) removes per-case temp root
  local def_base="$E2E_TMP_ROOT/t05_def"
  local def_out=""
  def_out="$(_t2_f19_run_iso_runner "$iso" "$def_base" --tier 4 2>&1)"
  if [[ "$def_out" == *"[KEEP_TMP] Preserving"* ]]; then
    echo "Default run unexpectedly emitted KEEP_TMP: $def_out" >&2
    return 1
  fi
  local def_leftover
  def_leftover="$(find "$def_base" -maxdepth 1 -name 'mpa-e2e-*' -print)"
  e2e_assert_eq "$def_leftover" "" "default cleanup leaves zero mpa-e2e-* dirs"

  # 2. --keep-tmp run preserves per-case temp root and prints its path
  local keep_base="$E2E_TMP_ROOT/t05_keep"
  local keep_out=""
  keep_out="$(_t2_f19_run_iso_runner "$iso" "$keep_base" --tier 4 --keep-tmp 2>&1)"
  e2e_assert_contains "$keep_out" "[KEEP_TMP] Preserving " "prints preserved temp root path"

  local kept_dir=""
  kept_dir="$(printf '%s\n' "$keep_out" | sed -n 's/^\[KEEP_TMP\] Preserving //p' | head -n 1)"
  [[ -n "$kept_dir" && -d "$kept_dir" && -f "$kept_dir/marker.txt" ]] || {
    echo "Preserved temp root or marker.txt missing (kept_dir='$kept_dir')" >&2
    return 1
  }
  e2e_assert_eq "$(cat "$kept_dir/marker.txt")" "kept_marker" "preserved marker content"

  local runner_leftover
  runner_leftover="$(find "$keep_base" -maxdepth 1 -name 'mpa-e2e-runner.*' -print)"
  e2e_assert_eq "$runner_leftover" "" "runner scratch mpa-e2e-runner.* still cleaned up"
}

# ==============================================================================
# Case Registration (25 Tier 2 Cases: F13, F14, F17, F18, F19)
# ==============================================================================

e2e_register_test "T2-F13-01" "2" "F13" test_t2_f13_01 "Max-8 concurrent subagent pool limit rejects or queues 9th spawn"
e2e_register_test "T2-F13-02" "2" "F13" test_t2_f13_02 "subagent_spawn rejects invalid role 'admin' via schema validation"
e2e_register_test "T2-F13-03" "2" "F13" test_t2_f13_03 "reader and reviewer subagents enforce read-only worktree"
e2e_register_test "T2-F13-04" "2" "F13" test_t2_f13_04 "OS-level AGENT_CHANNEL_* vars stripped from Subagent host and exec-mcp"
e2e_register_test "T2-F13-05" "2" "F13" test_t2_f13_05 "Unknown or already-cancelled subagent_output and subagent_cancel return errors"

e2e_register_test "T2-F14-01" "2" "F14" test_t2_f14_01 "Watchdog exponential backoff caps at <= 3 retries with non-decreasing intervals"
e2e_register_test "T2-F14-02" "2" "F14" test_t2_f14_02 "SIGKILL Subagent OS host triggers replacement host spawn and session resume"
e2e_register_test "T2-F14-03" "2" "F14" test_t2_f14_03 "Leader retry exhaustion preserves Leader 1 without silent promotion of Peer 2"
e2e_register_test "T2-F14-04" "2" "F14" test_t2_f14_04 "Exhausted/degraded Leader blocks Peer 2 escalation to ID 0 cleanly"
e2e_register_test "T2-F14-05" "2" "F14" test_t2_f14_05 "mpa_project pause prevents false Watchdog crash or stall recovery"

e2e_register_test "T2-F17-01" "2" "F17" test_t2_f17_01 "mpa_agent switch while busy drains or blocks safely without leaking exec-mcp PGIDs"
e2e_register_test "T2-F17-02" "2" "F17" test_t2_f17_02 "mpa_agent switch --harness invalid_harness rejected non-zero leaving agent running"
e2e_register_test "T2-F17-03" "2" "F17" test_t2_f17_03 "mpa_agent switch on unhired agent rejected cleanly without crashing daemon"
e2e_register_test "T2-F17-04" "2" "F17" test_t2_f17_04 "hire and send into aborted project p1 rejected cleanly with zero active jobs"
e2e_register_test "T2-F17-05" "2" "F17" test_t2_f17_05 "mpa_agent switch to missing or non-executable harness preserves MemOS and worktree"

e2e_register_test "T2-F18-01" "2" "F18" test_t2_f18_01 "install.sh --prefix on unwritable directory fails non-zero before modifying files"
e2e_register_test "T2-F18-02" "2" "F18" test_t2_f18_02 "install.sh handles invalid interactive menu input gracefully without corruption"
e2e_register_test "T2-F18-03" "2" "F18" test_t2_f18_03 "install.sh on minimal PATH with zero harnesses installs 5 binaries and exits 0"
e2e_register_test "T2-F18-04" "2" "F18" test_t2_f18_04 "install.sh treats broken codex symlink as not installed without crashing"
e2e_register_test "T2-F18-05" "2" "F18" test_t2_f18_05 "install.sh fails prerequisite check early when cargo/rustc is missing"

e2e_register_test "T2-F19-01" "2" "F19" test_t2_f19_01 "run.sh --tier 99 and --unknown-flag exit 2 with usage diagnostics"
e2e_register_test "T2-F19-02" "2" "F19" test_t2_f19_02 "run.sh --strict exits non-zero when a tier contains a SKIP case"
e2e_register_test "T2-F19-03" "2" "F19" test_t2_f19_03 "run.sh --bin-dir /nonexistent/dir marks binaries missing and fails --strict"
e2e_register_test "T2-F19-04" "2" "F19" test_t2_f19_04 "e2e_run_case on failing assertion records FAIL, cleans PGIDs/dirs, and continues suite"
e2e_register_test "T2-F19-05" "2" "F19" test_t2_f19_05 "run.sh --keep-tmp preserves per-case temp root while default cleans up"

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  e2e_dispatch_registered
fi
