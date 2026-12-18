#!/usr/bin/env bash
# Tier 4 E2E Scenarios (Part 2): Switch Rescue, Fault Injection, Stress, Installer & Release Gates
# Covers: T4-SC-07 .. T4-SC-12

set -euo pipefail

if ! declare -F e2e_register_test >/dev/null 2>&1; then
  # shellcheck source=../lib/common.sh
  source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib/common.sh"
fi

# Capture host HOME/CARGO_HOME/RUSTUP_HOME before e2e_setup_env overrides HOME.
_T4_ORIG_HOME_R2="${HOME:-}"
_T4_ORIG_CARGO_HOME_R2="${CARGO_HOME:-}"
_T4_ORIG_RUSTUP_HOME_R2="${RUSTUP_HOME:-}"

_t4_real_home_r2() {
  local h=""
  h="$(getent passwd "$(id -un)" 2>/dev/null | cut -d: -f6 || true)"
  if [[ -z "$h" ]]; then
    h="$(python3 -c 'import os, pwd; print(pwd.getpwuid(os.getuid()).pw_dir)' 2>/dev/null || true)"
  fi
  if [[ -z "$h" ]]; then
    h="${_T4_ORIG_HOME_R2:-}"
  fi
  printf '%s\n' "$h"
}

_t4_skip_r2() {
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

_t4_prepare_env_r2() {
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
  real_home="$(_t4_real_home_r2)"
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

_t4_wait_project_idle_r2() {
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
        cred_file="$(_t4_find_cred_file_r2 "$aid" 2>/dev/null || true)"
        if [[ -n "$cred_file" ]]; then
          _t4_mcp_call_r2 "$cred_file" subagent_cancel "{\"subagent_id\":\"$sid\"}" 10 >/dev/null 2>&1 || true
        fi
      done < <(printf '%s' "$pair_rows" | jq -r '.query_result.rows[]? | "\(.[0])\t\(.[1])"' 2>/dev/null || true)
    fi
    sleep 0.5
  done
  echo "Timed out after ${timeout_sec}s waiting for project '${proj}' to become settled idle (${last_diag})" >&2
  return 1
}

_t4_wait_agent_idle_r2() {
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
      cred_file="$(_t4_find_cred_file_r2 "$agent_id" 2>/dev/null || true)"
      if [[ -n "$cred_file" ]]; then
        sids_json="$(python3 "$E2E_LIB_PY" sqlite-check --db "${AGENT_CHANNEL_STATE_DIR}/mailbox.sqlite3" \
          --query "SELECT id FROM subagents WHERE captain_id='${agent_id}' AND status IN ('queued','running')" 2>/dev/null || true)"
        for sid in $(printf '%s' "$sids_json" | jq -r '.query_result.rows[][0] // empty' 2>/dev/null || true); do
          _t4_mcp_call_r2 "$cred_file" subagent_cancel "{\"subagent_id\":\"$sid\"}" 10 >/dev/null 2>&1 || true
        done
      fi
    fi
    sleep 0.25
  done
  echo "Timed out after ${timeout_sec}s waiting for agent '${agent_id}' to become idle (busy=${busy})" >&2
  return 1
}

_t4_agent_channel_bin_r2() {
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

_t4_assert_nonzero_r2() {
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

_t4_assert_mcp_rejected_r2() {
  local cred_file="$1"
  local tool="$2"
  local args_json="${3:-}"
  [[ -n "$args_json" ]] || args_json="{}"
  local timeout_sec="${4:-15}"
  local bin_path raw_out rc=0
  bin_path="$(_t4_agent_channel_bin_r2)"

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

_t4_find_cred_file_r2() {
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

_t4_mcp_call_r2() {
  local cred_file="$1"
  local tool="$2"
  local args_json="${3:-}"
  [[ -n "$args_json" ]] || args_json="{}"
  local timeout_sec="${4:-15}"
  local bin_path
  bin_path="$(_t4_agent_channel_bin_r2)"
  python3 "$E2E_LIB_PY" mcp-call \
    --bin "$bin_path" \
    --subcommand mcp \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred-file "$cred_file" \
    --tool "$tool" \
    --args "$args_json" \
    --timeout "$timeout_sec"
}

_t4_extract_mcp_payload_r2() {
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

_t4_available_harnesses_r2() {
  local -a found=()
  local h var
  for h in dsh agy pi codex; do
    var="E2E_HAS_$(printf '%s' "$h" | tr '[:lower:]' '[:upper:]')"
    if [[ "${!var:-0}" == "1" ]]; then
      found+=("$h")
    fi
  done
  if (( ${#found[@]} > 0 )); then
    printf '%s\n' "${found[@]}"
  fi
}

_t4_track_state_daemons_r2() {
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

_t4_has_live_llm_auth_r2() {
  local harness="$1"
  _t4_prepare_env_r2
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
  real_home="$(_t4_real_home_r2)"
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

_t4_require_live_harness_stack_r2() {
  local bin_path
  bin_path="$(_t4_agent_channel_bin_r2)"
  local exec_tools_json
  if ! exec_tools_json="$(python3 "$E2E_LIB_PY" mcp-list --bin "$bin_path" --subcommand exec-mcp --strip-channel-env --timeout 10 2>/dev/null)"; then
    if [[ "${E2E_STRICT:-0}" == "1" ]]; then
      echo "agent-channel exec-mcp unavailable under --strict" >&2
      return 1
    fi
    _t4_skip_r2 "agent-channel exec-mcp not yet implemented/available"
  fi
  python3 - "$exec_tools_json" <<'PYEOF'
import json, sys
data = json.loads(sys.argv[1])
names = sorted(t["name"] for t in data.get("tools", []))
expected = ["bash_kill", "bash_output", "bash_start", "bash_status"]
assert names == expected, f"exec-mcp tools mismatch: {names} != {expected}"
PYEOF

  local h
  for h in "$@"; do
    if ! _t4_has_live_llm_auth_r2 "$h"; then
      if [[ "${E2E_STRICT:-0}" != "1" ]]; then
        _t4_skip_r2 "live LLM auth/provider not configured for '$h' (set API key or E2E_LIVE_LLM=1)"
      fi
    fi
  done
}

_t4_stop_state_daemons_r2() {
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

for pgid in find_pgids():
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

_t4_get_agent_host_pid() {
  local agent_id="$1"
  local kind="$2" # captain | subagent
  local status_json
  status_json="$(python3 "$E2E_LIB_PY" uds-http --socket "$AGENT_CHANNEL_STATE_DIR/admin.sock" --expect-status 200 "/api/v1/orchestrator/agents/${agent_id}/status")"
  python3 - "$status_json" "$kind" <<'PYEOF'
import json, sys
body = json.loads(sys.argv[1]).get("body") or {}
kind = sys.argv[2]
candidates = (
    ("captain_host_pid", "captain_pid", "host_pid", "pid")
    if kind == "captain"
    else ("subagent_host_pid", "subagent_pid")
)
for k in candidates:
    v = body.get(k)
    if isinstance(v, int) and v > 1:
        print(v)
        sys.exit(0)
nested = body.get(kind)
if isinstance(nested, dict) and isinstance(nested.get("pid"), int) and nested["pid"] > 1:
    print(nested["pid"])
PYEOF
}

_t4_verify_release_manifest_alignment() {
  local repo="${E2E_REPO_ROOT}"
  local cargo_toml="${repo}/Cargo.toml"
  local cargo_lock="${repo}/Cargo.lock"
  local codex_json="${repo}/plugins/codex/.codex-plugin/plugin.json"
  local agy_json="${repo}/plugins/agy/plugin.json"
  local pi_json="${repo}/plugins/pi/package.json"

  local f
  for f in "$cargo_toml" "$cargo_lock" "$codex_json" "$agy_json" "$pi_json" \
    "${repo}/LICENSE" "${repo}/AGENT.md" "${repo}/AGENTS.md" \
    "${repo}/.github/workflows/ci.yml" "${repo}/.github/workflows/release.yml"; do
    [[ -s "$f" ]] || { echo "Missing or empty required release/governance file: $f" >&2; return 1; }
  done

  python3 - "$cargo_toml" "$codex_json" "$agy_json" "$pi_json" <<'PYEOF'
import json, pathlib, re, sys, tomllib

cargo_path, codex_path, agy_path, pi_path = [pathlib.Path(p) for p in sys.argv[1:5]]
cargo_data = tomllib.loads(cargo_path.read_text(encoding="utf-8"))
cargo_ver = cargo_data["package"]["version"]
semver_re = re.compile(r"^\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?$")
assert semver_re.match(cargo_ver), f"Cargo.toml version not valid semver: {cargo_ver!r}"

for label, p in [("codex", codex_path), ("agy", agy_path), ("pi", pi_path)]:
    ver = json.loads(p.read_text(encoding="utf-8")).get("version")
    assert ver == cargo_ver, f"{label} manifest version {ver!r} != Cargo.toml {cargo_ver!r}"
PYEOF

  node "$E2E_PI_CHECK_MJS" check-manifest --repo "$repo"

  e2e_assert_contains "$(cat "${repo}/.github/workflows/ci.yml")" "fmt --all --check" "ci.yml checks rustfmt"
  e2e_assert_contains "$(cat "${repo}/.github/workflows/ci.yml")" "clippy --locked" "ci.yml checks clippy --locked"
  e2e_assert_contains "$(cat "${repo}/.github/workflows/ci.yml")" "test --locked" "ci.yml checks test --locked"
  e2e_assert_contains "$(cat "${repo}/.github/workflows/release.yml")" "plugins/codex/.codex-plugin/plugin.json" "release.yml checks codex manifest"
  e2e_assert_contains "$(cat "${repo}/.github/workflows/release.yml")" "plugins/agy/plugin.json" "release.yml checks agy manifest"
  e2e_assert_contains "$(cat "${repo}/.github/workflows/release.yml")" "plugins/pi/package.json" "release.yml checks pi manifest"

  local pycache_hits
  pycache_hits="$(find "${repo}/tests/e2e" -type d -name "__pycache__" 2>/dev/null || true)"
  e2e_assert_eq "$pycache_hits" "" "zero __pycache__ directories inside tests/e2e/"
  [[ ! -e "${repo}/.agent-channel" ]] || { echo "Runtime state .agent-channel leaked inside repo root" >&2; return 1; }
}

t4_sc_07() {
  e2e_skip_if_missing AGENT_CHANNEL
  e2e_skip_if_missing MPA_PROJECT
  e2e_skip_if_missing MPA_AGENT
  e2e_skip_if_missing PYTHON3
  e2e_skip_if_missing JQ
  e2e_skip_if_missing GIT

  mapfile -t harnesses < <(_t4_available_harnesses_r2)
  if [[ ${#harnesses[@]} -lt 2 || -z "${harnesses[0]:-}" || -z "${harnesses[1]:-}" ]]; then
    _t4_skip_r2 "hot switch scenario requires >= 2 available harnesses (found ${#harnesses[@]})"
  fi
  local -a live_harnesses=()
  local _cand
  for _cand in "${harnesses[@]}"; do
    if _t4_has_live_llm_auth_r2 "$_cand"; then
      live_harnesses+=("$_cand")
    fi
  done
  local h1="${live_harnesses[0]:-${harnesses[0]}}"
  local h2="${live_harnesses[1]:-${harnesses[1]}}"
  if [[ "$h1" == "$h2" ]]; then
    for _cand in "${harnesses[@]}"; do
      if [[ "$_cand" != "$h1" ]]; then
        h2="$_cand"
        break
      fi
    done
  fi

  _t4_prepare_env_r2
  _t4_require_live_harness_stack_r2 "$h1" "$h2"
  e2e_render_memory_config "$AGENT_CHANNEL_STATE_DIR/memory-config.json" "$AGENT_MEMORY_DIR"

  local zzz="${E2E_REPOS_DIR}/zzz_sc07"
  e2e_init_git_repo "$zzz" clean 1

  e2e_start_daemon --bin "$(_t4_agent_channel_bin_r2)" --admin-http "127.0.0.1:0"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock" --timeout 15

  mpa_project new --name sc07 --location "$zzz"
  mpa_agent spawn --name switch_agent --id 1
  mpa_agent spawn --name helper_peer --id 2

  mpa_agent hire --harness "$h1" --id 1 --project sc07 --leader --role "lead"
  mpa_agent hire --harness "$h2" --id 2 --project sc07 --role "peer"

  local cred1 cred2
  cred1="$(_t4_find_cred_file_r2 1)"
  cred2="$(_t4_find_cred_file_r2 2)"

  # Seed MemOS L1/L2/L3 + skill, unacked inbox message (while paused so wakeup cannot race ack), and branch commit before switch
  _t4_mcp_call_r2 "$cred1" memory_add '{"tier":"l1","title":"sc07-l1","content":"sc07_switch_memory_l1","tags":["sc07"]}' >/dev/null
  _t4_mcp_call_r2 "$cred1" memory_add '{"tier":"l2","title":"sc07-l2","content":"sc07_switch_memory_l2","tags":["sc07"]}' >/dev/null
  _t4_mcp_call_r2 "$cred1" memory_add '{"tier":"l3","title":"sc07-l3","content":"sc07_switch_memory_l3","tags":["sc07"]}' >/dev/null
  _t4_mcp_call_r2 "$cred1" skill_crystallize '{"mode":"local"}' >/dev/null

  mpa_project pause --name sc07
  _t4_mcp_call_r2 "$cred2" send '{"to":"1","request_id":"sc07-unacked-inbox","payload":{"note":"sc07_preserve_inbox_msg"}}' >/dev/null

  local ws1="${MPA_DATA_DIR}/workspaces/sc07/agents/1"
  git -C "$ws1" config user.name "Agent 1"
  git -C "$ws1" config user.email "agent1@example.local"
  git -C "$ws1" config commit.gpgsign false
  printf 'pre-switch-commit\n' > "$ws1/switch_marker.txt"
  git -C "$ws1" add switch_marker.txt
  git -C "$ws1" commit -q -m "chore: pre-switch marker"

  # Hot switch Agent 1 from h1 -> h2
  mpa_agent switch --id 1 --harness "$h2"

  local status_after
  status_after="$(mpa_agent status --id 1)"
  e2e_assert_contains "$status_after" "$h2" "status reflects new harness $h2 after switch"

  local mem_res inbox_res recv_res skill_res
  mem_res="$(_t4_mcp_call_r2 "$cred1" memory_search '{"query":"sc07_switch_memory_l2","scopes":["l1","l2","l3"]}' | _t4_extract_mcp_payload_r2)"
  e2e_assert_contains "$mem_res" "sc07_switch_memory_l2" "MemOS entries retained across switch"

  skill_res="$(_t4_mcp_call_r2 "$cred1" skill_list '{}' | _t4_extract_mcp_payload_r2)"
  python3 - "$skill_res" <<'PYEOF'
import json, sys
d = json.loads(sys.argv[1])
assert d.get("ok", True) is not False, f"skill_list failed after switch: {d}"
skills = d.get("skills") or d.get("items") or []
assert len(skills) >= 1, f"expected crystallized skill preserved across switch, got: {d}"
PYEOF

  inbox_res="$(_t4_mcp_call_r2 "$cred1" inbox '{}' | _t4_extract_mcp_payload_r2)"
  python3 - "$inbox_res" <<'PYEOF'
import json, sys
d = json.loads(sys.argv[1])
assert int(d.get("pending", 0)) >= 1, f"expected pending >= 1 in inbox after switch, got: {d}"
PYEOF
  recv_res="$(_t4_mcp_call_r2 "$cred1" receive '{"limit":10}' | _t4_extract_mcp_payload_r2)"
  e2e_assert_contains "$recv_res" "sc07_preserve_inbox_msg" "unacked inbox retained across switch"

  [[ -f "$ws1/switch_marker.txt" ]] || { echo "worktree file lost during switch" >&2; return 1; }
  e2e_assert_eq "$(git -C "$ws1" branch --show-current)" "mpa/agent-1" "branch mpa/agent-1 preserved across switch"

  mpa_project resume --name sc07
  mpa_project send --name sc07 "Complete task on switched harness ${h2}: acknowledge inbox, push mpa/agent-1 with switch_marker.txt to origin, and call ask_human for merge approval."

  local deadline=$(( $(e2e_now_ms) + 600000 ))
  local qid=""
  while (( $(e2e_now_ms) < deadline )); do
    local q_out
    q_out="$(python3 "$E2E_LIB_PY" uds-http --socket "$AGENT_CHANNEL_STATE_DIR/admin.sock" "/api/v1/projects/sc07/questions" 2>/dev/null || true)"
    qid="$(python3 - "$q_out" <<'PYEOF'
import json, sys
try:
    body = json.loads(sys.argv[1]).get("body")
except Exception:
    sys.exit(0)
items = body.get("questions", body) if isinstance(body, dict) else body
for item in (items or []):
    if isinstance(item, dict) and str(item.get("status", "pending")).lower() == "pending":
        q = item.get("question_id") or item.get("id")
        if q:
            print(q)
            sys.exit(0)
PYEOF
)"
    [[ -n "$qid" ]] && break
    local logs1
    logs1="$(mpa_agent logs --id 1 2>&1 || true)"
    if [[ "${E2E_STRICT:-0}" != "1" ]] && printf '%s' "$logs1" | grep -qiE 'unauthorized|invalid api key|authentication failed|not logged in|api_key.*missing|401 Unauthorized'; then
      _t4_skip_r2 "live harness authentication unavailable for agent 1 after switch"
    fi
    local st1
    st1="$(python3 "$E2E_LIB_PY" uds-http --socket "$AGENT_CHANNEL_STATE_DIR/admin.sock" /api/v1/orchestrator/agents/1/status 2>/dev/null || true)"
    if python3 - "$st1" <<'PYEOF'
import json, sys
try:
    b = json.loads(sys.argv[1]).get("body") or {}
except Exception:
    sys.exit(1)
agent_obj = b.get("agent") if isinstance(b.get("agent"), dict) else b
st = str(agent_obj.get("lifecycle_status") or agent_obj.get("status") or "").lower()
sys.exit(0 if st in ("degraded", "failed", "stopped") else 1)
PYEOF
    then
      echo "Agent 1 entered terminal/degraded state while waiting for ask_human after hot switch" >&2
      mpa_agent status --id 1 >&2 || true
      mpa_agent logs --id 1 >&2 || true
      return 1
    fi
    sleep 1
  done
  if [[ -z "$qid" ]]; then
    echo "Timed out waiting for ask_human after hot switch" >&2
    mpa_agent status --id 1 >&2 || true
    mpa_agent logs --id 1 >&2 || true
    return 1
  fi

  mpa_project answer --name sc07 --qid "$qid" --grant-git-once "Approved post-switch merge"
  e2e_assert_unbound_apply_rejected "$zzz" sc07 mpa/agent-1
  e2e_assert_eq "$(git -C "$MPA_DATA_DIR/workspaces/sc07/hub.git" show refs/heads/mpa/agent-1:switch_marker.txt)" "pre-switch-commit" "hub retained pre-switch commit"
  e2e_assert_exact_delivery "$zzz" sc07 mpa/agent-1 "$(git -C "$ws1" rev-parse HEAD)"
  e2e_assert_eq "$(git -C "$zzz" show refs/heads/delivery/sc07:switch_marker.txt)" "pre-switch-commit" "delivered after switch"

  _t4_wait_project_idle_r2 sc07 300
  mpa_agent fire --id 1 --force
  mpa_agent fire --id 2 --force
  _t4_stop_state_daemons_r2
  python3 "$E2E_LIB_PY" orphan-check --pattern "$E2E_TMP_ROOT" --expect-none
}

t4_sc_08() {
  e2e_skip_if_missing AGENT_CHANNEL
  e2e_skip_if_missing MPA_PROJECT
  e2e_skip_if_missing MPA_AGENT
  e2e_skip_if_missing PYTHON3
  e2e_skip_if_missing JQ
  e2e_skip_if_missing GIT

  mapfile -t harnesses < <(_t4_available_harnesses_r2)
  if [[ ${#harnesses[@]} -lt 1 || -z "${harnesses[0]:-}" ]]; then
    _t4_skip_r2 "no harness binary available for watchdog fault-injection test"
  fi
  local h="${harnesses[0]}" _cand
  for _cand in "${harnesses[@]}"; do
    if _t4_has_live_llm_auth_r2 "$_cand"; then
      h="$_cand"
      break
    fi
  done

  _t4_prepare_env_r2
  _t4_require_live_harness_stack_r2 "$h"
  e2e_render_memory_config "$AGENT_CHANNEL_STATE_DIR/memory-config.json" "$AGENT_MEMORY_DIR"

  local zzz="${E2E_REPOS_DIR}/zzz_sc08"
  e2e_init_git_repo "$zzz" clean 1

  export MPA_WATCHDOG_TIMEOUT_MS="${MPA_WATCHDOG_TIMEOUT_MS:-15000}"
  export MPA_WATCHDOG_STALL_MS="${MPA_WATCHDOG_STALL_MS:-15000}"
  export MPA_WATCHDOG_POLL_MS="${MPA_WATCHDOG_POLL_MS:-250}"
  export MPA_WATCHDOG_BACKOFF_BASE_MS="${MPA_WATCHDOG_BACKOFF_BASE_MS:-300}"

  e2e_start_daemon --bin "$(_t4_agent_channel_bin_r2)" --admin-http "127.0.0.1:0"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock" --timeout 15

  mpa_project new --name sc08 --location "$zzz"
  mpa_agent spawn --name lead1 --id 1
  mpa_agent spawn --name worker2 --id 2
  mpa_agent hire --harness "$h" --id 1 --project sc08 --leader --role "lead"
  mpa_agent hire --harness "$h" --id 2 --project sc08 --role "worker" --sub-model="${E2E_SUB_MODEL:-}"

  local sse_log="$E2E_LOGS_DIR/sc08_sse.log"
  e2e_spawn_bg python3 "$E2E_LIB_PY" sse-watch \
    --socket "$AGENT_CHANNEL_STATE_DIR/admin.sock" \
    --path "/api/v1/projects/sc08/events" \
    --contains "host_resumed" \
    --count 2 \
    --timeout 90 >"$sse_log" 2>&1
  local sse_pid=$E2E_LAST_PID
  sleep 0.2

  local cred1 cred2
  cred1="$(_t4_find_cred_file_r2 1)"
  cred2="$(_t4_find_cred_file_r2 2)"
  _t4_mcp_call_r2 "$cred2" subagent_spawn \
    '{"role":"worker","prompt":"Use bash_start to run: echo sc08_exec_alive && sleep 10 && echo sc08_exec_done"}' 20 >/dev/null

  local sub_pid
  sub_pid="$(_t4_get_agent_host_pid 2 subagent)"
  [[ -n "$sub_pid" ]] || { echo "Expected live subagent host PID for agent 2" >&2; return 1; }

  # Inject SIGKILL into Subagent OS host
  kill -KILL "$sub_pid" 2>/dev/null || true

  # Wait (bounded 30s) for Watchdog to detect death and respawn a new subagent host PID
  local deadline=$(( $(e2e_now_ms) + 30000 ))
  local new_sub_pid=""
  while (( $(e2e_now_ms) < deadline )); do
    new_sub_pid="$(_t4_get_agent_host_pid 2 subagent || true)"
    if [[ -n "$new_sub_pid" && "$new_sub_pid" != "$sub_pid" ]] && kill -0 "$new_sub_pid" 2>/dev/null; then
      break
    fi
    sleep 0.5
  done
  if [[ -z "$new_sub_pid" || "$new_sub_pid" == "$sub_pid" ]]; then
    echo "Watchdog did not respawn subagent host for agent 2 after SIGKILL (old=$sub_pid, new=${new_sub_pid:-none})" >&2
    return 1
  fi

  # Ensure Agent 2 enters an active turn before SIGSTOP so Watchdog Level-1 stall recovery triggers,
  # then inject SIGKILL to verify Level-2 crash respawn (new_cap_pid != cap_pid).
  _t4_wait_agent_idle_r2 2 90
  local cap_pid="" new_cap_pid=""
  cap_pid="$(_t4_get_agent_host_pid 2 captain)"
  [[ -n "$cap_pid" ]] || { echo "Expected live captain host PID for agent 2" >&2; return 1; }

  _t4_mcp_call_r2 "$cred1" send \
    '{"to":"2","request_id":"sc08-wake-turn","payload":{"task":"Spawn a reader subagent to read README.md and summarize in detail."}}' >/dev/null
  local turn_wait_deadline=$(( $(e2e_now_ms) + 8000 ))
  while (( $(e2e_now_ms) < turn_wait_deadline )); do
    local st2=""
    st2="$(python3 "$E2E_LIB_PY" sqlite-check \
      --db "${AGENT_CHANNEL_STATE_DIR}/mailbox.sqlite3" \
      --query "SELECT lifecycle_status FROM agents WHERE id='2'" 2>/dev/null \
      | jq -r '.query_result.rows[0][0] // ""' 2>/dev/null || true)"
    if [[ "$st2" == "running" ]]; then
      break
    fi
    sleep 0.15
  done

  kill -STOP "$cap_pid" 2>/dev/null || true
  local stall_obs_deadline=$(( $(e2e_now_ms) + 25000 ))
  local stall_seen=0
  while (( $(e2e_now_ms) < stall_obs_deadline )); do
    local cur_logs2=""
    cur_logs2="$(mpa_agent logs --id 2 2>&1 || true)"
    if printf '%s' "$cur_logs2" | grep -qiE 'stalled|watchdog resume attempt'; then
      stall_seen=1
      break
    fi
    sleep 0.5
  done
  kill -CONT "$cap_pid" 2>/dev/null || true
  kill -KILL "$cap_pid" 2>/dev/null || true

  local respawn_deadline=$(( $(e2e_now_ms) + 30000 ))
  while (( $(e2e_now_ms) < respawn_deadline )); do
    new_cap_pid="$(_t4_get_agent_host_pid 2 captain || true)"
    if [[ -n "$new_cap_pid" && "$new_cap_pid" != "$cap_pid" ]] && kill -0 "$new_cap_pid" 2>/dev/null; then
      break
    fi
    sleep 0.5
  done
  if [[ "$stall_seen" -ne 1 ]]; then
    echo "Watchdog did not detect stall on SIGSTOP active turn for agent 2" >&2
    return 1
  fi
  if [[ -z "$new_cap_pid" || "$new_cap_pid" == "$cap_pid" ]]; then
    echo "Watchdog did not respawn captain host for agent 2 after SIGKILL (old=$cap_pid, new=${new_cap_pid:-none})" >&2
    return 1
  fi

  local logs2
  logs2="$(mpa_agent logs --id 2)"
  python3 - "$logs2" <<'PYEOF'
import sys
txt = sys.argv[1].lower()
assert any(tok in txt for tok in ("resume", "recover", "respawn", "watchdog")), \
    f"Expected watchdog recovery trace in logs: {txt[:400]}"
PYEOF

  wait "$sse_pid"
  python3 - "$sse_log" <<'PYEOF'
import json, pathlib, sys
data = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
assert data.get("ok") is True, f"sc08 sse-watch failed: {data}"
events = data.get("events") or []
assert len(events) >= 2, f"expected >= 2 watchdog SSE events, got: {data}"
blob = "\n".join(((ev.get("event") or "") + "\n" + (ev.get("data") or "")) for ev in events).lower()
assert any(tok in blob for tok in ("watchdog", "resume", "recover", "respawn", "restart", "stall")), \
    f"expected watchdog/recovery event in SSE log: {events}"
PYEOF
  mpa_project abort --name sc08
  _t4_stop_state_daemons_r2
  python3 "$E2E_LIB_PY" orphan-check --pattern "$E2E_TMP_ROOT" --expect-none
}

t4_sc_09() {
  e2e_skip_if_missing AGENT_CHANNEL
  e2e_skip_if_missing MPA_PROJECT
  e2e_skip_if_missing MPA_AGENT
  e2e_skip_if_missing PYTHON3
  e2e_skip_if_missing JQ
  e2e_skip_if_missing GIT

  mapfile -t harnesses < <(_t4_available_harnesses_r2)
  if [[ ${#harnesses[@]} -lt 1 || -z "${harnesses[0]:-}" ]]; then
    _t4_skip_r2 "no harness binary available for leader exhaustion test"
  fi
  local h="${harnesses[0]}" _cand
  for _cand in "${harnesses[@]}"; do
    if _t4_has_live_llm_auth_r2 "$_cand"; then
      h="$_cand"
      break
    fi
  done

  _t4_prepare_env_r2
  _t4_require_live_harness_stack_r2 "$h"
  e2e_render_memory_config "$AGENT_CHANNEL_STATE_DIR/memory-config.json" "$AGENT_MEMORY_DIR"

  local zzz="${E2E_REPOS_DIR}/zzz_sc09"
  e2e_init_git_repo "$zzz" clean 1

  export MPA_WATCHDOG_TIMEOUT_MS="${MPA_WATCHDOG_TIMEOUT_MS:-30000}"
  export MPA_WATCHDOG_STALL_MS="${MPA_WATCHDOG_STALL_MS:-30000}"
  export MPA_WATCHDOG_POLL_MS="${MPA_WATCHDOG_POLL_MS:-250}"
  export MPA_WATCHDOG_BACKOFF_BASE_MS="${MPA_WATCHDOG_BACKOFF_BASE_MS:-200}"
  export MPA_WATCHDOG_MAX_RETRIES="${MPA_WATCHDOG_MAX_RETRIES:-3}"

  e2e_start_daemon --bin "$(_t4_agent_channel_bin_r2)" --admin-http "127.0.0.1:0"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock" --timeout 15

  mpa_project new --name sc09 --location "$zzz"
  mpa_agent spawn --name lead1 --id 1
  mpa_agent spawn --name peer2 --id 2
  mpa_agent hire --harness "$h" --id 1 --project sc09 --leader --role "lead"
  mpa_agent hire --harness "$h" --id 2 --project sc09 --role "peer"

  local cred1 cred2
  cred1="$(_t4_find_cred_file_r2 1)"
  cred2="$(_t4_find_cred_file_r2 2)"
  _t4_mcp_call_r2 "$cred1" memory_add '{"tier":"l1","title":"sc09-leader-mem","content":"sc09_preserve_on_exhaustion","tags":["sc09"]}' >/dev/null

  local ws1="${MPA_DATA_DIR}/workspaces/sc09/agents/1"
  git -C "$ws1" config user.name "Agent 1"
  git -C "$ws1" config user.email "agent1@example.local"
  git -C "$ws1" config commit.gpgsign false
  printf 'preserve-on-exhaustion\n' > "$ws1/leader_work.txt"
  git -C "$ws1" add leader_work.txt
  git -C "$ws1" commit -q -m "chore: leader work before exhaustion"

  local sse_log="$E2E_LOGS_DIR/sc09_sse.log"
  e2e_spawn_bg python3 "$E2E_LIB_PY" sse-watch \
    --url "${E2E_ADMIN_HTTP_URL}/api/v1/projects/sc09/events" \
    --token "$(cat "$E2E_ADMIN_TOKEN_FILE")" \
    --contains "leader_degraded" \
    --count 1 \
    --timeout 150 >"$sse_log" 2>&1
  local sse_pid=$E2E_LAST_PID
  sleep 0.2

  # Repeatedly SIGKILL Leader 1 Captain host until Watchdog retry budget exhausts
  local deadline=$(( $(e2e_now_ms) + 150000 ))
  local exhausted=0
  local kills=0
  local prev_cap_pid=""
  while (( $(e2e_now_ms) < deadline )); do
    local cap_pid
    cap_pid="$(_t4_get_agent_host_pid 1 captain || true)"
    if [[ -n "$cap_pid" && "$cap_pid" != "$prev_cap_pid" ]] && kill -0 "$cap_pid" 2>/dev/null && (( kills < 8 )); then
      kill -KILL "$cap_pid" 2>/dev/null || true
      prev_cap_pid="$cap_pid"
      kills=$((kills + 1))
    fi
    local st1
    st1="$(python3 "$E2E_LIB_PY" uds-http --socket "$AGENT_CHANNEL_STATE_DIR/admin.sock" /api/v1/orchestrator/agents/1/status 2>/dev/null || true)"
    if python3 - "$st1" <<'PYEOF'
import json, sys
try:
    b = json.loads(sys.argv[1]).get("body") or {}
except Exception:
    sys.exit(1)
agent_obj = b.get("agent") if isinstance(b.get("agent"), dict) else b
st = str(agent_obj.get("lifecycle_status") or agent_obj.get("status") or "").lower()
sys.exit(0 if st in ("degraded", "failed") else 1)
PYEOF
    then
      exhausted=1
      break
    fi
    sleep 0.5
  done
  [[ "$exhausted" -eq 1 ]] || { echo "Leader 1 did not reach degraded/failed after retry exhaustion" >&2; return 1; }

  # Leader must NOT be silently auto-swapped; Peer 2 still cannot message "0"
  local proj_st
  proj_st="$(python3 "$E2E_LIB_PY" uds-http --socket "$AGENT_CHANNEL_STATE_DIR/admin.sock" --expect-status 200 /api/v1/projects/sc09)"
  python3 - "$proj_st" <<'PYEOF'
import json, sys
b = json.loads(sys.argv[1]).get("body") or {}
proj_obj = b.get("project") if isinstance(b.get("project"), dict) else b
assert str(proj_obj.get("leader_id")) == "1", f"Leader auto-swapped unexpectedly: {b}"
PYEOF

  _t4_assert_mcp_rejected_r2 "$cred2" ask_human '{"prompt":"Peer 2 bypass after leader exhaustion"}'
  _t4_assert_mcp_rejected_r2 "$cred2" send '{"to":"0","request_id":"sc09-peer-to-0","payload":{"msg":"bypass"}}'

  # Worktree and MemOS must remain intact
  [[ -f "$ws1/leader_work.txt" ]] || { echo "Leader 1 worktree lost on exhaustion" >&2; return 1; }
  python3 "$E2E_LIB_PY" memos-check --memory-dir "$AGENT_MEMORY_DIR" --agent-id 1 --expect-exists

  wait "$sse_pid"
  python3 - "$sse_log" <<'PYEOF'
import json, pathlib, sys
data = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
assert data.get("ok") is True, f"sc09 sse-watch failed: {data}"
events = data.get("events") or []
assert len(events) >= 1, f"expected >= 1 leader_degraded SSE event, got: {data}"
blob = "\n".join(((ev.get("event") or "") + "\n" + (ev.get("data") or "")) for ev in events).lower()
assert "leader_degraded" in blob, f"expected 'leader_degraded' in SSE events: {events}"
assert any(tok in blob for tok in ("critical", "high")), \
    f"expected critical/high severity in leader_degraded SSE event: {events}"
PYEOF
  e2e_assert_contains "$(mpa_project questions --name sc09)" "CRITICAL: Project Leader" "alert question recorded for degraded leader"

  # Human intervenes via set-leader and restart
  mpa_project set-leader --name sc09 --id 2
  local ask2
  ask2="$(_t4_mcp_call_r2 "$cred2" ask_human '{"prompt":"Recovered under new leader 2"}' | _t4_extract_mcp_payload_r2)"
  e2e_assert_contains "$ask2" "question_id" "new leader 2 can escalate via ask_human"
  mpa_agent restart --id 1

  mpa_project abort --name sc09
  _t4_stop_state_daemons_r2
  python3 "$E2E_LIB_PY" orphan-check --pattern "$E2E_TMP_ROOT" --expect-none
}

t4_sc_10() {
  e2e_skip_if_missing AGENT_CHANNEL
  e2e_skip_if_missing MPA_PROJECT
  e2e_skip_if_missing MPA_AGENT
  e2e_skip_if_missing PYTHON3
  e2e_skip_if_missing JQ
  e2e_skip_if_missing GIT

  mapfile -t harnesses < <(_t4_available_harnesses_r2)
  if [[ ${#harnesses[@]} -lt 1 || -z "${harnesses[0]:-}" ]]; then
    _t4_skip_r2 "no harness binary available for max-8 subagent stress test"
  fi
  local h="${harnesses[0]}" _cand
  for _cand in "${harnesses[@]}"; do
    if _t4_has_live_llm_auth_r2 "$_cand"; then
      h="$_cand"
      break
    fi
  done

  _t4_prepare_env_r2
  _t4_require_live_harness_stack_r2 "$h"
  e2e_render_memory_config "$AGENT_CHANNEL_STATE_DIR/memory-config.json" "$AGENT_MEMORY_DIR"

  local zzz="${E2E_REPOS_DIR}/zzz_sc10"
  e2e_init_git_repo "$zzz" clean 1

  e2e_start_daemon --bin "$(_t4_agent_channel_bin_r2)" --admin-http "127.0.0.1:0"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock" --timeout 15

  mpa_project new --name sc10 --location "$zzz"
  mpa_agent spawn --name captain1 --id 1
  mpa_agent hire --harness "$h" --id 1 --project sc10 --role "member" --sub-model="${E2E_SUB_MODEL:-}"

  local cred1 bin_path
  cred1="$(_t4_find_cred_file_r2 1)"
  bin_path="$(_t4_agent_channel_bin_r2)"

  # Spawn 8 concurrent subagents, assert 9th cap, cancel 2, then test abort cleanup
  python3 - "$E2E_LIB_DIR" "$bin_path" "$AGENT_CHANNEL_STATE_DIR" "$cred1" <<'PYEOF'
import json, sys
sys.path.insert(0, sys.argv[1])
from e2e_lib import McpClient, McpRpcError

bin_path, state_dir, cred_file = sys.argv[2:5]

def parse_res(res):
    if isinstance(res, dict) and isinstance(res.get("content"), list):
        txt = "\n".join(c.get("text", "") for c in res["content"] if c.get("type") == "text")
        try:
            return json.loads(txt)
        except Exception:
            pass
    return res

with McpClient(bin_path, subcommand="mcp", state_dir=state_dir, cred_file=cred_file, timeout=60.0) as client:
    client.initialize()
    cancel_key = "subagent_id"
    for tool_def in client.list_tools():
        if tool_def.get("name") == "subagent_cancel":
            props = (tool_def.get("inputSchema") or {}).get("properties") or {}
            if "subagent_id" in props:
                cancel_key = "subagent_id"
            elif "id" in props:
                cancel_key = "id"
            break

    req_ids = []
    for i in range(8):
        rid = client.begin_request(
            "tools/call",
            {
                "name": "subagent_spawn",
                "arguments": {
                    "role": "worker",
                    "prompt": f"Use bash_start with command 'sleep 30 # sc10_marker_{i}'",
                },
            },
        )
        req_ids.append(rid)

    sub_ids = []
    for rid in req_ids:
        msg = client.wait_response(rid, timeout=60.0)
        assert "error" not in msg or msg["error"] is None, f"subagent_spawn failed: {msg}"
        payload = parse_res(msg["result"])
        sid = payload.get("subagent_id") or payload.get("id")
        assert sid, f"missing subagent_id in {payload}"
        sub_ids.append(sid)

    status_res = parse_res(client.call_tool("subagent_status", {}))
    active = status_res.get("subagents") or status_res.get("active") or status_res.get("items") or []
    assert len(active) == 8, f"expected 8 active subagents, got {len(active)}: {status_res}"

    # 9th subagent must be rejected/capped
    capped = False
    try:
        ninth = client.call_tool(
            "subagent_spawn",
            {"role": "worker", "prompt": "Use bash_start with command 'sleep 30 # sc10_marker_9'"},
        )
        payload9 = parse_res(ninth)
        ninth_id = payload9.get("subagent_id") or payload9.get("id")
        ninth_state = str(payload9.get("status") or payload9.get("state") or "").lower()
        if ninth.get("isError") or payload9.get("ok") is False or bool(payload9.get("error")) or ninth_state == "queued":
            capped = True
        else:
            status_after_9 = parse_res(client.call_tool("subagent_status", {}))
            items_9 = status_after_9.get("subagents") or status_after_9.get("active") or status_after_9.get("items") or []
            active_9 = [
                s for s in items_9
                if str(s.get("status") or s.get("state") or "").lower() in ("running", "starting", "queued")
            ]
            active_ids_9 = {s.get("subagent_id") or s.get("id") for s in active_9}
            if len(active_9) == 8 and (not ninth_id or ninth_id not in active_ids_9):
                capped = True
            else:
                raise AssertionError(f"9th subagent was not capped (active={len(active_9)}, payload9={payload9})")
    except McpRpcError:
        capped = True
    assert capped, "9th subagent was not capped at 8"

    # Cancel 2 subagents
    for sid in sub_ids[:2]:
        cancel_res = client.call_tool("subagent_cancel", {cancel_key: sid})
        assert not cancel_res.get("isError"), f"subagent_cancel failed: {cancel_res}"
PYEOF

  # Abort project and confirm all subagents & mpa-exec PGIDs are killed
  mpa_project abort --name sc10
  local rem_sub="" rem_exec="" abort_poll=0
  while (( abort_poll < 25 )); do
    rem_sub="$(python3 "$E2E_LIB_PY" sqlite-check \
      --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
      --query "SELECT COUNT(*) FROM subagents WHERE project_name='sc10' AND status IN ('queued','running')")"
    rem_exec="$(python3 "$E2E_LIB_PY" sqlite-check \
      --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
      --query "SELECT COUNT(*) FROM exec_jobs WHERE project_name='sc10' AND status='running'")"
    if [[ "$(printf '%s' "$rem_sub" | jq -r '.query_result.rows[0][0]')" == "0" && \
          "$(printf '%s' "$rem_exec" | jq -r '.query_result.rows[0][0]')" == "0" ]]; then
      break
    fi
    sleep 0.2
    abort_poll=$(( abort_poll + 1 ))
  done
  python3 "$E2E_LIB_PY" orphan-check --pattern "sc10_marker_" --expect-none
  e2e_assert_eq "$(printf '%s' "$rem_sub" | jq -r '.query_result.rows[0][0]')" "0" "0 active subagents after abort"
  e2e_assert_eq "$(printf '%s' "$rem_exec" | jq -r '.query_result.rows[0][0]')" "0" "0 active exec_jobs after abort"

  # Aborted project must reject further hire or send
  mpa_agent spawn --name extra2 --id 2
  _t4_assert_nonzero_r2 mpa_agent hire --harness "$h" --id 2 --project sc10 --role "peer"
  _t4_assert_nonzero_r2 mpa_project send --name sc10 "should fail on aborted project"

  _t4_stop_state_daemons_r2
  python3 "$E2E_LIB_PY" orphan-check --pattern "$E2E_TMP_ROOT" --expect-none
}

_t4_detect_flag_r2() {
  local help_out="$1"
  shift
  local flag escaped_flag re
  for flag in "$@"; do
    escaped_flag="$(printf '%s' "$flag" | sed 's/[][\\.^$*+?(){}|]/\\&/g')"
    [[ -n "$escaped_flag" ]] || continue
    re="(^|[[:space:],[(|])${escaped_flag}([]),=[:space:]|]|$)"
    if [[ "$help_out" =~ $re ]]; then
      printf '%s\n' "$flag"
      return 0
    fi
  done
  return 1
}

_t4_snapshot_installed_plugins_r2() {
  local root_dir cfg
  for root_dir in "$HOME/.pi" "$PI_CODING_AGENT_DIR" "$HOME/.dsh" "$DSH_HOME"; do
    [[ -d "$root_dir" ]] || continue
    while IFS= read -r -d '' cfg; do
      if [[ "$cfg" == *.json ]]; then
        jq empty "$cfg" >/dev/null
      fi
      printf '=== %s ===\n' "$cfg"
      cat "$cfg"
      printf '\n'
    done < <(find "$root_dir" -type f -print0 | LC_ALL=C sort -z)
  done
}

t4_sc_11() {
  e2e_skip_if_missing INSTALL_SH
  e2e_skip_if_missing cargo
  e2e_skip_if_missing PYTHON3
  e2e_skip_if_missing NODE
  e2e_skip_if_missing JQ
  e2e_skip_if_missing GIT

  local installer="${E2E_REPO_ROOT}/install.sh"
  [[ -x "$installer" ]] || { echo "install.sh exists but is not executable (chmod 0755 required)" >&2; return 1; }

  local real_home rustup_home cargo_home
  real_home="$(_t4_real_home_r2)"
  rustup_home="${RUSTUP_HOME:-${_T4_ORIG_RUSTUP_HOME_R2:-}}"
  if [[ -z "$rustup_home" && -n "$real_home" && -d "$real_home/.rustup" ]]; then
    rustup_home="$real_home/.rustup"
  fi
  cargo_home="${CARGO_HOME:-${_T4_ORIG_CARGO_HOME_R2:-}}"
  if [[ -z "$cargo_home" && -n "$real_home" && -d "$real_home/.cargo" ]]; then
    cargo_home="$real_home/.cargo"
  fi
  [[ -n "$rustup_home" ]] && export RUSTUP_HOME="$rustup_home"
  [[ -n "$cargo_home" ]] && export CARGO_HOME="$cargo_home"
  if [[ -n "$cargo_home" && -d "${cargo_home}/bin" ]]; then
    case ":${PATH}:" in
      *":${cargo_home}/bin:"*) ;;
      *) export PATH="${cargo_home}/bin:${PATH}" ;;
    esac
  fi

  local prefix="${E2E_TMP_ROOT}/prefix"
  local ro_prefix="${E2E_TMP_ROOT}/ro_prefix"
  local mock_bin="${E2E_TMP_ROOT}/mock_bin"
  local clean_sys_bin="${E2E_TMP_ROOT}/clean_sys_bin"
  mkdir -p -m 0700 "$prefix" "$ro_prefix" "$mock_bin" "$clean_sys_bin"

  local tool resolved
  for tool in \
    bash sh dash git node python3 jq curl cargo rustc rustup \
    cc gcc clang ld ar as nm objcopy strip ranlib make cmake pkg-config perl \
    readlink realpath mktemp stat dirname basename tr sed grep egrep fgrep awk gawk env \
    mkdir cp mv rm rmdir chmod chown cat uname id head tail wc sort uniq xargs find which \
    touch ln ls cut paste tee date sleep kill ps printf expr seq diff cmp install \
    tar gzip pwd tput stty sha256sum getopt getent setsid; do
    resolved="$(type -P "$tool" 2>/dev/null || true)"
    if [[ -n "$resolved" && -x "$resolved" ]]; then
      ln -sf "$resolved" "${clean_sys_bin}/${tool}"
    fi
  done

  # Mock installed dsh & pi + broken codex symlink (agy intentionally absent)
  cat > "${mock_bin}/dsh" <<'EOF'
#!/usr/bin/env bash
case "${1:-}" in
  --version|-V) echo "dsh 0.2.2-mock" ;;
  *) echo "dsh mock ok" ;;
esac
EOF
  cat > "${mock_bin}/pi" <<'EOF'
#!/usr/bin/env bash
case "${1:-}" in
  --version|-V) echo "pi 1.7.0-mock" ;;
  *) echo "pi mock ok" ;;
esac
EOF
  chmod 0755 "${mock_bin}/dsh" "${mock_bin}/pi"
  ln -s "/nonexistent/broken-codex-target" "${mock_bin}/codex"

  local clean_path="${mock_bin}:${clean_sys_bin}"
  if PATH="$clean_path" command -v agy >/dev/null 2>&1; then
    echo "Sanitized clean_sys_bin unexpectedly resolved host agy" >&2
    return 1
  fi

  local marker="${E2E_TMP_ROOT}/before_install.marker"
  touch "$marker"

  local help_out prefix_flag non_int_flag no_plug_flag harness_flag
  help_out="$(PATH="$clean_path" "$installer" --help 2>&1 || true)"
  prefix_flag="$(_t4_detect_flag_r2 "$help_out" --prefix || true)"
  non_int_flag="$(_t4_detect_flag_r2 "$help_out" --yes --non-interactive -y || true)"
  no_plug_flag="$(_t4_detect_flag_r2 "$help_out" --no-plugins --skip-plugins || true)"
  harness_flag="$(_t4_detect_flag_r2 "$help_out" --harnesses --plugins --plugin || true)"

  # 1. Unwritable prefix fails cleanly before modifying files (skip check only if euid == 0)
  if [[ "$(id -u)" -ne 0 ]]; then
    chmod 0500 "$ro_prefix"
    local -a ro_cmd=("$installer")
    if [[ -n "$prefix_flag" ]]; then
      ro_cmd+=("$prefix_flag" "$ro_prefix")
    fi
    if [[ -n "$non_int_flag" ]]; then
      ro_cmd+=("$non_int_flag")
    fi
    if [[ -n "$no_plug_flag" ]]; then
      ro_cmd+=("$no_plug_flag")
    fi
    if [[ -n "$prefix_flag" ]]; then
      _t4_assert_nonzero_r2 env PATH="$clean_path" "${ro_cmd[@]}" </dev/null
    else
      _t4_assert_nonzero_r2 bash -c 'printf "%s\nn\n" "$1" | env PATH="$2" "$3"' _ "$ro_prefix" "$clean_path" "$installer"
    fi
    chmod 0700 "$ro_prefix"
    local ro_contents
    ro_contents="$(ls -A "$ro_prefix")"
    e2e_assert_eq "$ro_contents" "" "unwritable prefix left untouched"
  fi

  # 2. Clean isolated install into $prefix and isolated $HOME (twice for idempotency)
  local -a install_cmd=("$installer")
  if [[ -n "$prefix_flag" ]]; then
    install_cmd+=("$prefix_flag" "$prefix")
  fi
  if [[ -n "$non_int_flag" ]]; then
    install_cmd+=("$non_int_flag")
  fi
  if [[ -n "$harness_flag" ]]; then
    install_cmd+=("$harness_flag" "dsh,pi")
  fi

  local snap1 snap2
  if [[ -n "$harness_flag" && -n "$prefix_flag" ]]; then
    PATH="$clean_path" "${install_cmd[@]}" </dev/null
    snap1="$(_t4_snapshot_installed_plugins_r2)"
    PATH="$clean_path" "${install_cmd[@]}" </dev/null
    snap2="$(_t4_snapshot_installed_plugins_r2)"
  elif [[ -n "$prefix_flag" ]]; then
    printf 'dsh,pi\ny\n' | PATH="$clean_path" "${install_cmd[@]}"
    snap1="$(_t4_snapshot_installed_plugins_r2)"
    printf 'dsh,pi\ny\n' | PATH="$clean_path" "${install_cmd[@]}"
    snap2="$(_t4_snapshot_installed_plugins_r2)"
  else
    printf '%s\ndsh,pi\ny\n' "$prefix" | PATH="$clean_path" "${install_cmd[@]}"
    snap1="$(_t4_snapshot_installed_plugins_r2)"
    printf '%s\ndsh,pi\ny\n' "$prefix" | PATH="$clean_path" "${install_cmd[@]}"
    snap2="$(_t4_snapshot_installed_plugins_r2)"
  fi

  local dsh_cfg_files pi_cfg_files
  dsh_cfg_files="$(find "$HOME/.dsh" "$DSH_HOME" -type f 2>/dev/null || true)"
  pi_cfg_files="$(find "$HOME/.pi" "$PI_CODING_AGENT_DIR" -type f 2>/dev/null || true)"
  [[ -n "$dsh_cfg_files" ]] || { echo "Expected DSH plugin config inside isolated HOME/DSH_HOME" >&2; return 1; }
  [[ -n "$pi_cfg_files" ]] || { echo "Expected Pi plugin config inside isolated HOME/PI_CODING_AGENT_DIR" >&2; return 1; }
  e2e_assert_eq "$snap2" "$snap1" "second install.sh run must be idempotent"

  # Broken codex symlink and absent agy must NOT be configured
  [[ -z "$(find "$HOME/.codex" "$CODEX_HOME" -type f 2>/dev/null || true)" ]] || {
    echo "Broken codex symlink unexpectedly configured in isolated CODEX_HOME/.codex" >&2
    return 1
  }
  [[ ! -e "$HOME/.gemini/config/mcp_config.json" ]] || {
    echo "Absent agy unexpectedly configured in isolated HOME/.gemini" >&2
    return 1
  }

  # Real user $HOME must remain completely untouched
  # Narrow .gemini to AGY plugin/config paths and prune live .dsh runtime dirs so
  # concurrent interactive Antigravity / DSH sessions do not false-fail.
  if [[ -n "$real_home" && -d "$real_home" && "$real_home" != "$HOME" ]]; then
    local p touched=""
    for p in \
      "$real_home/.pi" \
      "$real_home/.dsh" \
      "$real_home/.codex" \
      "$real_home/.gemini/config" \
      "$real_home/.gemini/plugins" \
      "$real_home/.gemini/hooks" \
      "$real_home/.gemini/hooks.json" \
      "$real_home/.gemini/settings.json" \
      "$real_home/.gemini/mcp_config.json" \
      "$real_home/.gemini/antigravity-cli/mcp_config.json" \
      "$real_home/.gemini/antigravity-cli/hooks.json" \
      "$real_home/.gemini/antigravity-cli/plugins" \
      "$real_home/.gemini/antigravity-cli/extensions"; do
      if [[ -e "$p" ]]; then
        if [[ "$p" == "$real_home/.dsh" ]]; then
          touched="$(find "$p" \( -path "$p/sessions" -o -path "$p/storages" -o -path "$p/cache" \) -prune -o -newer "$marker" -print -quit 2>/dev/null || true)"
        else
          touched="$(find "$p" -newer "$marker" -print -quit 2>/dev/null || true)"
        fi
        [[ -z "$touched" ]] || { echo "Real home modified during isolated install: $touched" >&2; return 1; }
      fi
    done
  fi

  # Verify all 4 Rust binaries installed and respond to --help
  local b
  for b in agent-channel agent-memory-tui mpa_project mpa_agent; do
    [[ -x "${prefix}/bin/${b}" ]] || { echo "Missing installed binary: ${prefix}/bin/${b}" >&2; return 1; }
    "${prefix}/bin/${b}" --help >/dev/null
  done

  # Verify daily CLI zero-impact without MPA_SESSION_NONCE
  e2e_assert_contains "$(PATH="$clean_path" env -u MPA_SESSION_NONCE dsh --version)" "dsh" "daily dsh unaffected"
  e2e_assert_contains "$(PATH="$clean_path" env -u MPA_SESSION_NONCE pi --version)" "pi" "daily pi unaffected"

  # Boot installed binaries to mint a genuine 0600 credential and strictly verify 3-state Pi isolation
  _t4_prepare_env_r2
  e2e_render_memory_config "$AGENT_CHANNEL_STATE_DIR/memory-config.json" "$AGENT_MEMORY_DIR"
  PATH="${prefix}/bin:${clean_path}" mpa_project list >/dev/null
  _t4_track_state_daemons_r2
  PATH="${prefix}/bin:${clean_path}" mpa_agent spawn --name sc11cap --id 1 >/dev/null
  local cred1
  cred1="$(_t4_find_cred_file_r2 1)"

  local sc11_mint_env="${E2E_TMP_ROOT}/sc11_mint.env"
  e2e_mint_session_nonce \
    --bin "${prefix}/bin/agent-channel" \
    --mpa-project "${prefix}/bin/mpa_project" \
    --mpa-agent "${prefix}/bin/mpa_agent" \
    --harness pi \
    --project "p_sc11_mint" \
    --agent-id 1 \
    --out-env "$sc11_mint_env" >/dev/null
  # shellcheck disable=SC1090
  source "$sc11_mint_env"

  local pi_ext="${E2E_REPO_ROOT}/plugins/pi/extensions/agent-channel.js"
  node "$E2E_PI_CHECK_MJS" check-three-state --ext "$pi_ext" --mode daily --bin "${prefix}/bin/agent-channel"
  node "$E2E_PI_CHECK_MJS" check-three-state --ext "$pi_ext" --mode captain \
    --bin "${prefix}/bin/agent-channel" --state-dir "$MINT_STATE_DIR" --cred "$MINT_CRED_FILE" --nonce "$MINT_NONCE"
  node "$E2E_PI_CHECK_MJS" check-three-state --ext "$pi_ext" --mode subagent --role reader --bin "${prefix}/bin/agent-channel"
  node "$E2E_PI_CHECK_MJS" check-three-state --ext "$pi_ext" --mode subagent --role worker --bin "${prefix}/bin/agent-channel"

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
    AGENT_CHANNEL_STATE_DIR="$MINT_STATE_DIR" _t4_stop_state_daemons_r2
  fi
  _t4_stop_state_daemons_r2
  python3 "$E2E_LIB_PY" orphan-check --pattern "$E2E_TMP_ROOT" --expect-none

  # 3. Optional Docker clean Ubuntu check when daemon is reachable
  if [[ "${E2E_HAS_DOCKER_DAEMON:-0}" == "1" ]]; then
    docker run --rm -v "${E2E_REPO_ROOT}:/src:ro" ubuntu:24.04 bash -c '
      set -euo pipefail
      test -x /src/install.sh
      /src/install.sh --help >/dev/null
    '
  fi
}

_T4_SC12_INNER_TMP=""
_t4_sc12_cleanup() {
  local rc=$?
  if [[ -n "${_T4_SC12_INNER_TMP:-}" && -d "${_T4_SC12_INNER_TMP:-}" ]]; then
    if [[ "${E2E_KEEP_TMP:-0}" == "1" ]]; then
      echo "[KEEP_TMP] Preserving $_T4_SC12_INNER_TMP" >&2
    else
      rm -rf "$_T4_SC12_INNER_TMP" || true
    fi
  fi
  e2e_cleanup
  return "$rc"
}

t4_sc_12() {
  e2e_skip_if_missing BASH
  e2e_skip_if_missing PYTHON3
  e2e_skip_if_missing NODE
  e2e_skip_if_missing JQ
  e2e_skip_if_missing GIT

  if [[ "${E2E_IN_SC12:-0}" == "1" ]]; then
    _t4_verify_release_manifest_alignment
    return 0
  fi

  local before_git_status after_git_status
  before_git_status="$(git -C "$E2E_REPO_ROOT" status --porcelain)"

  # Allocate inner E2E_TMP_BASE directly under /tmp (<= 16 chars) so AF_UNIX socket paths never overflow SUN_LEN.
  if [[ -d /tmp && -w /tmp ]]; then
    _T4_SC12_INNER_TMP="$(mktemp -d "/tmp/sc12.XXXXXX")"
  else
    _T4_SC12_INNER_TMP="$(mktemp -d "${TMPDIR:-/tmp}/sc12.XXXXXX")"
  fi
  chmod 0700 "$_T4_SC12_INNER_TMP"
  trap _t4_sc12_cleanup EXIT INT TERM

  local suite_report="${E2E_TMP_ROOT}/suite_report.json"

  local -a run_args=(
    "--tier" "all"
    "--report-json" "$suite_report"
  )
  if [[ -n "${E2E_BIN_DIR:-}" ]]; then
    run_args+=("--bin-dir" "$E2E_BIN_DIR")
  fi

  local all_tiers_present=0
  if compgen -G "${E2E_REPO_ROOT}/tests/e2e/tier1/*.sh" >/dev/null && \
     compgen -G "${E2E_REPO_ROOT}/tests/e2e/tier2/*.sh" >/dev/null && \
     compgen -G "${E2E_REPO_ROOT}/tests/e2e/tier3/*.sh" >/dev/null; then
    all_tiers_present=1
  fi

  local full_host=0
  if [[ "${E2E_HAS_AGENT_CHANNEL:-0}" == "1" && \
        "${E2E_HAS_MPA_PROJECT:-0}" == "1" && \
        "${E2E_HAS_MPA_AGENT:-0}" == "1" && \
        "${E2E_HAS_AGENT_MEMORY_TUI:-0}" == "1" && \
        "${E2E_HAS_INSTALL_SH:-0}" == "1" && \
        "${E2E_HAS_DSH:-0}" == "1" && \
        "${E2E_HAS_CODEX:-0}" == "1" && \
        "${E2E_HAS_AGY:-0}" == "1" && \
        "${E2E_HAS_PI:-0}" == "1" && \
        "$all_tiers_present" -eq 1 ]]; then
    full_host=1
  fi

  if [[ "${E2E_STRICT:-0}" == "1" || "$full_host" -eq 1 ]]; then
    run_args+=("--strict")
  fi

  local real_home rustup_home cargo_home
  real_home="$(_t4_real_home_r2)"
  rustup_home="${RUSTUP_HOME:-${_T4_ORIG_RUSTUP_HOME_R2:-}}"
  if [[ -z "$rustup_home" && -n "$real_home" && -d "$real_home/.rustup" ]]; then
    rustup_home="$real_home/.rustup"
  fi
  cargo_home="${CARGO_HOME:-${_T4_ORIG_CARGO_HOME_R2:-}}"
  if [[ -z "$cargo_home" && -n "$real_home" && -d "$real_home/.cargo" ]]; then
    cargo_home="$real_home/.cargo"
  fi

  local -a env_args=(
    -u E2E_RESULTS_FILE
    -u E2E_MANIFEST_FILE
    -u E2E_CASE_SKIP_FILE
    -u E2E_FILTER
    -u E2E_DAEMON_PID
    -u E2E_ADMIN_HTTP_URL
    -u E2E_ADMIN_TOKEN_FILE
    -u E2E_RUN_TMP
    -u E2E_TMP_ROOT
    "E2E_IN_SC12=1"
    "E2E_TMP_BASE=${_T4_SC12_INNER_TMP}"
  )
  [[ -n "$real_home" ]] && env_args+=("HOME=${real_home}")
  [[ -n "$rustup_home" ]] && env_args+=("RUSTUP_HOME=${rustup_home}")
  [[ -n "$cargo_home" ]] && env_args+=("CARGO_HOME=${cargo_home}")

  local inner_rc=0
  set +e
  env "${env_args[@]}" "${E2E_REPO_ROOT}/tests/e2e/run.sh" "${run_args[@]}"
  inner_rc=$?
  set -e

  if [[ "${E2E_KEEP_TMP:-0}" != "1" && -n "${_T4_SC12_INNER_TMP:-}" && -d "${_T4_SC12_INNER_TMP:-}" ]]; then
    rm -rf "$_T4_SC12_INNER_TMP" || true
    _T4_SC12_INNER_TMP=""
  fi

  [[ "$inner_rc" -eq 0 ]] || { echo "Inner run.sh --tier all exited with rc=$inner_rc" >&2; return "$inner_rc"; }

  python3 - "$suite_report" "$all_tiers_present" <<'PYEOF'
import json, pathlib, re, sys
rep = json.loads(pathlib.Path(sys.argv[1]).read_text(encoding="utf-8"))
all_tiers = sys.argv[2] == "1"
assert rep.get("schema_version") == 1, f"bad schema_version: {rep.get('schema_version')}"
summary = rep.get("summary") or {}
assert summary.get("failed") == 0, f"inner suite had failures: {summary}"
assert summary.get("registered", 0) >= 12, f"expected >= 12 registered cases, got {summary}"
if all_tiers:
    assert summary.get("registered", 0) >= 219, f"expected >= 219 registered cases, got {summary}"
    assert rep.get("coverage", {}).get("status") == "complete", f"coverage not complete: {rep.get('coverage')}"
id_re = re.compile(r"^T[1-4]-")
for c in rep.get("cases", []):
    assert id_re.match(c.get("id", "")), f"invalid case id in report: {c}"
PYEOF

  _t4_verify_release_manifest_alignment

  after_git_status="$(git -C "$E2E_REPO_ROOT" status --porcelain)"
  e2e_assert_eq "$after_git_status" "$before_git_status" "git status unchanged after full E2E run"
  python3 "$E2E_LIB_PY" orphan-check --pattern "$E2E_TMP_ROOT" --expect-none
}

e2e_register_test "T4-SC-07" "4" "F06,F08,F14,F17" "t4_sc_07" "Hot mpa_agent switch across harnesses preserving ID, MemOS, inbox, and branch"
e2e_register_test "T4-SC-08" "4" "F10,F13,F14" "t4_sc_08" "Fault injection SIGKILL on Subagent host with Watchdog respawn and zero orphan PGIDs"
e2e_register_test "T4-SC-09" "4" "F05,F07,F09,F14,F17" "t4_sc_09" "Leader exhaustion SSE alert, no silent swap, and human intervention recovery"
e2e_register_test "T4-SC-10" "4" "F06,F08,F10,F13" "t4_sc_10" "Max-8 concurrent subagent cap stress test and mpa_project abort PGID cleanup"
e2e_register_test "T4-SC-11" "4" "F02,F15,F16,F18" "t4_sc_11" "One-click install.sh clean-environment build/install, idempotency, and isolation"
e2e_register_test "T4-SC-12" "4" "F01,F19" "t4_sc_12" "Full suite E2E runner and CI/release manifest alignment verification"

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  e2e_dispatch_registered
fi
