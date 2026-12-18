#!/usr/bin/env bash
# Tier 4 E2E Scenarios (Part 1): Control Plane Lifecycle & Live Harness Teams
# Covers: T4-SC-01 .. T4-SC-06

set -euo pipefail

if ! declare -F e2e_register_test >/dev/null 2>&1; then
  # shellcheck source=../lib/common.sh
  source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib/common.sh"
fi

_t4_skip() {
  local reason="$1"
  if [[ -n "${E2E_CASE_SKIP_FILE:-}" ]]; then
    printf '%s\n' "$reason" > "$E2E_CASE_SKIP_FILE"
  fi
  if [[ "${BASH_SUBSHELL:-0}" -gt 0 ]]; then
    exit 77
  fi
  echo "[SKIP] $reason" >&2
  return 77
}

_t4_real_home() {
  local real_home=""
  real_home="$(getent passwd "$(id -un)" 2>/dev/null | cut -d: -f6 || true)"
  if [[ -z "$real_home" ]]; then
    real_home="$(python3 -c 'import os, pwd; print(pwd.getpwuid(os.getuid()).pw_dir)' 2>/dev/null || true)"
  fi
  printf '%s\n' "$real_home"
}

_t4_prepare_env() {
  if [[ -z "${E2E_BIN_DIR:-}" ]]; then
    if [[ -x "${E2E_REPO_ROOT}/target/release/agent-channel" ]]; then
      export E2E_BIN_DIR="${E2E_REPO_ROOT}/target/release"
    elif [[ -x "${E2E_REPO_ROOT}/target/debug/agent-channel" ]]; then
      export E2E_BIN_DIR="${E2E_REPO_ROOT}/target/debug"
    fi
  fi
  if [[ -n "${E2E_BIN_DIR:-}" ]]; then
    export PATH="${E2E_BIN_DIR}:${PATH}"
  fi
  export MPA_DATA_DIR="${XDG_DATA_HOME}/my-power-agent"
  mkdir -p -m 0700 "$MPA_DATA_DIR"

  local real_home=""
  real_home="$(_t4_real_home)"
  if [[ -n "$real_home" && -d "$real_home" ]]; then
    if [[ -z "${MPA_AGY_SOURCE_HOME:-}" && -r "$real_home/.gemini/antigravity-cli/antigravity-oauth-token" ]]; then
      export MPA_AGY_SOURCE_HOME="$real_home"
    fi
    if [[ -z "${MPA_DSH_SOURCE_HOME:-}" && -r "$real_home/.dsh/.credentials.yaml" ]]; then
      export MPA_DSH_SOURCE_HOME="$real_home/.dsh"
    fi
    if [[ -z "${MPA_PI_SOURCE_AGENT_DIR:-}" && -r "$real_home/.pi/agent/auth.json" ]]; then
      export MPA_PI_SOURCE_AGENT_DIR="$real_home/.pi/agent"
    fi
    if [[ -z "${MPA_CODEX_SOURCE_HOME:-}" && -r "$real_home/.codex/auth.json" ]]; then
      export MPA_CODEX_SOURCE_HOME="$real_home/.codex"
    fi
    local pi_agent_src="${MPA_PI_SOURCE_AGENT_DIR:-$real_home/.pi/agent}"
    if [[ -z "${MPA_PI_SDK_PATH:-}" && -n "$pi_agent_src" && -r "$pi_agent_src/install/current-version" ]]; then
      local pi_ver=""
      pi_ver="$(tr -d '[:space:]' < "$pi_agent_src/install/current-version" 2>/dev/null || true)"
      if [[ -n "$pi_ver" && -r "$pi_agent_src/install/releases/$pi_ver/node_modules/@earendil-works/pi-coding-agent/dist/index.js" ]]; then
        export MPA_PI_SDK_PATH="$pi_agent_src/install/releases/$pi_ver/node_modules/@earendil-works/pi-coding-agent/dist/index.js"
      fi
    fi
  fi
}

_t4_agent_channel_bin() {
  local cand
  for cand in \
    "${E2E_BIN_DIR:-}/agent-channel" \
    "${E2E_REPO_ROOT}/target/release/agent-channel" \
    "${E2E_REPO_ROOT}/target/debug/agent-channel"; do
    if [[ -x "$cand" ]]; then
      printf '%s\n' "$cand"
      return 0
    fi
  done
  command -v agent-channel
}

_t4_assert_nonzero() {
  local had_e=0
  [[ $- == *e* ]] && had_e=1
  set +e
  local out
  out="$("$@" 2>&1)"
  local rc=$?
  (( had_e )) && set -e
  if [[ "$rc" -eq 0 ]]; then
    printf 'ASSERT_NONZERO FAILED: expected non-zero exit, got 0 for: %s\n%s\n' "$*" "$out" >&2
    return 1
  fi
  if [[ "$rc" -eq 126 || "$rc" -eq 127 ]]; then
    printf 'ASSERT_NONZERO FAILED: invocation error (rc=%d) for: %s\n%s\n' "$rc" "$*" "$out" >&2
    return 1
  fi
  if printf '%s' "$out" | grep -qE 'command not found|JSONDecodeError|Extra data:|Expecting value:'; then
    printf 'ASSERT_NONZERO FAILED: client/shell parse error masked as rejection for: %s\n%s\n' "$*" "$out" >&2
    return 1
  fi
  return 0
}

_t4_assert_mcp_rejected() {
  local cred_file="$1"
  local tool="$2"
  local args_json="${3:-}"
  [[ -n "$args_json" ]] || args_json="{}"
  local timeout_sec="${4:-15}"
  local bin_path raw_out rc=0
  bin_path="$(_t4_agent_channel_bin)"

  local had_e=0
  [[ $- == *e* ]] && had_e=1
  set +e
  raw_out="$(python3 "$E2E_LIB_PY" mcp-call \
    --raw \
    --bin "$bin_path" \
    --subcommand mcp \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred-file "$cred_file" \
    --tool "$tool" \
    --args "$args_json" \
    --timeout "$timeout_sec" 2>&1)"
  rc=$?
  (( had_e )) && set -e

  if [[ "$rc" -ne 0 ]]; then
    printf 'ASSERT_MCP_REJECTED FAILED: mcp-call --raw failed (rc=%d) for tool=%s: %s\n' "$rc" "$tool" "$raw_out" >&2
    return 1
  fi

  python3 - "$tool" "$raw_out" <<'PYEOF'
import json, sys

tool, raw_text = sys.argv[1], sys.argv[2]
raw = json.loads(raw_text)
if isinstance(raw.get("error"), dict) or raw.get("error") is not None:
    sys.exit(0)
res = raw.get("result")
if isinstance(res, dict):
    if res.get("isError") is True:
        sys.exit(0)
    sc = res.get("structuredContent")
    if isinstance(sc, dict) and sc.get("ok") is False:
        sys.exit(0)
    if isinstance(res.get("content"), list):
        for item in res["content"]:
            if isinstance(item, dict) and item.get("type") == "text":
                try:
                    parsed = json.loads(item.get("text") or "")
                    if isinstance(parsed, dict) and parsed.get("ok") is False:
                        sys.exit(0)
                except Exception:
                    pass
raise AssertionError(f"Expected MCP server rejection for tool={tool}, got: {raw}")
PYEOF
}

_t4_find_cred_file() {
  local agent_id="$1"
  local cand
  for cand in \
    "${AGENT_CHANNEL_STATE_DIR}/credentials/agent-${agent_id}.json" \
    "${AGENT_CHANNEL_STATE_DIR}/credentials/${agent_id}.json" \
    "${AGENT_CHANNEL_STATE_DIR}/agent-${agent_id}.json"; do
    if [[ -f "$cand" ]]; then
      e2e_assert_file_mode "$cand" 600
      printf '%s\n' "$cand"
      return 0
    fi
  done
  echo "Credential file not found for agent_id=$agent_id under $AGENT_CHANNEL_STATE_DIR" >&2
  return 1
}

_t4_mcp_call() {
  local cred_file="$1"
  local tool="$2"
  local args_json="${3:-}"
  [[ -n "$args_json" ]] || args_json="{}"
  local timeout_sec="${4:-15}"
  local bin_path
  bin_path="$(_t4_agent_channel_bin)"
  python3 "$E2E_LIB_PY" mcp-call \
    --bin "$bin_path" \
    --subcommand mcp \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred-file "$cred_file" \
    --tool "$tool" \
    --args "$args_json" \
    --timeout "$timeout_sec"
}

_t4_mcp_list() {
  local cred_file="$1"
  local timeout_sec="${2:-15}"
  local bin_path
  bin_path="$(_t4_agent_channel_bin)"
  python3 "$E2E_LIB_PY" mcp-list \
    --bin "$bin_path" \
    --subcommand mcp \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred-file "$cred_file" \
    --timeout "$timeout_sec"
}

_t4_require_mcp_tools() {
  local cred_file="$1"
  local reason="$2"
  shift 2
  local tools_json
  tools_json="$(_t4_mcp_list "$cred_file" 10)"
  if ! python3 - "$tools_json" "$@" <<'PYEOF'
import json, sys
data = json.loads(sys.argv[1])
present = {t.get("name") for t in data.get("tools", [])}
missing = [name for name in sys.argv[2:] if name not in present]
sys.exit(0 if not missing else 1)
PYEOF
  then
    if [[ "${E2E_STRICT:-0}" == "1" ]]; then
      echo "$reason (strict mode)" >&2
      return 1
    fi
    _t4_skip "$reason"
  fi
}

_t4_exec_mcp_list() {
  local timeout_sec="${1:-15}"
  local bin_path
  bin_path="$(_t4_agent_channel_bin)"
  python3 "$E2E_LIB_PY" mcp-list \
    --bin "$bin_path" \
    --subcommand exec-mcp \
    --strip-channel-env \
    --timeout "$timeout_sec"
}

_t4_exec_mcp_call() {
  local tool="$1"
  local args_json="${2:-}"
  [[ -n "$args_json" ]] || args_json="{}"
  local timeout_sec="${3:-15}"
  local bin_path
  bin_path="$(_t4_agent_channel_bin)"
  python3 "$E2E_LIB_PY" mcp-call \
    --bin "$bin_path" \
    --subcommand exec-mcp \
    --strip-channel-env \
    --tool "$tool" \
    --args "$args_json" \
    --timeout "$timeout_sec"
}

_t4_track_state_daemons() {
  local state_dir="${AGENT_CHANNEL_STATE_DIR}"
  local pid pgid
  while IFS=$'\t' read -r pid pgid; do
    [[ -n "$pid" && -n "$pgid" ]] || continue
    e2e_track_pgid "$pid" "$pgid" || true
  done < <(
    python3 - "$state_dir" <<'PYEOF'
import os, subprocess, sys
state_dir = sys.argv[1]
self_pgid = os.getpgid(0)
proc = subprocess.run(["ps", "-eo", "pid=,pgid=,stat=,args="], capture_output=True, text=True, check=False)
for line in proc.stdout.splitlines():
    parts = line.strip().split(None, 3)
    if len(parts) < 4:
        continue
    try:
        pid, pgid = int(parts[0]), int(parts[1])
    except ValueError:
        continue
    stat, args = parts[2], parts[3]
    if "Z" in stat or pgid <= 1 or pgid == self_pgid:
        continue
    if "agent-channel" in args and state_dir in args:
        print(f"{pid}\t{pgid}")
PYEOF
  )
}

_t4_stop_state_daemons() {
  local state_dir="${AGENT_CHANNEL_STATE_DIR}"
  python3 - "$state_dir" <<'PYEOF'
import os, signal, subprocess, sys, time
state_dir = sys.argv[1]
self_pgid = os.getpgid(0)

def find_pgids():
    proc = subprocess.run(["ps", "-eo", "pid=,pgid=,stat=,args="], capture_output=True, text=True, check=False)
    pgids = set()
    for line in proc.stdout.splitlines():
        parts = line.strip().split(None, 3)
        if len(parts) < 4:
            continue
        try:
            pgid = int(parts[1])
        except ValueError:
            continue
        if "Z" in parts[2] or pgid <= 1 or pgid == self_pgid:
            continue
        if "agent-channel" in parts[3] and state_dir in parts[3]:
            pgids.add(pgid)
    return sorted(pgids)

pgids = find_pgids()
for pgid in pgids:
    try:
        os.killpg(pgid, signal.SIGTERM)
    except ProcessLookupError:
        pass
deadline = time.monotonic() + 2.5
while time.monotonic() < deadline and find_pgids():
    time.sleep(0.05)
for pgid in find_pgids():
    try:
        os.killpg(pgid, signal.SIGKILL)
    except ProcessLookupError:
        pass
PYEOF
}

_t4_pick_any_harness() {
  local h
  for h in dsh agy pi codex; do
    local var="E2E_HAS_$(printf '%s' "$h" | tr '[:lower:]' '[:upper:]')"
    if [[ "${!var:-0}" == "1" ]]; then
      printf '%s\n' "$h"
      return 0
    fi
  done
  return 1
}

_t4_has_live_llm_auth() {
  local harness="$1"
  _t4_prepare_env
  if [[ "${E2E_LIVE_LLM:-0}" == "1" ]]; then
    return 0
  fi
  local k
  for k in \
    OPENAI_API_KEY DEEPSEEK_API_KEY ANTHROPIC_API_KEY GEMINI_API_KEY GOOGLE_API_KEY \
    OPENROUTER_API_KEY MPA_LLM_API_KEY PI_API_KEY DSH_API_KEY CODEX_API_KEY ANTIGRAVITY_API_KEY; do
    if [[ -n "${!k:-}" ]]; then
      return 0
    fi
  done
  local real_home=""
  real_home="$(_t4_real_home)"
  case "$harness" in
    pi)
      [[ -n "${PI_OAUTH_TOKEN:-}" ]] && return 0
      [[ -n "${MPA_PI_SOURCE_AGENT_DIR:-}" && -r "${MPA_PI_SOURCE_AGENT_DIR}/auth.json" ]] && return 0
      [[ -n "$real_home" && -r "$real_home/.pi/agent/auth.json" ]] && return 0
      ;;
    dsh)
      [[ -n "${DSH_TOKEN:-}" ]] && return 0
      [[ -n "${MPA_DSH_SOURCE_HOME:-}" && -r "${MPA_DSH_SOURCE_HOME}/.credentials.yaml" ]] && return 0
      [[ -n "$real_home" && -r "$real_home/.dsh/.credentials.yaml" ]] && return 0
      ;;
    codex)
      [[ -n "${CODEX_AUTH_JSON:-}" ]] && return 0
      [[ -n "${MPA_CODEX_SOURCE_HOME:-}" && -r "${MPA_CODEX_SOURCE_HOME}/auth.json" ]] && return 0
      [[ -n "$real_home" && -r "$real_home/.codex/auth.json" ]] && return 0
      ;;
    agy)
      [[ -n "${AGY_AUTH_JSON:-}" ]] && return 0
      [[ -n "${MPA_AGY_SOURCE_HOME:-}" && -r "${MPA_AGY_SOURCE_HOME}/.gemini/antigravity-cli/antigravity-oauth-token" ]] && return 0
      [[ -n "${MPA_AGY_SOURCE_HOME:-}" && -r "${MPA_AGY_SOURCE_HOME}/antigravity-oauth-token" ]] && return 0
      [[ -n "$real_home" && -r "$real_home/.gemini/antigravity-cli/antigravity-oauth-token" ]] && return 0
      ;;
  esac
  return 1
}

_t4_wait_project_idle() {
  local proj="$1"
  local timeout_sec="${2:-300}"
  local start_ms cancel_at_ms deadline
  start_ms="$(e2e_now_ms)"
  cancel_at_ms=$(( start_ms + (timeout_sec * 750) ))
  deadline=$(( start_ms + timeout_sec * 1000 ))
  local cancelled_leftover=0
  local settle_streak=0
  local last_diag=""
  while (( $(e2e_now_ms) < deadline )); do
    last_diag="$(python3 - "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" "$AGENT_CHANNEL_STATE_DIR/admin.sock" "$E2E_LIB_DIR" "$proj" <<'PYEOF' 2>/dev/null || echo "BUSY:probe_error"
import json, sqlite3, sys
sys.path.insert(0, sys.argv[3])
from e2e_lib import uds_request

db_path, sock_path, _, proj = sys.argv[1:5]
conn = sqlite3.connect(db_path, timeout=5.0)
try:
    rows = conn.execute(
        "SELECT a.id, a.lifecycle_status FROM project_members pm JOIN agents a ON a.id = pm.agent_id WHERE pm.project_name = ? ORDER BY a.id",
        (proj,),
    ).fetchall()
    if not rows:
        print("IDLE")
        sys.exit(0)
    busy_reasons = []
    for aid, db_status in rows:
        if db_status in ("running", "starting"):
            busy_reasons.append(f"agent={aid}:db_status={db_status}")
        sub_cnt = conn.execute(
            "SELECT count(*) FROM subagents WHERE captain_id = ? AND status IN ('queued', 'running')",
            (aid,),
        ).fetchone()[0]
        if sub_cnt > 0:
            busy_reasons.append(f"agent={aid}:db_subagents={sub_cnt}")
        exec_cnt = conn.execute(
            "SELECT count(*) FROM exec_jobs WHERE owner_agent_id = ? AND status = 'running'",
            (aid,),
        ).fetchone()[0]
        if exec_cnt > 0:
            busy_reasons.append(f"agent={aid}:db_exec_jobs={exec_cnt}")
        status_code, body = uds_request(
            sock_path,
            "GET",
            f"/api/v1/orchestrator/agents/{aid}/status",
            timeout=5.0,
        )
        if status_code != 200 or not isinstance(body, dict):
            busy_reasons.append(f"agent={aid}:status_http={status_code}")
            continue
        ag_status = ((body.get("agent") or {}).get("lifecycle_status")) or ""
        if ag_status in ("running", "starting"):
            busy_reasons.append(f"agent={aid}:api_status={ag_status}")
        if body.get("turn_active") is True:
            busy_reasons.append(f"agent={aid}:turn_active=true")
        qlen = int(body.get("wakeup_queue_len") or 0)
        if qlen > 0:
            busy_reasons.append(f"agent={aid}:wakeup_queue_len={qlen}")
        api_subs = [s for s in (body.get("subagents") or []) if s.get("status") in ("queued", "running")]
        if api_subs:
            busy_reasons.append(f"agent={aid}:api_subagents={len(api_subs)}")
        api_execs = [e for e in (body.get("exec_jobs") or []) if e.get("status") == "running"]
        if api_execs:
            busy_reasons.append(f"agent={aid}:api_exec_jobs={len(api_execs)}")
    if busy_reasons:
        print("BUSY:" + ",".join(busy_reasons))
    else:
        print("IDLE")
except Exception as exc:
    print(f"BUSY:probe_exc={exc}")
finally:
    conn.close()
PYEOF
)"
    if [[ "$last_diag" == "IDLE" ]]; then
      settle_streak=$(( settle_streak + 1 ))
      if (( settle_streak >= 3 )); then
        return 0
      fi
      sleep 1
      continue
    fi
    settle_streak=0
    if [[ "$cancelled_leftover" -eq 0 ]] && (( $(e2e_now_ms) >= cancel_at_ms )); then
      cancelled_leftover=1
      local pair_rows="" aid="" sid="" cred_file=""
      pair_rows="$(python3 "$E2E_LIB_PY" sqlite-check --db "${AGENT_CHANNEL_STATE_DIR}/mailbox.sqlite3" \
        --query "SELECT captain_id, id FROM subagents WHERE project_name='${proj}' AND status IN ('queued','running')" 2>/dev/null || true)"
      while IFS=$'\t' read -r aid sid; do
        [[ -n "$aid" && -n "$sid" ]] || continue
        cred_file="$(_t4_find_cred_file "$aid" 2>/dev/null || true)"
        if [[ -n "$cred_file" ]]; then
          _t4_mcp_call "$cred_file" subagent_cancel "{\"subagent_id\":\"$sid\"}" 10 >/dev/null 2>&1 || true
        fi
      done < <(printf '%s' "$pair_rows" | jq -r '.query_result.rows[]? | "\(.[0])\t\(.[1])"' 2>/dev/null || true)
    fi
    sleep 0.5
  done
  echo "Timed out after ${timeout_sec}s waiting for project '${proj}' to become settled idle (${last_diag})" >&2
  return 1
}

_t4_wait_agent_idle() {
  local agent_id="$1"
  local timeout_sec="${2:-300}"
  local start_ms cancel_at_ms deadline
  start_ms="$(e2e_now_ms)"
  cancel_at_ms=$(( start_ms + (timeout_sec * 750) ))
  deadline=$(( start_ms + timeout_sec * 1000 ))
  local cancelled_leftover=0
  local busy=""
  while (( $(e2e_now_ms) < deadline )); do
    busy="$(python3 "$E2E_LIB_PY" sqlite-check \
      --db "${AGENT_CHANNEL_STATE_DIR}/mailbox.sqlite3" \
      --query "SELECT (CASE WHEN lifecycle_status IN ('running','starting') THEN 1 ELSE 0 END) + (SELECT count(*) FROM subagents WHERE captain_id='${agent_id}' AND status IN ('queued','running')) + (SELECT count(*) FROM exec_jobs WHERE owner_agent_id='${agent_id}' AND status='running') FROM agents WHERE id='${agent_id}'" 2>/dev/null \
      | jq -r '.query_result.rows[0][0] // 1' 2>/dev/null || echo 1)"
    if [[ "$busy" == "0" ]]; then
      return 0
    fi
    if [[ "$cancelled_leftover" -eq 0 ]] && (( $(e2e_now_ms) >= cancel_at_ms )); then
      cancelled_leftover=1
      local cred_file="" sids_json="" sid=""
      cred_file="$(_t4_find_cred_file "$agent_id" 2>/dev/null || true)"
      if [[ -n "$cred_file" ]]; then
        sids_json="$(python3 "$E2E_LIB_PY" sqlite-check --db "${AGENT_CHANNEL_STATE_DIR}/mailbox.sqlite3" \
          --query "SELECT id FROM subagents WHERE captain_id='${agent_id}' AND status IN ('queued','running')" 2>/dev/null || true)"
        for sid in $(printf '%s' "$sids_json" | jq -r '.query_result.rows[][0] // empty' 2>/dev/null || true); do
          _t4_mcp_call "$cred_file" subagent_cancel "{\"subagent_id\":\"$sid\"}" 10 >/dev/null 2>&1 || true
        done
      fi
    fi
    sleep 0.25
  done
  echo "Timed out after ${timeout_sec}s waiting for agent '${agent_id}' to become idle (busy=${busy})" >&2
  return 1
}

_t4_require_live_harness_stack() {
  local exec_tools_json
  if ! exec_tools_json="$(_t4_exec_mcp_list 10 2>/dev/null)"; then
    if [[ "${E2E_STRICT:-0}" == "1" ]]; then
      echo "agent-channel exec-mcp unavailable under --strict" >&2
      return 1
    fi
    _t4_skip "agent-channel exec-mcp not yet implemented/available"
  fi
  python3 - "$exec_tools_json" <<'PYEOF'
import json, sys
data = json.loads(sys.argv[1])
names = sorted(t["name"] for t in data.get("tools", []))
expected = ["bash_kill", "bash_output", "bash_start", "bash_status"]
assert names == expected, f"exec-mcp tools mismatch: {names} != {expected}"
PYEOF
  local harness
  for harness in "$@"; do
    if ! _t4_has_live_llm_auth "$harness"; then
      if [[ "${E2E_STRICT:-0}" != "1" ]]; then
        _t4_skip "live LLM auth/provider not configured for harness '$harness' (set API key or E2E_LIVE_LLM=1)"
      fi
    fi
  done
}

_t4_extract_mcp_payload() {
  python3 -c '
import json, sys
raw = sys.stdin.read().strip()
obj = json.loads(raw)
res = obj.get("result", obj)
if isinstance(res, dict) and isinstance(res.get("content"), list):
    texts = [c.get("text", "") for c in res["content"] if isinstance(c, dict) and c.get("type") == "text"]
    joined = "\n".join(t for t in texts if t)
    try:
        print(json.dumps(json.loads(joined)))
        sys.exit(0)
    except Exception:
        pass
if isinstance(res, dict) and "structuredContent" in res:
    print(json.dumps(res["structuredContent"]))
    sys.exit(0)
print(json.dumps(res))
'
}

_t4_verify_subagent_isolation() {
  local agent_id="$1"
  local cred_file status_json pids_out sub_pid cap_pid probe_raw probe_json probe_id=""

  _t4_extract_host_pids() {
    python3 - "$1" <<'PYEOF'
import json, sys
body = json.loads(sys.argv[1]).get("body") or {}

def pick_pid(obj, flat_keys, nested_keys):
    if not isinstance(obj, dict):
        return ""
    for key in flat_keys:
        val = obj.get(key)
        if isinstance(val, int) and val > 1:
            return str(val)
    for nk in nested_keys:
        node = obj.get(nk)
        if isinstance(node, dict) and isinstance(node.get("pid"), int) and node["pid"] > 1:
            return str(node["pid"])
    hosts = obj.get("hosts")
    if isinstance(hosts, dict):
        for nk in nested_keys:
            node = hosts.get(nk)
            if isinstance(node, dict) and isinstance(node.get("pid"), int) and node["pid"] > 1:
                return str(node["pid"])
    return ""

sub = pick_pid(body, ("subagent_host_pid", "subagent_pid"), ("subagent", "subagent_host"))
cap = pick_pid(body, ("captain_host_pid", "captain_pid", "host_pid", "pid"), ("captain", "captain_host"))
print(f"{sub}\t{cap}")
PYEOF
  }

  status_json="$(python3 "$E2E_LIB_PY" uds-http --socket "$AGENT_CHANNEL_STATE_DIR/admin.sock" --expect-status 200 "/api/v1/orchestrator/agents/${agent_id}/status")"
  pids_out="$(_t4_extract_host_pids "$status_json")"
  IFS=$'\t' read -r sub_pid cap_pid <<< "$pids_out"

  if [[ -z "$sub_pid" ]]; then
    cred_file="$(_t4_find_cred_file "$agent_id")"
    probe_raw="$(_t4_mcp_call "$cred_file" subagent_spawn '{"role":"reader","prompt":"Read README.md and summarize in one sentence."}' 20 || true)"
    probe_json="$(printf '%s' "$probe_raw" | _t4_extract_mcp_payload 2>/dev/null || true)"
    probe_id="$(python3 -c 'import json,sys
try:
    d=json.loads(sys.argv[1])
    print(d.get("subagent_id") or d.get("id") or "")
except Exception:
    pass' "$probe_json")"
    local poll_deadline=$(( $(e2e_now_ms) + 8000 ))
    while (( $(e2e_now_ms) < poll_deadline )); do
      status_json="$(python3 "$E2E_LIB_PY" uds-http --socket "$AGENT_CHANNEL_STATE_DIR/admin.sock" --expect-status 200 "/api/v1/orchestrator/agents/${agent_id}/status")"
      pids_out="$(_t4_extract_host_pids "$status_json")"
      IFS=$'\t' read -r sub_pid cap_pid <<< "$pids_out"
      if [[ -n "$sub_pid" ]]; then
        break
      fi
      sleep 0.2
    done
  fi

  [[ -n "$sub_pid" ]] || { echo "Expected non-empty subagent host PID for agent_id=$agent_id (status=$status_json)" >&2; return 1; }
  kill -0 "$sub_pid" 2>/dev/null || { echo "Subagent host PID $sub_pid for agent_id=$agent_id is not alive" >&2; return 1; }
  if [[ -n "$cap_pid" && "$cap_pid" == "$sub_pid" ]]; then
    echo "Isolation violation: subagent host PID ($sub_pid) equals captain host PID ($cap_pid)" >&2
    return 1
  fi

  if [[ -d /proc ]]; then
    [[ -r "/proc/${sub_pid}/environ" ]] || { echo "Expected readable /proc/${sub_pid}/environ on Linux for subagent host" >&2; return 1; }
    python3 - "/proc/${sub_pid}/environ" <<'PYEOF'
import pathlib, sys
raw = pathlib.Path(sys.argv[1]).read_bytes().split(b"\x00")
env_keys = {item.split(b"=", 1)[0].decode("utf-8", "replace") for item in raw if b"=" in item}
forbidden = {"AGENT_CHANNEL_ID", "AGENT_CHANNEL_TOKEN", "AGENT_CHANNEL_CREDENTIALS_FILE", "AGENT_CHANNEL_STATE_DIR"}
leaked = sorted(env_keys & forbidden)
assert not leaked, f"Subagent host leaked credentials in environ: {leaked}"
PYEOF
  fi

  if [[ -n "$probe_id" ]]; then
    cred_file="${cred_file:-$(_t4_find_cred_file "$agent_id")}"
    _t4_mcp_call "$cred_file" subagent_cancel "{\"subagent_id\":\"${probe_id}\"}" 10 >/dev/null 2>&1 || true
  fi

  local env_text=""
  env_text="$(python3 - "$E2E_LIB_DIR" "$(_t4_agent_channel_bin)" <<'PYEOF'
import json, sys, time
sys.path.insert(0, sys.argv[1])
from e2e_lib import McpClient

bin_path = sys.argv[2]

def extract(res):
    sc = res.get("structuredContent")
    if isinstance(sc, dict):
        return sc
    return json.loads(res.get("content", [{}])[0].get("text", "{}"))

with McpClient(bin_path, subcommand="exec-mcp", strip_channel_env=True, timeout=20.0) as client:
    client.initialize()
    start_sc = extract(client.call_tool("bash_start", {"command": "env", "timeout_sec": 10}))
    job_id = start_sc["job_id"]
    finished = False
    last_st = {}
    for _ in range(80):
        last_st = extract(client.call_tool("bash_status", {"job_id": job_id}))
        if last_st.get("state") in ("exited", "completed", "finished", "timed_out", "killed"):
            finished = True
            break
        time.sleep(0.1)
    assert finished, f"exec-mcp bash_start(env) job {job_id} did not finish within 8s (last={last_st})"
    out_sc = extract(client.call_tool("bash_output", {"job_id": job_id, "offset": 0, "limit": 65536}))
    print(out_sc.get("output") or out_sc.get("stdout") or out_sc.get("data") or json.dumps(out_sc))
PYEOF
  )"
  for k in AGENT_CHANNEL_ID AGENT_CHANNEL_TOKEN AGENT_CHANNEL_CREDENTIALS_FILE AGENT_CHANNEL_STATE_DIR; do
    if printf '%s\n' "$env_text" | grep -qE "^${k}="; then
      echo "Subagent exec-mcp leaked $k in bash_start(env)" >&2
      return 1
    fi
  done
}

_t4_wait_for_question_id() {
  local proj="$1"
  local agent_id_check="$2"
  local timeout_sec="${3:-90}"
  local deadline=$(( $(e2e_now_ms) + timeout_sec * 1000 ))

  while (( $(e2e_now_ms) < deadline )); do
    local q_out qid
    q_out="$(python3 "$E2E_LIB_PY" uds-http --socket "$AGENT_CHANNEL_STATE_DIR/admin.sock" "/api/v1/projects/${proj}/questions" 2>/dev/null || true)"
    qid="$(python3 - "$q_out" <<'PYEOF'
import json, sys
try:
    body = json.loads(sys.argv[1]).get("body")
except Exception:
    sys.exit(0)
items = body.get("questions", body) if isinstance(body, dict) else body
if isinstance(items, list):
    for item in items:
        if isinstance(item, dict) and str(item.get("status", "pending")).lower() == "pending":
            qid = item.get("question_id") or item.get("id")
            if qid:
                print(qid)
                sys.exit(0)
PYEOF
)"
    if [[ -n "$qid" ]]; then
      printf '%s\n' "$qid"
      return 0
    fi
    local logs
    logs="$(mpa_agent logs --id "$agent_id_check" 2>&1 || true)"
    if [[ "${E2E_STRICT:-0}" != "1" ]] && printf '%s' "$logs" | grep -qiE 'unauthorized|invalid api key|authentication failed|not logged in|api_key.*missing|401 Unauthorized'; then
      _t4_skip "live harness authentication unavailable for agent ${agent_id_check}"
    fi
    sleep 1
  done
  echo "Timed out after ${timeout_sec}s waiting for ask_human question on project '$proj'" >&2
  return 1
}

_t4_run_single_harness_team() {
  local harness="$1"
  local proj="$2"

  _t4_prepare_env
  _t4_require_live_harness_stack "$harness"
  e2e_render_memory_config "$AGENT_CHANNEL_STATE_DIR/memory-config.json" "$AGENT_MEMORY_DIR"

  local zzz="${E2E_REPOS_DIR}/zzz_${proj}"
  e2e_init_git_repo "$zzz" clean 1

  e2e_start_daemon --bin "$(_t4_agent_channel_bin)" --admin-http "127.0.0.1:0"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock" --timeout 15

  mpa_project new --name "$proj" --location "$zzz"
  mpa_agent spawn --name "leader_${harness}" --id 1
  mpa_agent spawn --name "peer_${harness}" --id 2

  mpa_agent hire --harness "$harness" --id 1 --project "$proj" --leader --role "team-lead"
  mpa_agent hire --harness "$harness" --id 2 --project "$proj" --role "implementer" --sub-model="${E2E_SUB_MODEL:-}"

  local ws1="${MPA_DATA_DIR}/workspaces/${proj}/agents/1"
  local ws2="${MPA_DATA_DIR}/workspaces/${proj}/agents/2"
  for ws_dir in "$ws1" "$ws2"; do
    if [[ -d "$ws_dir" ]]; then
      git -C "$ws_dir" config user.name "MPA E2E Agent"
      git -C "$ws_dir" config user.email "mpa-e2e@example.local"
      git -C "$ws_dir" config commit.gpgsign false
    fi
  done

  _t4_verify_subagent_isolation "2"

  if [[ "$harness" == "pi" ]]; then
    local pi_ext="${E2E_REPO_ROOT}/plugins/pi/extensions/agent-channel.js"
    local cred1 token
    cred1="$(_t4_find_cred_file 1)"
    token="$(cat "$E2E_ADMIN_TOKEN_FILE")"
    local mint_env="${E2E_TMP_ROOT}/sc02_pi_mint.env"
    e2e_mint_session_nonce \
      --bin "$(_t4_agent_channel_bin)" \
      --mpa-project "${E2E_BIN_DIR}/mpa_project" \
      --mpa-agent "${E2E_BIN_DIR}/mpa_agent" \
      --harness pi \
      --project "p_sc02_mint" \
      --agent-id 1 \
      --out-env "$mint_env" >/dev/null
    # shellcheck disable=SC1090
    source "$mint_env"
    node "$E2E_PI_CHECK_MJS" check-manifest --repo "$E2E_REPO_ROOT"
    node "$E2E_PI_CHECK_MJS" check-three-state --ext "$pi_ext" --mode daily
    node "$E2E_PI_CHECK_MJS" check-three-state --ext "$pi_ext" --mode captain \
      --bin "$(_t4_agent_channel_bin)" --state-dir "$MINT_STATE_DIR" --cred "$MINT_CRED_FILE" --nonce "$MINT_NONCE"
    node "$E2E_PI_CHECK_MJS" check-three-state --ext "$pi_ext" --mode subagent --role reader
    node "$E2E_PI_CHECK_MJS" check-three-state --ext "$pi_ext" --mode subagent --role worker
    node "$E2E_PI_CHECK_MJS" check-http-ws \
      --base-url "$E2E_ADMIN_HTTP_URL" \
      --token "$token" \
      --ws-path "/api/v1/projects/${proj}/events" \
      --trigger-url "${E2E_ADMIN_HTTP_URL}/api/v1/projects/${proj}/messages" \
      --trigger-body '{"payload":{"message":"pi-ws-live-check"}}' \
      --expect-event "pi-ws-live-check" \
      --timeout-ms 5000
    if [[ -n "${MINT_DAEMON_PID:-}" ]]; then
      kill -TERM -- -"$MINT_DAEMON_PID" 2>/dev/null || kill -TERM "$MINT_DAEMON_PID" 2>/dev/null || true
      local _mw=0
      while (( _mw < 25 )) && kill -0 "$MINT_DAEMON_PID" 2>/dev/null; do
        sleep 0.1
        _mw=$(( _mw + 1 ))
      done
      kill -KILL -- -"$MINT_DAEMON_PID" 2>/dev/null || kill -KILL "$MINT_DAEMON_PID" 2>/dev/null || true
    fi
    if [[ -n "${MINT_STATE_DIR:-}" ]]; then
      AGENT_CHANNEL_STATE_DIR="$MINT_STATE_DIR" _t4_stop_state_daemons
    fi
  fi

  local task_prompt
  task_prompt="Leader 1, save a PLAN and dispatch one atomic task at a time to member 2. The required outcomes are numeric subtraction in src/lib.js, coverage of subtract(9,4) returning 5 in test.sh, passing ./test.sh and a published mpa/agent-2 branch. Review evidence for each task before accepting it. Request merge approval for mpa/agent-2 via mpa_git_request_merge."

  mpa_project send --name "$proj" "$task_prompt"

  local qid
  qid="$(_t4_wait_for_question_id "$proj" 1 600)"

  # ZZZ must still be untouched before human grants and runs apply
  if grep -q "subtract" "$zzz/src/lib.js"; then
    echo "Isolation violation: $zzz/src/lib.js modified before human grant/apply" >&2
    return 1
  fi

  mpa_project answer --name "$proj" --qid "$qid" --grant-git-once "Approved for merge to ZZZ"
  e2e_assert_unbound_apply_rejected "$zzz" "$proj" mpa/agent-2
  local approved review="$E2E_REPOS_DIR/review"
  approved="$(git -C "$MPA_DATA_DIR/workspaces/$proj/hub.git" rev-parse refs/heads/mpa/agent-2)"
  e2e_assert_exact_delivery "$zzz" "$proj" mpa/agent-2 "$approved"
  git clone --no-local -q --single-branch -b "delivery/$proj" "$zzz" "$review"
  e2e_assert_contains "$(cat "$review/src/lib.js")" "subtract" "team result in isolated checkout"
  (cd "$review" && ./test.sh)

  # Ensure zero AGENTS.md files leaked into ZZZ or managed workspaces (critical for agy)
  local leaked_agents_md
  leaked_agents_md="$(find "$zzz" "${MPA_DATA_DIR}/workspaces/${proj}" -name "AGENTS.md" 2>/dev/null || true)"
  e2e_assert_eq "$leaked_agents_md" "" "zero AGENTS.md files leaked into ZZZ or project workspaces"

  _t4_wait_project_idle "$proj" 300
  mpa_agent fire --id 1 --force
  mpa_agent fire --id 2 --force
  _t4_stop_state_daemons
  python3 "$E2E_LIB_PY" orphan-check --pattern "$E2E_TMP_ROOT" --expect-none
}

t4_sc_01() {
  e2e_skip_if_missing AGENT_CHANNEL
  e2e_skip_if_missing MPA_PROJECT
  e2e_skip_if_missing MPA_AGENT
  e2e_skip_if_missing AGENT_MEMORY_TUI
  e2e_skip_if_missing PYTHON3
  e2e_skip_if_missing JQ
  e2e_skip_if_missing GIT

  _t4_prepare_env
  export MPA_HOST_MODE=off
  e2e_render_memory_config "$AGENT_CHANNEL_STATE_DIR/memory-config.json" "$AGENT_MEMORY_DIR"

  local zzz="${E2E_REPOS_DIR}/zzz_sc01"
  local zzz_b="${E2E_REPOS_DIR}/zzz_sc01_b"
  e2e_init_git_repo "$zzz" clean 1
  e2e_init_git_repo "$zzz_b" clean 0

  # 1. Auto-launch daemon via first CLI command (mpa_project new)
  [[ ! -S "$AGENT_CHANNEL_STATE_DIR/admin.sock" ]] || { echo "admin.sock should not exist before auto-launch" >&2; return 1; }
  mpa_project new --name sc01 --location "$zzz"
  _t4_track_state_daemons

  e2e_assert_file_mode "$AGENT_CHANNEL_STATE_DIR" 700
  [[ -S "$AGENT_CHANNEL_STATE_DIR/admin.sock" ]] || { echo "auto-daemon admin.sock missing" >&2; return 1; }
  [[ -S "$AGENT_CHANNEL_STATE_DIR/channel.sock" ]] || { echo "auto-daemon channel.sock missing" >&2; return 1; }

  python3 "$E2E_LIB_PY" sqlite-check \
    --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --expect-wal \
    --expect-tables "agents,projects,project_members,git_grants,human_questions,subagents,exec_jobs,submissions,messages,meetings,attendees"

  local hub_git="${MPA_DATA_DIR}/workspaces/sc01/hub.git"
  e2e_assert_eq "$(git -C "$hub_git" rev-parse --is-bare-repository)" "true" "hub.git must be bare"

  # 2. Reserved human ID "0" rejection
  _t4_assert_nonzero mpa_agent spawn --name human --id 0
  _t4_assert_nonzero mpa_agent spawn --name padded --id 01

  # 3. Spawn AI employees 1, 2, 3 and inspect 0600 credentials & /api/v1/agents
  mpa_agent spawn --name alice --id 1
  mpa_agent spawn --name bob --id 2
  mpa_agent spawn --name carol --id 3

  local cred1 cred2 cred3
  cred1="$(_t4_find_cred_file 1)"
  cred2="$(_t4_find_cred_file 2)"
  cred3="$(_t4_find_cred_file 3)"

  local agents_resp
  agents_resp="$(python3 "$E2E_LIB_PY" uds-http --socket "$AGENT_CHANNEL_STATE_DIR/admin.sock" --expect-status 200 /api/v1/agents)"
  python3 - "$agents_resp" <<'PYEOF'
import json, sys
body = json.loads(sys.argv[1]).get("body")
agents = body.get("agents", body) if isinstance(body, dict) else body
ids = {str(a.get("agent_id") or a.get("id") or a) if isinstance(a, dict) else str(a) for a in agents}
assert {"1", "2", "3"}.issubset(ids), f"missing spawned agents in {ids}"
assert "0" not in ids, f"reserved human ID 0 must not appear in MemOS agents: {ids}"
PYEOF
  [[ ! -e "$AGENT_MEMORY_DIR/agents/0" ]] || { echo "MemOS agents/0 must never exist" >&2; return 1; }

  # 4. Hire Leader 1 and Peer 2 into sc01 (single-leader enforcement + local clones)
  local hire_harness="dsh"
  if _t4_pick_any_harness >/dev/null 2>&1; then
    hire_harness="$(_t4_pick_any_harness)"
  fi
  mpa_agent hire --harness "$hire_harness" --id 1 --project sc01 --leader --role "lead"
  _t4_assert_nonzero mpa_agent hire --harness "$hire_harness" --id 2 --project sc01 --leader
  mpa_agent hire --harness "$hire_harness" --id 2 --project sc01 --role "peer"

  local ws1="${MPA_DATA_DIR}/workspaces/sc01/agents/1"
  local ws2="${MPA_DATA_DIR}/workspaces/sc01/agents/2"
  e2e_assert_eq "$(git -C "$ws1" branch --show-current)" "mpa/agent-1" "agent 1 branch"
  e2e_assert_eq "$(git -C "$ws2" branch --show-current)" "mpa/agent-2" "agent 2 branch"

  # 5. MCP channel, project_info, project_peers, meeting, MemOS & KB
  _t4_require_mcp_tools "$cred2" \
    "Captain extended MCP tools (project_info/project_peers/ask_human/question_status) not yet exposed in agent-channel mcp" \
    project_info project_peers ask_human question_status
  local info_out peers_out
  info_out="$(_t4_mcp_call "$cred2" project_info '{}' | _t4_extract_mcp_payload)"
  e2e_assert_contains "$info_out" "sc01" "project_info contains project name"
  peers_out="$(_t4_mcp_call "$cred2" project_peers '{}' | _t4_extract_mcp_payload)"
  python3 - "$peers_out" <<'PYEOF'
import json, sys
d = json.loads(sys.argv[1])
peers = d.get("peers") or d.get("members") or []
ids = {str(p.get("agent_id") or p.get("id") or p) if isinstance(p, dict) else str(p) for p in peers}
assert "1" in ids and "2" in ids, f"expected peers 1 & 2, got {ids}"
assert "0" not in ids, f"ID 0 must not be in project_peers: {ids}"
PYEOF

  # Broadcast "*" reaches peer 2 only, non-leader 2 cannot send to "0" or ask_human
  _t4_mcp_call "$cred1" send '{"to":"*","request_id":"sc01-bcast-1","payload":{"text":"hello-peers"}}' >/dev/null
  local recv2
  recv2="$(_t4_mcp_call "$cred2" receive '{"wait_ms":2000}' | _t4_extract_mcp_payload)"
  e2e_assert_contains "$recv2" "hello-peers" "broadcast * delivered to peer 2"
  local msg2_id
  msg2_id="$(python3 -c 'import json,sys; d=json.loads(sys.argv[1]); print(d["messages"][0]["id"])' "$recv2")"
  _t4_mcp_call "$cred2" ack "{\"ids\":[${msg2_id}]}" >/dev/null

  _t4_assert_mcp_rejected "$cred2" send '{"to":"0","request_id":"sc01-bad-0","payload":{"text":"bypass"}}'
  _t4_assert_mcp_rejected "$cred2" ask_human '{"prompt":"Non-leader escalation must fail"}'

  # Meeting excluding ID 0
  _t4_mcp_call "$cred1" meeting_create '{"meeting_id":"sc01-m1"}' >/dev/null
  local m_stat
  m_stat="$(_t4_mcp_call "$cred1" meeting_status '{"meeting_id":"sc01-m1"}' | _t4_extract_mcp_payload)"
  python3 - "$m_stat" <<'PYEOF'
import json, sys
d = json.loads(sys.argv[1])
parts = [
    str(x.get("agent_id") or x.get("agent") or x.get("id")) if isinstance(x, dict) else str(x)
    for x in d.get("participants", [])
]
assert "0" not in parts, f"ID 0 must be excluded from default meeting: {parts}"
assert "1" in parts and "2" in parts, f"Expected active project members in meeting: {parts}"
PYEOF
  _t4_mcp_call "$cred1" meeting_ready '{"meeting_id":"sc01-m1"}' >/dev/null
  _t4_mcp_call "$cred2" meeting_ready '{"meeting_id":"sc01-m1"}' >/dev/null
  _t4_mcp_call "$cred1" meeting_summary '{"meeting_id":"sc01-m1","payload":{"summary":"Leader summary"}}' >/dev/null
  _t4_mcp_call "$cred2" meeting_summary '{"meeting_id":"sc01-m1","payload":{"summary":"Peer summary"}}' >/dev/null

  # Seed MemOS & Shared KB
  _t4_mcp_call "$cred1" memory_add '{"tier":"l1","title":"sc01-l1","content":"sc01_unique_mem_token_alpha","tags":["sc01"]}' >/dev/null
  _t4_mcp_call "$cred1" memory_add '{"tier":"l2","title":"sc01-l2","content":"sc01_unique_l2_fact","tags":["sc01"]}' >/dev/null
  _t4_mcp_call "$cred1" kb_upsert '{"doc_id":"sc01-kb-doc","title":"SC01 KB","content":"sc01_shared_kb_content","tags":["sc01"]}' >/dev/null

  # 6. ask_human -> watch SSE -> questions -> answer --grant-git-once -> question_status
  local sse_log="$E2E_LOGS_DIR/sc01_sse.log"
  e2e_spawn_bg python3 "$E2E_LIB_PY" sse-watch \
    --socket "$AGENT_CHANNEL_STATE_DIR/admin.sock" \
    --path "/api/v1/projects/sc01/events" \
    --contains "question_answered" \
    --count 1 \
    --timeout 15 >"$sse_log" 2>&1
  local sse_pid=$E2E_LAST_PID

  local ask_out qid
  ask_out="$(_t4_mcp_call "$cred1" ask_human '{"prompt":"Approve merging sc01 feature?","options":["approve","reject"]}' | _t4_extract_mcp_payload)"
  qid="$(python3 -c 'import json,sys; d=json.loads(sys.argv[1]); print(d.get("question_id") or d.get("id"))' "$ask_out")"
  [[ -n "$qid" ]] || { echo "ask_human returned empty question_id" >&2; return 1; }

  e2e_assert_contains "$(mpa_project questions --name sc01)" "$qid" "mpa_project questions lists pending qid"
  local qstat_pending
  qstat_pending="$(_t4_mcp_call "$cred1" question_status "{\"question_id\":\"${qid}\"}" | _t4_extract_mcp_payload)"
  e2e_assert_contains "$qstat_pending" "pending" "question_status initially pending"

  mpa_project answer --name sc01 --qid "$qid" --grant-git-once "Approved merge for sc01"
  local qstat_ans
  qstat_ans="$(_t4_mcp_call "$cred1" question_status "{\"question_id\":\"${qid}\"}" | _t4_extract_mcp_payload)"
  e2e_assert_contains "$qstat_ans" "answered" "question_status flips to answered"

  wait "$sse_pid"
  e2e_assert_contains "$(cat "$sse_log")" "question_answered" "SSE stream received question_answered event"

  # 7. Refuse the ambiguous grant and verify a separate, exact delivery.
  git -C "$ws1" config user.name "Agent 1"
  git -C "$ws1" config user.email "agent1@example.local"
  git -C "$ws1" config commit.gpgsign false
  printf 'sc01-feature-content\n' > "$ws1/feature.txt"
  git -C "$ws1" add feature.txt
  git -C "$ws1" commit -q -m "feat: add feature.txt"
  git -C "$ws1" push -q origin mpa/agent-1

  [[ ! -e "$zzz/feature.txt" ]] || { echo "ZZZ mutated before apply" >&2; return 1; }
  e2e_assert_unbound_apply_rejected "$zzz" sc01 mpa/agent-1
  e2e_assert_eq "$(git -C "$MPA_DATA_DIR/workspaces/sc01/hub.git" show refs/heads/mpa/agent-1:feature.txt)" "sc01-feature-content" "hub retained feature.txt"

  local approved
  approved="$(git -C "$ws1" rev-parse HEAD)"
  e2e_assert_exact_delivery "$zzz" sc01 mpa/agent-1 "$approved"
  e2e_assert_eq "$(git -C "$zzz" show refs/heads/delivery/sc01:feature.txt)" "sc01-feature-content" "delivered content"
  [[ ! -e "$zzz/feature.txt" ]] || return 1
  printf 'sc01-second-commit\n' > "$ws1/feature2.txt"
  git -C "$ws1" add feature2.txt
  git -C "$ws1" commit -q -m "feat: second commit without grant"
  git -C "$ws1" push -q origin mpa/agent-1
  _t4_assert_nonzero mpa_project apply --name sc01 --branch mpa/agent-1
  e2e_assert_eq "$(git -C "$zzz" rev-parse refs/heads/delivery/sc01)" "$approved" "no implicit second delivery"

  # 8. fire guards (dirty blocks without --force) + MemOS retention across re-hire
  printf 'dirty\n' > "$ws1/dirty.tmp"
  _t4_assert_nonzero mpa_agent fire --id 1
  rm -f "$ws1/dirty.tmp"
  mpa_agent fire --id 1 --force

  python3 "$E2E_LIB_PY" memos-check --memory-dir "$AGENT_MEMORY_DIR" --agent-id 1 --expect-exists

  mpa_project new --name sc01_b --location "$zzz_b"
  mpa_agent hire --harness "$hire_harness" --id 1 --project sc01_b --leader --role "lead"
  local mem_search_out
  mem_search_out="$(_t4_mcp_call "$cred1" memory_search '{"query":"sc01_unique_mem_token_alpha","scopes":["l1","l2","l3"]}' | _t4_extract_mcp_payload)"
  e2e_assert_contains "$mem_search_out" "sc01_unique_mem_token_alpha" "MemOS retains memories across fire + re-hire"

  # 9. kill guards (in-project block, wrong confirm) + physical MemOS purge + shared KB intact + TUI check
  _t4_assert_nonzero mpa_agent kill --id 1 --confirm-id 1
  mpa_agent fire --id 1 --force
  _t4_assert_nonzero mpa_agent kill --id 1 --confirm-id 999
  mpa_agent kill --id 1 --confirm-id 1

  python3 "$E2E_LIB_PY" memos-check --memory-dir "$AGENT_MEMORY_DIR" --agent-id 1 --expect-deleted
  [[ -f "$AGENT_MEMORY_DIR/shared/kb.sqlite3" ]] || { echo "shared/kb.sqlite3 missing after agent 1 kill" >&2; return 1; }
  e2e_assert_contains "$(_t4_mcp_call "$cred2" kb_list '{}' | _t4_extract_mcp_payload)" "sc01-kb-doc" "shared KB preserved after agent 1 kill"

  agent-memory-tui --state-dir "$AGENT_CHANNEL_STATE_DIR" --memory-dir "$AGENT_MEMORY_DIR" --check

  mpa_agent fire --id 2 --force
  mpa_agent kill --id 2 --confirm-id 2
  mpa_agent kill --id 3 --confirm-id 3
  mpa_project delete --name sc01
  mpa_project delete --name sc01_b
  _t4_stop_state_daemons
  python3 "$E2E_LIB_PY" orphan-check --pattern "$E2E_TMP_ROOT" --expect-none
}

t4_sc_02() {
  e2e_skip_if_missing AGENT_CHANNEL
  e2e_skip_if_missing MPA_PROJECT
  e2e_skip_if_missing MPA_AGENT
  e2e_skip_if_missing NODE
  e2e_skip_if_missing PI
  e2e_skip_if_missing PYTHON3
  e2e_skip_if_missing JQ
  e2e_skip_if_missing GIT
  _t4_run_single_harness_team "pi" "sc02"
}

t4_sc_03() {
  e2e_skip_if_missing AGENT_CHANNEL
  e2e_skip_if_missing MPA_PROJECT
  e2e_skip_if_missing MPA_AGENT
  e2e_skip_if_missing DSH
  e2e_skip_if_missing PYTHON3
  e2e_skip_if_missing JQ
  e2e_skip_if_missing GIT
  _t4_run_single_harness_team "dsh" "sc03"
}

t4_sc_04() {
  e2e_skip_if_missing AGENT_CHANNEL
  e2e_skip_if_missing MPA_PROJECT
  e2e_skip_if_missing MPA_AGENT
  e2e_skip_if_missing AGY
  e2e_skip_if_missing PYTHON3
  e2e_skip_if_missing JQ
  e2e_skip_if_missing GIT
  _t4_run_single_harness_team "agy" "sc04"
}

t4_sc_05() {
  e2e_skip_if_missing AGENT_CHANNEL
  e2e_skip_if_missing MPA_PROJECT
  e2e_skip_if_missing MPA_AGENT
  e2e_skip_if_missing CODEX
  e2e_skip_if_missing PYTHON3
  e2e_skip_if_missing JQ
  e2e_skip_if_missing GIT
  _t4_run_single_harness_team "codex" "sc05"
}

t4_sc_06() {
  e2e_skip_if_missing AGENT_CHANNEL
  e2e_skip_if_missing MPA_PROJECT
  e2e_skip_if_missing MPA_AGENT
  e2e_skip_if_missing DSH
  e2e_skip_if_missing AGY
  e2e_skip_if_missing PYTHON3
  e2e_skip_if_missing JQ
  e2e_skip_if_missing GIT

  local leader_harness=""
  if [[ "${E2E_HAS_PI:-0}" == "1" ]]; then
    leader_harness="pi"
  elif [[ "${E2E_HAS_CODEX:-0}" == "1" ]]; then
    leader_harness="codex"
  else
    _t4_skip "cross-harness team requires PI or CODEX alongside DSH and AGY"
  fi

  _t4_prepare_env
  _t4_require_live_harness_stack "$leader_harness" agy dsh
  e2e_render_memory_config "$AGENT_CHANNEL_STATE_DIR/memory-config.json" "$AGENT_MEMORY_DIR"

  local zzz="${E2E_REPOS_DIR}/zzz_sc06"
  e2e_init_git_repo "$zzz" clean 1

  e2e_start_daemon --bin "$(_t4_agent_channel_bin)" --admin-http "127.0.0.1:0"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock" --timeout 15

  mpa_project new --name sc06 --location "$zzz"
  mpa_agent spawn --name "lead_${leader_harness}" --id 1
  mpa_agent spawn --name "peer_agy" --id 2
  mpa_agent spawn --name "peer_dsh" --id 3

  mpa_agent hire --harness "$leader_harness" --id 1 --project sc06 --leader --role "architect"
  mpa_agent hire --harness agy --id 2 --project sc06 --role "implementer"
  mpa_agent hire --harness dsh --id 3 --project sc06 --role "tester"

  local ws_dir
  for ws_dir in \
    "${MPA_DATA_DIR}/workspaces/sc06/agents/1" \
    "${MPA_DATA_DIR}/workspaces/sc06/agents/2" \
    "${MPA_DATA_DIR}/workspaces/sc06/agents/3"; do
    if [[ -d "$ws_dir" ]]; then
      git -C "$ws_dir" config user.name "MPA E2E Agent"
      git -C "$ws_dir" config user.email "mpa-e2e@example.local"
      git -C "$ws_dir" config commit.gpgsign false
    fi
  done

  local cred2
  cred2="$(_t4_find_cred_file 2)"
  _t4_assert_mcp_rejected "$cred2" send '{"to":"0","request_id":"sc06-peer2-to-0","payload":{"msg":"illegal"}}'

  local sse_log="$E2E_LOGS_DIR/sc06_sse.log"
  e2e_spawn_bg python3 "$E2E_LIB_PY" sse-watch \
    --socket "$AGENT_CHANNEL_STATE_DIR/admin.sock" \
    --path "/api/v1/projects/sc06/events" \
    --contains "meeting" \
    --count 1 \
    --timeout 300 >"$sse_log" 2>&1
  local sse_pid=$E2E_LAST_PID
  sleep 0.2

  mpa_project send --name sc06 \
    "Start a meeting with the three project members. Leader 1 saves an atomic PLAN and dispatches one task per call. Agent 2 implements numeric subtraction and publishes mpa/agent-2. Agent 3 integrates that branch, adds coverage in test.sh, runs ./test.sh and publishes mpa/agent-3. Leader 1 reviews evidence and requests merge approval once for mpa/agent-3 via mpa_git_request_merge."

  # Allow time for the meeting, atomic assignments, implementation and review.
  local qid
  qid="$(_t4_wait_for_question_id sc06 1 900)"
  wait "$sse_pid"
  python3 - "$sse_log" <<'PYEOF'
import json, pathlib, sys
data = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
assert data.get("ok") is True, f"sc06 sse-watch failed: {data}"
events = data.get("events") or []
assert len(events) >= 1, f"expected >= 1 meeting SSE event, got: {data}"
assert any("meeting" in ((ev.get("event") or "") + "\n" + (ev.get("data") or "")).lower() for ev in events), \
    f"expected 'meeting' in SSE events: {events}"
PYEOF

  local q_count
  q_count="$(python3 -c '
import json, subprocess, sys
out = subprocess.check_output(["python3", sys.argv[1], "uds-http", "--socket", sys.argv[2], "/api/v1/projects/sc06/questions"], text=True)
body = json.loads(out).get("body") or {}
items = body.get("questions", body) if isinstance(body, dict) else body
print(len([q for q in (items or []) if str(q.get("status","pending")).lower() == "pending"]))
' "$E2E_LIB_PY" "$AGENT_CHANNEL_STATE_DIR/admin.sock")"
  e2e_assert_eq "$q_count" "1" "only Leader 1 submits synthesized ask_human question"

  mpa_project answer --name sc06 --qid "$qid" --grant-git-once "Approved cross-harness merge"
  e2e_assert_unbound_apply_rejected "$zzz" sc06 mpa/agent-3
  local approved review="$E2E_REPOS_DIR/review"
  approved="$(git -C "$MPA_DATA_DIR/workspaces/sc06/hub.git" rev-parse refs/heads/mpa/agent-3)"
  e2e_assert_exact_delivery "$zzz" sc06 mpa/agent-3 "$approved"
  git clone --no-local -q --single-branch -b "delivery/sc06" "$zzz" "$review"
  e2e_assert_contains "$(cat "$review/src/lib.js")" "subtract" "team result in isolated checkout"
  (cd "$review" && ./test.sh)

  local leaked_agents_md
  leaked_agents_md="$(find "$zzz" "${MPA_DATA_DIR}/workspaces/sc06" -name "AGENTS.md" 2>/dev/null || true)"
  e2e_assert_eq "$leaked_agents_md" "" "zero AGENTS.md files created by AGY/DSH/Leader"

  _t4_wait_project_idle sc06 300
  mpa_agent fire --id 1 --force
  mpa_agent fire --id 2 --force
  mpa_agent fire --id 3 --force
  _t4_stop_state_daemons
  python3 "$E2E_LIB_PY" orphan-check --pattern "$E2E_TMP_ROOT" --expect-none
}

e2e_register_test "T4-SC-01" "4" "F03,F04,F05,F06,F07,F08,F11" "t4_sc_01" "Full non-LLM control plane lifecycle, git grants, fire/kill guards, and MemOS continuity"
e2e_register_test "T4-SC-02" "4" "F02,F10,F11,F12,F13,F15" "t4_sc_02" "Live single-harness Pi multi-agent team task verified in an isolated clone"
e2e_register_test "T4-SC-03" "4" "F02,F10,F11,F12,F13,F15" "t4_sc_03" "Live single-harness DSH multi-agent team task verified in an isolated clone"
e2e_register_test "T4-SC-04" "4" "F02,F10,F11,F12,F13,F16" "t4_sc_04" "Live single-harness AGY multi-agent team task verified in an isolated clone"
e2e_register_test "T4-SC-05" "4" "F02,F10,F11,F12,F13,F16" "t4_sc_05" "Live single-harness Codex multi-agent team task verified in an isolated clone"
e2e_register_test "T4-SC-06" "4" "F04,F05,F13,F15,F16,F17" "t4_sc_06" "Cross-harness multi-agent collaboration with cold-start meeting and Leader escalation"

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  e2e_dispatch_registered
fi
