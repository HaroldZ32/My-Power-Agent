#!/usr/bin/env bash
# Tier 1 E2E Tests: F17 (switch & cross-harness rescue), F18 (install.sh & packaging),
# and F19 (E2E runner & isolation gates) — cases T1-F17-01 .. T1-F19-05.

[[ -n "${E2E_ROOT_DIR:-}" ]] || source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib/common.sh"

# ---------------------------------------------------------------------------
# Shared Helpers for F17 (mpa_agent switch & cross-harness rescue)
# ---------------------------------------------------------------------------

_f17_resolve_bin_dir() {
  local bin_dir="${E2E_BIN_DIR:-}"
  if [[ -z "$bin_dir" ]]; then
    if [[ -f "$E2E_REPO_ROOT/target/release/agent-channel" && -x "$E2E_REPO_ROOT/target/release/agent-channel" ]]; then
      bin_dir="$E2E_REPO_ROOT/target/release"
    elif [[ -f "$E2E_REPO_ROOT/target/debug/agent-channel" && -x "$E2E_REPO_ROOT/target/debug/agent-channel" ]]; then
      bin_dir="$E2E_REPO_ROOT/target/debug"
    fi
  fi
  printf '%s\n' "$bin_dir"
}

_f17_require_env() {
  unset MPA_DATA_DIR || true

  local bin_dir
  bin_dir="$(_f17_resolve_bin_dir)"
  export E2E_BIN_DIR="$bin_dir"

  e2e_skip_if_missing "${bin_dir:+$bin_dir/}agent-channel" "agent-channel binary not built"
  e2e_skip_if_missing "${bin_dir:+$bin_dir/}mpa_project" "mpa_project binary not yet built (M2 deliverable)"
  e2e_skip_if_missing "${bin_dir:+$bin_dir/}mpa_agent" "mpa_agent binary not yet built (M2 deliverable)"

  local -a harnesses=()
  local h probe status found resolved
  for h in pi dsh agy codex; do
    probe="$(e2e_probe_cmd "$h" || true)"
    IFS='|' read -r status found resolved <<< "$probe"
    if [[ "$status" == "available" ]]; then
      harnesses+=("$h")
    fi
  done

  if [[ ${#harnesses[@]} -lt 2 ]]; then
    local f17_mock="$E2E_TMP_ROOT/mock_f17_bin"
    mkdir -p "$f17_mock"
    printf '#!/bin/sh\necho "mock-dsh 1.0.0"\n' > "$f17_mock/dsh"
    printf '#!/bin/sh\necho "mock-agy 1.0.0"\n' > "$f17_mock/agy"
    chmod +x "$f17_mock/dsh" "$f17_mock/agy"
    export PATH="$f17_mock:$PATH"
    harnesses=(dsh agy)
  fi

  F17_H1="${harnesses[0]}"
  F17_H2="${harnesses[1]}"
  if [[ -n "$bin_dir" ]]; then
    export PATH="${bin_dir}:${PATH}"
    F17_AC_BIN="$bin_dir/agent-channel"
  else
    F17_AC_BIN="$(command -v agent-channel 2>/dev/null || true)"
  fi
  [[ -n "$F17_AC_BIN" && -x "$F17_AC_BIN" ]] || { echo "Unable to resolve agent-channel binary" >&2; return 1; }
  export F17_AC_BIN
  export MPA_HOST_MODE=off

  e2e_render_memory_config
  e2e_start_daemon \
    --bin "$F17_AC_BIN" \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --memory-dir "$AGENT_MEMORY_DIR" \
    --admin-http "127.0.0.1:0"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock"
}

_f17_mcp_call() {
  local agent_id="$1"
  local tool="$2"
  local args_json="${3:-}"
  local cred_file="$AGENT_CHANNEL_STATE_DIR/credentials/agent-${agent_id}.json"
  local ac_bin="${F17_AC_BIN:-}"
  if [[ -z "$ac_bin" ]]; then
    if [[ -n "${E2E_BIN_DIR:-}" ]]; then
      ac_bin="$E2E_BIN_DIR/agent-channel"
    else
      ac_bin="$(command -v agent-channel 2>/dev/null || true)"
    fi
  fi
  local -a cmd=(
    python3 "$E2E_LIB_PY" mcp-call
    --bin "$ac_bin"
    --state-dir "$AGENT_CHANNEL_STATE_DIR"
    --cred-file "$cred_file"
    --tool "$tool"
  )
  if [[ -n "$args_json" ]]; then
    cmd+=(--args "$args_json")
  fi
  "${cmd[@]}"
}

_f17_require_mcp_tools() {
  local agent_id="$1"
  local reason="$2"
  shift 2
  local cred_file="$AGENT_CHANNEL_STATE_DIR/credentials/agent-${agent_id}.json"
  local ac_bin="${F17_AC_BIN:-}"
  if [[ -z "$ac_bin" ]]; then
    if [[ -n "${E2E_BIN_DIR:-}" ]]; then
      ac_bin="$E2E_BIN_DIR/agent-channel"
    else
      ac_bin="$(command -v agent-channel 2>/dev/null || true)"
    fi
  fi
  local list_json mcp_rc=0 had_e=0
  [[ $- == *e* ]] && had_e=1
  set +e
  list_json="$(python3 "$E2E_LIB_PY" mcp-list \
    --bin "$ac_bin" \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred-file "$cred_file")"
  mcp_rc=$?
  (( had_e )) && set -e
  if (( mcp_rc != 0 )); then
    (( mcp_rc == 77 )) && mcp_rc=1
    echo "mcp-list failed while probing MCP tools ($*) (rc=$mcp_rc)" >&2
    return "$mcp_rc"
  fi
  if ! printf '%s\n' "$list_json" | jq -e '.ok == true and (.tools | type == "array")' >/dev/null; then
    echo "mcp-list returned invalid/non-ok payload while probing MCP tools ($*)" >&2
    return 1
  fi
  local tool_name
  for tool_name in "$@"; do
    if ! printf '%s\n' "$list_json" | jq -e --arg t "$tool_name" '.tools | any(.name == $t)' >/dev/null; then
      if [[ -n "${E2E_CASE_SKIP_FILE:-}" ]]; then
        printf '%s\n' "$reason" > "$E2E_CASE_SKIP_FILE"
      fi
      if [[ "${BASH_SUBSHELL:-0}" -gt 0 ]]; then
        exit 77
      fi
      echo "[SKIP] $reason" >&2
      return 77
    fi
  done
}

# ---------------------------------------------------------------------------
# F17: mpa_agent switch & Cross-Harness Rescue (T1-F17-01 .. T1-F17-05)
# ---------------------------------------------------------------------------

test_t1_f17_01() {
  _f17_require_env

  local zzz="$E2E_REPOS_DIR/zzz"
  e2e_init_git_repo "$zzz" clean 1

  mpa_project new --name p_sw1 --location "$zzz" >/dev/null
  mpa_agent spawn --name a1 --id 1 >/dev/null
  mpa_agent hire --harness "$F17_H1" --id 1 --project p_sw1 --leader --role lead --model model-a >/dev/null

  mpa_agent switch --id 1 --harness "$F17_H2" --model model-b >/dev/null

  local agent_status proj_status
  agent_status="$(mpa_agent status --id 1)"
  proj_status="$(mpa_project status --name p_sw1)"

  e2e_assert_contains "$agent_status" "1" "agent status retains id 1"
  e2e_assert_contains "$agent_status" "$F17_H2" "agent status updated harness"
  e2e_assert_contains "$agent_status" "model-b" "agent status updated model"
  e2e_assert_contains "$agent_status" "p_sw1" "agent status retains project"
  e2e_assert_contains "$proj_status" "$F17_H2" "project status reflects switched harness"

  local db_out
  db_out="$(python3 "$E2E_LIB_PY" sqlite-check \
    --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --expect-wal \
    --query "SELECT a.id, a.harness, a.model, pm.project_name FROM agents a JOIN project_members pm ON pm.agent_id = a.id WHERE a.id = '1'")"
  printf '%s\n' "$db_out" | jq -e \
    --arg h "$F17_H2" \
    '.ok == true and (.query_result.rows | length == 1) and .query_result.rows[0][0] == "1" and .query_result.rows[0][1] == $h and .query_result.rows[0][2] == "model-b" and .query_result.rows[0][3] == "p_sw1"' >/dev/null
}

test_t1_f17_02() {
  _f17_require_env

  local zzz="$E2E_REPOS_DIR/zzz"
  e2e_init_git_repo "$zzz" clean 1

  mpa_project new --name p_sw2 --location "$zzz" >/dev/null
  mpa_agent spawn --name a1 --id 1 >/dev/null
  mpa_agent spawn --name a2 --id 2 >/dev/null
  mpa_agent hire --harness "$F17_H1" --id 1 --project p_sw2 --leader --role lead --model model-a >/dev/null
  mpa_agent hire --harness "$F17_H2" --id 2 --project p_sw2 --role worker --model model-b >/dev/null

  _f17_mcp_call 1 memory_add '{"tier":"l2","title":"sw_rule","content":"memos_survives_switch_abc123"}' >/dev/null
  local send_out sent_msg_id
  send_out="$(_f17_mcp_call 2 send '{"to":"1","request_id":"req_sw_inbox","payload":{"msg":"inbox_survives_switch_xyz"}}')"
  sent_msg_id="$(printf '%s\n' "$send_out" | jq -er '.result.structuredContent.messages[] | select(.recipient == "1") | .id')"

  mpa_agent switch --id 1 --harness "$F17_H2" --model model-b >/dev/null

  local whoami_out mem_out inbox_out recv_out
  whoami_out="$(_f17_mcp_call 1 whoami '{}')"
  printf '%s\n' "$whoami_out" | jq -e '.result.structuredContent.agent_id == "1"' >/dev/null

  mem_out="$(_f17_mcp_call 1 memory_search '{"query":"memos_survives_switch_abc123"}')"
  e2e_assert_contains "$mem_out" "memos_survives_switch_abc123" "MemOS entry preserved across switch"

  python3 "$E2E_LIB_PY" memos-check --memory-dir "$AGENT_MEMORY_DIR" --agent-id 1 --expect-exists >/dev/null

  inbox_out="$(_f17_mcp_call 1 inbox '{}')"
  printf '%s\n' "$inbox_out" | jq -e '(.result.structuredContent.pending | type == "number") and .result.structuredContent.pending >= 1' >/dev/null

  recv_out="$(_f17_mcp_call 1 receive '{"limit":10}')"
  printf '%s\n' "$recv_out" | jq -e --argjson mid "$sent_msg_id" '
    .result.structuredContent.messages
    | any(
        .id == $mid
        and (.id | type == "number")
        and .sender == "2"
        and .recipient == "1"
        and .payload.msg == "inbox_survives_switch_xyz"
      )
  ' >/dev/null
}

test_t1_f17_03() {
  _f17_require_env

  local zzz="$E2E_REPOS_DIR/zzz"
  e2e_init_git_repo "$zzz" clean 1

  mpa_project new --name p_sw3 --location "$zzz" >/dev/null
  mpa_agent spawn --name a1 --id 1 >/dev/null
  mpa_agent hire --harness "$F17_H1" --id 1 --project p_sw3 --leader --role lead --model model-a >/dev/null

  local ws="$XDG_DATA_HOME/my-power-agent/workspaces/p_sw3/agents/1"
  [[ -d "$ws" ]] || { echo "Expected workspace directory missing: $ws" >&2; return 1; }
  e2e_assert_eq "$(git -C "$ws" rev-parse --abbrev-ref HEAD)" "mpa/agent-1" "pre-switch branch"

  printf 'commit_before_switch\n' > "$ws/work.txt"
  git -C "$ws" add work.txt
  git -C "$ws" -c user.name="E2E Tester" -c user.email="e2e@example.local" -c commit.gpgsign=false commit -q -m "feat: pre-switch work"
  local pre_sha
  pre_sha="$(git -C "$ws" rev-parse HEAD)"

  mpa_agent switch --id 1 --harness "$F17_H2" --model model-b >/dev/null

  [[ -d "$ws" ]] || { echo "Workspace directory disappeared after switch: $ws" >&2; return 1; }
  e2e_assert_eq "$(git -C "$ws" rev-parse --abbrev-ref HEAD)" "mpa/agent-1" "post-switch branch"
  e2e_assert_eq "$(git -C "$ws" rev-parse HEAD)" "$pre_sha" "post-switch commit SHA"
  [[ -f "$ws/work.txt" ]] || { echo "Expected work.txt missing after switch" >&2; return 1; }
  e2e_assert_contains "$(cat "$ws/work.txt")" "commit_before_switch" "work.txt content preserved"
  [[ ! -e "$zzz/work.txt" ]] || { echo "ZZZ repo unexpectedly modified before apply" >&2; return 1; }
}

test_t1_f17_04() {
  _f17_require_env

  local zzz="$E2E_REPOS_DIR/zzz"
  e2e_init_git_repo "$zzz" clean 1

  mpa_project new --name p_xh --location "$zzz" >/dev/null
  mpa_agent spawn --name a1 --id 1 >/dev/null
  mpa_agent hire --harness "$F17_H1" --id 1 --project p_xh --leader --role lead --model model-a >/dev/null

  _f17_require_mcp_tools 1 "agent-channel mcp missing project_peers (awaiting M3 mcp.rs)" project_peers

  mpa_agent spawn --name a2 --id 2 >/dev/null
  mpa_agent hire --harness "$F17_H2" --id 2 --project p_xh --role worker --model model-b >/dev/null

  local peers_out
  peers_out="$(_f17_mcp_call 1 project_peers '{}')"
  e2e_assert_contains "$peers_out" "$F17_H1" "project_peers lists H1"
  e2e_assert_contains "$peers_out" "$F17_H2" "project_peers lists H2"
  printf '%s\n' "$peers_out" | jq -e '
    ([.. | objects | .agent_id? // empty] | index("1") != null)
    and ([.. | objects | .agent_id? // empty] | index("2") != null)
    and ([.. | objects | .agent_id? // empty] | index("0") == null)
  ' >/dev/null

  _f17_mcp_call 1 send '{"to":"2","request_id":"xh_1_to_2","payload":{"text":"ping_from_h1"}}' >/dev/null
  local recv2 ack_id2 inbox2
  recv2="$(_f17_mcp_call 2 receive '{"wait_ms":2000,"limit":10}')"
  e2e_assert_contains "$recv2" "ping_from_h1" "agent 2 received message from agent 1"
  ack_id2="$(printf '%s\n' "$recv2" | jq -r '[.. | objects | .id? // empty | numbers] | .[0]')"
  [[ -n "$ack_id2" && "$ack_id2" != "null" ]] || { echo "Missing message id for agent 2 ack" >&2; return 1; }
  _f17_mcp_call 2 ack "{\"ids\":[${ack_id2}]}" >/dev/null
  inbox2="$(_f17_mcp_call 2 inbox '{}')"
  printf '%s\n' "$inbox2" | jq -e '.result.structuredContent.pending == 0' >/dev/null

  _f17_mcp_call 2 send '{"to":"1","request_id":"xh_2_to_1","payload":{"text":"pong_from_h2"}}' >/dev/null
  local recv1 ack_id1 inbox1
  recv1="$(_f17_mcp_call 1 receive '{"wait_ms":2000,"limit":10}')"
  e2e_assert_contains "$recv1" "pong_from_h2" "agent 1 received message from agent 2"
  ack_id1="$(printf '%s\n' "$recv1" | jq -r '[.. | objects | .id? // empty | numbers] | .[0]')"
  [[ -n "$ack_id1" && "$ack_id1" != "null" ]] || { echo "Missing message id for agent 1 ack" >&2; return 1; }
  _f17_mcp_call 1 ack "{\"ids\":[${ack_id1}]}" >/dev/null
  inbox1="$(_f17_mcp_call 1 inbox '{}')"
  printf '%s\n' "$inbox1" | jq -e '.result.structuredContent.pending == 0' >/dev/null

  _f17_mcp_call 1 meeting_create '{"meeting_id":"m_xh"}' >/dev/null
  _f17_mcp_call 1 meeting_ready '{"meeting_id":"m_xh"}' >/dev/null
  _f17_mcp_call 2 meeting_ready '{"meeting_id":"m_xh"}' >/dev/null
  local st_exch st_done sums
  st_exch="$(_f17_mcp_call 1 meeting_status '{"meeting_id":"m_xh","until":"exchange","wait_ms":5000}')"
  e2e_assert_contains "$st_exch" "exchange" "meeting reached exchange phase"

  _f17_mcp_call 1 meeting_summary '{"meeting_id":"m_xh","payload":{"summary":"summary_h1"}}' >/dev/null
  _f17_mcp_call 2 meeting_summary '{"meeting_id":"m_xh","payload":{"summary":"summary_h2"}}' >/dev/null
  st_done="$(_f17_mcp_call 1 meeting_status '{"meeting_id":"m_xh","until":"complete","wait_ms":5000}')"
  e2e_assert_contains "$st_done" "complete" "meeting reached complete phase"

  sums="$(_f17_mcp_call 1 meeting_summaries '{"meeting_id":"m_xh"}')"
  e2e_assert_contains "$sums" "summary_h1" "meeting summaries include agent 1"
  e2e_assert_contains "$sums" "summary_h2" "meeting summaries include agent 2"
  printf '%s\n' "$sums" | jq -e '[.. | objects | .agent? // .agent_id? // empty] | index("0") == null' >/dev/null
}

test_t1_f17_05() {
  _f17_require_env

  local zzz="$E2E_REPOS_DIR/zzz"
  e2e_init_git_repo "$zzz" clean 1

  mpa_project new --name p_res --location "$zzz" >/dev/null
  mpa_agent spawn --name a1 --id 1 >/dev/null
  mpa_agent hire --harness "$F17_H1" --id 1 --project p_res --leader --role lead --model model-a >/dev/null

  _f17_require_mcp_tools 1 "agent-channel mcp missing ask_human (awaiting M3 mcp.rs)" ask_human

  mpa_agent spawn --name a2 --id 2 >/dev/null
  mpa_agent hire --harness "$F17_H2" --id 2 --project p_res --role worker --model model-b >/dev/null

  _f17_mcp_call 1 memory_add '{"tier":"l2","title":"rescue_rule","content":"rescue_mem_token"}' >/dev/null

  local ws="$XDG_DATA_HOME/my-power-agent/workspaces/p_res/agents/1"
  printf 'rescue_artifact\n' > "$ws/rescue.txt"
  git -C "$ws" add rescue.txt
  git -C "$ws" -c user.name="E2E Tester" -c user.email="e2e@example.local" -c commit.gpgsign=false commit -q -m "feat: rescue artifact"
  local pre_sha
  pre_sha="$(git -C "$ws" rev-parse HEAD)"

  mpa_agent restart --id 1 >/dev/null
  mpa_agent switch --id 1 --harness "$F17_H2" --model model-rescue >/dev/null
  mpa_project set-leader --name p_res --id 2 >/dev/null

  local proj_status db_leader
  proj_status="$(mpa_project --json status --name p_res)"
  printf '%s\n' "$proj_status" | jq -e '.ok == true and .project.leader_id == "2"' >/dev/null
  db_leader="$(python3 "$E2E_LIB_PY" sqlite-check \
    --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT leader_id FROM projects WHERE name = 'p_res'")"
  printf '%s\n' "$db_leader" | jq -e '.ok == true and (.query_result.rows | length == 1) and .query_result.rows[0][0] == "2"' >/dev/null

  local mem_out
  mem_out="$(_f17_mcp_call 1 memory_search '{"query":"rescue_mem_token"}')"
  e2e_assert_contains "$mem_out" "rescue_mem_token" "agent 1 MemOS preserved after restart+switch"
  python3 "$E2E_LIB_PY" memos-check --memory-dir "$AGENT_MEMORY_DIR" --agent-id 1 --expect-exists >/dev/null

  e2e_assert_eq "$(git -C "$ws" rev-parse HEAD)" "$pre_sha" "agent 1 commit SHA preserved after rescue"
  [[ -f "$ws/rescue.txt" ]] || { echo "rescue.txt missing after rescue" >&2; return 1; }

  _f17_mcp_call 2 ask_human '{"prompt":"Rescue complete?"}' >/dev/null
  local q_out
  q_out="$(mpa_project questions --name p_res)"
  e2e_assert_contains "$q_out" "Rescue complete?" "new leader 2 question visible in mpa_project questions"
}

# ---------------------------------------------------------------------------
# Shared Helpers for F18 (install.sh & packaging)
# ---------------------------------------------------------------------------

_f18_require_installer() {
  e2e_skip_if_missing "$E2E_REPO_ROOT/install.sh" "install.sh not yet implemented (M6 deliverable)"
}

_f18_preserve_rust_toolchain() {
  local real_home=""
  real_home="$(getent passwd "$(id -un)" 2>/dev/null | cut -d: -f6 || true)"
  if [[ -n "$real_home" ]]; then
    if [[ -z "${RUSTUP_HOME:-}" && -d "$real_home/.rustup" ]]; then
      export RUSTUP_HOME="$real_home/.rustup"
    fi
    if [[ -z "${CARGO_HOME:-}" && -d "$real_home/.cargo" ]]; then
      export CARGO_HOME="$real_home/.cargo"
    fi
  fi
  if [[ -n "${CARGO_HOME:-}" && -d "${CARGO_HOME}/bin" ]]; then
    case ":${PATH}:" in
      *":${CARGO_HOME}/bin:"*) ;;
      *) export PATH="${CARGO_HOME}/bin:${PATH}" ;;
    esac
  fi
}

_f18_setup_mock_path() {
  local mock_bin="$E2E_TMP_ROOT/mock_bin"
  local sys_bin="$E2E_TMP_ROOT/sys_bin"
  mkdir -p -m 0700 "$mock_bin" "$sys_bin"

  local tool resolved
  for tool in \
    bash sh dash git node python3 jq curl cargo rustc rustup \
    cc gcc clang ld ar as nm objcopy strip ranlib make cmake pkg-config perl \
    readlink realpath mktemp stat dirname basename tr sed grep egrep fgrep awk gawk env \
    mkdir cp mv rm rmdir chmod chown cat uname id head tail wc sort uniq xargs find which \
    touch ln ls cut paste tee date sleep kill ps printf expr seq diff cmp install \
    tar gzip pwd tput stty sha256sum getopt getent
  do
    resolved="$(type -P "$tool" 2>/dev/null || true)"
    if [[ -n "$resolved" && -x "$resolved" ]]; then
      ln -sf "$resolved" "$sys_bin/$tool"
    fi
  done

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

  MOCK_PATH="${mock_bin}:${sys_bin}"
  if PATH="$MOCK_PATH" command -v codex >/dev/null 2>&1 || PATH="$MOCK_PATH" command -v agy >/dev/null 2>&1; then
    echo "Sanitized MOCK_PATH unexpectedly resolved codex or agy" >&2
    return 1
  fi
}

_f18_detect_flag() {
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

_f18_snapshot_pi_configs() {
  local root_dir
  for root_dir in "$HOME/.pi" "$PI_CODING_AGENT_DIR"; do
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

# ---------------------------------------------------------------------------
# F18: Interactive Installer (install.sh) & Packaging (T1-F18-01 .. T1-F18-05)
# ---------------------------------------------------------------------------

test_t1_f18_01() {
  _f18_require_installer
  _f18_preserve_rust_toolchain

  local prefix="$E2E_TMP_ROOT/prefix"
  local help_out non_int_flag no_plug_flag
  help_out="$("$E2E_REPO_ROOT/install.sh" --help 2>&1 || true)"
  non_int_flag="$(_f18_detect_flag "$help_out" --non-interactive --yes -y || true)"
  no_plug_flag="$(_f18_detect_flag "$help_out" --no-plugins --skip-plugins || true)"

  local -a cmd=("$E2E_REPO_ROOT/install.sh" --from-source --prefix "$prefix")
  [[ -n "$non_int_flag" ]] && cmd+=("$non_int_flag")
  [[ -n "$no_plug_flag" ]] && cmd+=("$no_plug_flag")

  printf '\n\n\n\n' | "${cmd[@]}"

  local bin
  for bin in mpa agent-channel agent-memory-tui mpa_project mpa_agent; do
    [[ -f "$prefix/bin/$bin" && -x "$prefix/bin/$bin" ]] || {
      echo "Missing or non-executable installed binary: $prefix/bin/$bin" >&2
      return 1
    }
    "$prefix/bin/$bin" --help >/dev/null 2>&1
  done
}

test_t1_f18_02() {
  _f18_require_installer
  _f18_preserve_rust_toolchain
  _f18_setup_mock_path

  local help_out check_flag non_int_flag out
  help_out="$(PATH="$MOCK_PATH" "$E2E_REPO_ROOT/install.sh" --help 2>&1 || true)"
  check_flag="$(_f18_detect_flag "$help_out" --detect --check-only --env-check --check --doctor || true)"
  non_int_flag="$(_f18_detect_flag "$help_out" --non-interactive --yes -y || true)"

  local -a cmd=("$E2E_REPO_ROOT/install.sh")
  if [[ -n "$check_flag" ]]; then
    cmd+=("$check_flag")
  else
    cmd+=(--prefix "$E2E_TMP_ROOT/prefix")
    [[ -n "$non_int_flag" ]] && cmd+=("$non_int_flag")
  fi

  out="$(PATH="$MOCK_PATH" "${cmd[@]}" </dev/null 2>&1)"
  e2e_assert_contains "$out" "dsh" "detect output mentions dsh"
  e2e_assert_contains "$out" "pi" "detect output mentions pi"
  e2e_assert_contains "$out" "codex" "detect output mentions codex"
  e2e_assert_contains "$out" "agy" "detect output mentions agy"

  python3 - "$out" <<'PYEOF'
import re, sys
text = sys.argv[1].lower()
lines = text.splitlines()
avail_re = re.compile(r"(?:(?<!\bnot\s)\b(?:found|installed|available|detected)\b|\b(?:ok|yes)\b|\[x\]|✓|✔)")
absent_fail_re = re.compile(r"\b(?:not\s+found|not\s+installed|not\s+available|not\s+detected|missing|absent|unavailable|no)\b|\[ \]|✗|✘")
absent_re = re.compile(r"(?:\b(?:not\s+found|missing|absent|unavailable|not\s+installed|not\s+available|not\s+detected|no)\b|\[ \]|✗|✘|(?:^|\s)-(?:\s|$))")
for name in ("dsh", "pi"):
    name_re = re.compile(rf"\b{re.escape(name)}\b")
    if not any(name_re.search(line) and avail_re.search(line) and not absent_fail_re.search(line) for line in lines):
        raise SystemExit(f"Expected {name} to be reported as available/detected in:\n{text}")
for name in ("codex", "agy"):
    name_re = re.compile(rf"\b{re.escape(name)}\b")
    if not any(name_re.search(line) and absent_re.search(line) for line in lines):
        raise SystemExit(f"Expected {name} to be reported as absent/missing in:\n{text}")
PYEOF
}

test_t1_f18_03() {
  _f18_require_installer
  _f18_preserve_rust_toolchain
  _f18_setup_mock_path

  local real_home
  real_home="$(getent passwd "$(id -un)" | cut -d: -f6 || true)"
  local marker="$E2E_TMP_ROOT/before_install.marker"
  touch "$marker"

  local prefix="$E2E_TMP_ROOT/prefix"
  local help_out plugins_flag non_int_flag
  help_out="$(PATH="$MOCK_PATH" "$E2E_REPO_ROOT/install.sh" --help 2>&1 || true)"
  plugins_flag="$(_f18_detect_flag "$help_out" --plugins --plugin || true)"
  non_int_flag="$(_f18_detect_flag "$help_out" --non-interactive --yes -y || true)"

  local -a cmd=("$E2E_REPO_ROOT/install.sh" --from-source --prefix "$prefix")
  [[ -n "$non_int_flag" ]] && cmd+=("$non_int_flag")
  if [[ -n "$plugins_flag" ]]; then
    cmd+=("$plugins_flag" "pi")
    PATH="$MOCK_PATH" "${cmd[@]}" </dev/null
  else
    printf 'pi\n' | PATH="$MOCK_PATH" "${cmd[@]}"
  fi

  local pi_snap
  pi_snap="$(_f18_snapshot_pi_configs)"
  [[ -n "$pi_snap" ]] || { echo "Expected Pi plugin config in isolated HOME or PI_CODING_AGENT_DIR" >&2; return 1; }
  e2e_assert_contains "$pi_snap" "agent" "Pi config references agent-channel"

  [[ ! -e "$HOME/.gemini/config/mcp_config.json" ]] || { echo "AGY config unexpectedly created" >&2; return 1; }
  [[ -z "$(find "$DSH_HOME" "$CODEX_HOME" -type f 2>/dev/null)" ]] || {
    echo "DSH or Codex configs unexpectedly populated when only pi selected" >&2
    return 1
  }

  if [[ -n "$real_home" && -d "$real_home" && "$real_home" != "$HOME" ]]; then
    local touched=""
    local p
    for p in "$real_home/.pi" "$real_home/.gemini/config/mcp_config.json" "$real_home/.codex"; do
      if [[ -e "$p" ]]; then
        touched="$(find "$p" -newer "$marker" -print -quit 2>/dev/null || true)"
        [[ -z "$touched" ]] || { echo "Real home modified during isolated install: $touched" >&2; return 1; }
      fi
    done
  fi
}

test_t1_f18_04() {
  _f18_require_installer
  _f18_preserve_rust_toolchain

  local help_out check_flag out
  help_out="$("$E2E_REPO_ROOT/install.sh" --help 2>&1 || true)"
  check_flag="$(_f18_detect_flag "$help_out" --env-check --check-only --check --doctor --preflight || true)"
  [[ -n "$check_flag" ]] || { echo "install.sh --help does not advertise a check/doctor flag" >&2; return 1; }

  out="$("$E2E_REPO_ROOT/install.sh" "$check_flag" 2>&1)"
  e2e_assert_contains "$out" "git" "env-check prints git diagnostic"
  e2e_assert_contains "$out" "node" "env-check prints node diagnostic"
  e2e_assert_contains "$out" "python" "env-check prints python3 diagnostic"
}

test_t1_f18_05() {
  _f18_require_installer
  _f18_preserve_rust_toolchain
  _f18_setup_mock_path

  local prefix="$E2E_TMP_ROOT/prefix"
  local help_out plugins_flag non_int_flag
  help_out="$(PATH="$MOCK_PATH" "$E2E_REPO_ROOT/install.sh" --help 2>&1 || true)"
  plugins_flag="$(_f18_detect_flag "$help_out" --plugins --plugin || true)"
  non_int_flag="$(_f18_detect_flag "$help_out" --non-interactive --yes -y || true)"

  local -a cmd=("$E2E_REPO_ROOT/install.sh" --from-source --prefix "$prefix")
  [[ -n "$non_int_flag" ]] && cmd+=("$non_int_flag")
  [[ -n "$plugins_flag" ]] && cmd+=("$plugins_flag" "pi")

  if [[ -n "$plugins_flag" ]]; then
    PATH="$MOCK_PATH" "${cmd[@]}" </dev/null
  else
    printf 'pi\n' | PATH="$MOCK_PATH" "${cmd[@]}"
  fi
  local snap1
  snap1="$(_f18_snapshot_pi_configs)"
  [[ -n "$snap1" ]] || { echo "First install produced no Pi config" >&2; return 1; }

  if [[ -n "$plugins_flag" ]]; then
    PATH="$MOCK_PATH" "${cmd[@]}" </dev/null
  else
    printf 'pi\n' | PATH="$MOCK_PATH" "${cmd[@]}"
  fi
  local snap2
  snap2="$(_f18_snapshot_pi_configs)"

  e2e_assert_eq "$snap2" "$snap1" "second install must be idempotent with identical Pi config"
}

# ---------------------------------------------------------------------------
# Shared Helper for Nested F19 Runner Invocations
# ---------------------------------------------------------------------------

_f19_run_nested_runner() {
  mkdir -p -m 0700 "$E2E_TMP_ROOT/runner_tmp"
  env \
    -u E2E_RESULTS_FILE \
    -u E2E_MANIFEST_FILE \
    -u E2E_CASE_SKIP_FILE \
    -u E2E_DRY_RUN \
    -u E2E_FILTER \
    -u E2E_RUN_TMP \
    -u E2E_STRICT \
    E2E_TMP_BASE="$E2E_TMP_ROOT/runner_tmp" \
    "$E2E_ROOT_DIR/run.sh" "$@"
}

# ---------------------------------------------------------------------------
# F19: E2E Suite Runner & Final Gates (T1-F19-01 .. T1-F19-05)
# ---------------------------------------------------------------------------

test_t1_f19_01() {
  local rep="$E2E_TMP_ROOT/dry_all.json"
  local out
  out="$(_f19_run_nested_runner --dry-run --tier all --report-json "$rep")"

  e2e_assert_contains "$out" "=== E2E Capability Preflight ===" "preflight banner printed"
  e2e_assert_contains "$out" "=== Dry-Run Summary ===" "dry-run summary printed"
  e2e_assert_contains "$out" "static_ok=1" "static checks passed"
  e2e_assert_contains "$out" "manifest_ok=1" "manifest checks passed"
  e2e_assert_contains "$out" "[DRY-RUN] T1-F19-01" "T1-F19-01 enumerated"

  [[ -f "$rep" ]] || { echo "Missing dry-run report JSON: $rep" >&2; return 1; }
  jq -e '.coverage.errors | length == 0' "$rep" >/dev/null
  jq -e '.summary.registered >= 15' "$rep" >/dev/null

  local cov_status t1_complete=0
  cov_status="$(jq -r '.coverage.status' "$rep")"
  t1_complete="$(jq -r '
    ([.cases[] | select(.tier == "1")] | length >= 95)
    and (
      [range(1; 20) as $i
       | ("F" + (if $i < 10 then "0" + ($i|tostring) else ($i|tostring) end)) as $f
       | ([.cases[] | select(.tier == "1" and (.features | index($f) != null))] | length >= 5)
      ] | all
    )
  ' "$rep")"

  if [[ "$cov_status" == "complete" ]]; then
    jq -e '
      .coverage.tiers["1"].registered >= 95
      and .coverage.tiers["2"].registered >= 95
      and .coverage.tiers["3"].registered >= 19
      and .coverage.tiers["4"].registered >= 10
    ' "$rep" >/dev/null
    _f19_run_nested_runner --dry-run --tier all --verify-coverage >/dev/null
  elif [[ "$t1_complete" == "true" ]]; then
    e2e_assert_eq "$cov_status" "partial" "partial suite status when other tiers incomplete"
    _f19_run_nested_runner --dry-run --tier 1 --verify-coverage >/dev/null
  else
    e2e_assert_eq "$cov_status" "partial" "partial suite status during incremental milestone build"
    local cov_err="" cov_rc=0
    set +e
    cov_err="$(_f19_run_nested_runner --dry-run --tier 1 --verify-coverage 2>&1)"
    cov_rc=$?
    set -e
    e2e_assert_eq "$cov_rc" "1" "--verify-coverage fails cleanly when Tier 1 incomplete"
    e2e_assert_contains "$cov_err" "COVERAGE ERROR:" "reports COVERAGE ERROR on incomplete coverage"
  fi
}

test_t1_f19_02() {
  local out_f19
  out_f19="$(_f19_run_nested_runner --dry-run --tier 1 --filter 'T1-F19-*')"
  e2e_assert_contains "$out_f19" "matched_filter=5" "T1-F19-* matches exactly 5 cases"
  local i
  for i in 01 02 03 04 05; do
    e2e_assert_contains "$out_f19" "[DRY-RUN] T1-F19-${i}" "includes T1-F19-${i}"
  done
  if [[ "$out_f19" == *"[DRY-RUN] T1-F17-"* || "$out_f19" == *"[DRY-RUN] T1-F18-"* ]]; then
    echo "Filter T1-F19-* leaked non-matching F17/F18 cases" >&2
    return 1
  fi

  local out_f05
  out_f05="$(_f19_run_nested_runner --dry-run --tier 1 --filter 'T1-F05-*')"
  if [[ "$out_f05" == *"[DRY-RUN] T1-F05-01"* ]]; then
    e2e_assert_contains "$out_f05" "matched_filter=5" "T1-F05-* matches 5 cases when F05 registered"
    if [[ "$out_f05" == *"[DRY-RUN] T1-F19-"* ]]; then
      echo "Filter T1-F05-* leaked T1-F19-* cases" >&2
      return 1
    fi
  else
    e2e_assert_contains "$out_f05" "matched_filter=0" "T1-F05-* matches 0 when F05 not yet registered"
  fi

  local out_none
  out_none="$(_f19_run_nested_runner --dry-run --tier 1 --filter 'T1-NONEXISTENT-*')"
  e2e_assert_contains "$out_none" "matched_filter=0" "nonexistent filter matches 0 cases"
  if [[ "$out_none" == *"[DRY-RUN]"* ]]; then
    echo "Nonexistent filter unexpectedly emitted [DRY-RUN] line" >&2
    return 1
  fi
}

test_t1_f19_03() {
  local rep_dir="$E2E_TMP_ROOT/reports"
  local rep="$rep_dir/rep.json"
  mkdir -p -m 0700 "$rep_dir"

  _f19_run_nested_runner --dry-run --tier 1 --report-json "$rep" >/dev/null

  [[ -f "$rep" ]] || { echo "Report file not created: $rep" >&2; return 1; }
  jq empty "$rep" >/dev/null

  local leftover_tmp
  leftover_tmp="$(find "$rep_dir" -maxdepth 1 -name '.e2e_report_*.json' -print)"
  e2e_assert_eq "$leftover_tmp" "" "no temporary .e2e_report_*.json files left behind"

  jq -e '
    .schema_version == 1
    and .mode == "dry-run"
    and .tier_filter == "1"
    and .case_filter == "*"
    and .strict == false
    and (.preflight | has("tools") and has("harnesses") and has("binaries") and has("docker_daemon") and has("installer"))
    and (.summary | has("total") and has("registered") and has("passed") and has("failed") and has("skipped") and has("duration_ms"))
    and .summary.total == .summary.registered
    and .summary.registered >= 15
    and .summary.passed == 0
    and .summary.failed == 0
    and .summary.skipped == 0
    and (.coverage | has("status") and has("errors") and has("tiers") and has("features"))
    and (.cases | type == "array")
    and ((.cases | length) == .summary.registered)
    and ([.cases[] | select(.id == "T1-F19-03" and .tier == "1" and .features == ["F19"] and .status == "REGISTERED")] | length == 1)
  ' "$rep" >/dev/null
}

test_t1_f19_04() {
  local iso_base="$E2E_TMP_ROOT/iso_base"
  local outer_record="$E2E_TMP_ROOT/child_root.txt"
  mkdir -p -m 0700 "$iso_base"
  printf 'outer_intact\n' > "$HOME/outer_sentinel.txt"

  env -i \
    PATH="$PATH" \
    TERM="${TERM:-xterm}" \
    E2E_TMP_BASE="$iso_base" \
    E2E_LIB_DIR="$E2E_LIB_DIR" \
    OUTER_RECORD="$outer_record" \
    AGENT_CHANNEL_ID="99" \
    AGENT_CHANNEL_TOKEN="leaked-token" \
    AGENT_CHANNEL_CREDENTIALS_FILE="/tmp/leaked.json" \
    AGENT_MEMORY_ADMIN_ENDPOINT="http://127.0.0.1:9" \
    AGENT_MEMORY_ADMIN_TOKEN="leaked-admin" \
    MPA_SESSION_NONCE="leaked-nonce" \
    MPA_ROLE="captain" \
    MPA_SUBAGENT_ROLE="worker" \
    MPA_PROJECT="leaked-proj" \
    bash -c '
      set -euo pipefail
      source "$E2E_LIB_DIR/common.sh"
      e2e_setup_env "iso-check"
      printf "%s\n" "$E2E_TMP_ROOT" > "$OUTER_RECORD"

      for dir_var in \
        E2E_TMP_ROOT HOME XDG_DATA_HOME AGENT_CHANNEL_STATE_DIR AGENT_MEMORY_DIR \
        DSH_HOME CODEX_HOME PI_CODING_AGENT_DIR E2E_REPOS_DIR E2E_LOGS_DIR
      do
        d="${!dir_var}"
        [[ -d "$d" ]] || { echo "Missing isolated dir $dir_var=$d" >&2; exit 1; }
        e2e_assert_file_mode "$d" 0700
      done

      for bad_var in \
        AGENT_CHANNEL_ID AGENT_CHANNEL_TOKEN AGENT_CHANNEL_CREDENTIALS_FILE \
        AGENT_MEMORY_ADMIN_ENDPOINT AGENT_MEMORY_ADMIN_TOKEN \
        MPA_SESSION_NONCE MPA_ROLE MPA_SUBAGENT_ROLE MPA_PROJECT
      do
        if [[ -n "${!bad_var+x}" ]]; then
          echo "Inherited sensitive var was not unset: $bad_var" >&2
          exit 1
        fi
      done

      [[ -f "$E2E_TMP_ROOT/.pgids" ]] || { echo "Missing .pgids file" >&2; exit 1; }
      printf "child_only\n" > "$HOME/child_probe.txt"
    '

  e2e_assert_eq "$(cat "$HOME/outer_sentinel.txt")" "outer_intact" "outer HOME sentinel preserved"
  [[ ! -e "$HOME/child_probe.txt" ]] || { echo "Child probe leaked into outer HOME" >&2; return 1; }

  local real_home
  real_home="$(getent passwd "$(id -un)" | cut -d: -f6 || true)"
  if [[ -n "$real_home" && "$real_home" != "$HOME" ]]; then
    [[ ! -e "$real_home/child_probe.txt" ]] || { echo "Child probe leaked into real user home" >&2; return 1; }
  fi

  local child_root
  child_root="$(cat "$outer_record")"
  [[ -n "$child_root" && "$child_root" != "$E2E_TMP_ROOT" ]] || { echo "Invalid child_root: $child_root" >&2; return 1; }
  [[ ! -e "$child_root" ]] || { echo "Child E2E_TMP_ROOT was not cleaned up on exit: $child_root" >&2; return 1; }
}

test_t1_f19_05() {
  local pgid_base="$E2E_TMP_ROOT/pgid_base"
  local pid_file="$E2E_TMP_ROOT/spawned_pid"
  local pgid_file="$E2E_TMP_ROOT/spawned_pgid"
  local root_file="$E2E_TMP_ROOT/child_pgid_root"
  mkdir -p -m 0700 "$pgid_base"

  env \
    -u E2E_TMP_ROOT \
    -u E2E_KEEP_TMP \
    E2E_TMP_BASE="$pgid_base" \
    E2E_LIB_DIR="$E2E_LIB_DIR" \
    E2E_LIB_PY="$E2E_LIB_PY" \
    OUTER_PID_FILE="$pid_file" \
    OUTER_PGID_FILE="$pgid_file" \
    OUTER_ROOT_FILE="$root_file" \
    bash -c '
      set -euo pipefail
      source "$E2E_LIB_DIR/common.sh"
      e2e_setup_env "pgid-trap"
      printf "%s\n" "$E2E_TMP_ROOT" > "$OUTER_ROOT_FILE"

      e2e_spawn_bg sleep 60
      pid="$E2E_LAST_PID"
      pgid="$(ps -o pgid= -p "$pid" | tr -d " ")"
      printf "%s\n" "$pid" > "$OUTER_PID_FILE"
      printf "%s\n" "$pgid" > "$OUTER_PGID_FILE"

      grep -qxF "$pgid" "$E2E_TMP_ROOT/.pgids"

      pre_json="$(python3 "$E2E_LIB_PY" pgid-check --pgid "$pgid")"
      printf "%s\n" "$pre_json" | jq -e --argjson pid "$pid" ".alive == true and (.alive_pids | index(\$pid) != null)" >/dev/null

      e2e_cleanup
    '

  local spawned_pid spawned_pgid child_root post_json
  spawned_pid="$(cat "$pid_file")"
  spawned_pgid="$(cat "$pgid_file")"
  child_root="$(cat "$root_file")"

  post_json="$(python3 "$E2E_LIB_PY" pgid-check --pgid "$spawned_pgid" --wait-gone 3.0)"
  printf '%s\n' "$post_json" | jq -e '.gone == true and (.alive_pids | length == 0)' >/dev/null
  if kill -0 "$spawned_pid" 2>/dev/null; then
    echo "Spawned background PID $spawned_pid still alive after e2e_cleanup" >&2
    return 1
  fi
  [[ ! -e "$child_root" ]] || { echo "Child E2E_TMP_ROOT still exists after e2e_cleanup: $child_root" >&2; return 1; }
}

# ---------------------------------------------------------------------------
# Case Registration
# ---------------------------------------------------------------------------

e2e_register_test "T1-F17-01" "1" "F17" "test_t1_f17_01" "mpa_agent switch updates harness and model while keeping ID 1"
e2e_register_test "T1-F17-02" "1" "F17" "test_t1_f17_02" "mpa_agent switch preserves MemOS entries and unacked inbox"
e2e_register_test "T1-F17-03" "1" "F17" "test_t1_f17_03" "mpa_agent switch preserves mpa/agent-1 worktree and commits"
e2e_register_test "T1-F17-04" "1" "F17" "test_t1_f17_04" "Cross-harness peer messaging and meeting summary round-trip"
e2e_register_test "T1-F17-05" "1" "F17" "test_t1_f17_05" "Leader rescue via restart, switch, and set-leader preserves state"

e2e_register_test "T1-F18-01" "1" "F18" "test_t1_f18_01" "install.sh --prefix installs all 5 binaries into prefix/bin"
e2e_register_test "T1-F18-02" "1" "F18" "test_t1_f18_02" "install.sh accurately detects available vs absent harnesses on mock PATH"
e2e_register_test "T1-F18-03" "1" "F18" "test_t1_f18_03" "install.sh selectively configures Pi plugin in isolated HOME only"
e2e_register_test "T1-F18-04" "1" "F18" "test_t1_f18_04" "install.sh env-check mode prints prerequisite diagnostics"
e2e_register_test "T1-F18-05" "1" "F18" "test_t1_f18_05" "install.sh repeated installation is idempotent"

e2e_register_test "T1-F19-01" "1" "F19" "test_t1_f19_01" "run.sh --dry-run validates syntax, manifests, and coverage gates"
e2e_register_test "T1-F19-02" "1" "F19" "test_t1_f19_02" "run.sh --filter selects matching cases only"
e2e_register_test "T1-F19-03" "1" "F19" "test_t1_f19_03" "run.sh --report-json writes atomic structured report JSON"
e2e_register_test "T1-F19-04" "1" "F19" "test_t1_f19_04" "common.sh e2e_setup_env enforces 0700 isolation and scrubs env vars"
e2e_register_test "T1-F19-05" "1" "F19" "test_t1_f19_05" "common.sh e2e_spawn_bg and e2e_cleanup reap process groups cleanly"

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  e2e_dispatch_registered
fi
