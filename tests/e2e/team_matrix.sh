#!/usr/bin/env bash
# M43–M56. All model requests in this matrix use disposable loopback fixtures.
# The separate live_team.py exercise requires explicit login and quota consent.
set -euo pipefail
unset PYTHONOPTIMIZE MPA_TEST_FIXTURE
export MPA_E2E_BIN_DIR="${MPA_E2E_BIN_DIR:-${CARGO_TARGET_DIR:-$PWD/target}/release}"
export MPA_E2E_TMPDIR="${MPA_E2E_TMPDIR:-${TMPDIR:-/tmp}}"
export AGENT_CHANNEL_BIN="$MPA_E2E_BIN_DIR/agent-channel"

usage() {
  echo "Run from the repository root with bash tests/e2e/team_matrix.sh [all|journeys|hosts|upgrades|dialogue]"
  echo "See docs/acceptance-m43-m49.zh-CN.md for the Linux clients and old releases."
}

suite="${1:-all}"
case "$suite" in
  all|journeys|hosts|upgrades|dialogue) ;;
  --help|-h) usage; exit 0 ;;
  *) usage >&2; exit 2 ;;
esac
if (( $# > 1 )); then usage >&2; exit 2; fi
if [[ "$suite" == upgrades || "$suite" == all ]]; then
  : "${OLD020:?set OLD020 to the extracted v0.2.0 directory}"
  : "${OLD022:?set OLD022 to the extracted v0.2.2 directory}"
  : "${OLD030:?set OLD030 to the extracted v0.3.0 directory}"
  : "${OLD040:?set OLD040 to the extracted v0.4.0 directory}"
  : "${OLD050:?set OLD050 to the extracted v0.5.0 directory}"
  : "${OLD060:?set OLD060 to the extracted v0.6.0 directory}"
fi
if [[ ! -x "$AGENT_CHANNEL_BIN" ]]; then
  echo "Build the release binaries first with cargo build --locked --release --bins" >&2
  exit 1
fi

passed=0
run_fixture() {
  local name=$1
  shift
  echo "Running $name $*"
  python3 -B "tests/e2e/$name.py" "$@"
  passed=$((passed+1))
}

if [[ "$suite" == dialogue || "$suite" == all ]]; then
  run_fixture home_chat
  run_fixture chat_budget
  run_fixture chat_receipts
  run_fixture personal_chat
  run_fixture personal_tools
  run_fixture personal_pointer
  run_fixture work_overview --questions
  run_fixture hiring_chat
  run_fixture assignment_chat
  run_fixture intake_chat
  run_fixture goal_chat
  run_fixture inquiry_chat
  run_fixture meeting_chat
  run_fixture briefing_chat
  run_fixture coordination_chat
  run_fixture delivery_chat
  run_fixture native_pi
  run_fixture native_codex
  run_fixture native_acp dsh
  run_fixture native_acp agy
  run_fixture dialogue_journey
  run_fixture model_discovery_chat
  run_fixture open_matters_chat
  run_fixture empty_catalog_hiring
  run_fixture continuity_journey
fi

if [[ "$suite" == journeys || "$suite" == all ]]; then
  for scenario in first_project repair_recovery secretary_composer secretary_paraphrases \
      secretary_recheck work_links secretary_drafts secretary_project_dialogue \
      secretary_dialogue secretary_inquiry briefing_presence briefing_followups \
      manager_coordination manager_delegation local_execution goal_grants cross_project \
      delegated_staffing workbench_journeys work_groups intake_drafts keyboard_review \
      snapshot_runtime_cache git_verification_runtime mixed_runtime staffing_requests \
      model_meeting people_workspace \
      effort_reviews effort_selection project_staffing workspace_journey secretary_understanding \
      secretary_effort pi_effort terminal_theme resident_batch team_staffing_feedback \
      group_scale terminal_emulator model_fields model_selection model_console \
      discovery_fallbacks secretary_cards staffing_recommendations meeting_clients; do
    run_fixture "$scenario"
  done
  run_fixture secretary_understanding --stall
fi

if [[ "$suite" == hosts || "$suite" == all ]]; then
  for host in codex dsh pi agy; do
    run_fixture personal_hosts "$host"
    run_fixture harness_profiles "$host" --effort
    for mode in --legacy --meeting --roles; do
      run_fixture harness_profiles "$host" --effort "$mode"
    done
    for tool in team direct run scope interactive question context; do
      run_fixture "${tool}_tool_profiles" "$host"
    done
    echo "Running real_subagent_effort with $host"
    # libtest also exits successfully for zero matches. Count only a real pass.
    MPA_TEST_HOST="$host" cargo test --locked --release --test host_effort \
      -- --ignored --exact real_subagent_effort --nocapture | \
      awk '{print} /^test result: ok\. 1 passed;/ {ok=1} END {exit !ok}'
    passed=$((passed+1))
  done
  run_fixture agy_loopback
fi

if [[ "$suite" == upgrades || "$suite" == all ]]; then
  run_fixture team_060_upgrade --legacy-bin-dir "$OLD060"
  run_fixture team_050_upgrade --legacy-bin-dir "$OLD040"
  run_fixture team_050_upgrade --legacy-bin-dir "$OLD050" --version 0.5.0
  run_fixture dialogue_journey --legacy-bin-dir "$OLD050"
  run_fixture workbench_040_upgrade --legacy-bin-dir "$OLD030"
  run_fixture workbench_upgrade --legacy-bin-dir "$OLD022"
  run_fixture first_project --legacy-bin-dir "$OLD022"
  run_fixture work_overview --legacy-bin-dir "$OLD030"
  run_fixture model_compat --legacy-bin-dir "$OLD020" --bin-dir "$MPA_E2E_BIN_DIR"
  run_fixture model_profiles --legacy-bin-dir "$OLD020" --bin-dir "$MPA_E2E_BIN_DIR"
  run_fixture model_handover --legacy-bin-dir "$OLD020"
  run_fixture offline_backup --bin-dir "$MPA_E2E_BIN_DIR"
  run_fixture handover --bin-dir "$MPA_E2E_BIN_DIR"
fi
echo "Passed $passed checks ($suite)"
