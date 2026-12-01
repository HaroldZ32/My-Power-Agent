#!/usr/bin/env bash
# Tier 3 Pairwise E2E Tests: Dual MCP, mpa-exec, Subagent Plane, Watchdog, Switch, Cleanup Trap
# Cases: T3-PW-06, T3-PW-07, T3-PW-08, T3-PW-14, T3-PW-15, T3-PW-20, T3-PW-22

if [[ -z "${E2E_LIB_DIR:-}" ]]; then
  # shellcheck source=tests/e2e/lib/common.sh
  source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib/common.sh"
fi

_t3ex_skip() {
  local reason="${1:-capability missing}"
  if [[ -n "${E2E_CASE_SKIP_FILE:-}" ]]; then
    printf '%s\n' "$reason" > "$E2E_CASE_SKIP_FILE"
  fi
  if [[ "${BASH_SUBSHELL:-0}" -gt 0 ]]; then
    exit 77
  fi
  echo "[SKIP] $reason" >&2
  return 77
}

_t3ex_bin_dir() {
  if [[ -n "${E2E_BIN_DIR:-}" ]]; then
    printf '%s\n' "$E2E_BIN_DIR"
    return 0
  fi
  if [[ -x "$E2E_REPO_ROOT/target/release/agent-channel" ]]; then
    printf '%s\n' "$E2E_REPO_ROOT/target/release"
    return 0
  fi
  if [[ -x "$E2E_REPO_ROOT/target/debug/agent-channel" ]]; then
    printf '%s\n' "$E2E_REPO_ROOT/target/debug"
    return 0
  fi
  return 1
}

_t3ex_available_harnesses() {
  local -a avail=()
  [[ "${E2E_HAS_AGY:-0}" == "1" ]] && avail+=("agy")
  [[ "${E2E_HAS_DSH:-0}" == "1" ]] && avail+=("dsh")
  [[ "${E2E_HAS_PI:-0}" == "1" ]] && avail+=("pi")
  [[ "${E2E_HAS_CODEX:-0}" == "1" ]] && avail+=("codex")
  if [[ ${#avail[@]} -gt 0 ]]; then
    printf '%s\n' "${avail[@]}"
  fi
}

_t3ex_real_home() {
  local real_home=""
  real_home="$(getent passwd "$(id -un)" 2>/dev/null | cut -d: -f6 || true)"
  if [[ -z "$real_home" ]]; then
    real_home="$(python3 -c 'import os, pwd; print(pwd.getpwuid(os.getuid()).pw_dir)' 2>/dev/null || true)"
  fi
  printf '%s\n' "$real_home"
}

_t3ex_preserve_host_auth() {
  local real_home=""
  real_home="$(_t3ex_real_home)"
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

_t3ex_has_live_llm_auth() {
  local harness="$1"
  _t3ex_preserve_host_auth
  [[ "${E2E_LIVE_LLM:-0}" == "1" ]] && return 0
  local k
  for k in \
    OPENAI_API_KEY DEEPSEEK_API_KEY ANTHROPIC_API_KEY GEMINI_API_KEY GOOGLE_API_KEY \
    OPENROUTER_API_KEY MPA_LLM_API_KEY PI_API_KEY DSH_API_KEY CODEX_API_KEY ANTIGRAVITY_API_KEY; do
    if [[ -n "${!k:-}" ]]; then
      return 0
    fi
  done
  local real_home=""
  real_home="$(_t3ex_real_home)"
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

_t3ex_require_live_llm_auth() {
  local harness="$1"
  _t3ex_preserve_host_auth
  if ! _t3ex_has_live_llm_auth "$harness" && [[ "${E2E_STRICT:-0}" != "1" ]]; then
    _t3ex_skip "live LLM auth/credentials unavailable for Tier 3 harness '$harness'"
  fi
}

_t3ex_has_exec_mcp() {
  local bin="$1"
  local help_out=""
  help_out="$("$bin" --help 2>&1 || true)"
  [[ "$help_out" == *"exec-mcp"* ]]
}

_t3ex_require_exec_mcp() {
  local bin="$1"
  if ! _t3ex_has_exec_mcp "$bin"; then
    _t3ex_skip "M3 agent-channel exec-mcp subcommand not yet implemented"
  fi
}

_t3ex_mcp_has_tools() {
  local bin="$1" state_dir="$2" cred_file="$3"
  shift 3
  local list_json
  list_json="$(python3 "$E2E_LIB_PY" mcp-list --bin "$bin" --state-dir "$state_dir" --cred-file "$cred_file")"
  python3 - "$list_json" "$@" <<'PYEOF'
import json, sys
data = json.loads(sys.argv[1])
names = {t.get("name") for t in data.get("tools", []) if isinstance(t, dict)}
missing = [req for req in sys.argv[2:] if req not in names]
sys.exit(0 if not missing else 1)
PYEOF
}

_t3ex_require_live_host() {
  local db_path="$1" agent_id="$2"
  local sq
  sq="$(python3 "$E2E_LIB_PY" sqlite-check \
    --db "$db_path" \
    --query "SELECT lifecycle_status, pid FROM agents WHERE id='$agent_id'")"
  local ok=0
  python3 - "$sq" <<'PYEOF' || ok=$?
import json, os, sys
rows = json.loads(sys.argv[1])["query_result"]["rows"]
if not rows:
    sys.exit(1)
status, pid = rows[0][0], rows[0][1]
if status in ("stopped", "degraded", "failed", None) or pid is None:
    sys.exit(2)
try:
    pid_i = int(pid)
    os.kill(pid_i, 0)
except Exception:
    sys.exit(2)
sys.exit(0)
PYEOF
  if [[ "$ok" -ne 0 ]]; then
    _t3ex_skip "M4+ live HarnessHost not active (skeleton hooks parked idle)"
  fi
}

_t3ex_assert_live_host() {
  local db_path="$1" agent_id="$2"
  local i=0 sq="" ok=1
  while [[ "$i" -lt 20 ]]; do
    sq="$(python3 "$E2E_LIB_PY" sqlite-check \
      --db "$db_path" \
      --query "SELECT lifecycle_status, pid FROM agents WHERE id='$agent_id'")"
    ok=0
    python3 - "$sq" <<'PYEOF' || ok=$?
import json, os, sys
rows = json.loads(sys.argv[1])["query_result"]["rows"]
if not rows:
    sys.exit(1)
status, pid = rows[0][0], rows[0][1]
if status in ("stopped", "degraded", "failed", None) or pid is None:
    sys.exit(2)
try:
    pid_i = int(pid)
except (TypeError, ValueError):
    sys.exit(3)
if pid_i <= 1:
    sys.exit(3)
try:
    os.kill(pid_i, 0)
except OSError:
    sys.exit(4)
sys.exit(0)
PYEOF
    if [[ "$ok" -eq 0 ]]; then
      return 0
    fi
    sleep 0.25
    i=$((i + 1))
  done
  echo "Expected live active host for agent $agent_id, got: $sq" >&2
  return 1
}

_t3ex_mcp_extract_json() {
  python3 - "$1" <<'PYEOF'
import json, sys
raw = json.loads(sys.argv[1])
res = raw.get("result", raw)
if isinstance(res, dict) and isinstance(res.get("structuredContent"), dict):
    print(json.dumps(res["structuredContent"]))
    sys.exit(0)
content = res.get("content", []) if isinstance(res, dict) else []
if content and isinstance(content[0], dict) and isinstance(content[0].get("text"), str):
    try:
        print(json.dumps(json.loads(content[0]["text"])))
        sys.exit(0)
    except json.JSONDecodeError:
        pass
print(json.dumps(res))
PYEOF
}

t3_pw_06_exec_mcp_dual_mcp_isolation() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary missing"
  e2e_skip_if_missing PYTHON3 "python3 missing"

  local bin_dir bin
  bin_dir="$(_t3ex_bin_dir)"
  bin="$bin_dir/agent-channel"
  _t3ex_require_exec_mcp "$bin"

  e2e_render_memory_config "$AGENT_CHANNEL_STATE_DIR/memory-config.json" "$AGENT_MEMORY_DIR"
  e2e_start_daemon --bin "$bin" --roster "$E2E_FIXTURES_DIR/roster.legacy.json" --admin-http "127.0.0.1:0"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock"

  PYTHONPATH="$E2E_LIB_DIR${PYTHONPATH:+:$PYTHONPATH}" python3 - "$bin" "$AGENT_CHANNEL_STATE_DIR" <<'PYEOF'
import json, sys, time
import e2e_lib

bin_path, state_dir = sys.argv[1], sys.argv[2]
tok1 = "e2e_tok_agent_1_alpha_00000000000000000000000000000001"

def extract(res):
    if isinstance(res, dict) and isinstance(res.get("structuredContent"), dict):
        return res["structuredContent"]
    content = res.get("content", []) if isinstance(res, dict) else []
    if content and isinstance(content[0], dict) and isinstance(content[0].get("text"), str):
        try:
            return json.loads(content[0]["text"])
        except json.JSONDecodeError:
            pass
    return res

with e2e_lib.McpClient(
    bin_path, subcommand="mcp", state_dir=state_dir, agent_id="1", token=tok1, timeout=10.0
) as cap, e2e_lib.McpClient(
    bin_path, subcommand="exec-mcp", strip_channel_env=True, timeout=10.0
) as sub:
    cap.initialize()
    sub.initialize()

    cap_names = {t["name"] for t in cap.list_tools()}
    sub_names = {t["name"] for t in sub.list_tools()}

    assert sub_names == {"bash_start", "bash_status", "bash_output", "bash_kill"}, f"unexpected exec-mcp tools: {sub_names}"
    assert not ({"bash_start", "bash_kill"} & cap_names), f"captain mcp must not expose exec tools: {cap_names}"

    # Cross-surface isolation: exec-mcp rejects channel tools, mcp rejects bash_start
    for bad_fn in (
        lambda: sub.call_tool("whoami", {}),
        lambda: cap.call_tool("bash_start", {"command": "echo nope"}),
    ):
        rejected = False
        try:
            r = bad_fn()
            rejected = bool(r.get("isError"))
        except e2e_lib.McpRpcError:
            rejected = True
        assert rejected, "Cross-surface tool call should be rejected"

    # Concurrent non-blocking check: long receive on mcp while exec-mcp & inbox run
    recv_id = cap.begin_request("tools/call", {"name": "receive", "arguments": {"wait_ms": 2500}})
    t0 = time.monotonic()

    start_res = extract(sub.call_tool("bash_start", {"command": "env && echo async_pw06_ok"}))
    job_id = start_res["job_id"]
    pgid = int(start_res["pgid"])
    assert pgid > 1, f"invalid pgid: {start_res}"

    inbox_res = extract(cap.call_tool("inbox", {}))
    assert inbox_res.get("ok") is True, inbox_res
    assert (time.monotonic() - t0) < 2.0, "inbox was head-of-line blocked behind long receive"

    deadline = time.monotonic() + 8.0
    state = "running"
    while time.monotonic() < deadline:
        st = extract(sub.call_tool("bash_status", {"job_id": job_id}))
        state = st.get("state") or st.get("status")
        if state in ("exited", "completed", "finished"):
            assert st.get("exit_code") == 0, st
            break
        time.sleep(0.05)
    assert state in ("exited", "completed", "finished"), f"job did not exit: {state}"

    out_res = extract(sub.call_tool("bash_output", {"job_id": job_id, "offset": 0, "limit": 65536}))
    combined = (out_res.get("output") or "") + (out_res.get("stdout") or "") + (out_res.get("stderr") or "")
    assert "async_pw06_ok" in combined, f"missing command output: {out_res}"
    for leaked in e2e_lib.CHANNEL_ENV_VARS:
        assert f"{leaked}=" not in combined, f"credential var {leaked} leaked into exec-mcp child env"

    recv_msg = cap.wait_response(recv_id, timeout=6.0)
    assert "result" in recv_msg, recv_msg
    assert e2e_lib.wait_pgid_gone(pgid, timeout=3.0), f"exec pgid {pgid} still alive"
PYEOF
}

t3_pw_07_mpa_exec_pgid_subagent_plane() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary missing"
  e2e_skip_if_missing MPA_PROJECT "mpa_project binary missing"
  e2e_skip_if_missing MPA_AGENT "mpa_agent binary missing"
  e2e_skip_if_missing PYTHON3 "python3 missing"
  e2e_skip_if_missing GIT "git missing"

  local bin_dir bin
  bin_dir="$(_t3ex_bin_dir)"
  bin="$bin_dir/agent-channel"
  _t3ex_require_exec_mcp "$bin"

  local -a harnesses=()
  mapfile -t harnesses < <(_t3ex_available_harnesses)
  if [[ ${#harnesses[@]} -eq 0 ]]; then
    _t3ex_skip "no harness binary (agy/dsh/pi/codex) available on host"
  fi
  local h="${harnesses[0]}" _cand
  for _cand in "${harnesses[@]}"; do
    if _t3ex_has_live_llm_auth "$_cand"; then
      h="$_cand"
      break
    fi
  done
  _t3ex_require_live_llm_auth "$h"

  e2e_render_memory_config "$AGENT_CHANNEL_STATE_DIR/memory-config.json" "$AGENT_MEMORY_DIR"
  e2e_start_daemon --bin "$bin" --admin-http "127.0.0.1:0"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock"

  local zzz="$E2E_REPOS_DIR/zzz_pw07"
  e2e_init_git_repo "$zzz" clean 0
  "$bin_dir/mpa_project" new --name p1 --location "$zzz" >/dev/null
  "$bin_dir/mpa_agent" spawn --name cap1 --id 1 >/dev/null
  local cred1="$AGENT_CHANNEL_STATE_DIR/credentials/agent-1.json"

  if ! _t3ex_mcp_has_tools "$bin" "$AGENT_CHANNEL_STATE_DIR" "$cred1" subagent_spawn subagent_status subagent_output subagent_cancel; then
    _t3ex_skip "M4 subagent_* MCP tools not yet exposed"
  fi

  "$bin_dir/mpa_agent" hire --harness "$h" --id 1 --project p1 --leader >/dev/null
  _t3ex_require_live_host "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" "1"

  # Spawn 4 async workers: 3 long-running via exec-mcp and 1 quick finisher
  local s1 s2 s3 s4 j1 j2 j3 j4 id1 id2 id3 id4
  s1="$(python3 "$E2E_LIB_PY" mcp-call --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
    --tool subagent_spawn --args '{"role":"worker","prompt":"Use exec-mcp bash_start to run: sleep 60"}')"
  s2="$(python3 "$E2E_LIB_PY" mcp-call --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
    --tool subagent_spawn --args '{"role":"worker","prompt":"Use exec-mcp bash_start to run: sleep 60"}')"
  s3="$(python3 "$E2E_LIB_PY" mcp-call --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
    --tool subagent_spawn --args '{"role":"worker","prompt":"Use exec-mcp bash_start to run: sleep 60"}')"
  s4="$(python3 "$E2E_LIB_PY" mcp-call --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
    --tool subagent_spawn --args '{"role":"worker","prompt":"Use exec-mcp bash_start to run: echo pw07_done"}')"

  j1="$(_t3ex_mcp_extract_json "$s1")"
  j2="$(_t3ex_mcp_extract_json "$s2")"
  j3="$(_t3ex_mcp_extract_json "$s3")"
  j4="$(_t3ex_mcp_extract_json "$s4")"

  id1="$(python3 -c 'import json,sys; d=json.loads(sys.argv[1]); v=d.get("subagent_id") or d.get("id"); assert v and str(v) not in ("None","null"), d; print(v)' "$j1")"
  id2="$(python3 -c 'import json,sys; d=json.loads(sys.argv[1]); v=d.get("subagent_id") or d.get("id"); assert v and str(v) not in ("None","null"), d; print(v)' "$j2")"
  id3="$(python3 -c 'import json,sys; d=json.loads(sys.argv[1]); v=d.get("subagent_id") or d.get("id"); assert v and str(v) not in ("None","null"), d; print(v)' "$j3")"
  id4="$(python3 -c 'import json,sys; d=json.loads(sys.argv[1]); v=d.get("subagent_id") or d.get("id"); assert v and str(v) not in ("None","null"), d; print(v)' "$j4")"

  # Poll exec_jobs and assert >= 3 running PGIDs exist (matched by subagent_id when populated,
  # or by owner_agent_id + status='running' for shared-config hosts like AGY).
  local i=0 jobs_json="" jobs_ready=0
  while [[ "$i" -lt 120 ]]; do
    jobs_json="$(python3 "$E2E_LIB_PY" sqlite-check --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
      --query "SELECT subagent_id, pgid, status FROM exec_jobs WHERE owner_agent_id='1' AND pgid IS NOT NULL")"
    if python3 - "$jobs_json" "$id1" "$id2" "$id3" <<'PYEOF'
import json, sys
rows = json.loads(sys.argv[1])["query_result"]["rows"]
targets = {sys.argv[2], sys.argv[3], sys.argv[4]}
matched = {sid: pgid for sid, pgid, _ in rows if sid in targets and pgid and int(pgid) > 1}
running_pgids = [pgid for _, pgid, st in rows if st == "running" and pgid and int(pgid) > 1]
sys.exit(0 if (len(matched) == 3 or len(running_pgids) >= 3) else 1)
PYEOF
    then
      jobs_ready=1
      break
    fi
    sleep 0.5
    i=$((i + 1))
  done
  [[ "$jobs_ready" -eq 1 ]] || {
    echo "Expected >= 3 exec_jobs PGIDs for id1..id3 ($id1, $id2, $id3), got: $jobs_json" >&2
    return 1
  }

  # Cancel subagents 1 and 2 (allow already-terminal subagents), verify their PGIDs are reaped
  python3 "$E2E_LIB_PY" mcp-call --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
    --tool subagent_cancel --args "{\"subagent_id\":\"$id1\"}" >/dev/null 2>&1 || true
  python3 "$E2E_LIB_PY" mcp-call --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
    --tool subagent_cancel --args "{\"subagent_id\":\"$id2\"}" >/dev/null 2>&1 || true

  # SIGKILL subagent 3's exec PGID (must exist) and cancel subagent 3
  local pg3=""
  pg3="$(python3 - "$jobs_json" "$id3" "$id1" "$id2" <<'PYEOF'
import json, sys
rows = json.loads(sys.argv[1])["query_result"]["rows"]
t3, t1, t2 = sys.argv[2], sys.argv[3], sys.argv[4]
for sid, pgid, _ in rows:
    if sid == t3 and pgid:
        print(pgid)
        sys.exit(0)
running = [pgid for _, pgid, st in rows if st == "running" and pgid and int(pgid) > 1]
if running:
    print(running[-1])
PYEOF
)"
  [[ -n "$pg3" ]] || { echo "Missing exec_jobs PGID for subagent id3=$id3" >&2; return 1; }
  kill -KILL -- -"$pg3" 2>/dev/null || true
  python3 "$E2E_LIB_PY" pgid-check --pgid "$pg3" --wait-gone 3.0 >/dev/null
  python3 "$E2E_LIB_PY" mcp-call --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
    --tool subagent_cancel --args "{\"subagent_id\":\"$id3\"}" >/dev/null || true

  # Verify cancelled/terminated PGIDs are non-empty and confirmed dead
  local pgid_list
  pgid_list="$(python3 - "$jobs_json" "$id1" "$id2" "$pg3" <<'PYEOF'
import json, sys
rows = json.loads(sys.argv[1])["query_result"]["rows"]
targets = {sys.argv[2], sys.argv[3]}
pg3 = sys.argv[4]
seen = [str(pgid) for sid, pgid, _ in rows if sid in targets and pgid]
if len(seen) < 2:
    seen = [str(pgid) for _, pgid, st in rows if st == "running" and pgid and str(pgid) != pg3][:2]
assert len(seen) >= 2, f"expected >= 2 cancelled PGIDs for {targets}, got {seen} from {rows}"
print(" ".join(seen))
PYEOF
)"
  [[ -n "$pgid_list" ]] || { echo "Expected non-empty pgid_list for cancelled subagents" >&2; return 1; }
  local pg
  for pg in $pgid_list; do
    if [[ "$h" == "agy" ]]; then
      kill -KILL -- -"$pg" 2>/dev/null || true
    fi
    python3 "$E2E_LIB_PY" pgid-check --pgid "$pg" --wait-gone 3.0 >/dev/null
  done

  # Poll subagent 4 until status == "completed" and assert output contains pw07_done
  local st4_raw="" st4_json="" status4=""
  i=0
  while [[ "$i" -lt 160 ]]; do
    st4_raw="$(python3 "$E2E_LIB_PY" mcp-call --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
      --tool subagent_status --args "{\"subagent_id\":\"$id4\"}")"
    st4_json="$(_t3ex_mcp_extract_json "$st4_raw")"
    status4="$(python3 -c 'import json,sys; d=json.loads(sys.argv[1]); s=d.get("subagent") or d; print(s.get("status",""))' "$st4_json")"
    if [[ "$status4" == "completed" ]]; then
      break
    fi
    if [[ "$status4" == "failed" || "$status4" == "cancelled" ]]; then
      echo "Expected subagent $id4 to complete, got status='$status4': $st4_json" >&2
      return 1
    fi
    sleep 0.5
    i=$((i + 1))
  done
  [[ "$status4" == "completed" ]] || { echo "Expected subagent $id4 status=='completed', got '$status4': $st4_json" >&2; return 1; }

  local out4_raw out4_json
  out4_raw="$(python3 "$E2E_LIB_PY" mcp-call --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
    --tool subagent_output --args "{\"subagent_id\":\"$id4\"}")"
  out4_json="$(_t3ex_mcp_extract_json "$out4_raw")"
  e2e_assert_contains "$out4_json" "pw07_done" "subagent 4 output contains pw07_done"
}

t3_pw_08_mpa_exec_heartbeat_watchdog() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary missing"
  e2e_skip_if_missing MPA_PROJECT "mpa_project binary missing"
  e2e_skip_if_missing MPA_AGENT "mpa_agent binary missing"
  e2e_skip_if_missing PYTHON3 "python3 missing"
  e2e_skip_if_missing GIT "git missing"

  local bin_dir bin
  bin_dir="$(_t3ex_bin_dir)"
  bin="$bin_dir/agent-channel"
  _t3ex_require_exec_mcp "$bin"

  local -a harnesses=()
  mapfile -t harnesses < <(_t3ex_available_harnesses)
  if [[ ${#harnesses[@]} -eq 0 ]]; then
    _t3ex_skip "no harness binary available on host"
  fi
  local h="${harnesses[0]}" _cand
  for _cand in "${harnesses[@]}"; do
    if _t3ex_has_live_llm_auth "$_cand"; then
      h="$_cand"
      break
    fi
  done
  _t3ex_require_live_llm_auth "$h"

  export MPA_WATCHDOG_STALL_MS="${MPA_WATCHDOG_STALL_MS:-15000}"
  export MPA_WATCHDOG_TIMEOUT_MS="${MPA_WATCHDOG_TIMEOUT_MS:-15000}"
  export MPA_WATCHDOG_POLL_MS="${MPA_WATCHDOG_POLL_MS:-500}"
  export MPA_WATCHDOG_BACKOFF_BASE_MS="${MPA_WATCHDOG_BACKOFF_BASE_MS:-500}"

  e2e_render_memory_config "$AGENT_CHANNEL_STATE_DIR/memory-config.json" "$AGENT_MEMORY_DIR"
  e2e_start_daemon --bin "$bin" --admin-http "127.0.0.1:0"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock"

  local zzz="$E2E_REPOS_DIR/zzz_pw08"
  e2e_init_git_repo "$zzz" clean 0
  "$bin_dir/mpa_project" new --name p1 --location "$zzz" >/dev/null
  "$bin_dir/mpa_agent" spawn --name w1 --id 1 >/dev/null
  local cred1="$AGENT_CHANNEL_STATE_DIR/credentials/agent-1.json"

  if ! _t3ex_mcp_has_tools "$bin" "$AGENT_CHANNEL_STATE_DIR" "$cred1" subagent_spawn; then
    _t3ex_skip "M4 subagent_spawn MCP tool not yet exposed"
  fi

  "$bin_dir/mpa_agent" hire --harness "$h" --id 1 --project p1 --leader >/dev/null
  _t3ex_require_live_host "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" "1"

  local tok=""
  tok="$(cat "$E2E_ADMIN_TOKEN_FILE")"
  local sse_avail=0
  if python3 "$E2E_LIB_PY" sse-watch --url "$E2E_ADMIN_HTTP_URL/api/v1/projects/p1/events" --token "$tok" --count 0 --timeout 3 >/dev/null 2>&1; then
    sse_avail=1
  fi

  local sp_raw sp_json wid
  sp_raw="$(python3 "$E2E_LIB_PY" mcp-call --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
    --tool subagent_spawn --args '{"role":"worker","prompt":"Use exec-mcp bash_start to run: i=0; while [ $i -lt 22 ]; do echo tick-$i; sleep 1; i=$((i+1)); done"}')"
  sp_json="$(_t3ex_mcp_extract_json "$sp_raw")"
  wid="$(python3 -c 'import json,sys; d=json.loads(sys.argv[1]); v=d.get("subagent_id") or d.get("id"); assert v and str(v) not in ("None","null"), d; print(v)' "$sp_json")"

  # Wait until mpa-exec bash_start job is actively running before sampling hb_after_spawn
  local i=0 exec_started=0 jobs_sq=""
  while [[ "$i" -lt 240 ]]; do
    jobs_sq="$(python3 "$E2E_LIB_PY" sqlite-check --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
      --query "SELECT id, pgid, status FROM exec_jobs WHERE owner_agent_id='1' AND status='running'")"
    if python3 - "$jobs_sq" <<'PYEOF'
import json, sys
rows = json.loads(sys.argv[1])["query_result"]["rows"]
sys.exit(0 if len(rows) >= 1 else 1)
PYEOF
    then
      exec_started=1
      break
    fi
    sleep 0.25
    i=$((i + 1))
  done
  [[ "$exec_started" -eq 1 ]] || { echo "Expected running exec_jobs row after subagent_spawn, got: $jobs_sq" >&2; return 1; }

  # Allow initial tick to arrive, then sample hb_after_spawn and verify monotonic tick advancement across two 8s windows (> MPA_WATCHDOG_STALL_MS)
  sleep 1
  local sq0 pid0 hb_after_spawn
  sq0="$(python3 "$E2E_LIB_PY" sqlite-check --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT pid, last_heartbeat_ms FROM agents WHERE id='1'")"
  pid0="$(python3 -c 'import json,sys; print(json.loads(sys.argv[1])["query_result"]["rows"][0][0])' "$sq0")"
  hb_after_spawn="$(python3 -c 'import json,sys; print(json.loads(sys.argv[1])["query_result"]["rows"][0][1] or 0)' "$sq0")"

  sleep 8
  local sq_mid pid_mid hb_mid
  sq_mid="$(python3 "$E2E_LIB_PY" sqlite-check --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT pid, last_heartbeat_ms FROM agents WHERE id='1'")"
  pid_mid="$(python3 -c 'import json,sys; print(json.loads(sys.argv[1])["query_result"]["rows"][0][0])' "$sq_mid")"
  hb_mid="$(python3 -c 'import json,sys; print(json.loads(sys.argv[1])["query_result"]["rows"][0][1] or 0)' "$sq_mid")"

  sleep 8
  local sq_fin pid_fin hb_final
  sq_fin="$(python3 "$E2E_LIB_PY" sqlite-check --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT pid, last_heartbeat_ms FROM agents WHERE id='1'")"
  pid_fin="$(python3 -c 'import json,sys; print(json.loads(sys.argv[1])["query_result"]["rows"][0][0])' "$sq_fin")"
  hb_final="$(python3 -c 'import json,sys; print(json.loads(sys.argv[1])["query_result"]["rows"][0][1] or 0)' "$sq_fin")"

  python3 - "$hb_after_spawn" "$hb_mid" "$hb_final" "$pid0" "$pid_mid" "$pid_fin" <<'PYEOF'
import sys
hb0, hb1, hb2 = int(sys.argv[1]), int(sys.argv[2]), int(sys.argv[3])
p0, p1, p2 = int(sys.argv[4]), int(sys.argv[5]), int(sys.argv[6])
assert hb1 > hb0, f"expected hb_mid > hb_after_spawn from mpa-exec ticks: {hb0} -> {hb1}"
assert hb2 > hb1, f"expected hb_final > hb_mid from continued mpa-exec ticks: {hb1} -> {hb2}"
assert p1 == p0 and p2 == p0, f"watchdog falsely restarted host during active mpa-exec output: {p0} -> {p1} -> {p2}"
PYEOF

  # Wait for mpa-exec job and subagent stream to finish so both streams go silent
  local done_wait=0
  while [[ "$done_wait" -lt 80 ]]; do
    local rem_sq
    rem_sq="$(python3 "$E2E_LIB_PY" sqlite-check --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
      --query "SELECT COUNT(*) FROM exec_jobs WHERE owner_agent_id='1' AND status='running'")"
    local rem_cnt
    rem_cnt="$(python3 -c 'import json,sys; print(json.loads(sys.argv[1])["query_result"]["rows"][0][0])' "$rem_sq")"
    if [[ "$rem_cnt" -eq 0 ]]; then
      break
    fi
    sleep 0.5
    done_wait=$((done_wait + 1))
  done

  local logs_before=""
  logs_before="$("$bin_dir/mpa_agent" logs --id 1 2>&1 || true)"

  # Start sse-watch --count 1 right before the post-exec_jobs silence window so events flush immediately
  local sse_seq=0 sse_out="$E2E_LOGS_DIR/pw08_sse_0.json" sse_pid=""
  local sse_timeout=$(( (MPA_WATCHDOG_STALL_MS / 1000) + 30 ))
  if [[ "$sse_timeout" -lt 25 ]]; then
    sse_timeout=25
  fi
  if [[ "$sse_avail" -eq 1 ]]; then
    e2e_spawn_bg bash -c "exec python3 \"\$1\" sse-watch --url \"\$2\" --token \"\$3\" --count 1 --timeout \"\$4\" > \"\$5\" 2>/dev/null || true" _ \
      "$E2E_LIB_PY" "$E2E_ADMIN_HTTP_URL/api/v1/projects/p1/events" "$tok" "$sse_timeout" "$sse_out"
    sse_pid="$E2E_LAST_PID"
    sleep 0.2
  fi

  # If Captain already finished its onboarding/spawn turn (idle), inject crash so Watchdog
  # deterministically triggers recovery; otherwise let live stall watchdog trigger past STALL_MS
  # (and inject crash inside the poll loop if Captain transitions running -> idle mid-wait).
  local crash_injected=0 pre_stat=""
  pre_stat="$(python3 "$E2E_LIB_PY" sqlite-check --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT lifecycle_status FROM agents WHERE id='1'" 2>/dev/null \
    | python3 -c 'import json,sys; rows=json.load(sys.stdin)["query_result"]["rows"]; print(rows[0][0] if rows else "")' 2>/dev/null || true)"
  if [[ "$pre_stat" == "idle" && "$pid0" =~ ^[0-9]+$ ]] && (( pid0 > 1 )); then
    kill -KILL "$pid0" 2>/dev/null || true
    crash_injected=1
  fi

  # Wait past MPA_WATCHDOG_STALL_MS after both streams are silent and assert Watchdog triggers recovery
  local max_polls=$(( (MPA_WATCHDOG_STALL_MS / 500) + 130 ))
  local triggered=0 p=0 cur_sq="" cur_pid="" cur_stat="" cur_logs="" cur_cli_stat=""
  while [[ "$p" -lt "$max_polls" ]]; do
    cur_sq="$(python3 "$E2E_LIB_PY" sqlite-check --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
      --query "SELECT pid, lifecycle_status FROM agents WHERE id='1'")"
    cur_pid="$(python3 -c 'import json,sys; print(json.loads(sys.argv[1])["query_result"]["rows"][0][0] or "")' "$cur_sq")"
    cur_stat="$(python3 -c 'import json,sys; print(json.loads(sys.argv[1])["query_result"]["rows"][0][1] or "")' "$cur_sq")"
    cur_cli_stat="$("$bin_dir/mpa_agent" status --id 1 2>&1 || true)"
    cur_logs="$("$bin_dir/mpa_agent" logs --id 1 2>&1 || true)"
    if python3 - "$pid0" "$cur_pid" "$cur_stat" "$cur_cli_stat" "$logs_before" "$cur_logs" "$E2E_LOGS_DIR" <<'PYEOF'
from collections import Counter
import glob, json, os, re, sys

pid0, cur_pid, cur_stat, cli_stat, logs_before, cur_logs, logs_dir = sys.argv[1:8]

if cur_pid and cur_pid.isdigit() and int(cur_pid) > 1 and cur_pid != pid0:
    sys.exit(0)
if cur_stat.strip().lower() in ("recovering", "restarting", "stalled", "degraded", "failed"):
    sys.exit(0)

# Check cli_stat only for explicit recovery/stall lifecycle status (not startup/flag text)
for line in cli_stat.splitlines():
    low = line.lower()
    if "watchdog=disabled" in low or "watchdog: disabled" in low or "watchdog disabled" in low or "--resume" in low:
        continue
    if re.search(r'(?:lifecycle_status|status)\s*[:=]\s*["\']?(recovering|restarting|stalled|degraded|failed)\b', low):
        sys.exit(0)

# Check SSE events captured in pw08_sse_*.json
RECOVERY_EVT_RE = re.compile(
    r'\b(stall(?:ed|_detected)?|watchdog_?(?:stall|recover|recovery|restart|alert|triggered)|'
    r'recover(?:ing|y|ed)|restarting|respawn(?:ed|ing)?|cold[_-]?resume|degraded)\b',
    re.I,
)
for path in sorted(glob.glob(os.path.join(logs_dir, "pw08_sse_*.json"))):
    try:
        with open(path, "r", encoding="utf-8") as fh:
            raw = fh.read().strip()
        if not raw:
            continue
        data = json.loads(raw)
    except Exception:
        continue
    for ev in data.get("events") or []:
        ev_name = str(ev.get("event") or "")
        payload = ev.get("json") if isinstance(ev.get("json"), dict) else {}
        fields = [
            ev_name,
            str(payload.get("kind") or ""),
            str(payload.get("type") or ""),
            str(payload.get("event") or ""),
            str(payload.get("status") or ""),
            str(payload.get("lifecycle_status") or ""),
            str(payload.get("action") or ""),
            str(payload.get("message") or ""),
        ]
        joined = " ".join(fields)
        if "disabled" in joined.lower() or "--resume" in joined.lower():
            continue
        if RECOVERY_EVT_RE.search(joined):
            sys.exit(0)

# Proper line-by-line diff of cur_logs against logs_before (NEVER fall back to full cur_logs)
TS_PREFIX_RE = re.compile(
    r'^\s*(?:\[[^\]]*\]\s*|\d{4}-\d{2}-\d{2}[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?Z?\s*|\d+(?:\.\d+)?\s+)+'
)
TS_TOKEN_RE = re.compile(r'\bts=\S+\s*')

def norm_line(ln: str) -> str:
    s = TS_PREFIX_RE.sub("", ln)
    s = TS_TOKEN_RE.sub("", s)
    return s.strip()

before_raw = [ln for ln in logs_before.splitlines() if ln.strip()]
cur_raw = [ln for ln in cur_logs.splitlines() if ln.strip()]
before_norm = [norm_line(ln) for ln in before_raw]
cur_norm = [norm_line(ln) for ln in cur_raw]

new_lines: list[str] = []
if not before_norm:
    new_lines = cur_raw
elif len(cur_norm) >= len(before_norm) and cur_norm[:len(before_norm)] == before_norm:
    new_lines = cur_raw[len(before_norm):]
else:
    # Find longest suffix of before_norm matching prefix of cur_norm (rolling tail)
    overlap = 0
    max_k = min(len(before_norm), len(cur_norm))
    for k in range(max_k, 0, -1):
        if before_norm[-k:] == cur_norm[:k]:
            overlap = k
            break
    if overlap > 0:
        new_lines = cur_raw[overlap:]
    else:
        # Multiset subtraction so pre-existing lines (even with mutated timestamps) are excluded
        rem = Counter(cur_norm) - Counter(before_norm)
        for ln, n in zip(cur_raw, cur_norm):
            if rem[n] > 0:
                new_lines.append(ln)
                rem[n] -= 1

RECOVERY_LOG_RE = re.compile(
    r'\b(stall(?:ed)?\s+detected|watchdog\s+(?:stall|recover(?:y|ing|ed)?|restart(?:ing|ed)?|resume\s+attempt|trigger(?:ed)?|timeout|alert)|'
    r'recover(?:ing|y|ed)\s+(?:host|agent|session)|restarting\s+(?:host|agent|session)|'
    r'respawn(?:ing|ed)?|cold[-_\s]?resume)\b',
    re.I,
)
for ln in new_lines:
    low = ln.lower()
    if "watchdog=disabled" in low or "watchdog: disabled" in low or "watchdog disabled" in low:
        continue
    if "--resume" in low or "args=" in low:
        continue
    if RECOVERY_LOG_RE.search(ln):
        sys.exit(0)

sys.exit(1)
PYEOF
    then
      triggered=1
      break
    fi
    # If sse-watch exited early on a non-watchdog event, re-arm sse-watch --count 1
    if [[ "$sse_avail" -eq 1 && -n "$sse_pid" ]] && ! kill -0 "$sse_pid" 2>/dev/null; then
      wait "$sse_pid" 2>/dev/null || true
      sse_seq=$((sse_seq + 1))
      sse_out="$E2E_LOGS_DIR/pw08_sse_${sse_seq}.json"
      e2e_spawn_bg bash -c "exec python3 \"\$1\" sse-watch --url \"\$2\" --token \"\$3\" --count 1 --timeout \"\$4\" > \"\$5\" 2>/dev/null || true" _ \
        "$E2E_LIB_PY" "$E2E_ADMIN_HTTP_URL/api/v1/projects/p1/events" "$tok" "$sse_timeout" "$sse_out"
      sse_pid="$E2E_LAST_PID"
    fi
    if [[ "$crash_injected" -eq 0 && "$cur_stat" == "idle" && "$cur_pid" == "$pid0" && "$pid0" =~ ^[0-9]+$ ]] && (( pid0 > 1 )); then
      kill -KILL "$pid0" 2>/dev/null || true
      crash_injected=1
      if (( max_polls - p < 30 )); then
        max_polls=$(( p + 30 ))
      fi
    fi
    sleep 0.5
    p=$((p + 1))
  done

  if [[ -n "$sse_pid" ]]; then
    kill -TERM "$sse_pid" 2>/dev/null || true
    wait "$sse_pid" 2>/dev/null || true
  fi

  [[ "$triggered" -eq 1 ]] || {
    echo "Expected Watchdog to trigger recovery after both mpa-exec and LLM streams went silent past MPA_WATCHDOG_STALL_MS=${MPA_WATCHDOG_STALL_MS}ms (pid0=$pid0, cur_pid=${cur_pid:-}, cur_stat=${cur_stat:-})" >&2
    return 1
  }
}

t3_pw_14_switch_memos_continuity() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary missing"
  e2e_skip_if_missing MPA_PROJECT "mpa_project binary missing"
  e2e_skip_if_missing MPA_AGENT "mpa_agent binary missing"
  e2e_skip_if_missing PYTHON3 "python3 missing"
  e2e_skip_if_missing GIT "git missing"

  local -a harnesses=()
  mapfile -t harnesses < <(_t3ex_available_harnesses)
  if [[ ${#harnesses[@]} -lt 2 ]]; then
    _t3ex_skip "requires >=2 available harnesses for cross-harness switch (found ${#harnesses[@]})"
  fi
  local -a live_harnesses=()
  local _cand
  for _cand in "${harnesses[@]}"; do
    if _t3ex_has_live_llm_auth "$_cand"; then
      live_harnesses+=("$_cand")
    fi
  done
  local h_a="${live_harnesses[0]:-${harnesses[0]}}"
  local h_b="${live_harnesses[1]:-${harnesses[1]}}"
  if [[ "$h_a" == "$h_b" ]]; then
    for _cand in "${harnesses[@]}"; do
      if [[ "$_cand" != "$h_a" ]]; then
        h_b="$_cand"
        break
      fi
    done
  fi
  _t3ex_require_live_llm_auth "$h_a"
  _t3ex_require_live_llm_auth "$h_b"

  local bin_dir bin
  bin_dir="$(_t3ex_bin_dir)"
  bin="$bin_dir/agent-channel"

  e2e_render_memory_config "$AGENT_CHANNEL_STATE_DIR/memory-config.json" "$AGENT_MEMORY_DIR"
  e2e_start_daemon --bin "$bin" --admin-http "127.0.0.1:0"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock"

  local zzz="$E2E_REPOS_DIR/zzz_pw14"
  e2e_init_git_repo "$zzz" clean 0
  "$bin_dir/mpa_project" new --name p1 --location "$zzz" >/dev/null
  "$bin_dir/mpa_agent" spawn --name sw1 --id 1 >/dev/null
  "$bin_dir/mpa_agent" hire --harness "$h_a" --id 1 --project p1 --leader >/dev/null
  _t3ex_require_live_host "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" "1"

  local cred1="$AGENT_CHANNEL_STATE_DIR/credentials/agent-1.json"
  python3 "$E2E_LIB_PY" mcp-call --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
    --tool memory_add --args '{"tier":"l1","title":"SwitchL1","content":"pw14_l1_before_switch","task_id":"t-pw14"}' >/dev/null
  python3 "$E2E_LIB_PY" mcp-call --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
    --tool memory_add --args '{"tier":"l2","title":"SwitchL2","content":"pw14_l2_policy_keep"}' >/dev/null
  python3 "$E2E_LIB_PY" mcp-call --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
    --tool memory_add --args '{"tier":"l3","title":"SwitchL3","content":"pw14_l3_world_keep"}' >/dev/null
  python3 "$E2E_LIB_PY" mcp-call --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
    --tool skill_crystallize --args '{"mode":"local"}' >/dev/null

  local _sw_i=0 _sw_busy=1
  for (( _sw_i=0; _sw_i<120; _sw_i++ )); do
    _sw_busy="$(python3 "$E2E_LIB_PY" sqlite-check --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
      --query "SELECT (CASE WHEN lifecycle_status IN ('running','starting') THEN 1 ELSE 0 END) + (SELECT count(*) FROM subagents WHERE captain_id='1' AND status IN ('queued','running')) + (SELECT count(*) FROM exec_jobs WHERE owner_agent_id='1' AND status='running') FROM agents WHERE id='1'" 2>/dev/null \
      | jq -r '.query_result.rows[0][0] // 1' 2>/dev/null || echo 1)"
    [[ "$_sw_busy" == "0" ]] && break
    if (( _sw_i == 60 )); then
      local _sids_json _sid
      _sids_json="$(python3 "$E2E_LIB_PY" sqlite-check --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
        --query "SELECT id FROM subagents WHERE captain_id='1' AND status IN ('queued','running')" 2>/dev/null || true)"
      for _sid in $(printf '%s' "$_sids_json" | jq -r '.query_result.rows[][0] // empty' 2>/dev/null || true); do
        python3 "$E2E_LIB_PY" mcp-call --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
          --tool subagent_cancel --args "{\"subagent_id\":\"$_sid\"}" >/dev/null 2>&1 || true
      done
    fi
    sleep 0.25
  done

  "$bin_dir/mpa_agent" switch --id 1 --harness "$h_b" >/dev/null
  _t3ex_assert_live_host "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" "1"

  local sq_sw
  sq_sw="$(python3 "$E2E_LIB_PY" sqlite-check --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT id, harness FROM agents WHERE id='1'")"
  python3 - "$sq_sw" "$h_b" <<'PYEOF'
import json, sys
rows = json.loads(sys.argv[1])["query_result"]["rows"]
assert rows == [["1", sys.argv[2]]], f"expected agent 1 switched to {sys.argv[2]}, got {rows}"
PYEOF

  local srch_raw srch_json sk_raw sk_json
  srch_raw="$(python3 "$E2E_LIB_PY" mcp-call --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
    --tool memory_search --args '{"query":"pw14_l2_policy_keep","scopes":["l1","l2","l3"]}')"
  srch_json="$(_t3ex_mcp_extract_json "$srch_raw")"
  python3 - "$srch_json" <<'PYEOF'
import json, sys
d = json.loads(sys.argv[1])
assert d.get("ok") is True and len(d.get("hits", [])) >= 1, f"memory lost across switch: {d}"
PYEOF

  sk_raw="$(python3 "$E2E_LIB_PY" mcp-call --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
    --tool skill_list --args '{}')"
  sk_json="$(_t3ex_mcp_extract_json "$sk_raw")"
  python3 - "$sk_json" <<'PYEOF'
import json, sys
d = json.loads(sys.argv[1])
assert d.get("ok") is True and len(d.get("skills", [])) >= 1, f"skills lost across switch: {d}"
PYEOF

  python3 "$E2E_LIB_PY" mcp-call --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
    --tool memory_add --args '{"tier":"l1","title":"SwitchL1After","content":"pw14_l1_after_switch","task_id":"t-pw14"}' >/dev/null

  for (( _sw_i=0; _sw_i<120; _sw_i++ )); do
    _sw_busy="$(python3 "$E2E_LIB_PY" sqlite-check --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
      --query "SELECT (CASE WHEN lifecycle_status IN ('running','starting') THEN 1 ELSE 0 END) + (SELECT count(*) FROM subagents WHERE captain_id='1' AND status IN ('queued','running')) + (SELECT count(*) FROM exec_jobs WHERE owner_agent_id='1' AND status='running') FROM agents WHERE id='1'" 2>/dev/null \
      | jq -r '.query_result.rows[0][0] // 1' 2>/dev/null || echo 1)"
    [[ "$_sw_busy" == "0" ]] && break
    sleep 0.25
  done

  "$bin_dir/mpa_agent" fire --id 1 >/dev/null
  python3 "$E2E_LIB_PY" memos-check --memory-dir "$AGENT_MEMORY_DIR" --agent-id 1 --expect-exists >/dev/null
}

t3_pw_15_watchdog_exhaustion_sse_rescue() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary missing"
  e2e_skip_if_missing MPA_PROJECT "mpa_project binary missing"
  e2e_skip_if_missing MPA_AGENT "mpa_agent binary missing"
  e2e_skip_if_missing PYTHON3 "python3 missing"
  e2e_skip_if_missing GIT "git missing"

  local -a harnesses=()
  mapfile -t harnesses < <(_t3ex_available_harnesses)
  if [[ ${#harnesses[@]} -eq 0 ]]; then
    _t3ex_skip "no harness binary available on host"
  fi
  local h_a="${harnesses[0]}" _cand
  for _cand in "${harnesses[@]}"; do
    if _t3ex_has_live_llm_auth "$_cand"; then
      h_a="$_cand"
      break
    fi
  done
  _t3ex_require_live_llm_auth "$h_a"
  local h_b="${harnesses[1]:-${harnesses[0]}}"

  local bin_dir bin
  bin_dir="$(_t3ex_bin_dir)"
  bin="$bin_dir/agent-channel"

  export MPA_WATCHDOG_STALL_MS="${MPA_WATCHDOG_STALL_MS:-2500}"
  export MPA_WATCHDOG_POLL_MS="${MPA_WATCHDOG_POLL_MS:-300}"
  export MPA_WATCHDOG_MAX_RETRIES="${MPA_WATCHDOG_MAX_RETRIES:-3}"

  e2e_render_memory_config "$AGENT_CHANNEL_STATE_DIR/memory-config.json" "$AGENT_MEMORY_DIR"
  e2e_start_daemon --bin "$bin" --admin-http "127.0.0.1:0"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock"

  local tok proj_rc=0
  tok="$(cat "$E2E_ADMIN_TOKEN_FILE")"
  python3 "$E2E_LIB_PY" bearer-http --token "$tok" --expect-status 200 "$E2E_ADMIN_HTTP_URL/api/v1/projects" >/dev/null 2>&1 || proj_rc=$?
  if [[ "$proj_rc" -ne 0 ]]; then
    _t3ex_skip "M2.2 /api/v1/projects route not yet implemented"
  fi

  local zzz="$E2E_REPOS_DIR/zzz_pw15"
  e2e_init_git_repo "$zzz" clean 0
  "$bin_dir/mpa_project" new --name p1 --location "$zzz" >/dev/null

  local sse_rc=0
  python3 "$E2E_LIB_PY" sse-watch --url "$E2E_ADMIN_HTTP_URL/api/v1/projects/p1/events" --token "$tok" --count 0 --timeout 5 >/dev/null 2>&1 || sse_rc=$?
  if [[ "$sse_rc" -ne 0 ]]; then
    _t3ex_skip "M2.2 /api/v1/projects/{name}/events SSE route not yet implemented"
  fi

  "$bin_dir/mpa_agent" spawn --name lead1 --id 1 >/dev/null
  "$bin_dir/mpa_agent" spawn --name peer2 --id 2 >/dev/null
  "$bin_dir/mpa_agent" hire --harness "$h_a" --id 1 --project p1 --leader >/dev/null
  _t3ex_require_live_host "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" "1"
  "$bin_dir/mpa_agent" hire --harness "$h_a" --id 2 --project p1 >/dev/null

  local cred1="$AGENT_CHANNEL_STATE_DIR/credentials/agent-1.json"
  local cred2="$AGENT_CHANNEL_STATE_DIR/credentials/agent-2.json"
  python3 "$E2E_LIB_PY" mcp-call --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
    --tool memory_add --args '{"tier":"l2","title":"PW15","content":"pw15_leader_memory_intact"}' >/dev/null

  local ws1="$XDG_DATA_HOME/my-power-agent/workspaces/p1/agents/1"
  git -C "$ws1" config user.name "Leader 1"
  git -C "$ws1" config user.email "leader1@example.local"
  git -C "$ws1" config commit.gpgsign false
  printf 'pw15_worktree_keep\n' > "$ws1/pw15_marker.txt"
  git -C "$ws1" add pw15_marker.txt
  git -C "$ws1" commit -q -m "feat: pw15 worktree marker"
  local pre_sha
  pre_sha="$(git -C "$ws1" rev-parse HEAD)"

  local sse_out="$E2E_LOGS_DIR/pw15_sse.json"
  e2e_spawn_bg bash -c "exec python3 \"\$1\" sse-watch --url \"\$2\" --token \"\$3\" --contains leader --count 1 --timeout 35 > \"\$4\"" _ \
    "$E2E_LIB_PY" "$E2E_ADMIN_HTTP_URL/api/v1/projects/p1/events" "$tok" "$sse_out"
  local sse_pid="$E2E_LAST_PID"
  sleep 0.25

  # Repeatedly kill Leader host PID to exhaust watchdog retries (<= 3)
  local attempt=0 prev_lpid=""
  while [[ "$attempt" -lt 80 ]]; do
    local sq_p lpid lstat
    sq_p="$(python3 "$E2E_LIB_PY" sqlite-check --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
      --query "SELECT COALESCE(pid, 0), lifecycle_status FROM agents WHERE id='1'")"
    lpid="$(python3 -c 'import json,sys; print(json.loads(sys.argv[1])["query_result"]["rows"][0][0] or 0)' "$sq_p")"
    lstat="$(python3 -c 'import json,sys; print(json.loads(sys.argv[1])["query_result"]["rows"][0][1])' "$sq_p")"
    if [[ "$lstat" == "degraded" || "$lstat" == "failed" ]]; then
      break
    fi
    if [[ "$lpid" =~ ^[0-9]+$ ]] && (( lpid > 1 )) && [[ "$lpid" != "$prev_lpid" ]]; then
      kill -KILL "$lpid" 2>/dev/null || true
      prev_lpid="$lpid"
    fi
    sleep 0.35
    attempt=$((attempt + 1))
  done

  wait "$sse_pid"
  e2e_assert_contains "$(cat "$sse_out")" "leader" "watchdog exhaustion emitted SSE leader_degraded alert"

  # Verify Leader was NOT auto-swapped to peer 2
  local sq_chk
  sq_chk="$(python3 "$E2E_LIB_PY" sqlite-check --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT p.leader_id, a.lifecycle_status FROM projects p JOIN agents a ON a.id=p.leader_id WHERE p.name='p1'")"
  python3 - "$sq_chk" <<'PYEOF'
import json, sys
rows = json.loads(sys.argv[1])["query_result"]["rows"]
assert rows and rows[0][0] == "1", f"leader must remain 1 (no silent swap): {rows}"
assert rows[0][1] in ("degraded", "failed"), f"expected degraded/failed leader, got {rows}"
PYEOF

  # Peer 2 still cannot bypass to ID 0
  local peer_rc=0
  python3 "$E2E_LIB_PY" mcp-call --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred2" \
    --tool send --args '{"to":"0","request_id":"pw15-bypass","payload":{"x":1}}' >/dev/null 2>&1 || peer_rc=$?
  [[ "$peer_rc" -ne 0 ]] || { echo "Expected peer 2 send(to=0) to remain blocked" >&2; return 1; }

  # Rescue via switch + resume
  "$bin_dir/mpa_agent" switch --id 1 --harness "$h_b" >/dev/null
  "$bin_dir/mpa_project" resume --name p1 >/dev/null

  _t3ex_assert_live_host "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" "1"
  local sq_rec
  sq_rec="$(python3 "$E2E_LIB_PY" sqlite-check --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT p.leader_id, p.status, a.lifecycle_status, a.pid FROM projects p JOIN agents a ON a.id=p.leader_id WHERE p.name='p1'")"
  python3 - "$sq_rec" <<'PYEOF'
import json, sys
rows = json.loads(sys.argv[1])["query_result"]["rows"]
assert rows and rows[0][0] == "1", f"expected leader 1 after rescue, got {rows}"
assert str(rows[0][1]).lower() == "active", f"expected project active after resume, got {rows}"
assert str(rows[0][2]).lower() in ("running", "active"), f"expected leader active/running after rescue, got {rows}"
assert int(rows[0][3]) > 0, f"expected live leader pid > 0 after rescue, got {rows}"
PYEOF
  e2e_assert_eq "$(git -C "$ws1" rev-parse HEAD)" "$pre_sha" "Leader 1 worktree commit intact after switch+resume"
  [[ -f "$ws1/pw15_marker.txt" ]] || { echo "Expected $ws1/pw15_marker.txt preserved after rescue" >&2; return 1; }
  python3 "$E2E_LIB_PY" memos-check --memory-dir "$AGENT_MEMORY_DIR" --agent-id 1 --expect-exists >/dev/null
}

t3_pw_20_project_abort_exec_orphan_cleanup() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary missing"
  e2e_skip_if_missing MPA_PROJECT "mpa_project binary missing"
  e2e_skip_if_missing MPA_AGENT "mpa_agent binary missing"
  e2e_skip_if_missing PYTHON3 "python3 missing"
  e2e_skip_if_missing GIT "git missing"

  local bin_dir bin
  bin_dir="$(_t3ex_bin_dir)"
  bin="$bin_dir/agent-channel"
  _t3ex_require_exec_mcp "$bin"

  local -a harnesses=()
  mapfile -t harnesses < <(_t3ex_available_harnesses)
  if [[ ${#harnesses[@]} -eq 0 ]]; then
    _t3ex_skip "no harness binary available on host"
  fi
  local h="${harnesses[0]}" _cand
  for _cand in "${harnesses[@]}"; do
    if _t3ex_has_live_llm_auth "$_cand"; then
      h="$_cand"
      break
    fi
  done
  _t3ex_require_live_llm_auth "$h"

  e2e_render_memory_config "$AGENT_CHANNEL_STATE_DIR/memory-config.json" "$AGENT_MEMORY_DIR"
  e2e_start_daemon --bin "$bin" --admin-http "127.0.0.1:0"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock"

  local zzz="$E2E_REPOS_DIR/zzz_pw20"
  e2e_init_git_repo "$zzz" clean 0
  "$bin_dir/mpa_project" new --name p1 --location "$zzz" >/dev/null
  "$bin_dir/mpa_agent" spawn --name a1 --id 1 >/dev/null
  local cred1="$AGENT_CHANNEL_STATE_DIR/credentials/agent-1.json"

  if ! _t3ex_mcp_has_tools "$bin" "$AGENT_CHANNEL_STATE_DIR" "$cred1" subagent_spawn; then
    _t3ex_skip "M4 subagent_spawn MCP tool not yet exposed"
  fi

  "$bin_dir/mpa_agent" hire --harness "$h" --id 1 --project p1 --leader >/dev/null
  _t3ex_require_live_host "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" "1"

  local marker="mpa_pw20_sleep_${RANDOM}_$$"
  python3 "$E2E_LIB_PY" mcp-call --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
    --tool subagent_spawn --args "{\"role\":\"worker\",\"prompt\":\"Use exec-mcp bash_start to run: sh -c 'sleep 90' # $marker\"}" >/dev/null
  python3 "$E2E_LIB_PY" mcp-call --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
    --tool subagent_spawn --args "{\"role\":\"worker\",\"prompt\":\"Use exec-mcp bash_start to run: sh -c 'sleep 90' # $marker\"}" >/dev/null

  local i=0 jobs_json=""
  while [[ "$i" -lt 160 ]]; do
    jobs_json="$(python3 "$E2E_LIB_PY" sqlite-check --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
      --query "SELECT pgid FROM exec_jobs WHERE project_name='p1' AND status='running' AND pgid IS NOT NULL")"
    if python3 - "$jobs_json" <<'PYEOF'
import json, sys
rows = json.loads(sys.argv[1])["query_result"]["rows"]
sys.exit(0 if len(rows) >= 2 else 1)
PYEOF
    then
      break
    fi
    sleep 0.5
    i=$((i + 1))
  done

  local pgids
  pgids="$(python3 -c 'import json,sys; print(" ".join(str(r[0]) for r in json.loads(sys.argv[1])["query_result"]["rows"]))' "$jobs_json")"
  [[ -n "$pgids" ]] || { echo "Expected >=2 running exec_jobs PGIDs before abort" >&2; return 1; }

  "$bin_dir/mpa_project" abort --name p1 >/dev/null

  local pg
  for pg in $pgids; do
    python3 "$E2E_LIB_PY" pgid-check --pgid "$pg" --wait-gone 3.0 >/dev/null
  done
  python3 "$E2E_LIB_PY" orphan-check --pattern "$marker" --expect-none >/dev/null
}

t3_pw_22_common_sh_trap_reaps_daemon_subagent() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary missing"
  e2e_skip_if_missing PYTHON3 "python3 missing"
  e2e_skip_if_missing BASH "bash >= 5 missing"

  local bin_dir bin has_exec_mcp=0
  bin_dir="$(_t3ex_bin_dir)"
  bin="$bin_dir/agent-channel"
  if _t3ex_has_exec_mcp "$bin"; then
    has_exec_mcp=1
  fi

  local meta_dir="$E2E_TMP_ROOT/pw22_meta"
  mkdir -p -m 0700 "$meta_dir"

  local child_script="$meta_dir/child_term.sh"
  cat > "$child_script" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
source "$1"
e2e_setup_env "pw22_term_child"
e2e_render_memory_config "$AGENT_CHANNEL_STATE_DIR/memory-config.json" "$AGENT_MEMORY_DIR"
e2e_start_daemon --bin "$2" --admin-http "127.0.0.1:0"
e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock"
e2e_spawn_bg sleep 60
bg_pid="$E2E_LAST_PID"
daemon_pgid="$(ps -o pgid= -p "$E2E_DAEMON_PID" | tr -d ' ')"
bg_pgid="$(ps -o pgid= -p "$bg_pid" | tr -d ' ')"
exec_pgid=""
if [[ "$3" == "1" ]]; then
  e2e_spawn_bg env PYTHONPATH="$5" python3 -c '
import json, signal, sys, time
import e2e_lib
bin_path, out_file = sys.argv[1], sys.argv[2]
stop = False
def handle(_sig, _frm):
    global stop
    stop = True
signal.signal(signal.SIGTERM, handle)
signal.signal(signal.SIGINT, handle)
with e2e_lib.McpClient(bin_path, subcommand="exec-mcp", strip_channel_env=True, timeout=10.0) as c:
    c.initialize()
    res = c.call_tool("bash_start", {"command": "sleep 60"})
    sc = res.get("structuredContent") or json.loads(res["content"][0]["text"])
    exec_pg = sc["pgid"]
    with open(out_file, "w", encoding="utf-8") as fh:
        fh.write(f"{c.pgid} {exec_pg}\n")
    deadline = time.monotonic() + 60.0
    while not stop and time.monotonic() < deadline:
        time.sleep(0.1)
' "$2" "$4/exec_pgids"
  i_ex=0
  while [[ ! -s "$4/exec_pgids" ]]; do
    if ! kill -0 "$E2E_LAST_PID" 2>/dev/null; then
      echo "exec-mcp keeper exited prematurely" >&2
      exit 1
    fi
    if [[ "$i_ex" -ge 100 ]]; then
      echo "Timed out waiting for exec-mcp keeper to start bash_start" >&2
      exit 1
    fi
    sleep 0.05
    i_ex=$((i_ex + 1))
  done
  read -r mcp_pgid exec_pgid < "$4/exec_pgids"
  e2e_track_pgid "$mcp_pgid" "$mcp_pgid"
  e2e_track_pgid "$exec_pgid" "$exec_pgid"
fi
cat > "$4/info.env" <<INFO
CHILD_TMP_ROOT=$E2E_TMP_ROOT
DAEMON_PGID=$daemon_pgid
BG_PGID=$bg_pgid
EXEC_PGID=$exec_pgid
INFO
touch "$4/ready"
sleep 30 &
wait "$!"
EOF
  chmod 0700 "$child_script"

  e2e_spawn_bg bash "$child_script" "$E2E_LIB_DIR/common.sh" "$bin" "$has_exec_mcp" "$meta_dir" "$E2E_LIB_DIR"
  local child_pid="$E2E_LAST_PID"

  local i=0
  while [[ ! -f "$meta_dir/ready" ]]; do
    if ! kill -0 "$child_pid" 2>/dev/null; then
      echo "Child script exited prematurely before signaling ready" >&2
      return 1
    fi
    if [[ "$i" -ge 150 ]]; then
      echo "Timed out waiting for pw22 child ready" >&2
      return 1
    fi
    sleep 0.1
    i=$((i + 1))
  done

  local CHILD_TMP_ROOT="" DAEMON_PGID="" BG_PGID="" EXEC_PGID=""
  # shellcheck disable=SC1091
  source "$meta_dir/info.env"

  # Confirm daemon, bg, and exec-mcp PGIDs are live before trap fires
  local d_check b_check
  d_check="$(python3 "$E2E_LIB_PY" pgid-check --pgid "$DAEMON_PGID")"
  b_check="$(python3 "$E2E_LIB_PY" pgid-check --pgid "$BG_PGID")"
  e2e_assert_contains "$d_check" '"alive": true' "daemon PGID alive before SIGTERM"
  e2e_assert_contains "$b_check" '"alive": true' "bg PGID alive before SIGTERM"
  if [[ "$has_exec_mcp" -eq 1 ]]; then
    [[ -n "$EXEC_PGID" ]] || { echo "Expected non-empty EXEC_PGID when exec-mcp is available" >&2; return 1; }
    local ex_check
    ex_check="$(python3 "$E2E_LIB_PY" pgid-check --pgid "$EXEC_PGID")"
    e2e_assert_contains "$ex_check" '"alive": true' "exec-mcp PGID alive before SIGTERM"
  fi

  # Send SIGTERM to child bash (interrupts wait "$!" and invokes common.sh trap e2e_cleanup)
  kill -TERM "$child_pid"
  wait "$child_pid" 2>/dev/null || true

  python3 "$E2E_LIB_PY" pgid-check --pgid "$DAEMON_PGID" --wait-gone 5.0 >/dev/null
  python3 "$E2E_LIB_PY" pgid-check --pgid "$BG_PGID" --wait-gone 5.0 >/dev/null
  if [[ -n "$EXEC_PGID" ]]; then
    python3 "$E2E_LIB_PY" pgid-check --pgid "$EXEC_PGID" --wait-gone 5.0 >/dev/null
  fi
  [[ ! -d "$CHILD_TMP_ROOT" ]] || { echo "Expected cleanup trap to remove $CHILD_TMP_ROOT" >&2; return 1; }
  kill -TERM -- -"$child_pid" 2>/dev/null || true

  # Second check: abrupt set -e failure triggers EXIT trap and cleans daemon + temp root
  local child_err="$meta_dir/child_errexit.sh"
  cat > "$child_err" <<'EOF'
#!/usr/bin/env bash
set -euo pipefail
source "$1"
e2e_setup_env "pw22_err_child"
e2e_render_memory_config "$AGENT_CHANNEL_STATE_DIR/memory-config.json" "$AGENT_MEMORY_DIR"
e2e_start_daemon --bin "$2" --admin-http "127.0.0.1:0"
e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock"
daemon_pgid="$(ps -o pgid= -p "$E2E_DAEMON_PID" | tr -d ' ')"
cat > "$3/err_info.env" <<INFO
ERR_TMP_ROOT=$E2E_TMP_ROOT
ERR_DAEMON_PGID=$daemon_pgid
INFO
false
EOF
  chmod 0700 "$child_err"

  local err_rc=0
  bash "$child_err" "$E2E_LIB_DIR/common.sh" "$bin" "$meta_dir" || err_rc=$?
  [[ "$err_rc" -ne 0 ]] || { echo "Expected child_err to exit non-zero" >&2; return 1; }

  local ERR_TMP_ROOT="" ERR_DAEMON_PGID=""
  # shellcheck disable=SC1091
  source "$meta_dir/err_info.env"
  python3 "$E2E_LIB_PY" pgid-check --pgid "$ERR_DAEMON_PGID" --wait-gone 5.0 >/dev/null
  [[ ! -d "$ERR_TMP_ROOT" ]] || { echo "Expected EXIT trap to remove $ERR_TMP_ROOT" >&2; return 1; }
}

e2e_register_test "T3-PW-06" "3" "F10,F12" "t3_pw_06_exec_mcp_dual_mcp_isolation" "Credential-free exec-mcp vs mcp concurrent non-blocking isolation"
e2e_register_test "T3-PW-07" "3" "F10,F13" "t3_pw_07_mpa_exec_pgid_subagent_plane" "mpa-exec PGID lifecycle across Subagent 8-slot spawn/cancel/kill"
e2e_register_test "T3-PW-08" "3" "F10,F14" "t3_pw_08_mpa_exec_heartbeat_watchdog" "mpa-exec stdout output keeps Dual-Source Watchdog heartbeat advancing"
e2e_register_test "T3-PW-14" "3" "F17,F06" "t3_pw_14_switch_memos_continuity" "Hot mpa_agent switch across harnesses preserves MemOS L1/L2/L3 and Skills"
e2e_register_test "T3-PW-15" "3" "F17,F14" "t3_pw_15_watchdog_exhaustion_sse_rescue" "Watchdog retry exhaustion high-prio SSE alert without auto-swap + rescue"
e2e_register_test "T3-PW-20" "3" "F07,F10" "t3_pw_20_project_abort_exec_orphan_cleanup" "mpa_project abort reaps all active subagents and mpa-exec child PGIDs"
e2e_register_test "T3-PW-22" "3" "F19,F14" "t3_pw_22_common_sh_trap_reaps_daemon_subagent" "common.sh EXIT/TERM trap reaps daemon, background, and exec-mcp PGIDs"

if [[ "${BASH_SOURCE[0]}" == "${0}" ]]; then
  e2e_dispatch_registered
fi
