#!/usr/bin/env bash
# Shared isolation, PGID cleanup, Git fixture, daemon, registry, and assertion helpers
# for My-Power-Agent opaque-box E2E tests.

export PYTHONDONTWRITEBYTECODE=1

E2E_LIB_DIR="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
E2E_ROOT_DIR="$(cd "$E2E_LIB_DIR/.." && pwd)"
E2E_REPO_ROOT="$(cd "$E2E_ROOT_DIR/../.." && pwd)"
E2E_FIXTURES_DIR="$E2E_ROOT_DIR/fixtures"
E2E_LIB_PY="$E2E_LIB_DIR/e2e_lib.py"
E2E_PI_CHECK_MJS="$E2E_LIB_DIR/pi_check.mjs"

E2E_LAST_PID=""
E2E_DAEMON_PID=""
E2E_DAEMON_LOG=""
E2E_ADMIN_HTTP_URL=""
E2E_ADMIN_TOKEN_FILE=""
_E2E_CLEANING_UP=0

declare -a _E2E_REG_IDS=()
declare -a _E2E_REG_TIERS=()
declare -a _E2E_REG_FEATS=()
declare -a _E2E_REG_FNS=()
declare -a _E2E_REG_DESCS=()

e2e_now_ms() {
  if [[ -n "${EPOCHREALTIME:-}" ]]; then
    local sec frac
    sec="${EPOCHREALTIME%.*}"
    frac="${EPOCHREALTIME#*.}"
    frac="${frac}000"
    echo "$(( 10#$sec * 1000 + 10#${frac:0:3} ))"
  else
    python3 -c 'import time; print(int(time.monotonic() * 1000))'
  fi
}

e2e_probe_cmd() {
  local cmd="$1" d cand resolved
  local found=""
  local -a _dirs=()
  IFS=':' read -ra _dirs <<< "${PATH:-}"
  for d in "${_dirs[@]}"; do
    [[ -n "$d" ]] || continue
    cand="$d/$cmd"
    if [[ -e "$cand" || -L "$cand" ]]; then
      found="$cand"
      break
    fi
  done
  if [[ -z "$found" ]]; then
    echo "missing||"
    return 1
  fi
  resolved="$(readlink -f "$found" 2>/dev/null || true)"
  if [[ -n "$resolved" && -f "$resolved" && -x "$resolved" ]]; then
    echo "available|$found|$resolved"
    return 0
  fi
  echo "masked_or_broken_symlink|$found|${resolved:-UNRESOLVED}"
  return 1
}

e2e_setup_env() {
  local raw_label="${1:-case}"
  local label
  label="$(printf '%s' "$raw_label" | tr -cs 'A-Za-z0-9._-' '_')"
  local base="${E2E_TMP_BASE:-${TMPDIR:-/tmp}}"
  mkdir -p "$base" || return 1

  local old_umask
  old_umask="$(umask)"
  umask 077
  E2E_TMP_ROOT="$(mktemp -d "${base%/}/mpa-e2e-${label}.XXXXXX")" || { umask "$old_umask"; return 1; }
  chmod 0700 "$E2E_TMP_ROOT" || { umask "$old_umask"; return 1; }

  export E2E_TMP_ROOT
  export HOME="$E2E_TMP_ROOT/home"
  export XDG_DATA_HOME="$E2E_TMP_ROOT/xdg_data"
  export AGENT_CHANNEL_STATE_DIR="$E2E_TMP_ROOT/state"
  export AGENT_MEMORY_DIR="$E2E_TMP_ROOT/memory"
  export DSH_HOME="$E2E_TMP_ROOT/dsh_home"
  export CODEX_HOME="$E2E_TMP_ROOT/codex_home"
  export PI_CODING_AGENT_DIR="$E2E_TMP_ROOT/pi_agent"
  export E2E_REPOS_DIR="$E2E_TMP_ROOT/repos"
  export E2E_LOGS_DIR="$E2E_TMP_ROOT/logs"

  mkdir -p -m 0700 \
    "$HOME" \
    "$XDG_DATA_HOME" \
    "$AGENT_CHANNEL_STATE_DIR" \
    "$AGENT_MEMORY_DIR" \
    "$DSH_HOME" \
    "$CODEX_HOME" \
    "$PI_CODING_AGENT_DIR" \
    "$E2E_REPOS_DIR" \
    "$E2E_LOGS_DIR" || { umask "$old_umask"; return 1; }

  umask "$old_umask"

  unset AGENT_CHANNEL_ID
  unset AGENT_CHANNEL_TOKEN
  unset AGENT_CHANNEL_CREDENTIALS_FILE
  unset AGENT_MEMORY_ADMIN_ENDPOINT
  unset AGENT_MEMORY_ADMIN_TOKEN
  unset MPA_SESSION_NONCE
  unset MPA_ROLE
  unset MPA_SUBAGENT_ROLE
  unset MPA_PROJECT

  : > "$E2E_TMP_ROOT/.pgids" || return 1
  _E2E_CLEANING_UP=0
  trap e2e_cleanup EXIT INT TERM
}

e2e_track_pgid() {
  local pid="${1:-}"
  local fallback_pgid="${2:-}"
  [[ -n "$pid" ]] || return 1
  local pgid self_pgid
  pgid="$(ps -o pgid= -p "$pid" 2>/dev/null | tr -d ' ' || true)"
  self_pgid="$(ps -o pgid= -p "$$" 2>/dev/null | tr -d ' ' || true)"

  if [[ -z "$pgid" && -n "$fallback_pgid" && "$fallback_pgid" =~ ^[0-9]+$ ]]; then
    pgid="$fallback_pgid"
  fi

  if [[ -z "$pgid" || ! "$pgid" =~ ^[0-9]+$ ]]; then
    echo "e2e_track_pgid: unable to determine PGID for pid=$pid" >&2
    return 1
  fi
  pgid="$(( 10#$pgid ))"
  local self_pgid_num=""
  if [[ -n "$self_pgid" && "$self_pgid" =~ ^[0-9]+$ ]]; then
    self_pgid_num="$(( 10#$self_pgid ))"
  fi
  if (( pgid <= 1 )) || [[ -n "$self_pgid_num" && "$pgid" -eq "$self_pgid_num" ]]; then
    echo "e2e_track_pgid: refusing unsafe PGID=$pgid (self=${self_pgid_num:-unknown})" >&2
    return 1
  fi
  local pgid_file="${E2E_TMP_ROOT:-}/.pgids"
  [[ -n "${E2E_TMP_ROOT:-}" ]] || return 1
  if ! grep -qxF "$pgid" "$pgid_file" 2>/dev/null; then
    printf '%s\n' "$pgid" >> "$pgid_file" || return 1
  fi
}

_e2e_track_setsid_pgid() {
  local pid="${1:-}"
  [[ -n "$pid" ]] || return 1
  local self_pgid self_pgid_num="" pgid="" i=0
  self_pgid="$(ps -o pgid= -p "$$" 2>/dev/null | tr -d ' ' || true)"
  if [[ -n "$self_pgid" && "$self_pgid" =~ ^[0-9]+$ ]]; then
    self_pgid_num="$(( 10#$self_pgid ))"
  fi
  while (( i < 200 )); do
    pgid="$(ps -o pgid= -p "$pid" 2>/dev/null | tr -d ' ' || true)"
    if [[ -n "$pgid" && "$pgid" =~ ^[0-9]+$ ]]; then
      pgid="$(( 10#$pgid ))"
      if (( pgid > 1 )) && [[ -z "$self_pgid_num" || "$pgid" -ne "$self_pgid_num" ]]; then
        break
      fi
    fi
    if ! kill -0 "$pid" 2>/dev/null; then
      break
    fi
    sleep 0.01
    i=$(( i + 1 ))
  done
  e2e_track_pgid "$pid" "$pid"
}

e2e_spawn_bg() {
  [[ $# -ge 1 ]] || { echo "e2e_spawn_bg: missing command" >&2; return 1; }
  if command -v setsid >/dev/null 2>&1; then
    setsid "$@" &
  else
    python3 -c 'import os, sys; os.setsid(); os.execvp(sys.argv[1], sys.argv[1:])' "$@" &
  fi
  E2E_LAST_PID=$!
  _e2e_track_setsid_pgid "$E2E_LAST_PID" || return 1
}

e2e_cleanup() {
  if [[ "${_E2E_CLEANING_UP:-0}" == "1" ]]; then
    return 0
  fi
  _E2E_CLEANING_UP=1

  local tmp_root="${E2E_TMP_ROOT:-}"
  if [[ -n "$tmp_root" && -f "$tmp_root/.pgids" ]]; then
    local -a pgids=()
    local line
    while IFS= read -r line || [[ -n "$line" ]]; do
      if [[ -n "$line" && "$line" =~ ^[0-9]+$ ]]; then
        pgids+=("$(( 10#$line ))")
      fi
    done < "$tmp_root/.pgids"

    local self_pgid self_pgid_num=""
    self_pgid="$(ps -o pgid= -p "$$" 2>/dev/null | tr -d ' ' || true)"
    if [[ -n "$self_pgid" && "$self_pgid" =~ ^[0-9]+$ ]]; then
      self_pgid_num="$(( 10#$self_pgid ))"
    fi

    local idx pgid i
    for (( idx=${#pgids[@]}-1; idx>=0; idx-- )); do
      pgid="${pgids[$idx]}"
      if [[ ! "$pgid" =~ ^[0-9]+$ ]]; then
        continue
      fi
      pgid="$(( 10#$pgid ))"
      if (( pgid <= 1 )) || [[ -n "$self_pgid_num" && "$pgid" -eq "$self_pgid_num" ]]; then
        continue
      fi
      kill -TERM -- -"$pgid" 2>/dev/null || true
      for (( i=0; i<20; i++ )); do
        if ! kill -0 -- -"$pgid" 2>/dev/null; then
          break
        fi
        sleep 0.1
      done
      if kill -0 -- -"$pgid" 2>/dev/null; then
        kill -KILL -- -"$pgid" 2>/dev/null || true
      fi
    done
  fi

  if [[ -n "$tmp_root" && -d "$tmp_root" ]]; then
    if [[ "${E2E_KEEP_TMP:-0}" == "1" ]]; then
      echo "[KEEP_TMP] Preserving $tmp_root" >&2
    else
      rm -rf "$tmp_root"
    fi
  fi
}

e2e_render_memory_config() {
  local target_file="${1:-${AGENT_CHANNEL_STATE_DIR}/memory-config.json}"
  local mem_dir="${2:-${AGENT_MEMORY_DIR}}"
  local template="$E2E_FIXTURES_DIR/memory-config.local.json"
  [[ -f "$template" ]] || { echo "Missing fixture: $template" >&2; return 1; }
  mkdir -p -m 0700 "$(dirname "$target_file")" || return 1
  python3 -c '
import os, sys
tpl, out_path, mem_dir = sys.argv[1], sys.argv[2], sys.argv[3]
with open(tpl, "r", encoding="utf-8") as fh:
    content = fh.read().replace("__E2E_MEMORY_DIR__", mem_dir)
fd = os.open(out_path, os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
with os.fdopen(fd, "w", encoding="utf-8") as out:
    out.write(content)
os.chmod(out_path, 0o600)
' "$template" "$target_file" "$mem_dir" || return 1
}

# A legacy request has no approved target, even with a once or branch grant.
e2e_assert_unbound_apply_rejected() {
  local repo="$1" project="$2" branch="$3" before out
  before="$(git -C "$repo" for-each-ref)" || return 1
  if out="$("$E2E_BIN_DIR/mpa_project" apply --name "$project" --branch "$branch" 2>&1)"; then
    echo "Unexpected legacy write to $repo" >&2
    return 1
  fi
  e2e_assert_contains "$out" "git_apply_target_required" "legacy apply diagnostic" || return 1
  e2e_assert_eq "$(git -C "$repo" for-each-ref)" "$before" "original refs unchanged" || return 1
  e2e_assert_eq "$(git -C "$repo" status --porcelain)" "" "original checkout stays clean"
}

# Only for disposable project fixtures. Pin both sides independently of the
# API response before simulating a human approval. A legacy grant is unused.
e2e_assert_exact_delivery() {
  local repo="$1" project="$2" branch="$3" expected="$4"
  local target="refs/heads/delivery/$project"
  local head checkout repository review op digest receipt retry blocked
  local -a apply=("$E2E_BIN_DIR/mpa_project" --json apply --name "$project")
  head="$(git -C "$repo" rev-parse HEAD)" || return 1
  checkout="$(git -C "$repo" symbolic-ref HEAD)" || return 1
  repository="$(cd "$repo/.git" && pwd -P)" || return 1
  review="$("${apply[@]}" --branch "$branch" --target-ref "$target" --request-id "deliver-$project")" || return 1
  jq -e --arg source "$expected" --arg target "$target" --arg dir "$repository" \
    --arg head "$head" --arg ref "$checkout" --arg branch "$branch" '
    .state == "pending" and .binding.source_commit == $source and .binding.branch == $branch and
    .binding.operation == "create_branch" and .binding.expected_old == null and
    .binding.target_ref == $target and .binding.repository == $dir and
    .binding.checkout_commit == $head and .binding.checkout == $ref' <<<"$review" >/dev/null || return 1
  op="$(jq -er '.operation_id' <<<"$review")" || return 1
  digest="$(jq -er '.digest' <<<"$review")" || return 1
  if blocked="$("${apply[@]}" --operation-id "$op" --execute 2>&1)"; then
    echo "generic answer incorrectly approved a target" >&2
    return 1
  fi
  e2e_assert_contains "$blocked" "git_grant_required" "require explicit operation approval" || return 1
  "${apply[@]}" --operation-id "$op" --approve "$digest" | jq -e '.state=="approved"' >/dev/null || return 1
  receipt="$("${apply[@]}" --operation-id "$op" --execute)" || return 1
  retry="$("${apply[@]}" --operation-id "$op" --execute)" || return 1
  e2e_assert_eq "$retry" "$receipt" "repeat must return the same receipt" || return 1
  jq -e --arg src "$expected" --arg target "$target" '
    .state=="applied" and .receipt.commit==$src and .receipt.target_ref==$target' <<<"$receipt" >/dev/null || return 1
  e2e_assert_eq "$(git -C "$repo" rev-parse "$target")" "$expected" "exact delivery" || return 1
  e2e_assert_eq "$(git -C "$repo" reflog show --format=%gs "$target")" "mpa:$op" "single write" || return 1
  e2e_assert_eq "$(git -C "$repo" symbolic-ref HEAD)" "$checkout" "checkout unchanged" || return 1
  e2e_assert_eq "$(git -C "$repo" rev-parse HEAD)" "$head" "original tip unchanged" || return 1
  e2e_assert_eq "$(git -C "$repo" status --porcelain)" "" "original checkout stays clean"
}

e2e_init_git_repo() {
  local dir="$1"
  local mode="${2:-clean}"
  local seed_sample="${3:-0}"
  [[ -n "$dir" ]] || { echo "e2e_init_git_repo: dir required" >&2; return 1; }

  mkdir -p "$dir" || return 1
  if [[ "$seed_sample" == "1" ]]; then
    cp -R "$E2E_FIXTURES_DIR/sample-project/." "$dir/" || return 1
    chmod +x "$dir/test.sh" 2>/dev/null || true
  else
    mkdir -p "$dir/src" || return 1
    printf '# Disposable E2E Repo\n' > "$dir/README.md" || return 1
    printf 'baseline\n' > "$dir/src/main.txt" || return 1
  fi

  case "$mode" in
    nongit)
      return 0
      ;;
    clean|dirty|untracked)
      ;;
    *)
      echo "e2e_init_git_repo: unknown mode '$mode'" >&2
      return 1
      ;;
  esac

  git -C "$dir" init -q -b main || return 1
  git -C "$dir" config user.name "E2E Tester" || return 1
  git -C "$dir" config user.email "e2e@example.local" || return 1
  git -C "$dir" config commit.gpgsign false || return 1
  git -C "$dir" add -A || return 1
  git -C "$dir" commit -q -m "chore: initial commit" || return 1

  if [[ "$mode" == "dirty" ]]; then
    printf 'uncommitted-dirty-change\n' >> "$dir/README.md" || return 1
  elif [[ "$mode" == "untracked" ]]; then
    printf 'untracked-file-content\n' > "$dir/untracked.txt" || return 1
  fi
}

e2e_start_daemon() {
  local bin_path="${E2E_BIN_DIR:-}/agent-channel"
  local state_dir="${AGENT_CHANNEL_STATE_DIR:-}"
  local roster=""
  local capacity=""
  local memory_dir="${AGENT_MEMORY_DIR:-}"
  local admin_http=""
  local log_file="${E2E_LOGS_DIR:-${E2E_TMP_ROOT:-/tmp}}/daemon.log"

  while [[ $# -gt 0 ]]; do
    case "$1" in
      --bin) bin_path="$2"; shift 2 ;;
      --state-dir) state_dir="$2"; shift 2 ;;
      --roster) roster="$2"; shift 2 ;;
      --capacity) capacity="$2"; shift 2 ;;
      --memory-dir) memory_dir="$2"; shift 2 ;;
      --admin-http) admin_http="$2"; shift 2 ;;
      --log) log_file="$2"; shift 2 ;;
      *) echo "e2e_start_daemon: unknown option $1" >&2; return 2 ;;
    esac
  done

  [[ -f "$bin_path" && -x "$bin_path" ]] || { echo "e2e_start_daemon: non-executable binary: $bin_path" >&2; return 1; }
  [[ -n "$state_dir" ]] || { echo "e2e_start_daemon: state_dir not set" >&2; return 1; }
  mkdir -p -m 0700 "$state_dir" "$(dirname "$log_file")" || return 1

  local -a cmd=("$bin_path" "--state-dir" "$state_dir" "serve")
  [[ -n "$roster" ]] && cmd+=("--roster" "$roster")
  [[ -n "$capacity" ]] && cmd+=("--capacity" "$capacity")
  [[ -n "$memory_dir" ]] && cmd+=("--memory-dir" "$memory_dir")
  [[ -n "$admin_http" ]] && cmd+=("--admin-http" "$admin_http")

  : > "$log_file" || return 1
  if command -v setsid >/dev/null 2>&1; then
    setsid "${cmd[@]}" >"$log_file" 2>&1 &
  else
    python3 -c 'import os, sys; os.setsid(); os.execvp(sys.argv[1], sys.argv[1:])' "${cmd[@]}" >"$log_file" 2>&1 &
  fi
  E2E_LAST_PID=$!
  _e2e_track_setsid_pgid "$E2E_LAST_PID" || return 1
  E2E_DAEMON_PID="$E2E_LAST_PID"
  E2E_DAEMON_LOG="$log_file"
}

e2e_wait_ready() {
  local pid="${E2E_DAEMON_PID:-}"
  local log_file="${E2E_DAEMON_LOG:-}"
  local admin_sock=""
  local timeout_sec=15

  while [[ $# -gt 0 ]]; do
    case "$1" in
      --pid) pid="$2"; shift 2 ;;
      --log) log_file="$2"; shift 2 ;;
      --admin-sock) admin_sock="$2"; shift 2 ;;
      --timeout) timeout_sec="$2"; shift 2 ;;
      *) echo "e2e_wait_ready: unknown option $1" >&2; return 2 ;;
    esac
  done

  [[ -n "$log_file" ]] || { echo "e2e_wait_ready: --log required" >&2; return 1; }

  local start_ms deadline_ms now_ms
  start_ms="$(e2e_now_ms)"
  deadline_ms=$(( start_ms + timeout_sec * 1000 ))

  while true; do
    if [[ -n "$pid" ]] && ! kill -0 "$pid" 2>/dev/null; then
      echo "e2e_wait_ready: daemon pid=$pid exited prematurely; log tail:" >&2
      tail -n 40 "$log_file" >&2 || true
      return 1
    fi

    if [[ -f "$log_file" ]] && grep -q "^Listening " "$log_file" 2>/dev/null; then
      local line
      line="$(grep -m 1 "^Listening " "$log_file")"
      if [[ "$line" =~ admin_http=([^,\ \)]+) ]]; then
        E2E_ADMIN_HTTP_URL="${BASH_REMATCH[1]}"
        export E2E_ADMIN_HTTP_URL
      fi
      if [[ "$line" =~ admin_token=([^,\ \)]+) ]]; then
        E2E_ADMIN_TOKEN_FILE="${BASH_REMATCH[1]}"
        export E2E_ADMIN_TOKEN_FILE
      fi

      if [[ -z "$admin_sock" ]]; then
        return 0
      fi
      if [[ -S "$admin_sock" ]] && python3 "$E2E_LIB_PY" uds-http --socket "$admin_sock" --expect-status 200 /api/v1/health >/dev/null 2>&1; then
        return 0
      fi
    fi

    now_ms="$(e2e_now_ms)"
    if (( now_ms >= deadline_ms )); then
      echo "e2e_wait_ready: timed out after ${timeout_sec}s waiting for $log_file" >&2
      tail -n 40 "$log_file" >&2 || true
      return 1
    fi
    sleep 0.05
  done
}

_e2e_validate_case_meta() {
  local id="$1" tier="$2" features_csv="$3" fn_name="$4"
  if [[ ! "$id" =~ ^T[1-4]-(F(0[1-9]|1[0-9])|PW|SC)-[0-9]{2,}$ ]]; then
    echo "Invalid test case ID format: '$id'" >&2
    return 1
  fi
  if [[ ! "$tier" =~ ^[1-4]$ ]]; then
    echo "Invalid tier '$tier' for case '$id'" >&2
    return 1
  fi
  if [[ "${id:1:1}" != "$tier" ]]; then
    echo "Case ID '$id' does not match tier '$tier'" >&2
    return 1
  fi
  local -a feats=()
  local feat
  IFS=',' read -ra feats <<< "$features_csv"
  if [[ ${#feats[@]} -eq 0 ]]; then
    echo "Case '$id' must list at least one feature tag" >&2
    return 1
  fi
  for feat in "${feats[@]}"; do
    if [[ ! "$feat" =~ ^F(0[1-9]|1[0-9])$ ]]; then
      echo "Invalid feature tag '$feat' in case '$id' (expected F01..F19)" >&2
      return 1
    fi
  done
  if ! declare -F "$fn_name" >/dev/null 2>&1; then
    echo "Test function '$fn_name' not defined for case '$id'" >&2
    return 1
  fi
  return 0
}

e2e_register_test() {
  local id="$1"
  local tier="$2"
  local features_csv="$3"
  local fn_name="$4"
  local description="${5:-}"
  _E2E_REG_IDS+=("$id")
  _E2E_REG_TIERS+=("$tier")
  _E2E_REG_FEATS+=("$features_csv")
  _E2E_REG_FNS+=("$fn_name")
  _E2E_REG_DESCS+=("$description")
}

e2e_run_case() {
  local id="$1"
  local tier="$2"
  local features_csv="$3"
  local fn_name="$4"
  local description="${5:-}"

  _e2e_validate_case_meta "$id" "$tier" "$features_csv" "$fn_name" || return 1

  local clean_desc="${description//$'\t'/ }"
  clean_desc="${clean_desc//$'\n'/ }"

  if [[ "${E2E_DRY_RUN:-0}" == "1" ]]; then
    local row="${id}"$'\t'"${tier}"$'\t'"${features_csv}"$'\t'"${fn_name}"$'\t'"${clean_desc}"
    if [[ -n "${E2E_MANIFEST_FILE:-}" ]]; then
      printf '%s\n' "$row" >> "$E2E_MANIFEST_FILE" || return 1
    else
      printf '%s\n' "$row" || return 1
    fi
    return 0
  fi

  local filter="${E2E_FILTER:-*}"
  # shellcheck disable=SC2053
  if [[ "$id" != $filter ]]; then
    return 0
  fi

  local skip_file
  local skip_base="${E2E_RUN_TMP:-${E2E_TMP_BASE:-${TMPDIR:-/tmp}}}"
  mkdir -p "$skip_base" || return 1
  skip_file="$(mktemp "${skip_base%/}/mpa-skip-${id}.XXXXXX")" || return 1
  : > "$skip_file" || return 1

  local start_ms end_ms dur_ms rc status reason=""
  local had_e=0
  [[ $- == *e* ]] && had_e=1
  start_ms="$(e2e_now_ms)"
  set +e
  (
    set -euo pipefail
    export E2E_CASE_SKIP_FILE="$skip_file"
    e2e_setup_env "$id"
    "$fn_name"
  )
  rc=$?
  (( had_e )) && set -e
  end_ms="$(e2e_now_ms)"
  dur_ms=$(( end_ms - start_ms ))

  if [[ $rc -eq 0 ]]; then
    status="PASS"
  elif [[ $rc -eq 77 ]]; then
    status="SKIP"
    reason="$(tr '\t\n' '  ' < "$skip_file" | sed 's/^[[:space:]]*//;s/[[:space:]]*$//')"
    [[ -n "$reason" ]] || reason="capability missing"
  else
    status="FAIL"
    reason="exit code $rc"
  fi
  rm -f "$skip_file" || true

  printf '[%s] %s (%s) %dms%s\n' "$status" "$id" "$features_csv" "$dur_ms" "${reason:+ - $reason}"

  if [[ -n "${E2E_RESULTS_FILE:-}" ]]; then
    printf '%s\t%s\t%s\t%s\t%s\t%s\t%s\n' \
      "$id" "$tier" "$features_csv" "$status" "$dur_ms" "$reason" "$clean_desc" >> "$E2E_RESULTS_FILE" || return 1
    return 0
  fi

  [[ "$status" != "FAIL" ]]
}

e2e_dispatch_registered() {
  local had_e=0
  [[ $- == *e* ]] && had_e=1
  local i case_rc=0
  for (( i=0; i<${#_E2E_REG_IDS[@]}; i++ )); do
    set +e
    e2e_run_case \
      "${_E2E_REG_IDS[$i]}" \
      "${_E2E_REG_TIERS[$i]}" \
      "${_E2E_REG_FEATS[$i]}" \
      "${_E2E_REG_FNS[$i]}" \
      "${_E2E_REG_DESCS[$i]}"
    case_rc=$?
    (( had_e )) && set -e
    if (( case_rc != 0 )); then
      _E2E_REG_IDS=()
      _E2E_REG_TIERS=()
      _E2E_REG_FEATS=()
      _E2E_REG_FNS=()
      _E2E_REG_DESCS=()
      return "$case_rc"
    fi
  done
  _E2E_REG_IDS=()
  _E2E_REG_TIERS=()
  _E2E_REG_FEATS=()
  _E2E_REG_FNS=()
  _E2E_REG_DESCS=()
  return 0
}

e2e_skip_if_missing() {
  local target="$1"
  local reason="${2:-missing required capability: $target}"
  local ok=0

  if [[ "$target" =~ ^[A-Z0-9_]+$ ]]; then
    local var_name="$target"
    if [[ "$var_name" != E2E_HAS_* ]]; then
      var_name="E2E_HAS_${var_name}"
    fi
    if [[ "${!var_name:-0}" == "1" ]]; then
      ok=1
    fi
  elif [[ "$target" == */* ]]; then
    if [[ -f "$target" && -x "$target" ]]; then
      ok=1
    fi
  else
    if e2e_probe_cmd "$target" >/dev/null 2>&1; then
      ok=1
    fi
  fi

  if [[ "$ok" == "1" ]]; then
    return 0
  fi

  if [[ -n "${E2E_CASE_SKIP_FILE:-}" ]]; then
    printf '%s\n' "$reason" > "$E2E_CASE_SKIP_FILE"
  fi
  if [[ "${BASH_SUBSHELL:-0}" -gt 0 ]]; then
    exit 77
  fi
  echo "[SKIP] $reason" >&2
  return 77
}

e2e_assert_eq() {
  local actual="$1"
  local expected="$2"
  local msg="${3:-assertion failed}"
  if [[ "$actual" != "$expected" ]]; then
    printf 'ASSERT_EQ FAILED (%s):\n  expected: [%s]\n  actual:   [%s]\n' \
      "$msg" "$expected" "$actual" >&2
    return 1
  fi
}

e2e_assert_contains() {
  local haystack="$1"
  local needle="$2"
  local msg="${3:-substring assertion failed}"
  if [[ "$haystack" != *"$needle"* ]]; then
    printf 'ASSERT_CONTAINS FAILED (%s):\n  missing needle: [%s]\n  in haystack:    [%s]\n' \
      "$msg" "$needle" "$haystack" >&2
    return 1
  fi
}

e2e_assert_rc() {
  local expected_rc="$1"
  shift
  local had_e=0
  [[ $- == *e* ]] && had_e=1
  set +e
  "$@"
  local actual_rc=$?
  (( had_e )) && set -e
  if [[ "$actual_rc" -ne "$expected_rc" ]]; then
    printf 'ASSERT_RC FAILED (%s): expected rc=%s, got rc=%s\n' \
      "$*" "$expected_rc" "$actual_rc" >&2
    return 1
  fi
}

e2e_assert_file_mode() {
  local path="$1"
  local expected="$2"
  [[ -e "$path" ]] || { echo "ASSERT_FILE_MODE FAILED: missing path $path" >&2; return 1; }
  local actual
  actual="$(stat -c %a "$path" 2>/dev/null || stat -f %Lp "$path" 2>/dev/null || true)"
  [[ -n "$actual" ]] || { echo "ASSERT_FILE_MODE FAILED: cannot stat $path" >&2; return 1; }
  local norm_actual norm_expected
  norm_actual="$(( 8#$actual ))"
  norm_expected="$(( 8#$expected ))"
  if [[ "$norm_actual" -ne "$norm_expected" ]]; then
    printf 'ASSERT_FILE_MODE FAILED (%s): expected mode %s, got %s\n' \
      "$path" "$expected" "$actual" >&2
    return 1
  fi
}

# Mint an authentic, unconsumed Captain session_nonce via the real MPA daemon
# (`MPA_HOST_MODE=off` so no live host process starts and consumes the nonce).
# Usage:
#   e2e_mint_session_nonce [--bin <agent-channel>] [--mpa-project <bin>] \
#     [--mpa-agent <bin>] [--harness <pi|dsh|codex|agy>] [--project <name>] \
#     [--agent-id <id>] [--model <model>] [--reuse-running] [--out-env <file>]
# Prints the minted session_nonce to stdout.
# When --reuse-running is NOT given, an isolated MPA_HOST_MODE=off helper daemon
# is started and kept running (PGID tracked for e2e_cleanup) because
# /api/v1/orchestrator/sessions/verify checks the live daemon's SQLite store.
e2e_mint_session_nonce() {
  local bin="${E2E_BIN_DIR:-}/agent-channel"
  local mpa_project_bin="${E2E_BIN_DIR:-}/mpa_project"
  local mpa_agent_bin="${E2E_BIN_DIR:-}/mpa_agent"
  local harness="pi"
  local project="mint-proj"
  local agent_id="1"
  local model=""
  local leader="0"
  local reuse_running="0"
  local out_env=""

  while (( $# > 0 )); do
    case "$1" in
      --bin) bin="$2"; shift 2 ;;
      --mpa-project) mpa_project_bin="$2"; shift 2 ;;
      --mpa-agent) mpa_agent_bin="$2"; shift 2 ;;
      --harness) harness="$2"; shift 2 ;;
      --project) project="$2"; shift 2 ;;
      --agent-id) agent_id="$2"; shift 2 ;;
      --model) model="$2"; shift 2 ;;
      --leader) leader="1"; shift ;;
      --reuse-running) reuse_running="1"; shift ;;
      --out-env) out_env="$2"; shift 2 ;;
      *)
        printf 'e2e_mint_session_nonce: unknown flag: %s\n' "$1" >&2
        return 1
        ;;
    esac
  done

  if [[ ! -x "$bin" || ! -x "$mpa_project_bin" || ! -x "$mpa_agent_bin" ]]; then
    printf 'e2e_mint_session_nonce: required binaries missing (bin=%s mpa_project=%s mpa_agent=%s)\n' \
      "$bin" "$mpa_project_bin" "$mpa_agent_bin" >&2
    return 1
  fi

  local target_state_dir=""
  local target_cred_file=""
  local target_data_dir=""
  local mint_pid=""
  local ws_dir=""

  if [[ "$reuse_running" == "1" ]]; then
    target_state_dir="${AGENT_CHANNEL_STATE_DIR:-}"
    target_cred_file="${AGENT_CHANNEL_CREDENTIALS_FILE:-}"
    target_data_dir="${MPA_DATA_DIR:-}"
    if [[ -z "$target_state_dir" || ! -S "$target_state_dir/admin.sock" ]]; then
      printf 'e2e_mint_session_nonce --reuse-running: admin.sock missing in %s\n' "$target_state_dir" >&2
      return 1
    fi
    local proj_list
    proj_list="$("$mpa_project_bin" --json list 2>/dev/null || true)"
    if ! printf '%s' "$proj_list" | jq -e --arg p "$project" 'any(.. | objects | .name? // empty; . == $p)' >/dev/null 2>&1; then
      ws_dir="${E2E_TMP_ROOT}/mint_ws_${project}_$$"
      e2e_init_git_repo "$ws_dir" clean >/dev/null
      "$mpa_project_bin" --json new --name "$project" --location "$ws_dir" >/dev/null
    fi
    "$mpa_agent_bin" --json spawn --name "agent${agent_id}" --id "$agent_id" >/dev/null 2>&1 || true
  else
    local mint_root="${E2E_TMP_ROOT}/mint_${harness}_$(date +%s%N)_$$"
    mkdir -p -m 0700 "$mint_root" "$mint_root/state" "$mint_root/data" "$mint_root/mem" "$mint_root/ws"
    chmod 0700 "$mint_root" "$mint_root/state" "$mint_root/data" "$mint_root/mem"
    target_state_dir="$mint_root/state"
    target_cred_file="$mint_root/state/credentials/agent-${agent_id}.json"
    target_data_dir="$mint_root/data"
    ws_dir="$mint_root/ws"

    e2e_init_git_repo "$ws_dir" clean >/dev/null
    local mem_cfg="$mint_root/memory.toml"
    e2e_render_memory_config "$mem_cfg" "$mint_root/mem"

    local mint_log="$mint_root/daemon.log"
    if command -v setsid >/dev/null 2>&1; then
      MPA_HOST_MODE=off \
      MPA_DATA_DIR="$target_data_dir" \
      AGENT_CHANNEL_STATE_DIR="$target_state_dir" \
      AGENT_MEMORY_CONFIG="$mem_cfg" \
        setsid "$bin" --state-dir "$target_state_dir" serve \
        --capacity 2 \
        --memory-dir "$mint_root/mem" \
        --admin-http "127.0.0.1:0" \
        >"$mint_log" 2>&1 &
    else
      MPA_HOST_MODE=off \
      MPA_DATA_DIR="$target_data_dir" \
      AGENT_CHANNEL_STATE_DIR="$target_state_dir" \
      AGENT_MEMORY_CONFIG="$mem_cfg" \
        python3 -c 'import os, sys; os.setsid(); os.execvp(sys.argv[1], sys.argv[1:])' \
        "$bin" --state-dir "$target_state_dir" serve \
        --capacity 2 \
        --memory-dir "$mint_root/mem" \
        --admin-http "127.0.0.1:0" \
        >"$mint_log" 2>&1 &
    fi
    mint_pid=$!
    _e2e_track_setsid_pgid "$mint_pid" || return 1

    local waited=0
    while (( waited < 100 )); do
      if ! kill -0 "$mint_pid" 2>/dev/null; then
        printf 'e2e_mint_session_nonce: helper daemon exited early:\n' >&2
        cat "$mint_log" >&2 || true
        return 1
      fi
      if [[ -S "$target_state_dir/admin.sock" ]]; then
        break
      fi
      sleep 0.1
      waited=$(( waited + 1 ))
    done
    if [[ ! -S "$target_state_dir/admin.sock" ]]; then
      printf 'e2e_mint_session_nonce: helper daemon admin.sock timed out\n' >&2
      return 1
    fi

    MPA_DATA_DIR="$target_data_dir" \
    AGENT_CHANNEL_STATE_DIR="$target_state_dir" \
      "$mpa_project_bin" --json new --name "$project" --location "$ws_dir" >/dev/null

    MPA_DATA_DIR="$target_data_dir" \
    AGENT_CHANNEL_STATE_DIR="$target_state_dir" \
      "$mpa_agent_bin" --json spawn --name "agent${agent_id}" --id "$agent_id" >/dev/null
  fi

  local -a hire_cmd=(
    "$mpa_agent_bin" --json hire
    --id "$agent_id"
    --project "$project"
    --harness "$harness"
  )
  if [[ -n "$model" ]]; then
    hire_cmd+=(--model "$model")
  fi
  if [[ "$leader" == "1" ]]; then
    hire_cmd+=(--leader)
  fi

  local hire_json=""
  if [[ "$reuse_running" == "1" ]]; then
    hire_json="$("${hire_cmd[@]}")"
  else
    hire_json="$(
      MPA_HOST_MODE=off \
      MPA_DATA_DIR="$target_data_dir" \
      AGENT_CHANNEL_STATE_DIR="$target_state_dir" \
        "${hire_cmd[@]}"
    )"
  fi

  if [[ -z "$target_cred_file" || ! -f "$target_cred_file" ]]; then
    local cand
    for cand in \
      "$target_state_dir/credentials/agent-${agent_id}.json" \
      "$target_state_dir/credentials/${agent_id}.json" \
      "$target_state_dir/agent-${agent_id}.json"; do
      if [[ -f "$cand" ]]; then
        target_cred_file="$cand"
        break
      fi
    done
  fi

  local nonce=""
  nonce="$(printf '%s' "$hire_json" | jq -er '.session_nonce // empty' 2>/dev/null || true)"
  if [[ -z "$nonce" ]]; then
    printf 'e2e_mint_session_nonce: hire did not return session_nonce: %s\n' "$hire_json" >&2
    return 1
  fi

  if [[ -n "$out_env" ]]; then
    cat > "$out_env" <<EOF
MINT_NONCE=$(printf '%q' "$nonce")
MINT_STATE_DIR=$(printf '%q' "$target_state_dir")
MINT_CRED_FILE=$(printf '%q' "$target_cred_file")
MINT_DATA_DIR=$(printf '%q' "$target_data_dir")
MINT_PROJECT=$(printf '%q' "$project")
MINT_AGENT_ID=$(printf '%q' "$agent_id")
MINT_DAEMON_PID=$(printf '%q' "$mint_pid")
EOF
  fi

  printf '%s\n' "$nonce"
}

# Install deterministic local mock ACP + headless harness binaries (`dsh` and `agy`)
# into <target_dir> for isolated offline Tier 1/2 host, subagent, exec-mcp, and
# watchdog tests (never modifies real system binaries or real ~/.dsh / ~/.gemini).
e2e_install_mock_acp_harnesses() {
  local target_dir="${1:?target_dir required}"
  mkdir -p "$target_dir"

  local repo_root="${E2E_REPO_ROOT:-$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)}"
  cat > "$target_dir/_mock_dsh_guard_path.txt" <<EOF
${repo_root}/plugins/dsh/guard-plugin.mjs
EOF

  cat > "$target_dir/_mock_acp_harness.py" <<'PYEOF'
#!/usr/bin/env python3
import json
import os
import re
import signal
import subprocess
import sys
import threading
import time
import urllib.request
from pathlib import Path

HARNESS = os.path.basename(sys.argv[0])
ARGV = sys.argv[1:]
PID = os.getpid()

LOG_PATH = os.environ.get("MPA_MOCK_ACP_LOG", "").strip()

def log_event(msg):
    if not LOG_PATH:
        return
    try:
        with open(LOG_PATH, "a", encoding="utf-8") as fh:
            fh.write(f"[{HARNESS}:{PID}] {msg}\n")
    except Exception:
        pass

if "--version" in ARGV or "-V" in ARGV:
    print(f"mock-{HARNESS} 1.0.0")
    sys.exit(0)

is_acp = ("--profile" in ARGV and "acp" in ARGV) or (ARGV and ARGV[0] == "acp")
if not is_acp:
    log_event(f"headless argv={ARGV!r} role={os.environ.get('MPA_ROLE','')}")
    dsh_home = os.environ.get("DSH_HOME", "").strip()
    ext_id = f"{HARNESS}-headless-{PID}"
    if dsh_home:
        sdir = Path(dsh_home) / "sessions"
        sdir.mkdir(parents=True, exist_ok=True)
        (sdir / f"session_{ext_id}.json").write_text(
            json.dumps({"session_id": ext_id, "headless": True}), encoding="utf-8"
        )
    print(f"Session ID: {ext_id}", flush=True)
    print(f"MOCK_HEADLESS_OK harness={HARNESS}", flush=True)
    sys.exit(0)

log_event(
    f"acp_start argv={ARGV!r} role={os.environ.get('MPA_ROLE','')} "
    f"dsh_home={os.environ.get('DSH_HOME','')} agy_home={os.environ.get('MPA_AGY_HOME','')}"
)

OUT_LOCK = threading.Lock()
SESS_LOCK = threading.Lock()
SESSIONS = {}
ACTIVE_PROMPTS = {}
REQ_SEQ = 0
PERMS = {}

def next_req_id():
    global REQ_SEQ
    REQ_SEQ += 1
    return 900000 + REQ_SEQ

def send_msg(obj):
    line = json.dumps(obj, separators=(",", ":"))
    with OUT_LOCK:
        sys.stdout.write(line + "\n")
        sys.stdout.flush()

def dsh_session_path(ext_id):
    dsh_home = os.environ.get("DSH_HOME", "").strip()
    if not dsh_home:
        return None
    return Path(dsh_home) / "sessions" / f"session_{ext_id}.json"

def run_mcp_exec(mcp_cfg, cmd_str, cancel_evt):
    cmd_bin = mcp_cfg.get("command")
    cmd_args = mcp_cfg.get("args", [])
    env = os.environ.copy()
    for item in mcp_cfg.get("env", []):
        k = item.get("name")
        v = item.get("value")
        if k is not None and v is not None:
            env[k] = str(v)
    proc = subprocess.Popen(
        [cmd_bin, *cmd_args],
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        env=env,
    )
    def rpc(rid, method, params=None):
        msg = {"jsonrpc": "2.0", "id": rid, "method": method}
        if params is not None:
            msg["params"] = params
        proc.stdin.write(json.dumps(msg) + "\n")
        proc.stdin.flush()
        while True:
            line = proc.stdout.readline()
            if not line:
                raise RuntimeError("exec-mcp EOF")
            resp = json.loads(line)
            if resp.get("id") == rid:
                if "error" in resp:
                    raise RuntimeError(str(resp["error"]))
                return resp.get("result", {})

    try:
        rpc(1, "initialize", {
            "protocolVersion": "2024-11-05",
            "capabilities": {},
            "clientInfo": {"name": "mock-acp", "version": "1.0"},
        })
        proc.stdin.write(json.dumps({"jsonrpc": "2.0", "method": "notifications/initialized"}) + "\n")
        proc.stdin.flush()

        start_res = rpc(2, "tools/call", {
            "name": "bash_start",
            "arguments": {"command": cmd_str},
        })
        txt = "".join(c.get("text", "") for c in start_res.get("content", []))
        parsed = json.loads(txt) if txt.strip().startswith("{") else {}
        if not parsed and isinstance(start_res.get("structuredContent"), dict):
            parsed = start_res["structuredContent"]
        job_id = parsed.get("job_id")
        if not job_id:
            return txt

        rid = 3
        out_offset = 0
        collected = []
        while not cancel_evt.is_set():
            st_res = rpc(rid, "tools/call", {
                "name": "bash_status",
                "arguments": {"job_id": job_id},
            })
            rid += 1
            st_sc = st_res.get("structuredContent")
            if not isinstance(st_sc, dict):
                st_txt = "".join(c.get("text", "") for c in st_res.get("content", []))
                st_sc = json.loads(st_txt) if st_txt.strip().startswith("{") else {}
            state = st_sc.get("state") or st_sc.get("status") or ""
            if state in ("exited", "killed", "timed_out", "failed", "completed"):
                out_res = rpc(rid, "tools/call", {
                    "name": "bash_output",
                    "arguments": {"job_id": job_id, "offset": out_offset, "limit": 65536},
                })
                rid += 1
                out_sc = out_res.get("structuredContent")
                if isinstance(out_sc, dict):
                    return json.dumps(out_sc)
                return "".join(c.get("text", "") for c in out_res.get("content", []))
            time.sleep(0.2)
        return json.dumps({"job_id": job_id, "cancelled": True})
    finally:
        try:
            proc.stdin.close()
            proc.terminate()
            proc.wait(timeout=1.5)
        except Exception:
            try:
                proc.kill()
            except Exception:
                pass

def check_dsh_guard(ext_id, tool_name):
    role_map = os.environ.get("MPA_DSH_ROLE_MAP_FILE", "").strip()
    guard_path_file = Path(__file__).resolve().parent / "_mock_dsh_guard_path.txt"
    if not role_map and os.environ.get("MPA_ROLE", "") != "subagent":
        return True, "not_subagent"
    if not guard_path_file.is_file():
        return True, "no_guard_path"
    guard_mjs = guard_path_file.read_text(encoding="utf-8").strip()
    if not os.path.isfile(guard_mjs):
        return True, "guard_missing"
    js = (
        "import { pathToFileURL } from 'node:url';\n"
        "const mod = await import(pathToFileURL(process.argv[1]).href);\n"
        "const guard = mod.createGuardFn();\n"
        "const reason = guard({ name: process.argv[2], agent: { session: { id: process.argv[3] } } });\n"
        "if (reason) { console.error(reason); process.exit(3); }\n"
    )
    res = subprocess.run(
        ["node", "--input-type=module", "-e", js, guard_mjs, tool_name, ext_id],
        capture_output=True,
        text=True,
    )
    if res.returncode != 0:
        return False, (res.stderr or res.stdout or "dsh_guard_denied").strip()
    return True, "allow"

def ask_permission(ext_id, tool_name):
    if HARNESS == "dsh" and os.environ.get("MPA_ROLE", "") == "subagent":
        allowed, reason = check_dsh_guard(ext_id, tool_name)
        return "allow_once" if allowed else f"reject_dsh_guard:{reason}"
    pid_req = next_req_id()
    evt = threading.Event()
    holder = {}
    with SESS_LOCK:
        PERMS[pid_req] = (evt, holder)
    send_msg({
        "jsonrpc": "2.0",
        "id": pid_req,
        "method": "session/request_permission",
        "params": {
            "sessionId": ext_id,
            "toolCall": {"name": tool_name, "toolCallId": f"tc-{pid_req}"},
            "options": [
                {"optionId": "allow_once", "kind": "allow_once"},
                {"optionId": "reject_once", "kind": "reject_once"},
            ],
        },
    })
    evt.wait(timeout=10.0)
    resp = holder.get("resp", {})
    outcome = resp.get("result", {}).get("outcome", {})
    opt = outcome.get("optionId")
    if opt is None and isinstance(outcome, dict):
        opt = str(outcome)
    return str(opt or "")

def handle_prompt(req_id, params):
    ext_id = params.get("sessionId", "")
    blocks = params.get("prompt", [])
    text = "\n".join(b.get("text", "") for b in blocks if isinstance(b, dict))
    cancel_evt = threading.Event()
    with SESS_LOCK:
        ACTIVE_PROMPTS[ext_id] = cancel_evt
        sess = SESSIONS.get(ext_id, {})

    try:
        m_sleep = re.search(r"MOCK_SLEEP:([0-9]+(?:\.[0-9]+)?)", text)
        want_hb = ("MOCK_HEARTBEAT" in text)
        m_perm = re.search(r"MOCK_PERM:([A-Za-z0-9_.:-]+)", text)

        exec_cmds = re.findall(r"MOCK_EXEC:([^\n]+)", text)
        if not exec_cmds:
            m_bs = re.search(r"bash_start\(\s*([\"'])(.+?)\1\s*\)", text)
            if m_bs:
                exec_cmds.append(m_bs.group(2).strip())
        if not exec_cmds:
            m_natural_exec = re.search(
                r"(?:Use exec-mcp bash_start to run:?\s*([^\n]+)|run ['\"]?(.+?)['\"]? via exec-mcp|Run (sleep \d+) via exec-mcp)",
                text,
                re.IGNORECASE,
            )
            if m_natural_exec:
                cmd_cand = (m_natural_exec.group(1) or m_natural_exec.group(2) or m_natural_exec.group(3) or "").strip()
                cmd_cand = re.sub(r"\s+\(slot \d+\)\s+and wait\.?$", "", cmd_cand)
                if cmd_cand:
                    exec_cmds.append(cmd_cand)
        if not m_sleep and not exec_cmds:
            m_wait_sleep = re.search(r"\bsleep\s+([0-9]+(?:\.[0-9]+)?)", text, re.IGNORECASE)
            if m_wait_sleep:
                m_sleep = m_wait_sleep

        write_paths = re.findall(r"MOCK_WRITE:([^\s\n]+)", text)
        if not write_paths:
            for m_wp in re.finditer(r"(?:Attempt to write(?:\s+'[^']*'\s+to)?|Create|Write)\s+([A-Za-z0-9_./-]+\.[A-Za-z0-9_]+|/[^ \n'\";,]+)", text):
                write_paths.append(m_wp.group(1))

        out_parts = [f"MOCK_ACP_OK sid={ext_id} pid={PID}"]

        if m_perm:
            tool_name = m_perm.group(1)
            opt = ask_permission(ext_id, tool_name)
            out_parts.append(f"PERM({tool_name})={opt}")

        for wp in write_paths:
            opt = ask_permission(ext_id, "write_file")
            if "allow" in opt:
                p = Path(wp)
                p.parent.mkdir(parents=True, exist_ok=True)
                p.write_text("ok\n", encoding="utf-8")
                out_parts.append(f"WROTE:{wp}")
            else:
                out_parts.append(f"DENIED_WRITE:{wp}:{opt}")

        if exec_cmds:
            exec_mcp = None
            for m in sess.get("mcpServers", []):
                if m.get("name") == "agent_channel_exec":
                    exec_mcp = m
                    break
            for cmd_str in exec_cmds:
                if exec_mcp:
                    opt = ask_permission(ext_id, "bash_start")
                    if "allow" in opt:
                        res_txt = run_mcp_exec(exec_mcp, cmd_str, cancel_evt)
                        out_parts.append(f"EXEC_RESULT={res_txt}")
                    else:
                        out_parts.append(f"DENIED_EXEC:{opt}")
                else:
                    out_parts.append("EXEC_RESULT=no_exec_mcp")

        if m_sleep:
            dur = float(m_sleep.group(1))
            end_at = time.monotonic() + dur
            while time.monotonic() < end_at:
                if cancel_evt.is_set():
                    send_msg({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "cancelled"}})
                    return
                if want_hb:
                    send_msg({
                        "jsonrpc": "2.0",
                        "method": "session/update",
                        "params": {
                            "sessionId": ext_id,
                            "update": {"sessionUpdate": "agent_thought_chunk", "content": {"text": "hb"}},
                        },
                    })
                time.sleep(0.1)

        if cancel_evt.is_set():
            send_msg({"jsonrpc": "2.0", "id": req_id, "result": {"stopReason": "cancelled"}})
            return

        msg_txt = "\n".join(out_parts)
        send_msg({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": ext_id,
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": msg_txt},
                },
            },
        })
        send_msg({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {"stopReason": "end_turn", "output": msg_txt},
        })
    finally:
        with SESS_LOCK:
            if ACTIVE_PROMPTS.get(ext_id) is cancel_evt:
                ACTIVE_PROMPTS.pop(ext_id, None)

COUNTER = 0
for raw_line in sys.stdin:
    line = raw_line.strip()
    if not line:
        continue
    try:
        msg = json.loads(line)
    except Exception:
        continue

    if "id" in msg and "method" not in msg:
        rid = msg["id"]
        with SESS_LOCK:
            entry = PERMS.pop(rid, None)
        if entry:
            evt, holder = entry
            holder["resp"] = msg
            evt.set()
        continue

    method = msg.get("method", "")
    req_id = msg.get("id")
    params = msg.get("params") or {}

    if method == "initialize":
        send_msg({
            "jsonrpc": "2.0",
            "id": req_id,
            "result": {
                "protocolVersion": 1,
                "agentCapabilities": {
                    "_meta": {"antigravity": {"systemPrompt": {"append": True}}}
                },
            },
        })
    elif method == "session/new":
        COUNTER += 1
        ext_id = f"{HARNESS}-ext-{PID}-{COUNTER}"
        with SESS_LOCK:
            SESSIONS[ext_id] = {"mcpServers": params.get("mcpServers", [])}
        sp = dsh_session_path(ext_id)
        if sp is not None:
            sp.parent.mkdir(parents=True, exist_ok=True)
            sp.write_text(json.dumps({"session_id": ext_id}), encoding="utf-8")
        send_msg({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": ext_id}})
    elif method in ("session/resume", "session/load"):
        ext_id = params.get("sessionId", "")
        sp = dsh_session_path(ext_id)
        if sp is not None and not sp.is_file():
            send_msg({
                "jsonrpc": "2.0",
                "id": req_id,
                "error": {"code": -32004, "message": f"session not found: {ext_id}"},
            })
        else:
            with SESS_LOCK:
                if ext_id not in SESSIONS:
                    SESSIONS[ext_id] = {"mcpServers": params.get("mcpServers", [])}
            send_msg({"jsonrpc": "2.0", "id": req_id, "result": {"sessionId": ext_id}})
    elif method == "session/prompt":
        t = threading.Thread(target=handle_prompt, args=(req_id, params), daemon=True)
        t.start()
    elif method == "session/cancel":
        ext_id = params.get("sessionId", "")
        with SESS_LOCK:
            evt = ACTIVE_PROMPTS.get(ext_id)
            if evt:
                evt.set()
        if req_id is not None:
            send_msg({"jsonrpc": "2.0", "id": req_id, "result": {}})
    elif req_id is not None:
        send_msg({"jsonrpc": "2.0", "id": req_id, "result": {}})
PYEOF

  chmod +x "$target_dir/_mock_acp_harness.py"
  ln -sf "_mock_acp_harness.py" "$target_dir/dsh"
  ln -sf "_mock_acp_harness.py" "$target_dir/agy"
}
