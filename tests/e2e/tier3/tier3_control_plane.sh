#!/usr/bin/env bash
# Tier 3 Pairwise E2E Tests: Control Plane, Store, MemOS, Admin API, hub.git
# Cases: T3-PW-01, T3-PW-02, T3-PW-03, T3-PW-04, T3-PW-05, T3-PW-09, T3-PW-18

if [[ -z "${E2E_LIB_DIR:-}" ]]; then
  # shellcheck source=tests/e2e/lib/common.sh
  source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib/common.sh"
fi

_t3cp_skip() {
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

_t3cp_bin_dir() {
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

_t3cp_pick_any_harness() {
  if [[ "${E2E_HAS_DSH:-0}" == "1" ]]; then
    printf 'dsh\n'
  elif [[ "${E2E_HAS_AGY:-0}" == "1" ]]; then
    printf 'agy\n'
  elif [[ "${E2E_HAS_PI:-0}" == "1" ]]; then
    printf 'pi\n'
  elif [[ "${E2E_HAS_CODEX:-0}" == "1" ]]; then
    printf 'codex\n'
  else
    printf 'dsh\n'
  fi
}

_t3cp_track_state_daemons() {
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

_t3cp_mcp_has_tools() {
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

_t3cp_mcp_extract_json() {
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

t3_pw_01_auto_daemon_reserved_id0() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary missing"
  e2e_skip_if_missing MPA_AGENT "mpa_agent binary missing"
  e2e_skip_if_missing MPA_PROJECT "mpa_project binary missing"
  e2e_skip_if_missing PYTHON3 "python3 (sqlite3/websockets/requests) missing"
  e2e_skip_if_missing GIT "git missing"

  local bin_dir
  bin_dir="$(_t3cp_bin_dir)"
  e2e_render_memory_config "$AGENT_CHANNEL_STATE_DIR/memory-config.json" "$AGENT_MEMORY_DIR"

  [[ ! -e "$AGENT_CHANNEL_STATE_DIR/admin.sock" ]] || { echo "admin.sock unexpectedly pre-exists" >&2; return 1; }
  [[ ! -e "$AGENT_CHANNEL_STATE_DIR/channel.sock" ]] || { echo "channel.sock unexpectedly pre-exists" >&2; return 1; }

  local rc=0 out=""
  out="$("$bin_dir/mpa_agent" spawn --name human --id 0 2>&1)" || rc=$?
  _t3cp_track_state_daemons "$AGENT_CHANNEL_STATE_DIR"
  if [[ "$rc" -eq 0 ]]; then
    echo "Expected mpa_agent spawn --id 0 to fail, but got rc=0: $out" >&2
    return 1
  fi
  python3 - "$out" <<'PYEOF'
import sys
txt = sys.argv[1].lower()
if not ("0" in txt or "human" in txt or "reserved" in txt):
    raise SystemExit(f"Expected reserved human ID error message, got: {sys.argv[1]}")
PYEOF

  # Ensure auto-daemon is running via first valid CLI call if spawn --id 0 rejected client-side
  if [[ ! -S "$AGENT_CHANNEL_STATE_DIR/admin.sock" ]]; then
    "$bin_dir/mpa_project" list >/dev/null
    _t3cp_track_state_daemons "$AGENT_CHANNEL_STATE_DIR"
  fi

  [[ -S "$AGENT_CHANNEL_STATE_DIR/admin.sock" ]] || { echo "admin.sock not created by auto-daemon" >&2; return 1; }
  [[ -S "$AGENT_CHANNEL_STATE_DIR/channel.sock" ]] || { echo "channel.sock not created by auto-daemon" >&2; return 1; }
  [[ -f "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" ]] || { echo "mailbox.sqlite3 not created by auto-daemon" >&2; return 1; }
  e2e_assert_file_mode "$AGENT_CHANNEL_STATE_DIR" "700"

  local health_json
  health_json="$(python3 "$E2E_LIB_PY" uds-http --socket "$AGENT_CHANNEL_STATE_DIR/admin.sock" --expect-status 200 /api/v1/health)"
  e2e_assert_contains "$health_json" '"api_version": "v1"' "health api_version"

  [[ ! -e "$AGENT_MEMORY_DIR/agents/0" ]] || { echo "MemOS agents/0 must never be created" >&2; return 1; }

  # Dynamic spawn without restarting daemon
  "$bin_dir/mpa_agent" spawn --name alice --id 1 >/dev/null
  _t3cp_track_state_daemons "$AGENT_CHANNEL_STATE_DIR"

  local cred1="$AGENT_CHANNEL_STATE_DIR/credentials/agent-1.json"
  e2e_assert_file_mode "$cred1" "600"

  local who_raw who_json
  who_raw="$(python3 "$E2E_LIB_PY" mcp-call \
    --bin "$bin_dir/agent-channel" \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred-file "$cred1" \
    --tool whoami)"
  who_json="$(_t3cp_mcp_extract_json "$who_raw")"
  python3 - "$who_json" <<'PYEOF'
import json, sys
d = json.loads(sys.argv[1])
assert d.get("ok") is True and d.get("agent_id") == "1", f"unexpected whoami: {d}"
PYEOF

  local sql_out
  sql_out="$(python3 "$E2E_LIB_PY" sqlite-check \
    --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --expect-wal \
    --expect-tables agents,projects,project_members,human_questions,git_grants \
    --query "SELECT id FROM agents ORDER BY id")"
  python3 - "$sql_out" <<'PYEOF'
import json, sys
rows = json.loads(sys.argv[1])["query_result"]["rows"]
ids = [r[0] for r in rows]
assert "1" in ids and "0" not in ids, f"unexpected agents table rows: {ids}"
PYEOF
}

t3_pw_02_store_ops_leader_guard_restart() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary missing"
  e2e_skip_if_missing MPA_PROJECT "mpa_project binary missing"
  e2e_skip_if_missing MPA_AGENT "mpa_agent binary missing"
  e2e_skip_if_missing PYTHON3 "python3 missing"
  e2e_skip_if_missing GIT "git missing"

  local bin_dir harness
  bin_dir="$(_t3cp_bin_dir)"
  harness="$(_t3cp_pick_any_harness)"
  export MPA_HOST_MODE=off
  e2e_render_memory_config "$AGENT_CHANNEL_STATE_DIR/memory-config.json" "$AGENT_MEMORY_DIR"

  e2e_start_daemon --bin "$bin_dir/agent-channel" --admin-http "127.0.0.1:0"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock"

  "$bin_dir/mpa_agent" spawn --name lead1 --id 1 >/dev/null
  "$bin_dir/mpa_agent" spawn --name peer2 --id 2 >/dev/null
  local cred1="$AGENT_CHANNEL_STATE_DIR/credentials/agent-1.json"
  local cred2="$AGENT_CHANNEL_STATE_DIR/credentials/agent-2.json"

  if ! _t3cp_mcp_has_tools "$bin_dir/agent-channel" "$AGENT_CHANNEL_STATE_DIR" "$cred1" ask_human question_status; then
    _t3cp_skip "M3 Captain MCP tools ask_human/question_status not yet exposed"
  fi

  local zzz="$E2E_REPOS_DIR/zzz_pw02"
  e2e_init_git_repo "$zzz" clean 0
  "$bin_dir/mpa_project" new --name p1 --location "$zzz" >/dev/null
  "$bin_dir/mpa_agent" hire --harness "$harness" --id 1 --project p1 --leader >/dev/null
  "$bin_dir/mpa_agent" hire --harness "$harness" --id 2 --project p1 >/dev/null

  # Non-leader peer 2 must be blocked from ask_human and direct send to "0"
  local peer_ask_rc=0
  python3 "$E2E_LIB_PY" mcp-call \
    --bin "$bin_dir/agent-channel" \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred-file "$cred2" \
    --tool ask_human \
    --args '{"prompt":"Can peer ask directly?"}' >/dev/null 2>&1 || peer_ask_rc=$?
  [[ "$peer_ask_rc" -ne 0 ]] || { echo "Expected peer ask_human to be rejected" >&2; return 1; }

  local peer_send0_rc=0
  python3 "$E2E_LIB_PY" mcp-call \
    --bin "$bin_dir/agent-channel" \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred-file "$cred2" \
    --tool send \
    --args '{"to":"0","request_id":"pw02-peer-to-0","payload":{"hi":"forbidden"}}' >/dev/null 2>&1 || peer_send0_rc=$?
  [[ "$peer_send0_rc" -ne 0 ]] || { echo "Expected peer send(to=0) to be rejected" >&2; return 1; }

  # Leader 1 calls ask_human
  local ask_raw ask_json qid
  ask_raw="$(python3 "$E2E_LIB_PY" mcp-call \
    --bin "$bin_dir/agent-channel" \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred-file "$cred1" \
    --tool ask_human \
    --args '{"prompt":"Approve architecture design?","options":["Yes","No"]}')"
  ask_json="$(_t3cp_mcp_extract_json "$ask_raw")"
  qid="$(python3 - "$ask_json" <<'PYEOF'
import json, sys
d = json.loads(sys.argv[1])
assert d.get("ok") is True, f"ask_human failed: {d}"
qid = d.get("question_id") or d.get("id") or (d.get("question") or {}).get("id")
assert qid, f"missing question_id in {d}"
print(qid)
PYEOF
)"

  local sql_pending
  sql_pending="$(python3 "$E2E_LIB_PY" sqlite-check \
    --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --expect-wal \
    --query "SELECT id, asked_by, status FROM human_questions WHERE id = '$qid'")"
  python3 - "$sql_pending" "$qid" <<'PYEOF'
import json, sys
rows = json.loads(sys.argv[1])["query_result"]["rows"]
assert len(rows) == 1 and rows[0][0] == sys.argv[2] and rows[0][1] == "1" and rows[0][2] == "pending", rows
PYEOF

  "$bin_dir/mpa_project" answer --name p1 --qid "$qid" "Approved" >/dev/null

  # Restart daemon and confirm state persists
  kill -TERM "$E2E_DAEMON_PID" 2>/dev/null || true
  wait "$E2E_DAEMON_PID" 2>/dev/null || true
  e2e_start_daemon --bin "$bin_dir/agent-channel" --admin-http "127.0.0.1:0"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock"

  local qs_raw qs_json
  qs_raw="$(python3 "$E2E_LIB_PY" mcp-call \
    --bin "$bin_dir/agent-channel" \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred-file "$cred1" \
    --tool question_status \
    --args "{\"question_id\":\"$qid\"}")"
  qs_json="$(_t3cp_mcp_extract_json "$qs_raw")"
  python3 - "$qs_json" <<'PYEOF'
import json, sys
d = json.loads(sys.argv[1])
q = d.get("question") if isinstance(d.get("question"), dict) else d
assert d.get("ok") is True, d
assert q.get("status") == "answered", f"expected answered, got {d}"
assert q.get("answer_text") == "Approved", f"expected Approved, got {d}"
PYEOF
}

t3_pw_03_memos_lifecycle_agent_cli() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary missing"
  e2e_skip_if_missing MPA_PROJECT "mpa_project binary missing"
  e2e_skip_if_missing MPA_AGENT "mpa_agent binary missing"
  e2e_skip_if_missing PYTHON3 "python3 missing"
  e2e_skip_if_missing GIT "git missing"

  local bin_dir harness
  bin_dir="$(_t3cp_bin_dir)"
  harness="$(_t3cp_pick_any_harness)"
  export MPA_HOST_MODE=off
  e2e_render_memory_config "$AGENT_CHANNEL_STATE_DIR/memory-config.json" "$AGENT_MEMORY_DIR"

  e2e_start_daemon --bin "$bin_dir/agent-channel" --admin-http "127.0.0.1:0"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock"

  local zzz1="$E2E_REPOS_DIR/zzz1_pw03"
  local zzz2="$E2E_REPOS_DIR/zzz2_pw03"
  e2e_init_git_repo "$zzz1" clean 0
  e2e_init_git_repo "$zzz2" clean 0
  "$bin_dir/mpa_project" new --name p1 --location "$zzz1" >/dev/null
  "$bin_dir/mpa_project" new --name p2 --location "$zzz2" >/dev/null

  "$bin_dir/mpa_agent" spawn --name mem1 --id 1 >/dev/null
  local cred1="$AGENT_CHANNEL_STATE_DIR/credentials/agent-1.json"
  "$bin_dir/mpa_agent" hire --harness "$harness" --id 1 --project p1 --leader >/dev/null

  python3 "$E2E_LIB_PY" mcp-call \
    --bin "$bin_dir/agent-channel" \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred-file "$cred1" \
    --tool memory_add \
    --args '{"tier":"l1","title":"Trace1","content":"pw03_l1_trace_alpha","task_id":"task-pw03"}' >/dev/null

  python3 "$E2E_LIB_PY" mcp-call \
    --bin "$bin_dir/agent-channel" \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred-file "$cred1" \
    --tool memory_add \
    --args '{"tier":"l2","title":"Policy1","content":"pw03_persistent_policy_token"}' >/dev/null

  python3 "$E2E_LIB_PY" mcp-call \
    --bin "$bin_dir/agent-channel" \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred-file "$cred1" \
    --tool kb_upsert \
    --args '{"doc_id":"pw03_shared_doc","title":"Shared KB","content":"pw03_shared_kb_token"}' >/dev/null

  # 1-agent-to-1-project invariant
  local second_hire_rc=0
  "$bin_dir/mpa_agent" hire --harness "$harness" --id 1 --project p2 --leader >/dev/null 2>&1 || second_hire_rc=$?
  [[ "$second_hire_rc" -ne 0 ]] || { echo "Expected hiring already-hired agent 1 into p2 to fail" >&2; return 1; }

  # In-project kill blocked
  local kill_hired_rc=0
  "$bin_dir/mpa_agent" kill --id 1 --confirm-id 1 >/dev/null 2>&1 || kill_hired_rc=$?
  [[ "$kill_hired_rc" -ne 0 ]] || { echo "Expected kill while hired in p1 to be blocked" >&2; return 1; }

  # Fire preserves memory and triggers consolidation
  "$bin_dir/mpa_agent" fire --id 1 >/dev/null
  python3 "$E2E_LIB_PY" memos-check --memory-dir "$AGENT_MEMORY_DIR" --agent-id 1 --expect-exists >/dev/null

  # Re-hire into p2 preserves memories seamlessly
  "$bin_dir/mpa_agent" hire --harness "$harness" --id 1 --project p2 --leader >/dev/null
  local srch_raw srch_json
  srch_raw="$(python3 "$E2E_LIB_PY" mcp-call \
    --bin "$bin_dir/agent-channel" \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred-file "$cred1" \
    --tool memory_search \
    --args '{"query":"pw03_persistent_policy_token","scopes":["l1","l2","l3"]}')"
  srch_json="$(_t3cp_mcp_extract_json "$srch_raw")"
  python3 - "$srch_json" <<'PYEOF'
import json, sys
d = json.loads(sys.argv[1])
assert d.get("ok") is True and len(d.get("hits", [])) >= 1, f"expected memory carried to p2: {d}"
PYEOF

  # Fire then kill physically purges agent 1 MemOS while keeping shared KB intact
  "$bin_dir/mpa_agent" fire --id 1 >/dev/null
  "$bin_dir/mpa_agent" kill --id 1 --confirm-id 1 >/dev/null

  python3 "$E2E_LIB_PY" memos-check --memory-dir "$AGENT_MEMORY_DIR" --agent-id 1 --expect-deleted >/dev/null
  [[ ! -e "$cred1" ]] || { echo "Expected agent-1 credentials file deleted after kill" >&2; return 1; }
  [[ -f "$AGENT_MEMORY_DIR/shared/kb.sqlite3" ]] || { echo "Expected shared/kb.sqlite3 preserved" >&2; return 1; }

  local tok
  tok="$(cat "$E2E_ADMIN_TOKEN_FILE")"
  python3 "$E2E_LIB_PY" bearer-http --token "$tok" --expect-status 200 \
    "$E2E_ADMIN_HTTP_URL/api/v1/kb/documents/pw03_shared_doc" >/dev/null
}

t3_pw_04_project_cli_sse_ws_events() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary missing"
  e2e_skip_if_missing MPA_PROJECT "mpa_project binary missing"
  e2e_skip_if_missing MPA_AGENT "mpa_agent binary missing"
  e2e_skip_if_missing PYTHON3 "python3 missing"
  e2e_skip_if_missing GIT "git missing"

  local bin_dir harness
  bin_dir="$(_t3cp_bin_dir)"
  harness="$(_t3cp_pick_any_harness)"
  export MPA_HOST_MODE=off
  e2e_render_memory_config "$AGENT_CHANNEL_STATE_DIR/memory-config.json" "$AGENT_MEMORY_DIR"

  e2e_start_daemon --bin "$bin_dir/agent-channel" --admin-http "127.0.0.1:0"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock"

  local tok proj_probe_rc=0
  tok="$(cat "$E2E_ADMIN_TOKEN_FILE")"
  python3 "$E2E_LIB_PY" bearer-http --token "$tok" --expect-status 200 "$E2E_ADMIN_HTTP_URL/api/v1/projects" >/dev/null 2>&1 || proj_probe_rc=$?
  if [[ "$proj_probe_rc" -ne 0 ]]; then
    _t3cp_skip "M2.2 /api/v1/projects REST routes not yet implemented"
  fi

  local zzz="$E2E_REPOS_DIR/zzz_pw04"
  e2e_init_git_repo "$zzz" clean 0
  "$bin_dir/mpa_project" new --name p1 --location "$zzz" >/dev/null

  local sse_probe_rc=0
  python3 "$E2E_LIB_PY" sse-watch --url "$E2E_ADMIN_HTTP_URL/api/v1/projects/p1/events" --token "$tok" --count 0 --timeout 5 >/dev/null 2>&1 || sse_probe_rc=$?
  if [[ "$sse_probe_rc" -ne 0 ]]; then
    _t3cp_skip "M2.2 /api/v1/projects/{name}/events SSE/WS route not yet implemented"
  fi

  "$bin_dir/mpa_agent" spawn --name p1_a1 --id 1 >/dev/null
  "$bin_dir/mpa_agent" spawn --name p1_a2 --id 2 >/dev/null
  "$bin_dir/mpa_agent" hire --harness "$harness" --id 1 --project p1 --leader >/dev/null
  "$bin_dir/mpa_agent" hire --harness "$harness" --id 2 --project p1 >/dev/null

  local sse_out="$E2E_LOGS_DIR/pw04_sse.json"
  local ws_out="$E2E_LOGS_DIR/pw04_ws.json"
  local ws_url="${E2E_ADMIN_HTTP_URL/http:/ws:}/api/v1/projects/p1/events"

  e2e_spawn_bg bash -c "exec python3 \"\$1\" sse-watch --url \"\$2\" --token \"\$3\" --count 4 --timeout 15 > \"\$4\"" _ \
    "$E2E_LIB_PY" "$E2E_ADMIN_HTTP_URL/api/v1/projects/p1/events" "$tok" "$sse_out"
  local sse_pid="$E2E_LAST_PID"

  e2e_spawn_bg bash -c "exec python3 \"\$1\" ws-watch --url \"\$2\" --token \"\$3\" --count 4 --timeout 15 > \"\$4\"" _ \
    "$E2E_LIB_PY" "$ws_url" "$tok" "$ws_out"
  local ws_pid="$E2E_LAST_PID"

  # Wait until both sse-watch and ws-watch have established TCP sockets to the daemon port
  python3 - "$E2E_ADMIN_HTTP_URL" "$sse_pid" "$ws_pid" <<'PYEOF'
import os, sys, time, urllib.parse

url, sse_pid, ws_pid = sys.argv[1], int(sys.argv[2]), int(sys.argv[3])
port = urllib.parse.urlsplit(url).port
if not port:
    time.sleep(0.5)
    sys.exit(0)

target_port_hex = f"{port:04X}"

def proc_connected(pid: int) -> bool:
    fd_dir = f"/proc/{pid}/fd"
    if not os.path.isdir(fd_dir):
        return False
    inodes = set()
    try:
        for name in os.listdir(fd_dir):
            try:
                link = os.readlink(os.path.join(fd_dir, name))
            except OSError:
                continue
            if link.startswith("socket:[") and link.endswith("]"):
                inodes.add(link[8:-1])
    except OSError:
        return False
    if not inodes:
        return False
    for tbl in ("/proc/net/tcp", "/proc/net/tcp6"):
        if not os.path.isfile(tbl):
            continue
        try:
            with open(tbl, "r", encoding="utf-8", errors="replace") as fh:
                next(fh, None)
                for line in fh:
                    cols = line.split()
                    if len(cols) < 10:
                        continue
                    rem_addr, state, inode = cols[2], cols[3], cols[9]
                    if state == "01" and inode in inodes and rem_addr.endswith(":" + target_port_hex):
                        return True
        except OSError:
            continue
    return False

deadline = time.monotonic() + 5.0
while time.monotonic() < deadline:
    for p in (sse_pid, ws_pid):
        try:
            os.kill(p, 0)
        except OSError as exc:
            raise SystemExit(f"Watcher pid={p} exited before connecting: {exc}")
    if proc_connected(sse_pid) and proc_connected(ws_pid):
        time.sleep(0.15)
        sys.exit(0)
    time.sleep(0.05)
# Fallback settle if /proc/net/tcp is restricted
time.sleep(0.4)
PYEOF

  "$bin_dir/mpa_project" send --name p1 "pw04_human_directive" >/dev/null
  "$bin_dir/mpa_project" pause --name p1 >/dev/null
  "$bin_dir/mpa_project" resume --name p1 >/dev/null
  "$bin_dir/mpa_project" set-leader --name p1 --id 2 >/dev/null

  wait "$sse_pid"
  wait "$ws_pid"

  python3 - "$sse_out" "$ws_out" <<'PYEOF'
import json, re, sys
sse = json.load(open(sys.argv[1]))
ws = json.load(open(sys.argv[2]))
assert sse.get("ok") is True and len(sse.get("events", [])) >= 4, sse
assert ws.get("ok") is True and len(ws.get("frames", [])) >= 4, ws

sse_items = sse["events"]
ws_items = [str(fr) for fr in ws["frames"]]
sse_blob = "\n".join(json.dumps(ev) for ev in sse_items)
ws_blob = "\n".join(ws_items)

TS_KEYS = {"ts", "timestamp", "created_at", "updated_at", "created_ms", "updated_ms", "time", "seq"}
LEADER_KEYS = ("leader_id", "leader", "new_leader", "new_leader_id")
TARGET_KEYS = ("leader_id", "leader", "new_leader", "new_leader_id", "agent_id", "target", "id")

def strip_ts_text(txt: str) -> str:
    txt = re.sub(r'\d{4}-\d{2}-\d{2}(?:[T ]\d{2}:\d{2}:\d{2}(?:\.\d+)?Z?)?', '', txt)
    txt = re.sub(r'"(?:' + '|'.join(TS_KEYS) + r')"\s*:\s*(?:"[^"]*"|\d+)', '', txt, flags=re.I)
    return txt

def collect_dicts(obj, out):
    if isinstance(obj, dict):
        out.append(obj)
        for k, v in obj.items():
            if k in TS_KEYS:
                continue
            if isinstance(v, str) and v.lstrip().startswith("{"):
                try:
                    collect_dicts(json.loads(v), out)
                    continue
                except Exception:
                    pass
            collect_dicts(v, out)
    elif isinstance(obj, list):
        for x in obj:
            collect_dicts(x, out)

def is_leader_2_sse(ev: dict) -> bool:
    # Unwrap sse-watch envelope without using outer SSE seq `id`
    payload_obj = ev.get("json")
    if payload_obj is None and isinstance(ev.get("data"), str):
        try:
            payload_obj = json.loads(ev["data"])
        except Exception:
            payload_obj = None
    ev_name = str(ev.get("event") or "")
    if isinstance(payload_obj, dict):
        return is_leader_2_obj(payload_obj, extra_text=ev_name)
    raw = strip_ts_text(f"{ev_name} {ev.get('data') or ''}")
    return bool(re.search(r'\b(?:leader(?:_id)?|new_leader(?:_id)?|set-leader)\b', raw, re.I)
                and re.search(r'(?:leader(?:_id)?|new_leader(?:_id)?)\s*[:=]\s*["\']?2\b|\bleader[^0-9\n]*2\b', raw, re.I))

def is_leader_2_ws(fr: str) -> bool:
    try:
        obj = json.loads(fr)
    except Exception:
        obj = None
    if isinstance(obj, dict):
        return is_leader_2_obj(obj)
    raw = strip_ts_text(fr)
    return bool(re.search(r'\b(?:leader(?:_id)?|new_leader(?:_id)?|set-leader)\b', raw, re.I)
                and re.search(r'(?:leader(?:_id)?|new_leader(?:_id)?)\s*[:=]\s*["\']?2\b|\bleader[^0-9\n]*2\b', raw, re.I))

def is_leader_2_obj(obj: dict, extra_text: str = "") -> bool:
    dicts = []
    collect_dicts(obj, dicts)
    # Check it is a leader-related event
    ev_text = extra_text + " " + json.dumps(obj)
    if "leader" not in ev_text.lower() and "set-leader" not in ev_text.lower():
        return False
    # Reject if any explicit leader field has a non-"2" value (e.g. "1")
    explicit_vals = []
    for d in dicts:
        for k in LEADER_KEYS:
            if k in d and d[k] is not None:
                explicit_vals.append(str(d[k]).strip())
    if explicit_vals:
        return all(v == "2" for v in explicit_vals)
    # Otherwise check target/agent_id/id fields on inner payload dicts
    for d in dicts:
        for k in TARGET_KEYS:
            if k in d and str(d[k]).strip() == "2":
                return True
    cleaned = strip_ts_text(ev_text)
    return bool(re.search(r'"(?:leader_id|leader|new_leader|new_leader_id|target|id)"\s*:\s*"?2\b|\bleader[^0-9\n]*2\b', cleaned, re.I))

for label, blob in (("SSE", sse_blob), ("WS", ws_blob)):
    low = blob.lower()
    assert "pw04_human_directive" in blob, f"missing pw04_human_directive in {label}: {blob}"
    assert "paused" in low, f"missing paused in {label}: {blob}"
    assert ("resume" in low or "active" in low), f"missing resume/active in {label}: {blob}"

assert any(is_leader_2_sse(ev) for ev in sse_items), f"missing set-leader/leader=2 event in SSE: {sse_blob}"
assert any(is_leader_2_ws(fr) for fr in ws_items), f"missing set-leader/leader=2 event in WS: {ws_blob}"
PYEOF
}

t3_pw_05_fire_git_guards() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary missing"
  e2e_skip_if_missing MPA_PROJECT "mpa_project binary missing"
  e2e_skip_if_missing MPA_AGENT "mpa_agent binary missing"
  e2e_skip_if_missing PYTHON3 "python3 missing"
  e2e_skip_if_missing GIT "git missing"

  local bin_dir harness
  bin_dir="$(_t3cp_bin_dir)"
  harness="$(_t3cp_pick_any_harness)"
  export MPA_HOST_MODE=off
  e2e_render_memory_config "$AGENT_CHANNEL_STATE_DIR/memory-config.json" "$AGENT_MEMORY_DIR"

  e2e_start_daemon --bin "$bin_dir/agent-channel" --admin-http "127.0.0.1:0"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock"

  local zzz="$E2E_REPOS_DIR/zzz_pw05"
  e2e_init_git_repo "$zzz" clean 0
  "$bin_dir/mpa_project" new --name p1 --location "$zzz" >/dev/null
  "$bin_dir/mpa_agent" spawn --name g1 --id 1 >/dev/null
  "$bin_dir/mpa_agent" hire --harness "$harness" --id 1 --project p1 --leader >/dev/null

  local cred1="$AGENT_CHANNEL_STATE_DIR/credentials/agent-1.json"
  python3 "$E2E_LIB_PY" mcp-call \
    --bin "$bin_dir/agent-channel" \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred-file "$cred1" \
    --tool memory_add \
    --args '{"tier":"l2","title":"ForceGuard","content":"pw05_mem_survives_force_fire"}' >/dev/null

  local ws="$XDG_DATA_HOME/my-power-agent/workspaces/p1/agents/1"
  [[ -d "$ws/.git" ]] || { echo "Expected cloned agent workspace at $ws" >&2; return 1; }
  local branch
  branch="$(git -C "$ws" rev-parse --abbrev-ref HEAD)"
  e2e_assert_eq "$branch" "mpa/agent-1" "agent workspace branch"

  # 1. Uncommitted dirty file blocks fire
  printf 'dirty\n' > "$ws/dirty.txt"
  local rc_dirty=0
  "$bin_dir/mpa_agent" fire --id 1 >/dev/null 2>&1 || rc_dirty=$?
  [[ "$rc_dirty" -ne 0 ]] || { echo "Expected fire to block on dirty worktree" >&2; return 1; }

  # 2. Committed but unpushed change blocks fire
  git -C "$ws" config user.name "Agent 1"
  git -C "$ws" config user.email "agent1@example.local"
  git -C "$ws" config commit.gpgsign false
  git -C "$ws" add dirty.txt
  git -C "$ws" commit -q -m "feat: unpushed work"
  local rc_unpushed=0
  "$bin_dir/mpa_agent" fire --id 1 >/dev/null 2>&1 || rc_unpushed=$?
  [[ "$rc_unpushed" -ne 0 ]] || { echo "Expected fire to block on unpushed commit" >&2; return 1; }

  # 3. Force fire overrides git guard while preserving MemOS
  "$bin_dir/mpa_agent" fire --id 1 --force >/dev/null
  python3 "$E2E_LIB_PY" memos-check --memory-dir "$AGENT_MEMORY_DIR" --agent-id 1 --expect-exists >/dev/null
}

t3_pw_09_hub_git_zzz_grant_ask_human() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary missing"
  e2e_skip_if_missing MPA_PROJECT "mpa_project binary missing"
  e2e_skip_if_missing MPA_AGENT "mpa_agent binary missing"
  e2e_skip_if_missing PYTHON3 "python3 missing"
  e2e_skip_if_missing GIT "git missing"

  local bin_dir harness
  bin_dir="$(_t3cp_bin_dir)"
  harness="$(_t3cp_pick_any_harness)"
  export MPA_HOST_MODE=off
  e2e_render_memory_config "$AGENT_CHANNEL_STATE_DIR/memory-config.json" "$AGENT_MEMORY_DIR"

  e2e_start_daemon --bin "$bin_dir/agent-channel" --admin-http "127.0.0.1:0"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock"

  "$bin_dir/mpa_agent" spawn --name lead1 --id 1 >/dev/null
  "$bin_dir/mpa_agent" spawn --name peer2 --id 2 >/dev/null
  local cred1="$AGENT_CHANNEL_STATE_DIR/credentials/agent-1.json"

  if ! _t3cp_mcp_has_tools "$bin_dir/agent-channel" "$AGENT_CHANNEL_STATE_DIR" "$cred1" ask_human question_status; then
    _t3cp_skip "M3 Captain MCP tools ask_human/question_status not yet exposed"
  fi

  local zzz="$E2E_REPOS_DIR/zzz_pw09"
  e2e_init_git_repo "$zzz" clean 0
  "$bin_dir/mpa_project" new --name p1 --location "$zzz" >/dev/null
  "$bin_dir/mpa_agent" hire --harness "$harness" --id 1 --project p1 --leader >/dev/null
  "$bin_dir/mpa_agent" hire --harness "$harness" --id 2 --project p1 >/dev/null

  local ws2="$XDG_DATA_HOME/my-power-agent/workspaces/p1/agents/2"
  git -C "$ws2" config user.name "Agent 2"
  git -C "$ws2" config user.email "agent2@example.local"
  git -C "$ws2" config commit.gpgsign false
  printf 'feature from agent 2\n' > "$ws2/feat2.txt"
  git -C "$ws2" add feat2.txt
  git -C "$ws2" commit -q -m "feat: add feat2.txt"
  git -C "$ws2" push -q origin mpa/agent-2

  # Apply BEFORE human grant must be blocked
  local pre_apply_rc=0
  "$bin_dir/mpa_project" apply --name p1 --branch mpa/agent-2 >/dev/null 2>&1 || pre_apply_rc=$?
  [[ "$pre_apply_rc" -ne 0 ]] || { echo "Expected apply without human grant to fail" >&2; return 1; }
  [[ ! -e "$zzz/feat2.txt" ]] || { echo "ZZZ must remain untouched before grant" >&2; return 1; }

  # Leader requests git_merge grant via ask_human
  local ask_raw ask_json qid
  ask_raw="$(python3 "$E2E_LIB_PY" mcp-call \
    --bin "$bin_dir/agent-channel" \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred-file "$cred1" \
    --tool ask_human \
    --args '{"kind":"git_merge","prompt":"Merge mpa/agent-2 into ZZZ?","metadata":{"branch":"mpa/agent-2"}}')"
  ask_json="$(_t3cp_mcp_extract_json "$ask_raw")"
  qid="$(python3 - "$ask_json" <<'PYEOF'
import json, sys
d = json.loads(sys.argv[1])
assert d.get("ok") is True, d
qid = d.get("question_id") or d.get("id") or (d.get("question") or {}).get("id")
assert qid, d
print(qid)
PYEOF
)"

  "$bin_dir/mpa_project" answer --name p1 --qid "$qid" "Approved once" --grant-git-once >/dev/null
  "$bin_dir/mpa_project" apply --name p1 --branch mpa/agent-2 >/dev/null

  [[ -f "$zzz/feat2.txt" ]] || { echo "Expected ZZZ/feat2.txt after granted apply" >&2; return 1; }

  local sql_grant
  sql_grant="$(python3 "$E2E_LIB_PY" sqlite-check \
    --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT scope, used FROM git_grants WHERE project_name='p1' AND question_id='$qid'")"
  python3 - "$sql_grant" <<'PYEOF'
import json, sys
rows = json.loads(sys.argv[1])["query_result"]["rows"]
assert len(rows) == 1 and rows[0][0] == "once" and rows[0][1] == 1, f"expected consumed once grant: {rows}"
PYEOF

  # Second apply without a new grant must fail
  local second_apply_rc=0
  "$bin_dir/mpa_project" apply --name p1 --branch mpa/agent-2 >/dev/null 2>&1 || second_apply_rc=$?
  [[ "$second_apply_rc" -ne 0 ]] || { echo "Expected second apply after consumed grant-once to fail" >&2; return 1; }
}

t3_pw_18_admin_http_memos_tui_check() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary missing"
  e2e_skip_if_missing AGENT_MEMORY_TUI "agent-memory-tui binary missing"
  e2e_skip_if_missing MPA_PROJECT "mpa_project binary missing"
  e2e_skip_if_missing MPA_AGENT "mpa_agent binary missing"
  e2e_skip_if_missing PYTHON3 "python3 missing"
  e2e_skip_if_missing GIT "git missing"

  local bin_dir harness
  bin_dir="$(_t3cp_bin_dir)"
  harness="$(_t3cp_pick_any_harness)"
  export MPA_HOST_MODE=off
  e2e_render_memory_config "$AGENT_CHANNEL_STATE_DIR/memory-config.json" "$AGENT_MEMORY_DIR"

  e2e_start_daemon --bin "$bin_dir/agent-channel" --admin-http "127.0.0.1:0"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock"

  local tok zzz="$E2E_REPOS_DIR/zzz_pw18"
  tok="$(cat "$E2E_ADMIN_TOKEN_FILE")"
  e2e_init_git_repo "$zzz" clean 0
  "$bin_dir/mpa_project" new --name p1 --location "$zzz" >/dev/null
  "$bin_dir/mpa_agent" spawn --name mem18 --id 1 >/dev/null
  "$bin_dir/mpa_agent" hire --harness "$harness" --id 1 --project p1 --leader >/dev/null

  local cred1="$AGENT_CHANNEL_STATE_DIR/credentials/agent-1.json"
  python3 "$E2E_LIB_PY" mcp-call \
    --bin "$bin_dir/agent-channel" \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred-file "$cred1" \
    --tool memory_add \
    --args '{"tier":"l2","title":"PW18","content":"unique_pw18_secret_token"}' >/dev/null

  python3 "$E2E_LIB_PY" mcp-call \
    --bin "$bin_dir/agent-channel" \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred-file "$cred1" \
    --tool kb_upsert \
    --args '{"doc_id":"kb_pw18","title":"KB18","content":"unique_pw18_kb_token"}' >/dev/null

  local mems_res search_res
  mems_res="$(python3 "$E2E_LIB_PY" bearer-http --token "$tok" --expect-status 200 \
    "$E2E_ADMIN_HTTP_URL/api/v1/agents/1/memories")"
  e2e_assert_contains "$mems_res" "unique_pw18_secret_token" "pre-kill /memories contains seeded token"

  search_res="$(python3 "$E2E_LIB_PY" bearer-http --token "$tok" --method POST --expect-status 200 \
    --body '{"query":"unique_pw18_secret_token","agent_id":"1","scopes":["l1","l2","l3"]}' \
    "$E2E_ADMIN_HTTP_URL/api/v1/search")"
  e2e_assert_contains "$search_res" "unique_pw18_secret_token" "pre-kill /search hits seeded token"

  "$bin_dir/agent-memory-tui" \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --memory-dir "$AGENT_MEMORY_DIR" \
    --endpoint "$E2E_ADMIN_HTTP_URL" \
    --token "$tok" \
    --check >/dev/null

  "$bin_dir/mpa_agent" fire --id 1 >/dev/null
  "$bin_dir/mpa_agent" kill --id 1 --confirm-id 1 >/dev/null

  python3 "$E2E_LIB_PY" memos-check --memory-dir "$AGENT_MEMORY_DIR" --agent-id 1 --expect-deleted >/dev/null

  local post_search
  post_search="$(python3 "$E2E_LIB_PY" bearer-http --token "$tok" --method POST \
    --body '{"query":"unique_pw18_secret_token","agent_id":"1","scopes":["l1","l2","l3"]}' \
    "$E2E_ADMIN_HTTP_URL/api/v1/search")"
  python3 - "$post_search" <<'PYEOF'
import json, sys
resp = json.loads(sys.argv[1])
st = resp["status"]
body = resp["body"]
if st == 200 and isinstance(body, dict):
    hits = body.get("hits", [])
    assert len(hits) == 0, f"expected 0 hits after kill purge, got {hits}"
elif st not in (400, 404):
    raise SystemExit(f"unexpected post-kill search response: {resp}")
PYEOF

  python3 "$E2E_LIB_PY" bearer-http --token "$tok" --expect-status 200 \
    "$E2E_ADMIN_HTTP_URL/api/v1/kb/documents/kb_pw18" >/dev/null

  "$bin_dir/agent-memory-tui" \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --memory-dir "$AGENT_MEMORY_DIR" \
    --endpoint "$E2E_ADMIN_HTTP_URL" \
    --token "$tok" \
    --check >/dev/null
}

e2e_register_test "T3-PW-01" "3" "F03,F05" "t3_pw_01_auto_daemon_reserved_id0" "Auto-daemon launch + Reserved ID 0 rejection + dynamic spawn"
e2e_register_test "T3-PW-02" "3" "F04,F05" "t3_pw_02_store_ops_leader_guard_restart" "Store ask_human/answer/question_status + Leader-only 0 guard + restart persistence"
e2e_register_test "T3-PW-03" "3" "F06,F08" "t3_pw_03_memos_lifecycle_agent_cli" "MemOS lifecycle across spawn/hire/fire cross-project/kill purge vs shared KB"
e2e_register_test "T3-PW-04" "3" "F07,F09" "t3_pw_04_project_cli_sse_ws_events" "mpa_project CLI mutations streamed over /api/v1 SSE and WebSocket"
e2e_register_test "T3-PW-05" "3" "F08,F11" "t3_pw_05_fire_git_guards" "mpa_agent fire dirty/unpushed/force guards vs hub.git workspace"
e2e_register_test "T3-PW-09" "3" "F11,F04" "t3_pw_09_hub_git_zzz_grant_ask_human" "hub.git ZZZ merge gated by ask_human and answer --grant-git-once"
e2e_register_test "T3-PW-18" "3" "F09,F06" "t3_pw_18_admin_http_memos_tui_check" "/api/v1 Admin HTTP MemOS & /search pre/post kill + agent-memory-tui --check"

if [[ "${BASH_SOURCE[0]}" == "${0}" ]]; then
  e2e_dispatch_registered
fi
