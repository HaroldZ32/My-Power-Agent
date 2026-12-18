#!/usr/bin/env bash
# Tier 2 boundary, corner, and negative opaque-box E2E tests for E3-M1:
#   F01: Git Sync & Compliance (T2-F01-01 .. T2-F01-05)
#   F02: Phase 0 4-Harness PoCs (T2-F02-01 .. T2-F02-05)
#   F15: Pi & DSH Adapters + 3-State Plugins (T2-F15-01 .. T2-F15-05)
#   F16: Codex & AGY Adapters + 3-State Plugins (T2-F16-01 .. T2-F16-05)

declare -F e2e_register_test >/dev/null || source "${BASH_SOURCE[0]%/*}/../lib/common.sh"

# Capture host CARGO_HOME / RUSTUP_HOME before e2e_setup_env overwrites HOME.
_T2_ORIG_HOME="${HOME:-}"
_T2_ORIG_CARGO_HOME="${CARGO_HOME:-${_T2_ORIG_HOME:+${_T2_ORIG_HOME}/.cargo}}"
_T2_ORIG_RUSTUP_HOME="${RUSTUP_HOME:-${_T2_ORIG_HOME:+${_T2_ORIG_HOME}/.rustup}}"

_t2_skip() {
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

_t2_require_bin() {
  local bin_name="$1"
  local reason="${2:-missing executable binary: $bin_name}"
  if [[ -n "${E2E_BIN_DIR:-}" && -f "$E2E_BIN_DIR/$bin_name" && -x "$E2E_BIN_DIR/$bin_name" ]]; then
    return 0
  fi
  if e2e_probe_cmd "$bin_name" >/dev/null 2>&1; then
    return 0
  fi
  _t2_skip "$reason"
}

_t2_bin_path() {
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

_t2_sha256() {
  local file_path="$1"
  if command -v sha256sum >/dev/null 2>&1; then
    sha256sum "$file_path" | awk '{print $1}'
  else
    shasum -a 256 "$file_path" | awk '{print $1}'
  fi
}

_t2_write_cred_file() {
  local path="$1"
  local agent_id="$2"
  local token="$3"
  mkdir -p -m 0700 "$(dirname "$path")"
  jq -n --arg id "$agent_id" --arg tok "$token" '{agent_id: $id, token: $tok}' > "$path"
  chmod 0600 "$path"
}

_t2_real_user_home() {
  if [[ -n "${_T2_ORIG_HOME:-}" && -d "$_T2_ORIG_HOME" ]]; then
    printf '%s\n' "$_T2_ORIG_HOME"
    return 0
  fi
  python3 -c 'import os, pwd; print(pwd.getpwuid(os.getuid()).pw_dir)'
}

_t2_prepend_bin_dir() {
  local extra="$1"
  if [[ -n "$extra" && ":$PATH:" != *":$extra:"* ]]; then
    export PATH="$extra:$PATH"
  fi
}

# ==============================================================================
# Feature F01: Git Sync & Compliance (T2-F01-01 .. T2-F01-05)
# ==============================================================================

t2_f01_01_mismatched_pi_version_rejected() {
  e2e_skip_if_missing jq "jq binary missing"
  e2e_skip_if_missing node "node binary missing"
  e2e_skip_if_missing python3 "python3 binary missing"

  local tmp_repo="$E2E_TMP_ROOT/repo_ver"
  mkdir -p \
    "$tmp_repo/plugins/codex/.codex-plugin" \
    "$tmp_repo/plugins/agy" \
    "$tmp_repo/plugins/pi/extensions"

  cp "$E2E_REPO_ROOT/Cargo.toml" "$tmp_repo/Cargo.toml"
  cp "$E2E_REPO_ROOT/plugins/codex/.codex-plugin/plugin.json" "$tmp_repo/plugins/codex/.codex-plugin/plugin.json"
  cp "$E2E_REPO_ROOT/plugins/agy/plugin.json" "$tmp_repo/plugins/agy/plugin.json"
  cp "$E2E_REPO_ROOT/plugins/pi/package.json" "$tmp_repo/plugins/pi/package.json"
  cp "$E2E_REPO_ROOT/plugins/pi/mcp.json" "$tmp_repo/plugins/pi/mcp.json"
  cp "$E2E_REPO_ROOT/plugins/pi/extensions/agent-channel.js" "$tmp_repo/plugins/pi/extensions/agent-channel.js"

  _check_version_alignment() {
    local repo_dir="$1"
    local cargo_ver codex_ver agy_ver pi_ver
    cargo_ver="$(python3 -c 'import tomllib, sys; print(tomllib.load(open(sys.argv[1], "rb"))["package"]["version"])' "$repo_dir/Cargo.toml")"
    codex_ver="$(jq -er .version "$repo_dir/plugins/codex/.codex-plugin/plugin.json")"
    agy_ver="$(jq -er .version "$repo_dir/plugins/agy/plugin.json")"
    pi_ver="$(jq -er .version "$repo_dir/plugins/pi/package.json")"
    if [[ "$codex_ver" != "$cargo_ver" || "$agy_ver" != "$cargo_ver" || "$pi_ver" != "$cargo_ver" ]]; then
      echo "Version mismatch: cargo=$cargo_ver codex=$codex_ver agy=$agy_ver pi=$pi_ver" >&2
      return 1
    fi
  }

  # Baseline temp copy must pass both checks before mutation.
  _check_version_alignment "$tmp_repo"
  node "$E2E_PI_CHECK_MJS" check-manifest --repo "$tmp_repo" >/dev/null

  # Mutate plugins/pi/package.json version to "9.9.9".
  jq '.version = "9.9.9"' "$tmp_repo/plugins/pi/package.json" > "$tmp_repo/plugins/pi/package.json.tmp"
  mv -f "$tmp_repo/plugins/pi/package.json.tmp" "$tmp_repo/plugins/pi/package.json"

  local align_err="" align_rc=0
  set +e
  align_err="$(_check_version_alignment "$tmp_repo" 2>&1)"
  align_rc=$?
  set -e
  if (( align_rc == 0 )); then
    echo "Expected release version alignment check to fail on pi=9.9.9" >&2
    return 1
  fi
  e2e_assert_contains "$align_err" "pi=9.9.9" "alignment check must report mismatched pi version"

  local pi_err="" pi_rc=0
  set +e
  pi_err="$(node "$E2E_PI_CHECK_MJS" check-manifest --repo "$tmp_repo" 2>&1)"
  pi_rc=$?
  set -e
  if (( pi_rc == 0 )); then
    echo "Expected pi_check.mjs check-manifest to fail on pi=9.9.9" >&2
    return 1
  fi
  e2e_assert_contains "$pi_err" "9.9.9" "pi_check.mjs must report mismatched 9.9.9 version"
}

t2_f01_02_cargo_lock_out_of_sync_rejected() {
  e2e_skip_if_missing cargo "cargo binary missing"
  e2e_skip_if_missing rustc "rustc binary missing"
  e2e_skip_if_missing python3 "python3 binary missing"

  local real_home cargo_home rustup_home
  real_home="$(_t2_real_user_home)"
  cargo_home="${_T2_ORIG_CARGO_HOME:-${real_home}/.cargo}"
  rustup_home="${_T2_ORIG_RUSTUP_HOME:-${real_home}/.rustup}"

  local host_triple
  host_triple="$(CARGO_HOME="$cargo_home" RUSTUP_HOME="$rustup_home" rustc -vV | sed -n 's/^host: //p')"
  [[ -n "$host_triple" ]] || { echo "Failed to determine rustc host triple" >&2; return 1; }

  local probe_dir="$E2E_TMP_ROOT/cargo_probe"
  mkdir -p "$probe_dir"
  cp "$E2E_REPO_ROOT/Cargo.toml" "$probe_dir/Cargo.toml"
  cp "$E2E_REPO_ROOT/Cargo.lock" "$probe_dir/Cargo.lock"

  # Dynamically parse [lib] and [[bin]] (plus any explicit test/bench/example) paths from Cargo.toml
  # and touch minimal stub .rs files so cargo metadata resolves the full lockfile without touching workspace.
  python3 - "$probe_dir/Cargo.toml" <<'PYEOF'
import pathlib
import sys
import tomllib

cargo_path = pathlib.Path(sys.argv[1])
probe_dir = cargo_path.parent
data = tomllib.loads(cargo_path.read_text(encoding="utf-8"))

stubs = []
lib_tbl = data.get("lib")
if isinstance(lib_tbl, dict) and isinstance(lib_tbl.get("path"), str):
    stubs.append((lib_tbl["path"], "// E2E cargo_probe lib stub\n"))

for section, body in (
    ("bin", "fn main() {}\n"),
    ("example", "fn main() {}\n"),
    ("test", "// E2E test stub\n"),
    ("bench", "// E2E bench stub\n"),
):
    entries = data.get(section)
    if isinstance(entries, list):
        for entry in entries:
            if isinstance(entry, dict) and isinstance(entry.get("path"), str):
                stubs.append((entry["path"], body))

if not stubs:
    stubs = [("src/lib.rs", "// stub\n"), ("src/main.rs", "fn main() {}\n")]

for rel, body in stubs:
    target = probe_dir / rel
    target.parent.mkdir(parents=True, exist_ok=True)
    target.write_text(body, encoding="utf-8")
PYEOF

  local ws_lock_before ws_lock_after
  ws_lock_before="$(_t2_sha256 "$E2E_REPO_ROOT/Cargo.lock")"

  # Unmodified copy must pass with --locked --offline --filter-platform "$host_triple".
  local base_out="" base_rc=0
  set +e
  base_out="$(CARGO_HOME="$cargo_home" RUSTUP_HOME="$rustup_home" \
    cargo metadata --manifest-path "$probe_dir/Cargo.toml" --locked --offline --filter-platform "$host_triple" --format-version 1 2>&1)"
  base_rc=$?
  set -e
  if (( base_rc != 0 )); then
    echo "Baseline cargo metadata --locked --offline failed (rc=$base_rc): $base_out" >&2
    return 1
  fi

  # Modify temp Cargo.toml so it is out of sync with temp Cargo.lock (bump version + add uncached dep).
  python3 - "$probe_dir/Cargo.toml" <<'PYEOF'
import pathlib, re, sys
p = pathlib.Path(sys.argv[1])
txt = p.read_text(encoding="utf-8")
new_txt, n = re.subn(r'(?m)^version\s*=\s*"[^"]+"', 'version = "9.9.9"', txt, count=1)
assert n == 1, "expected version line in Cargo.toml"
p.write_text(new_txt, encoding="utf-8")
PYEOF

  local bad_out="" bad_rc=0
  set +e
  bad_out="$(CARGO_HOME="$cargo_home" RUSTUP_HOME="$rustup_home" \
    cargo metadata --manifest-path "$probe_dir/Cargo.toml" --locked --offline --filter-platform "$host_triple" --format-version 1 2>&1)"
  bad_rc=$?
  set -e
  if (( bad_rc == 0 )); then
    echo "Expected cargo metadata --locked to fail when Cargo.toml version != Cargo.lock" >&2
    return 1
  fi
  e2e_assert_contains "$bad_out" "--locked" "cargo metadata failure must cite --locked / Cargo.lock"

  ws_lock_after="$(_t2_sha256 "$E2E_REPO_ROOT/Cargo.lock")"
  e2e_assert_eq "$ws_lock_after" "$ws_lock_before" "workspace Cargo.lock must never be modified"
}

t2_f01_03_invalid_release_tag_rejected() {
  local rel_yml="$E2E_REPO_ROOT/.github/workflows/release.yml"
  [[ -s "$rel_yml" ]] || { echo "Missing $rel_yml" >&2; return 1; }

  local tag_re='^v[0-9]+\.[0-9]+\.[0-9]+$'
  grep -qF "$tag_re" "$rel_yml" || { echo "release.yml missing expected tag regex $tag_re" >&2; return 1; }

  _validate_release_tag() {
    local t="$1"
    [[ "$t" =~ ^v[0-9]+\.[0-9]+\.[0-9]+$ ]]
  }

  _validate_release_tag "v0.1.0" || { echo "Valid tag v0.1.0 failed regex check" >&2; return 1; }

  local bad_tag
  for bad_tag in "release-1" "0.1.0" "v0.1" "v0.1.0-alpha" ""; do
    if _validate_release_tag "$bad_tag"; then
      echo "Invalid tag '$bad_tag' unexpectedly matched $tag_re" >&2
      return 1
    fi
  done
}

t2_f01_04_missing_mandatory_compliance_file_rejected() {
  local rel_yml="$E2E_REPO_ROOT/.github/workflows/release.yml"
  [[ -s "$rel_yml" ]] || { echo "Missing $rel_yml" >&2; return 1; }
  local rel_txt
  rel_txt="$(cat "$rel_yml")"
  e2e_assert_contains "$rel_txt" "LICENSE" "release.yml must package LICENSE"
  e2e_assert_contains "$rel_txt" "AGENT.md" "release.yml must package AGENT.md"
  e2e_assert_contains "$rel_txt" "AGENTS.md" "release.yml must package AGENTS.md"

  local stage="$E2E_TMP_ROOT/stage"
  mkdir -p "$stage"
  cp "$E2E_REPO_ROOT/LICENSE" "$E2E_REPO_ROOT/AGENT.md" "$E2E_REPO_ROOT/AGENTS.md" \
     "$E2E_REPO_ROOT/README.md" "$E2E_REPO_ROOT/README.zh-CN.md" "$stage/"
  cp -R "$E2E_REPO_ROOT/plugins" "$E2E_REPO_ROOT/docs" "$E2E_REPO_ROOT/.claude-plugin" "$stage/"

  _verify_staging_dir() {
    local dir="$1"
    local req
    for req in LICENSE AGENT.md AGENTS.md README.md README.zh-CN.md; do
      if [[ ! -s "$dir/$req" ]]; then
        echo "Packaging verification failed: missing mandatory file $req" >&2
        return 1
      fi
    done
    local d
    for d in plugins docs .claude-plugin; do
      if [[ ! -d "$dir/$d" ]]; then
        echo "Packaging verification failed: missing mandatory directory $d" >&2
        return 1
      fi
    done
  }

  # Baseline staging directory passes.
  _verify_staging_dir "$stage"

  # Remove LICENSE -> fails reporting LICENSE.
  rm -f "$stage/LICENSE"
  local out_lic="" rc_lic=0
  set +e
  out_lic="$(_verify_staging_dir "$stage" 2>&1)"
  rc_lic=$?
  set -e
  if (( rc_lic == 0 )); then
    echo "Expected staging verification to fail when LICENSE is missing" >&2
    return 1
  fi
  e2e_assert_contains "$out_lic" "LICENSE" "missing LICENSE must be reported"

  # Restore LICENSE and remove AGENT.md -> fails reporting AGENT.md.
  cp "$E2E_REPO_ROOT/LICENSE" "$stage/LICENSE"
  rm -f "$stage/AGENT.md"
  local out_agent="" rc_agent=0
  set +e
  out_agent="$(_verify_staging_dir "$stage" 2>&1)"
  rc_agent=$?
  set -e
  if (( rc_agent == 0 )); then
    echo "Expected staging verification to fail when AGENT.md is missing" >&2
    return 1
  fi
  e2e_assert_contains "$out_agent" "AGENT.md" "missing AGENT.md must be reported"
}

t2_f01_05_malformed_agy_plugin_json_rejected() {
  e2e_skip_if_missing jq "jq binary missing"

  local bad_dir="$E2E_TMP_ROOT/agy_bad"
  mkdir -p "$bad_dir"
  cp "$E2E_REPO_ROOT/plugins/agy/plugin.json" "$bad_dir/plugin.json"

  local ok_ver
  ok_ver="$(jq -er .version "$bad_dir/plugin.json")"
  [[ -n "$ok_ver" ]] || { echo "Baseline plugins/agy/plugin.json missing .version" >&2; return 1; }

  printf '{"name": "agent-channel", "version": \n' > "$bad_dir/plugin.json"
  local jq_err="" jq_rc=0
  set +e
  jq_err="$(jq -er .version "$bad_dir/plugin.json" 2>&1)"
  jq_rc=$?
  set -e
  if (( jq_rc == 0 )); then
    echo "Expected jq -er .version to fail on malformed JSON" >&2
    return 1
  fi
  e2e_assert_contains "$jq_err" "parse error" "jq must report JSON parse error"
}

# ==============================================================================
# Feature F02: Phase 0 4-Harness PoCs (T2-F02-01 .. T2-F02-05)
# ==============================================================================

t2_f02_01_pi_nonexistent_bin_clean_reject() {
  e2e_skip_if_missing node "node 24+ required"
  e2e_skip_if_missing python3 "python3 binary missing"

  local ext_path="$E2E_REPO_ROOT/plugins/pi/extensions/agent-channel.js"
  local bad_bin="/nonexistent/bin-t2-f02-01"

  node - "$ext_path" "$bad_bin" <<'MJS_EOF'
import assert from "node:assert/strict";
import { pathToFileURL } from "node:url";

const [extPath, badBin] = process.argv.slice(2);
const mod = await import(pathToFileURL(extPath).href);

const savedBin = process.env.AGENT_CHANNEL_BIN;
process.env.AGENT_CHANNEL_BIN = badBin;
try {
  // 1. Legacy registerTool bridge must reject with descriptive spawn error.
  const mockPi = {
    registerTool() {},
    on() {},
  };
  await assert.rejects(
    () => mod.default(mockPi),
    (err) => {
      assert.ok(err instanceof Error, "expected Error instance");
      assert.match(err.message, /Failed to spawn/i);
      assert.ok(err.message.includes(badBin), `missing badBin in: ${err.message}`);
      assert.match(err.message, /AGENT_CHANNEL_BIN/i);
      return true;
    },
  );

  // 2. Direct AgentChannelMcpClient must also reject cleanly and close with no hung child.
  const client = new mod.AgentChannelMcpClient({
    env: { ...process.env, AGENT_CHANNEL_BIN: badBin },
  });
  try {
    await assert.rejects(
      () => client.listTools(),
      /Failed to spawn|ENOENT|AGENT_CHANNEL_BIN/i,
    );
  } finally {
    await client.close();
  }
} finally {
  if (savedBin === undefined) {
    delete process.env.AGENT_CHANNEL_BIN;
  } else {
    process.env.AGENT_CHANNEL_BIN = savedBin;
  }
}
MJS_EOF

  python3 "$E2E_LIB_PY" orphan-check --pattern "$bad_bin" --expect-none >/dev/null
}

t2_f02_02_pi_invalid_exposure_ignored() {
  e2e_skip_if_missing node "node 24+ required"

  local ext_path="$E2E_REPO_ROOT/plugins/pi/extensions/agent-channel.js"
  node "$E2E_PI_CHECK_MJS" check-extension-static --ext "$ext_path" >/dev/null

  node - "$ext_path" <<'MJS_EOF'
import assert from "node:assert/strict";
import { pathToFileURL } from "node:url";

const [extPath] = process.argv.slice(2);
const mod = await import(pathToFileURL(extPath).href);

for (const badMode of ["invalid_mode", "", "   ", "DIRECT"]) {
  const cfg = mod.buildServerConfig({ AGENT_CHANNEL_PI_EXPOSURE: badMode });
  assert.equal(cfg.exposure, undefined, `invalid mode ${JSON.stringify(badMode)} must yield undefined exposure`);
  assert.equal(Object.hasOwn(cfg, "exposure"), false, "exposure property must be omitted when invalid");
  assert.equal(cfg.command, "agent-channel");
  assert.deepEqual(cfg.args, ["mcp"]);
}
MJS_EOF
}

t2_f02_03_pi_empty_id_token_falls_back_to_cred_file() {
  _t2_require_bin agent-channel "agent-channel binary required"
  e2e_skip_if_missing node "node 24+ required"
  e2e_skip_if_missing python3 "python3 binary missing"
  e2e_skip_if_missing jq "jq binary missing"

  local bin_path cred1
  bin_path="$(_t2_bin_path agent-channel)"
  cred1="$E2E_TMP_ROOT/cred1.json"
  _t2_write_cred_file "$cred1" "1" "e2e_tok_agent_1_alpha_00000000000000000000000000000001"

  e2e_render_memory_config
  e2e_start_daemon --bin "$bin_path" --roster "$E2E_FIXTURES_DIR/roster.legacy.json" --memory-dir "$AGENT_MEMORY_DIR"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock" --timeout 15

  local ext_path="$E2E_REPO_ROOT/plugins/pi/extensions/agent-channel.js"
  node - "$ext_path" "$bin_path" "$AGENT_CHANNEL_STATE_DIR" "$cred1" <<'MJS_EOF'
import assert from "node:assert/strict";
import { pathToFileURL } from "node:url";

const [extPath, binPath, stateDir, credFile] = process.argv.slice(2);
const mod = await import(pathToFileURL(extPath).href);

const testEnv = {
  AGENT_CHANNEL_BIN: binPath,
  AGENT_CHANNEL_STATE_DIR: stateDir,
  AGENT_CHANNEL_CREDENTIALS_FILE: credFile,
  AGENT_CHANNEL_ID: "",
  AGENT_CHANNEL_TOKEN: "",
};

const forwarded = mod.buildChannelEnv(testEnv);
assert.deepEqual(forwarded, {
  AGENT_CHANNEL_STATE_DIR: stateDir,
  AGENT_CHANNEL_CREDENTIALS_FILE: credFile,
});
assert.equal(Object.hasOwn(forwarded, "AGENT_CHANNEL_ID"), false);
assert.equal(Object.hasOwn(forwarded, "AGENT_CHANNEL_TOKEN"), false);

const saved = { ...process.env };
Object.assign(process.env, testEnv);
delete process.env.AGENT_CHANNEL_PI_TOOL_PREFIX;

const tools = new Map();
const handlers = new Map();
const mockPi = {
  registerTool(def) {
    tools.set(def.name, def);
  },
  on(ev, fn) {
    if (!handlers.has(ev)) handlers.set(ev, []);
    handlers.get(ev).push(fn);
  },
};

try {
  await mod.default(mockPi);
  const whoami = tools.get("mcp__agent_channel__whoami");
  assert.ok(whoami, "mcp__agent_channel__whoami must be registered");
  const res = await whoami.execute("call-1", {});
  assert.equal(res.isError, undefined, `unexpected error: ${JSON.stringify(res)}`);
  assert.equal(res.details.ok, true);
  assert.equal(res.details.agent_id, "1");
} finally {
  for (const fn of handlers.get("session_shutdown") ?? []) {
    await fn({}, {});
  }
  for (const k of Object.keys(process.env)) {
    if (!(k in saved)) delete process.env[k];
  }
  Object.assign(process.env, saved);
}
MJS_EOF
}

t2_f02_04_agy_validate_missing_agent_channel_on_path() {
  e2e_skip_if_missing agy "agy binary missing"
  e2e_skip_if_missing jq "jq binary missing"

  local agy_probe _st _found agy_bin
  agy_probe="$(e2e_probe_cmd agy || true)"
  IFS='|' read -r _st _found agy_bin <<< "$agy_probe"
  [[ -n "$agy_bin" && -x "$agy_bin" ]] || { echo "Failed to resolve agy executable" >&2; return 1; }

  local no_chan_dir="$E2E_TMP_ROOT/no_chan_bin"
  mkdir -p -m 0700 "$no_chan_dir"
  ln -sf "$agy_bin" "$no_chan_dir/agy"

  local sanitized_path="$no_chan_dir" d
  local -a path_dirs=()
  IFS=':' read -ra path_dirs <<< "${PATH:-}"
  for d in "${path_dirs[@]}"; do
    [[ -n "$d" ]] || continue
    if [[ -e "$d/agent-channel" || -L "$d/agent-channel" ]]; then
      continue
    fi
    sanitized_path="${sanitized_path}:${d}"
  done

  if PATH="$sanitized_path" command -v agent-channel >/dev/null 2>&1; then
    echo "Sanitized PATH unexpectedly still exposes agent-channel" >&2
    return 1
  fi

  local val_out="" val_rc=0
  set +e
  val_out="$(PATH="$sanitized_path" agy plugin validate --strict --json "$E2E_REPO_ROOT/plugins/agy" 2>&1)"
  val_rc=$?
  set -e
  if (( val_rc == 0 )); then
    echo "Expected agy plugin validate --strict to fail when agent-channel is missing from PATH" >&2
    return 1
  fi
  e2e_assert_contains "$val_out" "agent-channel" "validation output must mention missing agent-channel executable"
  e2e_assert_contains "$val_out" "mcp_config.json" "validation output must reference mcp_config.json"
}

t2_f02_05_forged_nonce_fails_handshake_no_captain() {
  e2e_skip_if_missing node "node 24+ required"
  _t2_require_bin agent-channel "agent-channel binary required"
  e2e_skip_if_missing jq "jq binary missing"

  local bin_path ext_path cred1
  bin_path="$(_t2_bin_path agent-channel)"
  ext_path="$E2E_REPO_ROOT/plugins/pi/extensions/agent-channel.js"
  cred1="$E2E_TMP_ROOT/cred1.json"
  _t2_write_cred_file "$cred1" "1" "e2e_tok_agent_1_alpha_00000000000000000000000000000001"

  e2e_render_memory_config
  e2e_start_daemon --bin "$bin_path" --roster "$E2E_FIXTURES_DIR/roster.legacy.json" --memory-dir "$AGENT_MEMORY_DIR"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock" --timeout 15

  # Probe M4 3-state capability via subagent mode (nonce-independent) so fail-closed
  # invalid-nonce handling does not trigger a false-skip after M4 lands.
  local probe_out="" probe_rc=0 reason=""
  set +e
  probe_out="$(node "$E2E_PI_CHECK_MJS" check-three-state \
    --ext "$ext_path" \
    --mode subagent \
    --role worker \
    --bin "$bin_path" \
    --allow-baseline 2>&1)"
  probe_rc=$?
  set -e
  if (( probe_rc == 2 )); then
    reason="$(printf '%s' "$probe_out" | jq -r '.reason // "M4 3-state MPA_SESSION_NONCE handshake not yet implemented"' 2>/dev/null || echo "M4 3-state MPA_SESSION_NONCE handshake not yet implemented")"
    _t2_skip "$reason"
  elif (( probe_rc != 0 )); then
    echo "$probe_out" >&2
    return "$probe_rc"
  fi
  if ! grep -q "MPA_SESSION_NONCE" "$ext_path"; then
    _t2_skip "Extension does not yet implement 3-state MPA_SESSION_NONCE hooks"
  fi

  # Post-M4: forged MPA_SESSION_NONCE="bad-nonce" must fail handshake and NOT activate Captain mode.
  node - "$ext_path" "$bin_path" "$AGENT_CHANNEL_STATE_DIR" "$cred1" <<'MJS_EOF'
import assert from "node:assert/strict";
import { pathToFileURL } from "node:url";

const [extPath, binPath, stateDir, credFile] = process.argv.slice(2);
const mod = await import(pathToFileURL(extPath).href);

const saved = { ...process.env };
process.env.AGENT_CHANNEL_BIN = binPath;
process.env.AGENT_CHANNEL_STATE_DIR = stateDir;
process.env.AGENT_CHANNEL_CREDENTIALS_FILE = credFile;
process.env.MPA_SESSION_NONCE = "bad-nonce";
process.env.MPA_ROLE = "captain";

const registeredMcp = [];
const excludedTools = new Set();
const activeToolsHistory = [];
const handlers = new Map();
const mockPi = {
  registerMcpServer(name, cfg) {
    registeredMcp.push({ name, cfg });
  },
  excludeTools(list) {
    for (const t of list ?? []) excludedTools.add(t);
  },
  setActiveTools(tools) {
    activeToolsHistory.push(tools);
  },
  on(ev, fn) {
    if (!handlers.has(ev)) handlers.set(ev, []);
    handlers.get(ev).push(fn);
  },
};

let threw = false;
try {
  await mod.default(mockPi);
} catch {
  threw = true;
}

try {
  const hasSubagent = registeredMcp.some((m) => m.name === "mpa_subagent" || m.name === "mpa-subagent");
  assert.equal(hasSubagent, false, "forged nonce must NOT mount mpa_subagent");
  if (!threw) {
    // If extension did not throw, it must NOT have activated Captain tool blocking.
    assert.equal(excludedTools.size, 0, "forged nonce must NOT exclude any tools");
    assert.equal(activeToolsHistory.length, 0, "forged nonce must NOT call setActiveTools");
    const toolCallHandlers = handlers.get("tool_call") ?? [];
    assert.equal(toolCallHandlers.length, 0, "forged nonce must NOT register tool_call guard");
  }
} finally {
  for (const k of Object.keys(process.env)) {
    if (!(k in saved)) delete process.env[k];
  }
  Object.assign(process.env, saved);
}
MJS_EOF
}

# ==============================================================================
# Feature F15: Pi & DSH Adapters + 3-State Plugins (T2-F15-01 .. T2-F15-05)
# ==============================================================================

t2_f15_01_pi_captain_blocks_native_rw_and_bash() {
  e2e_skip_if_missing node "node 24+ required"
  _t2_require_bin agent-channel "agent-channel binary required"
  e2e_skip_if_missing jq "jq binary missing"

  local bin_path ext_path
  bin_path="$(_t2_bin_path agent-channel)"
  ext_path="$E2E_REPO_ROOT/plugins/pi/extensions/agent-channel.js"

  # Probe M4 Pi 3-state readiness via subagent mode (nonce-independent) so fail-closed
  # Captain nonce validation never causes a false-skip or fails on an unregistered literal nonce.
  local probe_out="" probe_rc=0 reason=""
  set +e
  probe_out="$(node "$E2E_PI_CHECK_MJS" check-three-state \
    --ext "$ext_path" \
    --mode subagent \
    --role worker \
    --bin "$bin_path" \
    --allow-baseline 2>&1)"
  probe_rc=$?
  set -e
  if (( probe_rc == 2 )); then
    reason="$(printf '%s' "$probe_out" | jq -r '.reason // "Extension does not yet implement 3-state MPA_SESSION_NONCE hooks in plugins/pi/extensions/agent-channel.js"' 2>/dev/null || echo "Extension does not yet implement 3-state MPA_SESSION_NONCE hooks in plugins/pi/extensions/agent-channel.js")"
    _t2_skip "$reason"
  elif (( probe_rc != 0 )); then
    echo "$probe_out" >&2
    return "$probe_rc"
  fi
  if ! grep -q "MPA_SESSION_NONCE" "$ext_path"; then
    _t2_skip "Extension does not yet implement 3-state MPA_SESSION_NONCE hooks in plugins/pi/extensions/agent-channel.js"
  fi

  _t2_require_bin mpa_agent "mpa_agent binary required to mint valid MPA_SESSION_NONCE"
  _t2_require_bin mpa_project "mpa_project binary required to mint valid MPA_SESSION_NONCE"
  e2e_skip_if_missing python3 "python3 binary missing"
  e2e_skip_if_missing git "git binary missing"

  local mp_bin ma_bin
  mp_bin="$(_t2_bin_path mpa_project)"
  ma_bin="$(_t2_bin_path mpa_agent)"
  _t2_prepend_bin_dir "$(dirname "$bin_path")"
  _t2_prepend_bin_dir "$(dirname "$mp_bin")"
  _t2_prepend_bin_dir "$(dirname "$ma_bin")"

  # Keep MPA_HOST_MODE=off so mpa_agent hire mints an authentic Captain session_nonce
  # in SQLite and parks idle without launching a live Pi host that would consume it.
  export MPA_HOST_MODE=off
  e2e_render_memory_config
  e2e_start_daemon --bin "$bin_path" --memory-dir "$AGENT_MEMORY_DIR"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock" --timeout 15

  e2e_init_git_repo "$E2E_REPOS_DIR/zzz_pi_cap" clean 1
  "$mp_bin" new --name p_pi_cap --location "$E2E_REPOS_DIR/zzz_pi_cap" >/dev/null
  "$ma_bin" spawn --name cap_pi --id 1 >/dev/null
  local hire_json=""
  hire_json="$("$ma_bin" --json hire --harness pi --id 1 --project p_pi_cap --leader)"

  local valid_nonce="" cred1=""
  valid_nonce="$(jq -er '.session_nonce // empty' <<< "$hire_json" 2>/dev/null || true)"
  if [[ -f "$AGENT_CHANNEL_STATE_DIR/credentials/agent-1.json" ]]; then
    cred1="$AGENT_CHANNEL_STATE_DIR/credentials/agent-1.json"
  else
    cred1="$AGENT_CHANNEL_STATE_DIR/credentials/1.json"
  fi
  [[ -n "$valid_nonce" ]] || { echo "Failed to capture minted session_nonce from mpa_agent --json hire: $hire_json" >&2; return 1; }
  [[ -f "$cred1" ]] || { echo "Missing spawned credential file: $cred1" >&2; return 1; }

  local out=""
  out="$(node "$E2E_PI_CHECK_MJS" check-three-state \
    --ext "$ext_path" \
    --mode captain \
    --bin "$bin_path" \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred "$cred1" \
    --nonce "$valid_nonce")"

  jq -e '.ok == true and .mode == "captain"' <<< "$out" >/dev/null
}

t2_f15_02_pi_subagent_blocks_native_sync_bash() {
  e2e_skip_if_missing node "node 24+ required"
  _t2_require_bin agent-channel "agent-channel binary required"
  e2e_skip_if_missing jq "jq binary missing"

  local bin_path ext_path
  bin_path="$(_t2_bin_path agent-channel)"
  ext_path="$E2E_REPO_ROOT/plugins/pi/extensions/agent-channel.js"

  local worker_out="" worker_rc=0 reason=""
  set +e
  worker_out="$(node "$E2E_PI_CHECK_MJS" check-three-state \
    --ext "$ext_path" \
    --mode subagent \
    --role worker \
    --bin "$bin_path" \
    --allow-baseline 2>&1)"
  worker_rc=$?
  set -e
  if (( worker_rc == 2 )); then
    reason="$(printf '%s' "$worker_out" | jq -r '.reason // "Pi 3-state Subagent hooks not yet implemented in plugins/pi/extensions/agent-channel.js"' 2>/dev/null || echo "Pi 3-state Subagent hooks not yet implemented in plugins/pi/extensions/agent-channel.js")"
    _t2_skip "$reason"
  elif (( worker_rc != 0 )); then
    echo "$worker_out" >&2
    return "$worker_rc"
  fi
  jq -e '.ok == true and .mode == "subagent" and .role == "worker"' <<< "$worker_out" >/dev/null

  local reader_out=""
  reader_out="$(node "$E2E_PI_CHECK_MJS" check-three-state \
    --ext "$ext_path" \
    --mode subagent \
    --role reader \
    --bin "$bin_path")"
  jq -e '.ok == true and .mode == "subagent" and .role == "reader"' <<< "$reader_out" >/dev/null

  # Verify exec-mcp mounting and credential stripping even when parent env sets AGENT_CHANNEL_*.
  node - "$ext_path" "$bin_path" <<'MJS_EOF'
import assert from "node:assert/strict";
import { pathToFileURL } from "node:url";

const [extPath, binPath] = process.argv.slice(2);
const mod = await import(pathToFileURL(extPath).href);

const saved = { ...process.env };
process.env.AGENT_CHANNEL_BIN = binPath;
process.env.AGENT_CHANNEL_ID = "1";
process.env.AGENT_CHANNEL_TOKEN = "leaked-token";
process.env.AGENT_CHANNEL_STATE_DIR = "/tmp/leaked-state";
process.env.AGENT_CHANNEL_CREDENTIALS_FILE = "/tmp/leaked-cred.json";
process.env.MPA_SESSION_NONCE = "t2-f15-02-nonce";
process.env.MPA_ROLE = "subagent";
process.env.MPA_SUBAGENT_ROLE = "worker";

const registeredMcp = [];
const mockPi = {
  registerMcpServer(name, config) {
    registeredMcp.push({ name, config });
  },
  excludeTools() {},
  setActiveTools() {},
  on() {},
};

try {
  await mod.default(mockPi);
  assert.equal(registeredMcp.some((m) => m.name === "agent_channel"), false);
  const execSrv = registeredMcp.find((m) => Array.isArray(m.config?.args) && m.config.args.includes("exec-mcp"));
  assert.ok(execSrv, "subagent mode must mount exec-mcp");
  for (const k of [
    "AGENT_CHANNEL_ID",
    "AGENT_CHANNEL_TOKEN",
    "AGENT_CHANNEL_CREDENTIALS_FILE",
    "AGENT_CHANNEL_STATE_DIR",
  ]) {
    assert.equal(execSrv.config?.env?.[k], undefined, `exec-mcp env must strip ${k}`);
  }
} finally {
  for (const k of Object.keys(process.env)) {
    if (!(k in saved)) delete process.env[k];
  }
  Object.assign(process.env, saved);
}
MJS_EOF
}

t2_f15_03_pi_tampered_nonce_fails_closed() {
  e2e_skip_if_missing node "node 24+ required"
  _t2_require_bin agent-channel "agent-channel binary required"
  _t2_require_bin mpa_agent "mpa_agent binary required for nonce handshake validation"
  e2e_skip_if_missing jq "jq binary missing"

  local ac_bin ma_bin ext_path cred1
  ac_bin="$(_t2_bin_path agent-channel)"
  ma_bin="$(_t2_bin_path mpa_agent)"
  ext_path="$E2E_REPO_ROOT/plugins/pi/extensions/agent-channel.js"
  _t2_prepend_bin_dir "$(dirname "$ac_bin")"
  _t2_prepend_bin_dir "$(dirname "$ma_bin")"

  e2e_render_memory_config
  e2e_start_daemon --bin "$ac_bin" --memory-dir "$AGENT_MEMORY_DIR"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock" --timeout 15

  "$ma_bin" spawn --name cap1 --id 1 >/dev/null
  cred1="$AGENT_CHANNEL_STATE_DIR/credentials/agent-1.json"
  if [[ ! -f "$cred1" && -f "$AGENT_CHANNEL_STATE_DIR/credentials/1.json" ]]; then
    cred1="$AGENT_CHANNEL_STATE_DIR/credentials/1.json"
  fi
  if [[ ! -f "$cred1" ]]; then
    cred1="$E2E_TMP_ROOT/cred1.json"
    _t2_write_cred_file "$cred1" "1" "e2e_tok_agent_1_alpha_00000000000000000000000000000001"
  fi

  local probe_out="" probe_rc=0 reason=""
  set +e
  probe_out="$(node "$E2E_PI_CHECK_MJS" check-three-state \
    --ext "$ext_path" \
    --mode subagent \
    --role worker \
    --bin "$ac_bin" \
    --allow-baseline 2>&1)"
  probe_rc=$?
  set -e
  if (( probe_rc == 2 )); then
    reason="$(printf '%s' "$probe_out" | jq -r '.reason // "Pi 3-state MPA_SESSION_NONCE hooks not yet implemented"' 2>/dev/null || echo "Pi 3-state MPA_SESSION_NONCE hooks not yet implemented")"
    _t2_skip "$reason"
  elif (( probe_rc != 0 )); then
    echo "$probe_out" >&2
    return "$probe_rc"
  fi
  if ! grep -q "MPA_SESSION_NONCE" "$ext_path"; then
    _t2_skip "Pi 3-state MPA_SESSION_NONCE hooks not yet implemented"
  fi

  # Tampered/expired nonce must fail closed: no Captain tools/subagent activated; daily mode unaffected.
  node - "$ext_path" "$ac_bin" "$AGENT_CHANNEL_STATE_DIR" "$cred1" <<'MJS_EOF'
import assert from "node:assert/strict";
import { pathToFileURL } from "node:url";

const [extPath, binPath, stateDir, credFile] = process.argv.slice(2);
const mod = await import(pathToFileURL(extPath).href);

const saved = { ...process.env };
process.env.AGENT_CHANNEL_BIN = binPath;
process.env.AGENT_CHANNEL_STATE_DIR = stateDir;
process.env.AGENT_CHANNEL_CREDENTIALS_FILE = credFile;
process.env.MPA_ROLE = "captain";
process.env.MPA_SESSION_NONCE = "expired-or-tampered-nonce-000";

const registeredMcp = [];
const excludedTools = new Set();
const activeToolsHistory = [];
const handlers = new Map();
const mockPi = {
  registerMcpServer(name, cfg) {
    registeredMcp.push({ name, cfg });
  },
  excludeTools(list) {
    for (const t of list ?? []) excludedTools.add(t);
  },
  setActiveTools(tools) {
    activeToolsHistory.push(tools);
  },
  on(ev, fn) {
    if (!handlers.has(ev)) handlers.set(ev, []);
    handlers.get(ev).push(fn);
  },
};

let rejected = false;
try {
  await mod.default(mockPi);
} catch {
  rejected = true;
}

try {
  assert.equal(registeredMcp.some((m) => /subagent/i.test(m.name)), false, "tampered nonce must not mount subagent MCP");
  if (!rejected) {
    assert.equal(excludedTools.size, 0, "tampered nonce must not exclude tools");
    assert.equal(activeToolsHistory.length, 0, "tampered nonce must not call setActiveTools");
    const toolCallHandlers = handlers.get("tool_call") ?? [];
    assert.equal(toolCallHandlers.length, 0, "tampered nonce must not register tool_call guard");
  }
} finally {
  for (const k of Object.keys(process.env)) {
    if (!(k in saved)) delete process.env[k];
  }
  Object.assign(process.env, saved);
}
MJS_EOF

  node "$E2E_PI_CHECK_MJS" check-three-state \
    --ext "$ext_path" \
    --mode daily \
    --bin "$ac_bin" \
    --state-dir "$AGENT_CHANNEL_STATE_DIR" \
    --cred "$cred1" >/dev/null
}

t2_f15_04_dsh_captain_overlay_and_reasoning_effort() {
  e2e_skip_if_missing dsh "dsh binary missing"
  e2e_skip_if_missing python3 "python3 binary missing"

  local dsh_dir="$E2E_REPO_ROOT/plugins/dsh"
  local captain_patch=""
  captain_patch="$(find "$dsh_dir" -maxdepth 2 -type f \( -name '*captain*.yml' -o -name '*captain*.yaml' \) | head -n 1 || true)"
  if [[ -z "$captain_patch" ]]; then
    if grep -q "MPA_SESSION_NONCE" "$dsh_dir/cordis.patch.yml" 2>/dev/null; then
      captain_patch="$dsh_dir/cordis.patch.yml"
    else
      captain_patch="$(grep -rl "MPA_SESSION_NONCE" "$dsh_dir" --include='*.yml' --include='*.yaml' 2>/dev/null | head -n 1 || true)"
    fi
  fi
  if [[ -z "$captain_patch" || ! -f "$captain_patch" ]]; then
    _t2_skip "DSH 3-state Captain --patch overlay not yet implemented in plugins/dsh/"
  fi
  _t2_require_bin mpa_agent "mpa_agent binary required for DSH reasoning_effort validation"

  local ac_bin ma_bin
  ac_bin="$(_t2_bin_path agent-channel || true)"
  ma_bin="$(_t2_bin_path mpa_agent)"
  [[ -n "$ac_bin" ]] && _t2_prepend_bin_dir "$(dirname "$ac_bin")"
  _t2_prepend_bin_dir "$(dirname "$ma_bin")"

  local dumped
  dumped="$(DSH_HOME="$DSH_HOME" MPA_ROLE=captain MPA_SESSION_NONCE=t2-dsh-nonce \
    dsh --profile headless --patch "$captain_patch" --dump-config)"

  python3 - "$dumped" <<'PYEOF'
import sys
cfg = sys.argv[1]
blocked = [
    "tool-fs",
    "tool-fs-search",
    "tool-bash",
    "tool-pwsh",
    "tool-subagent",
    "tool-subagent-fork",
    "tool-subagent-control",
]
for tid in blocked:
    marker = f"id: {tid}"
    idx = cfg.find(marker)
    if idx != -1:
        block = cfg[idx:idx + 240].split("\n- id:", 1)[0]
        assert "disabled: true" in block or "enabled: false" in block, (
            f"DSH Captain overlay must disable {tid}: {block}"
        )
assert "mcp-agent-channel" in cfg, "DSH Captain overlay must keep mcp-agent-channel"
PYEOF

  # Validate reasoning_effort bounds via mpa_agent dry/invalid option check.
  local bad_rc=0
  set +e
  "$ma_bin" spawn --name bad_re --id 91 --reasoning-effort ultra >/dev/null 2>&1
  bad_rc=$?
  set -e
  if (( bad_rc == 0 )); then
    echo "Expected invalid reasoning_effort='ultra' to be rejected" >&2
    return 1
  fi
}

t2_f15_05_dsh_pi_headless_fallback_preserves_restrictions() {
  _t2_require_bin mpa_agent "mpa_agent binary required for headless fallback testing"
  _t2_require_bin mpa_project "mpa_project binary required for headless fallback testing"
  _t2_require_bin agent-channel "agent-channel binary required"
  e2e_skip_if_missing python3 "python3 binary missing"
  e2e_skip_if_missing node "node 24+ required"

  local dsh_dir="$E2E_REPO_ROOT/plugins/dsh"
  local pi_ext="$E2E_REPO_ROOT/plugins/pi/extensions/agent-channel.js"
  local has_dsh_cap=0 has_pi_3s=0
  if [[ -n "$(find "$dsh_dir" -maxdepth 2 -type f \( -name '*captain*.yml' -o -name '*captain*.yaml' \) | head -n 1 || true)" ]] \
    || grep -rql "MPA_SESSION_NONCE" "$dsh_dir" --include='*.yml' --include='*.yaml' 2>/dev/null; then
    has_dsh_cap=1
  fi
  local pi_probe_rc=0
  set +e
  node "$E2E_PI_CHECK_MJS" check-three-state \
    --ext "$pi_ext" \
    --mode subagent \
    --role worker \
    --allow-baseline >/dev/null 2>&1
  pi_probe_rc=$?
  set -e
  if (( pi_probe_rc == 0 )) && grep -q "MPA_SESSION_NONCE" "$pi_ext"; then
    has_pi_3s=1
  fi
  if (( has_dsh_cap == 0 && has_pi_3s == 0 )); then
    _t2_skip "DSH/Pi 3-state Captain plugins not yet implemented"
  fi

  local ac_bin mp_bin ma_bin
  ac_bin="$(_t2_bin_path agent-channel)"
  mp_bin="$(_t2_bin_path mpa_project)"
  ma_bin="$(_t2_bin_path mpa_agent)"
  _t2_prepend_bin_dir "$(dirname "$ac_bin")"
  _t2_prepend_bin_dir "$(dirname "$mp_bin")"
  _t2_prepend_bin_dir "$(dirname "$ma_bin")"

  # Shim dsh/pi to record headless fallback CLI arguments and fail ACP/single-host if invoked.
  local shim_dir="$E2E_TMP_ROOT/headless_shims"
  local dsh_argv_log="$E2E_LOGS_DIR/headless_dsh_argv.log"
  local pi_argv_log="$E2E_LOGS_DIR/headless_pi_argv.log"
  mkdir -p -m 0700 "$shim_dir"
  : > "$dsh_argv_log"
  : > "$pi_argv_log"

  if (( has_dsh_cap == 1 )); then
    {
      printf '#!/usr/bin/env bash\n'
      printf 'log_file=%q\n' "$dsh_argv_log"
      cat <<'SHIM_EOF'
if [[ "${1:-}" == "--version" ]]; then
  echo "dsh 0.0.0-e2e-shim"
  exit 0
fi
printf 'dsh %s\n' "$*" >> "$log_file"
if [[ "$*" == *"acp"* ]]; then
  echo "simulated single-host acp unavailable" >&2
  exit 1
fi
exit 0
SHIM_EOF
    } > "$shim_dir/dsh"
    chmod 0755 "$shim_dir/dsh"
  fi

  if (( has_pi_3s == 1 )); then
    {
      printf '#!/usr/bin/env bash\n'
      printf 'log_file=%q\n' "$pi_argv_log"
      cat <<'SHIM_EOF'
if [[ "${1:-}" == "--version" ]]; then
  echo "pi 0.0.0-e2e-shim"
  exit 0
fi
printf 'pi ARGV=%s MPA_ROLE=%s MPA_SESSION_NONCE=%s\n' "$*" "${MPA_ROLE:-}" "${MPA_SESSION_NONCE:-}" >> "$log_file"
if [[ "$*" == *"rpc"* || "$*" == *"acp"* ]]; then
  echo "simulated single-host pi rpc/acp unavailable" >&2
  exit 1
fi
exit 0
SHIM_EOF
    } > "$shim_dir/pi"
    chmod 0755 "$shim_dir/pi"
  fi

  export E2E_HEADLESS_DSH_LOG="$dsh_argv_log"
  export E2E_HEADLESS_PI_LOG="$pi_argv_log"
  export PATH="$shim_dir:$PATH"
  export MPA_FORCE_HEADLESS=1

  e2e_render_memory_config
  e2e_start_daemon --bin "$ac_bin" --memory-dir "$AGENT_MEMORY_DIR"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock" --timeout 15

  if (( has_dsh_cap == 1 )); then
    e2e_init_git_repo "$E2E_REPOS_DIR/zzz_fb_dsh" clean 1
    "$mp_bin" new --name p_fb_dsh --location "$E2E_REPOS_DIR/zzz_fb_dsh" >/dev/null
    "$ma_bin" spawn --name fb_dsh --id 1 >/dev/null
    "$ma_bin" hire --harness dsh --id 1 --project p_fb_dsh --leader >/dev/null

    local _i=0
    for (( _i=0; _i<20; _i++ )); do
      [[ -s "$dsh_argv_log" ]] && break
      sleep 0.1
    done
    local dsh_log_txt
    dsh_log_txt="$(cat "$dsh_argv_log")"
    e2e_assert_contains "$dsh_log_txt" "headless" "DSH fallback must invoke headless mode"
    e2e_assert_contains "$dsh_log_txt" "--patch" "DSH headless fallback must preserve --patch Captain overlay"
  fi

  if (( has_pi_3s == 1 )); then
    e2e_init_git_repo "$E2E_REPOS_DIR/zzz_fb_pi" clean 1
    "$mp_bin" new --name p_fb_pi --location "$E2E_REPOS_DIR/zzz_fb_pi" >/dev/null
    "$ma_bin" spawn --name fb_pi --id 2 >/dev/null
    "$ma_bin" hire --harness pi --id 2 --project p_fb_pi --leader >/dev/null

    local _j=0
    for (( _j=0; _j<40; _j++ )); do
      if grep -q -- '--mode json' "$pi_argv_log" 2>/dev/null; then
        break
      fi
      sleep 0.1
    done
    local pi_log_txt
    pi_log_txt="$(cat "$pi_argv_log")"
    e2e_assert_contains "$pi_log_txt" "--mode json" "Pi headless fallback must invoke --mode json"
    e2e_assert_contains "$pi_log_txt" "MPA_ROLE=captain" "Pi headless fallback must set MPA_ROLE=captain"
    e2e_assert_contains "$pi_log_txt" "--no-builtin-tools" "Pi headless fallback must pass --no-builtin-tools"
    e2e_assert_contains "$pi_log_txt" "--exclude-tools" "Pi headless fallback must pass --exclude-tools"
    if grep -E -- '--mode json.*MPA_SESSION_NONCE=[^[:space:]]+' "$pi_argv_log" >/dev/null; then
      echo "Pi headless fallback must sanitize MPA_SESSION_NONCE from headless child env: $pi_log_txt" >&2
      return 1
    fi
  fi
}

# ==============================================================================
# Feature F16: Codex & AGY Adapters + 3-State Plugins (T2-F16-01 .. T2-F16-05)
# ==============================================================================

t2_f16_01_codex_captain_blocks_shell_and_writes() {
  _t2_require_bin mpa_agent "Codex 3-state adapter (mpa_agent) not yet implemented"
  _t2_require_bin mpa_project "mpa_project binary required"
  _t2_require_bin agent-channel "agent-channel binary required"
  e2e_skip_if_missing jq "jq binary missing"
  e2e_skip_if_missing python3 "python3 binary missing"
  e2e_skip_if_missing git "git binary missing"

  local codex_dir="$E2E_REPO_ROOT/plugins/codex"
  local codex_hook=""
  codex_hook="$(find "$codex_dir" -maxdepth 3 -type f \( -name 'hooks.json' -o -name '*pre*tool*' -o -name '*captain*' \) | head -n 1 || true)"
  if [[ -z "$codex_hook" ]]; then
    _t2_skip "Codex 3-state Captain config/hooks not yet implemented in plugins/codex/"
  fi

  local ac_bin mp_bin ma_bin
  ac_bin="$(_t2_bin_path agent-channel)"
  mp_bin="$(_t2_bin_path mpa_project)"
  ma_bin="$(_t2_bin_path mpa_agent)"
  _t2_prepend_bin_dir "$(dirname "$ac_bin")"
  _t2_prepend_bin_dir "$(dirname "$mp_bin")"
  _t2_prepend_bin_dir "$(dirname "$ma_bin")"

  # If host codex is masked/missing, provide a deterministic app-server shim inside isolated TMP.
  if ! e2e_probe_cmd codex >/dev/null 2>&1; then
    local shim_dir="$E2E_TMP_ROOT/codex_shim"
    local codex_log="$E2E_LOGS_DIR/codex_shim.log"
    mkdir -p -m 0700 "$shim_dir"
    : > "$codex_log"
    {
      printf '#!/usr/bin/env bash\n'
      printf 'log_file=%q\n' "$codex_log"
      cat <<'SHIM_EOF'
if [[ "${1:-}" == "--version" ]]; then
  echo "codex-cli 0.0.0-e2e-shim"
  exit 0
fi
printf 'codex %s\n' "$*" >> "$log_file"
exec python3 -u -c '
import json, sys
for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    try:
        msg = json.loads(line)
    except Exception:
        continue
    rid = msg.get("id")
    if rid is None:
        continue
    method = msg.get("method", "")
    if method == "initialize":
        resp = {"id": rid, "result": {"userAgent": "codex-e2e-shim"}}
    elif method in ("thread/start", "thread/resume"):
        resp = {"id": rid, "result": {"thread": {"id": "codex-thread-e2e-1"}}}
    elif method == "turn/start":
        resp = {"id": rid, "result": {"turn": {"id": "codex-turn-e2e-1"}}}
    else:
        resp = {"id": rid, "result": {}}
    sys.stdout.write(json.dumps(resp) + "\n")
    sys.stdout.flush()
'
SHIM_EOF
    } > "$shim_dir/codex"
    chmod 0755 "$shim_dir/codex"
    export PATH="$shim_dir:$PATH"
  fi

  export MPA_DATA_DIR="$XDG_DATA_HOME/my-power-agent"
  e2e_render_memory_config
  e2e_start_daemon --bin "$ac_bin" --memory-dir "$AGENT_MEMORY_DIR"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock" --timeout 15

  e2e_init_git_repo "$E2E_REPOS_DIR/zzz_codex" clean 1
  "$mp_bin" new --name p_cdx --location "$E2E_REPOS_DIR/zzz_codex" >/dev/null
  "$ma_bin" spawn --name cdx1 --id 1 >/dev/null
  "$ma_bin" hire --harness codex --id 1 --project p_cdx --leader >/dev/null

  local cap_cfg=""
  cap_cfg="$(find "$MPA_DATA_DIR" "$CODEX_HOME" -type f -path '*captain*' -name 'config.toml' 2>/dev/null | head -n 1 || true)"
  if [[ -z "$cap_cfg" ]]; then
    cap_cfg="$(find "$MPA_DATA_DIR" "$CODEX_HOME" -type f -name 'config.toml' \
      ! -path '*subagent*' ! -path '*worker*' ! -path '*reader*' ! -path '*reviewer*' \
      2>/dev/null | head -n 1 || true)"
  fi
  [[ -n "$cap_cfg" ]] || { echo "Expected managed Captain Codex config.toml to be generated" >&2; return 1; }

  python3 - "$cap_cfg" <<'PYEOF'
import sys, tomllib
data = tomllib.loads(open(sys.argv[1], "r", encoding="utf-8").read())
features = data.get("features", {})
assert features.get("shell_tool") is False, f"Captain features.shell_tool must be false: {data}"
sandbox = data.get("sandbox") or data.get("sandbox_mode")
assert sandbox == "read-only", f"Captain sandbox must be read-only: {data}"
mcps = data.get("mcp_servers", {})
assert mcps, "Expected mcp_servers in Codex config.toml"
for name, srv in mcps.items():
    assert srv.get("default_tools_approval_mode") == "approve", (
        f"mcp_servers.{name} missing default_tools_approval_mode='approve'"
    )
PYEOF
}

t2_f16_02_codex_pretooluse_denies_with_reason_no_deadlock() {
  _t2_require_bin mpa_agent "Codex PreToolUse hook and mpa_agent not yet implemented"
  _t2_require_bin mpa_project "mpa_project binary required"
  _t2_require_bin agent-channel "agent-channel binary required"
  e2e_skip_if_missing node "node 24+ required"
  e2e_skip_if_missing jq "jq binary missing"
  e2e_skip_if_missing python3 "python3 binary missing"
  e2e_skip_if_missing git "git binary missing"

  local codex_hooks="$E2E_REPO_ROOT/plugins/codex/hooks.json"
  if [[ ! -f "$codex_hooks" ]]; then
    _t2_skip "plugins/codex/hooks.json not yet implemented"
  fi

  jq empty "$codex_hooks" >/dev/null
  local hook_cmd=""
  hook_cmd="$(jq -r '((.. | .PreToolUse? // empty) | .. | objects | .command? // empty)' "$codex_hooks" | head -n 1 || true)"
  if [[ -z "$hook_cmd" ]]; then
    hook_cmd="$(jq -r '.. | objects | .command? // empty' "$codex_hooks" | head -n 1 || true)"
  fi
  [[ -n "$hook_cmd" ]] || { echo "No hook command found in $codex_hooks" >&2; return 1; }

  local hook_script="$E2E_REPO_ROOT/plugins/codex/hooks/mpa-hook.mjs"
  [[ -s "$hook_script" ]] || { echo "Missing Codex hook script: $hook_script" >&2; return 1; }
  node --check "$hook_script" >/dev/null

  local ac_bin mp_bin ma_bin
  ac_bin="$(_t2_bin_path agent-channel)"
  mp_bin="$(_t2_bin_path mpa_project)"
  ma_bin="$(_t2_bin_path mpa_agent)"

  export MPA_HOST_MODE=off
  e2e_render_memory_config
  e2e_start_daemon --bin "$ac_bin" --memory-dir "$AGENT_MEMORY_DIR"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock" --timeout 15

  local cap_nonce
  cap_nonce="$(e2e_mint_session_nonce \
    --bin "$ac_bin" \
    --mpa-project "$mp_bin" \
    --mpa-agent "$ma_bin" \
    --harness codex \
    --project p_cdx_hook \
    --agent-id 1 \
    --reuse-running)"

  local tool out
  for tool in Bash shell exec_command apply_patch write_file; do
    out="$(CLAUDE_PLUGIN_ROOT="$E2E_REPO_ROOT/plugins/codex" \
      MPA_ROLE=captain MPA_SESSION_NONCE="$cap_nonce" \
      MPA_STATE_DIR="$AGENT_CHANNEL_STATE_DIR" AGENT_CHANNEL_STATE_DIR="$AGENT_CHANNEL_STATE_DIR" \
      CODEX_HOME="$CODEX_HOME" \
      sh -c "$hook_cmd" <<< "{\"hook_event_name\":\"PreToolUse\",\"tool_name\":\"$tool\",\"tool_input\":{}}")"
    jq -e '
      (.permissionDecision == "deny" or .hookSpecificOutput.permissionDecision == "deny")
      and ((.permissionDecisionReason // .hookSpecificOutput.permissionDecisionReason // "") | length > 0)
    ' <<< "$out" >/dev/null
  done

  # Allowed Captain channel MCP tool must pass cleanly.
  local mcp_out
  mcp_out="$(CLAUDE_PLUGIN_ROOT="$E2E_REPO_ROOT/plugins/codex" \
    MPA_ROLE=captain MPA_SESSION_NONCE="$cap_nonce" \
    MPA_STATE_DIR="$AGENT_CHANNEL_STATE_DIR" AGENT_CHANNEL_STATE_DIR="$AGENT_CHANNEL_STATE_DIR" \
    CODEX_HOME="$CODEX_HOME" \
    sh -c "$hook_cmd" <<< '{"hook_event_name":"PreToolUse","tool_name":"mcp__agent_channel__whoami","tool_input":{}}')"
  if jq -e '.permissionDecision == "deny" or .hookSpecificOutput.permissionDecision == "deny"' <<< "$mcp_out" >/dev/null 2>&1; then
    echo "Codex PreToolUse unexpectedly denied mcp__agent_channel__whoami in Captain mode: $mcp_out" >&2
    return 1
  fi

  # Forged session nonce must fail closed (deny).
  local forged_out
  forged_out="$(CLAUDE_PLUGIN_ROOT="$E2E_REPO_ROOT/plugins/codex" \
    MPA_ROLE=captain MPA_SESSION_NONCE="forged-codex-nonce" \
    MPA_STATE_DIR="$AGENT_CHANNEL_STATE_DIR" AGENT_CHANNEL_STATE_DIR="$AGENT_CHANNEL_STATE_DIR" \
    CODEX_HOME="$CODEX_HOME" \
    sh -c "$hook_cmd" <<< '{"hook_event_name":"PreToolUse","tool_name":"mcp__agent_channel__whoami","tool_input":{}}')"
  jq -e '
    (.permissionDecision == "deny" or .hookSpecificOutput.permissionDecision == "deny")
    and ((.permissionDecisionReason // .hookSpecificOutput.permissionDecisionReason // "") | length > 0)
  ' <<< "$forged_out" >/dev/null

  # Daily mode (no MPA_SESSION_NONCE) must NOT deny.
  local daily_out
  daily_out="$(env -u MPA_SESSION_NONCE -u MPA_ROLE \
    CLAUDE_PLUGIN_ROOT="$E2E_REPO_ROOT/plugins/codex" \
    CODEX_HOME="$CODEX_HOME" \
    sh -c "$hook_cmd" <<< '{"hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{}}')"
  if jq -e '.permissionDecision == "deny" or .hookSpecificOutput.permissionDecision == "deny"' <<< "$daily_out" >/dev/null 2>&1; then
    echo "Codex PreToolUse unexpectedly denied Bash in daily mode: $daily_out" >&2
    return 1
  fi
}

t2_f16_03_agy_acp_relative_app_data_dir_and_isolated_home() {
  e2e_skip_if_missing agy "agy binary missing"
  _t2_require_bin agent-channel "agent-channel binary required"
  _t2_require_bin mpa_agent "AGY 3-state adapter (mpa_agent) not yet implemented"
  _t2_require_bin mpa_project "mpa_project binary required"
  e2e_skip_if_missing git "git binary missing"

  if [[ ! -f "$E2E_REPO_ROOT/plugins/agy/hooks.json" ]]; then
    _t2_skip "AGY 3-state hooks.json/adapter not yet implemented in plugins/agy/"
  fi

  local ac_bin mp_bin ma_bin
  ac_bin="$(_t2_bin_path agent-channel)"
  mp_bin="$(_t2_bin_path mpa_project)"
  ma_bin="$(_t2_bin_path mpa_agent)"
  _t2_prepend_bin_dir "$(dirname "$ac_bin")"
  _t2_prepend_bin_dir "$(dirname "$mp_bin")"
  _t2_prepend_bin_dir "$(dirname "$ma_bin")"

  local shim_dir="$E2E_TMP_ROOT/agy_shim"
  local cap_log="$E2E_LOGS_DIR/agy_launch.log"
  mkdir -p -m 0700 "$shim_dir"
  : > "$cap_log"
  {
    printf '#!/usr/bin/env bash\n'
    printf 'log_file=%q\n' "$cap_log"
    cat <<'SHIM_EOF'
printf 'HOME=%s ARGV=%s\n' "${HOME:-}" "$*" >> "$log_file"
exit 0
SHIM_EOF
  } > "$shim_dir/agy"
  chmod 0755 "$shim_dir/agy"
  export E2E_AGY_LAUNCH_LOG="$cap_log"
  export PATH="$shim_dir:$PATH"

  export MPA_DATA_DIR="$XDG_DATA_HOME/my-power-agent"
  e2e_render_memory_config
  e2e_start_daemon --bin "$ac_bin" --memory-dir "$AGENT_MEMORY_DIR"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock" --timeout 15

  e2e_init_git_repo "$E2E_REPOS_DIR/zzz_agy" clean 1
  "$mp_bin" new --name p_agy --location "$E2E_REPOS_DIR/zzz_agy" >/dev/null
  "$ma_bin" spawn --name agy1 --id 1 >/dev/null
  "$ma_bin" hire --harness agy --id 1 --project p_agy --leader >/dev/null

  local launch_txt
  launch_txt="$(cat "$cap_log")"
  e2e_assert_contains "$launch_txt" "--app-data-dir antigravity-cli" "AGY must receive relative --app-data-dir antigravity-cli"
  if ! grep -qE -- '--gemini-dir /[^ ]*/\.gemini( |$)' "$cap_log"; then
    echo "AGY must receive absolute isolated --gemini-dir <agy_home>/.gemini: $launch_txt" >&2
    return 1
  fi
  if grep -qE -- '--app-data-dir[= ]+/' "$cap_log"; then
    echo "AGY passed forbidden absolute --app-data-dir path: $launch_txt" >&2
    return 1
  fi

  local real_home
  real_home="$(_t2_real_user_home)"
  if grep -qF "HOME=$real_home " "$cap_log"; then
    echo "AGY inherited real host HOME instead of isolated HOME: $launch_txt" >&2
    return 1
  fi

  if find "$E2E_TMP_ROOT" -name "AGENTS.md" 2>/dev/null | grep -q .; then
    echo "Unexpected AGENTS.md / rules/AGENTS.md created by AGY adapter" >&2
    return 1
  fi
}

t2_f16_04_agy_pretooluse_hook_conversation_scoped() {
  _t2_require_bin agent-channel "agent-channel binary required"
  _t2_require_bin mpa_project "mpa_project binary required"
  _t2_require_bin mpa_agent "mpa_agent binary required"
  e2e_skip_if_missing node "node 24+ required"
  e2e_skip_if_missing jq "jq binary missing"
  e2e_skip_if_missing python3 "python3 binary missing"
  e2e_skip_if_missing git "git binary missing"

  local agy_hooks="$E2E_REPO_ROOT/plugins/agy/hooks.json"
  if [[ ! -f "$agy_hooks" ]]; then
    _t2_skip "plugins/agy/hooks.json not yet implemented"
  fi

  jq -e '
    to_entries | any(
      (.value.SessionStart | type == "array")
      and (.value.PreToolUse | type == "array")
      and (.value.PreToolUse | any(.matcher == "*"))
    )
  ' "$agy_hooks" >/dev/null

  if e2e_probe_cmd agy >/dev/null 2>&1; then
    local ac_bin_p="" tmp_agy="$E2E_TMP_ROOT/agy_plugin_copy"
    ac_bin_p="$(_t2_bin_path agent-channel || true)"
    cp -R "$E2E_REPO_ROOT/plugins/agy" "$tmp_agy"
    if [[ -n "$ac_bin_p" ]]; then
      PATH="$(dirname "$ac_bin_p"):$PATH" agy plugin validate --strict --json "$tmp_agy" >/dev/null
    fi
  fi

  local hook_cmd
  hook_cmd="$(jq -er '((.. | .PreToolUse? // empty) | .. | objects | .command? // empty)' "$agy_hooks" | head -n 1)"
  [[ -n "$hook_cmd" ]] || { echo "No PreToolUse command in $agy_hooks" >&2; return 1; }
  local hook_script="$E2E_REPO_ROOT/plugins/agy/mpa-hook.mjs"
  [[ -s "$hook_script" ]] || { echo "Missing AGY hook script: $hook_script" >&2; return 1; }
  node --check "$hook_script" >/dev/null

  local ac_bin mp_bin ma_bin
  ac_bin="$(_t2_bin_path agent-channel)"
  mp_bin="$(_t2_bin_path mpa_project)"
  ma_bin="$(_t2_bin_path mpa_agent)"

  export MPA_HOST_MODE=off
  e2e_render_memory_config
  e2e_start_daemon --bin "$ac_bin" --memory-dir "$AGENT_MEMORY_DIR"
  e2e_wait_ready --admin-sock "$AGENT_CHANNEL_STATE_DIR/admin.sock" --timeout 15

  local agy_cap_home="$E2E_TMP_ROOT/agy_cap_home"
  local agy_daily_home="$E2E_TMP_ROOT/agy_daily_home"
  local agy_scoped_home="$E2E_TMP_ROOT/agy_scoped_home"
  mkdir -p -m 0700 "$agy_cap_home" "$agy_daily_home" "$agy_scoped_home"

  local cap_nonce
  cap_nonce="$(e2e_mint_session_nonce \
    --bin "$ac_bin" \
    --mpa-project "$mp_bin" \
    --mpa-agent "$ma_bin" \
    --harness agy \
    --project p_agy_hook \
    --agent-id 1 \
    --reuse-running)"

  # 1. Valid Captain nonce -> deny native/file/bash tools, allow agent_channel MCP.
  local tool out
  for tool in run_command write_to_file replace_file_content view_file; do
    out="$(cd "$E2E_REPO_ROOT/plugins/agy" && \
      HOME="$agy_cap_home" MPA_AGY_HOME="$agy_cap_home" \
      MPA_ROLE=captain MPA_SESSION_NONCE="$cap_nonce" \
      MPA_STATE_DIR="$AGENT_CHANNEL_STATE_DIR" AGENT_CHANNEL_STATE_DIR="$AGENT_CHANNEL_STATE_DIR" \
      sh -c "$hook_cmd" <<< "{\"hookEventName\":\"PreToolUse\",\"toolCall\":{\"id\":\"t1\",\"name\":\"$tool\",\"args\":{}},\"stepIdx\":1,\"conversationId\":\"conv-cap-1\"}")"
    jq -e '.decision == "deny" and ((.reason // "") | length > 0)' <<< "$out" >/dev/null
  done

  local mcp_out
  mcp_out="$(cd "$E2E_REPO_ROOT/plugins/agy" && \
    HOME="$agy_cap_home" MPA_AGY_HOME="$agy_cap_home" \
    MPA_ROLE=captain MPA_SESSION_NONCE="$cap_nonce" \
    MPA_STATE_DIR="$AGENT_CHANNEL_STATE_DIR" AGENT_CHANNEL_STATE_DIR="$AGENT_CHANNEL_STATE_DIR" \
    sh -c "$hook_cmd" <<< '{"hookEventName":"PreToolUse","toolCall":{"id":"t1m","name":"mcp__agent_channel__whoami","args":{}},"stepIdx":1,"conversationId":"conv-cap-1"}')"
  if jq -e '.decision == "deny"' <<< "$mcp_out" >/dev/null 2>&1; then
    echo "AGY PreToolUse unexpectedly denied mcp__agent_channel__whoami in Captain mode: $mcp_out" >&2
    return 1
  fi

  # 2. Forged nonce must fail closed (deny).
  local forged_out
  forged_out="$(cd "$E2E_REPO_ROOT/plugins/agy" && \
    HOME="$agy_cap_home" MPA_AGY_HOME="$agy_cap_home" \
    MPA_ROLE=captain MPA_SESSION_NONCE="forged-agy-nonce" \
    MPA_STATE_DIR="$AGENT_CHANNEL_STATE_DIR" AGENT_CHANNEL_STATE_DIR="$AGENT_CHANNEL_STATE_DIR" \
    sh -c "$hook_cmd" <<< '{"hookEventName":"PreToolUse","toolCall":{"id":"tf","name":"mcp__agent_channel__whoami","args":{}},"stepIdx":1,"conversationId":"conv-cap-1"}')"
  jq -e '.decision == "deny" and ((.reason // "") | length > 0)' <<< "$forged_out" >/dev/null

  # 3. Daily AGY session (no MPA_SESSION_NONCE, no .mpa-runtime-state.json) -> must NOT deny.
  local daily_out
  daily_out="$(cd "$E2E_REPO_ROOT/plugins/agy" && \
    env -u MPA_SESSION_NONCE -u MPA_ROLE -u MPA_SUBAGENT_ROLE -u MPA_AGY_HOME \
    HOME="$agy_daily_home" \
    sh -c "$hook_cmd" <<< '{"hookEventName":"PreToolUse","toolCall":{"id":"t2","name":"run_command","args":{"CommandLine":"ls"}},"stepIdx":1,"conversationId":"conv-daily"}')"
  if jq -e '.decision == "deny"' <<< "$daily_out" >/dev/null 2>&1; then
    echo "AGY PreToolUse unexpectedly denied daily session: $daily_out" >&2
    return 1
  fi

  # 4. Isolated HOME .mpa-runtime-state.json session_roles[conversationId] scoping:
  #    conv-reader-1 (reader) denies write_to_file, conv-worker-1 (worker) allows write_to_file.
  cat > "$agy_scoped_home/.mpa-runtime-state.json" <<EOF
{
  "version": 1,
  "verified": true,
  "harness": "agy",
  "agy_home": "${agy_scoped_home}",
  "role": "subagent",
  "execution_mode": "acp",
  "session_roles": {
    "conv-reader-1": "reader",
    "conv-worker-1": "worker"
  }
}
EOF
  local reader_out worker_out
  reader_out="$(cd "$E2E_REPO_ROOT/plugins/agy" && \
    env -u MPA_SESSION_NONCE -u MPA_ROLE -u MPA_SUBAGENT_ROLE \
    HOME="$agy_scoped_home" MPA_AGY_HOME="$agy_scoped_home" \
    sh -c "$hook_cmd" <<< '{"hookEventName":"PreToolUse","toolCall":{"id":"t3r","name":"write_to_file","args":{}},"stepIdx":1,"conversationId":"conv-reader-1"}')"
  jq -e '.decision == "deny" and ((.reason // "") | length > 0)' <<< "$reader_out" >/dev/null

  worker_out="$(cd "$E2E_REPO_ROOT/plugins/agy" && \
    env -u MPA_SESSION_NONCE -u MPA_ROLE -u MPA_SUBAGENT_ROLE \
    HOME="$agy_scoped_home" MPA_AGY_HOME="$agy_scoped_home" \
    sh -c "$hook_cmd" <<< '{"hookEventName":"PreToolUse","toolCall":{"id":"t3w","name":"write_to_file","args":{}},"stepIdx":1,"conversationId":"conv-worker-1"}')"
  if jq -e '.decision == "deny"' <<< "$worker_out" >/dev/null 2>&1; then
    echo "AGY PreToolUse unexpectedly denied write_to_file for worker conversationId: $worker_out" >&2
    return 1
  fi
}

t2_f16_05_agy_server_discover_rejects_cleanly_fallback_initialize() {
  _t2_require_bin agent-channel "agent-channel binary required"
  e2e_skip_if_missing jq "jq binary missing"
  e2e_skip_if_missing python3 "python3 binary missing"

  local mcp_cfg="$E2E_REPO_ROOT/plugins/agy/mcp_config.json"
  [[ -s "$mcp_cfg" ]] || { echo "Missing $mcp_cfg" >&2; return 1; }
  jq -e '
    .mcpServers.agent_channel.command == "agent-channel"
    and .mcpServers.agent_channel.args == ["mcp"]
    and .mcpServers.agent_channel.timeoutSeconds >= 75
  ' "$mcp_cfg" >/dev/null

  local bin_path
  bin_path="$(_t2_bin_path agent-channel)"

  python3 - "$E2E_LIB_DIR" "$bin_path" "$AGENT_CHANNEL_STATE_DIR" <<'PYEOF'
import sys

lib_dir, bin_path, state_dir = sys.argv[1:4]
sys.path.insert(0, lib_dir)
from e2e_lib import McpClient

with McpClient(bin_path, subcommand="mcp", state_dir=state_dir) as client:
    # 1. Pre-initialize server/discover must return -32002 Server not initialized.
    pre_resp = client.raw_request("server/discover", {})
    assert "error" in pre_resp and pre_resp["error"] is not None, pre_resp
    assert pre_resp["error"]["code"] == -32002, pre_resp

    # 2. AGY falls back cleanly to standard MCP initialize.
    init_res = client.initialize("2025-11-25")
    assert init_res.get("protocolVersion") == "2025-11-25", init_res
    assert "tools" in (init_res.get("capabilities") or {}), init_res

    # 3. Post-initialize server/discover must return -32601 Method not found without crashing.
    post_resp = client.raw_request("server/discover", {})
    assert "error" in post_resp and post_resp["error"] is not None, post_resp
    assert post_resp["error"]["code"] == -32601, post_resp

    # 4. Server remains healthy and serves tools/list after rejected server/discover.
    tools = client.list_tools()
    assert len(tools) >= 29, f"Expected >=29 tools after server/discover, got {len(tools)}"
PYEOF
}

# ==============================================================================
# Registration (20 Tier 2 Cases: T2-F01-01..05, T2-F02-01..05, T2-F15-01..05, T2-F16-01..05)
# ==============================================================================

e2e_register_test "T2-F01-01" "2" "F01" "t2_f01_01_mismatched_pi_version_rejected" \
  "Mismatched plugins/pi/package.json version 9.9.9 fails version-alignment & check-manifest"
e2e_register_test "T2-F01-02" "2" "F01" "t2_f01_02_cargo_lock_out_of_sync_rejected" \
  "Modified temp Cargo.toml out of sync with Cargo.lock fails cargo metadata --locked --offline"
e2e_register_test "T2-F01-03" "2" "F01" "t2_f01_03_invalid_release_tag_rejected" \
  "Non-semver tag release-1 rejected by release.yml tag regex ^v[0-9]+\\.[0-9]+\\.[0-9]+$"
e2e_register_test "T2-F01-04" "2" "F01" "t2_f01_04_missing_mandatory_compliance_file_rejected" \
  "Missing LICENSE or AGENT.md in staging dir fails packaging check reporting missing file"
e2e_register_test "T2-F01-05" "2" "F01" "t2_f01_05_malformed_agy_plugin_json_rejected" \
  "Malformed JSON in temp plugins/agy/plugin.json fails jq -er .version with parse error"

e2e_register_test "T2-F02-01" "2" "F02" "t2_f02_01_pi_nonexistent_bin_clean_reject" \
  "Pi extension with AGENT_CHANNEL_BIN=/nonexistent/bin rejects cleanly with zero orphan children"
e2e_register_test "T2-F02-02" "2" "F02" "t2_f02_02_pi_invalid_exposure_ignored" \
  "Pi buildServerConfig ignores invalid AGENT_CHANNEL_PI_EXPOSURE=invalid_mode cleanly"
e2e_register_test "T2-F02-03" "2" "F02" "t2_f02_03_pi_empty_id_token_falls_back_to_cred_file" \
  "Pi buildChannelEnv omits empty AGENT_CHANNEL_ID/TOKEN and whoami uses credentials file"
e2e_register_test "T2-F02-04" "2" "F02" "t2_f02_04_agy_validate_missing_agent_channel_on_path" \
  "agy plugin validate --strict fails reporting missing agent-channel on sanitized PATH"
e2e_register_test "T2-F02-05" "2" "F02" "t2_f02_05_forged_nonce_fails_handshake_no_captain" \
  "Forged MPA_SESSION_NONCE=bad-nonce fails daemon handshake without activating Captain"

e2e_register_test "T2-F15-01" "2" "F15" "t2_f15_01_pi_captain_blocks_native_rw_and_bash" \
  "Pi Captain mode (valid MPA_SESSION_NONCE) mechanically blocks native read/write/edit/bash"
e2e_register_test "T2-F15-02" "2" "F15" "t2_f15_02_pi_subagent_blocks_native_sync_bash" \
  "Pi Subagent mode blocks native sync bash, strips AGENT_CHANNEL_*, mounts exec-mcp"
e2e_register_test "T2-F15-03" "2" "F15" "t2_f15_03_pi_tampered_nonce_fails_closed" \
  "Pi Captain with expired/tampered MPA_SESSION_NONCE fails closed against daemon handshake"
e2e_register_test "T2-F15-04" "2" "F15" "t2_f15_04_dsh_captain_overlay_and_reasoning_effort" \
  "DSH Captain --patch overlay disables tool-fs/tool-bash/tool-subagent* & validates reasoning_effort"
e2e_register_test "T2-F15-05" "2" "F15" "t2_f15_05_dsh_pi_headless_fallback_preserves_restrictions" \
  "DSH/Pi headless fallback preserves Captain/Subagent tool restrictions"

e2e_register_test "T2-F16-01" "2" "F16" "t2_f16_01_codex_captain_blocks_shell_and_writes" \
  "Codex Captain enforces shell_tool=false, sandbox=read-only, approval_mode=approve"
e2e_register_test "T2-F16-02" "2" "F16" "t2_f16_02_codex_pretooluse_denies_with_reason_no_deadlock" \
  "Codex PreToolUse hook returns non-empty permissionDecisionReason without interactive deadlock"
e2e_register_test "T2-F16-03" "2" "F16" "t2_f16_03_agy_acp_relative_app_data_dir_and_isolated_home" \
  "AGY acp uses relative --app-data-dir antigravity-cli, isolated HOME, zero AGENTS.md"
e2e_register_test "T2-F16-04" "2" "F16" "t2_f16_04_agy_pretooluse_hook_conversation_scoped" \
  "AGY PreToolUse matcher:* denies Captain tools scoped by conversationId without affecting daily"
e2e_register_test "T2-F16-05" "2" "F16" "t2_f16_05_agy_server_discover_rejects_cleanly_fallback_initialize" \
  "AGY mcp_config.json + agent-channel mcp rejects server/discover cleanly so initialize succeeds"

if [[ "${BASH_SOURCE[0]}" == "$0" ]]; then
  if [[ -z "${E2E_BIN_DIR:-}" ]]; then
    if [[ -f "$E2E_REPO_ROOT/target/release/agent-channel" && -x "$E2E_REPO_ROOT/target/release/agent-channel" ]]; then
      export E2E_BIN_DIR="$E2E_REPO_ROOT/target/release"
    elif [[ -f "$E2E_REPO_ROOT/target/debug/agent-channel" && -x "$E2E_REPO_ROOT/target/debug/agent-channel" ]]; then
      export E2E_BIN_DIR="$E2E_REPO_ROOT/target/debug"
    fi
  fi
  e2e_dispatch_registered
fi
