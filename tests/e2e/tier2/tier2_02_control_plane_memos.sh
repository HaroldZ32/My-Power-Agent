#!/usr/bin/env bash
# Tier 2 Boundary, Corner & Negative Cases:
#   F03 (Dynamic Control Plane & Auto-Daemon)
#   F04 (Extended Store & Ops)
#   F05 (Reserved Human ID "0" Invariants)
#   F06 (MemOS Lifecycle Hooks)

declare -F e2e_register_test >/dev/null || source "${BASH_SOURCE[0]%/*}/../lib/common.sh"

# Resolve binary from E2E_BIN_DIR (set by run.sh) or target/{release,debug} for standalone execution.
_t2_02_bin() {
  local name="$1"
  if [[ -n "${E2E_BIN_DIR:-}" && -x "${E2E_BIN_DIR}/${name}" ]]; then
    printf '%s\n' "${E2E_BIN_DIR}/${name}"
    return 0
  fi
  if [[ -x "${E2E_REPO_ROOT}/target/release/${name}" ]]; then
    printf '%s\n' "${E2E_REPO_ROOT}/target/release/${name}"
    return 0
  fi
  if [[ -x "${E2E_REPO_ROOT}/target/debug/${name}" ]]; then
    printf '%s\n' "${E2E_REPO_ROOT}/target/debug/${name}"
    return 0
  fi
  return 1
}

# Check E2E_HAS_<VAR> when run under run.sh; probe _t2_02_bin lazily when executed standalone.
# Must be called directly in the test function body (never inside $(...) or a nested subshell).
_t2_02_require_bin() {
  local name="$1"
  local var_name="$2"
  local reason="${3:-missing required binary: $name}"
  local has_var="E2E_HAS_${var_name}"
  if [[ -n "${!has_var:-}" ]]; then
    e2e_skip_if_missing "$var_name" "$reason"
    return 0
  fi
  if _t2_02_bin "$name" >/dev/null; then
    export "${has_var}=1"
    return 0
  fi
  export "${has_var}=0"
  e2e_skip_if_missing "$var_name" "$reason"
}

# Write skip reason and exit 77 for unimplemented M2+ MCP/REST capabilities.
_t2_02_skip_capability() {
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

# Run a command with timeout so negative daemon startup checks never hang.
_t2_02_run_with_timeout() {
  local secs="$1"
  shift
  if command -v timeout >/dev/null 2>&1; then
    timeout "$secs" "$@"
  else
    "$@"
  fi
}

# Track any daemon process bound to $AGENT_CHANNEL_STATE_DIR (for auto-daemon tests).
_t2_02_track_state_daemons() {
  local state_dir="${1:-$AGENT_CHANNEL_STATE_DIR}"
  local hits_json pid
  hits_json="$(python3 "$E2E_LIB_PY" orphan-check --pattern "$state_dir" 2>/dev/null || true)"
  while IFS= read -r pid; do
    [[ -n "$pid" ]] && e2e_track_pgid "$pid" || true
  done < <(
    {
      if [[ -n "$hits_json" ]]; then
        jq -r '.matches[].pid // empty' <<<"$hits_json" 2>/dev/null || true
      fi
      if [[ -d /proc ]]; then
        python3 - "$state_dir" <<'PY' 2>/dev/null || true
import os, sys

target = sys.argv[1]
target_real = os.path.realpath(target)
self_pid = os.getpid()
ppid = os.getppid()

for entry in os.listdir("/proc"):
    if not entry.isdigit():
        continue
    pid = int(entry)
    if pid in (self_pid, ppid):
        continue
    try:
        with open(f"/proc/{pid}/cmdline", "rb") as fh:
            args = [a.decode("utf-8", "replace") for a in fh.read().split(b"\x00") if a]
        if not args:
            continue
        if not any(os.path.basename(a) == "agent-channel" for a in args[:2]):
            continue
        with open(f"/proc/{pid}/environ", "rb") as fh:
            raw_env = fh.read()
        env_state = None
        for item in raw_env.split(b"\x00"):
            if item.startswith(b"AGENT_CHANNEL_STATE_DIR="):
                env_state = item.split(b"=", 1)[1].decode("utf-8", "replace")
                break
        if env_state and (env_state == target or os.path.realpath(env_state) == target_real):
            print(pid)
    except OSError:
        continue
PY
      fi
    } | sort -u
  )
}

# Pick an available harness or default to dsh (for skeleton mode).
_t2_02_pick_harness() {
  if [[ "${E2E_HAS_DSH:-0}" == "1" ]] || e2e_probe_cmd dsh >/dev/null 2>&1; then echo "dsh"; return 0; fi
  if [[ "${E2E_HAS_PI:-0}" == "1" ]] || e2e_probe_cmd pi >/dev/null 2>&1; then echo "pi"; return 0; fi
  if [[ "${E2E_HAS_AGY:-0}" == "1" ]] || e2e_probe_cmd agy >/dev/null 2>&1; then echo "agy"; return 0; fi
  if [[ "${E2E_HAS_CODEX:-0}" == "1" ]] || e2e_probe_cmd codex >/dev/null 2>&1; then echo "codex"; return 0; fi
  echo "dsh"
}

# Probe whether MCP server exposes all required tools (space-separated list).
_t2_02_probe_mcp_tools() {
  local bin="$1" cred_file="$2"
  shift 2
  local tools_json tool_name
  tools_json="$(python3 "$E2E_LIB_PY" mcp-list --bin "$bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred_file")"
  for tool_name in "$@"; do
    if ! jq -e --arg t "$tool_name" '.tools | map(.name) | index($t) != null' <<<"$tools_json" >/dev/null; then
      _t2_02_skip_capability "MCP tool '$tool_name' not yet exposed by agent-channel mcp"
    fi
  done
}

# Start daemon with empty managed state + rendered 0600 memory config, wait on admin.sock.
_t2_02_start_managed_daemon() {
  local ac_bin
  ac_bin="$(_t2_02_bin agent-channel)"
  export PATH="$(dirname "$ac_bin"):$PATH"
  export MPA_HOST_MODE=off
  e2e_render_memory_config
  e2e_start_daemon --bin "$ac_bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --memory-dir "$AGENT_MEMORY_DIR"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock"
}

# Seed one MemOS L1 item via admin.sock so agents/<id>/memory.sqlite3 is materialized on disk.
_t2_02_seed_agent_memory() {
  local agent_id="$1"
  local content="${2:-E2E seeded memory for agent $agent_id}"
  local body
  body="$(jq -cn --arg c "$content" '{tier:"l1", title:"e2e-seed", content:$c, tags:["e2e"]}')"
  python3 "$E2E_LIB_PY" uds-http \
    --socket "$AGENT_CHANNEL_STATE_DIR/admin.sock" \
    --method POST \
    --body "$body" \
    --expect-status 201 \
    "/api/v1/agents/${agent_id}/memories" >/dev/null
}

# ==============================================================================
# Group 1: F03 — Dynamic Control Plane & Auto-Daemon (T2-F03-01 .. T2-F03-05)
# ==============================================================================

t2_f03_01() {
  _t2_02_require_bin "agent-channel" "AGENT_CHANNEL" "agent-channel binary required"
  local ac_bin bad_dir out rc=0
  ac_bin="$(_t2_02_bin agent-channel)"

  bad_dir="$E2E_TMP_ROOT/bad_state_0755"
  mkdir -p "$bad_dir"
  chmod 0755 "$bad_dir"

  set +e
  out="$(_t2_02_run_with_timeout 5 "$ac_bin" --state-dir "$bad_dir" serve --memory-dir "$AGENT_MEMORY_DIR" 2>&1)"
  rc=$?
  set -e

  if (( rc == 0 )); then
    echo "Expected non-zero exit for 0755 state directory, got rc=0: $out" >&2
    return 1
  fi
  if (( rc == 124 )); then
    echo "Daemon timed out instead of rejecting 0755 state directory: $out" >&2
    return 1
  fi
  e2e_assert_contains "$out" "chmod 700" "0755 state dir error message"
  [[ ! -S "$bad_dir/channel.sock" ]] || { echo "channel.sock should not exist in rejected dir" >&2; return 1; }
  [[ ! -S "$bad_dir/admin.sock" ]] || { echo "admin.sock should not exist in rejected dir" >&2; return 1; }
}

t2_f03_02() {
  _t2_02_require_bin "agent-channel" "AGENT_CHANNEL" "agent-channel binary required"
  local ac_bin out2 rc=0
  ac_bin="$(_t2_02_bin agent-channel)"

  _t2_02_start_managed_daemon

  set +e
  out2="$(_t2_02_run_with_timeout 5 "$ac_bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" serve --memory-dir "$AGENT_MEMORY_DIR" 2>&1)"
  rc=$?
  set -e

  if (( rc == 0 )); then
    echo "Expected second serve on same state-dir to fail, got rc=0: $out2" >&2
    return 1
  fi
  if (( rc == 124 )); then
    echo "Second serve timed out instead of failing immediately on channel.lock: $out2" >&2
    return 1
  fi

  kill -0 "$E2E_DAEMON_PID" || { echo "First daemon exited unexpectedly" >&2; return 1; }
  [[ -S "$AGENT_CHANNEL_STATE_DIR/channel.sock" ]] || { echo "channel.sock missing after lock rejection" >&2; return 1; }
  python3 "$E2E_LIB_PY" uds-http \
    --socket "$AGENT_CHANNEL_STATE_DIR/admin.sock" \
    --expect-status 200 \
    /api/v1/health >/dev/null
  python3 "$E2E_LIB_PY" sqlite-check \
    --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --expect-wal \
    --expect-tables "agents,projects,project_members" >/dev/null
}

t2_f03_03() {
  _t2_02_require_bin "agent-channel" "AGENT_CHANNEL" "agent-channel binary required"
  local ac_bin out rc=0
  ac_bin="$(_t2_02_bin agent-channel)"
  e2e_render_memory_config

  set +e
  out="$(_t2_02_run_with_timeout 5 "$ac_bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" serve --roster "$E2E_FIXTURES_DIR/roster.invalid.json" --memory-dir "$AGENT_MEMORY_DIR" 2>&1)"
  rc=$?
  set -e

  if (( rc == 0 )); then
    echo "Expected invalid roster to be rejected, got rc=0: $out" >&2
    return 1
  fi
  if (( rc == 124 )); then
    echo "Daemon timed out instead of rejecting roster.invalid.json: $out" >&2
    return 1
  fi
  e2e_assert_contains "$out" "roster" "invalid roster diagnostic"
  [[ ! -S "$AGENT_CHANNEL_STATE_DIR/channel.sock" ]] || { echo "channel.sock should not exist after invalid roster" >&2; return 1; }
}

t2_f03_04() {
  _t2_02_require_bin "agent-channel" "AGENT_CHANNEL" "agent-channel binary required"
  local ac_bin out0 out1 rc0=0 rc1=0
  ac_bin="$(_t2_02_bin agent-channel)"
  e2e_render_memory_config

  set +e
  out0="$(_t2_02_run_with_timeout 5 "$ac_bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" serve --capacity 0 --memory-dir "$AGENT_MEMORY_DIR" 2>&1)"
  rc0=$?
  set -e
  if (( rc0 == 0 || rc0 == 124 )); then
    echo "Expected --capacity 0 rejection (got rc=$rc0): $out0" >&2
    return 1
  fi
  e2e_assert_contains "$out0" "1 and 100000" "--capacity 0 bounds error"

  set +e
  out1="$(_t2_02_run_with_timeout 5 "$ac_bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" serve --capacity 100001 --memory-dir "$AGENT_MEMORY_DIR" 2>&1)"
  rc1=$?
  set -e
  if (( rc1 == 0 || rc1 == 124 )); then
    echo "Expected --capacity 100001 rejection (got rc=$rc1): $out1" >&2
    return 1
  fi
  e2e_assert_contains "$out1" "1 and 100000" "--capacity 100001 bounds error"
  [[ ! -S "$AGENT_CHANNEL_STATE_DIR/channel.sock" ]] || { echo "channel.sock should not exist after invalid capacity" >&2; return 1; }
}

t2_f03_05() {
  _t2_02_require_bin "agent-channel" "AGENT_CHANNEL" "agent-channel binary required"
  _t2_02_require_bin "mpa_project" "MPA_PROJECT" "mpa_project CLI binary not yet built"
  local mp_bin out rc=0
  mp_bin="$(_t2_02_bin mpa_project)"

  _t2_02_start_managed_daemon
  [[ -S "$AGENT_CHANNEL_STATE_DIR/channel.sock" && -S "$AGENT_CHANNEL_STATE_DIR/admin.sock" ]]

  kill -9 "$E2E_DAEMON_PID"
  wait "$E2E_DAEMON_PID" 2>/dev/null || true
  [[ -S "$AGENT_CHANNEL_STATE_DIR/channel.sock" ]] || { echo "Expected stale channel.sock after SIGKILL" >&2; return 1; }

  set +e
  out="$("$mp_bin" list 2>&1)"
  rc=$?
  set -e
  _t2_02_track_state_daemons "$AGENT_CHANNEL_STATE_DIR"

  e2e_assert_eq "$rc" "0" "mpa_project list auto-daemon recovery exit code ($out)"
  [[ -S "$AGENT_CHANNEL_STATE_DIR/channel.sock" ]] || { echo "channel.sock missing after auto-daemon recovery" >&2; return 1; }
  python3 "$E2E_LIB_PY" uds-http \
    --socket "$AGENT_CHANNEL_STATE_DIR/admin.sock" \
    --expect-status 200 \
    /api/v1/health >/dev/null
}

# ==============================================================================
# Group 2: F04 — Extended Store & Ops (T2-F04-01 .. T2-F04-05)
# ==============================================================================

t2_f04_01() {
  _t2_02_require_bin "agent-channel" "AGENT_CHANNEL" "agent-channel binary required"
  _t2_02_require_bin "mpa_agent" "MPA_AGENT" "mpa_agent CLI binary not yet built"
  local ac_bin ma_bin cred1 res_info res_peers res_whoami
  ac_bin="$(_t2_02_bin agent-channel)"
  ma_bin="$(_t2_02_bin mpa_agent)"

  _t2_02_start_managed_daemon
  "$ma_bin" spawn --name unhired --id 1 >/dev/null
  cred1="$AGENT_CHANNEL_STATE_DIR/credentials/agent-1.json"
  [[ -f "$cred1" ]] || { echo "Missing spawned credentials file: $cred1" >&2; return 1; }

  _t2_02_probe_mcp_tools "$ac_bin" "$cred1" project_info project_peers

  res_info="$(python3 "$E2E_LIB_PY" mcp-call --raw --bin "$ac_bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" --tool project_info --args '{}')"
  jq -e '.result.isError == true and .result.structuredContent.ok == false and .result.structuredContent.error == "agent_not_in_project"' <<<"$res_info" >/dev/null || {
    echo "Unexpected project_info response for unhired agent: $res_info" >&2
    return 1
  }

  res_peers="$(python3 "$E2E_LIB_PY" mcp-call --raw --bin "$ac_bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" --tool project_peers --args '{}')"
  jq -e '.result.isError == true and .result.structuredContent.ok == false and .result.structuredContent.error == "agent_not_in_project"' <<<"$res_peers" >/dev/null || {
    echo "Unexpected project_peers response for unhired agent: $res_peers" >&2
    return 1
  }

  res_whoami="$(python3 "$E2E_LIB_PY" mcp-call --bin "$ac_bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" --tool whoami --args '{}')"
  jq -e '.ok == true and .result.isError == false and .result.structuredContent.agent_id == "1"' <<<"$res_whoami" >/dev/null || {
    echo "MCP server failed follow-up whoami: $res_whoami" >&2
    return 1
  }
}

t2_f04_02() {
  _t2_02_require_bin "agent-channel" "AGENT_CHANNEL" "agent-channel binary required"
  _t2_02_require_bin "mpa_project" "MPA_PROJECT" "mpa_project CLI binary not yet built"
  _t2_02_require_bin "mpa_agent" "MPA_AGENT" "mpa_agent CLI binary not yet built"
  local ac_bin mp_bin ma_bin zzz harness cred2 res_ask sq_out
  ac_bin="$(_t2_02_bin agent-channel)"
  mp_bin="$(_t2_02_bin mpa_project)"
  ma_bin="$(_t2_02_bin mpa_agent)"

  _t2_02_start_managed_daemon
  zzz="$E2E_REPOS_DIR/p1"
  e2e_init_git_repo "$zzz" clean
  "$mp_bin" new --name p1 --location "$zzz" >/dev/null
  "$ma_bin" spawn --name leader1 --id 1 >/dev/null
  "$ma_bin" spawn --name peer2 --id 2 >/dev/null
  harness="$(_t2_02_pick_harness)"
  "$ma_bin" hire --harness "$harness" --id 1 --project p1 --leader >/dev/null
  "$ma_bin" hire --harness "$harness" --id 2 --project p1 >/dev/null

  cred2="$AGENT_CHANNEL_STATE_DIR/credentials/agent-2.json"
  _t2_02_probe_mcp_tools "$ac_bin" "$cred2" ask_human

  res_ask="$(python3 "$E2E_LIB_PY" mcp-call --raw --bin "$ac_bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred2" --tool ask_human --args '{"prompt":"Peer trying to ask human"}')"
  jq -e '.result.isError == true and .result.structuredContent.ok == false and .result.structuredContent.error == "only_leader_can_ask_human"' <<<"$res_ask" >/dev/null || {
    echo "Unexpected ask_human response for non-leader peer: $res_ask" >&2
    return 1
  }

  sq_out="$(python3 "$E2E_LIB_PY" sqlite-check --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" --query "SELECT count(*) FROM human_questions WHERE project_name='p1'")"
  jq -e '.query_result.rows[0][0] == 0' <<<"$sq_out" >/dev/null || {
    echo "Expected 0 human_questions rows after peer rejection: $sq_out" >&2
    return 1
  }
}

t2_f04_03() {
  _t2_02_require_bin "agent-channel" "AGENT_CHANNEL" "agent-channel binary required"
  _t2_02_require_bin "mpa_project" "MPA_PROJECT" "mpa_project CLI binary not yet built"
  _t2_02_require_bin "mpa_agent" "MPA_AGENT" "mpa_agent CLI binary not yet built"
  local ac_bin mp_bin ma_bin zzz harness cred1 res_qs
  ac_bin="$(_t2_02_bin agent-channel)"
  mp_bin="$(_t2_02_bin mpa_project)"
  ma_bin="$(_t2_02_bin mpa_agent)"

  _t2_02_start_managed_daemon
  zzz="$E2E_REPOS_DIR/p1"
  e2e_init_git_repo "$zzz" clean
  "$mp_bin" new --name p1 --location "$zzz" >/dev/null
  "$ma_bin" spawn --name leader1 --id 1 >/dev/null
  harness="$(_t2_02_pick_harness)"
  "$ma_bin" hire --harness "$harness" --id 1 --project p1 --leader >/dev/null

  cred1="$AGENT_CHANNEL_STATE_DIR/credentials/agent-1.json"
  _t2_02_probe_mcp_tools "$ac_bin" "$cred1" question_status

  res_qs="$(python3 "$E2E_LIB_PY" mcp-call --raw --bin "$ac_bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" --tool question_status --args '{"question_id":"does-not-exist"}')"
  jq -e '.result.isError == true and .result.structuredContent.ok == false and .result.structuredContent.error == "unknown_question"' <<<"$res_qs" >/dev/null || {
    echo "Unexpected question_status response for unknown qid: $res_qs" >&2
    return 1
  }
}

t2_f04_04() {
  _t2_02_require_bin "agent-channel" "AGENT_CHANNEL" "agent-channel binary required"
  _t2_02_require_bin "mpa_project" "MPA_PROJECT" "mpa_project CLI binary not yet built"
  _t2_02_require_bin "mpa_agent" "MPA_AGENT" "mpa_agent CLI binary not yet built"
  local ac_bin mp_bin ma_bin zzz harness cred1 res_ask qid out2 rc2=0 res_qs sq_out
  ac_bin="$(_t2_02_bin agent-channel)"
  mp_bin="$(_t2_02_bin mpa_project)"
  ma_bin="$(_t2_02_bin mpa_agent)"

  _t2_02_start_managed_daemon
  zzz="$E2E_REPOS_DIR/p1"
  e2e_init_git_repo "$zzz" clean
  "$mp_bin" new --name p1 --location "$zzz" >/dev/null
  "$ma_bin" spawn --name leader1 --id 1 >/dev/null
  harness="$(_t2_02_pick_harness)"
  "$ma_bin" hire --harness "$harness" --id 1 --project p1 --leader >/dev/null

  cred1="$AGENT_CHANNEL_STATE_DIR/credentials/agent-1.json"
  _t2_02_probe_mcp_tools "$ac_bin" "$cred1" ask_human question_status

  res_ask="$(python3 "$E2E_LIB_PY" mcp-call --raw --bin "$ac_bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" --tool ask_human --args '{"prompt":"Pick A or B","options":["A","B"]}')"
  qid="$(jq -er '.result.structuredContent.question_id' <<<"$res_ask")"

  "$mp_bin" answer --name p1 --qid "$qid" "First answer" >/dev/null

  set +e
  out2="$("$mp_bin" answer --name p1 --qid "$qid" "Second answer" 2>&1)"
  rc2=$?
  set -e
  if (( rc2 == 0 )); then
    echo "Expected second mpa_project answer to fail, got rc=0: $out2" >&2
    return 1
  fi

  res_qs="$(python3 "$E2E_LIB_PY" mcp-call --raw --bin "$ac_bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" --tool question_status --args "$(jq -cn --arg q "$qid" '{question_id:$q}')")"
  jq -e '.result.isError == false and .result.structuredContent.question.status == "answered" and .result.structuredContent.question.answer_text == "First answer"' <<<"$res_qs" >/dev/null || {
    echo "Original answer overwritten or corrupted: $res_qs" >&2
    return 1
  }

  sq_out="$(python3 "$E2E_LIB_PY" sqlite-check --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" --query "SELECT status, answer_text FROM human_questions WHERE id='${qid}'")"
  jq -e '.query_result.rows[0][0] == "answered" and .query_result.rows[0][1] == "First answer"' <<<"$sq_out" >/dev/null || {
    echo "SQLite human_questions row mismatch: $sq_out" >&2
    return 1
  }
}

t2_f04_05() {
  _t2_02_require_bin "agent-channel" "AGENT_CHANNEL" "agent-channel binary required"
  local ac_bin tok1 bad_perm bad_size bad_json good_cred f rc=0 good_out
  ac_bin="$(_t2_02_bin agent-channel)"

  e2e_render_memory_config
  e2e_start_daemon --bin "$ac_bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --roster "$E2E_FIXTURES_DIR/roster.legacy.json" --memory-dir "$AGENT_MEMORY_DIR"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock"

  tok1="$(jq -er '.["1"]' "$E2E_FIXTURES_DIR/roster.legacy.json")"

  bad_perm="$E2E_TMP_ROOT/cred_bad_perm.json"
  jq -cn --arg tok "$tok1" '{agent_id:"1", token:$tok}' > "$bad_perm"
  chmod 0644 "$bad_perm"

  bad_size="$E2E_TMP_ROOT/cred_bad_size.json"
  python3 -c '
import json, sys
out_path, tok = sys.argv[1], sys.argv[2]
payload = json.dumps({"agent_id": "1", "token": tok, "pad": "x" * 5000})
with open(out_path, "w", encoding="utf-8") as fh:
    fh.write(payload)
' "$bad_size" "$tok1"
  chmod 0600 "$bad_size"

  bad_json="$E2E_TMP_ROOT/cred_bad_json.json"
  printf '{not-valid-json\n' > "$bad_json"
  chmod 0600 "$bad_json"

  for f in "$bad_perm" "$bad_size" "$bad_json"; do
    set +e
    python3 "$E2E_LIB_PY" mcp-call --bin "$ac_bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$f" --tool whoami >/dev/null 2>&1
    rc=$?
    set -e
    if (( rc == 0 )); then
      echo "Expected invalid/insecure credentials file to be rejected: $f" >&2
      return 1
    fi
  done

  good_cred="$E2E_TMP_ROOT/cred_good.json"
  jq -cn --arg tok "$tok1" '{agent_id:"1", token:$tok}' > "$good_cred"
  chmod 0600 "$good_cred"

  good_out="$(python3 "$E2E_LIB_PY" mcp-call --bin "$ac_bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$good_cred" --tool whoami)"
  jq -e '.ok == true and .result.isError == false and .result.structuredContent.agent_id == "1"' <<<"$good_out" >/dev/null || {
    echo "Valid 0600 credentials control check failed: $good_out" >&2
    return 1
  }
}

# ==============================================================================
# Group 3: F05 — Reserved Human ID "0" Invariants (T2-F05-01 .. T2-F05-05)
# ==============================================================================

t2_f05_01() {
  _t2_02_require_bin "agent-channel" "AGENT_CHANNEL" "agent-channel binary required"
  _t2_02_require_bin "mpa_agent" "MPA_AGENT" "mpa_agent CLI binary not yet built"
  local ma_bin out rc=0 rest_res rest_status sq_out
  ma_bin="$(_t2_02_bin mpa_agent)"

  _t2_02_start_managed_daemon

  set +e
  out="$("$ma_bin" spawn --name z --id 0 2>&1)"
  rc=$?
  set -e
  if (( rc == 0 )); then
    echo "Expected mpa_agent spawn --id 0 to fail, got rc=0: $out" >&2
    return 1
  fi
  jq -ern --arg s "$out" '$s | test("0|reserved|human"; "i")' >/dev/null || {
    echo "Expected reserved/ID-0 diagnostic from mpa_agent spawn --id 0, got: $out" >&2
    return 1
  }

  rest_res="$(python3 "$E2E_LIB_PY" uds-http \
    --socket "$AGENT_CHANNEL_STATE_DIR/admin.sock" \
    --method POST \
    --body '{"id":"0","name":"z"}' \
    /api/v1/orchestrator/agents/spawn)"
  rest_status="$(jq -r '.status' <<<"$rest_res")"
  if [[ "$rest_status" == "404" ]]; then
    _t2_02_skip_capability "/api/v1/orchestrator/agents/spawn route not wired yet"
  fi
  jq -e '.status == 400 or .status == 422' <<<"$rest_res" >/dev/null || {
    echo "Expected HTTP 400/422 for spawn id=0, got: $rest_res" >&2
    return 1
  }
  jq -e '.body.ok == false' <<<"$rest_res" >/dev/null || {
    echo "Expected body.ok == false for spawn id=0, got: $rest_res" >&2
    return 1
  }

  sq_out="$(python3 "$E2E_LIB_PY" sqlite-check --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" --query "SELECT count(*) FROM agents WHERE id='0'")"
  jq -e '.query_result.rows[0][0] == 0' <<<"$sq_out" >/dev/null || {
    echo "Reserved ID 0 unexpectedly found in agents table: $sq_out" >&2
    return 1
  }
  [[ ! -e "$AGENT_CHANNEL_STATE_DIR/credentials/agent-0.json" ]] || {
    echo "credentials/agent-0.json must never be created" >&2
    return 1
  }
}

t2_f05_02() {
  _t2_02_require_bin "agent-channel" "AGENT_CHANNEL" "agent-channel binary required"
  _t2_02_require_bin "mpa_project" "MPA_PROJECT" "mpa_project CLI binary not yet built"
  _t2_02_require_bin "mpa_agent" "MPA_AGENT" "mpa_agent CLI binary not yet built"
  local ac_bin mp_bin ma_bin zzz harness cred2 res_send sq_out
  ac_bin="$(_t2_02_bin agent-channel)"
  mp_bin="$(_t2_02_bin mpa_project)"
  ma_bin="$(_t2_02_bin mpa_agent)"

  _t2_02_start_managed_daemon
  zzz="$E2E_REPOS_DIR/p1"
  e2e_init_git_repo "$zzz" clean
  "$mp_bin" new --name p1 --location "$zzz" >/dev/null
  "$ma_bin" spawn --name leader1 --id 1 >/dev/null
  "$ma_bin" spawn --name peer2 --id 2 >/dev/null
  harness="$(_t2_02_pick_harness)"
  "$ma_bin" hire --harness "$harness" --id 1 --project p1 --leader >/dev/null
  "$ma_bin" hire --harness "$harness" --id 2 --project p1 >/dev/null

  cred2="$AGENT_CHANNEL_STATE_DIR/credentials/agent-2.json"
  res_send="$(python3 "$E2E_LIB_PY" mcp-call --raw --bin "$ac_bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred2" --tool send --args '{"to":"0","request_id":"r-peer-to-0","payload":{"msg":"unauthorized"}}')"
  jq -e '.result.isError == true and .result.structuredContent.ok == false and .result.structuredContent.error == "only_leader_can_message_human"' <<<"$res_send" >/dev/null || {
    echo "Unexpected send(to=0) response for non-leader peer: $res_send" >&2
    return 1
  }

  sq_out="$(python3 "$E2E_LIB_PY" sqlite-check --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" --query "SELECT count(*) FROM messages WHERE recipient='0'")"
  jq -e '.query_result.rows[0][0] == 0' <<<"$sq_out" >/dev/null || {
    echo "Expected 0 messages delivered to human ID 0: $sq_out" >&2
    return 1
  }
}

t2_f05_03() {
  _t2_02_require_bin "agent-channel" "AGENT_CHANNEL" "agent-channel binary required"
  local body post_res get_res

  _t2_02_start_managed_daemon

  # Match AddMemoryBody schema in src/admin.rs so rejection is specifically for agent_id "0".
  body="$(jq -cn '{tier:"l1", title:"human-id-0-forbidden", content:"human id 0 forbidden", tags:["e2e"]}')"
  post_res="$(python3 "$E2E_LIB_PY" uds-http \
    --socket "$AGENT_CHANNEL_STATE_DIR/admin.sock" \
    --method POST \
    --body "$body" \
    /api/v1/agents/0/memories)"

  jq -e '.status == 400 or .status == 403 or .status == 404' <<<"$post_res" >/dev/null || {
    echo "Expected HTTP 400/403/404 for POST /api/v1/agents/0/memories, got: $post_res" >&2
    return 1
  }
  jq -e '.body.ok == false and ((.status != 400) or (.body.error == "invalid_request" and ((.body.message // "") | test("reserved|0"; "i"))))' <<<"$post_res" >/dev/null || {
    echo "Unexpected POST /api/v1/agents/0/memories body: $post_res" >&2
    return 1
  }

  get_res="$(python3 "$E2E_LIB_PY" uds-http \
    --socket "$AGENT_CHANNEL_STATE_DIR/admin.sock" \
    --method GET \
    /api/v1/agents/0/memories)"

  jq -e '.status == 400 or .status == 403 or .status == 404' <<<"$get_res" >/dev/null || {
    echo "Expected HTTP 400/403/404 for GET /api/v1/agents/0/memories, got: $get_res" >&2
    return 1
  }
  jq -e '.body.ok == false and ((.status != 400) or (.body.error == "invalid_request" and ((.body.message // "") | test("reserved|0"; "i"))))' <<<"$get_res" >/dev/null || {
    echo "Unexpected GET /api/v1/agents/0/memories body: $get_res" >&2
    return 1
  }

  python3 "$E2E_LIB_PY" memos-check --memory-dir "$AGENT_MEMORY_DIR" --agent-id 0 --expect-deleted >/dev/null
}

t2_f05_04() {
  _t2_02_require_bin "agent-channel" "AGENT_CHANNEL" "agent-channel binary required"
  local ac_bin tok1 cred1 res_mtg sq_out
  ac_bin="$(_t2_02_bin agent-channel)"

  e2e_render_memory_config
  e2e_start_daemon --bin "$ac_bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --roster "$E2E_FIXTURES_DIR/roster.legacy.json" --memory-dir "$AGENT_MEMORY_DIR"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock"

  tok1="$(jq -er '.["1"]' "$E2E_FIXTURES_DIR/roster.legacy.json")"
  cred1="$E2E_TMP_ROOT/cred1.json"
  jq -cn --arg tok "$tok1" '{agent_id:"1", token:$tok}' > "$cred1"
  chmod 0600 "$cred1"

  res_mtg="$(python3 "$E2E_LIB_PY" mcp-call --raw --bin "$ac_bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" --tool meeting_create --args '{"meeting_id":"m0","participants":["1","0"]}')"
  jq -e '.result.isError == true and .result.structuredContent.ok == false and .result.structuredContent.error == "invalid_participants"' <<<"$res_mtg" >/dev/null || {
    echo "Expected invalid_participants when meeting_create includes ID 0, got: $res_mtg" >&2
    return 1
  }

  sq_out="$(python3 "$E2E_LIB_PY" sqlite-check --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" --query "SELECT count(*) FROM meetings WHERE id='m0'")"
  jq -e '.query_result.rows[0][0] == 0' <<<"$sq_out" >/dev/null || {
    echo "Rejected meeting m0 should not exist in SQLite: $sq_out" >&2
    return 1
  }
}

t2_f05_05() {
  _t2_02_require_bin "agent-channel" "AGENT_CHANNEL" "agent-channel binary required"
  _t2_02_require_bin "mpa_project" "MPA_PROJECT" "mpa_project CLI binary not yet built"
  local mp_bin zzz out rc=0
  mp_bin="$(_t2_02_bin mpa_project)"

  _t2_02_start_managed_daemon
  zzz="$E2E_REPOS_DIR/p1"
  e2e_init_git_repo "$zzz" clean
  "$mp_bin" new --name p1 --location "$zzz" >/dev/null

  set +e
  out="$("$mp_bin" send --name p1 "hello" 2>&1)"
  rc=$?
  set -e
  if (( rc == 0 )); then
    echo "Expected mpa_project send with no active Leader to fail, got rc=0: $out" >&2
    return 1
  fi
  jq -ern --arg s "$out" '$s | test("no[_ ]active[_ ]leader"; "i")' >/dev/null || {
    echo "Expected missing-leader diagnostic, got: $out" >&2
    return 1
  }
}

# ==============================================================================
# Group 4: F06 — MemOS Lifecycle Hooks (T2-F06-01 .. T2-F06-05)
# ==============================================================================

t2_f06_01() {
  _t2_02_require_bin "agent-channel" "AGENT_CHANNEL" "agent-channel binary required"
  _t2_02_require_bin "mpa_project" "MPA_PROJECT" "mpa_project CLI binary not yet built"
  _t2_02_require_bin "mpa_agent" "MPA_AGENT" "mpa_agent CLI binary not yet built"
  local mp_bin ma_bin zzz1 zzz2 harness out rc=0 sq_out
  mp_bin="$(_t2_02_bin mpa_project)"
  ma_bin="$(_t2_02_bin mpa_agent)"

  _t2_02_start_managed_daemon
  zzz1="$E2E_REPOS_DIR/p1"
  zzz2="$E2E_REPOS_DIR/p2"
  e2e_init_git_repo "$zzz1" clean
  e2e_init_git_repo "$zzz2" clean
  "$mp_bin" new --name p1 --location "$zzz1" >/dev/null
  "$mp_bin" new --name p2 --location "$zzz2" >/dev/null
  "$ma_bin" spawn --name worker1 --id 1 >/dev/null
  harness="$(_t2_02_pick_harness)"
  "$ma_bin" hire --harness "$harness" --id 1 --project p1 --leader >/dev/null

  set +e
  out="$("$ma_bin" hire --harness "$harness" --id 1 --project p2 2>&1)"
  rc=$?
  set -e
  if (( rc == 0 )); then
    echo "Expected hiring already-hired agent into second project to fail, got rc=0: $out" >&2
    return 1
  fi

  sq_out="$(python3 "$E2E_LIB_PY" sqlite-check --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" --query "SELECT project_name FROM project_members WHERE agent_id='1'")"
  jq -e '.query_result.rows == [["p1"]]' <<<"$sq_out" >/dev/null || {
    echo "Agent 1 project_members binding changed unexpectedly: $sq_out" >&2
    return 1
  }
}

t2_f06_02() {
  _t2_02_require_bin "agent-channel" "AGENT_CHANNEL" "agent-channel binary required"
  _t2_02_require_bin "mpa_project" "MPA_PROJECT" "mpa_project CLI binary not yet built"
  _t2_02_require_bin "mpa_agent" "MPA_AGENT" "mpa_agent CLI binary not yet built"
  local mp_bin ma_bin zzz harness out rc=0
  mp_bin="$(_t2_02_bin mpa_project)"
  ma_bin="$(_t2_02_bin mpa_agent)"

  _t2_02_start_managed_daemon
  zzz="$E2E_REPOS_DIR/p1"
  e2e_init_git_repo "$zzz" clean
  "$mp_bin" new --name p1 --location "$zzz" >/dev/null
  "$ma_bin" spawn --name worker1 --id 1 >/dev/null
  _t2_02_seed_agent_memory 1 "persist across blocked kill"
  python3 "$E2E_LIB_PY" memos-check --memory-dir "$AGENT_MEMORY_DIR" --agent-id 1 --expect-exists >/dev/null

  harness="$(_t2_02_pick_harness)"
  "$ma_bin" hire --harness "$harness" --id 1 --project p1 --leader >/dev/null

  set +e
  out="$("$ma_bin" kill --id 1 --confirm-id 1 2>&1)"
  rc=$?
  set -e
  if (( rc == 0 )); then
    echo "Expected kill without prior fire to fail, got rc=0: $out" >&2
    return 1
  fi

  python3 "$E2E_LIB_PY" memos-check --memory-dir "$AGENT_MEMORY_DIR" --agent-id 1 --expect-exists >/dev/null
  [[ -f "$AGENT_CHANNEL_STATE_DIR/credentials/agent-1.json" ]] || {
    echo "Agent 1 credentials were unexpectedly removed on blocked kill" >&2
    return 1
  }
}

t2_f06_03() {
  _t2_02_require_bin "agent-channel" "AGENT_CHANNEL" "agent-channel binary required"
  _t2_02_require_bin "mpa_project" "MPA_PROJECT" "mpa_project CLI binary not yet built"
  _t2_02_require_bin "mpa_agent" "MPA_AGENT" "mpa_agent CLI binary not yet built"
  local mp_bin ma_bin zzz harness out_flag out_stdin rc1=0 rc2=0
  mp_bin="$(_t2_02_bin mpa_project)"
  ma_bin="$(_t2_02_bin mpa_agent)"

  _t2_02_start_managed_daemon
  zzz="$E2E_REPOS_DIR/p1"
  e2e_init_git_repo "$zzz" clean
  "$mp_bin" new --name p1 --location "$zzz" >/dev/null
  "$ma_bin" spawn --name worker1 --id 1 >/dev/null
  _t2_02_seed_agent_memory 1 "persist across mismatched kill"

  harness="$(_t2_02_pick_harness)"
  "$ma_bin" hire --harness "$harness" --id 1 --project p1 --leader >/dev/null
  "$ma_bin" fire --id 1 >/dev/null

  set +e
  out_flag="$("$ma_bin" kill --id 1 --confirm-id 2 2>&1)"
  rc1=$?
  out_stdin="$(printf '2\n' | "$ma_bin" kill --id 1 2>&1)"
  rc2=$?
  set -e

  if (( rc1 == 0 )); then
    echo "Expected kill --confirm-id 2 to fail, got rc=0: $out_flag" >&2
    return 1
  fi
  if (( rc2 == 0 )); then
    echo "Expected interactive kill with '2' to fail, got rc=0: $out_stdin" >&2
    return 1
  fi

  python3 "$E2E_LIB_PY" memos-check --memory-dir "$AGENT_MEMORY_DIR" --agent-id 1 --expect-exists >/dev/null
  [[ -f "$AGENT_CHANNEL_STATE_DIR/credentials/agent-1.json" ]] || {
    echo "Agent 1 credentials were unexpectedly removed on mismatched kill" >&2
    return 1
  }
}

t2_f06_04() {
  _t2_02_require_bin "agent-channel" "AGENT_CHANNEL" "agent-channel binary required"
  _t2_02_require_bin "mpa_project" "MPA_PROJECT" "mpa_project CLI binary not yet built"
  _t2_02_require_bin "mpa_agent" "MPA_AGENT" "mpa_agent CLI binary not yet built"
  local mp_bin ma_bin zzz harness out rc=0
  mp_bin="$(_t2_02_bin mpa_project)"
  ma_bin="$(_t2_02_bin mpa_agent)"

  _t2_02_start_managed_daemon
  zzz="$E2E_REPOS_DIR/p1"
  e2e_init_git_repo "$zzz" clean
  "$mp_bin" new --name p1 --location "$zzz" >/dev/null
  "$ma_bin" spawn --name worker1 --id 1 >/dev/null
  _t2_02_seed_agent_memory 1 "persist across eof kill"

  harness="$(_t2_02_pick_harness)"
  "$ma_bin" hire --harness "$harness" --id 1 --project p1 --leader >/dev/null
  "$ma_bin" fire --id 1 >/dev/null

  set +e
  out="$(_t2_02_run_with_timeout 5 "$ma_bin" kill --id 1 </dev/null 2>&1)"
  rc=$?
  set -e
  if (( rc == 0 || rc == 124 )); then
    echo "Expected kill on EOF stdin to fail promptly without auto-confirming (got rc=$rc): $out" >&2
    return 1
  fi

  python3 "$E2E_LIB_PY" memos-check --memory-dir "$AGENT_MEMORY_DIR" --agent-id 1 --expect-exists >/dev/null
  [[ -f "$AGENT_CHANNEL_STATE_DIR/credentials/agent-1.json" ]] || {
    echo "Agent 1 credentials were unexpectedly removed on EOF kill" >&2
    return 1
  }
}

t2_f06_05() {
  _t2_02_require_bin "agent-channel" "AGENT_CHANNEL" "agent-channel binary required"
  local ac_bin out_perm out_inv rc_perm=0 rc_inv=0 invalid_json put_res get_res
  ac_bin="$(_t2_02_bin agent-channel)"

  # Sub-case A: 0644 memory-config.json rejected on startup
  e2e_render_memory_config
  chmod 0644 "$AGENT_CHANNEL_STATE_DIR/memory-config.json"

  set +e
  out_perm="$(_t2_02_run_with_timeout 5 "$ac_bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" serve --memory-dir "$AGENT_MEMORY_DIR" 2>&1)"
  rc_perm=$?
  set -e
  if (( rc_perm == 0 || rc_perm == 124 )); then
    echo "Expected 0644 memory-config.json rejection (got rc=$rc_perm): $out_perm" >&2
    return 1
  fi
  e2e_assert_contains "$out_perm" "chmod 600" "0644 memory-config.json error message"
  [[ ! -S "$AGENT_CHANNEL_STATE_DIR/channel.sock" ]] || { echo "channel.sock should not exist after 0644 config failure" >&2; return 1; }

  # Sub-case B: invalid config values rejected on startup
  cp "$E2E_FIXTURES_DIR/memory-config.invalid.json" "$AGENT_CHANNEL_STATE_DIR/memory-config.json"
  chmod 0600 "$AGENT_CHANNEL_STATE_DIR/memory-config.json"

  set +e
  out_inv="$(_t2_02_run_with_timeout 5 "$ac_bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" serve --memory-dir "$AGENT_MEMORY_DIR" 2>&1)"
  rc_inv=$?
  set -e
  if (( rc_inv == 0 || rc_inv == 124 )); then
    echo "Expected invalid memory-config.json startup rejection (got rc=$rc_inv): $out_inv" >&2
    return 1
  fi
  [[ -n "$out_inv" ]] || { echo "Expected diagnostic message on invalid memory-config.json" >&2; return 1; }
  [[ ! -S "$AGENT_CHANNEL_STATE_DIR/channel.sock" ]] || { echo "channel.sock should not exist after invalid config failure" >&2; return 1; }

  # Sub-case C: PUT /api/v1/config rejects invalid config with HTTP 400 (invalid_request)
  _t2_02_start_managed_daemon
  invalid_json="$(cat "$E2E_FIXTURES_DIR/memory-config.invalid.json")"
  put_res="$(python3 "$E2E_LIB_PY" uds-http \
    --socket "$AGENT_CHANNEL_STATE_DIR/admin.sock" \
    --method PUT \
    --body "$invalid_json" \
    --expect-status 400 \
    /api/v1/config)"

  jq -e '.status == 400 and .body.ok == false and .body.error == "invalid_request"' <<<"$put_res" >/dev/null || {
    echo "Unexpected PUT /api/v1/config response: $put_res" >&2
    return 1
  }

  get_res="$(python3 "$E2E_LIB_PY" uds-http \
    --socket "$AGENT_CHANNEL_STATE_DIR/admin.sock" \
    --method GET \
    --expect-status 200 \
    /api/v1/config)"

  jq -e '.status == 200 and .body.ok == true and .body.config.llm.enabled == false' <<<"$get_res" >/dev/null || {
    echo "Valid config did not remain intact after rejected PUT: $get_res" >&2
    return 1
  }
}

# ==============================================================================
# Registration & Standalone Dispatch Guard
# ==============================================================================

e2e_register_test "T2-F03-01" "2" "F03" t2_f03_01 "Reject non-0700 state directory on agent-channel serve"
e2e_register_test "T2-F03-02" "2" "F03" t2_f03_02 "Reject second agent-channel serve holding same channel.lock"
e2e_register_test "T2-F03-03" "2" "F03" t2_f03_03 "Reject malformed roster.invalid.json on agent-channel serve --roster"
e2e_register_test "T2-F03-04" "2" "F03" t2_f03_04 "Enforce 1..=100000 --capacity bounds on agent-channel serve"
e2e_register_test "T2-F03-05" "2" "F03" t2_f03_05 "Auto-daemon recovers stale channel.sock after SIGKILL"

e2e_register_test "T2-F04-01" "2" "F04" t2_f04_01 "project_info and project_peers return structured error when unhired"
e2e_register_test "T2-F04-02" "2" "F04" t2_f04_02 "Non-Leader peer calling ask_human is mechanically rejected"
e2e_register_test "T2-F04-03" "2" "F04" t2_f04_03 "question_status with unknown qid returns not-found error"
e2e_register_test "T2-F04-04" "2" "F04" t2_f04_04 "Second mpa_project answer on already-answered qid is rejected"
e2e_register_test "T2-F04-05" "2" "F04" t2_f04_05 "Reject 0644, >4096-byte, and malformed JSON AGENT_CHANNEL_CREDENTIALS_FILE"

e2e_register_test "T2-F05-01" "2" "F05" t2_f05_01 "Reject reserved human ID 0 on mpa_agent spawn and REST spawn"
e2e_register_test "T2-F05-02" "2" "F05" t2_f05_02 "Non-Leader peer send(to=0) mechanically rejected with 0 delivered"
e2e_register_test "T2-F05-03" "2" "F05" t2_f05_03 "Reject POST/GET /api/v1/agents/0/memories without creating agents/0"
e2e_register_test "T2-F05-04" "2" "F05" t2_f05_04 "Reject meeting_create including reserved human ID 0"
e2e_register_test "T2-F05-05" "2" "F05" t2_f05_05 "mpa_project send fails clearly when project has no active Leader"

e2e_register_test "T2-F06-01" "2" "F06" t2_f06_01 "Reject hiring already-hired agent into a second project"
e2e_register_test "T2-F06-02" "2" "F06" t2_f06_02 "Block mpa_agent kill without prior fire preserving MemOS"
e2e_register_test "T2-F06-03" "2" "F06" t2_f06_03 "Abort mpa_agent kill on mismatched confirmation preserving MemOS"
e2e_register_test "T2-F06-04" "2" "F06" t2_f06_04 "Abort mpa_agent kill on EOF stdin without auto-confirming"
e2e_register_test "T2-F06-05" "2" "F06" t2_f06_05 "Reject 0644 memory-config.json and memory-config.invalid.json"

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  e2e_dispatch_registered
fi
