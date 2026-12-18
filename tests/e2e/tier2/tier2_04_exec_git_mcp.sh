#!/usr/bin/env bash
set -euo pipefail

# Tier 2 E2E tests for Milestone E3-M4:
#   - F10 (`T2-F10-01`..`T2-F10-05`): `mpa-exec` async Bash (`exec-mcp`)
#   - F11 (`T2-F11-01`..`T2-F11-05`): `hub.git` isolation & `ZZZ` merge grants
#   - F12 (`T2-F12-01`..`T2-F12-05`): Dual MCP (`mcp` + `exec-mcp`) boundary & negative cases

declare -F e2e_register_test >/dev/null || source "${BASH_SOURCE[0]%/*}/../lib/common.sh"

# ---------------------------------------------------------------------------
# Internal helpers (must never call e2e_setup_env; skip helpers called directly)
# ---------------------------------------------------------------------------

_m4_require_exec_mcp() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary unavailable"
  e2e_skip_if_missing PYTHON3 "python3 unavailable"

  local bin="${E2E_BIN_DIR:-}/agent-channel"
  local help_out="" probe_out="" probe_rc=0
  local had_e=0
  [[ $- == *e* ]] && had_e=1
  set +e
  help_out="$("$bin" --help 2>&1)"
  probe_out="$(printf '' | timeout 3 "$bin" exec-mcp 2>&1)"
  probe_rc=$?
  (( had_e )) && set -e

  if [[ "$help_out" != *"exec-mcp"* ]] || [[ "$probe_out" == *"unknown command"* ]] || (( probe_rc == 124 && ${#probe_out} == 0 )); then
    if [[ -n "${E2E_CASE_SKIP_FILE:-}" ]]; then
      printf '%s\n' "agent-channel exec-mcp not yet wired" > "$E2E_CASE_SKIP_FILE"
    fi
    if [[ "${BASH_SUBSHELL:-0}" -gt 0 ]]; then
      exit 77
    fi
    echo "[SKIP] agent-channel exec-mcp not yet wired" >&2
    return 77
  fi
}

_m4_pick_harness() {
  local h
  for h in pi dsh codex agy; do
    if e2e_probe_cmd "$h" >/dev/null 2>&1; then
      printf '%s\n' "$h"
      return 0
    fi
  done
  printf 'pi\n'
}

_m4_setup_legacy_daemon() {
  local roster="${E2E_FIXTURES_DIR}/roster.legacy.json"
  [[ -f "$roster" ]] || { echo "Missing roster fixture: $roster" >&2; return 1; }

  e2e_render_memory_config
  e2e_start_daemon \
    --roster "$roster" \
    --memory-dir "$AGENT_MEMORY_DIR"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock"

  local tok1
  tok1="$(jq -er '.["1"]' "$roster")"
  local cred1="$E2E_TMP_ROOT/cred-1.json"
  python3 - "$cred1" "$tok1" <<'PYEOF'
import json, os, sys
path, tok = sys.argv[1], sys.argv[2]
fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
with os.fdopen(fd, "w", encoding="utf-8") as fh:
    json.dump({"agent_id": "1", "token": tok}, fh)
os.chmod(path, 0o600)
PYEOF
  E2E_M4_CRED1="$cred1"
  E2E_M4_TOK1="$tok1"
}

_m4_f11_ask_human_merge() {
  local agent_id="${1:-1}"
  local prompt_text="${2:-Approve merge to origin?}"
  local cred_file="$AGENT_CHANNEL_STATE_DIR/credentials/agent-${agent_id}.json"
  if [[ ! -f "$cred_file" && -f "$AGENT_CHANNEL_STATE_DIR/credentials/${agent_id}.json" ]]; then
    cred_file="$AGENT_CHANNEL_STATE_DIR/credentials/${agent_id}.json"
  fi
  [[ -f "$cred_file" ]] || { echo "Missing credential file: $cred_file" >&2; return 1; }

  local tok req_json resp qid
  tok="$(jq -er '.token' "$cred_file")"
  req_json="$(jq -nc --arg a "$agent_id" --arg t "$tok" --arg p "$prompt_text" \
    '{op: "ask_human", agent_id: $a, token: $t, kind: "git_merge", prompt: $p}')"
  resp="$(AGENT_CHANNEL_ID="$agent_id" AGENT_CHANNEL_TOKEN="$tok" \
    "$E2E_BIN_DIR/agent-channel" --state-dir "$AGENT_CHANNEL_STATE_DIR" call "$req_json")"
  qid="$(printf '%s' "$resp" | jq -er '.question_id // .question.question_id')"
  [[ -n "$qid" ]] || { echo "ask_human did not return question_id: $resp" >&2; return 1; }
  printf '%s\n' "$qid"
}

# ---------------------------------------------------------------------------
# F10: mpa-exec Async Bash (T2-F10-01 .. T2-F10-05)
# ---------------------------------------------------------------------------

t2_f10_01_exec_unknown_job_id() {
  _m4_require_exec_mcp

  PYTHONPATH="${E2E_REPO_ROOT}/tests/e2e/lib" python3 - "$E2E_BIN_DIR/agent-channel" <<'PYEOF'
import json, sys
from e2e_lib import McpClient

bin_path = sys.argv[1]

def extract_payload(res: dict) -> dict:
    sc = res.get("structuredContent")
    if isinstance(sc, dict):
        return sc
    content = res.get("content") or []
    if content and isinstance(content[0], dict):
        text = content[0].get("text", "")
        try:
            parsed = json.loads(text)
            if isinstance(parsed, dict):
                return parsed
        except json.JSONDecodeError:
            pass
    return {}

with McpClient(bin_path, subcommand="exec-mcp", strip_channel_env=True, timeout=10.0) as client:
    client.initialize()
    for tool_name in ("bash_status", "bash_output", "bash_kill"):
        resp = client.raw_request(
            "tools/call",
            {"name": tool_name, "arguments": {"job_id": "nonexistent"}},
        )
        if "error" in resp and resp["error"] is not None:
            err = resp["error"]
            assert isinstance(err.get("code"), int), f"{tool_name}: invalid JSON-RPC error: {resp}"
        else:
            res = resp.get("result") or {}
            payload = extract_payload(res)
            assert res.get("isError") is True or payload.get("ok") is False, (
                f"{tool_name}('nonexistent') did not return structured error: {resp}"
            )

    tools = client.list_tools()
    names = {t["name"] for t in tools}
    assert names == {"bash_start", "bash_status", "bash_output", "bash_kill"}, (
        f"exec-mcp tools/list failed or mismatched after errors: {names}"
    )
PYEOF
}

t2_f10_02_exec_invalid_args_rejected() {
  _m4_require_exec_mcp

  PYTHONPATH="${E2E_REPO_ROOT}/tests/e2e/lib" python3 - "$E2E_BIN_DIR/agent-channel" "$E2E_TMP_ROOT" <<'PYEOF'
import json, os, sys
from e2e_lib import McpClient

bin_path, tmp_root = sys.argv[1], sys.argv[2]
marker0 = os.path.join(tmp_root, "should_not_exist_zero")
marker_neg = os.path.join(tmp_root, "should_not_exist_neg")

bad_cases = [
    {"command": "", "cwd": tmp_root},
    {"command": f"touch {marker0}", "timeout_sec": 0, "cwd": tmp_root},
    {"command": f"touch {marker_neg}", "timeout_sec": -5, "cwd": tmp_root},
]

with McpClient(bin_path, subcommand="exec-mcp", strip_channel_env=True, timeout=10.0) as client:
    client.initialize()
    for args in bad_cases:
        resp = client.raw_request("tools/call", {"name": "bash_start", "arguments": args})
        if "error" in resp and resp["error"] is not None:
            continue
        res = resp.get("result") or {}
        assert res.get("isError") is True, f"Invalid bash_start args {args!r} accepted: {resp}"

    assert not os.path.exists(marker0), "timeout_sec=0 spawned a child process!"
    assert not os.path.exists(marker_neg), "timeout_sec=-5 spawned a child process!"
    tools = client.list_tools()
    assert len(tools) == 4, f"Expected 4 exec-mcp tools after invalid args, got {len(tools)}"
PYEOF
}

t2_f10_03_exec_invalid_cwd() {
  _m4_require_exec_mcp

  PYTHONPATH="${E2E_REPO_ROOT}/tests/e2e/lib" python3 - "$E2E_BIN_DIR/agent-channel" "$E2E_TMP_ROOT" <<'PYEOF'
import json, os, signal, sys, time
from e2e_lib import McpClient

bin_path, tmp_root = sys.argv[1], sys.argv[2]

def extract_payload(res: dict) -> dict:
    sc = res.get("structuredContent")
    if isinstance(sc, dict):
        return sc
    content = res.get("content") or []
    if content and isinstance(content[0], dict):
        try:
            parsed = json.loads(content[0].get("text", ""))
            if isinstance(parsed, dict):
                return parsed
        except json.JSONDecodeError:
            pass
    return {}

pgid = None
try:
    with McpClient(bin_path, subcommand="exec-mcp", strip_channel_env=True, timeout=10.0) as client:
        client.initialize()
        bad_resp = client.raw_request(
            "tools/call",
            {"name": "bash_start", "arguments": {"command": "echo should_fail", "cwd": "/no/such/dir"}},
        )
        if "error" not in bad_resp or bad_resp["error"] is None:
            res = bad_resp.get("result") or {}
            assert res.get("isError") is True, f"Invalid cwd was not rejected: {bad_resp}"

        ok_res = client.call_tool("bash_start", {"command": "echo alive", "cwd": tmp_root})
        assert not ok_res.get("isError"), f"Subsequent valid bash_start failed: {ok_res}"
        data = extract_payload(ok_res)
        job_id = data.get("job_id")
        assert job_id, f"Missing job_id from valid bash_start: {ok_res}"
        if data.get("pgid"):
            pgid = int(data["pgid"])

        deadline = time.monotonic() + 10.0
        terminal = {"exited", "completed", "finished", "failed", "killed", "timed_out"}
        while time.monotonic() < deadline:
            st = client.call_tool("bash_status", {"job_id": job_id})
            st_data = extract_payload(st)
            if st_data.get("status") in terminal:
                assert st_data.get("exit_code") == 0, f"Unexpected exit_code: {st_data}"
                break
            time.sleep(0.05)
        else:
            raise AssertionError("Timed out waiting for subsequent 'echo alive' job")
finally:
    if pgid and pgid > 1:
        try:
            os.killpg(pgid, signal.SIGKILL)
        except ProcessLookupError:
            pass
PYEOF
}

t2_f10_04_exec_large_output_bounded() {
  _m4_require_exec_mcp

  PYTHONPATH="${E2E_REPO_ROOT}/tests/e2e/lib" python3 - "$E2E_BIN_DIR/agent-channel" "$E2E_TMP_ROOT" <<'PYEOF'
import json, os, signal, sys, time
from e2e_lib import McpClient

bin_path, tmp_root = sys.argv[1], sys.argv[2]
MAX_FRAME = 2 * 1024 * 1024  # 2 MiB

def extract_payload(res: dict) -> dict:
    sc = res.get("structuredContent")
    if isinstance(sc, dict):
        return sc
    content = res.get("content") or []
    if content and isinstance(content[0], dict):
        try:
            parsed = json.loads(content[0].get("text", ""))
            if isinstance(parsed, dict):
                return parsed
        except json.JSONDecodeError:
            pass
    return {}

pgid = None
try:
    with McpClient(bin_path, subcommand="exec-mcp", strip_channel_env=True, timeout=30.0) as client:
        client.initialize()
        start_res = client.call_tool(
            "bash_start",
            {"command": 'yes "line" | head -n 50000', "cwd": tmp_root},
        )
        assert not start_res.get("isError"), f"bash_start failed: {start_res}"
        start_data = extract_payload(start_res)
        job_id = start_data.get("job_id")
        assert job_id, f"Missing job_id: {start_res}"
        if start_data.get("pgid"):
            pgid = int(start_data["pgid"])

        deadline = time.monotonic() + 20.0
        terminal = {"exited", "completed", "finished", "failed", "killed", "timed_out"}
        while time.monotonic() < deadline:
            st = client.call_tool("bash_status", {"job_id": job_id})
            st_data = extract_payload(st)
            if st_data.get("status") in terminal:
                assert st_data.get("exit_code") == 0, f"Expected exit_code=0, got {st_data}"
                break
            time.sleep(0.05)
        else:
            raise AssertionError("Timed out waiting for large output command to finish")

        offset = 0
        chunks = []
        for _ in range(512):
            out_res = client.call_tool(
                "bash_output",
                {"job_id": job_id, "offset": offset, "limit": 8192},
            )
            assert not out_res.get("isError"), f"bash_output failed at offset={offset}: {out_res}"
            frame_bytes = len(json.dumps(out_res).encode("utf-8"))
            assert frame_bytes <= MAX_FRAME, f"bash_output frame exceeded 2 MiB: {frame_bytes}"
            out_data = extract_payload(out_res)
            chunk = out_data.get("output") or out_data.get("data") or out_data.get("chunk") or ""
            if isinstance(chunk, str) and chunk:
                chunks.append(chunk)
            next_off = out_data.get("next_offset")
            if next_off is None:
                next_off = offset + len(chunk.encode("utf-8"))
            eof = out_data.get("eof")
            if eof is True or (not chunk and next_off == offset):
                break
            assert next_off > offset, f"Pagination did not advance: offset={offset}, next_off={next_off}"
            offset = int(next_off)

        combined = "".join(chunks)
        assert "line\n" in combined, "Expected 'line\\n' output missing"
        assert len(combined) > 0, "Collected empty output"
        assert len(client.list_tools()) == 4
finally:
    if pgid and pgid > 1:
        try:
            os.killpg(pgid, signal.SIGKILL)
        except ProcessLookupError:
            pass
PYEOF
}

t2_f10_05_exec_orphan_cleanup_on_close() {
  _m4_require_exec_mcp

  local pgid
  pgid="$(PYTHONPATH="${E2E_REPO_ROOT}/tests/e2e/lib" python3 - "$E2E_BIN_DIR/agent-channel" "$E2E_TMP_ROOT" <<'PYEOF'
import json, os, signal, subprocess, sys, time
from e2e_lib import McpClient, pgid_alive

bin_path, tmp_root = sys.argv[1], sys.argv[2]

def extract_payload(res: dict) -> dict:
    sc = res.get("structuredContent")
    if isinstance(sc, dict):
        return sc
    content = res.get("content") or []
    if content and isinstance(content[0], dict):
        try:
            parsed = json.loads(content[0].get("text", ""))
            if isinstance(parsed, dict):
                return parsed
        except json.JSONDecodeError:
            pass
    return {}

pgid = None
client = McpClient(bin_path, subcommand="exec-mcp", strip_channel_env=True, timeout=10.0)
try:
    client.initialize()
    res = client.call_tool("bash_start", {"command": "sleep 60", "cwd": tmp_root})
    assert not res.get("isError"), f"bash_start sleep 60 failed: {res}"
    data = extract_payload(res)
    pgid = int(data["pgid"])
    assert pgid > 1, f"Expected pgid > 1, got {pgid}"
    assert pgid_alive(pgid), f"Expected sleep 60 pgid={pgid} to be alive immediately after start"

    # Close exec-mcp stdin and allow parent to exit / clean up child PGID
    if client.proc.stdin and not client.proc.stdin.closed:
        client.proc.stdin.close()
    try:
        client.proc.wait(timeout=3.0)
    except subprocess.TimeoutExpired:
        client.proc.terminate()
        try:
            client.proc.wait(timeout=2.0)
        except subprocess.TimeoutExpired:
            client.proc.kill()
            client.proc.wait(timeout=1.0)
    print(pgid)
except Exception:
    if pgid and pgid > 1:
        try:
            os.killpg(pgid, signal.SIGKILL)
        except ProcessLookupError:
            pass
    raise
finally:
    client.close()
PYEOF
)"
  [[ "$pgid" =~ ^[0-9]+$ && "$pgid" -gt 1 ]] || { echo "Invalid pgid returned: '$pgid'" >&2; return 1; }
  e2e_track_pgid "$pgid" "$pgid"

  local pgid_out rc=0
  local had_e=0
  [[ $- == *e* ]] && had_e=1
  set +e
  pgid_out="$(python3 "$E2E_LIB_PY" pgid-check --pgid "$pgid" --wait-gone 5)"
  rc=$?
  (( had_e )) && set -e
  if (( rc != 0 )); then
    kill -KILL -- -"$pgid" 2>/dev/null || true
    echo "Orphan PGID $pgid survived exec-mcp close: $pgid_out" >&2
    return 1
  fi
}

# ---------------------------------------------------------------------------
# F11: hub.git Isolation & ZZZ Merge Grants (T2-F11-01 .. T2-F11-05)
# ---------------------------------------------------------------------------

t2_f11_01_apply_blocked_without_grant() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary unavailable"
  e2e_skip_if_missing MPA_PROJECT "mpa_project binary unavailable"
  e2e_skip_if_missing MPA_AGENT "mpa_agent binary unavailable"
  e2e_skip_if_missing GIT "git unavailable"
  e2e_skip_if_missing JQ "jq unavailable"

  unset MPA_DATA_DIR
  export MPA_HOST_MODE=off
  e2e_render_memory_config
  e2e_start_daemon --memory-dir "$AGENT_MEMORY_DIR"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock"

  local zzz="$E2E_REPOS_DIR/zzz_f11_01"
  e2e_init_git_repo "$zzz" clean 1
  local orig_head
  orig_head="$(git -C "$zzz" rev-parse HEAD)"

  local harness
  harness="$(_m4_pick_harness)"
  "$E2E_BIN_DIR/mpa_project" new --name p1 --location "$zzz"
  "$E2E_BIN_DIR/mpa_agent" spawn --name leader1 --id 1
  "$E2E_BIN_DIR/mpa_agent" hire --harness "$harness" --id 1 --project p1 --leader

  local ws1="$XDG_DATA_HOME/my-power-agent/workspaces/p1/agents/1"
  [[ -d "$ws1/.git" ]] || { echo "Missing agent worktree: $ws1" >&2; return 1; }
  printf 'unapproved-change\n' > "$ws1/unapproved.txt"
  git -C "$ws1" add unapproved.txt
  git -C "$ws1" -c user.name="E2E Tester" -c user.email="e2e@example.local" -c commit.gpgsign=false commit -q -m "feat: unapproved commit"
  git -C "$ws1" push -q origin mpa/agent-1

  local apply_out="" apply_rc=0
  set +e
  apply_out="$("$E2E_BIN_DIR/mpa_project" apply --name p1 --branch mpa/agent-1 2>&1)"
  apply_rc=$?
  set -e
  if (( apply_rc == 0 )); then
    echo "Expected mpa_project apply without grant to fail, but exited 0: $apply_out" >&2
    return 1
  fi

  e2e_assert_eq "$(git -C "$zzz" rev-parse HEAD)" "$orig_head" "ZZZ HEAD must remain unchanged"
  e2e_assert_eq "$(git -C "$zzz" status --porcelain)" "" "ZZZ working tree must remain clean"
  [[ ! -e "$zzz/unapproved.txt" ]] || { echo "ZZZ unexpectedly received unapproved.txt" >&2; return 1; }
}

t2_f11_02_grant_git_once_unbound() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary unavailable"
  e2e_skip_if_missing MPA_PROJECT "mpa_project binary unavailable"
  e2e_skip_if_missing MPA_AGENT "mpa_agent binary unavailable"
  e2e_skip_if_missing GIT "git unavailable"
  e2e_skip_if_missing JQ "jq unavailable"

  unset MPA_DATA_DIR
  export MPA_HOST_MODE=off
  e2e_render_memory_config
  e2e_start_daemon --memory-dir "$AGENT_MEMORY_DIR"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock"

  local zzz="$E2E_REPOS_DIR/zzz_f11_02"
  e2e_init_git_repo "$zzz" clean 1

  local harness
  harness="$(_m4_pick_harness)"
  "$E2E_BIN_DIR/mpa_project" new --name p1 --location "$zzz"
  "$E2E_BIN_DIR/mpa_agent" spawn --name leader1 --id 1
  "$E2E_BIN_DIR/mpa_agent" hire --harness "$harness" --id 1 --project p1 --leader

  local ws1="$XDG_DATA_HOME/my-power-agent/workspaces/p1/agents/1"
  printf 'first-approved\n' > "$ws1/once_1.txt"
  git -C "$ws1" add once_1.txt
  git -C "$ws1" -c user.name="E2E Tester" -c user.email="e2e@example.local" -c commit.gpgsign=false commit -q -m "feat: first commit"
  git -C "$ws1" push -q origin mpa/agent-1

  local qid
  qid="$(_m4_f11_ask_human_merge 1 "Approve single merge of mpa/agent-1?")"
  "$E2E_BIN_DIR/mpa_project" answer --name p1 --qid "$qid" "approved once" --grant-git-once
  git -C "$zzz" checkout -q -b unrelated
  e2e_assert_unbound_apply_rejected "$zzz" p1 mpa/agent-1
  [[ ! -e "$zzz/once_1.txt" ]] || return 1
  "$E2E_BIN_DIR/mpa_project" --json status --name p1 | jq -e '.git_grants | length == 1 and .[0].used == false' >/dev/null

  # The generic answer cannot approve this exact target. Review, approve
  # and execute separately, then prove replay does not write another reflog.
  local review op digest source receipt retry blocked
  local -a apply=("$E2E_BIN_DIR/mpa_project" --json apply --name p1)
  source="$(git -C "$ws1" rev-parse HEAD)"
  review="$("${apply[@]}" --branch mpa/agent-1 --target-ref refs/heads/delivery/f11 --request-id f11-02)"
  jq -e --arg src "$source" '.state == "pending" and .binding.source_commit == $src and
    .binding.operation == "create_branch" and .binding.expected_old == null' <<<"$review" >/dev/null
  op="$(jq -er '.operation_id' <<<"$review")"
  digest="$(jq -er '.digest' <<<"$review")"
  if blocked="$("${apply[@]}" --operation-id "$op" --execute 2>&1)"; then
    echo "generic answer incorrectly approved a target" >&2
    return 1
  fi
  e2e_assert_contains "$blocked" "git_grant_required" "require explicit operation approval"
  "${apply[@]}" --operation-id "$op" --approve "$digest" | jq -e '.state=="approved"' >/dev/null
  receipt="$("${apply[@]}" --operation-id "$op" --execute)"
  retry="$("${apply[@]}" --operation-id "$op" --execute)"
  e2e_assert_eq "$retry" "$receipt" "repeat must return the same receipt"
  jq -e --arg src "$source" '.state=="applied" and .receipt.commit==$src' <<<"$receipt" >/dev/null
  e2e_assert_eq "$(git -C "$zzz" rev-parse refs/heads/delivery/f11)" "$source" "exact delivery"
  e2e_assert_eq "$(git -C "$zzz" reflog show --format=%gs refs/heads/delivery/f11)" "mpa:$op" "single write"
  e2e_assert_eq "$(git -C "$zzz" branch --show-current)" "unrelated" "checkout unchanged"
  [[ ! -e "$zzz/once_1.txt" ]] || return 1

  local head_after_first
  head_after_first="$(git -C "$zzz" rev-parse HEAD)"

  printf 'second-unapproved\n' > "$ws1/once_2.txt"
  git -C "$ws1" add once_2.txt
  git -C "$ws1" -c user.name="E2E Tester" -c user.email="e2e@example.local" -c commit.gpgsign=false commit -q -m "feat: second commit without new grant"
  git -C "$ws1" push -q origin mpa/agent-1

  local apply2_out="" apply2_rc=0
  set +e
  apply2_out="$("$E2E_BIN_DIR/mpa_project" apply --name p1 --branch mpa/agent-1 2>&1)"
  apply2_rc=$?
  set -e
  if (( apply2_rc == 0 )); then
    echo "Expected second apply after --grant-git-once to fail, got rc=0: $apply2_out" >&2
    return 1
  fi

  e2e_assert_eq "$(git -C "$zzz" rev-parse HEAD)" "$head_after_first" "ZZZ HEAD changed without second grant"
  [[ ! -e "$zzz/once_2.txt" ]] || { echo "ZZZ unexpectedly received once_2.txt" >&2; return 1; }
}

t2_f11_03_grant_git_branch_scoped() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary unavailable"
  e2e_skip_if_missing MPA_PROJECT "mpa_project binary unavailable"
  e2e_skip_if_missing MPA_AGENT "mpa_agent binary unavailable"
  e2e_skip_if_missing GIT "git unavailable"
  e2e_skip_if_missing JQ "jq unavailable"

  unset MPA_DATA_DIR
  export MPA_HOST_MODE=off
  e2e_render_memory_config
  e2e_start_daemon --memory-dir "$AGENT_MEMORY_DIR"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock"

  local zzz="$E2E_REPOS_DIR/zzz_f11_03"
  e2e_init_git_repo "$zzz" clean 1
  local orig_head
  orig_head="$(git -C "$zzz" rev-parse HEAD)"

  local harness
  harness="$(_m4_pick_harness)"
  "$E2E_BIN_DIR/mpa_project" new --name p1 --location "$zzz"
  "$E2E_BIN_DIR/mpa_agent" spawn --name leader1 --id 1
  "$E2E_BIN_DIR/mpa_agent" spawn --name peer2 --id 2
  "$E2E_BIN_DIR/mpa_agent" hire --harness "$harness" --id 1 --project p1 --leader
  "$E2E_BIN_DIR/mpa_agent" hire --harness "$harness" --id 2 --project p1

  local ws2="$XDG_DATA_HOME/my-power-agent/workspaces/p1/agents/2"
  printf 'peer2-change\n' > "$ws2/from_agent2.txt"
  git -C "$ws2" add from_agent2.txt
  git -C "$ws2" -c user.name="E2E Tester" -c user.email="e2e@example.local" -c commit.gpgsign=false commit -q -m "feat: agent 2 branch change"
  git -C "$ws2" push -q origin mpa/agent-2

  local qid
  qid="$(_m4_f11_ask_human_merge 1 "Approve branch mpa/agent-1 only?")"
  "$E2E_BIN_DIR/mpa_project" answer --name p1 --qid "$qid" "branch 1 only" --grant-git-branch mpa/agent-1

  local apply_out="" apply_rc=0
  set +e
  apply_out="$("$E2E_BIN_DIR/mpa_project" apply --name p1 --branch mpa/agent-2 2>&1)"
  apply_rc=$?
  set -e
  if (( apply_rc == 0 )); then
    echo "Expected apply --branch mpa/agent-2 to be rejected under mpa/agent-1 grant: $apply_out" >&2
    return 1
  fi

  e2e_assert_eq "$(git -C "$zzz" rev-parse HEAD)" "$orig_head" "ZZZ HEAD modified by wrong branch"
  [[ ! -e "$zzz/from_agent2.txt" ]] || { echo "ZZZ unexpectedly received from_agent2.txt" >&2; return 1; }
}

t2_f11_04_merge_conflict_leaves_zzz_clean() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary unavailable"
  e2e_skip_if_missing MPA_PROJECT "mpa_project binary unavailable"
  e2e_skip_if_missing MPA_AGENT "mpa_agent binary unavailable"
  e2e_skip_if_missing GIT "git unavailable"
  e2e_skip_if_missing JQ "jq unavailable"

  unset MPA_DATA_DIR
  export MPA_HOST_MODE=off
  e2e_render_memory_config
  e2e_start_daemon --memory-dir "$AGENT_MEMORY_DIR"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock"

  local zzz="$E2E_REPOS_DIR/zzz_f11_04"
  e2e_init_git_repo "$zzz" clean 1

  local harness
  harness="$(_m4_pick_harness)"
  "$E2E_BIN_DIR/mpa_project" new --name p1 --location "$zzz"
  "$E2E_BIN_DIR/mpa_agent" spawn --name leader1 --id 1
  "$E2E_BIN_DIR/mpa_agent" hire --harness "$harness" --id 1 --project p1 --leader

  local ws1="$XDG_DATA_HOME/my-power-agent/workspaces/p1/agents/1"
  python3 - "$ws1/README.md" "AGENT-1 CONFLICT LINE 1" <<'PYEOF'
import pathlib, sys
p = pathlib.Path(sys.argv[1])
lines = p.read_text(encoding="utf-8").splitlines(keepends=True)
lines[0] = sys.argv[2] + "\n"
p.write_text("".join(lines), encoding="utf-8")
PYEOF
  git -C "$ws1" add README.md
  git -C "$ws1" -c user.name="E2E Tester" -c user.email="e2e@example.local" -c commit.gpgsign=false commit -q -m "feat: conflicting line 1 in agent-1"
  git -C "$ws1" push -q origin mpa/agent-1

  python3 - "$zzz/README.md" "ZZZ CONFLICT LINE 1" <<'PYEOF'
import pathlib, sys
p = pathlib.Path(sys.argv[1])
lines = p.read_text(encoding="utf-8").splitlines(keepends=True)
lines[0] = sys.argv[2] + "\n"
p.write_text("".join(lines), encoding="utf-8")
PYEOF
  git -C "$zzz" add README.md
  git -C "$zzz" -c user.name="E2E Tester" -c user.email="e2e@example.local" -c commit.gpgsign=false commit -q -m "chore: conflicting line 1 in ZZZ"

  local zzz_head readme_before
  zzz_head="$(git -C "$zzz" rev-parse HEAD)"
  readme_before="$(cat "$zzz/README.md")"

  local qid
  qid="$(_m4_f11_ask_human_merge 1 "Approve merge of conflicting branch?")"
  "$E2E_BIN_DIR/mpa_project" answer --name p1 --qid "$qid" "approved" --grant-git-once

  local apply_out="" apply_rc=0
  set +e
  apply_out="$("$E2E_BIN_DIR/mpa_project" apply --name p1 --branch mpa/agent-1 2>&1)"
  apply_rc=$?
  set -e
  if (( apply_rc == 0 )); then
    echo "Expected conflicting apply to fail, got rc=0: $apply_out" >&2
    return 1
  fi

  if git -C "$zzz" rev-parse -q --verify MERGE_HEAD >/dev/null 2>&1; then
    echo "MERGE_HEAD left behind in ZZZ after failed conflicting apply!" >&2
    return 1
  fi
  e2e_assert_eq "$(git -C "$zzz" status --porcelain)" "" "ZZZ must not be left half-merged"
  e2e_assert_eq "$(git -C "$zzz" rev-parse HEAD)" "$zzz_head" "ZZZ HEAD must be unchanged"
  e2e_assert_eq "$(cat "$zzz/README.md")" "$readme_before" "ZZZ README.md must remain intact"
}

t2_f11_05_external_remote_isolated_from_agents() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary unavailable"
  e2e_skip_if_missing MPA_PROJECT "mpa_project binary unavailable"
  e2e_skip_if_missing MPA_AGENT "mpa_agent binary unavailable"
  e2e_skip_if_missing GIT "git unavailable"

  unset MPA_DATA_DIR
  export MPA_HOST_MODE=off
  e2e_render_memory_config
  e2e_start_daemon --memory-dir "$AGENT_MEMORY_DIR"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock"

  local bare_ext="$E2E_REPOS_DIR/bare_ext.git"
  git init --bare -q -b main "$bare_ext"

  local zzz="$E2E_REPOS_DIR/zzz_f11_05"
  e2e_init_git_repo "$zzz" clean 1
  git -C "$zzz" remote add ext "$bare_ext"
  git -C "$zzz" push -q ext main

  local ext_head_before
  ext_head_before="$(git --git-dir="$bare_ext" rev-parse refs/heads/main)"

  local harness
  harness="$(_m4_pick_harness)"
  "$E2E_BIN_DIR/mpa_project" new --name p1 --location "$zzz"
  "$E2E_BIN_DIR/mpa_agent" spawn --name leader1 --id 1
  "$E2E_BIN_DIR/mpa_agent" hire --harness "$harness" --id 1 --project p1 --leader

  local hub_git="$XDG_DATA_HOME/my-power-agent/workspaces/p1/hub.git"
  local ws1="$XDG_DATA_HOME/my-power-agent/workspaces/p1/agents/1"
  [[ -d "$hub_git" && -d "$ws1/.git" ]] || { echo "Missing hub.git or agent worktree" >&2; return 1; }

  local ws1_origin resolved_origin resolved_hub
  ws1_origin="$(git -C "$ws1" remote get-url origin)"
  resolved_origin="$(readlink -f "$ws1_origin")"
  resolved_hub="$(readlink -f "$hub_git")"
  e2e_assert_eq "$resolved_origin" "$resolved_hub" "Agent worktree origin must point strictly to hub.git"
  e2e_assert_eq "$(git -C "$ws1" remote | tr '\n' ' ' | sed 's/[[:space:]]*$//')" "origin" "Agent worktree must have only origin remote"

  local hub_remotes
  hub_remotes="$(git --git-dir="$hub_git" remote -v || true)"
  if [[ "$hub_remotes" == *"bare_ext.git"* ]]; then
    echo "hub.git unexpectedly inherited bare_ext.git remote: $hub_remotes" >&2
    return 1
  fi

  printf 'isolated-agent-push\n' > "$ws1/isolated.txt"
  git -C "$ws1" add isolated.txt
  git -C "$ws1" -c user.name="E2E Tester" -c user.email="e2e@example.local" -c commit.gpgsign=false commit -q -m "feat: push only to hub.git"
  git -C "$ws1" push -q origin mpa/agent-1

  # Attempting to push to external remote name 'ext' from agent worktree must fail
  local push_rc=0
  set +e
  git -C "$ws1" push -q ext mpa/agent-1 >/dev/null 2>&1
  push_rc=$?
  set -e
  if (( push_rc == 0 )); then
    echo "Expected push to 'ext' from agent worktree to fail" >&2
    return 1
  fi

  e2e_assert_eq "$(git --git-dir="$bare_ext" rev-parse refs/heads/main)" "$ext_head_before" "bare_ext.git main ref must remain untouched"
  if git --git-dir="$bare_ext" rev-parse --verify refs/heads/mpa/agent-1 >/dev/null 2>&1; then
    echo "bare_ext.git unexpectedly received mpa/agent-1 branch" >&2
    return 1
  fi
}

# ---------------------------------------------------------------------------
# F12: Dual MCP (`mcp` + `exec-mcp`) (T2-F12-01 .. T2-F12-05)
# ---------------------------------------------------------------------------

t2_f12_01_exec_mcp_refuses_captain_tools() {
  _m4_require_exec_mcp

  PYTHONPATH="${E2E_REPO_ROOT}/tests/e2e/lib" python3 - "$E2E_BIN_DIR/agent-channel" <<'PYEOF'
import sys
from e2e_lib import McpClient

bin_path = sys.argv[1]
expected_tools = {"bash_start", "bash_status", "bash_output", "bash_kill"}
forbidden_tools = ("whoami", "send", "memory_add", "subagent_spawn")

with McpClient(bin_path, subcommand="exec-mcp", strip_channel_env=True, timeout=10.0) as client:
    client.initialize()
    tools = client.list_tools()
    names = {t["name"] for t in tools}
    assert names == expected_tools, f"exec-mcp tools mismatch: expected {expected_tools}, got {names}"

    for tool_name in forbidden_tools:
        resp = client.raw_request("tools/call", {"name": tool_name, "arguments": {}})
        if "error" in resp and resp["error"] is not None:
            assert resp["error"].get("code") in (-32602, -32601), f"Unexpected error code for {tool_name}: {resp}"
        else:
            res = resp.get("result") or {}
            assert res.get("isError") is True, f"exec-mcp unexpectedly allowed Captain tool {tool_name}: {resp}"

    assert {t["name"] for t in client.list_tools()} == expected_tools
PYEOF
}

t2_f12_02_mcp_invalid_json_and_params() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary unavailable"
  e2e_skip_if_missing PYTHON3 "python3 unavailable"
  e2e_skip_if_missing JQ "jq unavailable"

  _m4_setup_legacy_daemon

  python3 - "$E2E_BIN_DIR/agent-channel" "$AGENT_CHANNEL_STATE_DIR" "$E2E_M4_CRED1" <<'PYEOF'
import json, os, subprocess, sys

bin_path, state_dir, cred_file = sys.argv[1], sys.argv[2], sys.argv[3]
env = os.environ.copy()
for k in ("AGENT_CHANNEL_ID", "AGENT_CHANNEL_TOKEN"):
    env.pop(k, None)
env["AGENT_CHANNEL_STATE_DIR"] = state_dir
env["AGENT_CHANNEL_CREDENTIALS_FILE"] = cred_file

proc = subprocess.Popen(
    [bin_path, "--state-dir", state_dir, "mcp"],
    stdin=subprocess.PIPE,
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
    text=True,
    bufsize=1,
    env=env,
)
try:
    assert proc.stdin is not None and proc.stdout is not None

    def send_and_recv(line: str) -> dict:
        proc.stdin.write(line + "\n")
        proc.stdin.flush()
        raw = proc.stdout.readline()
        assert raw, f"MCP exited early (rc={proc.poll()}, stderr={proc.stderr.read() if proc.stderr else ''})"
        return json.loads(raw)

    # 1. Invalid JSON -> id=None, -32700 Parse error, server stays alive
    msg1 = send_and_recv("not-json")
    assert msg1.get("id") is None, f"Expected id=None on parse error, got {msg1}"
    assert msg1["error"]["code"] == -32700, f"Expected -32700 Parse error, got {msg1}"
    assert "Parse error" in msg1["error"]["message"], f"Unexpected parse error message: {msg1}"

    # 2. Initialize + notifications/initialized on same live process
    msg2 = send_and_recv(json.dumps({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "t2", "version": "1"}},
    }))
    assert msg2.get("id") == 1 and "result" in msg2, f"initialize failed after parse error: {msg2}"
    proc.stdin.write(json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}) + "\n")
    proc.stdin.flush()

    # 3. Unknown method -> -32601 Method not found
    msg3 = send_and_recv(json.dumps({"jsonrpc": "2.0", "id": 2, "method": "no/such/method", "params": {}}))
    assert msg3.get("id") == 2 and msg3["error"]["code"] == -32601, f"Expected -32601, got {msg3}"

    # 4. Unexpected argument to whoami -> -32602
    msg4 = send_and_recv(json.dumps({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": {"name": "whoami", "arguments": {"agent_id": "2"}},
    }))
    assert msg4.get("id") == 3 and msg4["error"]["code"] == -32602, f"Expected -32602, got {msg4}"

    # 5. Valid whoami -> proves MCP loop remained alive and healthy
    msg5 = send_and_recv(json.dumps({
        "jsonrpc": "2.0",
        "id": 4,
        "method": "tools/call",
        "params": {"name": "whoami", "arguments": {}},
    }))
    assert msg5.get("id") == 4, f"Unexpected id: {msg5}"
    res5 = msg5["result"]
    assert res5["isError"] is False, f"whoami failed: {res5}"
    assert res5["structuredContent"]["agent_id"] == "1", f"Unexpected agent_id: {res5}"

    proc.stdin.close()
    rc = proc.wait(timeout=5)
    assert rc == 0, f"Expected clean exit 0 on EOF, got {rc}"
finally:
    if proc.poll() is None:
        proc.kill()
        proc.wait(timeout=2)
PYEOF
}

t2_f12_03_mcp_protocol_version_negotiation() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary unavailable"
  e2e_skip_if_missing PYTHON3 "python3 unavailable"
  e2e_skip_if_missing JQ "jq unavailable"

  _m4_setup_legacy_daemon

  PYTHONPATH="${E2E_REPO_ROOT}/tests/e2e/lib" python3 - "$E2E_BIN_DIR/agent-channel" "$AGENT_CHANNEL_STATE_DIR" "$E2E_M4_CRED1" <<'PYEOF'
import sys
from e2e_lib import McpClient

bin_path, state_dir, cred_file = sys.argv[1], sys.argv[2], sys.argv[3]

with McpClient(
    bin_path,
    subcommand="mcp",
    state_dir=state_dir,
    cred_file=cred_file,
    protocol_version="1999-01-01",
    timeout=10.0,
) as client:
    init = client.initialize()
    assert init.get("protocolVersion") == "2025-11-25", (
        f"Expected negotiated protocolVersion '2025-11-25', got {init}"
    )
    res = client.call_tool("whoami", {})
    assert res.get("isError") is False, f"whoami failed after version negotiation: {res}"
    assert res.get("structuredContent", {}).get("agent_id") == "1", f"Unexpected whoami result: {res}"
PYEOF
}

t2_f12_04_mcp_missing_and_invalid_credentials() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary unavailable"
  e2e_skip_if_missing PYTHON3 "python3 unavailable"
  e2e_skip_if_missing JQ "jq unavailable"

  _m4_setup_legacy_daemon

  local cred_bad_mode="$E2E_TMP_ROOT/cred-bad-mode.json"
  local cred_999="$E2E_TMP_ROOT/cred-999.json"
  local cred_wrong_tok="$E2E_TMP_ROOT/cred-wrong-tok.json"

  cp "$E2E_M4_CRED1" "$cred_bad_mode"
  chmod 0644 "$cred_bad_mode"

  python3 - "$cred_999" "$cred_wrong_tok" <<'PYEOF'
import json, os, sys
p999, pwrong = sys.argv[1], sys.argv[2]
for path, aid, tok in (
    (p999, "999", "e2e_tok_agent_999_unknown_000000000000000000000000000001"),
    (pwrong, "1", "e2e_tok_wrong_00000000000000000000000000000000000000000001"),
):
    fd = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w", encoding="utf-8") as fh:
        json.dump({"agent_id": aid, "token": tok}, fh)
    os.chmod(path, 0o600)
PYEOF

  PYTHONPATH="${E2E_REPO_ROOT}/tests/e2e/lib" python3 - \
    "$E2E_BIN_DIR/agent-channel" \
    "$AGENT_CHANNEL_STATE_DIR" \
    "$E2E_TMP_ROOT/nonexistent-cred.json" \
    "$cred_bad_mode" \
    "$cred_999" \
    "$cred_wrong_tok" \
    "$E2E_M4_TOK1" <<'PYEOF'
import json, os, subprocess, sys
from e2e_lib import McpClient

bin_path, state_dir, cred_missing, cred_bad_mode, cred_999, cred_wrong, real_tok1 = sys.argv[1:8]

def check_no_leak(obj: object) -> None:
    text = json.dumps(obj)
    assert real_tok1 not in text, "Leaked valid token in error response!"
    assert "e2e_tok_agent_2" not in text and "e2e_tok_agent_3" not in text, "Leaked peer token!"

# (a) Missing AGENT_CHANNEL_* credentials -> missing_agent_channel_credentials
clean_env = os.environ.copy()
for k in ("AGENT_CHANNEL_ID", "AGENT_CHANNEL_TOKEN", "AGENT_CHANNEL_CREDENTIALS_FILE"):
    clean_env.pop(k, None)

# Ensure parent env passed to McpClient has no credential vars
for k in ("AGENT_CHANNEL_ID", "AGENT_CHANNEL_TOKEN", "AGENT_CHANNEL_CREDENTIALS_FILE"):
    os.environ.pop(k, None)

with McpClient(bin_path, subcommand="mcp", state_dir=state_dir, timeout=10.0) as client:
    client.initialize()
    for tool_name, args in (
        ("whoami", {}),
        ("send", {"to": "2", "request_id": "t2-f12-04-missing", "payload": {"msg": "hi"}}),
    ):
        res = client.call_tool(tool_name, args)
        assert res.get("isError") is True, f"{tool_name} should error when creds missing: {res}"
        sc = res.get("structuredContent", {})
        assert sc.get("ok") is False and sc.get("error") == "missing_agent_channel_credentials", (
            f"Unexpected error for missing creds on {tool_name}: {res}"
        )
        check_no_leak(res)

# (b) Missing credentials file path & 0644 permissions -> non-zero startup exit
for bad_path in (cred_missing, cred_bad_mode):
    env = clean_env.copy()
    env["AGENT_CHANNEL_STATE_DIR"] = state_dir
    env["AGENT_CHANNEL_CREDENTIALS_FILE"] = bad_path
    proc = subprocess.run(
        [bin_path, "--state-dir", state_dir, "mcp"],
        input="",
        text=True,
        capture_output=True,
        env=env,
        timeout=5.0,
    )
    assert proc.returncode != 0, f"Expected non-zero exit for {bad_path}, got 0"
    check_no_leak(proc.stdout + proc.stderr)

# (c) Nonexistent agent "999" and wrong token for "1" -> unauthorized
for bad_cred in (cred_999, cred_wrong):
    with McpClient(bin_path, subcommand="mcp", state_dir=state_dir, cred_file=bad_cred, timeout=10.0) as client:
        client.initialize()
        for tool_name, args in (
            ("whoami", {}),
            ("send", {"to": "2", "request_id": "t2-f12-04-unauth", "payload": {"msg": "hi"}}),
        ):
            res = client.call_tool(tool_name, args)
            assert res.get("isError") is True, f"{tool_name} should fail auth for {bad_cred}: {res}"
            sc = res.get("structuredContent", {})
            assert sc.get("ok") is False and sc.get("error") == "unauthorized", (
                f"Expected unauthorized for {bad_cred} on {tool_name}: {res}"
            )
            check_no_leak(res)
PYEOF
}

t2_f12_05_mcp_oversized_payload_and_recovery() {
  e2e_skip_if_missing AGENT_CHANNEL "agent-channel binary unavailable"
  e2e_skip_if_missing PYTHON3 "python3 unavailable"
  e2e_skip_if_missing JQ "jq unavailable"

  _m4_setup_legacy_daemon

  # (a) Oversized UDS frame via kb_upsert (stdin <= 65536, UDS payload > 65536) -> frame_too_large, stays alive
  # (b) Oversized stdin frame (> 65536) -> id=None, -32600 "Request too large", clean exit 0
  python3 - "$E2E_BIN_DIR/agent-channel" "$AGENT_CHANNEL_STATE_DIR" "$E2E_M4_CRED1" <<'PYEOF'
import json, os, subprocess, sys

bin_path, state_dir, cred_file = sys.argv[1], sys.argv[2], sys.argv[3]
env = os.environ.copy()
for k in ("AGENT_CHANNEL_ID", "AGENT_CHANNEL_TOKEN"):
    env.pop(k, None)
env["AGENT_CHANNEL_STATE_DIR"] = state_dir
env["AGENT_CHANNEL_CREDENTIALS_FILE"] = cred_file

# Part (a)
proc = subprocess.Popen(
    [bin_path, "--state-dir", state_dir, "mcp"],
    stdin=subprocess.PIPE,
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
    text=True,
    bufsize=1,
    env=env,
)
try:
    assert proc.stdin is not None and proc.stdout is not None

    def send_compact(obj: dict) -> dict:
        line = json.dumps(obj, separators=(",", ":")) + "\n"
        proc.stdin.write(line)
        proc.stdin.flush()
        raw = proc.stdout.readline()
        assert raw, f"MCP exited prematurely (rc={proc.poll()}, stderr={proc.stderr.read() if proc.stderr else ''})"
        return json.loads(raw)

    init_resp = send_compact({
        "jsonrpc": "2.0",
        "id": 1,
        "method": "initialize",
        "params": {"protocolVersion": "2025-11-25", "capabilities": {}, "clientInfo": {"name": "t2", "version": "1"}},
    })
    assert "result" in init_resp
    proc.stdin.write(json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}, separators=(",", ":")) + "\n")
    proc.stdin.flush()

    big_req = {
        "jsonrpc": "2.0",
        "id": 2,
        "method": "tools/call",
        "params": {"name": "kb_upsert", "arguments": {"title": "t", "content": "a" * 65418}},
    }
    raw_len = len((json.dumps(big_req, separators=(",", ":")) + "\n").encode("utf-8"))
    assert raw_len <= 65536, f"Expected stdin line <= 65536, got {raw_len}"
    kb_resp = send_compact(big_req)
    kb_res = kb_resp.get("result") or {}
    assert kb_res.get("isError") is True, f"Expected isError=True for oversized UDS frame: {kb_resp}"
    assert kb_res.get("structuredContent", {}).get("error") == "frame_too_large", (
        f"Expected frame_too_large, got {kb_resp}"
    )

    # Same MCP process must stay alive and serve subsequent whoami
    who_resp = send_compact({
        "jsonrpc": "2.0",
        "id": 3,
        "method": "tools/call",
        "params": {"name": "whoami", "arguments": {}},
    })
    who_res = who_resp["result"]
    assert who_res["isError"] is False and who_res["structuredContent"]["agent_id"] == "1", (
        f"Subsequent whoami on same MCP process failed: {who_resp}"
    )
    proc.stdin.close()
    assert proc.wait(timeout=5) == 0
finally:
    if proc.poll() is None:
        proc.kill()
        proc.wait(timeout=2)

# Part (b) raw > 64 KiB stdin frame -> id=None, -32600 "Request too large", clean exit 0
proc2 = subprocess.Popen(
    [bin_path, "--state-dir", state_dir, "mcp"],
    stdin=subprocess.PIPE,
    stdout=subprocess.PIPE,
    stderr=subprocess.PIPE,
    text=True,
    bufsize=1,
    env=env,
)
try:
    assert proc2.stdin is not None and proc2.stdout is not None
    huge_line = json.dumps({
        "jsonrpc": "2.0",
        "id": 10,
        "method": "initialize",
        "params": {"protocolVersion": "2025-11-25", "pad": "x" * 70000},
    }, separators=(",", ":")) + "\n"
    assert len(huge_line.encode("utf-8")) > 65536
    proc2.stdin.write(huge_line)
    proc2.stdin.flush()
    out_line = proc2.stdout.readline()
    assert out_line, "Expected JSON-RPC error line for >64 KiB stdin frame"
    err_msg = json.loads(out_line)
    assert err_msg.get("id") is None, f"Expected id=None, got {err_msg}"
    assert err_msg["error"]["code"] == -32600, f"Expected -32600, got {err_msg}"
    assert err_msg["error"]["message"] == "Request too large", f"Unexpected message: {err_msg}"
    proc2.stdin.close()
    rc2 = proc2.wait(timeout=5)
    assert rc2 == 0, f"Expected clean exit 0 after Request too large, got {rc2}"
finally:
    if proc2.poll() is None:
        proc2.kill()
        proc2.wait(timeout=2)
PYEOF

  # Verify daemon and subsequent fresh mcp-call still work cleanly
  local follow_out
  follow_out="$(python3 "$E2E_LIB_PY" mcp-call \
    --bin "$E2E_BIN_DIR/agent-channel" \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred-file "$E2E_M4_CRED1" \
    --tool whoami \
    --args '{}')"
  e2e_assert_eq "$(printf '%s' "$follow_out" | jq -er '.result.structuredContent.agent_id')" "1" \
    "Subsequent whoami via e2e_lib.py failed after oversized frame"
}

# ---------------------------------------------------------------------------
# Registration (15 cases: T2-F10-01..05, T2-F11-01..05, T2-F12-01..05)
# ---------------------------------------------------------------------------

e2e_register_test "T2-F10-01" "2" "F10" t2_f10_01_exec_unknown_job_id \
  "exec-mcp bash_status/output/kill reject unknown job_id without crashing"
e2e_register_test "T2-F10-02" "2" "F10" t2_f10_02_exec_invalid_args_rejected \
  "exec-mcp bash_start rejects empty command and zero/negative timeout_sec without spawning"
e2e_register_test "T2-F10-03" "2" "F10" t2_f10_03_exec_invalid_cwd \
  "exec-mcp bash_start fails cleanly on nonexistent cwd and stays alive"
e2e_register_test "T2-F10-04" "2" "F10" t2_f10_04_exec_large_output_bounded \
  "exec-mcp paginates large output cleanly within 2 MiB frame cap"
e2e_register_test "T2-F10-05" "2" "F10" t2_f10_05_exec_orphan_cleanup_on_close \
  "exec-mcp anti-orphan cleanup reaps child sleep PGID when stdin closes"

e2e_register_test "T2-F11-01" "2" "F11" t2_f11_01_apply_blocked_without_grant \
  "mpa_project apply fails without human git grant and leaves ZZZ unchanged"
e2e_register_test "T2-F11-02" "2" "F11" t2_f11_02_grant_git_once_unbound \
  "legacy once-grant stays unused across a checkout switch and source advance"
e2e_register_test "T2-F11-03" "2" "F11" t2_f11_03_grant_git_branch_scoped \
  "mpa_project --grant-git-branch mpa/agent-1 rejects apply from mpa/agent-2"
e2e_register_test "T2-F11-04" "2" "F11" t2_f11_04_merge_conflict_leaves_zzz_clean \
  "conflicting apply fails cleanly without leaving MERGE_HEAD or dirty ZZZ"
e2e_register_test "T2-F11-05" "2" "F11" t2_f11_05_external_remote_isolated_from_agents \
  "bare_ext.git remote is isolated from hub.git and agent worktrees"

e2e_register_test "T2-F12-01" "2" "F12" t2_f12_01_exec_mcp_refuses_captain_tools \
  "exec-mcp exposes only 4 bash tools and rejects Captain channel/MemOS/subagent tools"
e2e_register_test "T2-F12-02" "2" "F12" t2_f12_02_mcp_invalid_json_and_params \
  "agent-channel mcp returns -32700/-32601/-32602 without crashing MCP loop"
e2e_register_test "T2-F12-03" "2" "F12" t2_f12_03_mcp_protocol_version_negotiation \
  "agent-channel mcp negotiates unknown protocolVersion 1999-01-01 to 2025-11-25"
e2e_register_test "T2-F12-04" "2" "F12" t2_f12_04_mcp_missing_and_invalid_credentials \
  "agent-channel mcp rejects missing, bad-mode, unknown-id, and wrong-token credentials"
e2e_register_test "T2-F12-05" "2" "F12" t2_f12_05_mcp_oversized_payload_and_recovery \
  "agent-channel mcp rejects oversized UDS and >64 KiB stdin frames cleanly"

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  if [[ -z "${E2E_BIN_DIR:-}" ]]; then
    if [[ -x "${E2E_REPO_ROOT}/target/release/agent-channel" ]]; then
      export E2E_BIN_DIR="${E2E_REPO_ROOT}/target/release"
    elif [[ -x "${E2E_REPO_ROOT}/target/debug/agent-channel" ]]; then
      export E2E_BIN_DIR="${E2E_REPO_ROOT}/target/debug"
    fi
  fi
  for _tool in python3 jq git; do
    _v="E2E_HAS_${_tool^^}"
    [[ -n "${!_v:-}" ]] || { e2e_probe_cmd "$_tool" >/dev/null 2>&1 && export "$_v=1" || export "$_v=0"; }
  done
  for _bin in agent-channel mpa_project mpa_agent; do
    _v="E2E_HAS_$(printf '%s' "$_bin" | tr '[:lower:]-' '[:upper:]_')"
    [[ -n "${!_v:-}" ]] || { [[ -n "${E2E_BIN_DIR:-}" && -x "${E2E_BIN_DIR}/$_bin" ]] && export "$_v=1" || export "$_v=0"; }
  done
  e2e_dispatch_registered
fi
