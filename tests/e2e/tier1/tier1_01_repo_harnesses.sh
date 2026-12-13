#!/usr/bin/env bash
# Tier 1 happy-path opaque-box E2E tests for Features F01-F04:
#   F01: Git Sync & Compliance (T1-F01-01 .. T1-F01-05)
#   F02: Phase 0 4-Harness PoCs (T1-F02-01 .. T1-F02-05)
#   F03: Dynamic Control Plane & Auto-Daemon (T1-F03-01 .. T1-F03-05)
#   F04: Extended Store & Ops (T1-F04-01 .. T1-F04-05)

[[ -n "${E2E_ROOT_DIR:-}" ]] || source "$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)/lib/common.sh"

_T1_ORIG_RUSTUP_HOME="${RUSTUP_HOME:-${HOME:-}/.rustup}"

_t1_skip() {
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

_t1_require_bin() {
  local bin_name="$1"
  local reason="${2:-missing executable binary: $bin_name}"
  if [[ -n "${E2E_BIN_DIR:-}" && -f "$E2E_BIN_DIR/$bin_name" && -x "$E2E_BIN_DIR/$bin_name" ]]; then
    return 0
  fi
  if e2e_probe_cmd "$bin_name" >/dev/null 2>&1; then
    return 0
  fi
  _t1_skip "$reason"
}

_t1_bin_path() {
  local bin_name="$1"
  if [[ -n "${E2E_BIN_DIR:-}" && -f "$E2E_BIN_DIR/$bin_name" && -x "$E2E_BIN_DIR/$bin_name" ]]; then
    printf '%s\n' "$E2E_BIN_DIR/$bin_name"
    return 0
  fi
  local probe status _found resolved
  probe="$(e2e_probe_cmd "$bin_name" || true)"
  IFS='|' read -r status _found resolved <<< "$probe"
  if [[ "$status" == "available" && -n "$resolved" ]]; then
    printf '%s\n' "$resolved"
    return 0
  fi
  return 1
}

_t1_write_cred_file() {
  local path="$1"
  local agent_id="$2"
  local token="$3"
  mkdir -p -m 0700 "$(dirname "$path")"
  jq -n --arg id "$agent_id" --arg tok "$token" '{agent_id: $id, token: $tok}' > "$path"
  chmod 0600 "$path"
}

_t1_sha256() {
  local file_path="$1"
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$file_path" | awk '{print $1}'
  else
    shasum -a 256 "$file_path" | awk '{print $1}'
  fi
}

_t1_require_mcp_tools() {
  local bin_path="$1"
  local state_dir="$2"
  local cred_file="$3"
  local skip_reason="$4"
  shift 4
  local list_json mcp_rc=0 had_e=0
  [[ $- == *e* ]] && had_e=1
  set +e
  list_json="$(python3 "$E2E_LIB_PY" mcp-list --bin "$bin_path" --state-dir "$state_dir" --cred-file "$cred_file")"
  mcp_rc=$?
  (( had_e )) && set -e
  if (( mcp_rc != 0 )); then
    (( mcp_rc == 77 )) && mcp_rc=1
    echo "mcp-list failed while probing MCP tools ($*) (rc=$mcp_rc)" >&2
    return "$mcp_rc"
  fi
  if ! jq -e '.ok == true and (.tools | type == "array")' <<< "$list_json" >/dev/null; then
    echo "mcp-list returned invalid/non-ok payload while probing MCP tools ($*)" >&2
    return 1
  fi
  local tool_name
  for tool_name in "$@"; do
    if ! jq -e --arg t "$tool_name" '.tools | any(.name == $t)' <<< "$list_json" >/dev/null; then
      _t1_skip "$skip_reason"
    fi
  done
}

_t1_pick_harness() {
  if e2e_probe_cmd dsh >/dev/null 2>&1; then
    printf 'dsh\n'
  elif e2e_probe_cmd agy >/dev/null 2>&1; then
    printf 'agy\n'
  elif e2e_probe_cmd pi >/dev/null 2>&1; then
    printf 'pi\n'
  elif e2e_probe_cmd codex >/dev/null 2>&1; then
    printf 'codex\n'
  else
    printf 'pi\n'
  fi
}

_t1_track_state_daemons() {
  local state_dir="$1"
  local orphan_json self_pgid self_pgid_num=""
  orphan_json="$(python3 "$E2E_LIB_PY" orphan-check --pattern "agent-channel.*$state_dir")"
  self_pgid="$(ps -o pgid= -p "$$" 2>/dev/null | tr -d ' ' || true)"
  if [[ -n "$self_pgid" && "$self_pgid" =~ ^[0-9]+$ ]]; then
    self_pgid_num="$(( 10#$self_pgid ))"
  fi
  local pid pgid
  while IFS=$'\t' read -r pid pgid; do
    [[ -n "$pid" && -n "$pgid" ]] || continue
    if (( 10#$pgid > 1 )) && [[ -z "$self_pgid_num" || "$(( 10#$pgid ))" -ne "$self_pgid_num" ]]; then
      e2e_track_pgid "$pid" "$pgid" || true
    fi
  done < <(jq -r '.matches[] | "\(.pid)\t\(.pgid)"' <<< "$orphan_json")
}

_t1_stop_state_daemons() {
  local state_dir="$1"
  local orphan_json pid i
  orphan_json="$(python3 "$E2E_LIB_PY" orphan-check --pattern "agent-channel.*$state_dir" 2>/dev/null || true)"
  [[ -n "$orphan_json" ]] || return 0
  while IFS= read -r pid; do
    [[ -n "$pid" && "$pid" =~ ^[0-9]+$ ]] || continue
    kill -TERM "$pid" 2>/dev/null || true
    for (( i=0; i<30; i++ )); do
      if ! kill -0 "$pid" 2>/dev/null; then
        break
      fi
      sleep 0.1
    done
    if kill -0 "$pid" 2>/dev/null; then
      kill -KILL "$pid" 2>/dev/null || true
    fi
  done < <(jq -r '.matches[].pid' <<< "$orphan_json" 2>/dev/null || true)
}

_t1_wait_ready_or_skip_roster() {
  local admin_sock="$1"
  local timeout_sec="${2:-15}"
  local rc=0
  local had_e=0
  [[ $- == *e* ]] && had_e=1
  set +e
  e2e_wait_ready --admin-sock "$admin_sock" --timeout "$timeout_sec"
  rc=$?
  (( had_e )) && set -e
  if (( rc != 0 )); then
    if [[ -f "${E2E_DAEMON_LOG:-}" ]] && grep -qiE -- '(--roster|required arguments were not provided.*roster)' "$E2E_DAEMON_LOG"; then
      return 77
    fi
    return "$rc"
  fi
  return 0
}

# ==============================================================================
# Feature F01: Git Sync & Compliance
# ==============================================================================

t1_f01_01_git_sync_clean() {
  e2e_skip_if_missing git "git binary missing"

  local inside
  inside="$(git -C "$E2E_REPO_ROOT" rev-parse --is-inside-work-tree 2>/dev/null || true)"
  e2e_assert_eq "$inside" "true" "repo root must be inside a git work tree"

  if ! git -C "$E2E_REPO_ROOT" show-ref --verify --quiet refs/remotes/origin/develop; then
    _t1_skip "origin/develop ref not present in repo"
  fi

  if ! git -C "$E2E_REPO_ROOT" merge-base --is-ancestor origin/develop HEAD; then
    echo "HEAD ($(git -C "$E2E_REPO_ROOT" rev-parse --short HEAD)) does not descend from origin/develop" >&2
    return 1
  fi

  local st
  st="$(git -C "$E2E_REPO_ROOT" status --porcelain)"
  e2e_assert_eq "$st" "" "working tree must be clean (git status --porcelain)"
}

t1_f01_02_cargo_lock_metadata() {
  e2e_skip_if_missing cargo "cargo binary missing"
  e2e_skip_if_missing jq "jq binary missing"

  [[ -s "$E2E_REPO_ROOT/Cargo.toml" ]] || { echo "Missing or empty Cargo.toml" >&2; return 1; }
  [[ -s "$E2E_REPO_ROOT/Cargo.lock" ]] || { echo "Missing or empty Cargo.lock" >&2; return 1; }

  local lock_before lock_after meta pkg_ver cargo_bin cargo_prefix rustup_dir=""
  cargo_bin="$(command -v cargo)"
  cargo_prefix="$(dirname "$(dirname "$cargo_bin")")"
  if [[ -n "${RUSTUP_HOME:-}" ]]; then
    rustup_dir="$RUSTUP_HOME"
  elif [[ -d "$(dirname "$cargo_prefix")/.rustup" ]]; then
    rustup_dir="$(dirname "$cargo_prefix")/.rustup"
  elif [[ -d "${_T1_ORIG_RUSTUP_HOME:-}" ]]; then
    rustup_dir="$_T1_ORIG_RUSTUP_HOME"
  fi

  lock_before="$(_t1_sha256 "$E2E_REPO_ROOT/Cargo.lock")"
  if [[ -n "$rustup_dir" ]]; then
    meta="$(RUSTUP_HOME="$rustup_dir" cargo metadata --manifest-path "$E2E_REPO_ROOT/Cargo.toml" --no-deps --locked --format-version 1)"
  else
    meta="$(cargo metadata --manifest-path "$E2E_REPO_ROOT/Cargo.toml" --no-deps --locked --format-version 1)"
  fi
  pkg_ver="$(jq -er '.packages[] | select(.name == "agent-channel") | .version' <<< "$meta")"
  [[ -n "$pkg_ver" ]] || { echo "agent-channel package version missing in cargo metadata" >&2; return 1; }
  lock_after="$(_t1_sha256 "$E2E_REPO_ROOT/Cargo.lock")"
  e2e_assert_eq "$lock_after" "$lock_before" "Cargo.lock must remain unmodified after cargo metadata --locked"
}

t1_f01_03_semver_alignment() {
  e2e_skip_if_missing python3 "python3 binary missing"
  e2e_skip_if_missing jq "jq binary missing"

  local cargo_ver codex_ver agy_ver pi_ver
  local semver_re='^[0-9]+\.[0-9]+\.[0-9]+(-[0-9A-Za-z.-]+)?$'

  cargo_ver="$(python3 -c 'import tomllib, sys; print(tomllib.load(open(sys.argv[1], "rb"))["package"]["version"])' "$E2E_REPO_ROOT/Cargo.toml")"
  codex_ver="$(jq -er .version "$E2E_REPO_ROOT/plugins/codex/.codex-plugin/plugin.json")"
  agy_ver="$(jq -er .version "$E2E_REPO_ROOT/plugins/agy/plugin.json")"
  pi_ver="$(jq -er .version "$E2E_REPO_ROOT/plugins/pi/package.json")"

  local v
  for v in "$cargo_ver" "$codex_ver" "$agy_ver" "$pi_ver"; do
    [[ "$v" =~ $semver_re ]] || { echo "Invalid semver string: $v" >&2; return 1; }
  done

  e2e_assert_eq "$codex_ver" "$cargo_ver" "codex plugin version must match Cargo.toml"
  e2e_assert_eq "$agy_ver" "$cargo_ver" "agy plugin version must match Cargo.toml"
  e2e_assert_eq "$pi_ver" "$cargo_ver" "pi package version must match Cargo.toml"
}

t1_f01_04_governance_ci_files() {
  local rel
  for rel in \
    LICENSE \
    AGENT.md \
    AGENTS.md \
    .github/workflows/ci.yml \
    .github/workflows/release.yml
  do
    [[ -s "$E2E_REPO_ROOT/$rel" ]] || { echo "Missing or empty governance/CI file: $rel" >&2; return 1; }
  done

  grep -qF "AGENT.md" "$E2E_REPO_ROOT/AGENTS.md" || { echo "AGENTS.md must reference AGENT.md" >&2; return 1; }

  local ci_txt rel_txt
  ci_txt="$(cat "$E2E_REPO_ROOT/.github/workflows/ci.yml")"
  e2e_assert_contains "$ci_txt" "fmt --all --check" "ci.yml must run cargo fmt check"
  e2e_assert_contains "$ci_txt" "clippy --locked --release --all-targets -- -D warnings" "ci.yml must run clippy with -D warnings"
  e2e_assert_contains "$ci_txt" "test --locked --release" "ci.yml must run cargo test --locked --release"

  rel_txt="$(cat "$E2E_REPO_ROOT/.github/workflows/release.yml")"
  local needle
  for needle in \
    "agent-channel" \
    "agent-memory-tui" \
    "plugins/codex/.codex-plugin/plugin.json" \
    "plugins/agy/plugin.json" \
    "plugins/pi/package.json" \
    "LICENSE" \
    "AGENT.md" \
    "AGENTS.md"
  do
    e2e_assert_contains "$rel_txt" "$needle" "release.yml must reference $needle"
  done
}

t1_f01_05_no_secrets_or_state_tracked() {
  e2e_skip_if_missing git "git binary missing"
  e2e_skip_if_missing python3 "python3 binary missing"

  local all_files tracked_state
  all_files="$(git -C "$E2E_REPO_ROOT" ls-files)"
  tracked_state="$(grep -E '(^|/)\.agent-channel(/|$)|(^|/)roster\.json$' <<< "$all_files" || true)"
  e2e_assert_eq "$tracked_state" "" "runtime state or roster.json must never be tracked in Git"

  python3 - "$E2E_REPO_ROOT" <<'PYEOF'
import re
import subprocess
import sys
from pathlib import Path

repo = Path(sys.argv[1])
out = subprocess.check_output(
    ["git", "-C", str(repo), "ls-files", "-z", "--", "plugins", "docs"],
)
files = [f.decode("utf-8", errors="replace") for f in out.split(b"\0") if f]
assert files, "expected tracked files under plugins/ and docs/"

secret_patterns = [
    ("openai_key", re.compile(r"\bsk-[A-Za-z0-9]{20,}\b")),
    ("github_pat_classic", re.compile(r"\bghp_[A-Za-z0-9]{20,}\b")),
    ("github_pat_fine", re.compile(r"\bgithub_pat_[A-Za-z0-9_]{20,}\b")),
    ("google_api_key", re.compile(r"\bAIza[0-9A-Za-z_-]{20,}\b")),
    ("aws_access_key", re.compile(r"\bAKIA[0-9A-Z]{16}\b")),
    ("slack_token", re.compile(r"\bxox[baprs]-[0-9A-Za-z-]{10,}\b")),
    ("private_key", re.compile(r"-----BEGIN (?:RSA |EC |OPENSSH |)PRIVATE KEY-----")),
]
token_assign_re = re.compile(r"""AGENT_CHANNEL_TOKEN\s*=\s*(['"]?)([^'"\s`]+)\1""")

hits = []
for rel in files:
    p = repo / rel
    if not p.is_file():
        continue
    text = p.read_text(encoding="utf-8", errors="replace")
    for label, pat in secret_patterns:
        if pat.search(text):
            hits.append(f"{rel}: matched {label}")
    for m in token_assign_re.finditer(text):
        val = m.group(2)
        if not val or val.startswith("${") or val.startswith("<") or val in ("...", "对应编号的令牌", "your_token"):
            continue
        hits.append(f"{rel}: literal AGENT_CHANNEL_TOKEN={val}")

if hits:
    raise SystemExit("Secret scan failed:\n  " + "\n  ".join(hits))
PYEOF
}

# ==============================================================================
# Feature F02: Phase 0 4-Harness PoCs
# ==============================================================================

t1_f02_01_dsh_poc_manifest() {
  local patch_file="$E2E_REPO_ROOT/plugins/dsh/cordis.patch.yml"
  [[ -s "$patch_file" ]] || { echo "Missing or empty $patch_file" >&2; return 1; }

  local patch_txt
  patch_txt="$(cat "$patch_file")"
  local needle
  for needle in \
    "- insert:" \
    "id: mcp-agent-channel" \
    "name: '@deepseek-ai/dsh-mcp-client'" \
    "serverName: agent_channel" \
    "transport: stdio" \
    "AGENT_CHANNEL_BIN" \
    "- mcp" \
    "AGENT_CHANNEL_STATE_DIR" \
    "AGENT_CHANNEL_CREDENTIALS_FILE" \
    "startupTimeoutMs: 10000" \
    "toolCallTimeoutMs: 75000"
  do
    e2e_assert_contains "$patch_txt" "$needle" "cordis.patch.yml missing $needle"
  done

  if e2e_probe_cmd dsh >/dev/null 2>&1; then
    local dsh_ver daily_cfg patched_cfg
    dsh_ver="$(dsh --version)"
    [[ -n "$dsh_ver" ]] || { echo "dsh --version returned empty output" >&2; return 1; }

    daily_cfg="$(DSH_HOME="$DSH_HOME" dsh --profile headless --dump-config)"
    if [[ "$daily_cfg" == *"mcp-agent-channel"* ]]; then
      echo "Daily dsh config unexpectedly contains mcp-agent-channel without --patch" >&2
      return 1
    fi

    patched_cfg="$(DSH_HOME="$DSH_HOME" dsh --profile headless --patch "$patch_file" --dump-config)"
    e2e_assert_contains "$patched_cfg" "mcp-agent-channel" "patched dsh config must include mcp-agent-channel"
    e2e_assert_contains "$patched_cfg" "@deepseek-ai/dsh-mcp-client" "patched dsh config must include dsh-mcp-client"
  fi
}

t1_f02_02_pi_poc_extension() {
  unset MPA_DATA_DIR
  e2e_skip_if_missing node "node 24+ with native fetch/WebSocket required"
  _t1_require_bin agent-channel "agent-channel binary required"

  local bin_path ext_path cred1 cred2
  bin_path="$(_t1_bin_path agent-channel)"
  ext_path="$E2E_REPO_ROOT/plugins/pi/extensions/agent-channel.js"
  cred1="$E2E_TMP_ROOT/cred1.json"
  cred2="$E2E_TMP_ROOT/cred2.json"

  node "$E2E_PI_CHECK_MJS" check-manifest --repo "$E2E_REPO_ROOT" >/dev/null
  node "$E2E_PI_CHECK_MJS" check-extension-static --ext "$ext_path" >/dev/null

  _t1_write_cred_file "$cred1" "1" "e2e_tok_agent_1_alpha_00000000000000000000000000000001"
  _t1_write_cred_file "$cred2" "2" "e2e_tok_agent_2_bravo_00000000000000000000000000000002"

  node "$E2E_PI_CHECK_MJS" check-three-state \
    --ext "$ext_path" \
    --mode daily \
    --bin "$bin_path" \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred "$cred1" >/dev/null

  e2e_render_memory_config
  e2e_start_daemon --bin "$bin_path" --roster "$E2E_FIXTURES_DIR/roster.legacy.json" --memory-dir "$AGENT_MEMORY_DIR"
  e2e_wait_ready --timeout 15
  [[ -S "$AGENT_CHANNEL_STATE_DIR/channel.sock" ]] || { echo "channel.sock missing" >&2; return 1; }

  node "$E2E_PI_CHECK_MJS" check-extension-legacy \
    --ext "$ext_path" \
    --bin "$bin_path" \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred1 "$cred1" \
    --cred2 "$cred2" >/dev/null
}

t1_f02_03_codex_poc_manifest() {
  e2e_skip_if_missing jq "jq binary missing"
  e2e_skip_if_missing python3 "python3 binary missing"

  jq -e '
    .name == "agent-channel"
    and (.version | test("^[0-9]+\\.[0-9]+\\.[0-9]+(-[0-9A-Za-z.-]+)?$"))
    and .mcpServers == "./.mcp.json"
    and .requires_local_executor == true
  ' "$E2E_REPO_ROOT/plugins/codex/.codex-plugin/plugin.json" >/dev/null

  jq -e '
    .mcpServers.agent_channel.command == "agent-channel"
    and .mcpServers.agent_channel.args == ["mcp"]
    and .mcpServers.agent_channel.tool_timeout_sec == 75
    and (.mcpServers.agent_channel.env_vars | index("AGENT_CHANNEL_STATE_DIR") != null)
    and (.mcpServers.agent_channel.env_vars | index("AGENT_CHANNEL_CREDENTIALS_FILE") != null)
    and (.mcpServers.agent_channel.env_vars | index("AGENT_CHANNEL_ID") != null)
    and (.mcpServers.agent_channel.env_vars | index("AGENT_CHANNEL_TOKEN") != null)
  ' "$E2E_REPO_ROOT/plugins/codex/.mcp.json" >/dev/null

  python3 - "$E2E_REPO_ROOT/plugins/codex/config.toml.example" <<'PYEOF'
import sys, tomllib
data = tomllib.load(open(sys.argv[1], "rb"))
srv = data["mcp_servers"]["agent_channel"]
assert srv["command"] == "agent-channel", srv
assert srv["args"] == ["mcp"], srv
assert srv["tool_timeout_sec"] == 75, srv
for var in (
    "AGENT_CHANNEL_STATE_DIR",
    "AGENT_CHANNEL_CREDENTIALS_FILE",
    "AGENT_CHANNEL_ID",
    "AGENT_CHANNEL_TOKEN",
):
    assert var in srv["env_vars"], f"missing {var} in config.toml.example"
PYEOF

  jq -e '
    .plugins | any(.name == "agent-channel" and .source.path == "./plugins/codex")
  ' "$E2E_REPO_ROOT/.claude-plugin/marketplace.json" >/dev/null

  if e2e_probe_cmd codex >/dev/null 2>&1; then
    local codex_ver
    codex_ver="$(codex --version)"
    [[ -n "$codex_ver" ]] || { echo "codex --version returned empty output" >&2; return 1; }
  fi
}

t1_f02_04_agy_poc_validate() {
  e2e_skip_if_missing jq "jq binary missing"
  e2e_skip_if_missing agy "agy binary missing"
  _t1_require_bin agent-channel "agent-channel binary required on PATH for agy plugin validate --strict"

  jq -e '
    .name == "agent-channel"
    and (.version | test("^[0-9]+\\.[0-9]+\\.[0-9]+(-[0-9A-Za-z.-]+)?$"))
  ' "$E2E_REPO_ROOT/plugins/agy/plugin.json" >/dev/null

  jq -e '
    .mcpServers.agent_channel.command == "agent-channel"
    and .mcpServers.agent_channel.args == ["mcp"]
    and .mcpServers.agent_channel.timeoutSeconds == 75
  ' "$E2E_REPO_ROOT/plugins/agy/mcp_config.json" >/dev/null

  local bin_path bin_dir val_out
  bin_path="$(_t1_bin_path agent-channel)"
  bin_dir="$(dirname "$bin_path")"

  val_out="$(PATH="$bin_dir:$PATH" agy plugin validate --strict "$E2E_REPO_ROOT/plugins/agy")"
  e2e_assert_contains "$val_out" "Validation passed" "agy plugin validate --strict must pass"
}

t1_f02_05_mcp_roundtrip_two_agents() {
  unset MPA_DATA_DIR
  _t1_require_bin agent-channel "agent-channel binary required"
  e2e_skip_if_missing python3 "python3 binary missing"
  e2e_skip_if_missing jq "jq binary missing"

  local bin_path cred1 cred2
  bin_path="$(_t1_bin_path agent-channel)"
  cred1="$E2E_TMP_ROOT/cred1.json"
  cred2="$E2E_TMP_ROOT/cred2.json"

  _t1_write_cred_file "$cred1" "1" "e2e_tok_agent_1_alpha_00000000000000000000000000000001"
  _t1_write_cred_file "$cred2" "2" "e2e_tok_agent_2_bravo_00000000000000000000000000000002"

  e2e_render_memory_config
  e2e_start_daemon --bin "$bin_path" --roster "$E2E_FIXTURES_DIR/roster.legacy.json" --memory-dir "$AGENT_MEMORY_DIR"
  e2e_wait_ready --timeout 15
  [[ -S "$AGENT_CHANNEL_STATE_DIR/channel.sock" ]] || { echo "channel.sock missing" >&2; return 1; }

  local list_json who1 who2 send_res recv_res msg_id ack_res inbox_res
  list_json="$(python3 "$E2E_LIB_PY" mcp-list --bin "$bin_path" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1")"
  jq -e '
    .ok == true
    and (.tools | length) >= 29
    and ((["whoami", "send", "receive", "ack", "inbox"] - [.tools[].name]) | length) == 0
  ' <<< "$list_json" >/dev/null

  who1="$(python3 "$E2E_LIB_PY" mcp-call --bin "$bin_path" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" --tool whoami --args '{}')"
  jq -e '.result.structuredContent.ok == true and .result.structuredContent.agent_id == "1"' <<< "$who1" >/dev/null

  who2="$(python3 "$E2E_LIB_PY" mcp-call --bin "$bin_path" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred2" --tool whoami --args '{}')"
  jq -e '.result.structuredContent.ok == true and .result.structuredContent.agent_id == "2"' <<< "$who2" >/dev/null

  send_res="$(python3 "$E2E_LIB_PY" mcp-call --bin "$bin_path" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" --tool send --args '{"to":"2","request_id":"t1-f02-05-req1","payload":{"msg":"hello-e2e"}}')"
  jq -e '.result.structuredContent.ok == true and .result.structuredContent.messages[0].recipient == "2"' <<< "$send_res" >/dev/null

  recv_res="$(python3 "$E2E_LIB_PY" mcp-call --bin "$bin_path" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred2" --tool receive --args '{"wait_ms":1000,"limit":10}')"
  jq -e '
    .result.structuredContent.ok == true
    and (.result.structuredContent.messages | length) == 1
    and .result.structuredContent.messages[0].sender == "1"
    and .result.structuredContent.messages[0].payload.msg == "hello-e2e"
  ' <<< "$recv_res" >/dev/null

  msg_id="$(jq -er '.result.structuredContent.messages[0].id' <<< "$recv_res")"
  ack_res="$(python3 "$E2E_LIB_PY" mcp-call --bin "$bin_path" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred2" --tool ack --args "{\"ids\":[$msg_id]}")"
  jq -e '.result.structuredContent.ok == true' <<< "$ack_res" >/dev/null

  inbox_res="$(python3 "$E2E_LIB_PY" mcp-call --bin "$bin_path" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred2" --tool inbox --args '{}')"
  jq -e '.result.structuredContent.ok == true and .result.structuredContent.pending == 0' <<< "$inbox_res" >/dev/null

  # Run legacy Pi extension check AFTER inbox.pending == 0 is verified (pi_check asserts pending === 0).
  if e2e_probe_cmd node >/dev/null 2>&1; then
    node "$E2E_PI_CHECK_MJS" check-extension-legacy \
      --ext "$E2E_REPO_ROOT/plugins/pi/extensions/agent-channel.js" \
      --bin "$bin_path" \
      --state-dir "$AGENT_CHANNEL_STATE_DIR" \
      --cred1 "$cred1" \
      --cred2 "$cred2" >/dev/null
  fi
}

# ==============================================================================
# Feature F03: Dynamic Control Plane & Auto-Daemon
# ==============================================================================

t1_f03_01_serve_roster_0700_sockets() {
  unset MPA_DATA_DIR
  _t1_require_bin agent-channel "agent-channel binary required"
  e2e_skip_if_missing python3 "python3 binary missing"
  e2e_skip_if_missing jq "jq binary missing"

  local bin_path
  bin_path="$(_t1_bin_path agent-channel)"

  e2e_render_memory_config
  e2e_assert_file_mode "$AGENT_CHANNEL_STATE_DIR" 700

  e2e_start_daemon --bin "$bin_path" --roster "$E2E_FIXTURES_DIR/roster.legacy.json" --memory-dir "$AGENT_MEMORY_DIR"
  e2e_wait_ready --timeout 15

  local log_txt
  log_txt="$(cat "$E2E_DAEMON_LOG")"
  e2e_assert_contains "$log_txt" "Listening on " "daemon stderr must print Listening on"
  [[ -S "$AGENT_CHANNEL_STATE_DIR/channel.sock" ]] || { echo "channel.sock missing" >&2; return 1; }

  if [[ ! -S "$AGENT_CHANNEL_STATE_DIR/admin.sock" ]]; then
    _t1_skip "admin.sock not created by pre-M2 agent-channel"
  fi

  local health_json call_out
  health_json="$(python3 "$E2E_LIB_PY" uds-http --socket "$AGENT_CHANNEL_STATE_DIR/admin.sock" --expect-status 200 /api/v1/health)"
  jq -e '.status == 200 and .body.ok == true and .body.api_version == "v1"' <<< "$health_json" >/dev/null

  call_out="$(AGENT_CHANNEL_ID=1 AGENT_CHANNEL_TOKEN=e2e_tok_agent_1_alpha_00000000000000000000000000000001 \
    "$bin_path" --state-dir "$AGENT_CHANNEL_STATE_DIR" call '{"op":"whoami"}')"
  jq -e '.ok == true and .agent_id == "1"' <<< "$call_out" >/dev/null

  e2e_assert_file_mode "$AGENT_CHANNEL_STATE_DIR" 700
}

_t1_f03_02_body() {
  local mp_bin="$1"
  "$mp_bin" list >/dev/null

  local orphan_json
  orphan_json="$(python3 "$E2E_LIB_PY" orphan-check --pattern "agent-channel.*$AGENT_CHANNEL_STATE_DIR")"
  jq -e '.count >= 1' <<< "$orphan_json" >/dev/null
  _t1_track_state_daemons "$AGENT_CHANNEL_STATE_DIR"

  [[ -S "$AGENT_CHANNEL_STATE_DIR/admin.sock" ]] || { echo "admin.sock not created by auto-started daemon" >&2; return 1; }
  [[ -S "$AGENT_CHANNEL_STATE_DIR/channel.sock" ]] || { echo "channel.sock not created by auto-started daemon" >&2; return 1; }
  [[ -f "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" ]] || { echo "mailbox.sqlite3 not created by auto-started daemon" >&2; return 1; }

  local health_json
  health_json="$(python3 "$E2E_LIB_PY" uds-http --socket "$AGENT_CHANNEL_STATE_DIR/admin.sock" --expect-status 200 /api/v1/health)"
  jq -e '.status == 200 and .body.ok == true' <<< "$health_json" >/dev/null
}

t1_f03_02_auto_daemon_on_cli() {
  unset MPA_DATA_DIR
  _t1_require_bin agent-channel "agent-channel binary required"
  _t1_require_bin mpa_project "mpa_project binary missing (awaiting M2 CLI)"
  e2e_skip_if_missing python3 "python3 binary missing"
  e2e_skip_if_missing jq "jq binary missing"

  local ac_bin mp_bin
  ac_bin="$(_t1_bin_path agent-channel)"
  mp_bin="$(_t1_bin_path mpa_project)"
  export PATH="$(dirname "$ac_bin"):$(dirname "$mp_bin"):$PATH"

  e2e_render_memory_config
  e2e_assert_file_mode "$AGENT_CHANNEL_STATE_DIR" 700
  [[ ! -e "$AGENT_CHANNEL_STATE_DIR/admin.sock" ]] || { echo "admin.sock unexpectedly exists before auto-start" >&2; return 1; }
  [[ ! -e "$AGENT_CHANNEL_STATE_DIR/channel.sock" ]] || { echo "channel.sock unexpectedly exists before auto-start" >&2; return 1; }

  local rc=0 had_e=0
  [[ $- == *e* ]] && had_e=1
  set +e
  ( set -euo pipefail; _t1_f03_02_body "$mp_bin" )
  rc=$?
  (( had_e )) && set -e

  _t1_stop_state_daemons "$AGENT_CHANNEL_STATE_DIR"
  python3 "$E2E_LIB_PY" orphan-check --pattern "agent-channel.*$AGENT_CHANNEL_STATE_DIR" --expect-none >/dev/null || return 1
  return "$rc"
}

_t1_f03_03_body() {
  local ac_bin="$1" mp_bin="$2" ma_bin="$3"
  "$mp_bin" list >/dev/null

  local before_json after_json pid_before pid_after cred who_json
  before_json="$(python3 "$E2E_LIB_PY" orphan-check --pattern "agent-channel.*$AGENT_CHANNEL_STATE_DIR")"
  jq -e '.count >= 1' <<< "$before_json" >/dev/null
  _t1_track_state_daemons "$AGENT_CHANNEL_STATE_DIR"
  pid_before="$(jq -r '[.matches[].pid] | sort | join(",")' <<< "$before_json")"

  "$ma_bin" spawn --name alice --id 1 >/dev/null

  after_json="$(python3 "$E2E_LIB_PY" orphan-check --pattern "agent-channel.*$AGENT_CHANNEL_STATE_DIR")"
  pid_after="$(jq -r '[.matches[].pid] | sort | join(",")' <<< "$after_json")"
  e2e_assert_eq "$pid_after" "$pid_before" "daemon must not restart on mpa_agent spawn"

  cred="$AGENT_CHANNEL_STATE_DIR/credentials/agent-1.json"
  [[ -f "$cred" ]] || { echo "Credential file missing: $cred" >&2; return 1; }
  e2e_assert_file_mode "$cred" 600

  who_json="$(python3 "$E2E_LIB_PY" mcp-call --bin "$ac_bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred" --tool whoami --args '{}')"
  jq -e '.result.structuredContent.ok == true and .result.structuredContent.agent_id == "1"' <<< "$who_json" >/dev/null
}

t1_f03_03_dynamic_spawn_without_restart() {
  unset MPA_DATA_DIR
  _t1_require_bin agent-channel "agent-channel binary required"
  _t1_require_bin mpa_project "mpa_project binary missing (awaiting M2 CLI)"
  _t1_require_bin mpa_agent "mpa_agent binary missing (awaiting M2 CLI)"
  e2e_skip_if_missing python3 "python3 binary missing"
  e2e_skip_if_missing jq "jq binary missing"

  local ac_bin mp_bin ma_bin
  ac_bin="$(_t1_bin_path agent-channel)"
  mp_bin="$(_t1_bin_path mpa_project)"
  ma_bin="$(_t1_bin_path mpa_agent)"
  export PATH="$(dirname "$ac_bin"):$(dirname "$mp_bin"):$(dirname "$ma_bin"):$PATH"

  e2e_render_memory_config

  local rc=0 had_e=0
  [[ $- == *e* ]] && had_e=1
  set +e
  ( set -euo pipefail; _t1_f03_03_body "$ac_bin" "$mp_bin" "$ma_bin" )
  rc=$?
  (( had_e )) && set -e

  _t1_stop_state_daemons "$AGENT_CHANNEL_STATE_DIR"
  python3 "$E2E_LIB_PY" orphan-check --pattern "agent-channel.*$AGENT_CHANNEL_STATE_DIR" --expect-none >/dev/null || return 1
  return "$rc"
}

t1_f03_04_health_uds_and_http_bearer() {
  unset MPA_DATA_DIR
  _t1_require_bin agent-channel "agent-channel binary required"
  e2e_skip_if_missing python3 "python3 binary missing"
  e2e_skip_if_missing jq "jq binary missing"

  local bin_path
  bin_path="$(_t1_bin_path agent-channel)"

  e2e_render_memory_config
  e2e_start_daemon --bin "$bin_path" --memory-dir "$AGENT_MEMORY_DIR" --admin-http "127.0.0.1:0"

  local wait_rc=0 had_e=0
  [[ $- == *e* ]] && had_e=1
  set +e
  _t1_wait_ready_or_skip_roster "$AGENT_CHANNEL_STATE_DIR/admin.sock" 15
  wait_rc=$?
  (( had_e )) && set -e
  if (( wait_rc == 77 )); then
    _t1_skip "pre-M2 serve requires --roster"
  elif (( wait_rc != 0 )); then
    return "$wait_rc"
  fi

  [[ -n "${E2E_ADMIN_HTTP_URL:-}" ]] || { echo "E2E_ADMIN_HTTP_URL not exported" >&2; return 1; }
  [[ -n "${E2E_ADMIN_TOKEN_FILE:-}" ]] || { echo "E2E_ADMIN_TOKEN_FILE not exported" >&2; return 1; }
  e2e_assert_file_mode "$E2E_ADMIN_TOKEN_FILE" 600

  local uds_json tok http_json
  uds_json="$(python3 "$E2E_LIB_PY" uds-http --socket "$AGENT_CHANNEL_STATE_DIR/admin.sock" --expect-status 200 /api/v1/health)"
  python3 "$E2E_LIB_PY" bearer-http --expect-status 401 "$E2E_ADMIN_HTTP_URL/api/v1/health" >/dev/null

  tok="$(tr -d '\r\n' < "$E2E_ADMIN_TOKEN_FILE")"
  http_json="$(python3 "$E2E_LIB_PY" bearer-http --token "$tok" --expect-status 200 "$E2E_ADMIN_HTTP_URL/api/v1/health")"

  jq -e '
    .status == 200
    and .body.ok == true
    and .body.api_version == "v1"
    and .body.mode == "live-unix"
    and (.body.state_dir | length) > 0
    and (.body.memory_data_dir | length) > 0
  ' <<< "$uds_json" >/dev/null

  jq -e --argjson uds "$uds_json" '
    .status == 200
    and .body.ok == true
    and .body.api_version == "v1"
    and .body.mode == "live-http"
    and .body.state_dir == $uds.body.state_dir
    and .body.memory_data_dir == $uds.body.memory_data_dir
  ' <<< "$http_json" >/dev/null
}

t1_f03_05_sigterm_restart_persistence() {
  unset MPA_DATA_DIR
  _t1_require_bin agent-channel "agent-channel binary required"
  _t1_require_bin mpa_project "mpa_project binary missing (awaiting M2 CLI)"
  _t1_require_bin mpa_agent "mpa_agent binary missing (awaiting M2 CLI)"
  e2e_skip_if_missing git "git binary missing"
  e2e_skip_if_missing python3 "python3 binary missing"
  e2e_skip_if_missing jq "jq binary missing"

  local ac_bin mp_bin ma_bin harness cred
  ac_bin="$(_t1_bin_path agent-channel)"
  mp_bin="$(_t1_bin_path mpa_project)"
  ma_bin="$(_t1_bin_path mpa_agent)"
  export PATH="$(dirname "$ac_bin"):$(dirname "$mp_bin"):$(dirname "$ma_bin"):$PATH"
  harness="$(_t1_pick_harness)"

  e2e_render_memory_config
  e2e_init_git_repo "$E2E_REPOS_DIR/p1" clean

  e2e_start_daemon --bin "$ac_bin" --memory-dir "$AGENT_MEMORY_DIR"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock" --timeout 15

  "$mp_bin" new --name p1 --location "$E2E_REPOS_DIR/p1" >/dev/null
  "$ma_bin" spawn --name alice --id 1 >/dev/null
  "$ma_bin" hire --harness "$harness" --id 1 --project p1 --leader >/dev/null
  "$mp_bin" send --name p1 "persist across sigterm" >/dev/null

  cred="$AGENT_CHANNEL_STATE_DIR/credentials/agent-1.json"
  [[ -f "$cred" ]] || { echo "Credential file missing: $cred" >&2; return 1; }

  local inbox_before who_after inbox_after recv_after
  inbox_before="$(python3 "$E2E_LIB_PY" mcp-call --bin "$ac_bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred" --tool inbox --args '{}')"
  jq -e '.result.structuredContent.ok == true and .result.structuredContent.pending == 1' <<< "$inbox_before" >/dev/null

  kill -TERM "$E2E_DAEMON_PID"
  wait "$E2E_DAEMON_PID" || true

  e2e_start_daemon --bin "$ac_bin" --memory-dir "$AGENT_MEMORY_DIR" --log "$E2E_LOGS_DIR/daemon-restart.log"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock" --timeout 15

  who_after="$(python3 "$E2E_LIB_PY" mcp-call --bin "$ac_bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred" --tool whoami --args '{}')"
  jq -e '.result.structuredContent.ok == true and .result.structuredContent.agent_id == "1"' <<< "$who_after" >/dev/null

  inbox_after="$(python3 "$E2E_LIB_PY" mcp-call --bin "$ac_bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred" --tool inbox --args '{}')"
  jq -e '.result.structuredContent.ok == true and .result.structuredContent.pending == 1' <<< "$inbox_after" >/dev/null

  recv_after="$(python3 "$E2E_LIB_PY" mcp-call --bin "$ac_bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred" --tool receive --args '{"wait_ms":1000,"limit":10}')"
  jq -e '
    .result.structuredContent.ok == true
    and (.result.structuredContent.messages | length) == 1
    and ((.result.structuredContent.messages[0].payload | tostring) | contains("persist across sigterm"))
  ' <<< "$recv_after" >/dev/null
}

# ==============================================================================
# Feature F04: Extended Store & Ops
# ==============================================================================

t1_f04_01_sqlite_wal_and_tables() {
  unset MPA_DATA_DIR
  _t1_require_bin agent-channel "agent-channel binary required"
  e2e_skip_if_missing python3 "python3 binary missing"
  e2e_skip_if_missing jq "jq binary missing"

  local bin_path
  bin_path="$(_t1_bin_path agent-channel)"

  e2e_render_memory_config
  e2e_start_daemon --bin "$bin_path" --memory-dir "$AGENT_MEMORY_DIR"

  local wait_rc=0 had_e=0
  [[ $- == *e* ]] && had_e=1
  set +e
  _t1_wait_ready_or_skip_roster "$AGENT_CHANNEL_STATE_DIR/admin.sock" 15
  wait_rc=$?
  (( had_e )) && set -e
  if (( wait_rc == 77 )); then
    _t1_skip "pre-M2 serve requires --roster"
  elif (( wait_rc != 0 )); then
    return "$wait_rc"
  fi

  local sq_init sq_full
  sq_init="$(python3 "$E2E_LIB_PY" sqlite-check --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" --expect-wal)"
  if ! jq -e '.tables | index("agents") != null' <<< "$sq_init" >/dev/null; then
    _t1_skip "pre-M2 mailbox.sqlite3 missing M2 tables"
  fi

  sq_full="$(python3 "$E2E_LIB_PY" sqlite-check \
    --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --expect-wal \
    --expect-tables "agents,projects,project_members,git_grants,human_questions,subagents,exec_jobs,submissions,messages,meetings,attendees")"
  jq -e '.ok == true and .journal_mode == "wal"' <<< "$sq_full" >/dev/null
}

t1_f04_02_mcp_project_info() {
  unset MPA_DATA_DIR
  _t1_require_bin agent-channel "agent-channel binary required"
  _t1_require_bin mpa_project "mpa_project binary missing (awaiting M2 CLI)"
  _t1_require_bin mpa_agent "mpa_agent binary missing (awaiting M2 CLI)"
  e2e_skip_if_missing git "git binary missing"
  e2e_skip_if_missing python3 "python3 binary missing"
  e2e_skip_if_missing jq "jq binary missing"

  local ac_bin mp_bin ma_bin harness cred2
  ac_bin="$(_t1_bin_path agent-channel)"
  mp_bin="$(_t1_bin_path mpa_project)"
  ma_bin="$(_t1_bin_path mpa_agent)"
  export PATH="$(dirname "$ac_bin"):$(dirname "$mp_bin"):$(dirname "$ma_bin"):$PATH"
  harness="$(_t1_pick_harness)"

  e2e_render_memory_config
  e2e_init_git_repo "$E2E_REPOS_DIR/alpha" clean

  e2e_start_daemon --bin "$ac_bin" --memory-dir "$AGENT_MEMORY_DIR"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock" --timeout 15

  "$mp_bin" new --name alpha --location "$E2E_REPOS_DIR/alpha" >/dev/null
  "$ma_bin" spawn --name alice --id 1 >/dev/null
  "$ma_bin" spawn --name bob --id 2 >/dev/null
  "$ma_bin" hire --harness "$harness" --id 1 --project alpha --leader >/dev/null
  "$ma_bin" hire --harness "$harness" --id 2 --project alpha --role worker >/dev/null

  cred2="$AGENT_CHANNEL_STATE_DIR/credentials/agent-2.json"
  _t1_require_mcp_tools "$ac_bin" "$AGENT_CHANNEL_STATE_DIR" "$cred2" \
    "agent-channel mcp missing project_info (awaiting M3 mcp.rs)" \
    "project_info"

  local info_res
  info_res="$(python3 "$E2E_LIB_PY" mcp-call --bin "$ac_bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred2" --tool project_info --args '{}')"
  jq -e '
    .result.structuredContent.ok == true
    and .result.structuredContent.project_name == "alpha"
    and .result.structuredContent.leader_id == "1"
    and .result.structuredContent.is_leader == false
    and .result.structuredContent.branch_name == "mpa/agent-2"
    and (.result.structuredContent.workspace_path | length) > 0
    and (.result.structuredContent.hub_git_path | length) > 0
  ' <<< "$info_res" >/dev/null
}

t1_f04_03_mcp_project_peers() {
  unset MPA_DATA_DIR
  _t1_require_bin agent-channel "agent-channel binary required"
  _t1_require_bin mpa_project "mpa_project binary missing (awaiting M2 CLI)"
  _t1_require_bin mpa_agent "mpa_agent binary missing (awaiting M2 CLI)"
  e2e_skip_if_missing git "git binary missing"
  e2e_skip_if_missing python3 "python3 binary missing"
  e2e_skip_if_missing jq "jq binary missing"

  local ac_bin mp_bin ma_bin harness cred2
  ac_bin="$(_t1_bin_path agent-channel)"
  mp_bin="$(_t1_bin_path mpa_project)"
  ma_bin="$(_t1_bin_path mpa_agent)"
  export PATH="$(dirname "$ac_bin"):$(dirname "$mp_bin"):$(dirname "$ma_bin"):$PATH"
  harness="$(_t1_pick_harness)"

  e2e_render_memory_config
  e2e_init_git_repo "$E2E_REPOS_DIR/alpha" clean

  e2e_start_daemon --bin "$ac_bin" --memory-dir "$AGENT_MEMORY_DIR"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock" --timeout 15

  "$mp_bin" new --name alpha --location "$E2E_REPOS_DIR/alpha" >/dev/null
  "$ma_bin" spawn --name alice --id 1 >/dev/null
  "$ma_bin" spawn --name bob --id 2 >/dev/null
  "$ma_bin" spawn --name carol --id 3 >/dev/null
  "$ma_bin" hire --harness "$harness" --id 1 --project alpha --leader --role lead >/dev/null
  "$ma_bin" hire --harness "$harness" --id 2 --project alpha --role worker >/dev/null
  "$ma_bin" hire --harness "$harness" --id 3 --project alpha --role reviewer >/dev/null

  cred2="$AGENT_CHANNEL_STATE_DIR/credentials/agent-2.json"
  _t1_require_mcp_tools "$ac_bin" "$AGENT_CHANNEL_STATE_DIR" "$cred2" \
    "agent-channel mcp missing project_peers (awaiting M3 mcp.rs)" \
    "project_peers"

  local peers_res
  peers_res="$(python3 "$E2E_LIB_PY" mcp-call --bin "$ac_bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred2" --tool project_peers --args '{}')"
  jq -e '
    .result.structuredContent.ok == true
    and .result.structuredContent.project_name == "alpha"
    and .result.structuredContent.leader_id == "1"
    and ([.result.structuredContent.peers[].agent_id] | sort) == ["1", "2", "3"]
    and ([.result.structuredContent.peers[].agent_id] | index("0")) == null
    and (.result.structuredContent.peers | all((.role | length) > 0 and (.harness | length) > 0))
  ' <<< "$peers_res" >/dev/null
}

t1_f04_04_ask_human_and_question_status() {
  unset MPA_DATA_DIR
  _t1_require_bin agent-channel "agent-channel binary required"
  _t1_require_bin mpa_project "mpa_project binary missing (awaiting M2 CLI)"
  _t1_require_bin mpa_agent "mpa_agent binary missing (awaiting M2 CLI)"
  e2e_skip_if_missing git "git binary missing"
  e2e_skip_if_missing python3 "python3 binary missing"
  e2e_skip_if_missing jq "jq binary missing"

  local ac_bin mp_bin ma_bin harness cred1
  ac_bin="$(_t1_bin_path agent-channel)"
  mp_bin="$(_t1_bin_path mpa_project)"
  ma_bin="$(_t1_bin_path mpa_agent)"
  export PATH="$(dirname "$ac_bin"):$(dirname "$mp_bin"):$(dirname "$ma_bin"):$PATH"
  harness="$(_t1_pick_harness)"

  e2e_render_memory_config
  e2e_init_git_repo "$E2E_REPOS_DIR/alpha" clean

  e2e_start_daemon --bin "$ac_bin" --memory-dir "$AGENT_MEMORY_DIR"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock" --timeout 15

  "$mp_bin" new --name alpha --location "$E2E_REPOS_DIR/alpha" >/dev/null
  "$ma_bin" spawn --name alice --id 1 >/dev/null
  "$ma_bin" hire --harness "$harness" --id 1 --project alpha --leader >/dev/null

  cred1="$AGENT_CHANNEL_STATE_DIR/credentials/agent-1.json"
  _t1_require_mcp_tools "$ac_bin" "$AGENT_CHANNEL_STATE_DIR" "$cred1" \
    "agent-channel mcp missing ask_human/question_status (awaiting M3 mcp.rs)" \
    "ask_human" "question_status"

  local ask_res qid sq_res qst_res
  ask_res="$(python3 "$E2E_LIB_PY" mcp-call --bin "$ac_bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
    --tool ask_human --args '{"prompt":"Choose approach","kind":"decision","options":["Option A","Option B"],"request_id":"t1-f04-04-q1"}')"
  jq -e '.result.structuredContent.ok == true and .result.structuredContent.status == "pending"' <<< "$ask_res" >/dev/null
  qid="$(jq -er '.result.structuredContent.question_id' <<< "$ask_res")"

  sq_res="$(python3 "$E2E_LIB_PY" sqlite-check --db "$AGENT_CHANNEL_STATE_DIR/mailbox.sqlite3" \
    --query "SELECT id, project_name, asked_by, status FROM human_questions WHERE id='$qid'")"
  jq -e --arg qid "$qid" '
    .ok == true
    and (.query_result.rows | length) == 1
    and .query_result.rows[0] == [$qid, "alpha", "1", "pending"]
  ' <<< "$sq_res" >/dev/null

  qst_res="$(python3 "$E2E_LIB_PY" mcp-call --bin "$ac_bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
    --tool question_status --args "{\"question_id\":\"$qid\"}")"
  jq -e --arg qid "$qid" '
    .result.structuredContent.ok == true
    and .result.structuredContent.question.id == $qid
    and .result.structuredContent.question.status == "pending"
  ' <<< "$qst_res" >/dev/null
}

t1_f04_05_answer_human_question_persists() {
  unset MPA_DATA_DIR
  _t1_require_bin agent-channel "agent-channel binary required"
  _t1_require_bin mpa_project "mpa_project binary missing (awaiting M2 CLI)"
  _t1_require_bin mpa_agent "mpa_agent binary missing (awaiting M2 CLI)"
  e2e_skip_if_missing git "git binary missing"
  e2e_skip_if_missing python3 "python3 binary missing"
  e2e_skip_if_missing jq "jq binary missing"

  local ac_bin mp_bin ma_bin harness cred1
  ac_bin="$(_t1_bin_path agent-channel)"
  mp_bin="$(_t1_bin_path mpa_project)"
  ma_bin="$(_t1_bin_path mpa_agent)"
  export PATH="$(dirname "$ac_bin"):$(dirname "$mp_bin"):$(dirname "$ma_bin"):$PATH"
  harness="$(_t1_pick_harness)"

  e2e_render_memory_config
  e2e_init_git_repo "$E2E_REPOS_DIR/alpha" clean

  e2e_start_daemon --bin "$ac_bin" --memory-dir "$AGENT_MEMORY_DIR"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock" --timeout 15

  "$mp_bin" new --name alpha --location "$E2E_REPOS_DIR/alpha" >/dev/null
  "$ma_bin" spawn --name alice --id 1 >/dev/null
  "$ma_bin" hire --harness "$harness" --id 1 --project alpha --leader >/dev/null

  cred1="$AGENT_CHANNEL_STATE_DIR/credentials/agent-1.json"
  _t1_require_mcp_tools "$ac_bin" "$AGENT_CHANNEL_STATE_DIR" "$cred1" \
    "agent-channel mcp missing ask_human/question_status (awaiting M3 mcp.rs)" \
    "ask_human" "question_status"

  local ask_res qid qst_ans qst_restart
  ask_res="$(python3 "$E2E_LIB_PY" mcp-call --bin "$ac_bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
    --tool ask_human --args '{"prompt":"Choose approach","kind":"decision","options":["Option A","Option B"],"request_id":"t1-f04-05-q1"}')"
  qid="$(jq -er '.result.structuredContent.question_id' <<< "$ask_res")"

  "$mp_bin" answer --name alpha --qid "$qid" "Use option A" >/dev/null

  qst_ans="$(python3 "$E2E_LIB_PY" mcp-call --bin "$ac_bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
    --tool question_status --args "{\"question_id\":\"$qid\"}")"
  jq -e --arg qid "$qid" '
    .result.structuredContent.ok == true
    and .result.structuredContent.question.id == $qid
    and .result.structuredContent.question.status == "answered"
    and .result.structuredContent.question.answer_text == "Use option A"
    and .result.structuredContent.question.answered_by == "0"
  ' <<< "$qst_ans" >/dev/null

  kill -TERM "$E2E_DAEMON_PID"
  wait "$E2E_DAEMON_PID" || true

  e2e_start_daemon --bin "$ac_bin" --memory-dir "$AGENT_MEMORY_DIR" --log "$E2E_LOGS_DIR/daemon-restart.log"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock" --timeout 15

  qst_restart="$(python3 "$E2E_LIB_PY" mcp-call --bin "$ac_bin" --state-dir "$AGENT_CHANNEL_STATE_DIR" --cred-file "$cred1" \
    --tool question_status --args "{\"question_id\":\"$qid\"}")"
  jq -e --arg qid "$qid" '
    .result.structuredContent.ok == true
    and .result.structuredContent.question.id == $qid
    and .result.structuredContent.question.status == "answered"
    and .result.structuredContent.question.answer_text == "Use option A"
  ' <<< "$qst_restart" >/dev/null
}

# ==============================================================================
# Registration (20 Tier 1 Cases: T1-F01-01 .. T1-F04-05)
# ==============================================================================

e2e_register_test "T1-F01-01" "1" "F01" "t1_f01_01_git_sync_clean" \
  "Clean working tree & branch derives from origin/develop (or SKIP if origin/develop absent)"
e2e_register_test "T1-F01-02" "1" "F01" "t1_f01_02_cargo_lock_metadata" \
  "Cargo.lock exists, non-empty, cargo metadata --no-deps --locked --format-version 1 passes"
e2e_register_test "T1-F01-03" "1" "F01" "t1_f01_03_semver_alignment" \
  "Aligned semver across Cargo.toml and codex/agy/pi plugin manifests"
e2e_register_test "T1-F01-04" "1" "F01" "t1_f01_04_governance_ci_files" \
  "Required governance/CI files (LICENSE, AGENT.md, AGENTS.md, ci.yml, release.yml)"
e2e_register_test "T1-F01-05" "1" "F01" "t1_f01_05_no_secrets_or_state_tracked" \
  "Zero hardcoded secrets in plugins/docs and .agent-channel/ excluded from git ls-files"

e2e_register_test "T1-F02-01" "1" "F02" "t1_f02_01_dsh_poc_manifest" \
  "plugins/dsh/cordis.patch.yml schema + dsh --version / daily mode check"
e2e_register_test "T1-F02-02" "1" "F02" "t1_f02_02_pi_poc_extension" \
  "pi_check.mjs check-manifest + check-extension-legacy against running daemon"
e2e_register_test "T1-F02-03" "1" "F02" "t1_f02_03_codex_poc_manifest" \
  "plugins/codex/ JSON/TOML schema validation + codex --version check"
e2e_register_test "T1-F02-04" "1" "F02" "t1_f02_04_agy_poc_validate" \
  "plugins/agy/ JSON schema validation + agy plugin validate --strict ./plugins/agy"
e2e_register_test "T1-F02-05" "1" "F02" "t1_f02_05_mcp_roundtrip_two_agents" \
  "Dual-agent (id=1, id=2) MCP tools/list + whoami/send/receive/ack round-trip"

e2e_register_test "T1-F03-01" "1" "F03" "t1_f03_01_serve_roster_0700_sockets" \
  "agent-channel serve --roster in 0700 state dir -> Listening on ..., channel.sock, admin.sock"
e2e_register_test "T1-F03-02" "1" "F03" "t1_f03_02_auto_daemon_on_cli" \
  "mpa_project list auto-starts daemon in fresh 0700 state dir (admin.sock + mailbox.sqlite3)"
e2e_register_test "T1-F03-03" "1" "F03" "t1_f03_03_dynamic_spawn_without_restart" \
  "mpa_agent spawn --name alice --id 1 dynamically recognized without daemon restart + whoami"
e2e_register_test "T1-F03-04" "1" "F03" "t1_f03_04_health_uds_and_http_bearer" \
  "GET /api/v1/health over both admin.sock and --admin-http 127.0.0.1:0 (Bearer)"
e2e_register_test "T1-F03-05" "1" "F03" "t1_f03_05_sigterm_restart_persistence" \
  "SIGTERM + restart persistence of dynamically registered agent 1 and unacked inbox message"

e2e_register_test "T1-F04-01" "1" "F04" "t1_f04_01_sqlite_wal_and_tables" \
  "mailbox.sqlite3 WAL mode & all 11 required tables via e2e_lib.py sqlite-check"
e2e_register_test "T1-F04-02" "1" "F04" "t1_f04_02_mcp_project_info" \
  "MCP project_info as agent 2 returns ok: true, alpha, Leader 1, workspace/branch"
e2e_register_test "T1-F04-03" "1" "F04" "t1_f04_03_mcp_project_peers" \
  "MCP project_peers as agent 2 returns 1, 2, 3 excluding 0"
e2e_register_test "T1-F04-04" "1" "F04" "t1_f04_04_ask_human_and_question_status" \
  "Leader 1 ask_human -> pending qid in human_questions + question_status"
e2e_register_test "T1-F04-05" "1" "F04" "t1_f04_05_answer_human_question_persists" \
  "mpa_project answer -> question_status flips to answered + persists across restart"

if [[ "${BASH_SOURCE[0]}" == "${0}" ]]; then
  if [[ -z "${E2E_BIN_DIR:-}" ]]; then
    if [[ -f "$E2E_REPO_ROOT/target/release/agent-channel" && -x "$E2E_REPO_ROOT/target/release/agent-channel" ]]; then
      export E2E_BIN_DIR="$E2E_REPO_ROOT/target/release"
    elif [[ -f "$E2E_REPO_ROOT/target/debug/agent-channel" && -x "$E2E_REPO_ROOT/target/debug/agent-channel" ]]; then
      export E2E_BIN_DIR="$E2E_REPO_ROOT/target/debug"
    fi
  fi
  e2e_dispatch_registered
fi
