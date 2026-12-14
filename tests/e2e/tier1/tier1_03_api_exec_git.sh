#!/usr/bin/env bash
# Tier 1 Feature Coverage:
#   F09 (/api/v1 REST + SSE/WS + Gateway)
#   F10 (mpa-exec Async Bash)
#   F11 (hub.git Isolation & ZZZ Merge Grants)
#   F12 (Dual MCP: mcp + exec-mcp)

if [[ -z "${E2E_ROOT_DIR:-}" ]]; then
  # shellcheck source=tests/e2e/lib/common.sh
  source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib/common.sh"
fi

# ---------------------------------------------------------------------------
# Local helpers (must NEVER set -e or trap at file top level)
# ---------------------------------------------------------------------------

_t1_03_skip() {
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

_t1_03_resolve_bin_dir() {
  if [[ -n "${E2E_BIN_DIR:-}" ]]; then
    return 0
  fi
  if [[ -f "$E2E_REPO_ROOT/target/release/agent-channel" && -x "$E2E_REPO_ROOT/target/release/agent-channel" ]]; then
    E2E_BIN_DIR="$E2E_REPO_ROOT/target/release"
  elif [[ -f "$E2E_REPO_ROOT/target/debug/agent-channel" && -x "$E2E_REPO_ROOT/target/debug/agent-channel" ]]; then
    E2E_BIN_DIR="$E2E_REPO_ROOT/target/debug"
  else
    E2E_BIN_DIR=""
  fi
  export E2E_BIN_DIR
}

_t1_03_has_bin() {
  local bin_name="$1"
  _t1_03_resolve_bin_dir
  [[ -n "${E2E_BIN_DIR:-}" && -f "${E2E_BIN_DIR}/${bin_name}" && -x "${E2E_BIN_DIR}/${bin_name}" ]]
}

_t1_03_require_bin() {
  local bin_name="$1"
  local reason="${2:-required binary '$bin_name' not built}"
  local var_name
  var_name="E2E_HAS_$(printf '%s' "$bin_name" | tr '[:lower:]-' '[:upper:]_')"
  if [[ -n "${!var_name+x}" && "${!var_name}" != "1" ]]; then
    _t1_03_skip "$reason"
  fi
  if ! _t1_03_has_bin "$bin_name"; then
    _t1_03_skip "$reason"
  fi
}

_t1_03_require_tool() {
  local cmd="$1"
  local reason="${2:-required tool '$cmd' not available}"
  local var_name
  var_name="E2E_HAS_$(printf '%s' "$cmd" | tr '[:lower:]-' '[:upper:]_')"
  if [[ -n "${!var_name+x}" ]]; then
    if [[ "${!var_name}" != "1" ]]; then
      _t1_03_skip "$reason"
    fi
    [[ "$cmd" == "python3" ]] && export PYTHONDONTWRITEBYTECODE=1
    return 0
  fi
  if ! e2e_probe_cmd "$cmd" >/dev/null 2>&1; then
    _t1_03_skip "$reason"
  fi
  [[ "$cmd" == "python3" ]] && export PYTHONDONTWRITEBYTECODE=1
  return 0
}

_t1_03_has_harness() {
  local h="$1"
  local var_name
  var_name="E2E_HAS_$(printf '%s' "$h" | tr '[:lower:]-' '[:upper:]_')"
  if [[ -n "${!var_name+x}" ]]; then
    [[ "${!var_name}" == "1" ]]
    return $?
  fi
  e2e_probe_cmd "$h" >/dev/null 2>&1
}

_t1_03_pick_harness() {
  local h
  for h in dsh agy pi codex; do
    if _t1_03_has_harness "$h"; then
      printf '%s\n' "$h"
      return 0
    fi
  done
  _t1_03_skip "no supported harness (dsh/agy/pi/codex) available on host"
}

_t1_03_pick_other_harness() {
  local current="$1"
  local h
  for h in dsh agy pi codex; do
    [[ "$h" == "$current" ]] && continue
    if _t1_03_has_harness "$h"; then
      printf '%s\n' "$h"
      return 0
    fi
  done
  if _t1_03_has_harness "$current"; then
    printf '%s\n' "$current"
    return 0
  fi
  _t1_03_skip "no supported harness (dsh/agy/pi/codex) available on host"
}

_t1_03_start_http_daemon() {
  unset MPA_DATA_DIR
  export MPA_HOST_MODE=off
  _t1_03_require_bin agent-channel "agent-channel binary not built"
  _t1_03_require_tool python3 "python3 (with sqlite3/websockets/requests) not available"
  e2e_render_memory_config
  e2e_start_daemon --admin-http "127.0.0.1:0"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock" --timeout 15
  [[ -n "${E2E_ADMIN_HTTP_URL:-}" ]] || { echo "E2E_ADMIN_HTTP_URL not set" >&2; return 1; }
  [[ -n "${E2E_ADMIN_TOKEN_FILE:-}" && -f "${E2E_ADMIN_TOKEN_FILE:-}" ]] || {
    echo "E2E_ADMIN_TOKEN_FILE missing" >&2
    return 1
  }
}

# Probe an /api/v1 endpoint with Bearer auth.
# - HTTP 404 or 501 => SKIP (unimplemented M2.2 route)
# - HTTP >= 500 or malformed/non-JSON body => FAIL (never mask server errors)
_t1_03_probe_api_route() {
  local token="$1"
  local path="$2"
  local skip_reason="$3"
  local raw rc=0
  set +e
  raw="$(python3 "$E2E_LIB_PY" bearer-http --token "$token" "${E2E_ADMIN_HTTP_URL}${path}")"
  rc=$?
  set -e
  if (( rc != 0 )); then
    echo "API probe failed to connect to ${path} (rc=$rc)" >&2
    return 1
  fi
  local probe_rc=0
  set +e
  python3 - "$path" "$raw" <<'PYEOF'
import json, sys

path = sys.argv[1]
resp = json.loads(sys.argv[2])
status = int(resp["status"])
body = resp.get("body")

if status in (404, 501):
    sys.exit(77)
if status >= 500:
    print(f"Server error probing {path}: HTTP {status} body={body!r}", file=sys.stderr)
    sys.exit(1)
if not isinstance(body, (dict, list)):
    print(f"Malformed or non-JSON response probing {path}: HTTP {status} body={body!r}", file=sys.stderr)
    sys.exit(1)
sys.exit(0)
PYEOF
  probe_rc=$?
  set -e
  if (( probe_rc == 77 )); then
    _t1_03_skip "$skip_reason"
  elif (( probe_rc != 0 )); then
    return "$probe_rc"
  fi
}

_t1_03_require_exec_mcp() {
  _t1_03_require_bin agent-channel "agent-channel binary not built"
  _t1_03_require_tool python3 "python3 not available"
  local out="" rc=0
  set +e
  out="$("$E2E_BIN_DIR/agent-channel" exec-mcp </dev/null 2>&1)"
  rc=$?
  set -e
  if [[ "$out" == *"unknown command: exec-mcp"* || "$out" == *"unknown command"* || "$out" == *"unrecognized subcommand"* ]]; then
    _t1_03_skip "agent-channel exec-mcp subcommand not yet implemented (M3)"
  fi
  if (( rc != 0 )); then
    # Verify whether McpClient fails due to missing subcommand vs genuine runtime failure
    local mcp_rc=0 mcp_out=""
    set +e
    mcp_out="$(python3 "$E2E_LIB_PY" mcp-list --bin "$E2E_BIN_DIR/agent-channel" --subcommand exec-mcp --strip-channel-env 2>&1)"
    mcp_rc=$?
    set -e
    if (( mcp_rc != 0 )) && [[ "$mcp_out" == *"unknown command"* ]]; then
      _t1_03_skip "agent-channel exec-mcp subcommand not yet implemented (M3)"
    fi
  fi
}

_t1_03_write_legacy_creds() {
  local agent_id="$1"
  local out_file="$2"
  python3 - "$E2E_FIXTURES_DIR/roster.legacy.json" "$agent_id" "$out_file" <<'PYEOF'
import json, os, sys
from pathlib import Path

roster_path, agent_id, out_path = sys.argv[1:4]
roster = json.loads(Path(roster_path).read_text(encoding="utf-8"))
if agent_id not in roster:
    raise SystemExit(f"Agent ID {agent_id!r} missing from {roster_path}")
Path(out_path).parent.mkdir(parents=True, exist_ok=True)
fd = os.open(out_path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
with os.fdopen(fd, "w", encoding="utf-8") as fh:
    json.dump({"agent_id": agent_id, "token": roster[agent_id]}, fh)
os.chmod(out_path, 0o600)
PYEOF
}

_t1_03_call_with_cred() {
  local cred_file="$1"
  local payload_json="$2"
  local agent_id token
  agent_id="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["agent_id"])' "$cred_file")"
  token="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["token"])' "$cred_file")"
  AGENT_CHANNEL_ID="$agent_id" \
    AGENT_CHANNEL_TOKEN="$token" \
    "$E2E_BIN_DIR/agent-channel" --state-dir "$AGENT_CHANNEL_STATE_DIR" call "$payload_json"
}

# ---------------------------------------------------------------------------
# F09: /api/v1 REST + SSE/WS + Gateway (T1-F09-01 .. T1-F09-05)
# ---------------------------------------------------------------------------

test_t1_f09_01() {
  _t1_03_start_http_daemon
  local tok
  tok="$(tr -d '\r\n' < "$E2E_ADMIN_TOKEN_FILE")"
  _t1_03_probe_api_route "$tok" "/api/v1/projects" "F09 /api/v1/projects routes not implemented yet (M2.2)"
  _t1_03_probe_api_route "$tok" "/api/v1/orchestrator/agents" "F09 /api/v1/orchestrator/agents routes not implemented yet (M2.2)"

  local harness
  harness="$(_t1_03_pick_harness)" || return $?

  local zzz="$E2E_REPOS_DIR/zzz_f09_01"
  e2e_init_git_repo "$zzz" clean 1

  python3 - "$E2E_LIB_DIR" "$E2E_ADMIN_HTTP_URL" "$tok" "$zzz" "$harness" <<'PYEOF'
import os, sys
sys.path.insert(0, sys.argv[1])
from e2e_lib import http_request

base, tok, zzz, harness = sys.argv[2:6]
real_zzz = os.path.realpath(zzz)

def req(method, path, body=None, expect=(200,)):
    st, data = http_request(f"{base}{path}", method=method, token=tok, body=body)
    assert st in expect, f"{method} {path} -> HTTP {st}, expected {expect}, body={data!r}"
    assert isinstance(data, (dict, list)), f"{method} {path} returned non-JSON: {data!r}"
    return st, data

_, created = req("POST", "/api/v1/projects", {"name": "p1", "location": zzz, "snapshot": False}, expect=(200, 201))
proj = created.get("project", created) if isinstance(created, dict) else created
assert proj.get("name") == "p1", f"Unexpected create payload: {created!r}"

_, listed = req("GET", "/api/v1/projects")
items = listed.get("projects", listed) if isinstance(listed, dict) else listed
assert any(p.get("name") == "p1" for p in items), f"p1 missing from GET /api/v1/projects: {listed!r}"

_, p1 = req("GET", "/api/v1/projects/p1")
p1_rec = p1.get("project", p1)
assert p1_rec.get("status") == "active", f"Expected active status: {p1!r}"
assert os.path.realpath(p1_rec.get("location", "")) == real_zzz, f"Location mismatch: {p1!r}"

req("POST", "/api/v1/orchestrator/agents/spawn", {"id": "1", "name": "lead-a1"}, expect=(200, 201))
req("POST", "/api/v1/orchestrator/agents/spawn", {"id": "2", "name": "peer-a2"}, expect=(200, 201))
req("POST", "/api/v1/orchestrator/agents/1/hire", {"project_name": "p1", "harness": harness, "is_leader": True, "role": "lead"}, expect=(200, 201))
req("POST", "/api/v1/orchestrator/agents/2/hire", {"project_name": "p1", "harness": harness, "is_leader": False, "role": "worker"}, expect=(200, 201))

_, led = req("POST", "/api/v1/projects/p1/leader", {"agent_id": "2"})
led_rec = led.get("project", led)
assert led_rec.get("leader_id") == "2", f"Leader did not switch to 2: {led!r}"

req("POST", "/api/v1/projects/p1/pause", {})
_, p1_paused = req("GET", "/api/v1/projects/p1")
assert (p1_paused.get("project", p1_paused)).get("status") == "paused", f"Expected paused: {p1_paused!r}"

req("POST", "/api/v1/projects/p1/resume", {})
_, p1_resumed = req("GET", "/api/v1/projects/p1")
assert (p1_resumed.get("project", p1_resumed)).get("status") == "active", f"Expected active after resume: {p1_resumed!r}"
PYEOF
}

test_t1_f09_02() {
  _t1_03_start_http_daemon
  local tok
  tok="$(tr -d '\r\n' < "$E2E_ADMIN_TOKEN_FILE")"
  _t1_03_probe_api_route "$tok" "/api/v1/orchestrator/agents" "F09 /api/v1/orchestrator/agents routes not implemented yet (M2.2)"
  _t1_03_probe_api_route "$tok" "/api/v1/projects" "F09 /api/v1/projects routes not implemented yet (M2.2)"

  local harness other_harness
  harness="$(_t1_03_pick_harness)" || return $?
  other_harness="$(_t1_03_pick_other_harness "$harness")" || return $?

  local zzz="$E2E_REPOS_DIR/zzz_f09_02"
  e2e_init_git_repo "$zzz" clean 1

  python3 - "$E2E_LIB_DIR" "$E2E_ADMIN_HTTP_URL" "$tok" "$zzz" "$harness" "$other_harness" <<'PYEOF'
import sys
sys.path.insert(0, sys.argv[1])
from e2e_lib import http_request

base, tok, zzz, harness, other_harness = sys.argv[2:7]

def req(method, path, body=None, expect=(200,)):
    st, data = http_request(f"{base}{path}", method=method, token=tok, body=body)
    assert st in expect, f"{method} {path} -> HTTP {st}, expected {expect}, body={data!r}"
    assert isinstance(data, (dict, list)), f"{method} {path} returned non-JSON: {data!r}"
    return st, data

req("POST", "/api/v1/projects", {"name": "p1", "location": zzz, "snapshot": False}, expect=(200, 201))

_, sp = req("POST", "/api/v1/orchestrator/agents/spawn", {"id": "1", "name": "rest-worker"}, expect=(200, 201))
sp_agent = sp.get("agent", sp)
assert sp_agent.get("id") == "1", f"Unexpected spawn response: {sp!r}"

_, agents_list = req("GET", "/api/v1/orchestrator/agents")
items = agents_list.get("agents", agents_list) if isinstance(agents_list, dict) else agents_list
assert any(a.get("id") == "1" for a in items), f"Agent 1 missing from list: {agents_list!r}"

_, hired = req("POST", "/api/v1/orchestrator/agents/1/hire", {"project_name": "p1", "harness": harness, "is_leader": True, "role": "lead"}, expect=(200, 201))
hired_agent = hired.get("agent", hired)
assert hired_agent.get("project_name") == "p1", f"Hire did not bind p1: {hired!r}"

_, status = req("GET", "/api/v1/orchestrator/agents/1/status")
st_agent = status.get("agent", status)
assert st_agent.get("id") == "1" and st_agent.get("project_name") == "p1", f"Bad status: {status!r}"

_, logs = req("GET", "/api/v1/orchestrator/agents/1/logs")
assert isinstance(logs, (dict, list)), f"Expected structured logs JSON: {logs!r}"

_, switched = req("POST", "/api/v1/orchestrator/agents/1/switch", {"harness": other_harness, "model": "test-model"})
sw_agent = switched.get("agent", switched)
assert sw_agent.get("harness") == other_harness, f"Switch did not update harness: {switched!r}"

req("POST", "/api/v1/orchestrator/agents/1/restart", {})

_, fired = req("POST", "/api/v1/orchestrator/agents/1/fire", {"force": False})
assert fired.get("fired") is True or (fired.get("agent", {})).get("project_name") is None, f"Fire failed: {fired!r}"

_, killed = req("POST", "/api/v1/orchestrator/agents/1/kill", {"confirm_id": "1"})
assert killed.get("killed") is True or killed.get("ok") is True, f"Kill failed: {killed!r}"

_, after_kill = req("GET", "/api/v1/orchestrator/agents")
after_items = after_kill.get("agents", after_kill) if isinstance(after_kill, dict) else after_kill
assert not any(a.get("id") == "1" for a in after_items), f"Agent 1 still listed after kill: {after_kill!r}"
PYEOF
}

test_t1_f09_03() {
  _t1_03_start_http_daemon
  local tok
  tok="$(tr -d '\r\n' < "$E2E_ADMIN_TOKEN_FILE")"
  _t1_03_probe_api_route "$tok" "/api/v1/projects" "F09 /api/v1/projects routes not implemented yet (M2.2)"
  _t1_03_probe_api_route "$tok" "/api/v1/orchestrator/agents" "F09 /api/v1/orchestrator/agents routes not implemented yet (M2.2)"

  local harness
  harness="$(_t1_03_pick_harness)" || return $?

  local zzz="$E2E_REPOS_DIR/zzz_f09_03"
  e2e_init_git_repo "$zzz" clean 1

  local cred1
  cred1="$(python3 - "$E2E_LIB_DIR" "$E2E_ADMIN_HTTP_URL" "$tok" "$zzz" "$AGENT_CHANNEL_STATE_DIR" "$harness" <<'PYEOF'
import os, sys
sys.path.insert(0, sys.argv[1])
from e2e_lib import http_request

base, tok, zzz, state_dir, harness = sys.argv[2:7]
st, _ = http_request(f"{base}/api/v1/projects", method="POST", token=tok, body={"name": "p1", "location": zzz, "snapshot": False})
assert st in (200, 201), f"create project failed: {st}"
st, sp = http_request(f"{base}/api/v1/orchestrator/agents/spawn", method="POST", token=tok, body={"id": "1", "name": "sse-lead"})
assert st in (200, 201), f"spawn failed: {st}"
st, _ = http_request(f"{base}/api/v1/orchestrator/agents/1/hire", method="POST", token=tok, body={"project_name": "p1", "harness": harness, "is_leader": True, "role": "lead"})
assert st in (200, 201), f"hire failed: {st}"
cred_path = sp.get("credentials_path") or (sp.get("agent", {})).get("credentials_path") or os.path.join(state_dir, "credentials", "agent-1.json")
print(cred_path)
PYEOF
)"

  local sse_out="$E2E_LOGS_DIR/f09_03_sse.json"
  e2e_spawn_bg bash -c 'exec python3 "$1" sse-watch --url "$2" --token "$3" --count 3 --timeout 10 > "$4"' \
    _ "$E2E_LIB_PY" "${E2E_ADMIN_HTTP_URL}/api/v1/projects/p1/events" "$tok" "$sse_out"
  local sse_pid="$E2E_LAST_PID"

  # Avoid subscribe-vs-publish race
  sleep 0.5

  # 1. Human message via REST
  python3 - "$E2E_LIB_DIR" "$E2E_ADMIN_HTTP_URL" "$tok" <<'PYEOF'
import sys
sys.path.insert(0, sys.argv[1])
from e2e_lib import http_request

base, tok = sys.argv[2:4]
st, data = http_request(f"{base}/api/v1/projects/p1/messages", method="POST", token=tok, body={"request_id": "sse-m1", "payload": {"text": "hello leader"}})
assert st in (200, 201), f"POST messages failed: HTTP {st} {data!r}"
PYEOF

  # 2. Ask human as Leader 1
  local ask_out qid
  ask_out="$(_t1_03_call_with_cred "$cred1" '{"op":"ask_human","prompt":"Proceed with F09 SSE?","kind":"clarification","request_id":"sse-q1"}')"
  qid="$(python3 - "$ask_out" "$E2E_LIB_DIR" "$E2E_ADMIN_HTTP_URL" "$tok" <<'PYEOF'
import json, sys
sys.path.insert(0, sys.argv[2])
from e2e_lib import http_request

ask_res = json.loads(sys.argv[1])
assert ask_res.get("ok") is True, f"ask_human failed: {ask_res!r}"
qid = ask_res["question_id"]

base, tok = sys.argv[3:5]
st, qs = http_request(f"{base}/api/v1/projects/p1/questions", method="GET", token=tok)
assert st == 200, f"GET questions failed: HTTP {st} {qs!r}"
items = qs.get("questions", qs) if isinstance(qs, dict) else qs
assert any(q.get("id") == qid and q.get("status") == "pending" for q in items), f"Question {qid} missing/not pending: {qs!r}"

st, ans = http_request(f"{base}/api/v1/projects/p1/questions/{qid}/answer", method="POST", token=tok, body={"answer": "Yes, proceed"})
assert st == 200, f"POST answer failed: HTTP {st} {ans!r}"
print(qid)
PYEOF
)"
  [[ -n "$qid" ]]

  wait "$sse_pid"
  python3 - "$sse_out" "$qid" <<'PYEOF'
import json, sys
from pathlib import Path

data = json.loads(Path(sys.argv[1]).read_text(encoding="utf-8"))
qid = sys.argv[2]
assert data.get("ok") is True, f"sse-watch failed: {data!r}"
events = data.get("events", [])
assert len(events) >= 3, f"Expected >= 3 SSE events, got {len(events)}: {events!r}"

raw_joined = json.dumps(events)
assert "human_message" in raw_joined, f"Missing human_message event: {events!r}"
assert "human_question_created" in raw_joined and qid in raw_joined, f"Missing human_question_created for {qid}: {events!r}"
assert "question_answered" in raw_joined, f"Missing question_answered event: {events!r}"
PYEOF
}

test_t1_f09_04() {
  _t1_03_require_tool node "Node 24 (native fetch/WebSocket) not available"
  _t1_03_start_http_daemon
  local tok
  tok="$(tr -d '\r\n' < "$E2E_ADMIN_TOKEN_FILE")"
  _t1_03_probe_api_route "$tok" "/api/v1/projects" "F09 /api/v1/projects routes not implemented yet (M2.2)"

  local zzz="$E2E_REPOS_DIR/zzz_f09_04"
  e2e_init_git_repo "$zzz" clean 1

  python3 - "$E2E_LIB_DIR" "$E2E_ADMIN_HTTP_URL" "$tok" "$zzz" <<'PYEOF'
import sys
sys.path.insert(0, sys.argv[1])
from e2e_lib import http_request

base, tok, zzz = sys.argv[2:5]
st, _ = http_request(f"{base}/api/v1/projects", method="POST", token=tok, body={"name": "p1", "location": zzz, "snapshot": False})
assert st in (200, 201), f"create project failed: {st}"
PYEOF

  # 1. Node native fetch + WebSocket (triggers inside onOpen, verifies unauth 401 + WS 101)
  node "$E2E_PI_CHECK_MJS" check-http-ws \
    --base-url "$E2E_ADMIN_HTTP_URL" \
    --token "$tok" \
    --ws-path "/api/v1/projects/p1/events" \
    --trigger-url "${E2E_ADMIN_HTTP_URL}/api/v1/projects/p1/pause" \
    --trigger-body "{}" \
    --expect-event "paused" \
    --timeout-ms 5000 >/dev/null

  # 2. UDS WebSocket via e2e_lib.py ws-watch
  local ws_out="$E2E_LOGS_DIR/f09_04_ws.json"
  e2e_spawn_bg bash -c 'exec python3 "$1" ws-watch --socket "$2" --path "/api/v1/projects/p1/events" --count 1 --timeout 8 > "$3"' \
    _ "$E2E_LIB_PY" "$AGENT_CHANNEL_STATE_DIR/admin.sock" "$ws_out"
  local ws_pid="$E2E_LAST_PID"

  sleep 0.5

  python3 - "$E2E_LIB_DIR" "$E2E_ADMIN_HTTP_URL" "$tok" <<'PYEOF'
import sys
sys.path.insert(0, sys.argv[1])
from e2e_lib import http_request

base, tok = sys.argv[2:4]
st, data = http_request(f"{base}/api/v1/projects/p1/resume", method="POST", token=tok, body={})
assert st == 200, f"resume failed: HTTP {st} {data!r}"
PYEOF

  wait "$ws_pid"
  python3 - "$ws_out" <<'PYEOF'
import json, sys
from pathlib import Path

data = json.loads(Path(sys.argv[1]).read_text(encoding="utf-8"))
assert data.get("ok") is True, f"ws-watch failed: {data!r}"
frames = data.get("frames", [])
assert len(frames) >= 1, f"Expected >= 1 WS frame, got {frames!r}"
frame_obj = json.loads(frames[0])
assert frame_obj.get("project_name") == "p1", f"Unexpected WS frame shape: {frame_obj!r}"
assert "active" in frames[0], f"Expected resume/active event in WS frame: {frames[0]!r}"
PYEOF
}

test_t1_f09_05() {
  _t1_03_start_http_daemon
  local tok
  tok="$(tr -d '\r\n' < "$E2E_ADMIN_TOKEN_FILE")"
  _t1_03_probe_api_route "$tok" "/api/v1/projects" "F09 /api/v1/projects routes not implemented yet (M2.2)"
  _t1_03_probe_api_route "$tok" "/api/v1/orchestrator/agents" "F09 /api/v1/orchestrator/agents routes not implemented yet (M2.2)"

  local harness
  harness="$(_t1_03_pick_harness)" || return $?

  local zzz="$E2E_REPOS_DIR/zzz_f09_05"
  e2e_init_git_repo "$zzz" clean 1

  local probe_rc=0
  set +e
  python3 - "$E2E_LIB_DIR" "$E2E_ADMIN_HTTP_URL" "$tok" "$zzz" "$harness" <<'PYEOF'
import sys
sys.path.insert(0, sys.argv[1])
from e2e_lib import http_request, ws_watch

base, tok, zzz, harness = sys.argv[2:6]
st, _ = http_request(f"{base}/api/v1/projects", method="POST", token=tok, body={"name": "p1", "location": zzz, "snapshot": False})
assert st in (200, 201), f"create project failed: {st}"
st, _ = http_request(f"{base}/api/v1/orchestrator/agents/spawn", method="POST", token=tok, body={"id": "1", "name": "gw-agent"})
assert st in (200, 201), f"spawn failed: {st}"
st, _ = http_request(f"{base}/api/v1/orchestrator/agents/1/hire", method="POST", token=tok, body={"project_name": "p1", "harness": harness, "is_leader": True, "role": "lead"})
assert st in (200, 201), f"hire failed: {st}"

st, body = http_request(f"{base}/api/v1/agents/1/gateway", method="GET", token=tok)
if st in (404, 501):
    sys.exit(77)
if st >= 500:
    print(f"Gateway returned server error HTTP {st}: {body!r}", file=sys.stderr)
    sys.exit(1)
if st == 426:
    ws_url = base.replace("http://", "ws://").replace("https://", "wss://") + "/api/v1/agents/1/gateway"
    ws_watch(ws_url, token=tok, count=0, timeout=5.0)
    sys.exit(0)
assert st == 200, f"Unexpected gateway HTTP status {st}: {body!r}"
assert isinstance(body, dict), f"Gateway must return JSON object, got {body!r}"
if "agent_id" in body:
    assert body["agent_id"] == "1", f"Gateway agent_id mismatch: {body!r}"
PYEOF
  probe_rc=$?
  set -e
  if (( probe_rc == 77 )); then
    _t1_03_skip "F09 /api/v1/agents/{id}/gateway not implemented yet (M2.2)"
  elif (( probe_rc != 0 )); then
    return "$probe_rc"
  fi
}

# ---------------------------------------------------------------------------
# F10: mpa-exec Async Bash (T1-F10-01 .. T1-F10-05)
# ---------------------------------------------------------------------------

test_t1_f10_01() {
  _t1_03_require_exec_mcp
  python3 - "$E2E_LIB_DIR" "$E2E_BIN_DIR/agent-channel" <<'PYEOF'
import json, sys
sys.path.insert(0, sys.argv[1])
from e2e_lib import McpClient, wait_pgid_gone

def tool_json(res):
    assert not res.get("isError"), f"MCP tool returned error: {res!r}"
    sc = res.get("structuredContent")
    if isinstance(sc, dict):
        return sc
    return json.loads(res["content"][0]["text"])

with McpClient(sys.argv[2], subcommand="exec-mcp", strip_channel_env=True) as client:
    client.initialize()
    res = tool_json(client.call_tool("bash_start", {"command": "echo hello_exec && sleep 0.2"}))
    job_id = res.get("job_id")
    pgid = res.get("pgid")
    assert isinstance(job_id, str) and len(job_id) > 0, f"Invalid job_id: {res!r}"
    assert isinstance(pgid, int) and pgid > 0, f"Invalid pgid: {res!r}"
    wait_pgid_gone(pgid, timeout=3.0)
PYEOF
}

test_t1_f10_02() {
  _t1_03_require_exec_mcp
  python3 - "$E2E_LIB_DIR" "$E2E_BIN_DIR/agent-channel" <<'PYEOF'
import json, sys, time
sys.path.insert(0, sys.argv[1])
from e2e_lib import McpClient

def tool_json(res):
    assert not res.get("isError"), f"MCP tool returned error: {res!r}"
    sc = res.get("structuredContent")
    if isinstance(sc, dict):
        return sc
    return json.loads(res["content"][0]["text"])

with McpClient(sys.argv[2], subcommand="exec-mcp", strip_channel_env=True) as client:
    client.initialize()
    start = tool_json(client.call_tool("bash_start", {"command": "echo status_ok && sleep 0.2"}))
    job_id = start["job_id"]
    seen_states = []
    final = None
    deadline = time.monotonic() + 5.0
    while time.monotonic() < deadline:
        st = tool_json(client.call_tool("bash_status", {"job_id": job_id}))
        state = st.get("state") or st.get("status")
        seen_states.append(state)
        if state in ("exited", "completed"):
            final = st
            break
        assert state == "running", f"Unexpected intermediate state {state!r}: {st!r}"
        time.sleep(0.1)
    assert final is not None, f"Job did not exit in 5s; states={seen_states!r}"
    assert final.get("exit_code") == 0, f"Expected exit_code=0: {final!r}"
    assert isinstance(final.get("last_output_ms"), int) and final["last_output_ms"] > 0, f"Invalid last_output_ms: {final!r}"
PYEOF
}

test_t1_f10_03() {
  _t1_03_require_exec_mcp
  python3 - "$E2E_LIB_DIR" "$E2E_BIN_DIR/agent-channel" <<'PYEOF'
import json, sys, time
sys.path.insert(0, sys.argv[1])
from e2e_lib import McpClient

def tool_json(res):
    assert not res.get("isError"), f"MCP tool returned error: {res!r}"
    sc = res.get("structuredContent")
    if isinstance(sc, dict):
        return sc
    return json.loads(res["content"][0]["text"])

with McpClient(sys.argv[2], subcommand="exec-mcp", strip_channel_env=True) as client:
    client.initialize()
    start = tool_json(client.call_tool("bash_start", {"command": "seq 1 50"}))
    job_id = start["job_id"]
    deadline = time.monotonic() + 5.0
    st = None
    final = None
    while time.monotonic() < deadline:
        st = tool_json(client.call_tool("bash_status", {"job_id": job_id}))
        state = st.get("state") or st.get("status")
        if state in ("exited", "completed"):
            final = st
            break
        time.sleep(0.05)
    assert final is not None, f"seq 1 50 did not reach terminal exited/completed in 5s; last status={st!r}"
    assert final.get("exit_code") == 0, f"seq failed: {final!r}"

    offset = 0
    chunks = []
    for _ in range(100):
        page = tool_json(client.call_tool("bash_output", {"job_id": job_id, "offset": offset, "limit": 100}))
        data = page.get("output")
        if data is None:
            data = page.get("data", "")
        if not data:
            break
        chunks.append(data)
        next_off = page.get("next_offset")
        if isinstance(next_off, int) and next_off > offset:
            offset = next_off
        else:
            offset += len(data.encode("utf-8"))
        if page.get("eof") is True or page.get("has_more") is False:
            break

    combined = "".join(chunks)
    expected = "".join(f"{i}\n" for i in range(1, 51))
    assert combined == expected, f"Incremental output mismatch:\nexpected={expected!r}\nactual={combined!r}"
PYEOF
}

test_t1_f10_04() {
  _t1_03_require_exec_mcp
  python3 - "$E2E_LIB_DIR" "$E2E_BIN_DIR/agent-channel" <<'PYEOF'
import json, sys, time
sys.path.insert(0, sys.argv[1])
from e2e_lib import McpClient, pgid_alive, wait_pgid_gone

def tool_json(res):
    assert not res.get("isError"), f"MCP tool returned error: {res!r}"
    sc = res.get("structuredContent")
    if isinstance(sc, dict):
        return sc
    return json.loads(res["content"][0]["text"])

with McpClient(sys.argv[2], subcommand="exec-mcp", strip_channel_env=True) as client:
    client.initialize()
    start = tool_json(client.call_tool("bash_start", {"command": "sh -c 'sleep 30 & wait'"}))
    job_id = start["job_id"]
    pgid = start["pgid"]
    assert isinstance(pgid, int) and pgid > 0, f"Invalid pgid: {start!r}"
    time.sleep(0.15)
    assert pgid_alive(pgid), f"Expected live PIDs in PGID {pgid} before kill"

    client.call_tool("bash_kill", {"job_id": job_id})
    assert wait_pgid_gone(pgid, timeout=3.0), f"Orphan PIDs remained in PGID {pgid}: {pgid_alive(pgid)}"
PYEOF
}

test_t1_f10_05() {
  _t1_03_require_exec_mcp
  python3 - "$E2E_LIB_DIR" "$E2E_BIN_DIR/agent-channel" <<'PYEOF'
import json, sys, time
sys.path.insert(0, sys.argv[1])
from e2e_lib import McpClient, pgid_alive, wait_pgid_gone

def tool_json(res):
    assert not res.get("isError"), f"MCP tool returned error: {res!r}"
    sc = res.get("structuredContent")
    if isinstance(sc, dict):
        return sc
    return json.loads(res["content"][0]["text"])

with McpClient(sys.argv[2], subcommand="exec-mcp", strip_channel_env=True) as client:
    client.initialize()
    start = tool_json(client.call_tool("bash_start", {"command": "sleep 30", "timeout_sec": 1}))
    job_id = start["job_id"]
    pgid = start["pgid"]
    assert isinstance(pgid, int) and pgid > 0, f"Invalid pgid: {start!r}"

    time.sleep(2.5)
    st = tool_json(client.call_tool("bash_status", {"job_id": job_id}))
    state = (st.get("state") or st.get("status") or "").lower()
    assert state in ("timed_out", "timeout", "killed", "exited", "failed"), f"Expected timeout/killed status, got {st!r}"
    assert wait_pgid_gone(pgid, timeout=2.0), f"Timed-out PGID {pgid} left alive PIDs: {pgid_alive(pgid)}"
PYEOF
}

# ---------------------------------------------------------------------------
# F11: hub.git Isolation & ZZZ Merge Grants (T1-F11-01 .. T1-F11-05)
# ---------------------------------------------------------------------------

_t1_03_f11_setup() {
  unset MPA_DATA_DIR
  _t1_03_require_bin agent-channel "agent-channel binary not built"
  _t1_03_require_bin mpa_project "mpa_project binary not built (M2)"
  _t1_03_require_bin mpa_agent "mpa_agent binary not built (M2)"
  _t1_03_require_tool git "git not available"
  _t1_03_require_tool python3 "python3 not available"
  export PATH="$E2E_BIN_DIR:$PATH"
  e2e_render_memory_config
  e2e_start_daemon --memory-dir "$AGENT_MEMORY_DIR"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock" --timeout 15
  e2e_init_git_repo "$E2E_REPOS_DIR/zzz" clean 1
}

_t1_03_require_mcp_tool() {
  local cred_file="$1"
  local tool_name="$2"
  local skip_reason="$3"
  local raw rc=0
  raw="$(python3 "$E2E_LIB_PY" mcp-list \
    --bin "$E2E_BIN_DIR/agent-channel" \
    --subcommand mcp \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred-file "$cred_file")"
  set +e
  python3 - "$raw" "$tool_name" <<'PYEOF'
import json, sys

data = json.loads(sys.argv[1])
assert data.get("ok") is True, f"mcp-list failed: {data!r}"
names = {t.get("name") for t in data.get("tools", [])}
if sys.argv[2] not in names:
    sys.exit(77)
PYEOF
  rc=$?
  set -e
  if (( rc == 77 )); then
    _t1_03_skip "$skip_reason"
  elif (( rc != 0 )); then
    return "$rc"
  fi
}

test_t1_f11_01() {
  _t1_03_f11_setup
  local zzz="$E2E_REPOS_DIR/zzz"
  local hub="$XDG_DATA_HOME/my-power-agent/workspaces/p1/hub.git"

  "$E2E_BIN_DIR/mpa_project" new --name p1 --location "$zzz"

  [[ -d "$hub" ]] || { echo "Missing bare hub.git at $hub" >&2; return 1; }
  local is_bare hub_head zzz_head zzz_status
  is_bare="$(git -C "$hub" rev-parse --is-bare-repository)"
  e2e_assert_eq "$is_bare" "true" "hub.git must be a bare repository"
  hub_head="$(git -C "$hub" rev-parse HEAD)"
  zzz_head="$(git -C "$zzz" rev-parse HEAD)"
  e2e_assert_eq "$hub_head" "$zzz_head" "hub.git HEAD must match ZZZ HEAD"
  zzz_status="$(git -C "$zzz" status --porcelain)"
  e2e_assert_eq "$zzz_status" "" "ZZZ working tree must remain clean"
}

test_t1_f11_02() {
  _t1_03_f11_setup
  local harness
  harness="$(_t1_03_pick_harness)" || return $?
  local zzz="$E2E_REPOS_DIR/zzz"
  local hub="$XDG_DATA_HOME/my-power-agent/workspaces/p1/hub.git"

  "$E2E_BIN_DIR/mpa_project" new --name p1 --location "$zzz"
  "$E2E_BIN_DIR/mpa_agent" spawn --name a1 --id 1
  "$E2E_BIN_DIR/mpa_agent" spawn --name a2 --id 2
  "$E2E_BIN_DIR/mpa_agent" hire --harness "$harness" --id 1 --project p1 --leader
  "$E2E_BIN_DIR/mpa_agent" hire --harness "$harness" --id 2 --project p1

  local id ws branch origin_url real_hub real_origin
  real_hub="$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$hub")"
  for id in 1 2; do
    ws="$XDG_DATA_HOME/my-power-agent/workspaces/p1/agents/$id"
    [[ -d "$ws/.git" ]] || { echo "Missing agent $id clone at $ws" >&2; return 1; }
    branch="$(git -C "$ws" rev-parse --abbrev-ref HEAD)"
    e2e_assert_eq "$branch" "mpa/agent-$id" "Agent $id branch mismatch"
    origin_url="$(git -C "$ws" remote get-url origin)"
    real_origin="$(python3 -c 'import os,sys; print(os.path.realpath(sys.argv[1]))' "$origin_url")"
    e2e_assert_eq "$real_origin" "$real_hub" "Agent $id origin must point to hub.git"
  done
}

test_t1_f11_03() {
  _t1_03_f11_setup
  local harness
  harness="$(_t1_03_pick_harness)" || return $?
  local zzz="$E2E_REPOS_DIR/zzz"
  local ws1="$XDG_DATA_HOME/my-power-agent/workspaces/p1/agents/1"
  local ws2="$XDG_DATA_HOME/my-power-agent/workspaces/p1/agents/2"

  "$E2E_BIN_DIR/mpa_project" new --name p1 --location "$zzz"
  "$E2E_BIN_DIR/mpa_agent" spawn --name a1 --id 1
  "$E2E_BIN_DIR/mpa_agent" spawn --name a2 --id 2
  "$E2E_BIN_DIR/mpa_agent" hire --harness "$harness" --id 1 --project p1 --leader
  "$E2E_BIN_DIR/mpa_agent" hire --harness "$harness" --id 2 --project p1

  printf 'from-agent-1\n' > "$ws1/a.txt"
  git -C "$ws1" add a.txt
  git -C "$ws1" -c user.name="Agent 1" -c user.email="a1@example.local" -c commit.gpgsign=false commit -q -m "feat: add a.txt"
  git -C "$ws1" push -q origin mpa/agent-1

  git -C "$ws2" fetch -q origin mpa/agent-1
  local fetched_content zzz_count
  fetched_content="$(git -C "$ws2" show origin/mpa/agent-1:a.txt)"
  e2e_assert_eq "$fetched_content" "from-agent-1" "Agent 2 must fetch Agent 1 commit from hub.git"

  [[ ! -e "$zzz/a.txt" ]] || { echo "ZZZ must not receive a.txt before grant+apply" >&2; return 1; }
  zzz_count="$(git -C "$zzz" rev-list --count HEAD)"
  e2e_assert_eq "$zzz_count" "1" "ZZZ commit count must stay 1"
}

test_t1_f11_04() {
  _t1_03_f11_setup
  local harness
  harness="$(_t1_03_pick_harness)" || return $?
  local zzz="$E2E_REPOS_DIR/zzz"
  local ws1="$XDG_DATA_HOME/my-power-agent/workspaces/p1/agents/1"

  "$E2E_BIN_DIR/mpa_project" new --name p1 --location "$zzz"
  "$E2E_BIN_DIR/mpa_agent" spawn --name a1 --id 1
  "$E2E_BIN_DIR/mpa_agent" hire --harness "$harness" --id 1 --project p1 --leader

  local cred1="$AGENT_CHANNEL_STATE_DIR/credentials/agent-1.json"
  _t1_03_require_mcp_tool "$cred1" "ask_human" \
    "M3 ask_human MCP tool / F11 git-grant enforcement not yet implemented" || return $?

  printf 'once-a\n' > "$ws1/a.txt"
  git -C "$ws1" add a.txt
  git -C "$ws1" -c user.name="Agent 1" -c user.email="a1@example.local" -c commit.gpgsign=false commit -q -m "feat: a.txt"
  git -C "$ws1" push -q origin mpa/agent-1

  # Must block apply before any human grant
  local pre_rc=0
  set +e
  "$E2E_BIN_DIR/mpa_project" apply --name p1 --branch mpa/agent-1 >/dev/null 2>&1
  pre_rc=$?
  set -e
  [[ "$pre_rc" -ne 0 ]] || { echo "apply succeeded without human grant" >&2; return 1; }
  [[ ! -e "$zzz/a.txt" ]] || { echo "ZZZ modified without grant" >&2; return 1; }

  local ask_out qid
  ask_out="$(python3 "$E2E_LIB_PY" mcp-call \
    --bin "$E2E_BIN_DIR/agent-channel" \
    --subcommand mcp \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred-file "$cred1" \
    --tool ask_human \
    --args '{"kind":"git_merge","prompt":"Merge mpa/agent-1 once?"}')"
  qid="$(python3 -c '
import json, sys
res = json.loads(sys.argv[1])["result"]
assert not res.get("isError"), f"ask_human returned error: {res!r}"
sc = res.get("structuredContent") or json.loads(res["content"][0]["text"])
assert sc.get("ok") is True, f"ask_human failed: {sc!r}"
print(sc["question_id"])
' "$ask_out")"

  "$E2E_BIN_DIR/mpa_project" answer --name p1 --qid "$qid" "allow once" --grant-git-once
  "$E2E_BIN_DIR/mpa_project" apply --name p1 --branch mpa/agent-1
  [[ -f "$zzz/a.txt" ]] || { echo "ZZZ did not receive a.txt after grant-once apply" >&2; return 1; }

  printf 'second-b\n' > "$ws1/b.txt"
  git -C "$ws1" add b.txt
  git -C "$ws1" -c user.name="Agent 1" -c user.email="a1@example.local" -c commit.gpgsign=false commit -q -m "feat: b.txt"
  git -C "$ws1" push -q origin mpa/agent-1

  local post_rc=0
  set +e
  "$E2E_BIN_DIR/mpa_project" apply --name p1 --branch mpa/agent-1 >/dev/null 2>&1
  post_rc=$?
  set -e
  [[ "$post_rc" -ne 0 ]] || { echo "Second apply succeeded after one-time grant was consumed" >&2; return 1; }
  [[ ! -e "$zzz/b.txt" ]] || { echo "ZZZ received b.txt without new grant" >&2; return 1; }
}

test_t1_f11_05() {
  _t1_03_f11_setup
  local harness
  harness="$(_t1_03_pick_harness)" || return $?
  local zzz="$E2E_REPOS_DIR/zzz"
  local ws1="$XDG_DATA_HOME/my-power-agent/workspaces/p1/agents/1"

  "$E2E_BIN_DIR/mpa_project" new --name p1 --location "$zzz"
  "$E2E_BIN_DIR/mpa_agent" spawn --name a1 --id 1
  "$E2E_BIN_DIR/mpa_agent" hire --harness "$harness" --id 1 --project p1 --leader

  local cred1="$AGENT_CHANNEL_STATE_DIR/credentials/agent-1.json"
  _t1_03_require_mcp_tool "$cred1" "ask_human" \
    "M3 ask_human MCP tool / F11 git-grant enforcement not yet implemented" || return $?

  local ask_out qid
  ask_out="$(python3 "$E2E_LIB_PY" mcp-call \
    --bin "$E2E_BIN_DIR/agent-channel" \
    --subcommand mcp \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred-file "$cred1" \
    --tool ask_human \
    --args '{"kind":"git_merge","prompt":"Grant persistent merge for mpa/agent-1?"}')"
  qid="$(python3 -c '
import json, sys
res = json.loads(sys.argv[1])["result"]
assert not res.get("isError"), f"ask_human returned error: {res!r}"
sc = res.get("structuredContent") or json.loads(res["content"][0]["text"])
assert sc.get("ok") is True, f"ask_human failed: {sc!r}"
print(sc["question_id"])
' "$ask_out")"

  "$E2E_BIN_DIR/mpa_project" answer --name p1 --qid "$qid" "allow branch" --grant-git-branch mpa/agent-1

  printf 'commit-1\n' > "$ws1/c1.txt"
  git -C "$ws1" add c1.txt
  git -C "$ws1" -c user.name="Agent 1" -c user.email="a1@example.local" -c commit.gpgsign=false commit -q -m "feat: c1.txt"
  git -C "$ws1" push -q origin mpa/agent-1
  "$E2E_BIN_DIR/mpa_project" apply --name p1 --branch mpa/agent-1
  [[ -f "$zzz/c1.txt" ]] || { echo "ZZZ missing c1.txt after first branch-granted apply" >&2; return 1; }

  printf 'commit-2\n' > "$ws1/c2.txt"
  git -C "$ws1" add c2.txt
  git -C "$ws1" -c user.name="Agent 1" -c user.email="a1@example.local" -c commit.gpgsign=false commit -q -m "feat: c2.txt"
  git -C "$ws1" push -q origin mpa/agent-1
  "$E2E_BIN_DIR/mpa_project" apply --name p1 --branch mpa/agent-1
  [[ -f "$zzz/c2.txt" ]] || { echo "ZZZ missing c2.txt after second branch-granted apply" >&2; return 1; }
}

# ---------------------------------------------------------------------------
# F12: Dual MCP: mcp + exec-mcp (T1-F12-01 .. T1-F12-05)
# ---------------------------------------------------------------------------

test_t1_f12_01() {
  _t1_03_require_bin agent-channel "agent-channel binary not built"
  _t1_03_require_tool python3 "python3 not available"

  e2e_render_memory_config
  e2e_start_daemon --roster "$E2E_FIXTURES_DIR/roster.legacy.json"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock" --timeout 15

  local cred1="$AGENT_CHANNEL_STATE_DIR/credentials/agent-1.json"
  _t1_03_write_legacy_creds "1" "$cred1"

  local raw
  raw="$(python3 "$E2E_LIB_PY" mcp-list --bin "$E2E_BIN_DIR/agent-channel" --subcommand mcp --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1")"

  local rc=0
  set +e
  python3 - "$raw" <<'PYEOF'
import json, sys

data = json.loads(sys.argv[1])
assert data.get("ok") is True, f"mcp-list failed: {data!r}"
names = {t["name"] for t in data.get("tools", [])}

baseline = {
    "whoami", "inbox", "send", "receive", "ack",
    "meeting_create", "meeting_ready", "meeting_status", "meeting_summary", "meeting_summaries",
    "memory_add", "memory_add_messages", "memory_search", "memory_list", "memory_get",
    "memory_feedback", "memory_delete", "memory_consolidate",
    "task_list", "task_summarize",
    "skill_crystallize", "skill_list", "skill_get", "skill_delete",
    "kb_upsert", "kb_search", "kb_list", "kb_get", "kb_delete",
}
captain_ext = {
    "project_info", "project_peers", "ask_human", "question_status",
    "subagent_spawn", "subagent_status", "subagent_output", "subagent_cancel",
}

missing_base = sorted(baseline - names)
assert not missing_base, f"Missing baseline MCP tools: {missing_base}"

missing_ext = sorted(captain_ext - names)
if missing_ext:
    print(f"Missing Captain extended MCP tools: {missing_ext}", file=sys.stderr)
    sys.exit(77)

assert len(names) > len(baseline), f"Expected > {len(baseline)} tools, got {len(names)}"
PYEOF
  rc=$?
  set -e
  if (( rc == 77 )); then
    _t1_03_skip "Captain extended MCP tools (project_info/ask_human/subagent_*) not yet exposed in agent-channel mcp"
  elif (( rc != 0 )); then
    return "$rc"
  fi
}

test_t1_f12_02() {
  _t1_03_require_exec_mcp
  local raw
  raw="$(python3 "$E2E_LIB_PY" mcp-list --bin "$E2E_BIN_DIR/agent-channel" --subcommand exec-mcp --strip-channel-env)"
  python3 - "$raw" <<'PYEOF'
import json, sys

data = json.loads(sys.argv[1])
assert data.get("ok") is True, f"mcp-list exec-mcp failed: {data!r}"
names = sorted(t["name"] for t in data.get("tools", []))
expected = ["bash_kill", "bash_output", "bash_start", "bash_status"]
assert names == expected, f"exec-mcp tools mismatch: expected {expected}, got {names}"
PYEOF
}

test_t1_f12_03() {
  unset MPA_DATA_DIR
  _t1_03_require_bin agent-channel "agent-channel binary not built"
  _t1_03_require_bin mpa_project "mpa_project binary not built (M2)"
  _t1_03_require_bin mpa_agent "mpa_agent binary not built (M2)"
  _t1_03_require_tool python3 "python3 not available"

  local harness
  harness="$(_t1_03_pick_harness)" || return $?

  export PATH="$E2E_BIN_DIR:$PATH"
  e2e_render_memory_config
  e2e_start_daemon --memory-dir "$AGENT_MEMORY_DIR"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock" --timeout 15

  local zzz="$E2E_REPOS_DIR/zzz"
  e2e_init_git_repo "$zzz" clean 1

  "$E2E_BIN_DIR/mpa_project" new --name p1 --location "$zzz"
  "$E2E_BIN_DIR/mpa_agent" spawn --name cap1 --id 1
  "$E2E_BIN_DIR/mpa_agent" hire --harness "$harness" --id 1 --project p1 --leader

  local cred1="$AGENT_CHANNEL_STATE_DIR/credentials/agent-1.json"
  local raw rc=0
  raw="$(python3 "$E2E_LIB_PY" mcp-list --bin "$E2E_BIN_DIR/agent-channel" --subcommand mcp --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1")"
  set +e
  python3 - "$raw" <<'PYEOF'
import json, sys
names = {t["name"] for t in json.loads(sys.argv[1]).get("tools", [])}
needed = {"project_info", "project_peers", "ask_human", "question_status", "subagent_spawn", "subagent_status", "subagent_output", "subagent_cancel"}
if not needed.issubset(names):
    sys.exit(77)
PYEOF
  rc=$?
  set -e
  if (( rc == 77 )); then
    _t1_03_skip "Captain extended MCP tools not yet exposed in agent-channel mcp"
  elif (( rc != 0 )); then
    return "$rc"
  fi

  python3 - "$E2E_LIB_DIR" "$E2E_BIN_DIR/agent-channel" "$AGENT_CHANNEL_STATE_DIR" "$cred1" <<'PYEOF'
import json, sys
sys.path.insert(0, sys.argv[1])
from e2e_lib import McpClient

def tool_json(res):
    assert not res.get("isError"), f"MCP tool returned error: {res!r}"
    sc = res.get("structuredContent")
    if isinstance(sc, dict):
        return sc
    return json.loads(res["content"][0]["text"])

with McpClient(sys.argv[2], subcommand="mcp", state_dir=sys.argv[3], cred_file=sys.argv[4]) as mcp:
    mcp.initialize()
    who = tool_json(mcp.call_tool("whoami", {}))
    assert who.get("agent_id") == "1", f"whoami mismatch: {who!r}"
    pinfo = tool_json(mcp.call_tool("project_info", {}))
    assert pinfo.get("project_name") == "p1" or (pinfo.get("project", {})).get("name") == "p1", f"project_info mismatch: {pinfo!r}"
    sstat = tool_json(mcp.call_tool("subagent_status", {}))
    assert isinstance(sstat, dict), f"subagent_status mismatch: {sstat!r}"
PYEOF
}

test_t1_f12_04() {
  _t1_03_require_exec_mcp
  # Verify credential-free & daemon-free operation (no channel.sock in $AGENT_CHANNEL_STATE_DIR)
  [[ ! -e "$AGENT_CHANNEL_STATE_DIR/channel.sock" ]] || {
    echo "Unexpected channel.sock in daemon-free test" >&2
    return 1
  }

  python3 - "$E2E_LIB_DIR" "$E2E_BIN_DIR/agent-channel" <<'PYEOF'
import json, sys, time
sys.path.insert(0, sys.argv[1])
from e2e_lib import McpClient

def tool_json(res):
    assert not res.get("isError"), f"MCP tool returned error: {res!r}"
    sc = res.get("structuredContent")
    if isinstance(sc, dict):
        return sc
    return json.loads(res["content"][0]["text"])

with McpClient(sys.argv[2], subcommand="exec-mcp", strip_channel_env=True) as client:
    client.initialize()
    start = tool_json(client.call_tool("bash_start", {"command": "echo ok"}))
    job_id = start["job_id"]
    deadline = time.monotonic() + 5.0
    st = None
    final = None
    while time.monotonic() < deadline:
        st = tool_json(client.call_tool("bash_status", {"job_id": job_id}))
        state = st.get("state") or st.get("status")
        if state in ("exited", "completed"):
            final = st
            break
        time.sleep(0.05)
    assert final is not None, f"echo ok did not reach terminal exited/completed in 5s; last status={st!r}"
    assert final.get("exit_code") == 0, f"Unexpected exit_code: {final!r}"
    out = tool_json(client.call_tool("bash_output", {"job_id": job_id, "offset": 0, "limit": 4096}))
    text = out.get("output") if out.get("output") is not None else out.get("data", "")
    assert "ok" in text, f"Expected 'ok' in bash_output, got {out!r}"
PYEOF
}

test_t1_f12_05() {
  _t1_03_require_bin agent-channel "agent-channel binary not built"
  _t1_03_require_tool python3 "python3 not available"

  e2e_render_memory_config
  local cred1="$AGENT_CHANNEL_STATE_DIR/credentials/agent-1.json"
  local cred2="$AGENT_CHANNEL_STATE_DIR/credentials/agent-2.json"

  if _t1_03_has_bin mpa_project && _t1_03_has_bin mpa_agent; then
    unset MPA_DATA_DIR
    local harness
    harness="$(_t1_03_pick_harness)" || return $?
    export PATH="$E2E_BIN_DIR:$PATH"
    e2e_start_daemon --memory-dir "$AGENT_MEMORY_DIR"
    e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock" --timeout 15
    local zzz="$E2E_REPOS_DIR/zzz"
    e2e_init_git_repo "$zzz" clean 1
    "$E2E_BIN_DIR/mpa_project" new --name p1 --location "$zzz"
    "$E2E_BIN_DIR/mpa_agent" spawn --name a1 --id 1
    "$E2E_BIN_DIR/mpa_agent" spawn --name a2 --id 2
    "$E2E_BIN_DIR/mpa_agent" hire --harness "$harness" --id 1 --project p1 --leader
    "$E2E_BIN_DIR/mpa_agent" hire --harness "$harness" --id 2 --project p1
  else
    e2e_start_daemon --roster "$E2E_FIXTURES_DIR/roster.legacy.json"
    e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock" --timeout 15
    _t1_03_write_legacy_creds "1" "$cred1"
    _t1_03_write_legacy_creds "2" "$cred2"
  fi

  e2e_assert_file_mode "$cred1" "0600"
  e2e_assert_file_mode "$cred2" "0600"

  python3 - "$E2E_LIB_DIR" "$E2E_BIN_DIR/agent-channel" "$AGENT_CHANNEL_STATE_DIR" "$cred1" "$cred2" <<'PYEOF'
import json, sys, time
sys.path.insert(0, sys.argv[1])
from e2e_lib import McpClient

bin_path, state_dir, cred1, cred2 = sys.argv[2:6]

def parse_rpc_tool(msg):
    assert "error" not in msg or msg["error"] is None, f"JSON-RPC error: {msg!r}"
    res = msg["result"]
    assert res.get("isError") is False, f"Tool call returned isError: {res!r}"
    sc = res.get("structuredContent")
    if isinstance(sc, dict):
        return sc
    return json.loads(res["content"][0]["text"])

with (
    McpClient(bin_path, subcommand="mcp", state_dir=state_dir, cred_file=cred1) as mcp1,
    McpClient(bin_path, subcommand="mcp", state_dir=state_dir, cred_file=cred2) as mcp2,
):
    mcp1.initialize()
    mcp2.initialize()

    # Fire 3 concurrent calls on mcp1's single stdio pipe:
    # long-poll receive(2000ms) followed by inbox and send(to="2").
    t0 = time.monotonic()
    id_recv = mcp1.begin_request("tools/call", {"name": "receive", "arguments": {"wait_ms": 2000}})
    id_inbox = mcp1.begin_request("tools/call", {"name": "inbox", "arguments": {}})
    id_send = mcp1.begin_request(
        "tools/call",
        {
            "name": "send",
            "arguments": {
                "to": "2",
                "request_id": "t1-f12-05-send",
                "payload": {"msg": "concurrent"},
            },
        },
    )

    # Both inbox & send must resolve out-of-order well before the 2000ms receive completes.
    msg_inbox = mcp1.wait_response(id_inbox, timeout=1.5)
    msg_send = mcp1.wait_response(id_send, timeout=1.5)
    fast_elapsed = time.monotonic() - t0
    assert fast_elapsed < 1.5, f"Out-of-order calls blocked behind receive(): {fast_elapsed:.3f}s"

    assert msg_inbox.get("id") == id_inbox
    inbox_data = parse_rpc_tool(msg_inbox)
    assert inbox_data.get("pending") == 0, f"Expected 0 pending messages for agent 1: {inbox_data!r}"

    assert msg_send.get("id") == id_send
    send_data = parse_rpc_tool(msg_send)
    assert send_data.get("ok") is True, f"send to agent 2 failed: {send_data!r}"

    # Wake mcp1's still-in-flight receive() by sending from mcp2 ("2" -> "1").
    wake_res = mcp2.call_tool(
        "send",
        {
            "to": "1",
            "request_id": "t1-f12-05-wake",
            "payload": {"wake": True},
        },
    )
    assert wake_res.get("isError") is False, f"wake send failed: {wake_res!r}"

    msg_recv = mcp1.wait_response(id_recv, timeout=2.5)
    assert msg_recv.get("id") == id_recv
    recv_data = parse_rpc_tool(msg_recv)
    msgs = recv_data.get("messages", [])
    assert len(msgs) == 1, f"Expected 1 message on wake, got {recv_data!r}"
    assert msgs[0].get("sender") == "2", f"Expected sender '2', got {msgs[0]!r}"
    assert msgs[0].get("payload") == {"wake": True}, f"Payload mismatch: {msgs[0]!r}"
PYEOF
}

# ---------------------------------------------------------------------------
# Registration (20 Cases: T1-F09-01 .. T1-F12-05)
# ---------------------------------------------------------------------------

e2e_register_test "T1-F09-01" "1" "F09" "test_t1_f09_01" "REST /api/v1/projects lifecycle (create, list, get, leader, pause, resume)"
e2e_register_test "T1-F09-02" "1" "F09" "test_t1_f09_02" "REST /api/v1/orchestrator/agents lifecycle (spawn, hire, status, logs, switch, restart, fire, kill)"
e2e_register_test "T1-F09-03" "1" "F09" "test_t1_f09_03" "SSE /api/v1/projects/{name}/events streams messages, questions, and answers"
e2e_register_test "T1-F09-04" "1" "F09" "test_t1_f09_04" "WebSocket /api/v1/projects/{name}/events auth, upgrade, and event delivery"
e2e_register_test "T1-F09-05" "1" "F09" "test_t1_f09_05" "Reserved /api/v1/agents/{id}/gateway responds per contract"

e2e_register_test "T1-F10-01" "1" "F10" "test_t1_f10_01" "exec-mcp bash_start returns job_id and positive pgid"
e2e_register_test "T1-F10-02" "1" "F10" "test_t1_f10_02" "exec-mcp bash_status transitions running to exited with exit_code and last_output_ms"
e2e_register_test "T1-F10-03" "1" "F10" "test_t1_f10_03" "exec-mcp bash_output incremental pagination without duplication or truncation"
e2e_register_test "T1-F10-04" "1" "F10" "test_t1_f10_04" "exec-mcp bash_kill terminates entire process group with zero orphans"
e2e_register_test "T1-F10-05" "1" "F10" "test_t1_f10_05" "exec-mcp timeout_sec watchdog kills timed-out PGID cleanly"

e2e_register_test "T1-F11-01" "1" "F11" "test_t1_f11_01" "mpa_project new creates bare hub.git mirroring ZZZ without modifying ZZZ"
e2e_register_test "T1-F11-02" "1" "F11" "test_t1_f11_02" "mpa_agent hire creates independent --local clones on mpa/agent-<id>"
e2e_register_test "T1-F11-03" "1" "F11" "test_t1_f11_03" "Peer push/fetch via hub.git isolates ZZZ from unapproved changes"
e2e_register_test "T1-F11-04" "1" "F11" "test_t1_f11_04" "Human --grant-git-once permits one apply to ZZZ then blocks next apply"
e2e_register_test "T1-F11-05" "1" "F11" "test_t1_f11_05" "Human --grant-git-branch permits sequential applies on granted branch"

e2e_register_test "T1-F12-01" "1" "F12" "test_t1_f12_01" "Captain mcp tools/list exposes 29 baseline plus extended project/human/subagent tools"
e2e_register_test "T1-F12-02" "1" "F12" "test_t1_f12_02" "Credential-free exec-mcp tools/list exposes strictly 4 bash tools"
e2e_register_test "T1-F12-03" "1" "F12" "test_t1_f12_03" "Captain mcp invokes whoami, project_info, and subagent_status"
e2e_register_test "T1-F12-04" "1" "F12" "test_t1_f12_04" "Credential-free exec-mcp runs bash_start, bash_status, and bash_output without channel.sock"
e2e_register_test "T1-F12-05" "1" "F12" "test_t1_f12_05" "agent-channel mcp resolves concurrent out-of-order calls on single stdio pipe"

if [[ "${BASH_SOURCE[0]}" == "${0}" ]]; then
  e2e_dispatch_registered
fi
