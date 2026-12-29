#!/usr/bin/env bash
# M43–M70 labels include historical conversations. Explicit protocol groups
# run only structured fixtures. No group establishes live conversation quality.
set -euo pipefail
unset PYTHONOPTIMIZE MPA_TEST_FIXTURE
export MPA_E2E_BIN_DIR="${MPA_E2E_BIN_DIR:-${CARGO_TARGET_DIR:-$PWD/target}/release}"
export MPA_E2E_TMPDIR="${MPA_E2E_TMPDIR:-${TMPDIR:-/tmp}}"
export AGENT_CHANNEL_BIN="$MPA_E2E_BIN_DIR/agent-channel"

usage() {
  echo "Run from the repository root with bash tests/e2e/team_matrix.sh GROUP"
  echo "Current groups: protocol, forms, host-protocol, storage-upgrades, matter-transport"
  echo "Historical labels all, dialogue, journeys, hosts and upgrades also report"
  echo "unrun fixed-dialogue cases and exit nonzero. No live model is started."
  echo "MPA_E2E_JOBS=1..16 limits parallel checks. MPA_E2E_REPORT saves a new JSON report."
  echo "See docs/matter-transport.zh-CN.md for old releases and coverage limits."
}

suite="${1:-all}"
case "$suite" in
  protocol|forms|host-protocol|storage-upgrades|matter-transport) historical=false ;;
  all|journeys|hosts|upgrades|dialogue) historical=true ;;
  --help|-h) usage; exit 0 ;;
  *) usage >&2; exit 2 ;;
esac
if (( $# > 1 )); then usage >&2; exit 2; fi
if [[ "$suite" == matter-transport ]]; then
  : "${OLD071:?set OLD071 to the extracted v0.7.1 directory with Pi plugins}"
  : "${M71_BIN_DIR:?set M71_BIN_DIR to a writer 55 build with its Pi plugins}"
fi
if [[ "$suite" == upgrades || "$suite" == storage-upgrades || "$suite" == all ]]; then
  : "${OLD020:?set OLD020 to the extracted v0.2.0 directory}"
  : "${OLD022:?set OLD022 to the extracted v0.2.2 directory}"
  : "${OLD030:?set OLD030 to the extracted v0.3.0 directory}"
  : "${OLD040:?set OLD040 to the extracted v0.4.0 directory}"
  : "${OLD050:?set OLD050 to the extracted v0.5.0 directory}"
fi
if [[ ! -x "$AGENT_CHANNEL_BIN" ]]; then
  echo "Build the release binaries first with cargo build --locked --release --bins" >&2
  exit 1
fi

run_fixture() {
  # Length followed by NUL-delimited argv. Preserve spaces in package paths.
  printf '%s\0' "$#" "$@"
}

archive_case() {
  if [[ "$historical" == true ]]; then
    run_fixture --not-run "$@"
  fi
}

queue_scenarios() {
if [[ "$suite" == matter-transport ]]; then
  run_fixture matter_silence --probe-only
  run_fixture matter_upgrade --legacy-bin-dir "$OLD071" --expected-writer 54
  run_fixture matter_upgrade --legacy-bin-dir "$M71_BIN_DIR" --expected-writer 55
fi

if [[ "$suite" == protocol ]]; then
  run_fixture matter_recovery
  for scenario in V02 V03 V04 V06; do
    run_fixture manager_boundaries --case "$scenario"
  done
  for scenario in V16 V17 V18 V19; do
    run_fixture order_results --case "$scenario"
  done
  run_fixture goal_grants
  run_fixture secretary_understanding
fi

if [[ "$suite" == dialogue || "$suite" == all ]]; then
  run_fixture dialogue_grading_test
  run_fixture work_overview --questions
  archive_case fixed-dialogue baseline_r01_r12 --mode strict
  archive_case retired-budget chat_budget
  for scenario in repeat_read_chat intent_references_matters_chat order_cancel_chat queue_clear_chat \
      order_scheduling_chat models_staffing_chat project_lifecycle_chat people_residents_chat \
      group_plans_chat messages_meetings_chat briefing_rules_chat governance_chat home_chat \
      home_parity_chat chat_receipts personal_chat personal_tools personal_pointer hiring_chat \
      assignment_chat intake_chat goal_chat home_review inquiry_chat meeting_chat briefing_chat \
      coordination_chat delivery_chat native_pi native_codex dialogue_journey model_discovery_chat \
      open_matters_chat empty_catalog_hiring continuity_journey; do
    archive_case fixed-dialogue "$scenario"
  done
  archive_case fixed-dialogue native_acp dsh
  archive_case fixed-dialogue native_acp agy
fi

if [[ "$suite" == journeys || "$suite" == forms || "$suite" == all ]]; then
  for scenario in first_project secretary_composer secretary_paraphrases secretary_recheck work_links \
      secretary_drafts secretary_multi_drafts secretary_project_dialogue secretary_dialogue \
      secretary_inquiry briefing_followups workbench_journeys intake_drafts project_staffing \
      workspace_journey secretary_effort secretary_cards staffing_recommendations; do
    archive_case legacy-text-routing "$scenario"
  done
  for scenario in repair_recovery briefing_presence manager_coordination manager_delegation \
      local_execution goal_grants cross_project delegated_staffing work_groups keyboard_review \
      snapshot_runtime_cache git_verification_runtime mixed_runtime staffing_requests model_meeting \
      people_workspace effort_reviews effort_selection secretary_understanding pi_effort \
      terminal_theme resident_batch team_staffing_feedback group_scale terminal_emulator \
      model_fields model_selection model_console discovery_fallbacks meeting_clients; do
    run_fixture "$scenario"
  done
fi

if [[ "$suite" == hosts || "$suite" == host-protocol || "$suite" == all ]]; then
  for host in codex dsh pi agy; do
    archive_case fixed-dialogue personal_hosts "$host"
    run_fixture harness_profiles "$host" --effort
    for mode in --legacy --meeting --roles; do
      run_fixture harness_profiles "$host" --effort "$mode"
    done
    for tool in team direct run scope interactive question context; do
      run_fixture "${tool}_tool_profiles" "$host"
    done
    run_fixture real_subagent_effort "$host"
  done
  run_fixture agy_loopback
fi

if [[ "$suite" == upgrades || "$suite" == storage-upgrades || "$suite" == all ]]; then
  archive_case mixed-upgrade team_070_upgrade --legacy-bin-dir "${OLD070:-OLD070}"
  archive_case mixed-upgrade team_060_upgrade --legacy-bin-dir "${OLD060:-OLD060}"
  run_fixture team_050_upgrade --legacy-bin-dir "$OLD040"
  run_fixture team_050_upgrade --legacy-bin-dir "$OLD050" --version 0.5.0
  archive_case mixed-upgrade dialogue_journey --legacy-bin-dir "$OLD050"
  run_fixture workbench_040_upgrade --legacy-bin-dir "$OLD030"
  run_fixture workbench_upgrade --legacy-bin-dir "$OLD022"
  archive_case mixed-upgrade first_project --legacy-bin-dir "$OLD022"
  archive_case mixed-upgrade work_overview --legacy-bin-dir "$OLD030"
  run_fixture model_compat --legacy-bin-dir "$OLD020" --bin-dir "$MPA_E2E_BIN_DIR"
  run_fixture model_profiles --legacy-bin-dir "$OLD020" --bin-dir "$MPA_E2E_BIN_DIR"
  run_fixture model_handover --legacy-bin-dir "$OLD020"
  run_fixture offline_backup --bin-dir "$MPA_E2E_BIN_DIR"
  run_fixture handover --bin-dir "$MPA_E2E_BIN_DIR"
fi
}

queue_scenarios | python3 -B tests/e2e/parallel_fixtures.py "$suite"
