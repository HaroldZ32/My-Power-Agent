#!/usr/bin/env bash
if [ -z "${BASH_VERSION:-}" ] || [ "${BASH_VERSINFO[0]:-0}" -lt 5 ]; then
  echo "Error: tests/e2e/run.sh requires Bash >= 5.0 (found: ${BASH_VERSION:-non-bash})" >&2
  exit 2
fi
set -euo pipefail

export PYTHONDONTWRITEBYTECODE=1

SCRIPT_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
REPO_ROOT="$(cd "$SCRIPT_DIR/../.." && pwd)"

# shellcheck source=tests/e2e/lib/common.sh
source "$SCRIPT_DIR/lib/common.sh"

TIER="all"
BIN_DIR=""
BIN_DIR_EXPLICIT=0
FILTER="*"
DRY_RUN=0
VERIFY_COVERAGE=0
STRICT=0
KEEP_TMP=0
REPORT_JSON=""

usage() {
  cat <<'EOF'
Usage: tests/e2e/run.sh [OPTIONS]

Options:
  --tier <1|2|3|4|all>   Select test tier (default: all)
  --bin-dir <DIR>        Directory containing Rust binaries (default: target/release or target/debug)
  --filter <PATTERN>     Bash glob matched against test case ID (default: *)
  --dry-run              Run preflight, syntax checks, manifest discovery, and coverage check
  --verify-coverage      Enforce Tier 1-4 and F01-F19 coverage thresholds even if empty
  --strict               Fail if any test is skipped or coverage is incomplete
  --keep-tmp             Preserve per-case temporary directories on exit
  --report-json <FILE>   Write structured JSON report atomically
  -h, --help             Show this help message
EOF
}

while [[ $# -gt 0 ]]; do
  case "$1" in
    --tier)
      [[ $# -ge 2 ]] || { echo "Error: --tier requires an argument" >&2; exit 2; }
      TIER="$2"
      shift 2
      ;;
    --bin-dir)
      [[ $# -ge 2 ]] || { echo "Error: --bin-dir requires an argument" >&2; exit 2; }
      BIN_DIR="$2"
      BIN_DIR_EXPLICIT=1
      shift 2
      ;;
    --filter)
      [[ $# -ge 2 ]] || { echo "Error: --filter requires an argument" >&2; exit 2; }
      FILTER="$2"
      shift 2
      ;;
    --dry-run)
      DRY_RUN=1
      shift
      ;;
    --verify-coverage)
      VERIFY_COVERAGE=1
      shift
      ;;
    --strict)
      STRICT=1
      shift
      ;;
    --keep-tmp)
      KEEP_TMP=1
      shift
      ;;
    --report-json)
      [[ $# -ge 2 ]] || { echo "Error: --report-json requires an argument" >&2; exit 2; }
      REPORT_JSON="$2"
      shift 2
      ;;
    -h|--help)
      usage
      exit 0
      ;;
    *)
      echo "Error: unknown option '$1'" >&2
      usage >&2
      exit 2
      ;;
  esac
done

case "$TIER" in
  1|2|3|4|all) ;;
  *)
    echo "Error: invalid --tier '$TIER' (expected 1|2|3|4|all)" >&2
    exit 2
    ;;
esac

if [[ "$BIN_DIR_EXPLICIT" -eq 0 ]]; then
  if [[ -f "$REPO_ROOT/target/release/agent-channel" && -x "$REPO_ROOT/target/release/agent-channel" ]]; then
    BIN_DIR="$REPO_ROOT/target/release"
  elif [[ -f "$REPO_ROOT/target/debug/agent-channel" && -x "$REPO_ROOT/target/debug/agent-channel" ]]; then
    BIN_DIR="$REPO_ROOT/target/debug"
  else
    BIN_DIR=""
  fi
fi

export E2E_BIN_DIR="$BIN_DIR"
export E2E_FILTER="$FILTER"
export E2E_DRY_RUN="$DRY_RUN"
export E2E_KEEP_TMP="$KEEP_TMP"
export E2E_STRICT="$STRICT"

RUN_TMP_BASE="${E2E_TMP_BASE:-${TMPDIR:-/tmp}}"
mkdir -p "$RUN_TMP_BASE"
RUN_TMP="$(mktemp -d "${RUN_TMP_BASE%/}/mpa-e2e-runner.XXXXXX")"
chmod 0700 "$RUN_TMP"
export E2E_RUN_TMP="$RUN_TMP"

cleanup_runner() {
  rm -rf "$RUN_TMP"
}
trap cleanup_runner EXIT INT TERM

PREFLIGHT_TSV="$RUN_TMP/preflight.tsv"
PREFLIGHT_JSON="$RUN_TMP/preflight.json"
MANIFEST_TSV="$RUN_TMP/manifest.tsv"
RESULTS_TSV="$RUN_TMP/results.tsv"
: > "$PREFLIGHT_TSV"
: > "$MANIFEST_TSV"
: > "$RESULTS_TSV"

record_preflight() {
  local category="$1" name="$2" status="$3" path="$4" resolved="$5" detail="$6"
  printf '%s\t%s\t%s\t%s\t%s\t%s\n' \
    "$category" "$name" "$status" "$path" "$resolved" "$detail" >> "$PREFLIGHT_TSV"
}

e2e_preflight() {
  local probe status found resolved
  local cmd var_name

  # Core tools
  for cmd in bash python3 node jq curl git; do
    probe="$(e2e_probe_cmd "$cmd" || true)"
    IFS='|' read -r status found resolved <<< "$probe"
    var_name="E2E_HAS_$(printf '%s' "$cmd" | tr '[:lower:]-' '[:upper:]_')"
    local ok_val=0
    local detail=""
    if [[ "$status" == "available" ]]; then
      ok_val=1
      if [[ "$cmd" == "bash" && "${BASH_VERSINFO[0]:-0}" -lt 5 ]]; then
        ok_val=0
        status="version_too_old"
        detail="bash ${BASH_VERSION:-unknown} < 5.0"
      elif [[ "$cmd" == "python3" ]]; then
        if ! "$resolved" -c 'import sqlite3, websockets, requests' >/dev/null 2>&1; then
          ok_val=0
          status="missing_modules"
          detail="requires sqlite3, websockets, requests"
        fi
      elif [[ "$cmd" == "node" ]]; then
        if ! "$resolved" -e 'process.exit(typeof fetch === "function" && typeof WebSocket === "function" ? 0 : 1)' >/dev/null 2>&1; then
          ok_val=0
          status="missing_web_apis"
          detail="requires Node 24 native fetch + WebSocket"
        fi
      fi
    fi
    export "${var_name}=${ok_val}"
    record_preflight "tools" "$cmd" "$status" "$found" "$resolved" "$detail"
  done

  # Harnesses
  for cmd in dsh codex agy pi; do
    probe="$(e2e_probe_cmd "$cmd" || true)"
    IFS='|' read -r status found resolved <<< "$probe"
    var_name="E2E_HAS_$(printf '%s' "$cmd" | tr '[:lower:]-' '[:upper:]_')"
    if [[ "$status" == "available" ]]; then
      export "${var_name}=1"
    else
      export "${var_name}=0"
    fi
    record_preflight "harnesses" "$cmd" "$status" "$found" "$resolved" ""
  done

  # Docker + daemon
  probe="$(e2e_probe_cmd docker || true)"
  IFS='|' read -r status found resolved <<< "$probe"
  if [[ "$status" == "available" ]]; then
    export E2E_HAS_DOCKER=1
    if "$resolved" info >/dev/null 2>&1; then
      export E2E_HAS_DOCKER_DAEMON=1
      record_preflight "docker" "docker_daemon" "available" "$found" "$resolved" "daemon reachable"
    else
      export E2E_HAS_DOCKER_DAEMON=0
      record_preflight "docker" "docker_daemon" "daemon_down" "$found" "$resolved" "docker info failed"
    fi
  else
    export E2E_HAS_DOCKER=0
    export E2E_HAS_DOCKER_DAEMON=0
    record_preflight "docker" "docker_daemon" "$status" "$found" "$resolved" ""
  fi

  # Rust binaries
  local bin_name bin_path bin_var
  for bin_name in agent-channel mpa_project mpa_agent agent-memory-tui; do
    bin_var="E2E_HAS_$(printf '%s' "$bin_name" | tr '[:lower:]-' '[:upper:]_')"
    if [[ -n "$BIN_DIR" && -f "$BIN_DIR/$bin_name" && -x "$BIN_DIR/$bin_name" ]]; then
      bin_path="$BIN_DIR/$bin_name"
      export "${bin_var}=1"
      record_preflight "binaries" "$bin_name" "available" "$bin_path" "$(readlink -f "$bin_path" 2>/dev/null || echo "$bin_path")" ""
    else
      bin_path="${BIN_DIR:+$BIN_DIR/}$bin_name"
      export "${bin_var}=0"
      record_preflight "binaries" "$bin_name" "missing" "$bin_path" "" ""
    fi
  done

  # Installer
  if [[ -f "$REPO_ROOT/install.sh" ]]; then
    if [[ -x "$REPO_ROOT/install.sh" ]]; then
      export E2E_HAS_INSTALL_SH=1
      record_preflight "installer" "install.sh" "available" "$REPO_ROOT/install.sh" "$REPO_ROOT/install.sh" ""
    else
      export E2E_HAS_INSTALL_SH=1
      record_preflight "installer" "install.sh" "available_non_exec" "$REPO_ROOT/install.sh" "$REPO_ROOT/install.sh" ""
    fi
  else
    export E2E_HAS_INSTALL_SH=0
    record_preflight "installer" "install.sh" "missing" "$REPO_ROOT/install.sh" "" ""
  fi

  python3 - "$PREFLIGHT_TSV" "$PREFLIGHT_JSON" <<'PYEOF'
import json, sys
tsv_path, out_path = sys.argv[1], sys.argv[2]
data = {"tools": {}, "harnesses": {}, "binaries": {}, "docker_daemon": {}, "installer": {}}
with open(tsv_path, "r", encoding="utf-8") as fh:
    for line in fh:
        parts = line.rstrip("\n").split("\t")
        if len(parts) < 6:
            continue
        cat, name, status, path, resolved, detail = parts[:6]
        entry = {"status": status, "path": path, "resolved": resolved, "detail": detail}
        if cat == "docker":
            data["docker_daemon"] = entry
        elif cat in data:
            data[cat][name] = entry
with open(out_path, "w", encoding="utf-8") as out:
    json.dump(data, out, indent=2)
PYEOF
}

discover_test_files() {
  local -a tiers=()
  if [[ "$TIER" == "all" ]]; then
    tiers=(1 2 3 4)
  else
    tiers=("$TIER")
  fi
  shopt -s nullglob
  local t f
  for t in "${tiers[@]}"; do
    for f in "$SCRIPT_DIR/tier${t}"/*.sh; do
      printf '%s\t%s\n' "$t" "$f"
    done
  done
  shopt -u nullglob
}

run_static_checks() {
  local errors=0
  local f

  bash -n "$SCRIPT_DIR/run.sh" || errors=$((errors + 1))
  bash -n "$SCRIPT_DIR/lib/common.sh" || errors=$((errors + 1))
  if [[ -f "$SCRIPT_DIR/fixtures/sample-project/test.sh" ]]; then
    bash -n "$SCRIPT_DIR/fixtures/sample-project/test.sh" || errors=$((errors + 1))
  fi

  local py_file py_base
  for py_file in "$SCRIPT_DIR/lib/e2e_lib.py" "$SCRIPT_DIR/fixtures/mock_openai_server.py"; do
    if [[ -f "$py_file" ]]; then
      py_base="$(basename "$py_file")"
      PYTHONDONTWRITEBYTECODE=1 python3 -c 'import py_compile, sys; py_compile.compile(sys.argv[1], cfile=sys.argv[2], doraise=True)' \
        "$py_file" "$RUN_TMP/${py_base}.pyc" || errors=$((errors + 1))
    fi
  done

  if [[ "${E2E_HAS_NODE:-0}" == "1" && -f "$SCRIPT_DIR/lib/pi_check.mjs" ]]; then
    node --check "$SCRIPT_DIR/lib/pi_check.mjs" || errors=$((errors + 1))
  fi

  if [[ "${E2E_HAS_JQ:-0}" == "1" ]]; then
    shopt -s nullglob
    for f in "$SCRIPT_DIR/fixtures/"*.json; do
      jq empty "$f" >/dev/null || errors=$((errors + 1))
    done
    shopt -u nullglob
  fi

  while IFS=$'\t' read -r _t file_path; do
    [[ -n "$file_path" ]] || continue
    bash -n "$file_path" || errors=$((errors + 1))
  done < <(discover_test_files)

  return "$errors"
}

enumerate_manifests() {
  local errors=0
  local had_errexit=0
  [[ $- == *e* ]] && had_errexit=1
  : > "$MANIFEST_TSV"
  while IFS=$'\t' read -r dir_tier file_path; do
    [[ -n "$file_path" ]] || continue
    local file_manifest="$RUN_TMP/file_manifest.tsv"
    : > "$file_manifest"
    set +e
    (
      set -euo pipefail
      export E2E_DRY_RUN=1
      export E2E_MANIFEST_FILE="$file_manifest"
      # shellcheck disable=SC1090
      source "$file_path"
      if [[ ${#_E2E_REG_IDS[@]} -gt 0 ]]; then
        e2e_dispatch_registered
      fi
    )
    local rc=$?
    (( had_errexit )) && set -e
    if (( rc != 0 )); then
      echo "Manifest enumeration failed for $file_path (rc=$rc)" >&2
      errors=$((errors + 1))
      continue
    fi
    while IFS=$'\t' read -r cid ctier cfeats cfn cdesc; do
      [[ -n "$cid" ]] || continue
      if [[ "$ctier" != "$dir_tier" ]]; then
        echo "Tier mismatch in $file_path: case '$cid' declared tier=$ctier inside tier$dir_tier/" >&2
        errors=$((errors + 1))
      fi
      printf '%s\t%s\t%s\t%s\t%s\n' "$cid" "$ctier" "$cfeats" "$cfn" "$cdesc" >> "$MANIFEST_TSV"
    done < "$file_manifest"
  done < <(discover_test_files)

  if (( errors > 0 )); then
    return 1
  fi
  return 0
}

verify_manifest_coverage() {
  local cov_json="$RUN_TMP/coverage.json"
  local had_errexit=0
  [[ $- == *e* ]] && had_errexit=1
  set +e
  python3 - "$MANIFEST_TSV" "$TIER" "$VERIFY_COVERAGE" "$STRICT" "$cov_json" <<'PYEOF'
import json, sys

manifest_path, tier_sel, verify_cov_s, strict_s, out_path = sys.argv[1:6]
verify_cov = verify_cov_s == "1"
strict = strict_s == "1"

seen_ids = {}
dups = []
tiers = {"1": 0, "2": 0, "3": 0, "4": 0}
tier_feats = {
    "1": {f"F{i:02d}": 0 for i in range(1, 20)},
    "2": {f"F{i:02d}": 0 for i in range(1, 20)},
}

with open(manifest_path, "r", encoding="utf-8") as fh:
    for line in fh:
        line = line.rstrip("\n")
        if not line:
            continue
        parts = line.split("\t")
        cid, tier, feats_csv = parts[0], parts[1], parts[2]
        if cid in seen_ids:
            dups.append(cid)
        seen_ids[cid] = tier
        if tier in tiers:
            tiers[tier] += 1
        for f in [x.strip() for x in feats_csv.split(",") if x.strip()]:
            if tier in tier_feats and f in tier_feats[tier]:
                tier_feats[tier][f] += 1

errors = []
if dups:
    errors.append(f"Duplicate test case IDs: {', '.join(sorted(set(dups)))}")

total_reg = sum(tiers.values())
selected = ["1", "2", "3", "4"] if tier_sel == "all" else [tier_sel]

if total_reg == 0:
    status = "bootstrap_empty"
    if verify_cov or strict:
        errors.append("0 test cases registered while --verify-coverage or --strict is active")
else:
    thresholds = {"1": 95, "2": 95, "3": 19, "4": 10}
    cov_gaps = []
    for t in selected:
        cnt = tiers[t]
        if cnt < thresholds[t]:
            cov_gaps.append(f"Tier {t} count {cnt} < required {thresholds[t]}")
        if t in ("1", "2"):
            for f, fcnt in tier_feats[t].items():
                if fcnt < 5:
                    cov_gaps.append(f"Tier {t} feature {f} count {fcnt} < required 5")
    if verify_cov or strict:
        errors.extend(cov_gaps)
    if errors:
        status = "incomplete"
    elif (
        all(tiers[t] >= thresholds[t] for t in ("1", "2", "3", "4"))
        and all(fcnt >= 5 for t in ("1", "2") for fcnt in tier_feats[t].values())
    ):
        status = "complete"
    else:
        status = "partial"

payload = {"status": status, "total_registered": total_reg, "tiers": tiers, "errors": errors}
with open(out_path, "w", encoding="utf-8") as out:
    json.dump(payload, out)
sys.exit(1 if errors else 0)
PYEOF
  local rc=$?
  (( had_errexit )) && set -e
  return "$rc"
}

print_preflight_summary() {
  python3 - "$PREFLIGHT_JSON" <<'PYEOF'
import json, sys
p = json.load(open(sys.argv[1], "r", encoding="utf-8"))
print("=== E2E Capability Preflight ===")
for cat in ("tools", "binaries", "harnesses"):
    items = [f"{k}={v['status']}" for k, v in p.get(cat, {}).items()]
    print(f"  {cat:10s}: {', '.join(items)}")
dd = p.get("docker_daemon", {})
print(f"  {'docker':10s}: {dd.get('status', 'missing')}")
PYEOF
}

START_MS="$(e2e_now_ms)"
e2e_preflight
print_preflight_summary

STATIC_OK=1
_had_errexit=0
[[ $- == *e* ]] && _had_errexit=1
set +e
run_static_checks
_rc=$?
(( _had_errexit )) && set -e
if (( _rc != 0 )); then
  STATIC_OK=0
fi

MANIFEST_OK=1
_had_errexit=0
[[ $- == *e* ]] && _had_errexit=1
set +e
enumerate_manifests
_rc=$?
(( _had_errexit )) && set -e
if (( _rc != 0 )); then
  MANIFEST_OK=0
fi

COV_OK=1
_had_errexit=0
[[ $- == *e* ]] && _had_errexit=1
set +e
verify_manifest_coverage
_rc=$?
(( _had_errexit )) && set -e
if (( _rc != 0 )); then
  COV_OK=0
fi

COV_STATUS="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["status"])' "$RUN_TMP/coverage.json")"
TOTAL_REG="$(python3 -c 'import json,sys; print(json.load(open(sys.argv[1]))["total_registered"])' "$RUN_TMP/coverage.json")"

mapfile -t COV_ERR_ARGS < <(python3 - "$RUN_TMP/coverage.json" <<'PYEOF'
import json, sys
for err in json.load(open(sys.argv[1])).get("errors", []):
    print("--coverage-error")
    print(err)
PYEOF
)

if [[ "$DRY_RUN" -eq 1 ]]; then
  FILTERED_COUNT=0
  if [[ -s "$MANIFEST_TSV" ]]; then
    while IFS=$'\t' read -r cid ctier cfeats _cfn _cdesc; do
      # shellcheck disable=SC2053
      if [[ "$cid" == $FILTER ]]; then
        FILTERED_COUNT=$((FILTERED_COUNT + 1))
        echo "[DRY-RUN] $cid (tier=$ctier, features=$cfeats)"
      fi
    done < "$MANIFEST_TSV"
  fi
  END_MS="$(e2e_now_ms)"
  DUR_MS=$(( END_MS - START_MS ))
  echo "=== Dry-Run Summary ==="
  echo "  static_ok=$STATIC_OK manifest_ok=$MANIFEST_OK coverage_status=$COV_STATUS registered=$TOTAL_REG matched_filter=$FILTERED_COUNT"
  if [[ ${#COV_ERR_ARGS[@]} -gt 0 ]]; then
    python3 - "$RUN_TMP/coverage.json" <<'PYEOF' >&2
import json, sys
for err in json.load(open(sys.argv[1])).get("errors", []):
    print(f"  COVERAGE ERROR: {err}")
PYEOF
  fi

  if [[ -n "$REPORT_JSON" ]]; then
    python3 "$E2E_LIB_PY" render-report \
      --output "$REPORT_JSON" \
      --mode "dry-run" \
      --tier "$TIER" \
      --filter "$FILTER" \
      --strict "$STRICT" \
      --bin-dir "$BIN_DIR" \
      --preflight-json "$PREFLIGHT_JSON" \
      --manifest-tsv "$MANIFEST_TSV" \
      --duration-ms "$DUR_MS" \
      --coverage-status "$COV_STATUS" \
      "${COV_ERR_ARGS[@]}"
  fi

  if [[ "$STATIC_OK" -eq 0 || "$MANIFEST_OK" -eq 0 || "$COV_OK" -eq 0 ]]; then
    exit 1
  fi
  exit 0
fi

# Live execution mode
if [[ "$STATIC_OK" -eq 0 || "$MANIFEST_OK" -eq 0 || "$COV_OK" -eq 0 ]]; then
  echo "Aborting live run due to static/manifest/coverage validation errors" >&2
  exit 1
fi

export E2E_DRY_RUN=0
export E2E_RESULTS_FILE="$RESULTS_TSV"

FILE_ERRORS=0
while IFS=$'\t' read -r _t file_path; do
  [[ -n "$file_path" ]] || continue
  _had_errexit=0
  [[ $- == *e* ]] && _had_errexit=1
  set +e
  (
    set -euo pipefail
    # shellcheck disable=SC1090
    source "$file_path"
    if [[ ${#_E2E_REG_IDS[@]} -gt 0 ]]; then
      e2e_dispatch_registered
    fi
  )
  _file_rc=$?
  (( _had_errexit )) && set -e
  if (( _file_rc != 0 )); then
    echo "Test file execution failed for $file_path (rc=$_file_rc)" >&2
    FILE_ERRORS=$((FILE_ERRORS + 1))
  fi
done < <(discover_test_files)

END_MS="$(e2e_now_ms)"
DUR_MS=$(( END_MS - START_MS ))

TOTAL=0
PASSED=0
FAILED=0
SKIPPED=0
if [[ -s "$RESULTS_TSV" ]]; then
  while IFS=$'\t' read -r _id _tier _feats st _dur _reason _desc; do
    TOTAL=$((TOTAL + 1))
    case "$st" in
      PASS) PASSED=$((PASSED + 1)) ;;
      SKIP) SKIPPED=$((SKIPPED + 1)) ;;
      *) FAILED=$((FAILED + 1)) ;;
    esac
  done < "$RESULTS_TSV"
fi

echo "=== E2E Run Summary ==="
echo "  tier=$TIER filter=$FILTER total=$TOTAL passed=$PASSED failed=$FAILED skipped=$SKIPPED duration_ms=$DUR_MS"

if [[ -n "$REPORT_JSON" ]]; then
  python3 "$E2E_LIB_PY" render-report \
    --output "$REPORT_JSON" \
    --mode "run" \
    --tier "$TIER" \
    --filter "$FILTER" \
    --strict "$STRICT" \
    --bin-dir "$BIN_DIR" \
    --preflight-json "$PREFLIGHT_JSON" \
    --manifest-tsv "$MANIFEST_TSV" \
    --results-tsv "$RESULTS_TSV" \
    --duration-ms "$DUR_MS" \
    --coverage-status "$COV_STATUS" \
    "${COV_ERR_ARGS[@]}"
fi

if [[ "$FAILED" -gt 0 || "$FILE_ERRORS" -gt 0 ]]; then
  exit 1
fi
if [[ "$STRICT" -eq 1 && ( "$SKIPPED" -gt 0 || "$TOTAL" -eq 0 ) ]]; then
  echo "Error: --strict failed (skipped=$SKIPPED, total=$TOTAL)" >&2
  exit 1
fi
exit 0
