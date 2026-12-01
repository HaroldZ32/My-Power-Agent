#!/usr/bin/env bash
# Tier 2 E2E Tests (Boundary, Corner & Negative):
#   F07: mpa_project CLI (T2-F07-01 .. T2-F07-05)
#   F08: mpa_agent CLI   (T2-F08-01 .. T2-F08-05)
#   F09: /api/v1 REST + SSE/WS + Gateway (T2-F09-01 .. T2-F09-05)

declare -F e2e_register_test >/dev/null || source "${BASH_SOURCE[0]%/*}/../lib/common.sh"

# Standalone fallback ONLY when E2E_BIN_DIR and E2E_HAS_AGENT_CHANNEL are unset
# (so tests/e2e/run.sh exports always take precedence).
if [[ -z "${E2E_BIN_DIR:-}" && -z "${E2E_HAS_AGENT_CHANNEL:-}" ]]; then
  if [[ -f "$E2E_REPO_ROOT/target/release/agent-channel" && -x "$E2E_REPO_ROOT/target/release/agent-channel" ]]; then
    export E2E_BIN_DIR="$E2E_REPO_ROOT/target/release"
  elif [[ -f "$E2E_REPO_ROOT/target/debug/agent-channel" && -x "$E2E_REPO_ROOT/target/debug/agent-channel" ]]; then
    export E2E_BIN_DIR="$E2E_REPO_ROOT/target/debug"
  fi
  if [[ -n "${E2E_BIN_DIR:-}" ]]; then
    for _t2_bin in agent-channel mpa_project mpa_agent agent-memory-tui; do
      _t2_var="E2E_HAS_$(printf '%s' "$_t2_bin" | tr '[:lower:]-' '[:upper:]_')"
      if [[ -z "${!_t2_var:-}" ]]; then
        if [[ -f "$E2E_BIN_DIR/$_t2_bin" && -x "$E2E_BIN_DIR/$_t2_bin" ]]; then
          export "${_t2_var}=1"
        else
          export "${_t2_var}=0"
        fi
      fi
    done
    unset _t2_bin _t2_var
  fi
  for _t2_cmd in python3 jq curl git node dsh codex agy pi; do
    _t2_var="E2E_HAS_$(printf '%s' "$_t2_cmd" | tr '[:lower:]-' '[:upper:]_')"
    if [[ -z "${!_t2_var:-}" ]]; then
      if e2e_probe_cmd "$_t2_cmd" >/dev/null 2>&1; then
        export "${_t2_var}=1"
      else
        export "${_t2_var}=0"
      fi
    fi
  done
  unset _t2_cmd _t2_var
fi

# ---------------------------------------------------------------------------
# Shared Helpers (MUST NOT call e2e_setup_env; e2e_run_case handles it)
# ---------------------------------------------------------------------------

_t2_03_skip() {
  local reason="$1"
  if [[ -n "${E2E_CASE_SKIP_FILE:-}" ]]; then
    printf '%s\n' "$reason" > "$E2E_CASE_SKIP_FILE"
  fi
  exit 77
}

_t2_03_setup_daemon() {
  unset MPA_DATA_DIR || true
  export MPA_HOST_MODE=off
  e2e_render_memory_config
  e2e_start_daemon --memory-dir "$AGENT_MEMORY_DIR" "$@"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock"
}

_t2_03_pick_harness() {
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

_t2_03_expect_fail() {
  local out="" rc=0
  local had_e=0
  [[ $- == *e* ]] && had_e=1
  set +e
  out="$("$@" 2>&1)"
  rc=$?
  (( had_e )) && set -e
  if (( rc == 0 )); then
    printf 'EXPECT_FAIL FAILED: command succeeded unexpectedly: %s\n  output: %s\n' \
      "$*" "$out" >&2
    return 1
  fi
  if [[ -z "${out//[[:space:]]/}" ]]; then
    printf 'EXPECT_FAIL FAILED: command exited %d with empty output: %s\n' \
      "$rc" "$*" >&2
    return 1
  fi
}

_t2_03_probe_projects_route() {
  local base_url="$1" token="$2"
  local resp status
  resp="$(python3 "$E2E_LIB_PY" bearer-http --token "$token" "${base_url}/api/v1/projects")"
  status="$(printf '%s' "$resp" | jq -r '.status')"
  if [[ "$status" == "404" ]]; then
    _t2_03_skip "GET /api/v1/projects returned 404 (/api/v1/projects* routes not yet mounted)"
  fi
}

# ---------------------------------------------------------------------------
# F07: mpa_project CLI Boundary & Negative Cases (T2-F07-01 .. T2-F07-05)
# ---------------------------------------------------------------------------

test_t2_f07_01() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary missing"
  e2e_skip_if_missing MPA_PROJECT "mpa_project CLI not yet built"
  e2e_skip_if_missing GIT "git missing"
  e2e_skip_if_missing PYTHON3 "python3 with required modules missing"

  _t2_03_setup_daemon

  local nongit_dir="$E2E_REPOS_DIR/nongit"
  e2e_init_git_repo "$nongit_dir" nongit

  "$E2E_BIN_DIR/mpa_project" new --name p_nongit --location "$nongit_dir" >/dev/null

  e2e_assert_eq \
    "$(git -C "$nongit_dir" rev-parse --is-inside-work-tree)" \
    "true" \
    "non-git dir auto-initialized as git work tree"
  git -C "$nongit_dir" rev-parse --verify HEAD >/dev/null
  e2e_assert_eq \
    "$(git -C "$nongit_dir" status --porcelain)" \
    "" \
    "auto-initialized git repo working tree is clean"

  local hub_git="$XDG_DATA_HOME/my-power-agent/workspaces/p_nongit/hub.git"
  [[ -d "$hub_git" ]] || { echo "Missing hub.git at $hub_git" >&2; return 1; }
  e2e_assert_eq \
    "$(git -C "$hub_git" rev-parse --is-bare-repository)" \
    "true" \
    "hub.git is a bare repository"

  local missing_dir="$E2E_REPOS_DIR/does_not_exist"
  _t2_03_expect_fail "$E2E_BIN_DIR/mpa_project" new --name p_missing --location "$missing_dir"

  local list_out
  list_out="$("$E2E_BIN_DIR/mpa_project" list)"
  if [[ "$list_out" == *"p_missing"* ]]; then
    echo "p_missing unexpectedly present in mpa_project list" >&2
    return 1
  fi
  [[ ! -d "$XDG_DATA_HOME/my-power-agent/workspaces/p_missing" ]] || {
    echo "Unexpected workspace dir created for nonexistent path" >&2
    return 1
  }
}

test_t2_f07_02() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary missing"
  e2e_skip_if_missing MPA_PROJECT "mpa_project CLI not yet built"
  e2e_skip_if_missing GIT "git missing"
  e2e_skip_if_missing PYTHON3 "python3 with required modules missing"

  _t2_03_setup_daemon

  local dirty_dir="$E2E_REPOS_DIR/dirty"
  e2e_init_git_repo "$dirty_dir" dirty

  _t2_03_expect_fail "$E2E_BIN_DIR/mpa_project" new --name p_dirty --location "$dirty_dir"
  [[ ! -d "$XDG_DATA_HOME/my-power-agent/workspaces/p_dirty" ]] || {
    echo "Workspace created despite dirty repo without --snapshot" >&2
    return 1
  }
  [[ -n "$(git -C "$dirty_dir" status --porcelain)" ]] || {
    echo "Dirty repo unexpectedly modified when --snapshot omitted" >&2
    return 1
  }

  "$E2E_BIN_DIR/mpa_project" new --name p_dirty --location "$dirty_dir" --snapshot >/dev/null
  e2e_assert_eq \
    "$(git -C "$dirty_dir" status --porcelain)" \
    "" \
    "dirty repo clean after --snapshot"
  local hub_git="$XDG_DATA_HOME/my-power-agent/workspaces/p_dirty/hub.git"
  e2e_assert_eq \
    "$(git -C "$hub_git" rev-parse --is-bare-repository)" \
    "true" \
    "p_dirty hub.git created as bare repo"
  "$E2E_BIN_DIR/mpa_project" status --name p_dirty >/dev/null
}

test_t2_f07_03() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary missing"
  e2e_skip_if_missing MPA_PROJECT "mpa_project CLI not yet built"
  e2e_skip_if_missing GIT "git missing"
  e2e_skip_if_missing PYTHON3 "python3 with required modules missing"
  e2e_skip_if_missing JQ "jq missing"

  _t2_03_setup_daemon

  local zzz="$E2E_REPOS_DIR/zzz"
  e2e_init_git_repo "$zzz" clean
  "$E2E_BIN_DIR/mpa_project" new --name p1 --location "$zzz" >/dev/null

  _t2_03_expect_fail "$E2E_BIN_DIR/mpa_project" set-leader --name p1 --id 999
  _t2_03_expect_fail "$E2E_BIN_DIR/mpa_project" set-leader --name p1 --id 0

  local db_out
  db_out="$(python3 "$E2E_LIB_PY" sqlite-check \
    --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT leader_id FROM projects WHERE name='p1'")"
  printf '%s\n' "$db_out" | jq -e \
    '.ok == true and (.query_result.rows | length == 1) and (.query_result.rows[0][0] == null)' >/dev/null
}

test_t2_f07_04() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary missing"
  e2e_skip_if_missing MPA_PROJECT "mpa_project CLI not yet built"
  e2e_skip_if_missing MPA_AGENT "mpa_agent CLI not yet built"
  e2e_skip_if_missing GIT "git missing"
  e2e_skip_if_missing PYTHON3 "python3 with required modules missing"

  _t2_03_setup_daemon

  local zzz="$E2E_REPOS_DIR/zzz"
  e2e_init_git_repo "$zzz" clean
  "$E2E_BIN_DIR/mpa_project" new --name p1 --location "$zzz" >/dev/null
  "$E2E_BIN_DIR/mpa_agent" spawn --name a1 --id 1 >/dev/null

  local h
  h="$(_t2_03_pick_harness)"
  "$E2E_BIN_DIR/mpa_agent" hire --harness "$h" --id 1 --project p1 --leader >/dev/null

  _t2_03_expect_fail "$E2E_BIN_DIR/mpa_project" delete --name p1
  "$E2E_BIN_DIR/mpa_project" status --name p1 >/dev/null
  [[ -d "$XDG_DATA_HOME/my-power-agent/workspaces/p1/hub.git" ]] || {
    echo "hub.git missing after refused delete" >&2
    return 1
  }

  "$E2E_BIN_DIR/mpa_project" delete --name p1 --force >/dev/null
  [[ ! -d "$XDG_DATA_HOME/my-power-agent/workspaces/p1" ]] || {
    echo "p1 workspace still exists after delete --force" >&2
    return 1
  }
  _t2_03_expect_fail "$E2E_BIN_DIR/mpa_project" status --name p1
}

test_t2_f07_05() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary missing"
  e2e_skip_if_missing MPA_PROJECT "mpa_project CLI not yet built"
  e2e_skip_if_missing GIT "git missing"
  e2e_skip_if_missing PYTHON3 "python3 with required modules missing"

  _t2_03_setup_daemon

  local zzz="$E2E_REPOS_DIR/zzz"
  e2e_init_git_repo "$zzz" clean
  "$E2E_BIN_DIR/mpa_project" new --name p1 --location "$zzz" >/dev/null

  local head_before
  head_before="$(git -C "$zzz" rev-parse HEAD)"

  _t2_03_expect_fail "$E2E_BIN_DIR/mpa_project" answer --name p1 --qid invalid "x"
  _t2_03_expect_fail "$E2E_BIN_DIR/mpa_project" apply --name p1 --branch nonexistent

  e2e_assert_eq "$(git -C "$zzz" rev-parse HEAD)" "$head_before" "ZZZ HEAD unchanged"
  e2e_assert_eq "$(git -C "$zzz" status --porcelain)" "" "ZZZ working tree clean"
}

# ---------------------------------------------------------------------------
# F08: mpa_agent CLI Boundary & Negative Cases (T2-F08-01 .. T2-F08-05)
# ---------------------------------------------------------------------------

test_t2_f08_01() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary missing"
  e2e_skip_if_missing MPA_AGENT "mpa_agent CLI not yet built"
  e2e_skip_if_missing PYTHON3 "python3 with required modules missing"
  e2e_skip_if_missing JQ "jq missing"

  _t2_03_setup_daemon

  "$E2E_BIN_DIR/mpa_agent" spawn --name orig --id 1 >/dev/null

  local cred_file="$AGENT_CHANNEL_STATE_DIR/credentials/agent-1.json"
  e2e_assert_file_mode "$cred_file" 600
  local cred_before
  cred_before="$(cat "$cred_file")"

  _t2_03_expect_fail "$E2E_BIN_DIR/mpa_agent" spawn --name dup --id 1

  e2e_assert_file_mode "$cred_file" 600
  e2e_assert_eq "$(cat "$cred_file")" "$cred_before" "original credentials preserved on duplicate spawn"

  local db_out
  db_out="$(python3 "$E2E_LIB_PY" sqlite-check \
    --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT id, name FROM agents WHERE id='1'")"
  printf '%s\n' "$db_out" | jq -e \
    '.ok == true and (.query_result.rows | length == 1) and .query_result.rows[0][0] == "1" and .query_result.rows[0][1] == "orig"' >/dev/null
}

test_t2_f08_02() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary missing"
  e2e_skip_if_missing MPA_PROJECT "mpa_project CLI not yet built"
  e2e_skip_if_missing MPA_AGENT "mpa_agent CLI not yet built"
  e2e_skip_if_missing GIT "git missing"
  e2e_skip_if_missing PYTHON3 "python3 with required modules missing"
  e2e_skip_if_missing JQ "jq missing"

  _t2_03_setup_daemon

  local zzz="$E2E_REPOS_DIR/zzz"
  e2e_init_git_repo "$zzz" clean
  "$E2E_BIN_DIR/mpa_project" new --name p1 --location "$zzz" >/dev/null
  "$E2E_BIN_DIR/mpa_agent" spawn --name a1 --id 1 >/dev/null

  local h
  h="$(_t2_03_pick_harness)"
  "$E2E_BIN_DIR/mpa_agent" hire --harness "$h" --id 1 --project p1 --leader >/dev/null

  local cred_file="$AGENT_CHANNEL_STATE_DIR/credentials/agent-1.json"
  local tools_json="" has_subagent=0
  if tools_json="$(python3 "$E2E_LIB_PY" mcp-list \
    --bin "$E2E_BIN_DIR/agent-channel" \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred-file "$cred_file" \
    --timeout 10 2>/dev/null)"; then
    if printf '%s' "$tools_json" | jq -e '.ok == true and (.tools | any(.name == "subagent_spawn"))' >/dev/null 2>&1; then
      has_subagent=1
    fi
  fi

  local lifecycle_status=""
  lifecycle_status="$(python3 "$E2E_LIB_PY" sqlite-check \
    --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT lifecycle_status FROM agents WHERE id='1'" \
    | jq -r '.query_result.rows[0][0] // ""')"

  if [[ "$has_subagent" == "0" && "$lifecycle_status" != "running" && "$lifecycle_status" != "starting" ]]; then
    "$E2E_BIN_DIR/mpa_project" send --name p1 "hold" >/dev/null 2>&1 || true
    lifecycle_status="$(python3 "$E2E_LIB_PY" sqlite-check \
      --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
      --query "SELECT lifecycle_status FROM agents WHERE id='1'" \
      | jq -r '.query_result.rows[0][0] // ""')"
  fi

  if [[ "$has_subagent" == "0" && "$lifecycle_status" != "running" && "$lifecycle_status" != "starting" ]]; then
    _t2_03_skip "subagent_spawn MCP tool and active HarnessHost runtime not yet wired (lifecycle_status=$lifecycle_status)"
  fi

  local sub_id=""
  if [[ "$has_subagent" == "1" ]]; then
    local spawn_res
    spawn_res="$(python3 "$E2E_LIB_PY" mcp-call \
      --bin "$E2E_BIN_DIR/agent-channel" \
      --state-dir "$AGENT_CHANNEL_STATE_DIR" \
      --cred-file "$cred_file" \
      --tool subagent_spawn \
      --args '{"role":"worker","prompt":"Run sleep 30 using bash_start and wait for completion"}' \
      --timeout 15)"
    sub_id="$(printf '%s' "$spawn_res" | jq -r '(.result.structuredContent.subagent_id // .result.subagent_id // ((.result.content[0].text // "{}") | fromjson? | .subagent_id)) // empty')"
    [[ -n "$sub_id" ]] || { echo "Failed to parse subagent_id from subagent_spawn: $spawn_res" >&2; return 1; }
  fi

  _t2_03_expect_fail "$E2E_BIN_DIR/mpa_agent" fire --id 1
  _t2_03_expect_fail "$E2E_BIN_DIR/mpa_agent" fire --id 1 --force

  python3 "$E2E_LIB_PY" sqlite-check \
    --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT agent_id FROM project_members WHERE agent_id='1'" \
    | jq -e '.ok == true and (.query_result.rows | length == 1)' >/dev/null

  if [[ -n "$sub_id" ]]; then
    python3 "$E2E_LIB_PY" mcp-call \
      --bin "$E2E_BIN_DIR/agent-channel" \
      --state-dir "$AGENT_CHANNEL_STATE_DIR" \
      --cred-file "$cred_file" \
      --tool subagent_cancel \
      --args "$(jq -nc --arg sid "$sub_id" '{subagent_id: $sid}')" \
      --timeout 15 >/dev/null
    "$E2E_BIN_DIR/mpa_agent" fire --id 1 >/dev/null
    python3 "$E2E_LIB_PY" sqlite-check \
      --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
      --query "SELECT agent_id FROM project_members WHERE agent_id='1'" \
      | jq -e '.ok == true and (.query_result.rows | length == 0)' >/dev/null
  fi
}

test_t2_f08_03() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary missing"
  e2e_skip_if_missing MPA_PROJECT "mpa_project CLI not yet built"
  e2e_skip_if_missing MPA_AGENT "mpa_agent CLI not yet built"
  e2e_skip_if_missing GIT "git missing"
  e2e_skip_if_missing PYTHON3 "python3 with required modules missing"
  e2e_skip_if_missing JQ "jq missing"

  _t2_03_setup_daemon

  local zzz="$E2E_REPOS_DIR/zzz"
  e2e_init_git_repo "$zzz" clean
  "$E2E_BIN_DIR/mpa_project" new --name p1 --location "$zzz" >/dev/null
  "$E2E_BIN_DIR/mpa_agent" spawn --name a1 --id 1 >/dev/null

  local h
  h="$(_t2_03_pick_harness)"
  "$E2E_BIN_DIR/mpa_agent" hire --harness "$h" --id 1 --project p1 --leader >/dev/null

  local cred_file="$AGENT_CHANNEL_STATE_DIR/credentials/agent-1.json"
  local cred_id cred_tok add_out
  cred_id="$(jq -r '.agent_id' "$cred_file")"
  cred_tok="$(jq -r '.token' "$cred_file")"
  add_out="$(AGENT_CHANNEL_ID="$cred_id" AGENT_CHANNEL_TOKEN="$cred_tok" \
    "$E2E_BIN_DIR/agent-channel" --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    call '{"op":"memory_add","tier":"l2","title":"keep","content":"retain across forced fire"}')"
  printf '%s\n' "$add_out" | jq -e '.ok == true' >/dev/null

  local ws="$XDG_DATA_HOME/my-power-agent/workspaces/p1/agents/1"
  [[ -d "$ws" ]] || { echo "Agent 1 worktree missing: $ws" >&2; return 1; }

  # 1. Uncommitted dirty worktree blocks fire
  printf 'dirty\n' > "$ws/dirty.txt"
  _t2_03_expect_fail "$E2E_BIN_DIR/mpa_agent" fire --id 1

  # 2. Committed-but-unpushed branch also blocks fire
  git -C "$ws" add dirty.txt
  git -C "$ws" -c user.name="E2E Tester" -c user.email="e2e@example.local" -c commit.gpgsign=false commit -q -m "unpushed change"
  _t2_03_expect_fail "$E2E_BIN_DIR/mpa_agent" fire --id 1

  # 3. Forced fire succeeds and preserves MemOS
  "$E2E_BIN_DIR/mpa_agent" fire --id 1 --force >/dev/null

  python3 "$E2E_LIB_PY" sqlite-check \
    --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT agent_id FROM project_members WHERE agent_id='1'" \
    | jq -e '.ok == true and (.query_result.rows | length == 0)' >/dev/null

  python3 "$E2E_LIB_PY" memos-check \
    --memory-dir "$AGENT_MEMORY_DIR" \
    --agent-id 1 \
    | jq -e '.ok == true and .exists == true' >/dev/null

  local mem_resp
  mem_resp="$(python3 "$E2E_LIB_PY" uds-http \
    --socket "$AGENT_CHANNEL_STATE_DIR/admin.sock" \
    --expect-status 200 \
    "/api/v1/agents/1/memories?q=retain")"
  printf '%s\n' "$mem_resp" | jq -e \
    '.body.ok == true and (.body.memories | any(.content | contains("retain across forced fire")))' >/dev/null

  local search_out
  search_out="$(AGENT_CHANNEL_ID="$cred_id" AGENT_CHANNEL_TOKEN="$cred_tok" \
    "$E2E_BIN_DIR/agent-channel" --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    call '{"op":"memory_search","query":"retain across forced fire"}')"
  printf '%s\n' "$search_out" | jq -e '.ok == true' >/dev/null
}

test_t2_f08_04() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary missing"
  e2e_skip_if_missing MPA_PROJECT "mpa_project CLI not yet built"
  e2e_skip_if_missing MPA_AGENT "mpa_agent CLI not yet built"
  e2e_skip_if_missing GIT "git missing"
  e2e_skip_if_missing PYTHON3 "python3 with required modules missing"
  e2e_skip_if_missing JQ "jq missing"

  _t2_03_setup_daemon

  local zzz="$E2E_REPOS_DIR/zzz"
  e2e_init_git_repo "$zzz" clean
  "$E2E_BIN_DIR/mpa_project" new --name p1 --location "$zzz" >/dev/null
  "$E2E_BIN_DIR/mpa_agent" spawn --name a1 --id 1 >/dev/null
  "$E2E_BIN_DIR/mpa_agent" spawn --name a2 --id 2 >/dev/null

  local h
  h="$(_t2_03_pick_harness)"
  "$E2E_BIN_DIR/mpa_agent" hire --harness "$h" --id 1 --project p1 --leader >/dev/null

  _t2_03_expect_fail "$E2E_BIN_DIR/mpa_agent" hire --harness "$h" --id 2 --project p1 --leader

  python3 "$E2E_LIB_PY" sqlite-check \
    --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT leader_id FROM projects WHERE name='p1'" \
    | jq -e '.ok == true and .query_result.rows[0][0] == "1"' >/dev/null

  python3 "$E2E_LIB_PY" sqlite-check \
    --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT agent_id FROM project_members WHERE project_name='p1'" \
    | jq -e '.ok == true and (.query_result.rows | length == 1) and .query_result.rows[0][0] == "1"' >/dev/null

  [[ ! -d "$XDG_DATA_HOME/my-power-agent/workspaces/p1/agents/2" ]] || {
    echo "Unexpected workspace created for rejected second leader" >&2
    return 1
  }
}

test_t2_f08_05() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary missing"
  e2e_skip_if_missing MPA_AGENT "mpa_agent CLI not yet built"
  e2e_skip_if_missing PYTHON3 "python3 with required modules missing"
  e2e_skip_if_missing JQ "jq missing"

  _t2_03_setup_daemon

  # Check logs before restart so ControlPlaneHandle/SkeletonOrchestratorHooks
  # side-effects cannot mask unknown-agent validation.
  _t2_03_expect_fail "$E2E_BIN_DIR/mpa_agent" status --id 999
  _t2_03_expect_fail "$E2E_BIN_DIR/mpa_agent" logs --id 999
  _t2_03_expect_fail "$E2E_BIN_DIR/mpa_agent" switch --id 999 --harness dsh
  _t2_03_expect_fail "$E2E_BIN_DIR/mpa_agent" restart --id 999

  python3 "$E2E_LIB_PY" sqlite-check \
    --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT count(*) FROM agents" \
    | jq -e '.ok == true and .query_result.rows[0][0] == 0' >/dev/null
}

# ---------------------------------------------------------------------------
# F09: /api/v1 REST + SSE/WS + Gateway Boundary & Negative (T2-F09-01..05)
# ---------------------------------------------------------------------------

test_t2_f09_01() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary missing"
  e2e_skip_if_missing PYTHON3 "python3 with required modules missing"
  e2e_skip_if_missing JQ "jq missing"

  _t2_03_setup_daemon --admin-http "127.0.0.1:0"

  local token
  token="$(tr -d '\r\n' < "$E2E_ADMIN_TOKEN_FILE")"
  [[ -n "$token" ]] || { echo "Empty admin token" >&2; return 1; }

  # 1. Valid Bearer control
  local ok_resp
  ok_resp="$(python3 "$E2E_LIB_PY" bearer-http \
    --token "$token" \
    --expect-status 200 \
    "${E2E_ADMIN_HTTP_URL}/api/v1/health")"
  printf '%s\n' "$ok_resp" | jq -e '.body.ok == true and .body.api_version == "v1"' >/dev/null

  # 2. Missing Authorization header -> 401
  local noauth_health noauth_cfg
  noauth_health="$(python3 "$E2E_LIB_PY" bearer-http \
    --expect-status 401 \
    "${E2E_ADMIN_HTTP_URL}/api/v1/health")"
  printf '%s\n' "$noauth_health" | jq -e '.status == 401 and .body.ok == false and .body.error == "unauthorized"' >/dev/null

  noauth_cfg="$(python3 "$E2E_LIB_PY" bearer-http \
    --expect-status 401 \
    "${E2E_ADMIN_HTTP_URL}/api/v1/config")"
  printf '%s\n' "$noauth_cfg" | jq -e '.status == 401 and .body.ok == false and .body.error == "unauthorized"' >/dev/null

  # 3. Wrong Bearer token & malformed scheme -> 401
  local wrong_resp basic_resp
  wrong_resp="$(python3 "$E2E_LIB_PY" bearer-http \
    --token "wrongtoken" \
    --expect-status 401 \
    "${E2E_ADMIN_HTTP_URL}/api/v1/health")"
  printf '%s\n' "$wrong_resp" | jq -e '.status == 401 and .body.ok == false and .body.error == "unauthorized"' >/dev/null

  basic_resp="$(python3 "$E2E_LIB_PY" bearer-http \
    --header "Authorization: Basic dXNlcjpwYXNz" \
    --expect-status 401 \
    "${E2E_ADMIN_HTTP_URL}/api/v1/health")"
  printf '%s\n' "$basic_resp" | jq -e '.status == 401 and .body.ok == false and .body.error == "unauthorized"' >/dev/null

  # 4. OPTIONS CORS preflight without Authorization -> 200/204 + CORS headers
  python3 - "${E2E_ADMIN_HTTP_URL}/api/v1/health" <<'PYEOF'
import sys, requests

url = sys.argv[1]
resp = requests.options(
    url,
    headers={
        "Origin": "http://localhost:3000",
        "Access-Control-Request-Method": "GET",
        "Access-Control-Request-Headers": "authorization,content-type",
    },
    timeout=5,
)
assert resp.status_code in (200, 204), f"Expected 200/204, got {resp.status_code}"
hdrs = {k.lower(): v for k, v in resp.headers.items()}
assert hdrs.get("access-control-allow-origin") == "*", f"Bad ACAO: {hdrs}"
methods = [m.strip().upper() for m in hdrs.get("access-control-allow-methods", "").split(",")]
for m in ("GET", "POST", "PUT", "PATCH", "DELETE", "OPTIONS"):
    assert m in methods, f"Missing {m} in ACAM: {hdrs.get('access-control-allow-methods')}"
allow_hdrs = [h.strip().lower() for h in hdrs.get("access-control-allow-headers", "").split(",")]
for h in ("authorization", "content-type", "accept"):
    assert h in allow_hdrs, f"Missing {h} in ACAH: {hdrs.get('access-control-allow-headers')}"
PYEOF

  # 5. Unauthenticated admin.sock UDS still succeeds
  python3 "$E2E_LIB_PY" uds-http \
    --socket "$AGENT_CHANNEL_STATE_DIR/admin.sock" \
    --expect-status 200 \
    "/api/v1/health" | jq -e '.body.ok == true' >/dev/null
}

test_t2_f09_02() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary missing"
  e2e_skip_if_missing PYTHON3 "python3 with required modules missing"
  e2e_skip_if_missing JQ "jq missing"

  _t2_03_setup_daemon --admin-http "127.0.0.1:0"

  local token
  token="$(tr -d '\r\n' < "$E2E_ADMIN_TOKEN_FILE")"
  _t2_03_probe_projects_route "$E2E_ADMIN_HTTP_URL" "$token"

  # 1. Malformed JSON body -> 400 or 422
  local bad_resp bad_status
  bad_resp="$(python3 "$E2E_LIB_PY" bearer-http \
    --token "$token" \
    --method POST \
    --header "Content-Type: application/json" \
    --body "{bad" \
    "${E2E_ADMIN_HTTP_URL}/api/v1/projects")"
  bad_status="$(printf '%s' "$bad_resp" | jq -r '.status')"
  case "$bad_status" in
    400|422) ;;
    *) echo "Expected 400/422 for malformed JSON, got $bad_status: $bad_resp" >&2; return 1 ;;
  esac

  # 2. Oversized (~3 MiB) JSON body delivered in-process (avoids Linux E2BIG) -> 400/413/422
  python3 - "${E2E_ADMIN_HTTP_URL}/api/v1/projects" "$token" <<'PYEOF'
import json, sys, requests

url, token = sys.argv[1], sys.argv[2]
payload = json.dumps({"name": "oversize", "location": "/tmp/" + ("a" * 3_000_000)})
resp = requests.post(
    url,
    data=payload,
    headers={
        "Authorization": f"Bearer {token}",
        "Content-Type": "application/json",
    },
    timeout=10,
)
assert resp.status_code in (400, 413, 422), (
    f"Expected 400/413/422 for 3 MiB body, got {resp.status_code}"
)
PYEOF

  # 3. Daemon stays alive and responsive
  kill -0 "$E2E_DAEMON_PID"
  python3 "$E2E_LIB_PY" bearer-http \
    --token "$token" \
    --expect-status 200 \
    "${E2E_ADMIN_HTTP_URL}/api/v1/health" | jq -e '.body.ok == true' >/dev/null
}

test_t2_f09_03() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary missing"
  e2e_skip_if_missing PYTHON3 "python3 with required modules missing"
  e2e_skip_if_missing JQ "jq missing"

  _t2_03_setup_daemon --admin-http "127.0.0.1:0"

  local token
  token="$(tr -d '\r\n' < "$E2E_ADMIN_TOKEN_FILE")"
  _t2_03_probe_projects_route "$E2E_ADMIN_HTTP_URL" "$token"

  python3 - "$E2E_ADMIN_HTTP_URL" "$token" <<'PYEOF'
import sys
import requests
import websockets.sync.client
from websockets.exceptions import InvalidStatus

base_url, token = sys.argv[1], sys.argv[2]

# 1. SSE to non-existent project ghost -> immediate 404 (must not hang open)
with requests.get(
    f"{base_url}/api/v1/projects/ghost/events",
    headers={"Authorization": f"Bearer {token}", "Accept": "text/event-stream"},
    stream=True,
    timeout=5,
) as resp:
    assert resp.status_code == 404, f"Expected SSE 404 for ghost, got {resp.status_code}"

# 2. WebSocket to non-existent project ghost -> handshake rejected with 404
ws_url = base_url.replace("http://", "ws://", 1) + "/api/v1/projects/ghost/events"
try:
    with websockets.sync.client.connect(
        ws_url,
        additional_headers={"Authorization": f"Bearer {token}"},
        open_timeout=5,
        close_timeout=2,
    ):
        raise AssertionError("Expected WS handshake to fail with 404 for ghost")
except InvalidStatus as exc:
    code = getattr(getattr(exc, "response", None), "status_code", getattr(exc, "status_code", None))
    assert code == 404, f"Expected WS 404 for ghost, got {code}"
PYEOF

  python3 "$E2E_LIB_PY" bearer-http \
    --token "$token" \
    --expect-status 404 \
    "${E2E_ADMIN_HTTP_URL}/api/v1/projects/ghost" >/dev/null
  python3 "$E2E_LIB_PY" bearer-http \
    --token "$token" \
    --expect-status 200 \
    "${E2E_ADMIN_HTTP_URL}/api/v1/health" | jq -e '.body.ok == true' >/dev/null
}

test_t2_f09_04() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary missing"
  e2e_skip_if_missing PYTHON3 "python3 with required modules missing"
  e2e_skip_if_missing JQ "jq missing"
  e2e_skip_if_missing GIT "git missing"

  _t2_03_setup_daemon --admin-http "127.0.0.1:0"

  local token
  token="$(tr -d '\r\n' < "$E2E_ADMIN_TOKEN_FILE")"
  _t2_03_probe_projects_route "$E2E_ADMIN_HTTP_URL" "$token"

  local p1_repo="$E2E_REPOS_DIR/p1"
  e2e_init_git_repo "$p1_repo" clean

  local create_resp create_status
  create_resp="$(python3 "$E2E_LIB_PY" bearer-http \
    --token "$token" \
    --method POST \
    --body "$(jq -nc --arg loc "$p1_repo" '{name: "p1", location: $loc}')" \
    "${E2E_ADMIN_HTTP_URL}/api/v1/projects")"
  create_status="$(printf '%s' "$create_resp" | jq -r '.status')"
  case "$create_status" in
    200|201) ;;
    *) echo "Expected 200/201 creating project p1, got $create_status: $create_resp" >&2; return 1 ;;
  esac

  # 1, 2 & 3. Unauthenticated/wrong-token WS rejected with 401; authenticated WS 101 receives pause event
  python3 - "$E2E_ADMIN_HTTP_URL" "$token" <<'PYEOF'
import sys, time
import requests
import websockets.sync.client
from websockets.exceptions import InvalidStatus

base_url, token = sys.argv[1], sys.argv[2]
ws_url = base_url.replace("http://", "ws://", 1) + "/api/v1/projects/p1/events"

for label, hdrs in (("missing auth", None), ("wrong token", {"Authorization": "Bearer wrongtoken"})):
    try:
        with websockets.sync.client.connect(
            ws_url,
            additional_headers=hdrs,
            open_timeout=5,
            close_timeout=2,
        ):
            raise AssertionError(f"Expected WS 401 for {label}, got 101")
    except InvalidStatus as exc:
        code = getattr(getattr(exc, "response", None), "status_code", getattr(exc, "status_code", None))
        assert code == 401, f"Expected WS 401 for {label}, got {code}"

with websockets.sync.client.connect(
    ws_url,
    additional_headers={"Authorization": f"Bearer {token}"},
    open_timeout=5,
    close_timeout=2,
) as ws:
    pause_resp = requests.post(
        f"{base_url}/api/v1/projects/p1/pause",
        headers={"Authorization": f"Bearer {token}"},
        timeout=5,
    )
    assert pause_resp.status_code == 200, f"Expected pause 200, got {pause_resp.status_code}"
    deadline = time.monotonic() + 5.0
    matched = False
    while time.monotonic() < deadline:
        raw = ws.recv(timeout=max(0.1, deadline - time.monotonic()))
        text = raw.decode("utf-8", errors="replace") if isinstance(raw, bytes) else str(raw)
        if "p1" in text or "pause" in text.lower():
            matched = True
            break
    assert matched, "Did not receive matching pause event frame over authenticated WS"
PYEOF
}

test_t2_f09_05() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary missing"
  e2e_skip_if_missing PYTHON3 "python3 with required modules missing"
  e2e_skip_if_missing JQ "jq missing"

  _t2_03_setup_daemon --admin-http "127.0.0.1:0"

  local token
  token="$(tr -d '\r\n' < "$E2E_ADMIN_TOKEN_FILE")"
  local llm_secret="sk-live-secret-alpha-9999"
  local emb_secret="sk-emb-secret-beta-8888"

  # 1. PUT /api/v1/config with API keys
  local put_resp
  put_resp="$(python3 "$E2E_LIB_PY" bearer-http \
    --token "$token" \
    --method PUT \
    --expect-status 200 \
    --body "$(jq -nc --arg k1 "$llm_secret" --arg k2 "$emb_secret" '{llm:{api_key:$k1},embedding:{api_key:$k2}}')" \
    "${E2E_ADMIN_HTTP_URL}/api/v1/config")"
  printf '%s\n' "$put_resp" | jq -e '.body.ok == true' >/dev/null
  if [[ "$put_resp" == *"$llm_secret"* || "$put_resp" == *"$emb_secret"* ]]; then
    echo "Plaintext api_key leaked in PUT /api/v1/config response" >&2
    return 1
  fi

  # 2. GET /api/v1/config verifies masking and absence of plaintext api_key
  local get_resp
  get_resp="$(python3 "$E2E_LIB_PY" bearer-http \
    --token "$token" \
    --expect-status 200 \
    "${E2E_ADMIN_HTTP_URL}/api/v1/config")"
  if [[ "$get_resp" == *"$llm_secret"* || "$get_resp" == *"$emb_secret"* ]]; then
    echo "Plaintext api_key leaked in GET /api/v1/config response" >&2
    return 1
  fi
  printf '%s\n' "$get_resp" | jq -e '
    .body.ok == true
    and .body.config.llm.api_key_set == true
    and .body.config.llm.api_key_preview == "sk-l...9999"
    and (.body.config.llm | has("api_key") | not)
    and .body.config.embedding.api_key_set == true
    and .body.config.embedding.api_key_preview == "sk-e...8888"
    and (.body.config.embedding | has("api_key") | not)
  ' >/dev/null

  # 3. Short-key (<= 8 chars) masking boundary -> "****"
  local short_secret="short123"
  python3 "$E2E_LIB_PY" bearer-http \
    --token "$token" \
    --method PUT \
    --expect-status 200 \
    --body "$(jq -nc --arg k "$short_secret" '{llm:{api_key:$k}}')" \
    "${E2E_ADMIN_HTTP_URL}/api/v1/config" >/dev/null

  local short_get
  short_get="$(python3 "$E2E_LIB_PY" bearer-http \
    --token "$token" \
    --expect-status 200 \
    "${E2E_ADMIN_HTTP_URL}/api/v1/config")"
  if [[ "$short_get" == *"$short_secret"* ]]; then
    echo "Short plaintext api_key leaked in GET /api/v1/config" >&2
    return 1
  fi
  printf '%s\n' "$short_get" | jq -e '
    .body.config.llm.api_key_set == true
    and .body.config.llm.api_key_preview == "****"
    and (.body.config.llm | has("api_key") | not)
  ' >/dev/null

  # 4. clear_api_key clears both keys
  python3 "$E2E_LIB_PY" bearer-http \
    --token "$token" \
    --method PUT \
    --expect-status 200 \
    --body '{"llm":{"clear_api_key":true},"embedding":{"clear_api_key":true}}' \
    "${E2E_ADMIN_HTTP_URL}/api/v1/config" >/dev/null

  python3 "$E2E_LIB_PY" bearer-http \
    --token "$token" \
    --expect-status 200 \
    "${E2E_ADMIN_HTTP_URL}/api/v1/config" \
    | jq -e '
      .body.config.llm.api_key_set == false
      and .body.config.llm.api_key_preview == ""
      and .body.config.embedding.api_key_set == false
      and .body.config.embedding.api_key_preview == ""
    ' >/dev/null

  # 5. Persisted memory-config.json preserves 0600 permissions
  e2e_assert_file_mode "$AGENT_CHANNEL_STATE_DIR/memory-config.json" 600

  # 6. Out-of-range temperature rejected with HTTP 400
  python3 "$E2E_LIB_PY" bearer-http \
    --token "$token" \
    --method PUT \
    --expect-status 400 \
    --body '{"llm":{"temperature":5.0}}' \
    "${E2E_ADMIN_HTTP_URL}/api/v1/config" \
    | jq -e '.status == 400 and .body.ok == false' >/dev/null
}

# ---------------------------------------------------------------------------
# Test Case Registration (15 cases: T2-F07-01..05, T2-F08-01..05, T2-F09-01..05)
# ---------------------------------------------------------------------------

e2e_register_test "T2-F07-01" "2" "F07" test_t2_f07_01 "mpa_project new auto-inits non-git dir and rejects nonexistent path"
e2e_register_test "T2-F07-02" "2" "F07" test_t2_f07_02 "mpa_project new rejects dirty repo without --snapshot and succeeds with --snapshot"
e2e_register_test "T2-F07-03" "2" "F07" test_t2_f07_03 "mpa_project set-leader rejects unknown ID 999 and human ID 0"
e2e_register_test "T2-F07-04" "2" "F07" test_t2_f07_04 "mpa_project delete blocked without --force while active members exist"
e2e_register_test "T2-F07-05" "2" "F07" test_t2_f07_05 "mpa_project answer invalid qid and apply nonexistent branch fail without touching ZZZ"

e2e_register_test "T2-F08-01" "2" "F08" test_t2_f08_01 "mpa_agent spawn rejects duplicate ID 1 without overwriting 0600 credentials"
e2e_register_test "T2-F08-02" "2" "F08" test_t2_f08_02 "mpa_agent fire blocked while active subagent or running host exists"
e2e_register_test "T2-F08-03" "2" "F08" test_t2_f08_03 "mpa_agent fire blocked on dirty/unpushed mpa/agent-1 and --force preserves MemOS"
e2e_register_test "T2-F08-04" "2" "F08" test_t2_f08_04 "mpa_agent hire --leader rejects second leader in same project"
e2e_register_test "T2-F08-05" "2" "F08" test_t2_f08_05 "mpa_agent status/logs/switch/restart fail cleanly for unknown ID 999"

e2e_register_test "T2-F09-01" "2" "F09" test_t2_f09_01 "Admin HTTP rejects missing/wrong/non-Bearer auth with 401 and returns CORS headers on OPTIONS"
e2e_register_test "T2-F09-02" "2" "F09" test_t2_f09_02 "POST /api/v1/projects rejects malformed JSON and 3 MiB oversized body without dropping daemon"
e2e_register_test "T2-F09-03" "2" "F09" test_t2_f09_03 "SSE and WebSocket to /api/v1/projects/ghost/events return 404 immediately without hanging"
e2e_register_test "T2-F09-04" "2" "F09" test_t2_f09_04 "WebSocket /api/v1/projects/p1/events rejects missing/wrong auth with 401 vs 101 with Bearer"
e2e_register_test "T2-F09-05" "2" "F09" test_t2_f09_05 "PUT/GET /api/v1/config masks api_key previews, supports clear_api_key, and validates bounds"

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  e2e_dispatch_registered
fi
