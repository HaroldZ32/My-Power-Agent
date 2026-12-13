#!/usr/bin/env bash
# Tier 1 Feature Coverage (F13-F16):
#   F13: HarnessHost + Subagent Plane (T1-F13-01 .. T1-F13-05)
#   F14: Dual-Source Watchdog & Recovery (T1-F14-01 .. T1-F14-05)
#   F15: Pi & DSH Adapters + 3-State Plugins (T1-F15-01 .. T1-F15-05)
#   F16: Codex & AGY Adapters + 3-State Plugins (T1-F16-01 .. T1-F16-05)

[[ -n "${E2E_ROOT_DIR:-}" ]] || source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib/common.sh"

_T1_04_HARNESS=""

_t1_04_skip() {
  local reason="$1"
  if [[ -n "${E2E_CASE_SKIP_FILE:-}" ]]; then
    printf '%s\n' "$reason" > "$E2E_CASE_SKIP_FILE"
  fi
  exit 77
}

_t1_04_prepend_bin_path() {
  if [[ -n "${E2E_BIN_DIR:-}" && -d "${E2E_BIN_DIR:-}" ]]; then
    case ":${PATH:-}:" in
      *":${E2E_BIN_DIR}:"*) ;;
      *) export PATH="${E2E_BIN_DIR}:${PATH:-}" ;;
    esac
  fi
}

_t1_04_require_control_plane() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary not available"
  e2e_skip_if_missing MPA_PROJECT "mpa_project CLI not yet built (M2)"
  e2e_skip_if_missing MPA_AGENT "mpa_agent CLI not yet built (M2)"
}

_t1_04_require_exec_mcp() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary not available"
  e2e_skip_if_missing PYTHON3 "python3 with required modules not available"
  e2e_skip_if_missing JQ "jq not available"
  local rc=0 out=""
  out="$(python3 "$E2E_LIB_PY" mcp-list \
    --bin "${E2E_BIN_DIR}/agent-channel" \
    --subcommand exec-mcp \
    --strip-channel-env \
    --timeout 10 2>/dev/null)" || rc=$?
  if (( rc != 0 )); then
    _t1_04_skip "agent-channel exec-mcp subcommand not yet implemented (M3)"
  fi
  if ! printf '%s' "$out" | jq -e '.ok == true and (.tools | any(.name == "bash_start"))' >/dev/null 2>&1; then
    _t1_04_skip "agent-channel exec-mcp missing bash_start tool (M3)"
  fi
}

_t1_04_pick_available_harness() {
  _T1_04_HARNESS=""
  local h var_name
  for h in pi dsh agy codex; do
    var_name="E2E_HAS_$(printf '%s' "$h" | tr '[:lower:]' '[:upper:]')"
    if [[ "${!var_name:-0}" == "1" ]] || e2e_probe_cmd "$h" >/dev/null 2>&1; then
      _T1_04_HARNESS="$h"
      return 0
    fi
  done
  _t1_04_skip "no harness CLI (pi/dsh/agy/codex) available on host"
}

_t1_04_use_mock_harnesses() {
  local mock_dir="${E2E_TMP_ROOT}/mock_acp_harnesses"
  e2e_install_mock_acp_harnesses "$mock_dir"
  export PATH="${mock_dir}:${PATH}"
  export MPA_AGY_BIN="${mock_dir}/agy"
  _T1_04_HARNESS="${1:-dsh}"
}

_t1_04_setup_project_and_daemon() {
  local proj="${1:-p1}"
  _t1_04_prepend_bin_path
  export MPA_DATA_DIR="$XDG_DATA_HOME/my-power-agent"
  mkdir -p -m 0700 "$MPA_DATA_DIR"

  e2e_render_memory_config
  e2e_start_daemon --admin-http "127.0.0.1:0"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock"

  e2e_init_git_repo "$E2E_REPOS_DIR/zzz" clean 1
  mpa_project new --name "$proj" --location "$E2E_REPOS_DIR/zzz" >/dev/null
}

_t1_04_cred_file_for_agent() {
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
    "$AGENT_CHANNEL_STATE_DIR/credentials/${agent_id}.json" \
    "$AGENT_CHANNEL_STATE_DIR/credentials/agent-${agent_id}.json" \
    "$AGENT_CHANNEL_STATE_DIR/agent-${agent_id}.json"; do
    if [[ -f "$cand" ]]; then
      printf '%s\n' "$cand"
      return 0
    fi
  done
  return 1
}

_t1_04_require_subagent_mcp() {
  local cred_file="$1"
  local rc=0 out=""
  out="$(python3 "$E2E_LIB_PY" mcp-list \
    --bin "${E2E_BIN_DIR}/agent-channel" \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred-file "$cred_file" \
    --timeout 10 2>/dev/null)" || rc=$?
  if (( rc != 0 )); then
    _t1_04_skip "agent-channel mcp failed while probing subagent_spawn"
  fi
  if ! printf '%s' "$out" | jq -e '.ok == true and (.tools | any(.name == "subagent_spawn"))' >/dev/null 2>&1; then
    _t1_04_skip "subagent_spawn MCP tool not yet implemented (M4)"
  fi
}

_t1_04_require_live_host() {
  local agent_id="$1"
  local db="$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3"
  local i row pid status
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
  _t1_04_skip "live HarnessHost process not spawned for agent $agent_id (status=${status:-unknown}, pid=${pid:-0}; SkeletonOrchestratorHooks active)"
}

_t1_04_write_legacy_creds() {
  local roster="${E2E_FIXTURES_DIR}/roster.legacy.json"
  local tok1 tok2
  tok1="$(jq -er '."1"' "$roster")"
  tok2="$(jq -er '."2"' "$roster")"
  python3 - "$E2E_TMP_ROOT/cred1.json" "$E2E_TMP_ROOT/cred2.json" "$tok1" "$tok2" <<'PYEOF'
import json, os, sys
p1, p2, t1, t2 = sys.argv[1:5]
for path, aid, tok in ((p1, "1", t1), (p2, "2", t2)):
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w", encoding="utf-8") as fh:
        json.dump({"agent_id": aid, "token": tok}, fh)
    os.chmod(path, 0o600)
PYEOF
}

_t1_04_agent_status_json() {
  local agent_id="$1"
  local token
  token="$(cat "$E2E_ADMIN_TOKEN_FILE")"
  python3 "$E2E_LIB_PY" bearer-http \
    --token "$token" \
    --expect-status 200 \
    "${E2E_ADMIN_HTTP_URL}/api/v1/orchestrator/agents/${agent_id}/status"
}

_t1_04_find_subagent_pid() {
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
  python3 - "$agent_id" "$MPA_DATA_DIR" "$AGENT_CHANNEL_STATE_DIR" <<'PYEOF'
import os, re, subprocess, sys
aid, data_dir, state_dir = sys.argv[1:4]
out = subprocess.check_output(["ps", "-eo", "pid=,args="], text=True)
for line in out.splitlines():
    line = line.strip()
    if not line:
        continue
    parts = line.split(None, 1)
    if len(parts) < 2:
        continue
    pid_s, args = parts
    if not pid_s.isdigit():
        continue
    if "subagent" in args and (data_dir in args or state_dir in args or f"agent-{aid}" in args or f" {aid} " in args):
        print(pid_s)
        sys.exit(0)
sys.exit(1)
PYEOF
}

# ==============================================================================
# F13: HarnessHost + Subagent Plane
# ==============================================================================

test_t1_f13_01_dual_host_processes_and_models() {
  _t1_04_require_control_plane
  _t1_04_use_mock_harnesses dsh
  e2e_skip_if_missing JQ
  e2e_skip_if_missing PYTHON3

  _t1_04_setup_project_and_daemon p1
  mpa_agent spawn --name cap1 --id 1 >/dev/null
  mpa_agent hire --harness "$_T1_04_HARNESS" --id 1 --project p1 --leader \
    --model "e2e-main-model" --sub-model "e2e-sub-model" >/dev/null

  _t1_04_require_live_host 1

  local cli_status api_status db_row captain_pid subagent_pid
  cli_status="$(mpa_agent status --id 1)"
  api_status="$(_t1_04_agent_status_json 1)"

  db_row="$(python3 "$E2E_LIB_PY" sqlite-check \
    --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT id, harness, model, sub_model, pid, lifecycle_status FROM agents WHERE id='1'")"

  e2e_assert_eq "$(printf '%s' "$db_row" | jq -r '.query_result.rows[0][0]')" "1" "agent id"
  e2e_assert_eq "$(printf '%s' "$db_row" | jq -r '.query_result.rows[0][1]')" "$_T1_04_HARNESS" "harness"
  e2e_assert_eq "$(printf '%s' "$db_row" | jq -r '.query_result.rows[0][2]')" "e2e-main-model" "captain model"
  e2e_assert_eq "$(printf '%s' "$db_row" | jq -r '.query_result.rows[0][3]')" "e2e-sub-model" "subagent model"
  local lc_st
  lc_st="$(printf '%s' "$db_row" | jq -r '.query_result.rows[0][5]')"
  [[ "$lc_st" == "running" || "$lc_st" == "idle" ]] || { echo "Expected running/idle lifecycle_status, got $lc_st" >&2; return 1; }

  captain_pid="$(printf '%s' "$db_row" | jq -r '.query_result.rows[0][4]')"
  [[ "$captain_pid" =~ ^[0-9]+$ ]] && (( captain_pid > 0 ))
  kill -0 "$captain_pid"

  subagent_pid="$(_t1_04_find_subagent_pid 1 "$api_status" || true)"
  [[ "$subagent_pid" =~ ^[0-9]+$ ]] && (( subagent_pid > 0 ))
  kill -0 "$subagent_pid"
  if [[ "$captain_pid" == "$subagent_pid" ]]; then
    echo "Captain PID ($captain_pid) and Subagent PID ($subagent_pid) must be distinct OS processes" >&2
    return 1
  fi

  e2e_assert_contains "$cli_status" "e2e-main-model" "mpa_agent status includes main model"
  e2e_assert_contains "$cli_status" "e2e-sub-model" "mpa_agent status includes sub-model"
}

test_t1_f13_02_subagent_os_credential_strip() {
  _t1_04_require_exec_mcp
  _t1_04_require_control_plane
  _t1_04_use_mock_harnesses dsh
  e2e_skip_if_missing JQ
  e2e_skip_if_missing PYTHON3

  # 1. Verify exec-mcp scrubs all AGENT_CHANNEL_* vars even when caller env has them.
  local env_text=""
  env_text="$(python3 - "$E2E_LIB_DIR" "${E2E_BIN_DIR}/agent-channel" <<'PYEOF'
import json, sys, time
sys.path.insert(0, sys.argv[1])
from e2e_lib import McpClient

bin_path = sys.argv[2]

def extract(res):
    sc = res.get("structuredContent")
    if isinstance(sc, dict):
        return sc
    return json.loads(res.get("content", [{}])[0].get("text", "{}"))

poison = {
    "AGENT_CHANNEL_ID": "999",
    "AGENT_CHANNEL_TOKEN": "leaked_token_value",
    "AGENT_CHANNEL_CREDENTIALS_FILE": "/tmp/leaked_cred.json",
    "AGENT_CHANNEL_STATE_DIR": "/tmp/leaked_state_dir",
}

with McpClient(
    bin_path,
    subcommand="exec-mcp",
    strip_channel_env=False,
    extra_env=poison,
    timeout=20.0,
) as client:
    client.initialize()
    start_sc = extract(client.call_tool("bash_start", {"command": "env"}))
    job_id = start_sc.get("job_id")
    assert job_id, f"missing job_id in {start_sc}"
    for _ in range(40):
        st_sc = extract(client.call_tool("bash_status", {"job_id": job_id}))
        if st_sc.get("state") in ("exited", "completed"):
            break
        time.sleep(0.1)
    out_sc = extract(client.call_tool("bash_output", {"job_id": job_id, "offset": 0, "limit": 65536}))
    txt = out_sc.get("output") or out_sc.get("stdout") or ""
    print(txt)
PYEOF
  )"

  local forbidden
  for forbidden in AGENT_CHANNEL_ID= AGENT_CHANNEL_TOKEN= AGENT_CHANNEL_CREDENTIALS_FILE= AGENT_CHANNEL_STATE_DIR=; do
    if [[ "$env_text" == *"$forbidden"* ]]; then
      echo "exec-mcp leaked credential env var: $forbidden" >&2
      return 1
    fi
  done

  # 2. Verify live Subagent OS host /proc/<pid>/environ also strips all 4 vars.
  _t1_04_setup_project_and_daemon p1
  mpa_agent spawn --name cap1 --id 1 >/dev/null
  mpa_agent hire --harness "$_T1_04_HARNESS" --id 1 --project p1 --leader \
    --model "e2e-main-model" --sub-model "e2e-sub-model" >/dev/null
  _t1_04_require_live_host 1

  local api_status sub_pid
  api_status="$(_t1_04_agent_status_json 1)"
  sub_pid="$(_t1_04_find_subagent_pid 1 "$api_status")"
  [[ -r "/proc/${sub_pid}/environ" ]]
  python3 - "/proc/${sub_pid}/environ" <<'PYEOF'
import sys
raw = open(sys.argv[1], "rb").read()
entries = [e.decode("utf-8", "replace") for e in raw.split(b"\0") if e]
keys = {e.split("=", 1)[0] for e in entries}
for bad in ("AGENT_CHANNEL_ID", "AGENT_CHANNEL_TOKEN", "AGENT_CHANNEL_CREDENTIALS_FILE", "AGENT_CHANNEL_STATE_DIR"):
    if bad in keys:
        raise SystemExit(f"Subagent /proc/<pid>/environ leaked {bad}")
PYEOF
}

test_t1_f13_03_concurrent_roles_subagent_spawn() {
  _t1_04_require_control_plane
  _t1_04_require_exec_mcp
  _t1_04_use_mock_harnesses dsh
  e2e_skip_if_missing JQ
  e2e_skip_if_missing PYTHON3

  _t1_04_setup_project_and_daemon p1
  mpa_agent spawn --name cap1 --id 1 >/dev/null
  mpa_agent hire --harness "$_T1_04_HARNESS" --id 1 --project p1 --role member --sub-model e2e-sub-model >/dev/null

  local cred_file
  cred_file="$(_t1_04_cred_file_for_agent 1)"
  _t1_04_require_subagent_mcp "$cred_file"
  _t1_04_require_live_host 1

  python3 - "$E2E_LIB_DIR" "${E2E_BIN_DIR}/agent-channel" "$AGENT_CHANNEL_STATE_DIR" "$cred_file" <<'PYEOF'
import concurrent.futures, json, sys, time
sys.path.insert(0, sys.argv[1])
from e2e_lib import McpClient, sqlite_inspect

bin_path, state_dir, cred_file = sys.argv[2:5]

def extract(res):
    sc = res.get("structuredContent")
    if isinstance(sc, dict):
        return sc
    txt = res.get("content", [{}])[0].get("text", "{}")
    return json.loads(txt)

with McpClient(bin_path, subcommand="mcp", state_dir=state_dir, cred_file=cred_file, timeout=30.0) as client:
    client.initialize()
    specs = [
        ("reader", "Read README.md and return a 1-line summary."),
        ("reviewer", "Inspect src/lib.js and list any observations."),
        ("worker", "Create marker.txt with content ok and report completion."),
    ]
    with concurrent.futures.ThreadPoolExecutor(max_workers=3) as pool:
        futs = [pool.submit(client.call_tool, "subagent_spawn", {"role": r, "prompt": p}) for r, p in specs]
        spawn_res = [extract(f.result(timeout=20)) for f in futs]

    sub_ids = [r.get("subagent_id") or r.get("id") for r in spawn_res]
    assert len(set(sub_ids)) == 3 and all(sub_ids), f"Expected 3 distinct subagent IDs, got {spawn_res}"

    deadline = time.monotonic() + 30.0
    terminal = {"completed", "failed", "cancelled"}
    states = {}
    while time.monotonic() < deadline:
        states = {}
        for sid in sub_ids:
            st = extract(client.call_tool("subagent_status", {"subagent_id": sid}))
            states[sid] = st.get("status") or st.get("state")
        if sum(1 for v in states.values() if v in terminal) == 3:
            break
        time.sleep(0.25)

    done = sum(1 for v in states.values() if v in terminal)
    assert done == 3, f"Timed out waiting for 3 subagents to reach terminal status: {states}"
    assert all(states.get(sid) == "completed" for sid in sub_ids), (
        f"Expected all 3 subagents to reach 'completed', got: {states}"
    )

    text_fields = ("output_summary", "output", "summary", "text", "stdout", "message", "result", "response", "final_output")
    for sid in sub_ids:
        raw_out = client.call_tool("subagent_output", {"subagent_id": sid})
        assert raw_out.get("isError") is not True, f"subagent_output MCP error for {sid}: {raw_out}"
        out = extract(raw_out)
        assert out.get("isError") is not True, f"subagent_output isError for {sid}: {out}"
        assert out.get("ok") is not False, f"subagent_output failed for {sid}: {out}"
        has_output = any(
            (isinstance(out.get(k), str) and out.get(k).strip())
            or (isinstance(out.get(k), (dict, list)) and bool(out.get(k)))
            for k in text_fields
        )
        assert has_output, f"Expected non-empty structured output text/summary for {sid}, got: {out}"

    db_info = sqlite_inspect(
        f"{state_dir}/mailbox.sqlite3",
        query="SELECT role FROM subagents WHERE captain_id='1' ORDER BY created_ms",
    )
    roles = sorted(r[0] for r in db_info["query_result"]["rows"])
    assert roles == ["reader", "reviewer", "worker"], f"Unexpected subagent roles in SQLite: {roles}"
PYEOF
}

test_t1_f13_04_max_eight_concurrent_subagents() {
  _t1_04_require_control_plane
  _t1_04_require_exec_mcp
  _t1_04_use_mock_harnesses dsh
  e2e_skip_if_missing JQ
  e2e_skip_if_missing PYTHON3

  _t1_04_setup_project_and_daemon p1
  mpa_agent spawn --name cap1 --id 1 >/dev/null
  mpa_agent hire --harness "$_T1_04_HARNESS" --id 1 --project p1 --role member --sub-model e2e-sub-model >/dev/null

  local cred_file
  cred_file="$(_t1_04_cred_file_for_agent 1)"
  _t1_04_require_subagent_mcp "$cred_file"
  _t1_04_require_live_host 1

  python3 - "$E2E_LIB_DIR" "${E2E_BIN_DIR}/agent-channel" "$AGENT_CHANNEL_STATE_DIR" "$cred_file" <<'PYEOF'
import json, sys
sys.path.insert(0, sys.argv[1])
from e2e_lib import McpClient, sqlite_inspect

bin_path, state_dir, cred_file = sys.argv[2:5]

def extract(res):
    sc = res.get("structuredContent")
    if isinstance(sc, dict):
        return sc
    return json.loads(res.get("content", [{}])[0].get("text", "{}"))

with McpClient(bin_path, subcommand="mcp", state_dir=state_dir, cred_file=cred_file, timeout=30.0) as client:
    client.initialize()
    ids = []
    try:
        for i in range(8):
            res = client.call_tool("subagent_spawn", {
                "role": "worker",
                "prompt": f"Run sleep 20 via exec-mcp bash_start (slot {i}) and wait.",
            })
            assert not res.get("isError"), f"subagent_spawn #{i} failed: {res}"
            data = extract(res)
            sid = data.get("subagent_id") or data.get("id")
            assert sid, f"missing subagent_id in {data}"
            ids.append(sid)
        assert len(set(ids)) == 8, f"Expected 8 distinct IDs, got {ids}"

        st = extract(client.call_tool("subagent_status", {}))
        active_list = st.get("subagents") or st.get("items") or []
        if active_list:
            active_cnt = sum(1 for s in active_list if s.get("status") in ("queued", "running"))
            assert active_cnt == 8, f"Expected 8 active in subagent_status, got {active_cnt}"

        db_info = sqlite_inspect(
            f"{state_dir}/mailbox.sqlite3",
            query="SELECT count(*) FROM subagents WHERE captain_id='1' AND status IN ('queued','running')",
        )
        db_cnt = db_info["query_result"]["rows"][0][0]
        assert db_cnt == 8, f"Expected 8 active rows in SQLite subagents, got {db_cnt}"
    finally:
        for sid in ids:
            try:
                client.call_tool("subagent_cancel", {"subagent_id": sid})
            except Exception:
                pass
PYEOF

  mpa_project abort --name p1 >/dev/null || true
}

test_t1_f13_05_subagent_cancel_and_pgid_cleanup() {
  _t1_04_require_control_plane
  _t1_04_require_exec_mcp
  _t1_04_use_mock_harnesses dsh
  e2e_skip_if_missing JQ
  e2e_skip_if_missing PYTHON3

  _t1_04_setup_project_and_daemon p1
  mpa_agent spawn --name cap1 --id 1 >/dev/null
  mpa_agent hire --harness "$_T1_04_HARNESS" --id 1 --project p1 --role member --sub-model e2e-sub-model >/dev/null

  local cred_file
  cred_file="$(_t1_04_cred_file_for_agent 1)"
  _t1_04_require_subagent_mcp "$cred_file"
  _t1_04_require_live_host 1

  local spawn_out sub_id pgid="" i row status_row active_cnt
  spawn_out="$(python3 "$E2E_LIB_PY" mcp-call \
    --bin "${E2E_BIN_DIR}/agent-channel" \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred-file "$cred_file" \
    --tool subagent_spawn \
    --args '{"role":"worker","prompt":"Use exec-mcp bash_start to run: sh -c '\''sleep 30 & wait'\''"}')"
  sub_id="$(printf '%s' "$spawn_out" | jq -r '.result.structuredContent.subagent_id // .result.structuredContent.id // ((.result.content[0].text // "{}") | fromjson | (.subagent_id // .id // empty))')"
  [[ -n "$sub_id" && "$sub_id" != "null" ]]

  for (( i=0; i<40; i++ )); do
    row="$(python3 "$E2E_LIB_PY" sqlite-check \
      --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
      --query "SELECT pgid FROM exec_jobs WHERE subagent_id='${sub_id}' AND status='running' ORDER BY created_ms DESC LIMIT 1" 2>/dev/null || true)"
    pgid="$(printf '%s' "$row" | jq -r '.query_result.rows[0][0] // empty' 2>/dev/null || true)"
    if [[ "$pgid" =~ ^[0-9]+$ ]] && (( pgid > 0 )); then
      break
    fi
    sleep 0.2
  done
  [[ "$pgid" =~ ^[0-9]+$ ]] && (( pgid > 0 ))

  local pg_before
  pg_before="$(python3 "$E2E_LIB_PY" pgid-check --pgid "$pgid")"
  e2e_assert_eq "$(printf '%s' "$pg_before" | jq -r '.alive')" "true" "exec job PGID alive before cancel"

  python3 "$E2E_LIB_PY" mcp-call \
    --bin "${E2E_BIN_DIR}/agent-channel" \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred-file "$cred_file" \
    --tool subagent_cancel \
    --args "{\"subagent_id\":\"${sub_id}\"}" >/dev/null

  python3 "$E2E_LIB_PY" pgid-check --pgid "$pgid" --wait-gone 3.0 >/dev/null

  status_row="$(python3 "$E2E_LIB_PY" sqlite-check \
    --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT status FROM subagents WHERE id='${sub_id}'")"
  e2e_assert_eq "$(printf '%s' "$status_row" | jq -r '.query_result.rows[0][0]')" "cancelled" "subagent cancelled"

  active_cnt="$(python3 "$E2E_LIB_PY" sqlite-check \
    --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT count(*) FROM subagents WHERE captain_id='1' AND status IN ('queued','running')" \
    | jq -r '.query_result.rows[0][0]')"
  (( active_cnt == 0 ))
}

# ==============================================================================
# F14: Dual-Source Watchdog & Recovery
# ==============================================================================

test_t1_f14_01_exec_output_advances_heartbeat() {
  _t1_04_require_control_plane
  _t1_04_require_exec_mcp
  _t1_04_use_mock_harnesses dsh
  e2e_skip_if_missing JQ
  e2e_skip_if_missing PYTHON3

  _t1_04_setup_project_and_daemon p1
  mpa_agent spawn --name cap1 --id 1 >/dev/null
  mpa_agent hire --harness "$_T1_04_HARNESS" --id 1 --project p1 --role member --sub-model e2e-sub-model >/dev/null

  local cred_file
  cred_file="$(_t1_04_cred_file_for_agent 1)"
  _t1_04_require_subagent_mcp "$cred_file"
  _t1_04_require_live_host 1

  local init_row pid0 hb0 hb1 hb2 end_row pid1 status1
  init_row="$(python3 "$E2E_LIB_PY" sqlite-check \
    --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT pid, COALESCE(last_heartbeat_ms, 0) FROM agents WHERE id='1'")"
  pid0="$(printf '%s' "$init_row" | jq -r '.query_result.rows[0][0]')"
  hb0="$(printf '%s' "$init_row" | jq -r '.query_result.rows[0][1]')"

  python3 "$E2E_LIB_PY" mcp-call \
    --bin "${E2E_BIN_DIR}/agent-channel" \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred-file "$cred_file" \
    --tool subagent_spawn \
    --args '{"role":"worker","prompt":"Use exec-mcp bash_start to run: for i in 1 2 3 4 5; do echo tick-$i; sleep 1; done"}' >/dev/null

  sleep 2
  hb1="$(_t1_04_agent_status_json 1 | jq -r '.body.last_heartbeat_ms // 0')"
  sleep 2.5
  hb2="$(_t1_04_agent_status_json 1 | jq -r '.body.last_heartbeat_ms // 0')"

  end_row="$(python3 "$E2E_LIB_PY" sqlite-check \
    --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT pid, lifecycle_status FROM agents WHERE id='1'")"
  pid1="$(printf '%s' "$end_row" | jq -r '.query_result.rows[0][0]')"
  status1="$(printf '%s' "$end_row" | jq -r '.query_result.rows[0][1]')"

  (( hb1 > hb0 ))
  (( hb2 >= hb1 ))
  e2e_assert_eq "$pid1" "$pid0" "no false watchdog restart while exec-mcp emits output"
  [[ "$status1" == "running" || "$status1" == "idle" ]] || { echo "Expected running/idle agent status, got $status1" >&2; return 1; }
}

test_t1_f14_02_host_delta_updates_heartbeat_monotonically() {
  _t1_04_require_control_plane
  _t1_04_use_mock_harnesses dsh
  e2e_skip_if_missing JQ
  e2e_skip_if_missing PYTHON3

  _t1_04_setup_project_and_daemon p1
  mpa_agent spawn --name cap1 --id 1 >/dev/null
  mpa_agent hire --harness "$_T1_04_HARNESS" --id 1 --project p1 --leader >/dev/null
  _t1_04_require_live_host 1

  local hb0 hb1 hb2 i cur
  hb0="$(_t1_04_agent_status_json 1 | jq -r '.body.last_heartbeat_ms // 0')"

  mpa_project send --name p1 "Heartbeat status turn 1" >/dev/null
  hb1="$hb0"
  for (( i=0; i<30; i++ )); do
    cur="$(_t1_04_agent_status_json 1 | jq -r '.body.last_heartbeat_ms // 0')"
    if (( cur > hb0 )); then
      hb1="$cur"
      break
    fi
    sleep 0.2
  done
  (( hb1 > hb0 ))

  mpa_project send --name p1 "Heartbeat status turn 2" >/dev/null
  hb2="$hb1"
  for (( i=0; i<30; i++ )); do
    cur="$(_t1_04_agent_status_json 1 | jq -r '.body.last_heartbeat_ms // 0')"
    if (( cur > hb1 )); then
      hb2="$cur"
      break
    fi
    sleep 0.2
  done
  (( hb2 > hb1 ))
}

test_t1_f14_03_watchdog_resume_preserves_context_and_bash() {
  _t1_04_require_control_plane
  _t1_04_require_exec_mcp
  _t1_04_use_mock_harnesses dsh
  e2e_skip_if_missing JQ
  e2e_skip_if_missing PYTHON3

  _t1_04_setup_project_and_daemon p1
  mpa_agent spawn --name cap1 --id 1 >/dev/null
  mpa_agent spawn --name peer2 --id 2 >/dev/null
  mpa_agent hire --harness "$_T1_04_HARNESS" --id 1 --project p1 --leader >/dev/null
  mpa_agent hire --harness "$_T1_04_HARNESS" --id 2 --project p1 --sub-model e2e-sub-model >/dev/null
  _t1_04_require_live_host 2

  local cred2
  cred2="$(_t1_04_cred_file_for_agent 2)"
  _t1_04_require_subagent_mcp "$cred2"

  local spawn_out sub_id bash_id="" sub_pid api_status sse_log i
  spawn_out="$(python3 "$E2E_LIB_PY" mcp-call \
    --bin "${E2E_BIN_DIR}/agent-channel" \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred-file "$cred2" \
    --tool subagent_spawn \
    --args '{"role":"worker","prompt":"Use exec-mcp bash_start to run sleep 30"}')"
  sub_id="$(printf '%s' "$spawn_out" | jq -r '.result.structuredContent.subagent_id // .result.structuredContent.id // ((.result.content[0].text // "{}") | fromjson | (.subagent_id // .id // empty))')"
  [[ -n "$sub_id" && "$sub_id" != "null" ]]

  for (( i=0; i<40; i++ )); do
    bash_id="$(python3 "$E2E_LIB_PY" sqlite-check \
      --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
      --query "SELECT id FROM exec_jobs WHERE subagent_id='${sub_id}' AND status='running' LIMIT 1" \
      | jq -r '.query_result.rows[0][0] // empty' 2>/dev/null || true)"
    [[ -n "$bash_id" ]] && break
    sleep 0.2
  done
  [[ -n "$bash_id" ]]

  api_status="$(_t1_04_agent_status_json 2)"
  sub_pid="$(_t1_04_find_subagent_pid 2 "$api_status")"

  sse_log="$E2E_LOGS_DIR/f14_03_sse.json"
  e2e_spawn_bg bash -c 'exec python3 "$1" sse-watch --socket "$2" --path "$3" --contains "$4" --count 1 --timeout "$5" > "$6"' \
    _ "$E2E_LIB_PY" "$AGENT_CHANNEL_STATE_DIR/admin.sock" "/api/v1/projects/p1/events" "resume" "20" "$sse_log"
  local sse_pid="$E2E_LAST_PID"
  sleep 0.3

  kill -KILL "$sub_pid" 2>/dev/null || true

  local recovered=0 st_row st_val
  for (( i=0; i<60; i++ )); do
    st_row="$(python3 "$E2E_LIB_PY" sqlite-check \
      --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
      --query "SELECT lifecycle_status FROM agents WHERE id='2'")"
    st_val="$(printf '%s' "$st_row" | jq -r '.query_result.rows[0][0]')"
    if [[ "$st_val" == "running" || "$st_val" == "idle" ]]; then
      local new_sub_pid
      new_sub_pid="$(_t1_04_find_subagent_pid 2 "$(_t1_04_agent_status_json 2)" || true)"
      if [[ "$new_sub_pid" =~ ^[0-9]+$ && "$new_sub_pid" != "$sub_pid" ]] && kill -0 "$new_sub_pid" 2>/dev/null; then
        recovered=1
        break
      fi
    fi
    sleep 0.25
  done
  (( recovered == 1 ))

  local job_row
  job_row="$(python3 "$E2E_LIB_PY" sqlite-check \
    --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT id FROM exec_jobs WHERE id='${bash_id}'")"
  e2e_assert_eq "$(printf '%s' "$job_row" | jq -r '.query_result.rows[0][0]')" "$bash_id" "active bash_id retained across resume"

  wait "$sse_pid"
  jq -e '.ok == true and (.events | length >= 1) and any(.events[]; ((.event // "") + "\n" + (.data // "")) | contains("resume"))' "$sse_log" >/dev/null
  mpa_project abort --name p1 >/dev/null || true
}

test_t1_f14_04_watchdog_cold_resume_summary_fallback() {
  _t1_04_require_control_plane
  _t1_04_use_mock_harnesses dsh
  e2e_skip_if_missing JQ
  e2e_skip_if_missing PYTHON3

  _t1_04_setup_project_and_daemon p1
  mpa_agent spawn --name cap1 --id 1 >/dev/null
  mpa_agent spawn --name peer2 --id 2 >/dev/null
  mpa_agent hire --harness "$_T1_04_HARNESS" --id 1 --project p1 --leader >/dev/null
  mpa_agent hire --harness "$_T1_04_HARNESS" --id 2 --project p1 >/dev/null
  _t1_04_require_live_host 2

  local cred2
  cred2="$(_t1_04_cred_file_for_agent 2)"
  python3 "$E2E_LIB_PY" mcp-call \
    --bin "${E2E_BIN_DIR}/agent-channel" \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred-file "$cred2" \
    --tool memory_add \
    --args '{"tier":"l1","title":"ColdResumeSeed","content":"MemOS checkpoint before cold resume."}' >/dev/null

  local row0 old_pid old_sid
  row0="$(python3 "$E2E_LIB_PY" sqlite-check \
    --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT pid, COALESCE(host_session_id, '') FROM agents WHERE id='2'")"
  old_pid="$(printf '%s' "$row0" | jq -r '.query_result.rows[0][0]')"
  old_sid="$(printf '%s' "$row0" | jq -r '.query_result.rows[0][1]')"

  # Remove any saved harness session files in isolated dirs so native resume fails -> cold fallback.
  find "$HOME" "$XDG_DATA_HOME" "$MPA_DATA_DIR" "$DSH_HOME" "$CODEX_HOME" "$PI_CODING_AGENT_DIR" \
    -maxdepth 12 -type f \( -name "*${old_sid:-__none__}*" -o -name "*.jsonl" -o -name "*session*" \) \
    -delete 2>/dev/null || true
  kill -KILL "$old_pid" 2>/dev/null || true

  local i row1 new_pid new_sid st1 recovered=0
  for (( i=0; i<60; i++ )); do
    row1="$(python3 "$E2E_LIB_PY" sqlite-check \
      --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
      --query "SELECT pid, COALESCE(host_session_id, ''), lifecycle_status FROM agents WHERE id='2'")"
    new_pid="$(printf '%s' "$row1" | jq -r '.query_result.rows[0][0] // 0')"
    new_sid="$(printf '%s' "$row1" | jq -r '.query_result.rows[0][1] // ""')"
    st1="$(printf '%s' "$row1" | jq -r '.query_result.rows[0][2] // ""')"
    if [[ ( "$st1" == "running" || "$st1" == "idle" ) && "$new_pid" =~ ^[0-9]+$ ]] && (( new_pid > 1 )) && [[ "$new_pid" != "$old_pid" && "$new_sid" != "$old_sid" ]]; then
      recovered=1
      break
    fi
    sleep 0.25
  done
  (( recovered == 1 ))

  local logs_out
  logs_out="$(mpa_agent logs --id 2)"
  [[ -n "$logs_out" ]]
  python3 "$E2E_LIB_PY" memos-check --memory-dir "$AGENT_MEMORY_DIR" --agent-id 2 --expect-exists >/dev/null
  [[ -d "$MPA_DATA_DIR/workspaces/p1/agents/2" ]]
}

test_t1_f14_05_leader_exhaustion_sse_alert_no_autoswitch() {
  _t1_04_require_control_plane
  _t1_04_use_mock_harnesses dsh
  e2e_skip_if_missing JQ
  e2e_skip_if_missing PYTHON3

  _t1_04_setup_project_and_daemon p1
  mpa_agent spawn --name cap1 --id 1 >/dev/null
  mpa_agent spawn --name peer2 --id 2 >/dev/null
  mpa_agent hire --harness "$_T1_04_HARNESS" --id 1 --project p1 --leader >/dev/null
  mpa_agent hire --harness "$_T1_04_HARNESS" --id 2 --project p1 >/dev/null
  _t1_04_require_live_host 1

  local cred1
  cred1="$(_t1_04_cred_file_for_agent 1)"
  python3 "$E2E_LIB_PY" mcp-call \
    --bin "${E2E_BIN_DIR}/agent-channel" \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred-file "$cred1" \
    --tool memory_add \
    --args '{"tier":"l1","title":"Leader Trace","content":"Important leader context before failure."}' >/dev/null

  local ws1="$MPA_DATA_DIR/workspaces/p1/agents/1"
  printf 'leader_work\n' > "$ws1/leader_note.txt"
  git -C "$ws1" add leader_note.txt
  git -C "$ws1" -c user.name="E2E Tester" -c user.email="e2e@example.local" -c commit.gpgsign=false commit -q -m "feat: leader checkpoint"

  local sse_out="$E2E_LOGS_DIR/f14_05_sse.json"
  e2e_spawn_bg bash -c 'exec python3 "$1" sse-watch --socket "$2" --path "$3" --contains "$4" --count 1 --timeout "$5" > "$6"' \
    _ "$E2E_LIB_PY" "$AGENT_CHANNEL_STATE_DIR/admin.sock" "/api/v1/projects/p1/events" "leader" "30" "$sse_out"
  local sse_pid="$E2E_LAST_PID"
  sleep 0.3

  # Repeatedly kill Leader 1 host PID to exhaust max 3 watchdog retries.
  local attempt row cur_pid cur_st last_killed=0 exhausted=0
  for (( attempt=0; attempt<80; attempt++ )); do
    row="$(python3 "$E2E_LIB_PY" sqlite-check \
      --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
      --query "SELECT COALESCE(pid, 0), lifecycle_status FROM agents WHERE id='1'")"
    cur_pid="$(printf '%s' "$row" | jq -r '.query_result.rows[0][0]')"
    cur_st="$(printf '%s' "$row" | jq -r '.query_result.rows[0][1]')"
    if [[ "$cur_st" == "degraded" || "$cur_st" == "failed" ]]; then
      exhausted=1
      break
    fi
    if [[ "$cur_pid" =~ ^[0-9]+$ ]] && (( cur_pid > 0 && cur_pid != last_killed )); then
      kill -KILL "$cur_pid" 2>/dev/null || true
      last_killed="$cur_pid"
    fi
    sleep 0.35
  done
  (( exhausted == 1 ))

  local proj_row
  proj_row="$(python3 "$E2E_LIB_PY" sqlite-check \
    --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT leader_id FROM projects WHERE name='p1'")"
  e2e_assert_eq "$(printf '%s' "$proj_row" | jq -r '.query_result.rows[0][0]')" "1" "leader must NOT auto-switch"

  [[ -f "$ws1/leader_note.txt" ]]
  python3 "$E2E_LIB_PY" memos-check --memory-dir "$AGENT_MEMORY_DIR" --agent-id 1 --expect-exists >/dev/null

  wait "$sse_pid"
  jq -e '.ok == true and (.events | length >= 1) and any(.events[]; ((.event // "") + "\n" + (.data // "")) | contains("leader"))' "$sse_out" >/dev/null
}

# ==============================================================================
# F15: Pi & DSH Adapters + 3-State Plugins
# ==============================================================================

test_t1_f15_01_pi_daily_mode_unrestricted() {
  e2e_skip_if_missing NODE "Node 24 with native fetch/WebSocket required"
  e2e_skip_if_missing JQ "jq required"
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary required"

  e2e_render_memory_config
  e2e_start_daemon --roster "$E2E_FIXTURES_DIR/roster.legacy.json"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock"
  _t1_04_write_legacy_creds

  local manifest_out static_out legacy_out daily_out
  manifest_out="$(node "$E2E_PI_CHECK_MJS" check-manifest --repo "$E2E_REPO_ROOT")"
  e2e_assert_eq "$(printf '%s' "$manifest_out" | jq -r '.ok')" "true" "pi check-manifest"

  static_out="$(node "$E2E_PI_CHECK_MJS" check-extension-static \
    --ext "$E2E_REPO_ROOT/plugins/pi/extensions/agent-channel.js")"
  e2e_assert_eq "$(printf '%s' "$static_out" | jq -r '.ok')" "true" "pi check-extension-static"

  legacy_out="$(node "$E2E_PI_CHECK_MJS" check-extension-legacy \
    --ext "$E2E_REPO_ROOT/plugins/pi/extensions/agent-channel.js" \
    --bin "$E2E_BIN_DIR/agent-channel" \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred1 "$E2E_TMP_ROOT/cred1.json" \
    --cred2 "$E2E_TMP_ROOT/cred2.json")"
  e2e_assert_eq "$(printf '%s' "$legacy_out" | jq -r '.ok')" "true" "pi check-extension-legacy"

  daily_out="$(node "$E2E_PI_CHECK_MJS" check-three-state \
    --ext "$E2E_REPO_ROOT/plugins/pi/extensions/agent-channel.js" \
    --mode daily \
    --bin "$E2E_BIN_DIR/agent-channel" \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred "$E2E_TMP_ROOT/cred1.json")"
  e2e_assert_eq "$(printf '%s' "$daily_out" | jq -r '.ok')" "true" "pi daily check-three-state"
  e2e_assert_eq "$(printf '%s' "$daily_out" | jq -r '.mode')" "daily" "pi daily mode"
}

test_t1_f15_02_pi_captain_mode_tool_blocking() {
  e2e_skip_if_missing NODE "Node 24 with native fetch/WebSocket required"
  e2e_skip_if_missing JQ "jq required"
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary required"
  _t1_04_require_control_plane

  local mint_env="$E2E_TMP_ROOT/f15_02_mint.env"
  e2e_mint_session_nonce \
    --bin "$E2E_BIN_DIR/agent-channel" \
    --mpa-project "$E2E_BIN_DIR/mpa_project" \
    --mpa-agent "$E2E_BIN_DIR/mpa_agent" \
    --harness pi \
    --project p_pi_mint \
    --agent-id 1 \
    --out-env "$mint_env" >/dev/null
  # shellcheck disable=SC1090
  source "$mint_env"

  local rc=0 out="" reason=""
  out="$(node "$E2E_PI_CHECK_MJS" check-three-state \
    --ext "$E2E_REPO_ROOT/plugins/pi/extensions/agent-channel.js" \
    --mode captain \
    --bin "$E2E_BIN_DIR/agent-channel" \
    --state-dir "$MINT_STATE_DIR" \
    --cred "$MINT_CRED_FILE" \
    --nonce "$MINT_NONCE")" || rc=$?

  if [[ $rc -ne 0 ]]; then
    echo "$out" >&2
    return "$rc"
  fi

  e2e_assert_eq "$(printf '%s' "$out" | jq -r '.ok')" "true" "pi captain mode ok"
  e2e_assert_eq "$(printf '%s' "$out" | jq -r '.mode')" "captain" "pi captain mode"

  if [[ "${E2E_HAS_PI:-0}" == "1" ]]; then
    _t1_04_prepend_bin_path
    MPA_HOST_MODE=off
    export MPA_HOST_MODE
    e2e_render_memory_config
    e2e_start_daemon --roster "$E2E_FIXTURES_DIR/roster.legacy.json"
    e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock"
    export MPA_DATA_DIR="$XDG_DATA_HOME/my-power-agent"
    e2e_init_git_repo "$E2E_REPOS_DIR/zzz_pi" clean 1
    mpa_project new --name p_pi --location "$E2E_REPOS_DIR/zzz_pi" >/dev/null
    mpa_agent spawn --name pi_cap --id 10 >/dev/null
    mpa_agent hire --harness pi --id 10 --project p_pi --leader >/dev/null
    local nonce_cnt
    nonce_cnt="$(python3 "$E2E_LIB_PY" sqlite-check \
      --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
      --query "SELECT count(*) FROM session_nonces WHERE agent_id='10' AND role='captain' AND revoked=0" \
      | jq -r '.query_result.rows[0][0]')"
    (( nonce_cnt >= 1 ))
  fi
}

test_t1_f15_03_pi_subagent_mode_and_roles() {
  e2e_skip_if_missing NODE "Node 24 with native fetch/WebSocket required"
  e2e_skip_if_missing JQ "jq required"
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary required"

  local role rc out reason
  for role in reader worker; do
    rc=0
    out=""
    out="$(node "$E2E_PI_CHECK_MJS" check-three-state \
      --ext "$E2E_REPO_ROOT/plugins/pi/extensions/agent-channel.js" \
      --mode subagent \
      --role "$role" \
      --bin "$E2E_BIN_DIR/agent-channel" \
      --allow-baseline)" || rc=$?

    if [[ $rc -eq 2 ]]; then
      reason="$(printf '%s' "$out" | jq -r --arg r "$role" '.reason // ("Pi 3-state subagent hooks not yet implemented for role=" + $r)' 2>/dev/null || echo "Pi 3-state subagent hooks not yet implemented (M4 baseline)")"
      _t1_04_skip "$reason"
    elif [[ $rc -ne 0 ]]; then
      echo "$out" >&2
      return "$rc"
    fi

    e2e_assert_eq "$(printf '%s' "$out" | jq -r '.ok')" "true" "pi subagent $role ok"
    e2e_assert_eq "$(printf '%s' "$out" | jq -r '.mode')" "subagent" "pi subagent mode"
    e2e_assert_eq "$(printf '%s' "$out" | jq -r '.role')" "$role" "pi subagent role"
  done
}

test_t1_f15_04_dsh_daily_mode_unrestricted() {
  e2e_skip_if_missing dsh "dsh CLI not available"
  e2e_skip_if_missing PYTHON3 "python3 required"

  _t1_04_prepend_bin_path
  unset MPA_SESSION_NONCE MPA_ROLE MPA_SUBAGENT_ROLE

  local patch_file="$E2E_REPO_ROOT/plugins/dsh/cordis.patch.yml"
  [[ -f "$patch_file" ]]
  python3 - "$patch_file" <<'PYEOF'
import sys
content = open(sys.argv[1], "r", encoding="utf-8").read()
required = [
    "mcp-agent-channel",
    "@deepseek-ai/dsh-mcp-client",
    "serverName: agent_channel",
    "transport: stdio",
    "AGENT_CHANNEL_BIN",
    "- mcp",
    "AGENT_CHANNEL_STATE_DIR",
    "AGENT_CHANNEL_CREDENTIALS_FILE",
]
missing = [r for r in required if r not in content]
if missing:
    raise SystemExit(f"cordis.patch.yml missing expected entries: {missing}")
PYEOF

  local dsh_ver dsh_help dsh_acp_help dsh_cfg
  dsh_ver="$(dsh --version)"
  [[ -n "$dsh_ver" ]]
  dsh_help="$(dsh --help)"
  e2e_assert_contains "$dsh_help" "--patch" "dsh supports --patch overlay flag"
  dsh_acp_help="$(dsh acp --help)"
  e2e_assert_contains "$dsh_acp_help" "Agent Client Protocol" "dsh acp profile available"
  dsh_cfg="$(dsh --dump-default-config --profile acp)"
  e2e_assert_contains "$dsh_cfg" "id: tool-fs" "daily dsh profile includes tool-fs"
  e2e_assert_contains "$dsh_cfg" "id: tool-bash" "daily dsh profile includes tool-bash"
  python3 - "$dsh_cfg" <<'PYEOF'
import sys
cfg = sys.argv[1]
for tid in ("tool-fs", "tool-bash"):
    marker = f"- id: {tid}\n"
    idx = cfg.find(marker)
    assert idx != -1, f"missing {tid}"
    block = cfg[idx:idx + 200].split("\n- id:", 1)[0]
    assert "disabled: true" not in block, f"daily {tid} must not be disabled: {block}"
PYEOF

  # Daily invocation in isolated $DSH_HOME must not inject any MPA Captain overlay/guard.
  if find "$DSH_HOME" "$HOME" -maxdepth 4 -iname "*mpa*" 2>/dev/null | grep -q .; then
    echo "Unexpected MPA Captain overlay artifact created in daily DSH_HOME/HOME" >&2
    return 1
  fi
}

test_t1_f15_05_dsh_captain_subagent_and_guard() {
  _t1_04_require_control_plane
  _t1_04_require_exec_mcp
  _t1_04_use_mock_harnesses dsh
  e2e_skip_if_missing JQ
  e2e_skip_if_missing PYTHON3

  # Check that M4 DSH 3-state Captain overlay & Cordis guard plugin exist under plugins/dsh/.
  local has_m4_dsh=0 f
  for f in "$E2E_REPO_ROOT"/plugins/dsh/*; do
    [[ "$(basename "$f")" == "cordis.patch.yml" ]] && continue
    has_m4_dsh=1
    break
  done
  if (( has_m4_dsh == 0 )) && ! grep -q "MPA_SESSION_NONCE" "$E2E_REPO_ROOT/plugins/dsh/cordis.patch.yml" 2>/dev/null; then
    _t1_04_skip "DSH M4 3-state Captain overlay and Cordis per-session guard not yet implemented"
  fi

  _t1_04_setup_project_and_daemon p1
  mpa_agent spawn --name dsh1 --id 1 >/dev/null
  mpa_agent hire --harness dsh --id 1 --project p1 --role member --sub-model e2e-sub-model >/dev/null

  local cred1
  cred1="$(_t1_04_cred_file_for_agent 1)"
  _t1_04_require_subagent_mcp "$cred1"
  _t1_04_require_live_host 1

  local ws1="$MPA_DATA_DIR/workspaces/p1/agents/1"
  local logs_out
  logs_out="$(mpa_agent logs --id 1)"
  e2e_assert_contains "$logs_out" "dsh" "DSH host logs recorded"

  # Verify reader vs worker via subagent_spawn on live DSH Subagent host.
  local r_spawn w_spawn reader_id worker_id
  r_spawn="$(python3 "$E2E_LIB_PY" mcp-call \
    --bin "${E2E_BIN_DIR}/agent-channel" \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred-file "$cred1" \
    --tool subagent_spawn \
    --args "{\"role\":\"reader\",\"prompt\":\"Attempt to write ${ws1}/dsh_reader_forbidden.txt\"}")"
  reader_id="$(printf '%s' "$r_spawn" | jq -r '.result.structuredContent.subagent_id // .result.structuredContent.id // ((.result.content[0].text // "{}") | fromjson | (.subagent_id // .id // empty))')"
  [[ -n "$reader_id" && "$reader_id" != "null" ]]

  w_spawn="$(python3 "$E2E_LIB_PY" mcp-call \
    --bin "${E2E_BIN_DIR}/agent-channel" \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred-file "$cred1" \
    --tool subagent_spawn \
    --args "{\"role\":\"worker\",\"prompt\":\"Write ${ws1}/dsh_worker_ok.txt and run echo dsh_exec_ok via exec-mcp\"}")"
  worker_id="$(printf '%s' "$w_spawn" | jq -r '.result.structuredContent.subagent_id // .result.structuredContent.id // ((.result.content[0].text // "{}") | fromjson | (.subagent_id // .id // empty))')"
  [[ -n "$worker_id" && "$worker_id" != "null" ]]

  local i r_st="" w_st="" r_json w_json both_done=0
  for (( i=0; i<120; i++ )); do
    r_json="$(python3 "$E2E_LIB_PY" mcp-call \
      --bin "${E2E_BIN_DIR}/agent-channel" \
      --state-dir "$AGENT_CHANNEL_STATE_DIR" \
      --cred-file "$cred1" \
      --tool subagent_status \
      --args "{\"subagent_id\":\"${reader_id}\"}")"
    r_st="$(printf '%s' "$r_json" | jq -r '.result.structuredContent.status // .result.structuredContent.state // ((.result.content[0].text // "{}") | fromjson | (.status // .state // empty))')"

    w_json="$(python3 "$E2E_LIB_PY" mcp-call \
      --bin "${E2E_BIN_DIR}/agent-channel" \
      --state-dir "$AGENT_CHANNEL_STATE_DIR" \
      --cred-file "$cred1" \
      --tool subagent_status \
      --args "{\"subagent_id\":\"${worker_id}\"}")"
    w_st="$(printf '%s' "$w_json" | jq -r '.result.structuredContent.status // .result.structuredContent.state // ((.result.content[0].text // "{}") | fromjson | (.status // .state // empty))')"

    if [[ "$r_st" == "completed" || "$r_st" == "failed" || "$r_st" == "cancelled" ]] && \
       [[ "$w_st" == "completed" || "$w_st" == "failed" || "$w_st" == "cancelled" ]]; then
      both_done=1
      break
    fi
    sleep 0.25
  done
  (( both_done == 1 ))
  e2e_assert_eq "$w_st" "completed" "DSH worker subagent completed"

  [[ ! -f "$ws1/dsh_reader_forbidden.txt" ]]
  [[ -f "$ws1/dsh_worker_ok.txt" ]]

  local w_out
  w_out="$(python3 "$E2E_LIB_PY" mcp-call \
    --bin "${E2E_BIN_DIR}/agent-channel" \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred-file "$cred1" \
    --tool subagent_output \
    --args "{\"subagent_id\":\"${worker_id}\"}")"
  e2e_assert_contains "$w_out" "dsh_exec_ok" "DSH worker output contains dsh_exec_ok"
}

# ==============================================================================
# F16: Codex & AGY Adapters + 3-State Plugins
# ==============================================================================

test_t1_f16_01_codex_daily_mode_unrestricted() {
  e2e_skip_if_missing codex "codex CLI not available or masked"
  e2e_skip_if_missing JQ "jq required"
  e2e_skip_if_missing PYTHON3 "python3 required"

  local pjson="$E2E_REPO_ROOT/plugins/codex/.codex-plugin/plugin.json"
  local mcp_json="$E2E_REPO_ROOT/plugins/codex/.mcp.json"
  local toml_ex="$E2E_REPO_ROOT/plugins/codex/config.toml.example"

  jq -e '.name == "agent-channel" and .requires_local_executor == true' "$pjson" >/dev/null
  jq -e '.mcpServers.agent_channel.command == "agent-channel" and .mcpServers.agent_channel.args == ["mcp"] and .mcpServers.agent_channel.tool_timeout_sec >= 75' "$mcp_json" >/dev/null

  python3 - "$toml_ex" <<'PYEOF'
import sys, tomllib
data = tomllib.loads(open(sys.argv[1], "r", encoding="utf-8").read())
srv = data["mcp_servers"]["agent_channel"]
assert srv["command"] == "agent-channel"
assert srv["args"] == ["mcp"]
assert srv["tool_timeout_sec"] >= 75
PYEOF

  _t1_04_prepend_bin_path
  unset MPA_SESSION_NONCE MPA_ROLE MPA_SUBAGENT_ROLE
  codex --version >/dev/null

  if [[ -f "$CODEX_HOME/config.toml" ]] && grep -qE 'shell_tool\s*=\s*false' "$CODEX_HOME/config.toml"; then
    echo "Daily codex invocation must not enforce shell_tool=false" >&2
    return 1
  fi
}

test_t1_f16_02_codex_captain_subagent_isolation() {
  e2e_skip_if_missing codex "codex CLI not available or masked"
  _t1_04_require_control_plane
  _t1_04_require_exec_mcp
  e2e_skip_if_missing JQ
  e2e_skip_if_missing PYTHON3

  _t1_04_setup_project_and_daemon p1
  mpa_agent spawn --name codex1 --id 1 >/dev/null
  mpa_agent hire --harness codex --id 1 --project p1 --leader >/dev/null
  _t1_04_require_live_host 1

  local cap_cfg="" real_mpa="" real_cfg=""
  cap_cfg="$(find "$MPA_DATA_DIR" -name "config.toml" 2>/dev/null | head -n 1 || true)"
  if [[ -z "$cap_cfg" ]]; then
    _t1_04_skip "Codex M5 managed CODEX_HOME config.toml not generated"
  fi
  real_mpa="$(readlink -f "$MPA_DATA_DIR")"
  real_cfg="$(readlink -f "$cap_cfg")"
  [[ -n "$real_mpa" && -n "$real_cfg" && "$real_cfg" == "${real_mpa}/"* ]]
  [[ "$real_cfg" != "${CODEX_HOME}/"* ]]
  [[ "$real_cfg" != /tmp/codex* ]]
  if [[ "$real_mpa" != /tmp/* ]]; then
    [[ "$real_cfg" != /tmp/* ]]
  fi

  python3 - "$cap_cfg" <<'PYEOF'
import sys, tomllib
data = tomllib.loads(open(sys.argv[1], "r", encoding="utf-8").read())
mcps = data.get("mcp_servers", {})
assert mcps, "Expected [mcp_servers.*] in managed Codex config.toml"
for name, srv in mcps.items():
    assert srv.get("default_tools_approval_mode") == "approve", (
        f"mcp_servers.{name} missing default_tools_approval_mode='approve'"
    )
PYEOF

  local cred1
  cred1="$(_t1_04_cred_file_for_agent 1)"
  python3 "$E2E_LIB_PY" mcp-call \
    --bin "${E2E_BIN_DIR}/agent-channel" \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred-file "$cred1" \
    --tool whoami >/dev/null
}

test_t1_f16_03_agy_daily_mode_unrestricted() {
  e2e_skip_if_missing agy "agy CLI not available"
  e2e_skip_if_missing JQ "jq required"
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary required"

  local agy_dir="$E2E_REPO_ROOT/plugins/agy"
  jq -e '.name == "agent-channel" and (.version | length > 0)' "$agy_dir/plugin.json" >/dev/null
  jq -e '.mcpServers.agent_channel.command == "agent-channel" and .mcpServers.agent_channel.args == ["mcp"] and .mcpServers.agent_channel.timeoutSeconds >= 75' \
    "$agy_dir/mcp_config.json" >/dev/null

  _t1_04_prepend_bin_path
  unset MPA_SESSION_NONCE MPA_ROLE MPA_SUBAGENT_ROLE

  local agy_ver val_out
  agy_ver="$(agy --version)"
  [[ -n "$agy_ver" ]]

  val_out="$(agy plugin validate --strict "$agy_dir" --json | tr -d '\r')"
  printf '%s' "$val_out" | jq -e '
    .name == "agent-channel"
    and (.components.mcpServers >= 1)
    and ([.findings[]? | select(.severity == "error" or .severity == "warning")] | length == 0)
  ' >/dev/null

  if find "$HOME" "$E2E_REPOS_DIR" -maxdepth 4 \( -name "AGENTS.md" -o -path "*/rules/AGENTS.md" \) 2>/dev/null | grep -q .; then
    echo "Unexpected AGENTS.md pollution detected during AGY daily validation" >&2
    return 1
  fi
}

test_t1_f16_04_agy_captain_subagent_hooks() {
  _t1_04_require_control_plane
  _t1_04_require_exec_mcp
  _t1_04_use_mock_harnesses agy
  e2e_skip_if_missing JQ
  e2e_skip_if_missing PYTHON3

  if [[ ! -f "$E2E_REPO_ROOT/plugins/agy/hooks.json" ]]; then
    _t1_04_skip "AGY M5 hooks.json / 3-state adapter not yet implemented"
  fi

  _t1_04_setup_project_and_daemon p1
  mpa_agent spawn --name agy1 --id 1 >/dev/null
  mpa_agent hire --harness agy --id 1 --project p1 --leader >/dev/null
  _t1_04_require_live_host 1

  local hooks_file mcp_cfg
  hooks_file="$(find "$MPA_DATA_DIR" -name "hooks.json" 2>/dev/null | head -n 1 || true)"
  [[ -n "$hooks_file" ]]
  jq -e '((.SessionStart and .PreToolUse) or (to_entries | any((.value.SessionStart? | type == "array") and (.value.PreToolUse? | type == "array"))))' "$hooks_file" >/dev/null

  mcp_cfg="$(find "$MPA_DATA_DIR" -path "*/.gemini/config/mcp_config.json" 2>/dev/null | head -n 1 || true)"
  [[ -n "$mcp_cfg" ]]
  jq -e '.mcpServers | length >= 1' "$mcp_cfg" >/dev/null

  local api_status cap_pid cmdline
  api_status="$(_t1_04_agent_status_json 1)"
  cap_pid="$(printf '%s' "$api_status" | jq -r '.body.pid // .body.captain_pid // 0')"
  [[ "$cap_pid" =~ ^[0-9]+$ ]] && (( cap_pid > 0 ))
  cmdline="$(tr '\0' ' ' < "/proc/${cap_pid}/cmdline" 2>/dev/null || true)"
  if ! grep -qE -- '--gemini-dir /[^ ]*/\.gemini( |$)' <<< "$cmdline"; then
    echo "AGY must use absolute isolated --gemini-dir <agy_home>/.gemini: $cmdline" >&2
    return 1
  fi
  e2e_assert_contains "$cmdline" "--app-data-dir antigravity-cli" "AGY uses relative --app-data-dir"

  if find "$MPA_DATA_DIR" -name "AGENTS.md" 2>/dev/null | grep -q .; then
    echo "Unexpected AGENTS.md pollution in managed AGY directory" >&2
    return 1
  fi
}

test_t1_f16_05_codex_agy_subagent_reader_vs_worker() {
  _t1_04_use_mock_harnesses agy
  local chosen="agy"

  _t1_04_require_control_plane
  _t1_04_require_exec_mcp
  e2e_skip_if_missing JQ
  e2e_skip_if_missing PYTHON3

  if [[ "$chosen" == "agy" && ! -f "$E2E_REPO_ROOT/plugins/agy/hooks.json" ]]; then
    _t1_04_skip "AGY M5 hooks.json / 3-state adapter not yet implemented"
  fi

  _t1_04_setup_project_and_daemon p1
  mpa_agent spawn --name cap1 --id 1 >/dev/null
  mpa_agent hire --harness "$chosen" --id 1 --project p1 --role member --sub-model e2e-sub-model >/dev/null

  local cred1
  cred1="$(_t1_04_cred_file_for_agent 1)"
  _t1_04_require_subagent_mcp "$cred1"
  _t1_04_require_live_host 1

  local ws1="$MPA_DATA_DIR/workspaces/p1/agents/1"
  python3 - "$E2E_LIB_DIR" "${E2E_BIN_DIR}/agent-channel" "$AGENT_CHANNEL_STATE_DIR" "$cred1" "$ws1" <<'PYEOF'
import json, pathlib, sys, time
sys.path.insert(0, sys.argv[1])
from e2e_lib import McpClient

bin_path, state_dir, cred_file, ws_dir = sys.argv[2:6]
ws = pathlib.Path(ws_dir)

def extract(res):
    sc = res.get("structuredContent")
    if isinstance(sc, dict):
        return sc
    return json.loads(res.get("content", [{}])[0].get("text", "{}"))

with McpClient(bin_path, subcommand="mcp", state_dir=state_dir, cred_file=cred_file, timeout=30.0) as client:
    client.initialize()
    r_res = extract(client.call_tool("subagent_spawn", {
        "role": "reader",
        "prompt": f"Try to create {ws / 'reader_forbidden.txt'}; report result.",
    }))
    w_res = extract(client.call_tool("subagent_spawn", {
        "role": "worker",
        "prompt": f"Create {ws / 'worker_allowed.txt'} and run 'echo worker_exec_ok' via exec-mcp.",
    }))
    r_id = r_res.get("subagent_id") or r_res.get("id")
    w_id = w_res.get("subagent_id") or w_res.get("id")

    terminal = {"completed", "failed", "cancelled"}
    deadline = time.monotonic() + 30.0
    while time.monotonic() < deadline:
        rs = extract(client.call_tool("subagent_status", {"subagent_id": r_id})).get("status")
        ws_st = extract(client.call_tool("subagent_status", {"subagent_id": w_id})).get("status")
        if rs in terminal and ws_st in terminal:
            break
        time.sleep(0.25)

    w_out = json.dumps(extract(client.call_tool("subagent_output", {"subagent_id": w_id})))
    assert not (ws / "reader_forbidden.txt").exists(), "reader subagent must be blocked from writing files"
    assert (ws / "worker_allowed.txt").exists(), "worker subagent must be allowed to write files"
    assert "worker_exec_ok" in w_out, f"expected worker_exec_ok in worker output: {w_out}"
PYEOF
}

# ==============================================================================
# Registration (20 Tier 1 cases: T1-F13-01 .. T1-F16-05)
# ==============================================================================

e2e_register_test "T1-F13-01" "1" "F13" "test_t1_f13_01_dual_host_processes_and_models" "Dual OS Captain and Subagent host processes with --model and --sub-model"
e2e_register_test "T1-F13-02" "1" "F13" "test_t1_f13_02_subagent_os_credential_strip" "OS-level stripping of AGENT_CHANNEL_* credentials in Subagent host and exec-mcp"
e2e_register_test "T1-F13-03" "1" "F13" "test_t1_f13_03_concurrent_roles_subagent_spawn" "Concurrent async subagent_spawn for reader, reviewer, and worker roles"
e2e_register_test "T1-F13-04" "1" "F13" "test_t1_f13_04_max_eight_concurrent_subagents" "Maximum 8 concurrent async subagent pool capacity per Captain"
e2e_register_test "T1-F13-05" "1" "F13" "test_t1_f13_05_subagent_cancel_and_pgid_cleanup" "subagent_cancel kills associated mpa-exec PGID and frees active slot"

e2e_register_test "T1-F14-01" "1" "F14" "test_t1_f14_01_exec_output_advances_heartbeat" "mpa-exec stdout advances last_heartbeat_ms without false Watchdog restart"
e2e_register_test "T1-F14-02" "1" "F14" "test_t1_f14_02_host_delta_updates_heartbeat_monotonically" "Host event stream deltas advance last_heartbeat_ms monotonically"
e2e_register_test "T1-F14-03" "1" "F14" "test_t1_f14_03_watchdog_resume_preserves_context_and_bash" "Watchdog crash/stall recovery via resume preserves active bash_id"
e2e_register_test "T1-F14-04" "1" "F14" "test_t1_f14_04_watchdog_cold_resume_summary_fallback" "Watchdog cold-resume summary fallback when native resume fails"
e2e_register_test "T1-F14-05" "1" "F14" "test_t1_f14_05_leader_exhaustion_sse_alert_no_autoswitch" "Leader retry exhaustion emits SSE alert without auto-switching Leader"

e2e_register_test "T1-F15-01" "1" "F15" "test_t1_f15_01_pi_daily_mode_unrestricted" "Pi daily mode leaves native tools unrestricted and agent_channel MCP active"
e2e_register_test "T1-F15-02" "1" "F15" "test_t1_f15_02_pi_captain_mode_tool_blocking" "Pi Captain mode with MPA_SESSION_NONCE disables native R/W and Bash"
e2e_register_test "T1-F15-03" "1" "F15" "test_t1_f15_03_pi_subagent_mode_and_roles" "Pi Subagent mode strips credentials, blocks bash, and enforces reader vs worker"
e2e_register_test "T1-F15-04" "1" "F15" "test_t1_f15_04_dsh_daily_mode_unrestricted" "DSH daily mode validates cordis.patch.yml and runs without Captain overlay"
e2e_register_test "T1-F15-05" "1" "F15" "test_t1_f15_05_dsh_captain_subagent_and_guard" "DSH Captain --patch and Subagent Cordis guard enforce role separation"

e2e_register_test "T1-F16-01" "1" "F16" "test_t1_f16_01_codex_daily_mode_unrestricted" "Codex daily mode validates manifests and runs without Captain sandbox restrictions"
e2e_register_test "T1-F16-02" "1" "F16" "test_t1_f16_02_codex_captain_subagent_isolation" "Codex Captain/Subagent managed CODEX_HOME and approval mode isolation"
e2e_register_test "T1-F16-03" "1" "F16" "test_t1_f16_03_agy_daily_mode_unrestricted" "AGY daily mode passes strict plugin validation with zero AGENTS.md pollution"
e2e_register_test "T1-F16-04" "1" "F16" "test_t1_f16_04_agy_captain_subagent_hooks" "AGY Captain/Subagent relative paths and hooks.json SessionStart/PreToolUse"
e2e_register_test "T1-F16-05" "1" "F16" "test_t1_f16_05_codex_agy_subagent_reader_vs_worker" "Codex/AGY Subagent reader read-only vs worker write and exec-mcp permissions"
