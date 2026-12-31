use super::{Block::*, Step::*, *};

fn ready() -> Facts {
    Facts {
        intent: Intent::Execute,
        root: false,
        terminal: false,
        withdrawn: false,
        authorized: true,
        paused: false,
        unknown: false,
        question: false,
        question_closed: false,
        project: Binding::Bound,
        needs_appointment: false,
        leader: true,
        execution: true,
        decision: false,
        route: Route::Manager,
        flight: InFlight::None,
        conflicting: false,
        retired_host: false,
        expired: false,
        manager_changed: false,
        leader_changed: false,
        partial: false,
        review: false,
        sources_ready: true,
        board_required: false,
        staffing_done: false,
        personnel: serde_json::Value::Null,
        proposal: None,
    }
}

// Each case specifies both its exact outcome and a distinct forbidden effect.
macro_rules! case {
    ($name:ident, $expected:expr, $forbidden:pat, $($field:ident: $value:expr),* $(,)?) => {
        #[test]
        fn $name() {
            let input = Facts { $($field: $value,)* ..ready() };
            let output = decide(&input);
            assert_eq!(output, $expected);
            assert!(!matches!(output, $forbidden));
        }
    };
}
case!(unbound, Wait(ProjectRequired), Plan | Issue, project: Binding::Absent);
case!(creation_receipt_arrived, BindProject, Plan | ReserveManager, project: Binding::Created);
case!(empty_project, Plan, ReserveManager | Issue, needs_appointment:true, leader:false);
case!(existing_team, ReserveManager, Issue | Plan, needs_appointment:false);
case!(verified_first_appointment, Issue, Plan | ReserveManager, needs_appointment:true, decision:true);

case!(only_create, Complete, Plan | Issue, intent:Intent::Create, execution:false);
case!(only_staff, Plan, Issue, intent:Intent::Staff, execution:false);
case!(record_only, Registered, BindProject | Plan | Issue, intent:Intent::Record, execution:false);
case!(hold, Wait(Paused), ReserveManager, paused:true);
case!(some_appointments, Wait(IncompleteStaffing), Issue | Plan, needs_appointment:true, partial:true);

case!(in_scope_manager, Issue, ReserveManager, route:Route::Manager, decision:true);
case!(offline, Wait(ManagerOffline), Issue, route:Route::Offline);
case!(vacancy, Wait(ManagerRequired), Plan, route:Route::NoManager);
case!(outside_term, Wait(ManagerScope), ReserveManager, route:Route::OutsideTerm);
case!(direct_reviewed, Issue, ReserveManager, route:Route::ApprovedDirect, decision:true);

case!(withdrawal, Wait(Withdrawn), Plan | Issue, withdrawn:true);
case!(reduced_scope, Wait(AuthorityChanged), Issue, authorized:false, decision:true);
case!(uncertain, Wait(Reconcile), ReserveManager, unknown:true);
case!(answer_needed, Wait(Unanswered), Plan | Issue, question:true);
case!(project_paused, Wait(Paused), Issue, paused:true, decision:true);

case!(planning_in_flight, Wait(Planning), Plan, flight:InFlight::Planning);
case!(open_card, Wait(PendingApproval), Plan, flight:InFlight::Approval);
case!(reserved, Wait(DispatchReserved), ReserveManager, flight:InFlight::Dispatch);
case!(root_exists, ReadOrder, Issue, root:true, decision:true);
case!(late_response_to_terminal, Complete, Issue, terminal:true, decision:true);

case!(two_cards, Wait(ConflictingEvidence), Plan | Issue, conflicting:true, flight:InFlight::Approval);
case!(old_generation_running, Wait(AwaitingExit), Plan, retired_host:true);
case!(expired_vote, Wait(DecisionExpired), Issue, expired:true);
case!(same_person_new_term, Wait(ManagerChanged), Issue, manager_changed:true, decision:true);
case!(leader_drift, Wait(LeaderChanged), Issue, leader_changed:true, decision:true);

// Additional independent guards outside the 30 named plan cases.
case!(review_blocks_issue, Wait(ReviewRequired), Plan | ReserveManager | BindProject | Issue, review:true, decision:true);
case!(unavailable_source, Wait(SourceUnavailable), Plan | ReserveManager | Issue, sources_ready:false);
case!(staffing_already_done, Complete, Plan | ReserveManager | Issue, intent:Intent::Staff, staffing_done:true);

#[test]
fn five_invariants_over_every_flight_and_authority_combination() {
    let mut cases = 0;
    for bits in 0u16..4096 {
        let flag = |n: u32| bits & (1u16 << n) != 0;
        for route in [
            Route::Manager,
            Route::Offline,
            Route::NoManager,
            Route::OutsideTerm,
            Route::ApprovedDirect,
        ] {
            for flight in [
                InFlight::None,
                InFlight::Planning,
                InFlight::Approval,
                InFlight::Dispatch,
            ] {
                let mut input = Facts {
                    root: flag(0),
                    terminal: flag(1),
                    withdrawn: flag(2),
                    authorized: !flag(3),
                    paused: flag(4),
                    unknown: flag(5),
                    question: flag(6),
                    project: if flag(7) {
                        Binding::Bound
                    } else {
                        Binding::Absent
                    },
                    needs_appointment: flag(8),
                    leader: flag(9),
                    execution: flag(10),
                    decision: flag(11),
                    route,
                    flight,
                    ..ready()
                };
                // Keep the plan's denominator. Check each guard independently
                // against every original combination, without weakening it.
                for blocked in [
                    Facts {
                        review: true,
                        ..input.clone()
                    },
                    Facts {
                        sources_ready: false,
                        ..input.clone()
                    },
                    Facts {
                        intent: Intent::Staff,
                        staffing_done: true,
                        ..input.clone()
                    },
                ] {
                    assert!(
                        !matches!(
                            decide(&blocked),
                            Plan | ReserveManager | BindProject | Issue
                        ),
                        "{blocked:?}"
                    );
                }
                let step = decide(&input);
                assert_eq!(step, decide(&input));
                let writes = matches!(step, Plan | ReserveManager | BindProject | Issue);
                if input.root || input.terminal {
                    assert!(!writes);
                }
                if input.withdrawn || !input.authorized || input.paused {
                    assert!(!writes);
                }
                if input.unknown || input.question || input.project != Binding::Bound {
                    assert!(!writes);
                }
                if step == Issue {
                    assert!(
                        input.leader
                            && input.execution
                            && input.decision
                            && matches!(route, Route::Manager | Route::ApprovedDirect)
                    );
                }
                if writes {
                    assert_eq!(flight, InFlight::None);
                    match step {
                        Plan => input.flight = InFlight::Planning,
                        ReserveManager => input.flight = InFlight::Dispatch,
                        Issue => input.root = true,
                        _ => unreachable!(),
                    }
                    assert!(!matches!(
                        decide(&input),
                        Plan | ReserveManager | BindProject | Issue
                    ));
                }
                cases += 1;
            }
        }
    }
    assert_eq!(cases, 81_920);
}
