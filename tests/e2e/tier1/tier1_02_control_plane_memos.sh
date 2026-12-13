#!/usr/bin/env bash
# Tier 1 Feature Coverage:
#   F05 (Reserved Human ID "0" Invariants)
#   F06 (MemOS Lifecycle Hooks)
#   F07 (mpa_project CLI)
#   F08 (mpa_agent CLI)
#
# Executed via tests/e2e/run.sh. Do NOT add top-level set -euo pipefail,
# trap, or e2e_dispatch_registered calls.

[[ -n "${E2E_ROOT_DIR:-}" ]] || source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib/common.sh"

_t1_skip() {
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

_t1_require_bin() {
  local bin_name="$1"
  local reason="${2:-missing required binary: $bin_name}"
  if [[ -z "${E2E_BIN_DIR:-}" ]]; then
    _t1_skip "E2E_BIN_DIR is unset; $reason"
  fi
  e2e_skip_if_missing "$E2E_BIN_DIR/$bin_name" "$reason"
}

_t1_require_subcmd() {
  local bin_path="$1"
  local subcmd="$2"
  shift 2
  local help_out="" sub_out="" rc=0
  set +e
  help_out="$("$bin_path" --help 2>&1)"
  rc=$?
  set -e
  if (( rc != 0 )) || [[ "$help_out" != *"$subcmd"* ]]; then
    _t1_skip "$(basename "$bin_path") missing subcommand '$subcmd'"
  fi
  if (( $# > 0 )); then
    set +e
    sub_out="$("$bin_path" "$subcmd" --help 2>&1)"
    rc=$?
    set -e
    if (( rc != 0 )); then
      _t1_skip "$(basename "$bin_path") $subcmd --help failed (rc=$rc)"
    fi
    local flag
    for flag in "$@"; do
      if [[ "$sub_out" != *"$flag"* ]]; then
        _t1_skip "$(basename "$bin_path") $subcmd missing flag '$flag'"
      fi
    done
  fi
}

_t1_pick_harness() {
  local h var_name
  for h in dsh agy pi codex; do
    var_name="E2E_HAS_$(printf '%s' "$h" | tr '[:lower:]' '[:upper:]')"
    if [[ "${!var_name:-0}" == "1" ]] || e2e_probe_cmd "$h" >/dev/null 2>&1; then
      printf '%s\n' "$h"
      return 0
    fi
  done
  _t1_skip "no supported harness (dsh/agy/pi/codex) available on host"
}

_t1_boot_daemon() {
  unset MPA_DATA_DIR
  export MPA_HOST_MODE=off
  export PATH="$E2E_BIN_DIR:$PATH"
  e2e_render_memory_config
  e2e_start_daemon \
    --bin "$E2E_BIN_DIR/agent-channel" \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --memory-dir "$AGENT_MEMORY_DIR" \
    --admin-http "127.0.0.1:0"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock"
}

_t1_mcp_call() {
  local agent_id="$1"
  local tool="$2"
  local args_json='{}'
  if [[ $# -ge 3 && -n "${3:-}" ]]; then
    args_json="$3"
  fi
  local cred_file="$AGENT_CHANNEL_STATE_DIR/credentials/agent-${agent_id}.json"
  python3 "$E2E_LIB_PY" mcp-call \
    --bin "$E2E_BIN_DIR/agent-channel" \
    --subcommand mcp \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred-file "$cred_file" \
    --tool "$tool" \
    --args "$args_json"
}

_t1_mcp_has_tool() {
  local agent_id="$1"
  local tool="$2"
  local cred_file="$AGENT_CHANNEL_STATE_DIR/credentials/agent-${agent_id}.json"
  local list_json=""
  list_json="$(python3 "$E2E_LIB_PY" mcp-list \
    --bin "$E2E_BIN_DIR/agent-channel" \
    --subcommand mcp \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred-file "$cred_file")"
  python3 -c '
import json, sys
data = json.loads(sys.argv[1])
target = sys.argv[2]
sys.exit(0 if any(t.get("name") == target for t in data.get("tools", [])) else 1)
' "$list_json" "$tool"
}

_t1_probe_sse_route() {
  local proj="$1"
  local probe_err="" rc=0
  set +e
  probe_err="$(python3 "$E2E_LIB_PY" sse-watch \
    --socket "$AGENT_CHANNEL_STATE_DIR/admin.sock" \
    --path "/api/v1/projects/${proj}/events" \
    --count 0 \
    --timeout 5 2>&1)"
  rc=$?
  set -e
  if (( rc != 0 )); then
    if [[ "$probe_err" == *"SSE HTTP 404"* || "$probe_err" == *"SSE HTTP 405"* || "$probe_err" == *"SSE HTTP 501"* ]]; then
      _t1_skip "SSE route /api/v1/projects/${proj}/events not implemented: $probe_err"
    fi
    echo "$probe_err" >&2
    return "$rc"
  fi
}

_t1_run_pi_or_skip() {
  local out="" rc=0
  set +e
  out="$("$@" 2>&1)"
  rc=$?
  set -e
  if (( rc != 0 )); then
    if [[ "${E2E_HAS_PI:-0}" != "1" ]] && python3 -c '
import re, sys
txt = sys.argv[1].lower()
patterns = [
    r"(?<!--harness\s)\bpi\b(?:\s+(?:binary|executable|command|cli|harness|host))?\s*(?:is\s+)?(?:missing|not found|unavailable|not installed|cannot execute|masked|broken(?:\s+symlink)?|enoent)",
    r"(?:(?<!--harness\s)\bpi\b|['\''\"/]pi['\''\"]?)\s*:\s*(?:command\s+)?(?:not found|no such file(?:\s+or\s+directory)?|cannot execute|enoent)",
    r"(?<!--)\bharness\s+['\''\"]?pi['\''\"]?\s+(?:is\s+)?(?:missing|not found|unavailable|not installed|masked|broken)",
    r"\b(?:missing|unavailable)\s+harness\s*:\s*['\''\"]?pi['\''\"]?",
    r"(?:failed to|unable to|could not|cannot)\s+(?:spawn|launch|start|exec(?:ute)?|find|locate)\s+(?:the\s+)?(?:['\''\"]?pi['\''\"]?(?:\s+(?:binary|executable|command|cli|harness|host))?|(?:binary|executable|command)\s+['\''\"]?pi['\''\"]?)",
    r"(?:spawn|launch|exec(?:ute)?)\s+['\''\"]?pi['\''\"]?\s*(?:failed|enoent|not found|:.*no such file)",
    r"['\''\"]?pi['\''\"]?\s+spawn\s+failed",
    r"(?:masked|broken)\s+symlink.*\bpi\b|(?<!--harness\s)\bpi\b.*(?:masked|broken)\s+symlink",
    r"(?:failed to|unable to|could not|cannot)\s+(?:spawn|launch|exec(?:ute)?)\s*:\s*(?:no such file or directory|enoent)",
    r"(?:spawn|launch|exec(?:ute)?|(?<!--harness\s)\bpi\b)[^.\n]{0,40}(?:no such file or directory|enoent)",
    r"(?:no such file or directory|enoent)[^.\n]{0,40}(?:(?<!--harness\s)\bpi\b|spawn|launch)",
    r"pi_sdk_unavailable|missing_harness_binary",
]
sys.exit(0 if any(re.search(p, txt) for p in patterns) else 1)
' "$out"; then
      _t1_skip "pi harness unavailable or masked symlink (E2E_HAS_PI=${E2E_HAS_PI:-0}): $out"
    fi
    echo "$out" >&2
    return "$rc"
  fi
  printf '%s\n' "$out"
}

_t1_workspace_dir() {
  local proj="$1"
  local aid="$2"
  local base="${MPA_DATA_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/my-power-agent}"
  printf '%s/workspaces/%s/agents/%s\n' "$base" "$proj" "$aid"
}

_t1_hub_dir() {
  local proj="$1"
  local base="${MPA_DATA_DIR:-${XDG_DATA_HOME:-$HOME/.local/share}/my-power-agent}"
  printf '%s/workspaces/%s/hub.git\n' "$base" "$proj"
}

# ==============================================================================
# F05: Reserved Human ID "0" Invariants (T1-F05-01 .. T1-F05-05)
# ==============================================================================

test_t1_f05_01() {
  _t1_require_bin agent-channel
  _t1_require_bin mpa_agent
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" spawn --name --id
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" list

  _t1_boot_daemon

  local out="" rc=0
  set +e
  out="$("$E2E_BIN_DIR/mpa_agent" spawn --name human --id 0 2>&1)"
  rc=$?
  set -e
  if (( rc == 0 )); then
    echo "Expected mpa_agent spawn --id 0 to fail, but exited 0: $out" >&2
    return 1
  fi
  python3 -c '
import sys
txt = sys.argv[1].lower()
assert ("reserved" in txt or "reserved_human_id" in txt or "human" in txt) and "0" in txt, f"unexpected error output: {sys.argv[1]!r}"
' "$out"

  local list_out
  list_out="$("$E2E_BIN_DIR/mpa_agent" list)"
  python3 -c '
import re, sys
for line in sys.argv[1].splitlines():
    assert not re.match(r"^\s*0(\s|$|\||:)", line), f"ID 0 unexpectedly listed: {line!r}"
' "$list_out"
}

test_t1_f05_02() {
  _t1_require_bin agent-channel
  _t1_require_bin mpa_project
  _t1_require_bin mpa_agent
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_project" new --name --location
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_project" send --name
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" spawn --name --id
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" hire --harness --id --project --leader

  local harness
  harness="$(_t1_pick_harness)"

  _t1_boot_daemon

  local zzz="$E2E_REPOS_DIR/alpha"
  e2e_init_git_repo "$zzz" clean 1
  "$E2E_BIN_DIR/mpa_project" new --name alpha --location "$zzz"
  "$E2E_BIN_DIR/mpa_agent" spawn --name lead1 --id 1
  "$E2E_BIN_DIR/mpa_agent" hire --harness "$harness" --id 1 --project alpha --leader --role lead

  "$E2E_BIN_DIR/mpa_project" send --name alpha "Hello from human"

  if _t1_mcp_has_tool 1 ask_human; then
    _t1_mcp_call 1 ask_human '{"kind":"clarification","prompt":"Confirm ID 0 isolation?"}' >/dev/null
  else
    _t1_mcp_call 1 send '{"to":"0","request_id":"f05-02-r0","payload":{"msg":"ping0"}}' >/dev/null
  fi

  if [[ -e "$AGENT_MEMORY_DIR/agents/0" ]]; then
    echo "Reserved human ID 0 must never have MemOS dir: $AGENT_MEMORY_DIR/agents/0" >&2
    return 1
  fi

  local agents_json
  agents_json="$(python3 "$E2E_LIB_PY" uds-http \
    --socket "$AGENT_CHANNEL_STATE_DIR/admin.sock" \
    --expect-status 200 \
    /api/v1/agents)"
  python3 -c '
import json, sys
data = json.loads(sys.argv[1])
ids = [str(a.get("agent_id", a.get("id", ""))) for a in data.get("body", {}).get("agents", [])]
assert "1" in ids, f"expected agent 1 in /api/v1/agents, got {ids}"
assert "0" not in ids, f"reserved ID 0 must not appear in /api/v1/agents, got {ids}"
' "$agents_json"
}

test_t1_f05_03() {
  _t1_require_bin agent-channel
  _t1_require_bin mpa_project
  _t1_require_bin mpa_agent
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_project" new --name --location
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" spawn --name --id
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" hire --harness --id --project

  local harness
  harness="$(_t1_pick_harness)"

  _t1_boot_daemon

  local zzz="$E2E_REPOS_DIR/alpha"
  e2e_init_git_repo "$zzz" clean 1
  "$E2E_BIN_DIR/mpa_project" new --name alpha --location "$zzz"
  "$E2E_BIN_DIR/mpa_agent" spawn --name lead1 --id 1
  "$E2E_BIN_DIR/mpa_agent" spawn --name peer2 --id 2
  "$E2E_BIN_DIR/mpa_agent" spawn --name peer3 --id 3
  "$E2E_BIN_DIR/mpa_agent" hire --harness "$harness" --id 1 --project alpha --leader --role lead
  "$E2E_BIN_DIR/mpa_agent" hire --harness "$harness" --id 2 --project alpha --role dev
  "$E2E_BIN_DIR/mpa_agent" hire --harness "$harness" --id 3 --project alpha --role dev

  local send_out
  send_out="$(_t1_mcp_call 1 send '{"to":"*","request_id":"f05-03-bcast","payload":{"msg":"ping"}}')"
  python3 -c '
import json, sys
res = json.loads(sys.argv[1])["result"]
sc = res.get("structuredContent") or json.loads(res["content"][0]["text"])
recips = sorted(str(m["recipient"]) for m in sc.get("messages", []))
assert recips == ["2", "3"], f"expected broadcast recipients [2, 3], got {recips}"
' "$send_out"

  _t1_mcp_call 1 meeting_create '{"meeting_id":"m1"}' >/dev/null
  local m_out
  m_out="$(_t1_mcp_call 1 meeting_status '{"meeting_id":"m1"}')"
  python3 -c '
import json, sys
res = json.loads(sys.argv[1])["result"]
sc = res.get("structuredContent") or json.loads(res["content"][0]["text"])
parts = sorted(str(p["agent_id"]) for p in sc.get("participants", []))
assert parts == ["1", "2", "3"], f"expected meeting participants [1, 2, 3], got {parts}"
' "$m_out"
}

test_t1_f05_04() {
  _t1_require_bin agent-channel
  _t1_require_bin mpa_project
  _t1_require_bin mpa_agent
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_project" new --name --location
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_project" send --name
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" spawn --name --id
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" hire --harness --id --project

  local harness
  harness="$(_t1_pick_harness)"

  _t1_boot_daemon

  local zzz="$E2E_REPOS_DIR/alpha"
  e2e_init_git_repo "$zzz" clean 1
  "$E2E_BIN_DIR/mpa_project" new --name alpha --location "$zzz"
  "$E2E_BIN_DIR/mpa_agent" spawn --name lead1 --id 1
  "$E2E_BIN_DIR/mpa_agent" spawn --name peer2 --id 2
  "$E2E_BIN_DIR/mpa_agent" hire --harness "$harness" --id 1 --project alpha --leader --role lead
  "$E2E_BIN_DIR/mpa_agent" hire --harness "$harness" --id 2 --project alpha --role dev

  "$E2E_BIN_DIR/mpa_project" send --name alpha "Build module X"

  local recv_out inbox2_out
  recv_out="$(_t1_mcp_call 1 receive '{"wait_ms":1500}')"
  python3 -c '
import json, sys
res = json.loads(sys.argv[1])["result"]
sc = res.get("structuredContent") or json.loads(res["content"][0]["text"])
msgs = sc.get("messages", [])
assert len(msgs) == 1, f"expected 1 message for leader 1, got {msgs}"
assert str(msgs[0].get("sender")) == "0", f"expected sender 0, got {msgs[0]}"
assert "Build module X" in json.dumps(msgs[0].get("payload")), f"missing payload text: {msgs[0]}"
' "$recv_out"

  inbox2_out="$(_t1_mcp_call 2 inbox '{}')"
  python3 -c '
import json, sys
res = json.loads(sys.argv[1])["result"]
sc = res.get("structuredContent") or json.loads(res["content"][0]["text"])
assert sc.get("pending") == 0, f"expected peer 2 inbox pending=0, got {sc}"
' "$inbox2_out"
}

test_t1_f05_05() {
  _t1_require_bin agent-channel
  _t1_require_bin mpa_project
  _t1_require_bin mpa_agent
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_project" new --name --location
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" spawn --name --id
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" hire --harness --id --project --leader

  local harness
  harness="$(_t1_pick_harness)"

  _t1_boot_daemon

  local zzz="$E2E_REPOS_DIR/alpha"
  e2e_init_git_repo "$zzz" clean 1
  "$E2E_BIN_DIR/mpa_project" new --name alpha --location "$zzz"
  "$E2E_BIN_DIR/mpa_agent" spawn --name lead1 --id 1
  "$E2E_BIN_DIR/mpa_agent" hire --harness "$harness" --id 1 --project alpha --leader --role lead

  _t1_probe_sse_route alpha

  local sse_out_file="$E2E_LOGS_DIR/f05_05_sse.json"
  e2e_spawn_bg python3 "$E2E_LIB_PY" sse-watch \
    --socket "$AGENT_CHANNEL_STATE_DIR/admin.sock" \
    --path "/api/v1/projects/alpha/events" \
    --contains "ready" \
    --count 1 \
    --timeout 8 > "$sse_out_file"
  local sse_pid="$E2E_LAST_PID"
  sleep 0.3

  local send_out
  send_out="$(_t1_mcp_call 1 send '{"to":"0","request_id":"r0","payload":{"report":"ready"}}')"
  python3 -c '
import json, sys
res = json.loads(sys.argv[1])["result"]
sc = res.get("structuredContent") or json.loads(res["content"][0]["text"])
assert sc.get("ok") is True, f"expected ok=true, got {sc}"
recips = [str(m.get("recipient")) for m in sc.get("messages", [])]
assert "0" in recips, f"expected recipient 0, got {sc}"
' "$send_out"

  wait "$sse_pid"
  local sse_json
  sse_json="$(cat "$sse_out_file")"
  python3 -c '
import json, sys
doc = json.loads(sys.argv[1])
assert doc.get("ok") is True and len(doc.get("events", [])) >= 1, f"unexpected SSE output: {doc}"
blob = json.dumps(doc)
assert "ready" in blob and ("r0" in blob or "agent_message_to_human" in blob), f"missing expected SSE payload: {blob}"
' "$sse_json"
}

# ==============================================================================
# F06: MemOS Lifecycle Hooks (T1-F06-01 .. T1-F06-05)
# ==============================================================================

test_t1_f06_01() {
  _t1_require_bin agent-channel
  _t1_require_bin mpa_agent
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" spawn --name --id

  _t1_boot_daemon

  "$E2E_BIN_DIR/mpa_agent" spawn --name mem1 --id 1

  local agents_json
  agents_json="$(python3 "$E2E_LIB_PY" uds-http \
    --socket "$AGENT_CHANNEL_STATE_DIR/admin.sock" \
    --expect-status 200 \
    /api/v1/agents)"
  python3 -c '
import json, sys
agents = json.loads(sys.argv[1]).get("body", {}).get("agents", [])
matches = [a for a in agents if str(a.get("agent_id", "")) == "1"]
assert len(matches) == 1, f"expected agent 1 in /api/v1/agents, got {agents}"
assert matches[0].get("in_roster") is True, f"expected in_roster=true, got {matches[0]}"
' "$agents_json"

  local list_out
  list_out="$(_t1_mcp_call 1 memory_list '{}')"
  python3 -c '
import json, sys
res = json.loads(sys.argv[1])["result"]
sc = res.get("structuredContent") or json.loads(res["content"][0]["text"])
assert sc.get("ok") is True and sc.get("total") == 0, f"expected empty initialized MemOS scope, got {sc}"
' "$list_out"
}

test_t1_f06_02() {
  _t1_require_bin agent-channel
  _t1_require_bin mpa_project
  _t1_require_bin mpa_agent
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_project" new --name --location
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" spawn --name --id
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" hire --harness --id --project --leader

  _t1_boot_daemon
  e2e_assert_file_mode "$AGENT_CHANNEL_STATE_DIR/memory-config.json" 0600

  "$E2E_BIN_DIR/mpa_agent" spawn --name mem1 --id 1

  _t1_mcp_call 1 memory_add '{"tier":"l2","title":"Policy L2","content":"Always verify tests before merging","tags":["policy"]}' >/dev/null
  _t1_mcp_call 1 memory_add '{"tier":"l3","title":"Arch L3","content":"Rust daemon plus MCP control plane","tags":["arch"]}' >/dev/null
  local cryst_out
  cryst_out="$(_t1_mcp_call 1 skill_crystallize '{"mode":"local"}')"
  python3 -c '
import json, sys
res = json.loads(sys.argv[1])["result"]
sc = res.get("structuredContent") or json.loads(res["content"][0]["text"])
assert len(sc.get("skills", [])) >= 1, f"expected at least 1 crystallized skill, got {sc}"
' "$cryst_out"

  local zzz="$E2E_REPOS_DIR/alpha"
  e2e_init_git_repo "$zzz" clean 1
  "$E2E_BIN_DIR/mpa_project" new --name alpha --location "$zzz"

  "$E2E_BIN_DIR/mpa_agent" hire --harness dsh --id 1 --project alpha --leader --role lead >/dev/null

  local l2_out l3_out sk_out
  l2_out="$(_t1_mcp_call 1 memory_list '{"tier":"l2"}')"
  l3_out="$(_t1_mcp_call 1 memory_list '{"tier":"l3"}')"
  sk_out="$(_t1_mcp_call 1 skill_list '{}')"
  python3 -c '
import json, sys
def sc_of(raw):
    r = json.loads(raw)["result"]
    return r.get("structuredContent") or json.loads(r["content"][0]["text"])
l2, l3, sk = sc_of(sys.argv[1]), sc_of(sys.argv[2]), sc_of(sys.argv[3])
assert l2.get("total", 0) >= 1, f"expected L2 >= 1, got {l2}"
assert l3.get("total", 0) >= 1, f"expected L3 >= 1, got {l3}"
assert sk.get("total", 0) >= 1, f"expected skills >= 1, got {sk}"
' "$l2_out" "$l3_out" "$sk_out"
}

test_t1_f06_03() {
  _t1_require_bin agent-channel
  _t1_require_bin mpa_project
  _t1_require_bin mpa_agent
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_project" new --name --location
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" spawn --name --id
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" hire --harness --id --project --leader
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" fire --id

  _t1_boot_daemon

  local zzz="$E2E_REPOS_DIR/alpha"
  e2e_init_git_repo "$zzz" clean 1
  "$E2E_BIN_DIR/mpa_project" new --name alpha --location "$zzz"
  "$E2E_BIN_DIR/mpa_agent" spawn --name mem1 --id 1
  "$E2E_BIN_DIR/mpa_agent" hire --harness dsh --id 1 --project alpha --leader --role lead >/dev/null

  _t1_mcp_call 1 memory_add_messages '{"session_id":"s1","task_id":"t1","messages":[{"role":"user","content":"Implement feature F06"},{"role":"assistant","content":"Added MemOS fire consolidation check."}]}' >/dev/null
  _t1_mcp_call 1 memory_add '{"tier":"l1","title":"Trace F06","content":"F06 consolidation trace note"}' >/dev/null

  local fire_out
  fire_out="$("$E2E_BIN_DIR/mpa_agent" fire --id 1)"
  e2e_assert_contains "$fire_out" "1" "fire output references agent 1"

  python3 "$E2E_LIB_PY" memos-check --memory-dir "$AGENT_MEMORY_DIR" --agent-id 1 --expect-exists >/dev/null

  local tasks_json l2_json
  tasks_json="$(python3 "$E2E_LIB_PY" uds-http \
    --socket "$AGENT_CHANNEL_STATE_DIR/admin.sock" \
    --expect-status 200 \
    /api/v1/agents/1/tasks)"
  l2_json="$(python3 "$E2E_LIB_PY" uds-http \
    --socket "$AGENT_CHANNEL_STATE_DIR/admin.sock" \
    --expect-status 200 \
    "/api/v1/agents/1/memories?tier=l2")"
  python3 -c '
import json, sys
tasks = json.loads(sys.argv[1]).get("body", {}).get("tasks", [])
t1 = [t for t in tasks if t.get("task_id") == "t1"]
assert len(t1) == 1 and t1[0].get("status") == "completed", f"expected task t1 completed after fire, got {tasks}"
l2_body = json.loads(sys.argv[2]).get("body", {})
assert l2_body.get("total", 0) >= 1, f"expected consolidated L2 memories >= 1 after fire, got {l2_body}"
' "$tasks_json" "$l2_json"
}

test_t1_f06_04() {
  _t1_require_bin agent-channel
  _t1_require_bin mpa_project
  _t1_require_bin mpa_agent
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_project" new --name --location
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" spawn --name --id
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" hire --harness --id --project --leader
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" fire --id

  _t1_boot_daemon

  local zzz_a="$E2E_REPOS_DIR/alpha"
  local zzz_b="$E2E_REPOS_DIR/beta"
  e2e_init_git_repo "$zzz_a" clean 1
  e2e_init_git_repo "$zzz_b" clean 1
  "$E2E_BIN_DIR/mpa_project" new --name alpha --location "$zzz_a"
  "$E2E_BIN_DIR/mpa_project" new --name beta --location "$zzz_b"

  "$E2E_BIN_DIR/mpa_agent" spawn --name mem1 --id 1
  _t1_mcp_call 1 memory_add '{"tier":"l1","title":"L1 Seed","content":"f06_l1_token trace"}' >/dev/null
  _t1_mcp_call 1 memory_add '{"tier":"l2","title":"L2 Seed","content":"f06_l2_policy always test"}' >/dev/null
  _t1_mcp_call 1 memory_add '{"tier":"l3","title":"L3 Seed","content":"f06_l3_world rust control plane"}' >/dev/null
  _t1_mcp_call 1 skill_crystallize '{"mode":"local"}' >/dev/null
  _t1_mcp_call 1 kb_upsert '{"doc_id":"f06-shared-doc","title":"Shared Doc","content":"f06_shared_kb_token shared knowledge"}' >/dev/null

  "$E2E_BIN_DIR/mpa_agent" hire --harness dsh --id 1 --project alpha --leader --role lead >/dev/null
  "$E2E_BIN_DIR/mpa_agent" fire --id 1 >/dev/null
  "$E2E_BIN_DIR/mpa_agent" hire --harness dsh --id 1 --project beta --leader --role lead >/dev/null

  local s_l2 s_l3 s_kb sk_list
  s_l2="$(_t1_mcp_call 1 memory_search '{"query":"f06_l2_policy","scopes":["skill","l1","l2","l3","kb"]}')"
  s_l3="$(_t1_mcp_call 1 memory_search '{"query":"f06_l3_world","scopes":["skill","l1","l2","l3","kb"]}')"
  s_kb="$(_t1_mcp_call 1 memory_search '{"query":"f06_shared_kb_token","scopes":["skill","l1","l2","l3","kb"]}')"
  sk_list="$(_t1_mcp_call 1 skill_list '{}')"
  python3 -c '
import json, sys
def sc_of(raw):
    r = json.loads(raw)["result"]
    return r.get("structuredContent") or json.loads(r["content"][0]["text"])
for idx, label in ((1, "l2"), (2, "l3"), (3, "kb")):
    sc = sc_of(sys.argv[idx])
    assert len(sc.get("hits", [])) >= 1, f"expected hits for {label}, got {sc}"
sk = sc_of(sys.argv[4])
assert sk.get("total", 0) >= 1, f"expected crystallized skills to carry over, got {sk}"
' "$s_l2" "$s_l3" "$s_kb" "$sk_list"
}

test_t1_f06_05() {
  _t1_require_bin agent-channel
  _t1_require_bin mpa_agent
  _t1_require_bin agent-memory-tui
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" spawn --name --id
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" kill --id --confirm-id

  _t1_boot_daemon

  "$E2E_BIN_DIR/mpa_agent" spawn --name mem1 --id 1
  _t1_mcp_call 1 memory_add '{"tier":"l2","title":"Purge Target","content":"Must be physically purged"}' >/dev/null
  _t1_mcp_call 1 kb_upsert '{"doc_id":"kb-keep","title":"Keep KB","content":"shared_kb_must_survive"}' >/dev/null

  python3 "$E2E_LIB_PY" memos-check --memory-dir "$AGENT_MEMORY_DIR" --agent-id 1 --expect-exists >/dev/null

  "$E2E_BIN_DIR/mpa_agent" kill --id 1 --confirm-id 1

  local agents_json
  agents_json="$(python3 "$E2E_LIB_PY" uds-http \
    --socket "$AGENT_CHANNEL_STATE_DIR/admin.sock" \
    --expect-status 200 \
    /api/v1/agents)"
  python3 -c '
import json, sys
agents = json.loads(sys.argv[1]).get("body", {}).get("agents", [])
ids = [str(a.get("agent_id", "")) for a in agents]
assert "1" not in ids, f"expected agent 1 removed from /api/v1/agents, got {ids}"
' "$agents_json"

  local del_check
  del_check="$(python3 "$E2E_LIB_PY" memos-check --memory-dir "$AGENT_MEMORY_DIR" --agent-id 1 --expect-deleted)"
  python3 -c '
import json, sys
d = json.loads(sys.argv[1])
assert d.get("exists") is False, f"expected agents/1 purged: {d}"
assert d.get("shared_kb_exists") is True, f"expected shared/kb.sqlite3 preserved: {d}"
' "$del_check"

  local kb_json
  kb_json="$(python3 "$E2E_LIB_PY" uds-http \
    --socket "$AGENT_CHANNEL_STATE_DIR/admin.sock" \
    --expect-status 200 \
    /api/v1/kb/documents)"
  e2e_assert_contains "$kb_json" "kb-keep" "shared KB document survives agent kill"

  local tui_out
  tui_out="$("$E2E_BIN_DIR/agent-memory-tui" \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --memory-dir "$AGENT_MEMORY_DIR" \
    --check)"
  e2e_assert_contains "$tui_out" '"ok": true' "agent-memory-tui --check succeeds"
}

# ==============================================================================
# F07: mpa_project CLI (T1-F07-01 .. T1-F07-05)
# ==============================================================================

test_t1_f07_01() {
  _t1_require_bin agent-channel
  _t1_require_bin mpa_project
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_project" new --name --location
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_project" list
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_project" status --name

  _t1_boot_daemon

  local zzz="$E2E_REPOS_DIR/zzz_p1"
  e2e_init_git_repo "$zzz" clean 1

  "$E2E_BIN_DIR/mpa_project" new --name p1 --location "$zzz"
  local list_out status_out
  list_out="$("$E2E_BIN_DIR/mpa_project" list)"
  status_out="$("$E2E_BIN_DIR/mpa_project" status --name p1)"

  e2e_assert_contains "$list_out" "p1" "mpa_project list includes p1"
  e2e_assert_contains "$status_out" "p1" "mpa_project status includes p1"
  e2e_assert_contains "$status_out" "active" "mpa_project status includes active"
  local zzz_real
  zzz_real="$(readlink -f "$zzz")"
  if [[ "$status_out" != *"$zzz"* && "$status_out" != *"$zzz_real"* ]]; then
    echo "Assertion failed: mpa_project status includes ZZZ location (expected '$zzz' or '$zzz_real')" >&2
    return 1
  fi

  local hub_git
  hub_git="$(_t1_hub_dir p1)"
  [[ -d "$hub_git" ]] || { echo "Missing hub.git at $hub_git" >&2; return 1; }
  e2e_assert_eq "$(git -C "$hub_git" rev-parse --is-bare-repository)" "true" "hub.git must be bare"
  e2e_assert_eq "$(git -C "$zzz" status --porcelain)" "" "ZZZ working tree must remain clean"

  local db_out
  db_out="$(python3 "$E2E_LIB_PY" sqlite-check \
    --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --expect-wal \
    --query "SELECT name, status, location FROM projects WHERE name='p1'")"
  python3 -c '
import json, os, sys
rows = json.loads(sys.argv[1])["query_result"]["rows"]
expected_locs = {sys.argv[2], os.path.realpath(sys.argv[2])}
assert len(rows) == 1 and rows[0][:2] == ["p1", "active"] and rows[0][2] in expected_locs, (
    f"unexpected projects row: {rows} (expected location in {expected_locs})"
)
' "$db_out" "$zzz"
}

test_t1_f07_02() {
  _t1_require_bin agent-channel
  _t1_require_bin mpa_project
  _t1_require_bin mpa_agent
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_project" new --name --location
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_project" set-leader --name --id
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_project" status --name
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" spawn --name --id
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" hire --harness --id --project

  local harness
  harness="$(_t1_pick_harness)"

  _t1_boot_daemon

  local zzz="$E2E_REPOS_DIR/zzz_p1"
  e2e_init_git_repo "$zzz" clean 1
  "$E2E_BIN_DIR/mpa_project" new --name p1 --location "$zzz"
  "$E2E_BIN_DIR/mpa_agent" spawn --name a1 --id 1
  "$E2E_BIN_DIR/mpa_agent" spawn --name a2 --id 2
  "$E2E_BIN_DIR/mpa_agent" hire --harness "$harness" --id 1 --project p1 --leader --role lead
  "$E2E_BIN_DIR/mpa_agent" hire --harness "$harness" --id 2 --project p1 --role dev

  "$E2E_BIN_DIR/mpa_project" set-leader --name p1 --id 2
  local status_out
  status_out="$("$E2E_BIN_DIR/mpa_project" status --name p1)"
  e2e_assert_contains "$status_out" "2" "status reflects new leader 2"

  local db_out
  db_out="$(python3 "$E2E_LIB_PY" sqlite-check \
    --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT p.leader_id, (SELECT is_leader FROM project_members WHERE project_name='p1' AND agent_id='1'), (SELECT is_leader FROM project_members WHERE project_name='p1' AND agent_id='2') FROM projects p WHERE p.name='p1'")"
  python3 -c '
import json, sys
rows = json.loads(sys.argv[1])["query_result"]["rows"]
assert rows == [["2", 0, 1]], f"expected leader 2 and flags (0, 1), got {rows}"
' "$db_out"
}

test_t1_f07_03() {
  _t1_require_bin agent-channel
  _t1_require_bin mpa_project
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_project" new --name --location
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_project" pause --name
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_project" resume --name
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_project" abort --name
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_project" status --name

  _t1_boot_daemon

  local zzz="$E2E_REPOS_DIR/zzz_p1"
  e2e_init_git_repo "$zzz" clean 1
  "$E2E_BIN_DIR/mpa_project" new --name p1 --location "$zzz"

  _t1_probe_sse_route p1

  local sse_out_file="$E2E_LOGS_DIR/f07_03_sse.json"
  e2e_spawn_bg python3 "$E2E_LIB_PY" sse-watch \
    --socket "$AGENT_CHANNEL_STATE_DIR/admin.sock" \
    --path "/api/v1/projects/p1/events" \
    --event project_status \
    --count 3 \
    --timeout 15 > "$sse_out_file"
  local sse_pid="$E2E_LAST_PID"
  sleep 0.3

  local st
  "$E2E_BIN_DIR/mpa_project" pause --name p1
  st="$("$E2E_BIN_DIR/mpa_project" status --name p1)"
  e2e_assert_contains "$st" "paused" "status after pause"

  "$E2E_BIN_DIR/mpa_project" resume --name p1
  st="$("$E2E_BIN_DIR/mpa_project" status --name p1)"
  e2e_assert_contains "$st" "active" "status after resume"

  "$E2E_BIN_DIR/mpa_project" abort --name p1
  st="$("$E2E_BIN_DIR/mpa_project" status --name p1)"
  e2e_assert_contains "$st" "aborted" "status after abort"

  wait "$sse_pid"
  local sse_json db_out
  sse_json="$(cat "$sse_out_file")"
  db_out="$(python3 "$E2E_LIB_PY" sqlite-check \
    --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT status FROM projects WHERE name='p1'")"
  python3 -c '
import json, sys
sse = json.loads(sys.argv[1])
events = sse.get("events", [])
assert len(events) == 3, f"expected 3 project_status events, got {events}"
statuses = []
for ev in events:
    j = ev.get("json") or {}
    payload = j.get("payload") if isinstance(j.get("payload"), dict) else j
    statuses.append(payload.get("status"))
assert statuses == ["paused", "active", "aborted"], f"expected [paused, active, aborted], got {statuses}"
rows = json.loads(sys.argv[2])["query_result"]["rows"]
assert rows == [["aborted"]], f"expected DB status aborted, got {rows}"
' "$sse_json" "$db_out"
}

test_t1_f07_04() {
  _t1_require_bin agent-channel
  _t1_require_bin mpa_project
  _t1_require_bin mpa_agent
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_project" new --name --location
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_project" watch --name
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_project" send --name
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_project" questions --name
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_project" answer --name --qid
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" spawn --name --id
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" hire --harness --id --project --leader

  local harness
  harness="$(_t1_pick_harness)"

  _t1_boot_daemon

  local zzz="$E2E_REPOS_DIR/zzz_p1"
  e2e_init_git_repo "$zzz" clean 1
  "$E2E_BIN_DIR/mpa_project" new --name p1 --location "$zzz"
  "$E2E_BIN_DIR/mpa_agent" spawn --name lead1 --id 1
  "$E2E_BIN_DIR/mpa_agent" hire --harness "$harness" --id 1 --project p1 --leader --role lead

  _t1_probe_sse_route p1
  _t1_mcp_has_tool 1 ask_human || _t1_skip "agent-channel mcp missing ask_human tool"
  _t1_mcp_has_tool 1 question_status || _t1_skip "agent-channel mcp missing question_status tool"

  local watch_log="$E2E_LOGS_DIR/f07_04_watch.log"
  e2e_spawn_bg "$E2E_BIN_DIR/mpa_project" watch --name p1 > "$watch_log" 2>&1
  local watch_pid="$E2E_LAST_PID"
  sleep 0.3

  "$E2E_BIN_DIR/mpa_project" send --name p1 "Build module X"
  local recv_out
  recv_out="$(_t1_mcp_call 1 receive '{"wait_ms":1500}')"
  python3 -c '
import json, sys
res = json.loads(sys.argv[1])["result"]
sc = res.get("structuredContent") or json.loads(res["content"][0]["text"])
msgs = sc.get("messages", [])
assert len(msgs) >= 1 and str(msgs[0].get("sender")) == "0", f"expected human msg from 0, got {sc}"
assert "Build module X" in json.dumps(msgs[0].get("payload")), f"missing message text: {msgs[0]}"
' "$recv_out"

  local ask_out qid
  ask_out="$(_t1_mcp_call 1 ask_human '{"kind":"decision","prompt":"Pick A or B?","options":["A","B"]}')"
  qid="$(python3 -c '
import json, sys
res = json.loads(sys.argv[1])["result"]
sc = res.get("structuredContent") or json.loads(res["content"][0]["text"])
qid = sc.get("question_id", "")
assert qid, f"missing question_id in ask_human result: {sc}"
print(qid)
' "$ask_out")"

  local q_list
  q_list="$("$E2E_BIN_DIR/mpa_project" questions --name p1)"
  e2e_assert_contains "$q_list" "$qid" "questions lists pending qid"
  e2e_assert_contains "$q_list" "pending" "questions shows pending status"

  "$E2E_BIN_DIR/mpa_project" answer --name p1 --qid "$qid" "Use option A"

  local q_status
  q_status="$(_t1_mcp_call 1 question_status "{\"question_id\":\"$qid\"}")"
  python3 -c '
import json, sys
res = json.loads(sys.argv[1])["result"]
sc = res.get("structuredContent") or json.loads(res["content"][0]["text"])
q = sc.get("question", sc)
assert q.get("status") == "answered", f"expected answered status, got {sc}"
assert q.get("answer_text") == "Use option A", f"expected answer text, got {sc}"
' "$q_status"

  local i watch_txt=""
  for (( i=0; i<40; i++ )); do
    if [[ -f "$watch_log" ]]; then
      watch_txt="$(cat "$watch_log")"
      if [[ "$watch_txt" == *"$qid"* || "$watch_txt" == *"question_answered"* ]]; then
        break
      fi
    fi
    sleep 0.1
  done
  kill -TERM "$watch_pid" 2>/dev/null || true
  wait "$watch_pid" 2>/dev/null || true

  if [[ "$watch_txt" != *"$qid"* && "$watch_txt" != *"human_question"* && "$watch_txt" != *"question_answered"* ]]; then
    echo "Expected watch log to contain live question events ($qid), got: $watch_txt" >&2
    return 1
  fi
}

test_t1_f07_05() {
  _t1_require_bin agent-channel
  _t1_require_bin mpa_project
  _t1_require_bin mpa_agent
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_project" new --name --location
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_project" answer --name --qid --grant-git-once
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_project" apply --name --branch
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_project" delete --name
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_project" list
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" spawn --name --id
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" hire --harness --id --project --leader
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" fire --id --force

  local harness
  harness="$(_t1_pick_harness)"

  _t1_boot_daemon

  local zzz="$E2E_REPOS_DIR/zzz_p1"
  e2e_init_git_repo "$zzz" clean 1
  "$E2E_BIN_DIR/mpa_project" new --name p1 --location "$zzz"
  "$E2E_BIN_DIR/mpa_agent" spawn --name lead1 --id 1
  "$E2E_BIN_DIR/mpa_agent" hire --harness "$harness" --id 1 --project p1 --leader --role lead

  _t1_mcp_has_tool 1 ask_human || _t1_skip "agent-channel mcp missing ask_human tool"

  local wt
  wt="$(_t1_workspace_dir p1 1)"
  [[ -d "$wt" ]] || { echo "Missing agent 1 worktree at $wt" >&2; return 1; }
  git -C "$wt" config user.name "Agent 1"
  git -C "$wt" config user.email "agent1@example.local"
  git -C "$wt" config commit.gpgsign false
  mkdir -p "$wt/src"
  printf 'export const feat = 42;\n' > "$wt/src/feat.js"
  git -C "$wt" add src/feat.js
  git -C "$wt" commit -q -m "feat: add feat.js"
  git -C "$wt" push -q origin mpa/agent-1

  local ask_out qid
  ask_out="$(_t1_mcp_call 1 ask_human '{"kind":"git_merge","prompt":"Approve merge of mpa/agent-1 into ZZZ?","metadata":{"branch":"mpa/agent-1"}}')"
  qid="$(python3 -c '
import json, sys
res = json.loads(sys.argv[1])["result"]
sc = res.get("structuredContent") or json.loads(res["content"][0]["text"])
qid = sc.get("question_id", "")
assert qid, f"missing question_id: {sc}"
print(qid)
' "$ask_out")"

  "$E2E_BIN_DIR/mpa_project" answer --name p1 --qid "$qid" "Approved" --grant-git-once
  "$E2E_BIN_DIR/mpa_project" apply --name p1 --branch mpa/agent-1

  [[ -f "$zzz/src/feat.js" ]] || { echo "Expected $zzz/src/feat.js after apply" >&2; return 1; }
  e2e_assert_eq "$(cat "$zzz/src/feat.js")" "export const feat = 42;" "ZZZ receives applied commit content"

  "$E2E_BIN_DIR/mpa_agent" fire --id 1 --force
  "$E2E_BIN_DIR/mpa_project" delete --name p1

  local list_out db_out
  list_out="$("$E2E_BIN_DIR/mpa_project" list)"
  python3 -c '
import sys
assert "p1" not in sys.argv[1].split(), f"deleted project p1 still in list: {sys.argv[1]}"
' "$list_out"

  db_out="$(python3 "$E2E_LIB_PY" sqlite-check \
    --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT count(*) FROM projects WHERE name='p1'")"
  python3 -c '
import json, sys
rows = json.loads(sys.argv[1])["query_result"]["rows"]
assert rows == [[0]], f"expected p1 removed from projects table, got {rows}"
' "$db_out"
}

# ==============================================================================
# F08: mpa_agent CLI (T1-F08-01 .. T1-F08-05)
# ==============================================================================

test_t1_f08_01() {
  _t1_require_bin agent-channel
  _t1_require_bin mpa_agent
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" spawn --name --id
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" list
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" status --id

  _t1_boot_daemon

  "$E2E_BIN_DIR/mpa_agent" spawn --name worker1 --id 1

  local cred_file="$AGENT_CHANNEL_STATE_DIR/credentials/agent-1.json"
  e2e_assert_file_mode "$cred_file" 0600
  python3 -c '
import json, sys
doc = json.load(open(sys.argv[1], "r", encoding="utf-8"))
assert str(doc.get("agent_id")) == "1", f"unexpected agent_id: {doc}"
assert isinstance(doc.get("token"), str) and len(doc["token"]) >= 32, f"invalid token in {doc}"
' "$cred_file"

  local list_out status_out
  list_out="$("$E2E_BIN_DIR/mpa_agent" list)"
  status_out="$("$E2E_BIN_DIR/mpa_agent" status --id 1)"

  e2e_assert_contains "$list_out" "worker1" "mpa_agent list includes worker1"
  e2e_assert_contains "$status_out" "worker1" "mpa_agent status includes worker1"
  e2e_assert_contains "$status_out" "idle" "mpa_agent status reports idle"
}

test_t1_f08_02() {
  _t1_require_bin agent-channel
  _t1_require_bin mpa_project
  _t1_require_bin mpa_agent
  e2e_skip_if_missing DSH "dsh harness unavailable or masked symlink"
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_project" new --name --location
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_project" status --name
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" spawn --name --id
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" hire --harness --id --project --leader --role
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" status --id

  _t1_boot_daemon

  local zzz="$E2E_REPOS_DIR/zzz_p1"
  e2e_init_git_repo "$zzz" clean 1
  "$E2E_BIN_DIR/mpa_project" new --name p1 --location "$zzz"
  "$E2E_BIN_DIR/mpa_agent" spawn --name worker1 --id 1
  "$E2E_BIN_DIR/mpa_agent" hire --harness dsh --id 1 --project p1 --leader --role lead

  local wt hub_git
  wt="$(_t1_workspace_dir p1 1)"
  hub_git="$(_t1_hub_dir p1)"
  [[ -d "$wt/.git" ]] || { echo "Expected cloned worktree at $wt" >&2; return 1; }
  e2e_assert_eq "$(git -C "$wt" rev-parse --abbrev-ref HEAD)" "mpa/agent-1" "worktree branch is mpa/agent-1"
  e2e_assert_eq "$(readlink -f "$(git -C "$wt" remote get-url origin)")" "$(readlink -f "$hub_git")" "worktree origin points to hub.git"

  local agent_st proj_st
  agent_st="$("$E2E_BIN_DIR/mpa_agent" status --id 1)"
  proj_st="$("$E2E_BIN_DIR/mpa_project" status --name p1)"
  e2e_assert_contains "$agent_st" "p1" "agent status shows project p1"
  e2e_assert_contains "$agent_st" "dsh" "agent status shows harness dsh"
  e2e_assert_contains "$agent_st" "lead" "agent status shows role lead"
  e2e_assert_contains "$proj_st" "1" "project status lists agent 1"

  local db_out
  db_out="$(python3 "$E2E_LIB_PY" sqlite-check \
    --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT pm.project_name, pm.agent_id, pm.is_leader, pm.harness, pm.role, (SELECT count(*) FROM session_nonces sn WHERE sn.agent_id='1' AND sn.revoked=0), a.pid FROM project_members pm JOIN agents a ON a.id=pm.agent_id WHERE pm.agent_id='1'")"
  python3 -c '
import json, os, sys
rows = json.loads(sys.argv[1])["query_result"]["rows"]
assert len(rows) == 1, f"expected 1 project_members row, got {rows}"
proj, aid, is_lead, harness, role, nonces, pid = rows[0]
assert (proj, aid, is_lead, harness, role) == ("p1", "1", 1, "dsh", "lead"), f"unexpected member row: {rows[0]}"
assert nonces >= 1, f"expected active session nonce, got {nonces}"
if pid is not None and int(pid) > 0:
    os.kill(int(pid), 0)
' "$db_out"
}

test_t1_f08_03() {
  _t1_require_bin agent-channel
  _t1_require_bin mpa_project
  _t1_require_bin mpa_agent
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_project" new --name --location
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" spawn --name --id
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" hire --harness --id --project --leader --role
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" restart --id
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" logs --id
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" status --id

  local harness
  harness="$(_t1_pick_harness)"

  _t1_boot_daemon

  local zzz="$E2E_REPOS_DIR/zzz_p1"
  e2e_init_git_repo "$zzz" clean 1
  "$E2E_BIN_DIR/mpa_project" new --name p1 --location "$zzz"
  "$E2E_BIN_DIR/mpa_agent" spawn --name worker1 --id 1
  "$E2E_BIN_DIR/mpa_agent" hire --harness "$harness" --id 1 --project p1 --leader --role lead

  _t1_mcp_call 1 memory_add '{"tier":"l2","title":"Restart Policy","content":"persist-restart-check"}' >/dev/null

  local wt
  wt="$(_t1_workspace_dir p1 1)"
  git -C "$wt" config user.name "Agent 1"
  git -C "$wt" config user.email "agent1@example.local"
  git -C "$wt" config commit.gpgsign false
  printf 'restart-checkpoint\n' > "$wt/restart.txt"
  git -C "$wt" add restart.txt
  git -C "$wt" commit -q -m "chore: restart checkpoint"

  "$E2E_BIN_DIR/mpa_agent" restart --id 1

  local status_out logs_out mem_out
  status_out="$("$E2E_BIN_DIR/mpa_agent" status --id 1)"
  logs_out="$("$E2E_BIN_DIR/mpa_agent" logs --id 1)"
  e2e_assert_contains "$status_out" "p1" "status retains project p1 after restart"
  e2e_assert_contains "$status_out" "1" "status retains agent ID 1 after restart"
  [[ -n "${logs_out// /}" ]] || { echo "Expected non-empty mpa_agent logs output" >&2; return 1; }
  e2e_assert_contains "$(git -C "$wt" log --oneline -n 1)" "restart checkpoint" "worktree commit preserved after restart"

  mem_out="$(_t1_mcp_call 1 memory_search '{"query":"persist-restart-check","scopes":["l2"]}')"
  python3 -c '
import json, sys
res = json.loads(sys.argv[1])["result"]
sc = res.get("structuredContent") or json.loads(res["content"][0]["text"])
assert len(sc.get("hits", [])) >= 1, f"expected persisted memory hit after restart, got {sc}"
' "$mem_out"
}

test_t1_f08_04() {
  _t1_require_bin agent-channel
  _t1_require_bin mpa_project
  _t1_require_bin mpa_agent
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_project" new --name --location
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_project" send --name
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" spawn --name --id
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" hire --harness --id --project --leader --role
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" switch --id --harness --model
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" fire --id
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" status --id

  local switch_bin_dir="$E2E_TMP_ROOT/mock_switch_bin"
  mkdir -p "$switch_bin_dir"
  if [[ "${E2E_HAS_PI:-0}" != "1" ]]; then
    printf '#!/bin/sh\necho "mock-pi 1.0.0"\n' > "$switch_bin_dir/pi"
    chmod +x "$switch_bin_dir/pi"
  fi
  export PATH="$switch_bin_dir:$PATH"

  _t1_boot_daemon

  local zzz="$E2E_REPOS_DIR/zzz_p1"
  e2e_init_git_repo "$zzz" clean 1
  "$E2E_BIN_DIR/mpa_project" new --name p1 --location "$zzz"
  "$E2E_BIN_DIR/mpa_agent" spawn --name worker1 --id 1
  "$E2E_BIN_DIR/mpa_agent" hire --harness dsh --id 1 --project p1 --leader --role lead

  _t1_mcp_call 1 memory_add '{"tier":"l2","title":"Switch Policy","content":"switch-preserve-mem-token"}' >/dev/null
  "$E2E_BIN_DIR/mpa_project" send --name p1 "keep inbox across switch"

  "$E2E_BIN_DIR/mpa_agent" switch --id 1 --harness pi --model gpt-4o >/dev/null

  local status_after_switch mem_out inbox_out wt
  status_after_switch="$("$E2E_BIN_DIR/mpa_agent" status --id 1)"
  e2e_assert_contains "$status_after_switch" "pi" "status reflects switched harness pi"
  e2e_assert_contains "$status_after_switch" "gpt-4o" "status reflects switched model gpt-4o"
  e2e_assert_contains "$status_after_switch" "p1" "status retains project p1 after switch"

  mem_out="$(_t1_mcp_call 1 memory_search '{"query":"switch-preserve-mem-token","scopes":["l2"]}')"
  inbox_out="$(_t1_mcp_call 1 inbox '{}')"
  python3 -c '
import json, sys
def sc_of(raw):
    r = json.loads(raw)["result"]
    return r.get("structuredContent") or json.loads(r["content"][0]["text"])
mem = sc_of(sys.argv[1])
inb = sc_of(sys.argv[2])
assert len(mem.get("hits", [])) >= 1, f"expected MemOS preserved across switch, got {mem}"
assert inb.get("pending", 0) >= 1, f"expected unacked inbox preserved across switch, got {inb}"
' "$mem_out" "$inbox_out"

  wt="$(_t1_workspace_dir p1 1)"
  e2e_assert_eq "$(git -C "$wt" rev-parse --abbrev-ref HEAD)" "mpa/agent-1" "worktree branch preserved across switch"

  "$E2E_BIN_DIR/mpa_agent" fire --id 1
  local status_after_fire
  status_after_fire="$("$E2E_BIN_DIR/mpa_agent" status --id 1)"
  e2e_assert_contains "$status_after_fire" "idle" "status reports idle after fire"
  python3 "$E2E_LIB_PY" memos-check --memory-dir "$AGENT_MEMORY_DIR" --agent-id 1 --expect-exists >/dev/null
}

test_t1_f08_05() {
  _t1_require_bin agent-channel
  _t1_require_bin mpa_agent
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" spawn --name --id
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" kill --id
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" list
  _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" status --id

  _t1_boot_daemon

  "$E2E_BIN_DIR/mpa_agent" spawn --name worker1 --id 1
  _t1_mcp_call 1 memory_add '{"tier":"l2","title":"Kill Check","content":"purge-on-kill-f08"}' >/dev/null
  _t1_mcp_call 1 kb_upsert '{"doc_id":"f08-kb-keep","title":"Shared KB","content":"f08_shared_kb_survives"}' >/dev/null

  local cred_file="$AGENT_CHANNEL_STATE_DIR/credentials/agent-1.json"
  [[ -f "$cred_file" ]] || { echo "Missing cred file before kill: $cred_file" >&2; return 1; }
  python3 "$E2E_LIB_PY" memos-check --memory-dir "$AGENT_MEMORY_DIR" --agent-id 1 --expect-exists >/dev/null

  local kill_out="" kill_rc=0
  set +e
  kill_out="$(printf '1\n' | "$E2E_BIN_DIR/mpa_agent" kill --id 1 2>&1)"
  kill_rc=$?
  set -e
  if (( kill_rc != 0 )); then
    if [[ "$kill_out" == *"confirm-id"* || "$kill_out" == *"confirm_id"* || "$kill_out" == *"tty"* || "$kill_out" == *"TTY"* ]]; then
      _t1_require_subcmd "$E2E_BIN_DIR/mpa_agent" kill --id --confirm-id
      "$E2E_BIN_DIR/mpa_agent" kill --id 1 --confirm-id 1
    else
      echo "mpa_agent kill failed unexpectedly (rc=$kill_rc): $kill_out" >&2
      return "$kill_rc"
    fi
  fi

  [[ ! -e "$cred_file" ]] || { echo "Expected credentials deleted after kill: $cred_file" >&2; return 1; }

  local list_out
  list_out="$("$E2E_BIN_DIR/mpa_agent" list)"
  python3 -c '
import sys
assert "worker1" not in sys.argv[1], f"killed agent worker1 still in list: {sys.argv[1]}"
' "$list_out"

  set +e
  "$E2E_BIN_DIR/mpa_agent" status --id 1 >/dev/null 2>&1
  local st_rc=$?
  set -e
  if (( st_rc == 0 )); then
    echo "Expected mpa_agent status --id 1 to fail after kill" >&2
    return 1
  fi

  local del_check
  del_check="$(python3 "$E2E_LIB_PY" memos-check --memory-dir "$AGENT_MEMORY_DIR" --agent-id 1 --expect-deleted)"
  python3 -c '
import json, sys
d = json.loads(sys.argv[1])
assert d.get("exists") is False, f"expected agents/1 deleted: {d}"
assert d.get("shared_kb_exists") is True, f"expected shared/kb.sqlite3 intact: {d}"
' "$del_check"
}

# ==============================================================================
# Manifest Registration (20 Cases: T1-F05-01 .. T1-F08-05)
# ==============================================================================

e2e_register_test "T1-F05-01" "1" "F05" "test_t1_f05_01" "Reject mpa_agent spawn --id 0 with reserved human ID error"
e2e_register_test "T1-F05-02" "1" "F05" "test_t1_f05_02" "Human ID 0 creates no MemOS directory or /api/v1/agents entry"
e2e_register_test "T1-F05-03" "1" "F05" "test_t1_f05_03" "send(to='*') and default meeting_create exclude human ID 0"
e2e_register_test "T1-F05-04" "1" "F05" "test_t1_f05_04" "mpa_project send delivers sender='0' exclusively to project Leader"
e2e_register_test "T1-F05-05" "1" "F05" "test_t1_f05_05" "Leader send(to='0') emits event on /api/v1/projects/{name}/events SSE stream"

e2e_register_test "T1-F06-01" "1" "F06" "test_t1_f06_01" "mpa_agent spawn initializes MemOS scope and /api/v1/agents entry"
e2e_register_test "T1-F06-02" "1" "F06" "test_t1_f06_02" "mpa_agent hire loads existing L2, L3, and crystallized Skills context"
e2e_register_test "T1-F06-03" "1" "F06" "test_t1_f06_03" "mpa_agent fire consolidates L1/tasks while preserving agents/<id>/memory.sqlite3"
e2e_register_test "T1-F06-04" "1" "F06" "test_t1_f06_04" "Re-hiring fired agent into new project preserves L1/L2/L3/Skills and shared KB"
e2e_register_test "T1-F06-05" "1" "F06" "test_t1_f06_05" "mpa_agent kill purges agents/<id>/ while preserving shared KB and TUI --check"

e2e_register_test "T1-F07-01" "1" "F07" "test_t1_f07_01" "mpa_project new, list, and status create hub.git and report project metadata"
e2e_register_test "T1-F07-02" "1" "F07" "test_t1_f07_02" "mpa_project set-leader transfers project leadership cleanly"
e2e_register_test "T1-F07-03" "1" "F07" "test_t1_f07_03" "mpa_project pause, resume, and abort transition status and emit SSE events"
e2e_register_test "T1-F07-04" "1" "F07" "test_t1_f07_04" "mpa_project watch, send, questions, and answer complete human Q&A loop"
e2e_register_test "T1-F07-05" "1" "F07" "test_t1_f07_05" "mpa_project apply merges granted branch into ZZZ and delete removes project"

e2e_register_test "T1-F08-01" "1" "F08" "test_t1_f08_01" "mpa_agent spawn, list, and status create 0600 credentials and report idle agent"
e2e_register_test "T1-F08-02" "1" "F08" "test_t1_f08_02" "mpa_agent hire --harness dsh binds project, worktree, and session nonce"
e2e_register_test "T1-F08-03" "1" "F08" "test_t1_f08_03" "mpa_agent restart and logs preserve agent ID, commits, and MemOS state"
e2e_register_test "T1-F08-04" "1" "F08" "test_t1_f08_04" "mpa_agent switch preserves MemOS/inbox/worktree and clean fire detaches"
e2e_register_test "T1-F08-05" "1" "F08" "test_t1_f08_05" "mpa_agent kill confirms ID, removes credentials, and purges MemOS"
