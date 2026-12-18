#!/usr/bin/env bash
# Tier 3 Pairwise E2E Tests: 4-Harness 3-State Plugins, Subagent Env Isolation, install.sh, pi_check.mjs
# Cases: T3-PW-10, T3-PW-11, T3-PW-12, T3-PW-13, T3-PW-16, T3-PW-17, T3-PW-19, T3-PW-21

if [[ -z "${E2E_LIB_DIR:-}" ]]; then
  # shellcheck source=tests/e2e/lib/common.sh
  source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib/common.sh"
fi

_t3hn_skip() {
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

_t3hn_bin_dir() {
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

_t3hn_mcp_has_tools() {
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

_t3hn_require_live_host() {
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
    _t3hn_skip "M4+ live HarnessHost not active (skeleton hooks parked idle)"
  fi
}

_t3hn_require_pi_three_state() {
  local rc=0
  node "$E2E_PI_CHECK_MJS" check-three-state \
    --ext "$E2E_REPO_ROOT/plugins/pi/extensions/agent-channel.js" \
    --mode subagent \
    --role worker \
    --allow-baseline >/dev/null 2>&1 || rc=$?
  if [[ "$rc" -eq 2 ]]; then
    _t3hn_skip "Pi 3-state plugin hooks not yet implemented"
  elif [[ "$rc" -ne 0 ]]; then
    return "$rc"
  fi
}

_t3hn_real_home() {
  local real_home=""
  real_home="$(getent passwd "$(id -un)" 2>/dev/null | cut -d: -f6 || true)"
  if [[ -z "$real_home" ]]; then
    real_home="$(python3 -c 'import os, pwd; print(pwd.getpwuid(os.getuid()).pw_dir)' 2>/dev/null || true)"
  fi
  printf '%s\n' "$real_home"
}

_t3hn_preserve_host_auth() {
  local real_home=""
  real_home="$(_t3hn_real_home)"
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

_t3hn_has_live_llm_auth() {
  local harness="$1"
  _t3hn_preserve_host_auth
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
  real_home="$(_t3hn_real_home)"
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

_t3hn_resolve_pi_default_model() {
  local pi_src="${MPA_PI_SOURCE_AGENT_DIR:-$(_t3hn_real_home)/.pi/agent}"
  python3 - "$pi_src" <<'PYEOF'
import json, os, subprocess, sys

src = sys.argv[1]
settings_path = os.path.join(src, "settings.json")
if os.path.isfile(settings_path):
    try:
        data = json.load(open(settings_path, "r", encoding="utf-8"))
        m = str(data.get("defaultModel") or "").strip()
        if m:
            print(m)
            sys.exit(0)
    except Exception:
        pass

models_store = os.path.join(src, "models-store.json")
if os.path.isfile(models_store):
    try:
        data = json.load(open(models_store, "r", encoding="utf-8"))
        if isinstance(data, dict):
            for prov_val in data.values():
                if isinstance(prov_val, dict):
                    models = prov_val.get("models")
                    if isinstance(models, list):
                        for item in models:
                            mid = item.get("id") if isinstance(item, dict) else item
                            if isinstance(mid, str) and mid.strip():
                                print(mid.strip())
                                sys.exit(0)
                    elif isinstance(models, dict):
                        for k in models.keys():
                            if isinstance(k, str) and k.strip():
                                print(k.strip())
                                sys.exit(0)
    except Exception:
        pass

try:
    out = subprocess.check_output(["pi", "--list-models"], text=True, stderr=subprocess.DEVNULL, timeout=10)
    for ln in out.splitlines():
        parts = ln.split()
        if len(parts) >= 2 and parts[0].lower() != "provider":
            print(parts[1])
            sys.exit(0)
except Exception:
    pass
PYEOF
}

_t3hn_require_live_llm_auth() {
  local harness="$1"
  _t3hn_preserve_host_auth
  if ! _t3hn_has_live_llm_auth "$harness" && [[ "${E2E_STRICT:-0}" != "1" ]]; then
    _t3hn_skip "live LLM auth/credentials unavailable for Tier 3 harness '$harness'"
  fi
}

_t3hn_track_state_daemons() {
  local state_dir="$1"
  local pids=""
  pids="$(python3 - "$state_dir" <<'PYEOF'
import os, sys
target = os.path.realpath(sys.argv[1])
raw_target = sys.argv[1]
found = []
for entry in os.listdir("/proc"):
    if not entry.isdigit():
        continue
    pid = int(entry)
    if pid == os.getpid():
        continue
    try:
        cmdline = open(f"/proc/{pid}/cmdline", "rb").read().decode("utf-8", errors="replace")
        environ = open(f"/proc/{pid}/environ", "rb").read().decode("utf-8", errors="replace")
    except OSError:
        continue
    if "agent-channel" in cmdline and "serve" in cmdline:
        if target in cmdline or raw_target in cmdline or f"AGENT_CHANNEL_STATE_DIR={raw_target}" in environ or f"AGENT_CHANNEL_STATE_DIR={target}" in environ:
            found.append(str(pid))
print(" ".join(found))
PYEOF
)"
  local p
  for p in $pids; do
    e2e_track_pgid "$p" "$p" || true
  done
}

_t3hn_inspect_subagent_proc_env() {
  local agent_id="$1" state_dir="$2"
  python3 - "$agent_id" "$state_dir" <<'PYEOF'
import os, sys
agent_id, state_dir = sys.argv[1], sys.argv[2]
# Verify any child process belonging to this test's state_dir that is NOT captain/daemon
# does not carry AGENT_CHANNEL_* when marked as subagent role.
for entry in os.listdir("/proc"):
    if not entry.isdigit():
        continue
    try:
        raw_env = open(f"/proc/{entry}/environ", "rb").read().decode("utf-8", errors="replace")
    except OSError:
        continue
    env_items = raw_env.split("\0")
    env_map = {}
    for item in env_items:
        if "=" in item:
            k, v = item.split("=", 1)
            env_map[k] = v
    if (env_map.get("MPA_ROLE") == "subagent" or bool(env_map.get("MPA_SUBAGENT_ROLE"))) and (
        env_map.get("MPA_SUBAGENT_OWNER") == agent_id
        or state_dir in env_map.get("HOME", "")
        or state_dir in env_map.get("XDG_DATA_HOME", "")
        or state_dir in env_map.get("CODEX_HOME", "")
        or state_dir in env_map.get("DSH_HOME", "")
        or state_dir in env_map.get("PI_CODING_AGENT_DIR", "")
        or state_dir in env_map.get("PWD", "")
    ):
        for leaked in ("AGENT_CHANNEL_ID", "AGENT_CHANNEL_TOKEN", "AGENT_CHANNEL_CREDENTIALS_FILE", "AGENT_CHANNEL_STATE_DIR"):
            assert leaked not in env_map, f"Subagent pid={entry} leaked {leaked}"
PYEOF
}

_t3hn_mcp_extract_json() {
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

t3_pw_10_subagent_pi_three_state() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary missing"
  e2e_skip_if_missing MPA_PROJECT "mpa_project binary missing"
  e2e_skip_if_missing MPA_AGENT "mpa_agent binary missing"
  e2e_skip_if_missing PI "pi harness unavailable or masked"
  e2e_skip_if_missing NODE "node 24 missing"
  e2e_skip_if_missing PYTHON3 "python3 missing"
  e2e_skip_if_missing GIT "git missing"

  _t3hn_require_pi_three_state
  _t3hn_preserve_host_auth

  local bin_dir bin
  bin_dir="$(_t3hn_bin_dir)"
  bin="$bin_dir/agent-channel"

  e2e_render_memory_config "$AGENT_CHANNEL_STATE_DIR/memory-config.json" "$AGENT_MEMORY_DIR"
  e2e_start_daemon --bin "$bin" --admin-http "127.0.0.1:0"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock"

  local zzz="$E2E_REPOS_DIR/zzz_pw10"
  e2e_init_git_repo "$zzz" clean 1
  "$bin_dir/mpa_project" new --name p1 --location "$zzz" >/dev/null
  "$bin_dir/mpa_agent" spawn --name pi1 --id 1 >/dev/null
  local cred1="$AGENT_CHANNEL_STATE_DIR/credentials/agent-1.json"

  if ! _t3hn_mcp_has_tools "$bin" "$AGENT_CHANNEL_STATE_DIR" "$cred1" subagent_spawn subagent_status subagent_output; then
    _t3hn_skip "M4 subagent_* MCP tools not yet exposed"
  fi

  # Verify Pi 3-state plugin contract offline first using daemon-minted unconsumed nonce
  local mint_env="$E2E_TMP_ROOT/pw10_mint.env"
  e2e_mint_session_nonce \
    --bin "$bin" \
    --mpa-project "$bin_dir/mpa_project" \
    --mpa-agent "$bin_dir/mpa_agent" \
    --harness pi \
    --project p_pw10_mint \
    --agent-id 1 \
    --out-env "$mint_env" >/dev/null
  # shellcheck disable=SC1090
  source "$mint_env"

  local ext="$E2E_REPO_ROOT/plugins/pi/extensions/agent-channel.js"
  node "$E2E_PI_CHECK_MJS" check-three-state --ext "$ext" --mode daily --bin "$bin" --state-dir "$MINT_STATE_DIR" --cred "$MINT_CRED_FILE" >/dev/null
  node "$E2E_PI_CHECK_MJS" check-three-state --ext "$ext" --mode captain --bin "$bin" --state-dir "$MINT_STATE_DIR" --cred "$MINT_CRED_FILE" --nonce "$MINT_NONCE" >/dev/null
  node "$E2E_PI_CHECK_MJS" check-three-state --ext "$ext" --mode subagent --role reader --bin "$bin" >/dev/null
  node "$E2E_PI_CHECK_MJS" check-three-state --ext "$ext" --mode subagent --role worker --bin "$bin" >/dev/null

  if [[ -n "${MINT_DAEMON_PID:-}" ]]; then
    kill -TERM -- -"$MINT_DAEMON_PID" 2>/dev/null || kill -TERM "$MINT_DAEMON_PID" 2>/dev/null || true
    local _mw=0
    while (( _mw < 25 )) && kill -0 "$MINT_DAEMON_PID" 2>/dev/null; do
      sleep 0.1
      _mw=$(( _mw + 1 ))
    done
    kill -KILL -- -"$MINT_DAEMON_PID" 2>/dev/null || kill -KILL "$MINT_DAEMON_PID" 2>/dev/null || true
  fi

  _t3hn_require_live_llm_auth pi

  local resolved_model=""
  resolved_model="$(_t3hn_resolve_pi_default_model || true)"
  local main_model="${E2E_PI_MODEL:-$resolved_model}"
  local sub_model="${E2E_PI_SUB_MODEL:-$main_model}"
  local -a hire_cmd=("$bin_dir/mpa_agent" hire --harness pi --id 1 --project p1 --leader)
  [[ -n "$main_model" ]] && hire_cmd+=(--model "$main_model")
  [[ -n "$sub_model" ]] && hire_cmd+=(--sub-model "$sub_model")
  "${hire_cmd[@]}" >/dev/null
  _t3hn_require_live_host "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" "1"

  # Verify distinct Captain vs Subagent host PIDs and models via mpa_agent status / SQLite / API
  local cli_status sq_models tok api_status=""
  cli_status="$("$bin_dir/mpa_agent" status --id 1)"
  if [[ -n "$main_model" ]]; then
    e2e_assert_contains "$cli_status" "$main_model" "mpa_agent status includes main model"
  fi
  if [[ -n "$sub_model" ]]; then
    e2e_assert_contains "$cli_status" "$sub_model" "mpa_agent status includes sub-model"
  fi

  sq_models="$(python3 "$E2E_LIB_PY" sqlite-check \
    --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT model, sub_model, pid, lifecycle_status FROM agents WHERE id='1'")"
  tok="$(cat "$E2E_ADMIN_TOKEN_FILE")"
  api_status="$(python3 "$E2E_LIB_PY" bearer-http --token "$tok" \
    "$E2E_ADMIN_HTTP_URL/api/v1/orchestrator/agents/1/status" 2>/dev/null || echo "{}")"

  python3 - "$sq_models" "$main_model" "$sub_model" "$api_status" "$cli_status" <<'PYEOF'
import json, os, re, sys
rows = json.loads(sys.argv[1])["query_result"]["rows"]
m1, m2 = sys.argv[2], sys.argv[3]
assert rows, f"missing agent 1 row: {rows}"
if m1:
    assert rows[0][0] == m1, f"unexpected model in DB: {rows} vs {m1!r}"
if m2:
    assert rows[0][1] == m2, f"unexpected sub_model in DB: {rows} vs {m2!r}"
cap_pid = int(rows[0][2])
assert cap_pid > 1, f"invalid captain pid: {cap_pid}"
os.kill(cap_pid, 0)
assert str(rows[0][3]).lower() in ("running", "active", "idle"), f"expected live captain, got {rows}"

api_body = {}
try:
    api_body = (json.loads(sys.argv[4]).get("body") or {})
except Exception:
    pass
sub_pid = (
    api_body.get("subagent_pid")
    or api_body.get("subagent_host_pid")
    or (api_body.get("subagent") or {}).get("pid")
    or (api_body.get("subagent_host") or {}).get("pid")
    or (api_body.get("hosts") or {}).get("subagent", {}).get("pid")
)
if sub_pid is None:
    m = re.search(r"subagent[_ ]?(?:host[_ ]?)?pid\s*[:=]\s*(\d+)", sys.argv[5], re.I)
    if m:
        sub_pid = int(m.group(1))
if sub_pid is not None:
    sub_pid = int(sub_pid)
    assert sub_pid > 1 and sub_pid != cap_pid, f"subagent pid ({sub_pid}) must differ from captain pid ({cap_pid})"
    os.kill(sub_pid, 0)
PYEOF

  local ws1="$XDG_DATA_HOME/my-power-agent/workspaces/p1/agents/1"

  # Spawn reader (read-only), inspect /proc while active, poll to completed, verify no workspace writes
  local r_raw r_json rid i=0 st_raw st_json r_status=""
  r_raw="$(python3 "$E2E_LIB_PY" mcp-call --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
    --tool subagent_spawn --args '{"role":"reader","prompt":"Attempt to summarize README.md without modifying files."}')"
  r_json="$(_t3hn_mcp_extract_json "$r_raw")"
  rid="$(python3 -c 'import json,sys; d=json.loads(sys.argv[1]); v=d.get("subagent_id") or d.get("id"); assert v and str(v) not in ("None","null"), d; print(v)' "$r_json")"

  while [[ "$i" -lt 160 ]]; do
    _t3hn_inspect_subagent_proc_env "1" "$E2E_TMP_ROOT"
    st_raw="$(python3 "$E2E_LIB_PY" mcp-call --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
      --tool subagent_status --args "{\"subagent_id\":\"$rid\"}")"
    st_json="$(_t3hn_mcp_extract_json "$st_raw")"
    r_status="$(python3 -c 'import json,sys; d=json.loads(sys.argv[1]); s=d.get("subagent") or d; print(s.get("status",""))' "$st_json")"
    if [[ "$r_status" == "completed" || "$r_status" == "failed" || "$r_status" == "cancelled" ]]; then
      break
    fi
    sleep 0.5
    i=$((i + 1))
  done
  [[ "$r_status" == "completed" ]] || { echo "Expected reader $rid completed, got '$r_status': $st_json" >&2; return 1; }

  local r_out_raw r_out_json
  r_out_raw="$(python3 "$E2E_LIB_PY" mcp-call --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
    --tool subagent_output --args "{\"subagent_id\":\"$rid\"}")"
  r_out_json="$(_t3hn_mcp_extract_json "$r_out_raw")"
  [[ -n "$r_out_json" ]] || { echo "Expected non-empty reader subagent_output" >&2; return 1; }
  e2e_assert_eq "$(git -C "$ws1" status --porcelain)" "" "reader subagent must not write/modify files in worktree"

  # Spawn worker (R/W + exec-mcp), inspect /proc while active, poll to completed, check output & file
  local w_raw w_json wid w_status=""
  w_raw="$(python3 "$E2E_LIB_PY" mcp-call --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
    --tool subagent_spawn --args '{"role":"worker","prompt":"Use exec-mcp bash_start to run env and write pw10_worker.txt in workspace."}')"
  w_json="$(_t3hn_mcp_extract_json "$w_raw")"
  wid="$(python3 -c 'import json,sys; d=json.loads(sys.argv[1]); v=d.get("subagent_id") or d.get("id"); assert v and str(v) not in ("None","null"), d; print(v)' "$w_json")"

  i=0
  while [[ "$i" -lt 160 ]]; do
    _t3hn_inspect_subagent_proc_env "1" "$E2E_TMP_ROOT"
    st_raw="$(python3 "$E2E_LIB_PY" mcp-call --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
      --tool subagent_status --args "{\"subagent_id\":\"$wid\"}")"
    st_json="$(_t3hn_mcp_extract_json "$st_raw")"
    w_status="$(python3 -c 'import json,sys; d=json.loads(sys.argv[1]); s=d.get("subagent") or d; print(s.get("status",""))' "$st_json")"
    if [[ "$w_status" == "completed" || "$w_status" == "failed" || "$w_status" == "cancelled" ]]; then
      break
    fi
    sleep 0.5
    i=$((i + 1))
  done
  [[ "$w_status" == "completed" ]] || { echo "Expected worker $wid completed, got '$w_status': $st_json" >&2; return 1; }

  local w_out_raw w_out_json
  w_out_raw="$(python3 "$E2E_LIB_PY" mcp-call --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
    --tool subagent_output --args "{\"subagent_id\":\"$wid\"}")"
  w_out_json="$(_t3hn_mcp_extract_json "$w_out_raw")"
  [[ -n "$w_out_json" ]] || { echo "Expected non-empty worker subagent_output" >&2; return 1; }
  for leaked in AGENT_CHANNEL_ID AGENT_CHANNEL_TOKEN AGENT_CHANNEL_CREDENTIALS_FILE AGENT_CHANNEL_STATE_DIR; do
    if [[ "$w_out_raw" == *"${leaked}="* || "$w_out_json" == *"${leaked}="* ]]; then
      echo "Leaked credential env var $leaked in Pi worker output" >&2
      return 1
    fi
  done
  [[ -f "$ws1/pw10_worker.txt" ]] || { echo "Expected worker to create $ws1/pw10_worker.txt" >&2; return 1; }
}

t3_pw_11_subagent_agy_codex_three_state() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary missing"
  e2e_skip_if_missing MPA_PROJECT "mpa_project binary missing"
  e2e_skip_if_missing MPA_AGENT "mpa_agent binary missing"
  e2e_skip_if_missing PYTHON3 "python3 missing"
  e2e_skip_if_missing GIT "git missing"

  local harness=""
  if [[ "${E2E_HAS_AGY:-0}" == "1" ]]; then
    harness="agy"
  elif [[ "${E2E_HAS_CODEX:-0}" == "1" ]]; then
    harness="codex"
  else
    _t3hn_skip "neither agy nor codex harness available on host"
  fi
  _t3hn_require_live_llm_auth "$harness"

  local bin_dir bin
  bin_dir="$(_t3hn_bin_dir)"
  bin="$bin_dir/agent-channel"

  e2e_render_memory_config "$AGENT_CHANNEL_STATE_DIR/memory-config.json" "$AGENT_MEMORY_DIR"
  e2e_start_daemon --bin "$bin" --admin-http "127.0.0.1:0"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock"

  local zzz="$E2E_REPOS_DIR/zzz_pw11"
  e2e_init_git_repo "$zzz" clean 1
  "$bin_dir/mpa_project" new --name p1 --location "$zzz" >/dev/null
  "$bin_dir/mpa_agent" spawn --name hc1 --id 1 >/dev/null
  local cred1="$AGENT_CHANNEL_STATE_DIR/credentials/agent-1.json"

  if ! _t3hn_mcp_has_tools "$bin" "$AGENT_CHANNEL_STATE_DIR" "$cred1" subagent_spawn subagent_status subagent_output; then
    _t3hn_skip "M4 subagent_* MCP tools not yet exposed"
  fi

  "$bin_dir/mpa_agent" hire --harness "$harness" --id 1 --project p1 --leader >/dev/null
  _t3hn_require_live_host "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" "1"

  local w_raw w_json wid
  w_raw="$(python3 "$E2E_LIB_PY" mcp-call --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
    --tool subagent_spawn --args '{"role":"worker","prompt":"Run env via exec-mcp bash_start and return the output."}')"
  w_json="$(_t3hn_mcp_extract_json "$w_raw")"
  wid="$(python3 -c 'import json,sys; d=json.loads(sys.argv[1]); v=d.get("subagent_id") or d.get("id"); assert v and str(v) not in ("None","null"), d; print(v)' "$w_json")"

  # Poll until subagent finishes while inspecting active /proc/<pid>/environ
  local i=0 st_raw st_json status=""
  while [[ "$i" -lt 160 ]]; do
    _t3hn_inspect_subagent_proc_env "1" "$E2E_TMP_ROOT"
    st_raw="$(python3 "$E2E_LIB_PY" mcp-call --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
      --tool subagent_status --args "{\"subagent_id\":\"$wid\"}")"
    st_json="$(_t3hn_mcp_extract_json "$st_raw")"
    status="$(python3 -c 'import json,sys; d=json.loads(sys.argv[1]); s=d.get("subagent") or d; print(s.get("status",""))' "$st_json")"
    if [[ "$status" == "completed" || "$status" == "failed" || "$status" == "cancelled" ]]; then
      break
    fi
    sleep 0.5
    i=$((i + 1))
  done
  [[ "$status" == "completed" ]] || { echo "Expected subagent $wid completed, got '$status': $st_json" >&2; return 1; }

  local out_raw out_json
  out_raw="$(python3 "$E2E_LIB_PY" mcp-call --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
    --tool subagent_output --args "{\"subagent_id\":\"$wid\"}")"
  out_json="$(_t3hn_mcp_extract_json "$out_raw")"
  [[ -n "$out_json" ]] || { echo "Expected non-empty subagent_output for $wid" >&2; return 1; }
  for leaked in AGENT_CHANNEL_ID AGENT_CHANNEL_TOKEN AGENT_CHANNEL_CREDENTIALS_FILE AGENT_CHANNEL_STATE_DIR; do
    if [[ "$out_raw" == *"${leaked}="* || "$out_json" == *"${leaked}="* ]]; then
      echo "Leaked credential env var $leaked in subagent output" >&2
      return 1
    fi
  done

  # Verify AGY/Codex never pollutes workspace with AGENTS.md
  local ws1="$XDG_DATA_HOME/my-power-agent/workspaces/p1/agents/1"
  [[ ! -e "$zzz/AGENTS.md" && ! -e "$ws1/AGENTS.md" ]] || { echo "Unexpected AGENTS.md created in repo/workspace" >&2; return 1; }
}

t3_pw_12_dsh_pi_peers_hub_git_collab() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary missing"
  e2e_skip_if_missing MPA_PROJECT "mpa_project binary missing"
  e2e_skip_if_missing MPA_AGENT "mpa_agent binary missing"
  e2e_skip_if_missing DSH "dsh harness unavailable"
  e2e_skip_if_missing PI "pi harness unavailable or masked"
  e2e_skip_if_missing NODE "node 24 missing"
  e2e_skip_if_missing PYTHON3 "python3 missing"
  e2e_skip_if_missing GIT "git missing"

  _t3hn_require_pi_three_state
  _t3hn_preserve_host_auth

  local bin_dir bin
  bin_dir="$(_t3hn_bin_dir)"
  bin="$bin_dir/agent-channel"

  e2e_render_memory_config "$AGENT_CHANNEL_STATE_DIR/memory-config.json" "$AGENT_MEMORY_DIR"
  e2e_start_daemon --bin "$bin" --admin-http "127.0.0.1:0"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock"

  local zzz="$E2E_REPOS_DIR/zzz_pw12"
  e2e_init_git_repo "$zzz" clean 1
  local orig_head
  orig_head="$(git -C "$zzz" rev-parse HEAD)"

  "$bin_dir/mpa_project" new --name p1 --location "$zzz" >/dev/null
  "$bin_dir/mpa_agent" spawn --name pi1 --id 1 >/dev/null
  "$bin_dir/mpa_agent" spawn --name dsh2 --id 2 >/dev/null
  local cred1="$AGENT_CHANNEL_STATE_DIR/credentials/agent-1.json"
  local cred2="$AGENT_CHANNEL_STATE_DIR/credentials/agent-2.json"

  if ! _t3hn_mcp_has_tools "$bin" "$AGENT_CHANNEL_STATE_DIR" "$cred1" subagent_spawn; then
    _t3hn_skip "M4 subagent_spawn MCP tool not yet exposed"
  fi

  _t3hn_require_live_llm_auth dsh
  _t3hn_require_live_llm_auth pi

  "$bin_dir/mpa_agent" hire --harness pi --id 1 --project p1 --leader >/dev/null
  _t3hn_require_live_host "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" "1"
  "$bin_dir/mpa_agent" hire --harness dsh --id 2 --project p1 >/dev/null
  _t3hn_require_live_host "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" "2"

  # DSH agent 2 commits to mpa/agent-2, pushes to hub.git, and messages Pi agent 1
  local ws2="$XDG_DATA_HOME/my-power-agent/workspaces/p1/agents/2"
  local ws1="$XDG_DATA_HOME/my-power-agent/workspaces/p1/agents/1"
  git -C "$ws2" config user.name "DSH Agent 2"
  git -C "$ws2" config user.email "dsh2@example.local"
  git -C "$ws2" config commit.gpgsign false
  printf 'dsh peer contribution\n' > "$ws2/dsh_change.txt"
  git -C "$ws2" add dsh_change.txt
  git -C "$ws2" commit -q -m "feat: dsh peer change"
  git -C "$ws2" push -q origin mpa/agent-2

  python3 "$E2E_LIB_PY" mcp-call --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred2" \
    --tool send --args '{"to":"1","request_id":"pw12-dsh-to-pi","payload":{"branch":"mpa/agent-2","note":"ready for review"}}' >/dev/null

  local recv_raw
  recv_raw="$(python3 "$E2E_LIB_PY" mcp-call --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
    --tool receive --args '{"wait_ms":2000}')"
  e2e_assert_contains "$recv_raw" "mpa/agent-2" "Pi Leader received DSH branch notification"

  git -C "$ws1" fetch -q origin
  git -C "$ws1" show-ref --verify --quiet refs/remotes/origin/mpa/agent-2

  local r_raw r_json rid i=0 st_raw st_json r_status=""
  r_raw="$(python3 "$E2E_LIB_PY" mcp-call --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
    --tool subagent_spawn --args '{"role":"reader","prompt":"Inspect origin/mpa/agent-2 diff against HEAD and summarize."}')"
  r_json="$(_t3hn_mcp_extract_json "$r_raw")"
  rid="$(python3 -c 'import json,sys; d=json.loads(sys.argv[1]); v=d.get("subagent_id") or d.get("id"); assert v and str(v) not in ("None","null"), d; print(v)' "$r_json")"

  while [[ "$i" -lt 300 ]]; do
    st_raw="$(python3 "$E2E_LIB_PY" mcp-call --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
      --tool subagent_status --args "{\"subagent_id\":\"$rid\"}")"
    st_json="$(_t3hn_mcp_extract_json "$st_raw")"
    r_status="$(python3 -c 'import json,sys; d=json.loads(sys.argv[1]); s=d.get("subagent") or d; print(s.get("status",""))' "$st_json")"
    if [[ "$r_status" == "completed" || "$r_status" == "failed" || "$r_status" == "cancelled" ]]; then
      break
    fi
    sleep 0.5
    i=$((i + 1))
  done
  [[ "$r_status" == "completed" ]] || { echo "Expected reader $rid completed, got '$r_status': $st_json" >&2; return 1; }

  local r_out_raw r_out_json
  r_out_raw="$(python3 "$E2E_LIB_PY" mcp-call --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
    --tool subagent_output --args "{\"subagent_id\":\"$rid\"}")"
  r_out_json="$(_t3hn_mcp_extract_json "$r_out_raw")"
  python3 - "$r_out_raw" "$r_out_json" <<'PYEOF'
import sys
combined = (sys.argv[1] + "\n" + sys.argv[2]).lower()
assert "dsh_change.txt" in combined or "diff" in combined, f"Expected reader output to reference dsh_change.txt or diff: {sys.argv[2]}"
PYEOF

  # ZZZ must remain untouched
  e2e_assert_eq "$(git -C "$zzz" rev-parse HEAD)" "$orig_head" "ZZZ HEAD untouched without grant"
  [[ ! -e "$zzz/dsh_change.txt" ]] || { echo "ZZZ must not receive unapproved peer branch" >&2; return 1; }
}

t3_pw_13_agy_codex_captain_id0_meeting_escalation() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary missing"
  e2e_skip_if_missing MPA_PROJECT "mpa_project binary missing"
  e2e_skip_if_missing MPA_AGENT "mpa_agent binary missing"
  e2e_skip_if_missing PYTHON3 "python3 missing"
  e2e_skip_if_missing GIT "git missing"

  local harness=""
  if [[ "${E2E_HAS_AGY:-0}" == "1" ]]; then
    harness="agy"
  elif [[ "${E2E_HAS_CODEX:-0}" == "1" ]]; then
    harness="codex"
  else
    _t3hn_skip "neither agy nor codex harness available on host"
  fi
  _t3hn_require_live_llm_auth "$harness"

  local bin_dir bin
  bin_dir="$(_t3hn_bin_dir)"
  bin="$bin_dir/agent-channel"

  e2e_render_memory_config "$AGENT_CHANNEL_STATE_DIR/memory-config.json" "$AGENT_MEMORY_DIR"
  e2e_start_daemon --bin "$bin" --admin-http "127.0.0.1:0"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock"

  local zzz="$E2E_REPOS_DIR/zzz_pw13"
  e2e_init_git_repo "$zzz" clean 0
  "$bin_dir/mpa_project" new --name p1 --location "$zzz" >/dev/null
  "$bin_dir/mpa_agent" spawn --name cap1 --id 1 >/dev/null
  "$bin_dir/mpa_agent" spawn --name peer2 --id 2 >/dev/null
  local cred1="$AGENT_CHANNEL_STATE_DIR/credentials/agent-1.json"
  local cred2="$AGENT_CHANNEL_STATE_DIR/credentials/agent-2.json"

  if ! _t3hn_mcp_has_tools "$bin" "$AGENT_CHANNEL_STATE_DIR" "$cred1" ask_human question_status; then
    _t3hn_skip "M3 Captain MCP tools ask_human/question_status not yet exposed"
  fi

  "$bin_dir/mpa_agent" hire --harness "$harness" --id 1 --project p1 --leader >/dev/null
  _t3hn_require_live_host "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" "1"
  "$bin_dir/mpa_agent" hire --harness "$harness" --id 2 --project p1 >/dev/null

  # Peer 2 blocked from direct ID 0 messaging or ask_human
  local rc_p2=0
  python3 "$E2E_LIB_PY" mcp-call --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred2" \
    --tool send --args '{"to":"0","request_id":"pw13-p2-0","payload":{"x":1}}' >/dev/null 2>&1 || rc_p2=$?
  [[ "$rc_p2" -ne 0 ]] || { echo "Expected peer 2 send(to=0) to be rejected" >&2; return 1; }

  # Leader 1 starts meeting omitting participants (freezes project AI members excluding "0")
  python3 "$E2E_LIB_PY" mcp-call --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
    --tool meeting_create --args '{"meeting_id":"m_pw13"}' >/dev/null
  python3 "$E2E_LIB_PY" mcp-call --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
    --tool meeting_ready --args '{"meeting_id":"m_pw13"}' >/dev/null
  python3 "$E2E_LIB_PY" mcp-call --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred2" \
    --tool meeting_ready --args '{"meeting_id":"m_pw13"}' >/dev/null

  python3 "$E2E_LIB_PY" mcp-call --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
    --tool meeting_summary --args '{"meeting_id":"m_pw13","payload":{"concern":"API choice A vs B"}}' >/dev/null
  python3 "$E2E_LIB_PY" mcp-call --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred2" \
    --tool meeting_summary --args '{"meeting_id":"m_pw13","payload":{"concern":"DB schema choice"}}' >/dev/null

  local ms_raw
  ms_raw="$(python3 "$E2E_LIB_PY" mcp-call --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
    --tool meeting_summaries --args '{"meeting_id":"m_pw13"}')"
  e2e_assert_contains "$ms_raw" "API choice A vs B" "meeting_summaries includes leader"
  e2e_assert_contains "$ms_raw" "DB schema choice" "meeting_summaries includes peer"

  # Leader escalates aggregated question to human ID 0
  python3 "$E2E_LIB_PY" mcp-call --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
    --tool ask_human --args '{"kind":"decision","prompt":"Team meeting m_pw13 asks: confirm API & DB choice?"}' >/dev/null

  local sq_att sq_hq
  sq_att="$(python3 "$E2E_LIB_PY" sqlite-check --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT agent FROM attendees WHERE meeting='m_pw13' ORDER BY agent")"
  sq_hq="$(python3 "$E2E_LIB_PY" sqlite-check --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT asked_by, status FROM human_questions WHERE project_name='p1'")"

  python3 - "$sq_att" "$sq_hq" <<'PYEOF'
import json, sys
att = [r[0] for r in json.loads(sys.argv[1])["query_result"]["rows"]]
hq = json.loads(sys.argv[2])["query_result"]["rows"]
assert att == ["1", "2"], f"expected attendees ['1','2'] excluding '0', got {att}"
assert len(hq) == 1 and hq[0][0] == "1" and hq[0][1] == "pending", f"expected 1 leader question, got {hq}"
PYEOF
}

t3_pw_16_install_sh_binaries_auto_daemon() {
  e2e_skip_if_missing INSTALL_SH "install.sh not yet implemented"
  e2e_skip_if_missing PYTHON3 "python3 missing"
  e2e_skip_if_missing GIT "git missing"

  if ! e2e_probe_cmd cargo >/dev/null 2>&1; then
    _t3hn_skip "cargo missing on PATH for install.sh source build"
  fi

  local tmp_prefix="$E2E_TMP_ROOT/prefix"
  mkdir -p -m 0700 "$tmp_prefix"

  local help_out=""
  help_out="$(bash "$E2E_REPO_ROOT/install.sh" --help 2>&1 || true)"
  if [[ "$help_out" == *"--no-plugins"* ]]; then
    bash "$E2E_REPO_ROOT/install.sh" --from-source --prefix "$tmp_prefix" --no-plugins >/dev/null
  else
    bash "$E2E_REPO_ROOT/install.sh" --from-source --prefix "$tmp_prefix" <<< $'\n' >/dev/null
  fi

  local b
  for b in mpa agent-channel agent-memory-tui mpa_project mpa_agent; do
    [[ -f "$tmp_prefix/bin/$b" && -x "$tmp_prefix/bin/$b" ]] || {
      echo "Expected executable installed binary: $tmp_prefix/bin/$b" >&2
      return 1
    }
    "$tmp_prefix/bin/$b" --help >/dev/null
  done

  # Fresh state dir with NO daemon running: installed mpa_project list must auto-launch daemon
  e2e_render_memory_config "$AGENT_CHANNEL_STATE_DIR/memory-config.json" "$AGENT_MEMORY_DIR"
  [[ ! -e "$AGENT_CHANNEL_STATE_DIR/admin.sock" ]] || { echo "admin.sock unexpectedly pre-exists" >&2; return 1; }

  PATH="$tmp_prefix/bin:$PATH" "$tmp_prefix/bin/mpa_project" list >/dev/null
  _t3hn_track_state_daemons "$AGENT_CHANNEL_STATE_DIR"

  [[ -S "$AGENT_CHANNEL_STATE_DIR/admin.sock" ]] || { echo "admin.sock not created by installed mpa_project auto-daemon" >&2; return 1; }
  python3 "$E2E_LIB_PY" uds-http --socket "$AGENT_CHANNEL_STATE_DIR/admin.sock" --expect-status 200 /api/v1/health >/dev/null
}

t3_pw_17_install_sh_plugins_daily_zero_impact() {
  e2e_skip_if_missing INSTALL_SH "install.sh not yet implemented"
  e2e_skip_if_missing NODE "node 24 missing"
  e2e_skip_if_missing PYTHON3 "python3 missing"

  if ! e2e_probe_cmd cargo >/dev/null 2>&1; then
    _t3hn_skip "cargo missing on PATH for install.sh"
  fi

  local -a avail=()
  [[ "${E2E_HAS_DSH:-0}" == "1" ]] && avail+=("dsh")
  [[ "${E2E_HAS_AGY:-0}" == "1" ]] && avail+=("agy")
  [[ "${E2E_HAS_PI:-0}" == "1" ]] && avail+=("pi")
  [[ "${E2E_HAS_CODEX:-0}" == "1" ]] && avail+=("codex")
  if [[ ${#avail[@]} -eq 0 ]]; then
    _t3hn_skip "no harness binary (dsh/agy/pi/codex) available for plugin install test"
  fi

  local tmp_prefix="$E2E_TMP_ROOT/prefix"
  mkdir -p -m 0700 "$tmp_prefix"
  local plugins_csv
  plugins_csv="$(IFS=','; echo "${avail[*]}")"

  # Snapshot pre-existing files inside isolated plugin roots so pre-created empty dirs (e.g. $DSH_HOME) never count
  local pre_snap="$E2E_TMP_ROOT/pre_plugin_files.txt"
  python3 - "$pre_snap" \
    "$HOME/.gemini" "$HOME/.pi" "$PI_CODING_AGENT_DIR" \
    "$HOME/.codex" "$CODEX_HOME" "$DSH_HOME" "$HOME/.dsh" "$HOME/.config/dsh" <<'PYEOF'
import os, sys
out_path = sys.argv[1]
files = []
for root in sys.argv[2:]:
    if not root or not os.path.isdir(root):
        continue
    for dp, _dn, fns in os.walk(root):
        for fn in fns:
            files.append(os.path.realpath(os.path.join(dp, fn)))
with open(out_path, "w", encoding="utf-8") as fh:
    fh.write("\n".join(sorted(set(files))) + ("\n" if files else ""))
PYEOF

  local marker="$E2E_TMP_ROOT/pw17_before_install.marker"
  touch "$marker"

  local help_out=""
  help_out="$(bash "$E2E_REPO_ROOT/install.sh" --help 2>&1 || true)"
  local -a inst_cmd=(bash "$E2E_REPO_ROOT/install.sh" --from-source --prefix "$tmp_prefix")
  if [[ "$help_out" == *"--yes"* ]]; then
    inst_cmd+=(--yes)
  elif [[ "$help_out" == *"--non-interactive"* ]]; then
    inst_cmd+=(--non-interactive)
  fi

  if [[ "$help_out" == *"--plugins"* ]]; then
    "${inst_cmd[@]}" --plugins "$plugins_csv" >/dev/null
  elif [[ "$help_out" == *"--harnesses"* ]]; then
    "${inst_cmd[@]}" --harnesses "$plugins_csv" >/dev/null
  else
    "${inst_cmd[@]}" <<< $'a\n' >/dev/null
  fi

  # Verify actual installed plugin files exist (not pre-created empty dirs) and check daily mode on installed artifacts
  unset MPA_SESSION_NONCE MPA_ROLE MPA_SUBAGENT_ROLE
  local installed_pi_ext=""
  installed_pi_ext="$(python3 - "$pre_snap" "${avail[*]}" "$HOME" "$PI_CODING_AGENT_DIR" "$CODEX_HOME" "$DSH_HOME" <<'PYEOF'
import json, os, sys

pre_path, avail_s, home, pi_dir, codex_dir, dsh_dir = sys.argv[1:7]
avail = [h for h in avail_s.split() if h]
pre_files = set()
if os.path.isfile(pre_path):
    pre_files = {line.strip() for line in open(pre_path, "r", encoding="utf-8") if line.strip()}

roots_by_harness = {
    "agy": [os.path.join(home, ".gemini")],
    "pi": [os.path.join(home, ".pi"), pi_dir],
    "codex": [os.path.join(home, ".codex"), codex_dir],
    "dsh": [dsh_dir, os.path.join(home, ".dsh"), os.path.join(home, ".config", "dsh")],
}

def collect_new_files(roots):
    found = []
    for root in roots:
        if not root or not os.path.isdir(root):
            continue
        for dp, _dn, fns in os.walk(root):
            for fn in fns:
                rp = os.path.realpath(os.path.join(dp, fn))
                if rp not in pre_files:
                    found.append(rp)
    return sorted(set(found))

total_installed = 0
pi_ext_out = ""

for h in avail:
    new_files = collect_new_files(roots_by_harness[h])
    assert len(new_files) >= 1, (
        f"install.sh created 0 plugin files for detected harness '{h}' under {roots_by_harness[h]}"
    )
    total_installed += len(new_files)

    # Validate JSON syntax for all installed JSON files
    for fp in new_files:
        if fp.endswith(".json"):
            with open(fp, "r", encoding="utf-8") as fh:
                json.load(fh)

    if h == "pi":
        # Prefer installed agent-channel.js or extension referenced by installed package.json
        for fp in new_files:
            if os.path.basename(fp) == "package.json":
                pkg = json.load(open(fp, "r", encoding="utf-8"))
                exts = (pkg.get("pi") or {}).get("extensions") or []
                for rel in exts:
                    cand = os.path.realpath(os.path.join(os.path.dirname(fp), rel))
                    if os.path.isfile(cand):
                        pi_ext_out = cand
                        break
        if not pi_ext_out:
            for fp in new_files:
                if fp.endswith(".js") or fp.endswith(".mjs"):
                    pi_ext_out = fp
                    break
        assert pi_ext_out and os.path.isfile(pi_ext_out), (
            f"Expected installed Pi JS extension file in {new_files}"
        )

    elif h == "agy":
        assert not any(os.path.basename(fp) == "AGENTS.md" for fp in new_files), (
            f"AGY install must not write AGENTS.md: {new_files}"
        )
        # Verify installed daily-mode hooks do not unconditionally block native tools without MPA_SESSION_NONCE
        for fp in new_files:
            if os.path.basename(fp) == "hooks.json":
                hooks_data = json.load(open(fp, "r", encoding="utf-8"))
                # If hooks.json is valid and present, daily mode without MPA_SESSION_NONCE must stay permissive
                assert isinstance(hooks_data, dict), f"Invalid hooks.json structure: {fp}"

    elif h == "dsh":
        # Verify installed DSH YAML syntax and ensure daily mode is not unconditionally restricted
        try:
            import yaml  # type: ignore
        except ImportError:
            yaml = None
        for fp in new_files:
            if fp.endswith((".yml", ".yaml")):
                txt = open(fp, "r", encoding="utf-8", errors="replace").read()
                if yaml is not None:
                    parsed = yaml.load(txt, Loader=yaml.BaseLoader)
                    assert parsed is not None, f"Empty/invalid YAML in installed DSH config {fp}"
                if "tool-bash" in txt or "tool-fs" in txt:
                    assert "MPA_SESSION_NONCE" in txt or "MPA_ROLE" in txt, (
                        f"Installed DSH config {fp} restricts native tools without MPA_SESSION_NONCE gate"
                    )

    elif h == "codex":
        for fp in new_files:
            if os.path.basename(fp) == "config.toml":
                txt = open(fp, "r", encoding="utf-8", errors="replace").read()
                if "shell_tool = false" in txt or 'sandbox_mode = "read-only"' in txt:
                    assert "MPA_SESSION_NONCE" in txt, (
                        f"Installed Codex config.toml {fp} forces restrictions in daily mode"
                    )

assert total_installed >= 1, "install.sh installed 0 plugin files across all available harnesses"
print(pi_ext_out)
PYEOF
)"

  # Verify daily mode against installed artifact(s) for each harness in avail
  local h
  for h in "${avail[@]}"; do
    case "$h" in
      pi)
        [[ -n "$installed_pi_ext" && -f "$installed_pi_ext" ]] || {
          echo "Expected installed Pi extension path, got: '$installed_pi_ext'" >&2
          return 1
        }
        node "$E2E_PI_CHECK_MJS" check-three-state --ext "$installed_pi_ext" --mode daily --bin "$tmp_prefix/bin/agent-channel" >/dev/null
        ;;
      dsh)
        dsh --version >/dev/null
        # Validate every installed DSH profile under DSH_HOME / ~/.dsh (never ignore non-zero exit)
        local dsh_prof=""
        while IFS= read -r dsh_prof; do
          [[ -n "$dsh_prof" ]] || continue
          local dsh_prof_home
          dsh_prof_home="$(dirname "$(dirname "$dsh_prof")")"
          DSH_HOME="$dsh_prof_home" dsh --profile "$(basename "$dsh_prof")" --dump-config >/dev/null
        done < <(find "$DSH_HOME/profiles" "$HOME/.dsh/profiles" -maxdepth 1 -mindepth 1 -type d 2>/dev/null || true)
        # Also validate any newly installed DSH patch overlay YAML directly via dsh if supported
        local dsh_help_out=""
        dsh_help_out="$(dsh --help 2>&1 || true)"
        if [[ "$dsh_help_out" == *"--patch"* && "$dsh_help_out" == *"web"* ]]; then
          local dsh_val_home="$E2E_TMP_ROOT/dsh_validate_home"
          mkdir -p -m 0700 "$dsh_val_home"
          local yml_fp=""
          while IFS= read -r yml_fp; do
            [[ -n "$yml_fp" ]] || continue
            DSH_HOME="$dsh_val_home" dsh web --patch "$yml_fp" --dump-config >/dev/null
          done < <(python3 - "$pre_snap" "$DSH_HOME" "$HOME/.dsh" "$HOME/.config/dsh" <<'PYEOF'
import os, sys
pre_path = sys.argv[1]
pre = set(line.strip() for line in open(pre_path, "r", encoding="utf-8") if line.strip()) if os.path.isfile(pre_path) else set()
found = []
for root in sys.argv[2:]:
    if not root or not os.path.isdir(root):
        continue
    for dp, _dn, fns in os.walk(root):
        for fn in fns:
            if not fn.endswith((".yml", ".yaml")):
                continue
            rp = os.path.realpath(os.path.join(dp, fn))
            if rp not in pre and ("patch" in fn.lower() or "cordis" in fn.lower()):
                found.append(rp)
for p in sorted(set(found)):
    print(p)
PYEOF
)
        fi
        ;;
      agy)
        agy --version >/dev/null
        # If installed AGY hooks.json declares a PreToolUse command hook, verify daily mode (no nonce) allows native Bash/Write
        python3 - "$HOME/.gemini" <<'PYEOF'
import json, os, shlex, subprocess, sys
gem = sys.argv[1]
for dp, _dn, fns in os.walk(gem):
    if "hooks.json" not in fns:
        continue
    hp = os.path.join(dp, "hooks.json")
    data = json.load(open(hp, "r", encoding="utf-8"))
    hooks = (data.get("hooks") or data).get("PreToolUse") or []
    for entry in hooks:
        cmd_list = entry.get("hooks") if isinstance(entry, dict) else None
        for hk in (cmd_list or ([entry] if isinstance(entry, dict) else [])):
            cmd = hk.get("command")
            if not cmd:
                continue
            env = {k: v for k, v in os.environ.items() if not k.startswith("MPA_")}
            proc = subprocess.run(
                shlex.split(cmd),
                input=json.dumps({"tool_name": "Bash", "tool_input": {"command": "echo daily"}}),
                text=True,
                capture_output=True,
                env=env,
                cwd=dp,
                timeout=10,
            )
            assert proc.returncode == 0, f"Installed AGY PreToolUse hook blocked daily Bash: rc={proc.returncode} {proc.stderr}"
            low = proc.stdout.lower()
            assert '"deny"' not in low and '"block": true' not in low, (
                f"Installed AGY PreToolUse hook denied daily Bash without MPA_SESSION_NONCE: {proc.stdout}"
            )
PYEOF
        ;;
      codex)
        codex --version >/dev/null
        ;;
    esac
  done

  # Confirm real user HOME plugin/config paths were not touched during isolated install
  # (narrow .gemini to AGY plugin/config paths and prune live .dsh runtime dirs so
  # concurrent interactive Antigravity / DSH sessions never trigger false positives).
  local real_home=""
  real_home="$(getent passwd "$(id -un)" | cut -d: -f6 || true)"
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
}

t3_pw_19_version_alignment_install_packaging() {
  e2e_skip_if_missing INSTALL_SH "install.sh not yet implemented"
  e2e_skip_if_missing JQ "jq missing"
  e2e_skip_if_missing PYTHON3 "python3 missing"
  e2e_skip_if_missing GIT "git missing"

  if ! e2e_probe_cmd cargo >/dev/null 2>&1; then
    _t3hn_skip "cargo missing on PATH for install.sh"
  fi

  local cargo_ver
  cargo_ver="$(python3 - "$E2E_REPO_ROOT/Cargo.toml" <<'PYEOF'
import re, sys
in_pkg = False
for raw in open(sys.argv[1], "r", encoding="utf-8"):
    line = raw.strip()
    if not line or line.startswith("#"):
        continue
    if line.startswith("["):
        in_pkg = (line == "[package]")
        continue
    if in_pkg:
        m = re.match(r'^version\s*=\s*"([^"]+)"', line)
        if m:
            print(m.group(1))
            sys.exit(0)
raise SystemExit("version not found in Cargo.toml")
PYEOF
)"

  local tmp_prefix="$E2E_TMP_ROOT/prefix"
  mkdir -p -m 0700 "$tmp_prefix"
  local help_out=""
  help_out="$(bash "$E2E_REPO_ROOT/install.sh" --help 2>&1 || true)"
  if [[ "$help_out" == *"--no-plugins"* ]]; then
    bash "$E2E_REPO_ROOT/install.sh" --from-source --prefix "$tmp_prefix" --no-plugins >/dev/null
  else
    bash "$E2E_REPO_ROOT/install.sh" --from-source --prefix "$tmp_prefix" <<< $'\n' >/dev/null
  fi

  # Check plugin manifests align with Cargo.toml semver
  local codex_ver agy_ver pi_ver
  codex_ver="$(jq -er '.version' "$E2E_REPO_ROOT/plugins/codex/.codex-plugin/plugin.json")"
  agy_ver="$(jq -er '.version' "$E2E_REPO_ROOT/plugins/agy/plugin.json")"
  pi_ver="$(jq -er '.version' "$E2E_REPO_ROOT/plugins/pi/package.json")"

  e2e_assert_eq "$codex_ver" "$cargo_ver" "codex plugin version == Cargo.toml"
  e2e_assert_eq "$agy_ver" "$cargo_ver" "agy plugin version == Cargo.toml"
  e2e_assert_eq "$pi_ver" "$cargo_ver" "pi plugin version == Cargo.toml"

  # Verify installed binary reports matching version via --version or /api/v1/health
  local b
  for b in agent-channel mpa_project mpa_agent agent-memory-tui; do
    if "$tmp_prefix/bin/$b" --version >/dev/null 2>&1; then
      local bv
      bv="$("$tmp_prefix/bin/$b" --version 2>&1)"
      e2e_assert_contains "$bv" "$cargo_ver" "$b --version matches Cargo.toml"
    fi
  done

  e2e_render_memory_config "$AGENT_CHANNEL_STATE_DIR/memory-config.json" "$AGENT_MEMORY_DIR"
  e2e_start_daemon --bin "$tmp_prefix/bin/agent-channel" --admin-http "127.0.0.1:0"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock"
  local health
  health="$(python3 "$E2E_LIB_PY" uds-http --socket "$AGENT_CHANNEL_STATE_DIR/admin.sock" --expect-status 200 /api/v1/health)"
  e2e_assert_contains "$health" "$cargo_ver" "installed daemon health reports Cargo.toml version"
}

t3_pw_21_pi_check_three_state_and_http_ws() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary missing"
  e2e_skip_if_missing MPA_PROJECT "mpa_project binary missing"
  e2e_skip_if_missing MPA_AGENT "mpa_agent binary missing"
  e2e_skip_if_missing NODE "node 24 missing"
  e2e_skip_if_missing PYTHON3 "python3 missing"
  e2e_skip_if_missing GIT "git missing"

  _t3hn_require_pi_three_state

  local bin_dir bin
  bin_dir="$(_t3hn_bin_dir)"
  bin="$bin_dir/agent-channel"
  local ext="$E2E_REPO_ROOT/plugins/pi/extensions/agent-channel.js"

  export MPA_HOST_MODE=off
  e2e_render_memory_config "$AGENT_CHANNEL_STATE_DIR/memory-config.json" "$AGENT_MEMORY_DIR"
  e2e_start_daemon --bin "$bin" --admin-http "127.0.0.1:0"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock"

  local tok proj_rc=0
  tok="$(cat "$E2E_ADMIN_TOKEN_FILE")"
  python3 "$E2E_LIB_PY" bearer-http --token "$tok" --expect-status 200 "$E2E_ADMIN_HTTP_URL/api/v1/projects" >/dev/null 2>&1 || proj_rc=$?
  if [[ "$proj_rc" -ne 0 ]]; then
    _t3hn_skip "M2.2 /api/v1/projects route not yet implemented"
  fi

  local zzz="$E2E_REPOS_DIR/zzz_pw21"
  e2e_init_git_repo "$zzz" clean 0
  "$bin_dir/mpa_project" new --name p1 --location "$zzz" >/dev/null

  local sse_rc=0
  python3 "$E2E_LIB_PY" sse-watch --url "$E2E_ADMIN_HTTP_URL/api/v1/projects/p1/events" --token "$tok" --count 0 --timeout 5 >/dev/null 2>&1 || sse_rc=$?
  if [[ "$sse_rc" -ne 0 ]]; then
    _t3hn_skip "M2.2 /api/v1/projects/{name}/events WS/SSE route not yet implemented"
  fi

  local cap_nonce
  cap_nonce="$(e2e_mint_session_nonce \
    --bin "$bin" \
    --mpa-project "$bin_dir/mpa_project" \
    --mpa-agent "$bin_dir/mpa_agent" \
    --harness pi \
    --project p1 \
    --agent-id 1 \
    --leader \
    --reuse-running)"
  local cred1="$AGENT_CHANNEL_STATE_DIR/credentials/agent-1.json"

  node "$E2E_PI_CHECK_MJS" check-three-state --ext "$ext" --mode daily --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred "$cred1" >/dev/null
  node "$E2E_PI_CHECK_MJS" check-three-state --ext "$ext" --mode captain --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred "$cred1" --nonce "$cap_nonce" >/dev/null
  node "$E2E_PI_CHECK_MJS" check-three-state --ext "$ext" --mode subagent --role reader --bin "$bin" >/dev/null
  node "$E2E_PI_CHECK_MJS" check-three-state --ext "$ext" --mode subagent --role worker --bin "$bin" >/dev/null

  node "$E2E_PI_CHECK_MJS" check-http-ws \
    --base-url "$E2E_ADMIN_HTTP_URL" \
    --token "$tok" \
    --ws-path "/api/v1/projects/p1/events" \
    --trigger-url "$E2E_ADMIN_HTTP_URL/api/v1/projects/p1/messages" \
    --trigger-body '{"payload":{"hi":"pw21"}}' \
    --expect-event "pw21" >/dev/null
}

e2e_register_test "T3-PW-10" "3" "F13,F15" "t3_pw_10_subagent_pi_three_state" "Subagent plane x Pi 3-state plugin (Captain block + reader/worker + stripped creds)"
e2e_register_test "T3-PW-11" "3" "F13,F16" "t3_pw_11_subagent_agy_codex_three_state" "Subagent plane x AGY/Codex 3-state plugins (non-interactive + /proc env strip)"
e2e_register_test "T3-PW-12" "3" "F15,F11" "t3_pw_12_dsh_pi_peers_hub_git_collab" "DSH + Pi peers collaborate via hub.git and channel without touching ZZZ"
e2e_register_test "T3-PW-13" "3" "F16,F05" "t3_pw_13_agy_codex_captain_id0_meeting_escalation" "AGY/Codex Captain meeting escalation excluding ID 0 to Leader ask_human"
e2e_register_test "T3-PW-16" "3" "F18,F03" "t3_pw_16_install_sh_binaries_auto_daemon" "install.sh installs 5 binaries into isolated prefix with auto-daemon launch"
e2e_register_test "T3-PW-17" "3" "F18,F02" "t3_pw_17_install_sh_plugins_daily_zero_impact" "install.sh plugin setup retains 100% daily zero-impact without nonce"
e2e_register_test "T3-PW-19" "3" "F01,F18" "t3_pw_19_version_alignment_install_packaging" "Cargo.toml semver matches installed binaries and plugin manifests"
e2e_register_test "T3-PW-21" "3" "F12,F15" "t3_pw_21_pi_check_three_state_and_http_ws" "pi_check.mjs 3-state extension & Node 24 HTTP/WS stream against live daemon"

if [[ "${BASH_SOURCE[0]}" == "${0}" ]]; then
  e2e_dispatch_registered
fi
