#!/usr/bin/env bash
set -euo pipefail

SCRIPT_DIR="$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")" && pwd)"
HOME="${HOME:-$(getent passwd "$(id -un)" 2>/dev/null | cut -d: -f6 || true)}"

readonly -a MPA_BINARIES=(agent-channel agent-memory-tui mpa_project mpa_agent)
readonly -a ALL_HARNESSES=(dsh codex agy pi)

PREFIX_ARG=""
BIN_DIR_ARG=""
HARNESSES_ARG=""
HARNESSES_EXPLICIT=0
YES_MODE=0
SKIP_BUILD=0
CHECK_ONLY=0

usage() {
  cat <<'EOF'
My-Power-Agent Installer

USAGE:
  ./install.sh [OPTIONS]

OPTIONS:
  --prefix <DIR>             Installation prefix (default: $PREFIX or $HOME/.local)
  --bin-dir <DIR>            Binary install directory (default: $BIN_DIR or <prefix>/bin)
  --harnesses <LIST>         Harnesses to configure: all, none, or comma-separated (dsh,codex,agy,pi)
  --plugins <LIST>           Alias for --harnesses
  --plugin <LIST>            Alias for --harnesses
  --no-plugins               Skip plugin configuration (alias for --harnesses none)
  --skip-plugins             Alias for --no-plugins
  -y, --yes                  Non-interactive mode (accept defaults / configure all detected harnesses)
  --non-interactive          Alias for --yes
  --skip-build               Skip cargo build and install prebuilt release binaries
  --check-only               Check prerequisites and detect harnesses without modifying any files
  --check                    Alias for --check-only
  --env-check                Alias for --check-only
  -h, --help                 Show this help message and exit

ENVIRONMENT OVERRIDES:
  HOME                       User home directory (controls ~/.local/share/my-power-agent & ~/.gemini)
  PREFIX                     Default installation prefix
  BIN_DIR                    Default binary installation directory
  DSH_HOME                   DSH config directory (default: $HOME/.dsh)
  CODEX_HOME                 Codex config directory (default: $HOME/.codex)
  PI_CODING_AGENT_DIR        Pi agent config directory (default: $HOME/.pi/agent)
  MPA_DSH_BIN                Explicit dsh binary path override
  MPA_CODEX_BIN              Explicit codex binary path override
  MPA_AGY_BIN                Explicit agy binary path override
  MPA_PI_BIN                 Explicit pi binary path override
  CARGO_TARGET_DIR           Custom Cargo target directory when building/installing from source
EOF
}

die() {
  printf 'install.sh: error: %s\n' "$*" >&2
  exit 1
}

die_usage() {
  printf 'install.sh: error: %s\n' "$*" >&2
  printf "Run '%s --help' for usage.\n" "$0" >&2
  exit 2
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    -h|--help)
      usage
      exit 0
      ;;
    --prefix)
      [[ $# -ge 2 ]] || die_usage "missing value for --prefix"
      PREFIX_ARG="$2"
      shift 2
      ;;
    --prefix=*)
      PREFIX_ARG="${1#*=}"
      shift
      ;;
    --bin-dir)
      [[ $# -ge 2 ]] || die_usage "missing value for --bin-dir"
      BIN_DIR_ARG="$2"
      shift 2
      ;;
    --bin-dir=*)
      BIN_DIR_ARG="${1#*=}"
      shift
      ;;
    --harnesses|--plugins|--plugin)
      [[ $# -ge 2 ]] || die_usage "missing value for $1"
      HARNESSES_ARG="$2"
      HARNESSES_EXPLICIT=1
      shift 2
      ;;
    --harnesses=*|--plugins=*|--plugin=*)
      HARNESSES_ARG="${1#*=}"
      HARNESSES_EXPLICIT=1
      shift
      ;;
    --no-plugins|--skip-plugins)
      HARNESSES_ARG="none"
      HARNESSES_EXPLICIT=1
      shift
      ;;
    -y|--yes|--non-interactive)
      YES_MODE=1
      shift
      ;;
    --skip-build)
      SKIP_BUILD=1
      shift
      ;;
    --check-only|--check|--env-check)
      CHECK_ONLY=1
      shift
      ;;
    --)
      shift
      [[ $# -eq 0 ]] || die_usage "unexpected positional argument: $1"
      ;;
    -*)
      die_usage "unknown option: $1"
      ;;
    *)
      die_usage "unexpected positional argument: $1"
      ;;
  esac
done

PREFIX_VAL="${PREFIX_ARG:-${PREFIX:-${HOME:+$HOME/.local}}}"
[[ -n "$PREFIX_VAL" ]] || PREFIX_VAL="/usr/local"
BIN_DIR_VAL="${BIN_DIR_ARG:-${BIN_DIR:-$PREFIX_VAL/bin}}"

trim() {
  local s="$1"
  s="${s#"${s%%[![:space:]]*}"}"
  s="${s%"${s##*[![:space:]]}"}"
  printf '%s' "$s"
}

resolve_real_file() {
  local cand="$1"
  [[ -e "$cand" || -L "$cand" ]] || return 1
  local resolved=""
  if command -v readlink >/dev/null 2>&1; then
    resolved="$(readlink -f -- "$cand" 2>/dev/null || true)"
  fi
  if [[ -z "$resolved" ]] && command -v realpath >/dev/null 2>&1; then
    resolved="$(realpath -- "$cand" 2>/dev/null || true)"
  fi
  if [[ -z "$resolved" && -f "$cand" && -x "$cand" && ! -L "$cand" ]]; then
    resolved="$cand"
  fi
  [[ -n "$resolved" && -f "$resolved" && -x "$resolved" ]] || return 1
  printf '%s\n' "$resolved"
}

probe_version_line() {
  local bin_path="$1"
  local resolved=""
  resolved="$(resolve_real_file "$bin_path" 2>/dev/null || true)"

  # Managed Pi launcher runs cleanupManagedInstall() on every invocation, touching
  # $PI_MANAGED_INSTALL_ROOT even under an isolated HOME/PI_CODING_AGENT_DIR.
  # Read its pinned current-version file directly without executing the wrapper.
  if [[ -n "$resolved" && -r "$resolved" ]] && head -c 4096 "$resolved" 2>/dev/null | grep -q 'PI_MANAGED_INSTALL_ROOT='; then
    local pi_install_ver_file
    pi_install_ver_file="$(dirname -- "$(dirname -- "$resolved")")/install/current-version"
    if [[ -r "$pi_install_ver_file" ]]; then
      local pver=""
      IFS= read -r pver < "$pi_install_ver_file" || true
      pver="$(trim "$pver")"
      if [[ -n "$pver" ]]; then
        printf '%s' "$pver"
        return 0
      fi
    fi
  fi

  local raw=""
  if command -v timeout >/dev/null 2>&1; then
    raw="$(CODEX_HOME="/nonexistent/mpa-probe" timeout 5 "$bin_path" --version </dev/null 2>/dev/null || true)"
    if [[ -z "$(trim "$raw")" ]]; then
      raw="$(CODEX_HOME="/nonexistent/mpa-probe" timeout 5 "$bin_path" --version </dev/null 2>&1 || true)"
    fi
  else
    raw="$(CODEX_HOME="/nonexistent/mpa-probe" "$bin_path" --version </dev/null 2>/dev/null || true)"
    if [[ -z "$(trim "$raw")" ]]; then
      raw="$(CODEX_HOME="/nonexistent/mpa-probe" "$bin_path" --version </dev/null 2>&1 || true)"
    fi
  fi
  raw="$(printf '%s\n' "$raw" | awk 'NF { print; exit }')"
  raw="$(trim "$raw")"
  if [[ -z "$raw" ]]; then
    printf 'unknown'
  else
    printf '%s' "$raw"
  fi
}

find_tool_in_path() {
  local tool="$1"
  local dir cand
  local -a path_dirs=()
  IFS=':' read -r -a path_dirs <<< "${PATH:-}"
  for dir in "${path_dirs[@]}"; do
    [[ -n "$dir" ]] || continue
    cand="$dir/$tool"
    if resolve_real_file "$cand" >/dev/null 2>&1; then
      printf '%s\n' "$cand"
      return 0
    fi
  done
  return 1
}

report_tool() {
  local label="$1"
  local cmd="$2"
  local note="${3:-}"
  local found=""
  if found="$(find_tool_in_path "$cmd" 2>/dev/null)"; then
    local ver
    ver="$(probe_version_line "$found")"
    printf '  [x] %-10s found (%s, %s)\n' "$label" "$found" "$ver"
    return 0
  else
    if [[ -n "$note" ]]; then
      printf '  [ ] %-10s not found (%s)\n' "$label" "$note"
    else
      printf '  [ ] %-10s not found\n' "$label"
    fi
    return 1
  fi
}

detect_c_linker() {
  local c
  for c in cc gcc clang; do
    if find_tool_in_path "$c" >/dev/null 2>&1; then
      printf '%s\n' "$c"
      return 0
    fi
  done
  return 1
}

declare -A HARNESS_PATH=()
declare -A HARNESS_VER=()
declare -A HARNESS_BROKEN=()
declare -a DETECTED_HARNESSES=()

collect_nvm_bin_dirs() {
  [[ -n "${HOME:-}" && -d "$HOME/.nvm/versions/node" ]] || return 0
  local -a dirs=()
  local prev_nullglob=0
  shopt -q nullglob && prev_nullglob=1
  shopt -s nullglob
  dirs=("$HOME/.nvm/versions/node"/*/bin)
  (( prev_nullglob )) || shopt -u nullglob
  [[ ${#dirs[@]} -gt 0 ]] || return 0

  # Sort by numeric semver descending (major, minor, patch) portably across Linux/macOS
  local d ver_dir base stripped
  while IFS= read -r d; do
    [[ -n "$d" && -d "$d" ]] && printf '%s\n' "$d"
  done < <(
    for ver_dir in "${dirs[@]}"; do
      base="$(basename -- "$(dirname -- "$ver_dir")")"
      stripped="${base#[vV]}"
      stripped="${stripped%%[-+]*}"
      IFS='.' read -r maj min pat _ <<< "$stripped"
      [[ "${maj:-}" =~ ^[0-9]+$ ]] || maj=0
      [[ "${min:-}" =~ ^[0-9]+$ ]] || min=0
      [[ "${pat:-}" =~ ^[0-9]+$ ]] || pat=0
      printf '%010d\t%010d\t%010d\t%s\t%s\n' "$maj" "$min" "$pat" "$base" "$ver_dir"
    done | LC_ALL=C sort -r | cut -f5-
  )
}

detect_single_harness() {
  local h="$1"
  local env_var=""
  case "$h" in
    dsh) env_var="MPA_DSH_BIN" ;;
    codex) env_var="MPA_CODEX_BIN" ;;
    agy) env_var="MPA_AGY_BIN" ;;
    pi) env_var="MPA_PI_BIN" ;;
  esac

  local override="${!env_var:-}"
  if [[ -n "$override" ]]; then
    if resolve_real_file "$override" >/dev/null 2>&1; then
      HARNESS_PATH["$h"]="$override"
      HARNESS_VER["$h"]="$(probe_version_line "$override")"
      DETECTED_HARNESSES+=("$h")
      return 0
    fi
    if [[ -L "$override" ]]; then
      HARNESS_BROKEN["$h"]="$override"
    fi
    return 1
  fi

  local -a candidates=()
  local dir
  local -a path_dirs=()
  IFS=':' read -r -a path_dirs <<< "${PATH:-}"
  for dir in "${path_dirs[@]}"; do
    [[ -n "$dir" ]] && candidates+=("$dir/$h")
  done

  if [[ -n "${HOME:-}" ]]; then
    candidates+=(
      "$HOME/.local/bin/$h"
      "$HOME/.cargo/bin/$h"
    )
    while IFS= read -r dir; do
      [[ -n "$dir" ]] && candidates+=("$dir/$h")
    done < <(collect_nvm_bin_dirs)
    candidates+=(
      "$HOME/.bun/bin/$h"
      "$HOME/.local/share/pnpm/bin/$h"
      "$HOME/.local/share/pnpm/$h"
      "$HOME/.npm-global/bin/$h"
      "$HOME/.dsh/bin/$h"
      "$HOME/.pi/agent/bin/$h"
    )
  fi
  candidates+=("/usr/local/bin/$h")

  local cand broken=""
  for cand in "${candidates[@]}"; do
    [[ -e "$cand" || -L "$cand" ]] || continue
    if resolve_real_file "$cand" >/dev/null 2>&1; then
      HARNESS_PATH["$h"]="$cand"
      HARNESS_VER["$h"]="$(probe_version_line "$cand")"
      DETECTED_HARNESSES+=("$h")
      return 0
    elif [[ -L "$cand" && -z "$broken" ]]; then
      broken="$cand"
    fi
  done

  if [[ -n "$broken" ]]; then
    HARNESS_BROKEN["$h"]="$broken"
  fi
  return 1
}

run_preflight_report() {
  printf '=== Environment & Prerequisites ===\n'
  local has_cargo=0 has_rustc=0 has_cc=0
  report_tool "cargo" "cargo" "needed to build from source" && has_cargo=1 || true
  report_tool "rustc" "rustc" "needed to build from source" && has_rustc=1 || true
  local cc_bin=""
  if cc_bin="$(detect_c_linker 2>/dev/null)"; then
    report_tool "cc" "$cc_bin" || true
    has_cc=1
  else
    printf '  [ ] %-10s not found (C linker cc/gcc/clang needed to build from source)\n' "cc"
  fi
  report_tool "git" "git" "recommended for hub.git workspaces" || true
  report_tool "node" "node" "required by dsh/codex/agy/pi plugins" || true
  report_tool "python3" "python3" "optional helper" || true
  report_tool "jq" "jq" "optional JSON helper" || true
  report_tool "curl" "curl" "optional HTTP helper" || true

  printf '\n=== Harness Detection ===\n'
  local h
  for h in "${ALL_HARNESSES[@]}"; do
    if detect_single_harness "$h"; then
      printf '  [x] %-8s installed (%s, version: %s)\n' "$h" "${HARNESS_PATH[$h]}" "${HARNESS_VER[$h]}"
    elif [[ -n "${HARNESS_BROKEN[$h]:-}" ]]; then
      printf '  [ ] %-8s not installed (broken symlink: %s)\n' "$h" "${HARNESS_BROKEN[$h]}"
    else
      printf '  [ ] %-8s not installed\n' "$h"
    fi
  done

  if [[ "$has_cargo" -eq 0 || "$has_rustc" -eq 0 || "$has_cc" -eq 0 ]]; then
    return 0
  fi
  return 0
}

check_dir_writable_early() {
  local target="$1"
  local cur="$target"
  local parent=""
  while [[ ! -e "$cur" && ! -L "$cur" ]]; do
    parent="$(dirname -- "$cur")"
    if [[ "$parent" == "$cur" ]]; then
      break
    fi
    cur="$parent"
  done

  if [[ -L "$cur" && ! -e "$cur" ]]; then
    die "permission denied / unwritable target '$target' (dangling symlink at '$cur')"
  fi
  if [[ -e "$cur" && ! -d "$cur" ]]; then
    die "target path '$target' is blocked by non-directory '$cur'"
  fi
  if [[ ! -w "$cur" ]]; then
    die "permission denied: target directory '$target' is not writable (ancestor '$cur' is not writable)"
  fi

  # Even as euid 0, verify special filesystems (e.g., /proc) or read-only mounts are actually writable.
  if [[ "$(id -u)" == "0" ]]; then
    if [[ "$cur" == /proc || "$cur" == /proc/* || "$cur" == /sys || "$cur" == /sys/* ]]; then
      die "permission denied / read-only target '$target' (cannot write under '$cur')"
    fi
    local probe=""
    if probe="$(mktemp "$cur/.mpa-write-probe.XXXXXX" 2>/dev/null)"; then
      rm -f -- "$probe"
    else
      die "permission denied / read-only target '$target' (cannot write into '$cur')"
    fi
  fi
}

validate_harnesses_arg() {
  local raw="$1"
  local low
  low="$(printf '%s' "$raw" | tr '[:upper:]' '[:lower:]')"
  low="$(trim "$low")"
  case "$low" in
    all|none)
      return 0
      ;;
    "")
      die_usage "--harnesses value cannot be empty"
      ;;
  esac

  local -a toks=()
  local tok trimmed matched
  IFS=',' read -r -a toks <<< "$low"
  for tok in "${toks[@]}"; do
    trimmed="$(trim "$tok")"
    [[ -n "$trimmed" ]] || die_usage "empty harness name in --harnesses '$raw'"
    matched=0
    local h
    for h in "${ALL_HARNESSES[@]}"; do
      if [[ "$trimmed" == "$h" ]]; then
        matched=1
        break
      fi
    done
    [[ "$matched" -eq 1 ]] || die_usage "unknown harness '$trimmed' in --harnesses (expected: all, none, or subset of dsh,codex,agy,pi)"
  done
}

resolve_plugin_src_dir() {
  if [[ -d "$SCRIPT_DIR/plugins" ]]; then
    printf '%s\n' "$SCRIPT_DIR/plugins"
    return 0
  fi
  return 1
}

resolve_prebuilt_bin_dir() {
  local target_release="${CARGO_TARGET_DIR:-$SCRIPT_DIR/target}/release"
  local cand_dir="" ok=1 b
  for cand_dir in "$target_release" "$SCRIPT_DIR"; do
    ok=1
    for b in "${MPA_BINARIES[@]}"; do
      if [[ ! -f "$cand_dir/$b" || ! -x "$cand_dir/$b" ]]; then
        ok=0
        break
      fi
    done
    if [[ "$ok" -eq 1 ]]; then
      printf '%s\n' "$cand_dir"
      return 0
    fi
  done
  return 1
}

atomic_install_file() {
  local src="$1"
  local dest="$2"
  local mode="$3"
  local dest_dir tmp
  dest_dir="$(dirname -- "$dest")"
  mkdir -p -- "$dest_dir" || die "permission denied: cannot create directory '$dest_dir'"
  tmp="$(mktemp "$dest_dir/.mpa-install.XXXXXX")" || die "permission denied: cannot write to '$dest_dir'"
  cp -- "$src" "$tmp"
  chmod "$mode" "$tmp"
  mv -f -- "$tmp" "$dest"
}

atomic_write_stdin() {
  local dest="$1"
  local mode="$2"
  local dest_dir tmp
  dest_dir="$(dirname -- "$dest")"
  mkdir -p -- "$dest_dir" || die "permission denied: cannot create directory '$dest_dir'"
  tmp="$(mktemp "$dest_dir/.mpa-install.XXXXXX")" || die "permission denied: cannot write to '$dest_dir'"
  cat > "$tmp"
  chmod "$mode" "$tmp"
  mv -f -- "$tmp" "$dest"
}

copy_plugins_share_dir() {
  local src_plugins="$1"
  local dest_plugins="$2"
  local parent_dir
  parent_dir="$(dirname -- "$dest_plugins")"
  # Only install share assets if target parent ancestor is writable
  local cur="$parent_dir" parent=""
  while [[ ! -e "$cur" && ! -L "$cur" ]]; do
    parent="$(dirname -- "$cur")"
    [[ "$parent" == "$cur" ]] && break
    cur="$parent"
  done
  [[ -d "$cur" && -w "$cur" ]] || return 0
  mkdir -p -- "$dest_plugins" 2>/dev/null || return 0

  local rel mode
  while IFS= read -r -d '' src_file; do
    rel="${src_file#"$src_plugins"/}"
    mode="0644"
    [[ -x "$src_file" || "$rel" == *.mjs ]] && mode="0755"
    atomic_install_file "$src_file" "$dest_plugins/$rel" "$mode"
  done < <(find "$src_plugins" -type f -print0 | LC_ALL=C sort -z)
}

json_upsert_pi_settings() {
  local settings_path="$1"
  local pkg_dir="$2"
  local settings_dir tmp
  settings_dir="$(dirname -- "$settings_path")"
  mkdir -p -- "$settings_dir"
  tmp="$(mktemp "$settings_dir/.settings.XXXXXX")"

  if command -v python3 >/dev/null 2>&1; then
    python3 - "$settings_path" "$pkg_dir" "$tmp" <<'PYEOF'
import json, os, sys

src, pkg_dir, out_tmp = sys.argv[1:4]
data = {}
if os.path.isfile(src):
    raw = open(src, "r", encoding="utf-8").read().strip()
    if raw:
        data = json.loads(raw)
        if not isinstance(data, dict):
            raise SystemExit(f"Expected JSON object in {src}")

pkgs = data.get("packages")
if pkgs is None:
    pkgs = []
if not isinstance(pkgs, list):
    raise SystemExit(f"Expected 'packages' array in {src}")

filtered = []
for entry in pkgs:
    if isinstance(entry, str):
        norm = entry.rstrip("/")
        if norm == pkg_dir.rstrip("/") or norm.endswith("/my-power-agent-pi") or norm == "my-power-agent-pi":
            continue
    filtered.append(entry)
filtered.append(pkg_dir)
data["packages"] = filtered

with open(out_tmp, "w", encoding="utf-8") as fh:
    json.dump(data, fh, indent=2, ensure_ascii=False)
    fh.write("\n")
PYEOF
  elif command -v node >/dev/null 2>&1; then
    node - "$settings_path" "$pkg_dir" "$tmp" <<'JSEOF'
const fs = require("node:fs");
const [src, pkgDir, outTmp] = process.argv.slice(2);
let data = {};
if (fs.existsSync(src)) {
  const raw = fs.readFileSync(src, "utf8").trim();
  if (raw) {
    data = JSON.parse(raw);
    if (!data || typeof data !== "object" || Array.isArray(data)) {
      throw new Error(`Expected JSON object in ${src}`);
    }
  }
}
const pkgs = Array.isArray(data.packages) ? data.packages : [];
const normTarget = pkgDir.replace(/\/+$/, "");
const filtered = pkgs.filter((entry) => {
  if (typeof entry !== "string") return true;
  const norm = entry.replace(/\/+$/, "");
  return norm !== normTarget && !norm.endsWith("/my-power-agent-pi") && norm !== "my-power-agent-pi";
});
filtered.push(pkgDir);
data.packages = filtered;
fs.writeFileSync(outTmp, `${JSON.stringify(data, null, 2)}\n`, "utf8");
JSEOF
  elif command -v jq >/dev/null 2>&1; then
    if [[ -s "$settings_path" ]] && [[ -n "$(tr -d '[:space:]' < "$settings_path")" ]]; then
      jq --arg pkg "$pkg_dir" '
        .packages = ((.packages // [])
          | map(select((type == "string" and (sub("/+$"; "") == ($pkg | sub("/+$"; "")) or endswith("/my-power-agent-pi") or . == "my-power-agent-pi")) | not))
          + [$pkg])
      ' "$settings_path" > "$tmp"
    else
      jq -n --arg pkg "$pkg_dir" '{packages: [$pkg]}' > "$tmp"
    fi
  else
    rm -f -- "$tmp"
    die "python3, node, or jq is required to update Pi settings.json"
  fi

  chmod 0644 "$tmp"
  mv -f -- "$tmp" "$settings_path"
}

json_upsert_agy_mcp() {
  local mcp_path="$1"
  local agent_bin="$2"
  local mcp_dir tmp
  mcp_dir="$(dirname -- "$mcp_path")"
  mkdir -p -- "$mcp_dir"
  tmp="$(mktemp "$mcp_dir/.mcp_config.XXXXXX")"

  if command -v python3 >/dev/null 2>&1; then
    python3 - "$mcp_path" "$agent_bin" "$tmp" <<'PYEOF'
import json, os, sys

src, agent_bin, out_tmp = sys.argv[1:4]
data = {}
if os.path.isfile(src):
    raw = open(src, "r", encoding="utf-8").read().strip()
    if raw:
        data = json.loads(raw)
        if not isinstance(data, dict):
            raise SystemExit(f"Expected JSON object in {src}")

servers = data.get("mcpServers")
if servers is None:
    servers = {}
if not isinstance(servers, dict):
    raise SystemExit(f"Expected 'mcpServers' object in {src}")

servers["agent_channel"] = {
    "command": agent_bin,
    "args": ["mcp"],
    "timeoutSeconds": 75,
}
data["mcpServers"] = servers

with open(out_tmp, "w", encoding="utf-8") as fh:
    json.dump(data, fh, indent=2, ensure_ascii=False)
    fh.write("\n")
PYEOF
  elif command -v node >/dev/null 2>&1; then
    node - "$mcp_path" "$agent_bin" "$tmp" <<'JSEOF'
const fs = require("node:fs");
const [src, agentBin, outTmp] = process.argv.slice(2);
let data = {};
if (fs.existsSync(src)) {
  const raw = fs.readFileSync(src, "utf8").trim();
  if (raw) {
    data = JSON.parse(raw);
    if (!data || typeof data !== "object" || Array.isArray(data)) {
      throw new Error(`Expected JSON object in ${src}`);
    }
  }
}
if (!data.mcpServers || typeof data.mcpServers !== "object" || Array.isArray(data.mcpServers)) {
  data.mcpServers = {};
}
data.mcpServers.agent_channel = {
  command: agentBin,
  args: ["mcp"],
  timeoutSeconds: 75,
};
fs.writeFileSync(outTmp, `${JSON.stringify(data, null, 2)}\n`, "utf8");
JSEOF
  elif command -v jq >/dev/null 2>&1; then
    if [[ -s "$mcp_path" ]] && [[ -n "$(tr -d '[:space:]' < "$mcp_path")" ]]; then
      jq --arg cmd "$agent_bin" '.mcpServers = ((.mcpServers // {}) + {agent_channel: {command: $cmd, args: ["mcp"], timeoutSeconds: 75}})' "$mcp_path" > "$tmp"
    else
      jq -n --arg cmd "$agent_bin" '{mcpServers: {agent_channel: {command: $cmd, args: ["mcp"], timeoutSeconds: 75}}}' > "$tmp"
    fi
  else
    rm -f -- "$tmp"
    die "python3, node, or jq is required to update AGY mcp_config.json"
  fi

  chmod 0644 "$tmp"
  mv -f -- "$tmp" "$mcp_path"
}

configure_dsh() {
  local plugin_src="$1"
  local agent_bin="$2"
  local dsh_dir="${DSH_HOME:-$HOME/.dsh}"
  local patch_file="$dsh_dir/cordis.patch.yml"
  mkdir -p -- "$dsh_dir"

  # Escape single quotes for YAML single-quoted !!js expression if needed
  local js_bin="${agent_bin//\'/\\\'}"
  js_bin="${js_bin//\"/\\\"}"

  local block
  block="$(cat <<EOF
- insert:
    - id: mcp-agent-channel
      name: '@deepseek-ai/dsh-mcp-client'
      config:
        serverName: agent_channel
        transport: stdio
        command: !!js 'process.env.AGENT_CHANNEL_BIN || "${js_bin}"'
        args:
          - mcp
        env:
          AGENT_CHANNEL_STATE_DIR: !!js 'process.env.AGENT_CHANNEL_STATE_DIR || ""'
          AGENT_CHANNEL_CREDENTIALS_FILE: !!js 'process.env.AGENT_CHANNEL_CREDENTIALS_FILE || ""'
        startupTimeoutMs: 10000
        toolCallTimeoutMs: 75000
EOF
)"

  if [[ -f "$patch_file" ]] && grep -Eq '^[[:space:]]*(-[[:space:]]+)?id:[[:space:]]*["'\'']?mcp-agent-channel["'\'']?[[:space:]]*$' "$patch_file"; then
    printf '  [x] dsh:   already configured in %s\n' "$patch_file"
    return 0
  fi

  local existing_stripped=""
  if [[ -f "$patch_file" ]]; then
    existing_stripped="$(tr -d '[:space:]' < "$patch_file")"
  fi

  if [[ ! -f "$patch_file" || -z "$existing_stripped" || "$existing_stripped" == "[]" ]]; then
    printf '%s\n' "$block" | atomic_write_stdin "$patch_file" 0644
  else
    {
      cat "$patch_file"
      if [[ -s "$patch_file" ]] && [[ "$(tail -c 1 "$patch_file" | wc -l)" -eq 0 ]]; then
        printf '\n'
      fi
      printf '%s\n' "$block"
    } | atomic_write_stdin "$patch_file" 0644
  fi
  printf '  [x] dsh:   configured daily MCP overlay in %s\n' "$patch_file"
}

configure_codex() {
  local plugin_src="$1"
  local agent_bin="$2"
  local codex_dir="${CODEX_HOME:-$HOME/.codex}"
  local plugin_dest="$codex_dir/plugins/agent-channel"
  local config_toml="$codex_dir/config.toml"

  atomic_install_file "$plugin_src/codex/.codex-plugin/plugin.json" "$plugin_dest/.codex-plugin/plugin.json" 0644
  atomic_install_file "$plugin_src/codex/.mcp.json" "$plugin_dest/.mcp.json" 0644
  atomic_install_file "$plugin_src/codex/config.toml.example" "$plugin_dest/config.toml.example" 0644
  atomic_install_file "$plugin_src/codex/hooks.json" "$plugin_dest/hooks.json" 0644
  atomic_install_file "$plugin_src/codex/hooks/mpa-hook.mjs" "$plugin_dest/hooks/mpa-hook.mjs" 0755

  if [[ -f "$config_toml" ]] && grep -Eq '^[[:space:]]*\[mcp_servers\.agent_channel\][[:space:]]*(#.*)?$' "$config_toml"; then
    printf '  [x] codex: plugin copied to %s; [mcp_servers.agent_channel] already present in %s\n' "$plugin_dest" "$config_toml"
    return 0
  fi

  local toml_escaped="${agent_bin//\\/\\\\}"
  toml_escaped="${toml_escaped//\"/\\\"}"

  local toml_block
  toml_block="$(cat <<EOF
[mcp_servers.agent_channel]
command = "${toml_escaped}"
args = ["mcp"]
env_vars = ["AGENT_CHANNEL_STATE_DIR", "AGENT_CHANNEL_CREDENTIALS_FILE", "AGENT_CHANNEL_ID", "AGENT_CHANNEL_TOKEN"]
tool_timeout_sec = 75
default_tools_approval_mode = "approve"
EOF
)"

  local existing_stripped=""
  if [[ -f "$config_toml" ]]; then
    existing_stripped="$(tr -d '[:space:]' < "$config_toml")"
  fi

  if [[ ! -f "$config_toml" || -z "$existing_stripped" ]]; then
    printf '%s\n' "$toml_block" | atomic_write_stdin "$config_toml" 0644
  else
    {
      cat "$config_toml"
      if [[ -s "$config_toml" ]] && [[ "$(tail -c 1 "$config_toml" | wc -l)" -eq 0 ]]; then
        printf '\n'
      fi
      printf '\n%s\n' "$toml_block"
    } | atomic_write_stdin "$config_toml" 0644
  fi

  if command -v python3 >/dev/null 2>&1; then
    python3 -c 'import sys, tomllib
with open(sys.argv[1], "rb") as fh:
    tomllib.load(fh)' "$config_toml"
  fi
  printf '  [x] codex: configured plugin in %s and %s\n' "$plugin_dest" "$config_toml"
}

configure_agy() {
  local plugin_src="$1"
  local agent_bin="$2"
  local gemini_dir="$HOME/.gemini"
  local plugin_dest="$gemini_dir/config/plugins/agent-channel"

  local agy_bin="${HARNESS_PATH[agy]:-}"
  local native_ok=0
  if [[ -n "$agy_bin" && -x "$agy_bin" ]]; then
    if PATH="$BIN_DIR_VAL:$PATH" "$agy_bin" plugin install "$plugin_src/agy" >/dev/null 2>&1; then
      if [[ -s "$plugin_dest/plugin.json" ]]; then
        native_ok=1
      fi
    fi
  fi

  if [[ "$native_ok" -eq 1 ]]; then
    printf '  [x] agy:   installed via agy plugin install into %s\n' "$plugin_dest"
    return 0
  fi

  atomic_install_file "$plugin_src/agy/plugin.json" "$plugin_dest/plugin.json" 0644
  atomic_install_file "$plugin_src/agy/mcp_config.json" "$plugin_dest/mcp_config.json" 0644
  atomic_install_file "$plugin_src/agy/hooks.json" "$plugin_dest/hooks.json" 0644
  atomic_install_file "$plugin_src/agy/mpa-hook.mjs" "$plugin_dest/mpa-hook.mjs" 0755
  json_upsert_agy_mcp "$gemini_dir/config/mcp_config.json" "$agent_bin"
  printf '  [x] agy:   configured plugin in %s and %s\n' "$plugin_dest" "$gemini_dir/config/mcp_config.json"
}

configure_pi() {
  local plugin_src="$1"
  local pi_dir="${PI_CODING_AGENT_DIR:-$HOME/.pi/agent}"
  local pkg_dir="$pi_dir/packages/my-power-agent-pi"

  atomic_install_file "$plugin_src/pi/package.json" "$pkg_dir/package.json" 0644
  atomic_install_file "$plugin_src/pi/mcp.json" "$pkg_dir/mcp.json" 0644
  atomic_install_file "$plugin_src/pi/host.mjs" "$pkg_dir/host.mjs" 0755
  atomic_install_file "$plugin_src/pi/extensions/agent-channel.js" "$pkg_dir/extensions/agent-channel.js" 0644

  json_upsert_pi_settings "$pi_dir/settings.json" "$pkg_dir"
  printf '  [x] pi:    configured package in %s and %s\n' "$pkg_dir" "$pi_dir/settings.json"
}

preserve_rust_toolchain_env() {
  # If HOME was overridden (e.g. isolated install) and RUSTUP_HOME/CARGO_HOME are unset,
  # preserve the user's real rustup/cargo dirs so rustup proxies on PATH can locate toolchains.
  local real_home=""
  if command -v getent >/dev/null 2>&1; then
    real_home="$(getent passwd "$(id -un)" 2>/dev/null | cut -d: -f6 || true)"
  fi
  if [[ -n "$real_home" ]]; then
    if [[ -z "${RUSTUP_HOME:-}" && ! -d "${HOME:-}/.rustup" && -d "$real_home/.rustup" ]]; then
      export RUSTUP_HOME="$real_home/.rustup"
    fi
    if [[ -z "${CARGO_HOME:-}" && ! -d "${HOME:-}/.cargo" && -d "$real_home/.cargo" ]]; then
      export CARGO_HOME="$real_home/.cargo"
    fi
  fi
}

# 1. Pre-flight diagnostics (strictly read-only)
preserve_rust_toolchain_env
run_preflight_report

if [[ "$CHECK_ONLY" -eq 1 ]]; then
  printf '\nCheck-only mode complete; no files were modified.\n'
  exit 0
fi

# 2. Validate explicit --harnesses early before touching disk
if [[ "$HARNESSES_EXPLICIT" -eq 1 ]]; then
  validate_harnesses_arg "$HARNESSES_ARG"
fi

# 3. Validate target BIN_DIR (and PREFIX) writability BEFORE building or writing plugins
check_dir_writable_early "$BIN_DIR_VAL"
if [[ "$PREFIX_VAL" != "$BIN_DIR_VAL" && "$BIN_DIR_VAL" == "$PREFIX_VAL"/* ]]; then
  check_dir_writable_early "$PREFIX_VAL"
fi

# 4. Validate source-build prerequisites or prebuilt binaries BEFORE creating directories
IS_SOURCE_REPO=0
[[ -f "$SCRIPT_DIR/Cargo.toml" ]] && IS_SOURCE_REPO=1

PREBUILT_DIR=""
if [[ "$SKIP_BUILD" -eq 1 || "$IS_SOURCE_REPO" -eq 0 ]]; then
  PREBUILT_DIR="$(resolve_prebuilt_bin_dir 2>/dev/null || true)"
  if [[ -z "$PREBUILT_DIR" ]]; then
    die "prebuilt release binaries (${MPA_BINARIES[*]}) not found in '${CARGO_TARGET_DIR:-$SCRIPT_DIR/target}/release' or '$SCRIPT_DIR'; build first or omit --skip-build"
  fi
else
  find_tool_in_path cargo >/dev/null 2>&1 || die "missing 'cargo' (Rust toolchain cargo/rustc is required to build from source; install rustup or pass --skip-build)"
  find_tool_in_path rustc >/dev/null 2>&1 || die "missing 'rustc' (Rust toolchain cargo/rustc is required to build from source; install rustup or pass --skip-build)"
  detect_c_linker >/dev/null 2>&1 || die "missing C compiler/linker (cc/gcc/clang required to build SQLite and Rust crates)"
fi

PLUGIN_SRC_DIR="$(resolve_plugin_src_dir 2>/dev/null || true)"
[[ -n "$PLUGIN_SRC_DIR" ]] || die "plugin assets directory not found under '$SCRIPT_DIR/plugins'"

# 5. Build (if building from source) and install the 4 Rust binaries
if [[ "$SKIP_BUILD" -eq 0 && "$IS_SOURCE_REPO" -eq 1 ]]; then
  printf '\n=== Building Release Binaries ===\n'
  (cd -- "$SCRIPT_DIR" && cargo build --release --locked)
  PREBUILT_DIR="$(resolve_prebuilt_bin_dir 2>/dev/null || true)"
  [[ -n "$PREBUILT_DIR" ]] || die "cargo build succeeded but expected binaries were not found in '${CARGO_TARGET_DIR:-$SCRIPT_DIR/target}/release'"
fi

printf '\n=== Installing Binaries to %s ===\n' "$BIN_DIR_VAL"
mkdir -p -- "$BIN_DIR_VAL" || die "permission denied: cannot create '$BIN_DIR_VAL'"
for bin_name in "${MPA_BINARIES[@]}"; do
  atomic_install_file "$PREBUILT_DIR/$bin_name" "$BIN_DIR_VAL/$bin_name" 0755
  "$BIN_DIR_VAL/$bin_name" --help >/dev/null
  printf '  [x] installed %s\n' "$BIN_DIR_VAL/$bin_name"
done

install_shared_plugin_assets() {
  # Install shared plugin runtime assets for `mpa_agent hire` from any working directory
  if [[ -n "${HOME:-}" ]]; then
    copy_plugins_share_dir "$PLUGIN_SRC_DIR" "$HOME/.local/share/my-power-agent/plugins"
  fi
  if [[ "$PREFIX_VAL/share/my-power-agent/plugins" != "${HOME:-}/.local/share/my-power-agent/plugins" ]]; then
    copy_plugins_share_dir "$PLUGIN_SRC_DIR" "$PREFIX_VAL/share/my-power-agent/plugins"
  fi
}

case ":${PATH:-}:" in
  *":$BIN_DIR_VAL:"*) ;;
  *)
    printf '\nNote: %s is not currently in your PATH. Add it with:\n' "$BIN_DIR_VAL"
    printf '  export PATH="%s:$PATH"\n' "$BIN_DIR_VAL"
    ;;
esac

# 6. Select harnesses to configure
declare -a SELECTED_HARNESSES=()

is_harness_detected() {
  local target="$1" h
  for h in "${DETECTED_HARNESSES[@]}"; do
    [[ "$h" == "$target" ]] && return 0
  done
  return 1
}

append_selected_unique() {
  local target="$1" s
  for s in "${SELECTED_HARNESSES[@]}"; do
    [[ "$s" == "$target" ]] && return 0
  done
  SELECTED_HARNESSES+=("$target")
}

printf '\n=== Harness Plugin Configuration ===\n'

if [[ "$HARNESSES_EXPLICIT" -eq 1 ]]; then
  low_arg="$(printf '%s' "$HARNESSES_ARG" | tr '[:upper:]' '[:lower:]')"
  low_arg="$(trim "$low_arg")"
  if [[ "$low_arg" == "none" ]]; then
    install_shared_plugin_assets
    printf 'Skipping plugin configuration (--harnesses none).\n'
    exit 0
  elif [[ "$low_arg" == "all" ]]; then
    if [[ ${#DETECTED_HARNESSES[@]} -eq 0 ]]; then
      install_shared_plugin_assets
      printf '0 harnesses detected; skipping plugin configuration.\n'
      exit 0
    fi
    SELECTED_HARNESSES=("${DETECTED_HARNESSES[@]}")
  else
    IFS=',' read -r -a req_list <<< "$low_arg"
    for req in "${req_list[@]}"; do
      req="$(trim "$req")"
      if is_harness_detected "$req"; then
        append_selected_unique "$req"
      else
        printf 'Warning: requested harness '\''%s'\'' is not detected on this system; skipping.\n' "$req" >&2
      fi
    done
    if [[ ${#SELECTED_HARNESSES[@]} -eq 0 ]]; then
      install_shared_plugin_assets
      printf 'No detected harnesses matched selection; skipping plugin configuration.\n'
      exit 0
    fi
  fi
elif [[ ${#DETECTED_HARNESSES[@]} -eq 0 ]]; then
  install_shared_plugin_assets
  printf '0 harnesses detected; skipping plugin configuration.\n'
  exit 0
elif [[ "$YES_MODE" -eq 1 ]]; then
  SELECTED_HARNESSES=("${DETECTED_HARNESSES[@]}")
else
  printf 'Detected harnesses:\n'
  idx=1
  for h in "${DETECTED_HARNESSES[@]}"; do
    printf '  %d) %s (%s)\n' "$idx" "$h" "${HARNESS_PATH[$h]}"
    idx=$((idx + 1))
  done

  bad_attempts=0
  max_attempts=3
  while true; do
    printf "Select harnesses to configure (e.g. 1,2 or dsh,pi, 'all'/'a', 'none'/'n', Enter to skip): "
    choice=""
    if ! IFS= read -r choice; then
      printf '\n'
      if [[ "$bad_attempts" -gt 0 ]]; then
        die "invalid selection followed by EOF; aborting plugin configuration"
      fi
      install_shared_plugin_assets
      printf 'No selection provided (EOF); skipping plugin configuration.\n'
      exit 0
    fi

    choice="$(trim "$choice")"
    choice_low="$(printf '%s' "$choice" | tr '[:upper:]' '[:lower:]')"
    if [[ -z "$choice_low" || "$choice_low" == "n" || "$choice_low" == "none" || "$choice_low" == "0" ]]; then
      install_shared_plugin_assets
      printf 'Skipping plugin configuration.\n'
      exit 0
    elif [[ "$choice_low" == "a" || "$choice_low" == "all" ]]; then
      SELECTED_HARNESSES=("${DETECTED_HARNESSES[@]}")
      break
    fi

    SELECTED_HARNESSES=()
    parse_err=""
    choice_norm="${choice_low//,/ }"
    read -r -a tokens <<< "$choice_norm"
    if [[ ${#tokens[@]} -eq 0 ]]; then
      parse_err="empty selection"
    else
      for tok in "${tokens[@]}"; do
        if [[ "$tok" =~ ^[0-9]+$ ]]; then
          if (( tok >= 1 && tok <= ${#DETECTED_HARNESSES[@]} )); then
            append_selected_unique "${DETECTED_HARNESSES[$((tok - 1))]}"
          else
            parse_err="index '$tok' out of range (1..${#DETECTED_HARNESSES[@]})"
            break
          fi
        else
          known=0
          for h in "${ALL_HARNESSES[@]}"; do
            if [[ "$tok" == "$h" ]]; then
              known=1
              break
            fi
          done
          if [[ "$known" -eq 0 ]]; then
            parse_err="unknown harness '$tok'"
            break
          elif is_harness_detected "$tok"; then
            append_selected_unique "$tok"
          else
            parse_err="harness '$tok' is not detected"
            break
          fi
        fi
      done
    fi

    if [[ -z "$parse_err" && ${#SELECTED_HARNESSES[@]} -gt 0 ]]; then
      break
    fi

    SELECTED_HARNESSES=()
    bad_attempts=$((bad_attempts + 1))
    printf 'Invalid selection: %s\n' "${parse_err:-no valid choice}" >&2
    if (( bad_attempts >= max_attempts )); then
      die "too many invalid selections; aborting plugin configuration"
    fi
  done
fi

install_shared_plugin_assets

# 7. Configure selected harnesses idempotently (daily-safe)
AGENT_BIN_INSTALLED="$BIN_DIR_VAL/agent-channel"
for h in "${SELECTED_HARNESSES[@]}"; do
  case "$h" in
    dsh) configure_dsh "$PLUGIN_SRC_DIR" "$AGENT_BIN_INSTALLED" ;;
    codex) configure_codex "$PLUGIN_SRC_DIR" "$AGENT_BIN_INSTALLED" ;;
    agy) configure_agy "$PLUGIN_SRC_DIR" "$AGENT_BIN_INSTALLED" ;;
    pi) configure_pi "$PLUGIN_SRC_DIR" ;;
  esac
done

printf '\nDone. Installed %d binaries into %s.\n' "${#MPA_BINARIES[@]}" "$BIN_DIR_VAL"
