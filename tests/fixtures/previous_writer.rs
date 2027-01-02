// Construct an older schema only in an offline, disposable test database.
const CURRENT_WRITER: i64 = 68;

fn previous_writer(db: &Connection, version: i64) {
    assert!((1..CURRENT_WRITER).contains(&version));
    db.execute_batch(include_str!("remove-writer-68.sql")).unwrap();
    if version < 67 {
        db.execute_batch(include_str!("remove-writer-67.sql")).unwrap();
    }
    if version < 66 {
        db.execute_batch(include_str!("remove-writer-66.sql")).unwrap();
    }
    if version < 65 {
        db.execute_batch(include_str!("remove-writer-65.sql")).unwrap();
    }
    if version < 64 {
        db.execute_batch(include_str!("remove-writer-64.sql")).unwrap();
    }
    if version == 61 {
        db.execute_batch("DROP INDEX assignment_creation;
            CREATE INDEX assignment_creation ON assignments(creation_operation,seq) WHERE creation_operation IS NOT NULL;").unwrap();
    } else if version < 61 {
        db.execute_batch(include_str!("remove-writer-61.sql")).unwrap();
    }
    if version < 60 {
        db.execute_batch(include_str!("remove-writer-60.sql")).unwrap();
    }
    if version < 59 {
        db.execute_batch("DROP TABLE dispatch_call_items;
       DELETE FROM order_dispatch WHERE reason GLOB 'backfill:*';
       DELETE FROM project_pauses WHERE reason GLOB 'backfill:*';").unwrap();
    }
    if version < 57 {
        db.execute_batch("DROP TABLE direct_reply_scopes;").unwrap();
    }
    if version < 56 {
        // The action and its current attempt point to each other. A real intake
        // can populate both ledgers; clear them as one deferred-FK operation
        // before dropping either table in this offline downgrade fixture.
        db.execute_batch(
            "SAVEPOINT remove_test_dispatch;
             DELETE FROM dispatch_attempts;
             DELETE FROM dispatch_actions;
             RELEASE remove_test_dispatch;",
        )
        .unwrap();
        db.execute_batch("DROP TABLE order_events; DROP TABLE order_checkpoints; DROP TABLE order_attempts; DROP TABLE project_pauses; DROP TABLE order_dispatch; DROP TABLE dispatch_attempts; DROP TABLE dispatch_actions; DROP TABLE dispatch_items; DROP TABLE dispatch_sources;").unwrap();
    }
    if version < 55 {
        // This optional table first appeared after the original writer 54.
        db.execute_batch("DROP TABLE IF EXISTS secretary_deferred_drafts;").unwrap();
        db.execute_batch("DROP TABLE chat_progress_facts;").unwrap();
    }
    if version < 54 {
        db.execute_batch("DROP TABLE chat_open_matters;").unwrap();
    }
    if version < 53 {
        db.execute_batch("DROP TABLE chat_budgets;").unwrap();
    }
    if version < 52 {
        db.execute_batch("DROP TABLE chat_inquiries;").unwrap();
    }
    if version < 51 {
        db.execute_batch("DROP TABLE chat_plan_steps;").unwrap();
    }
    if version < 50 {
        db.execute_batch("DROP TABLE chat_requests; DROP TABLE chat_calls; DROP TABLE chat_sessions;").unwrap();
    }
    if version < 49 {
        db.execute_batch("DROP TABLE chat_profiles; DROP INDEX personal_unread; DROP INDEX personal_speaker;").unwrap();
    }
    if version < 48 {
        db.execute_batch("DROP TABLE personal_turns;").unwrap();
    }
    if version < 47 {
        db.execute_batch("DROP TABLE manager_reviews;").unwrap();
    }
    if version < 46 {
        db.execute_batch("DROP TABLE briefing_entries; DROP TABLE briefings; DROP TABLE presence_state; DROP TABLE presence_sessions;").unwrap();
    }
    if version < 45 {
        db.execute_batch("DROP TRIGGER briefing_report; DROP TRIGGER briefing_matter; DROP TRIGGER briefing_progress; DROP TABLE briefing_sources; DROP TABLE briefing_settings;").unwrap();
    }
    if version < 44 {
        db.execute_batch("DROP TABLE work_captures;").unwrap();
    }
    if version < 43 {
        db.execute_batch("DROP TABLE work_interactions;").unwrap();
    }
    if version < 42 {
        db.execute_batch("DROP TABLE direct_turns; DROP TABLE direct_permissions;").unwrap();
    }
    if version < 41 {
        db.execute_batch("DROP TABLE direct_receipts; DROP TABLE direct_parties; DROP TABLE direct_envelopes;").unwrap();
    }
    if version < 40 {
        db.execute_batch("DROP TRIGGER plan_member_left; DROP TRIGGER plan_member_changed; DROP TABLE plan_deliveries;").unwrap();
    }
    if version < 38 {
        db.execute_batch("DROP TRIGGER work_group_seat_departure; DROP TRIGGER work_group_resident_departure;
            DROP TABLE work_group_receipts; DROP TABLE work_group_orders;
            DROP TABLE work_group_members; DROP TABLE work_groups;").unwrap();
    }
    if version < 37 {
        db.execute_batch("DROP TABLE resident_sub_preferences;").unwrap();
    }
    if version < 36 {
        db.execute_batch("DROP TABLE secretary_draft_receipts; DROP TABLE secretary_drafts;").unwrap();
    }
    if version < 35 {
        db.execute_batch("DROP TABLE staffing_decisions; DROP TABLE staffing_delegations;").unwrap();
    }
    if version < 34 {
        db.execute_batch("DROP TABLE goal_grants;").unwrap();
    }
    if version<33{db.execute_batch("DROP TABLE staffing_needs;").unwrap();}
    if version < 32 {
        db.execute_batch("DROP TABLE staffing_steps;").unwrap();
    }
    if version < 31 {
        db.execute_batch("DROP TABLE intake_receipts; DROP TABLE intake_drafts;").unwrap();
    }
    if version < 30 {
        db.execute_batch("DROP TRIGGER person_report; DROP TRIGGER person_secretary; DROP TABLE person_signatures; DROP TABLE person_receipts; DROP TABLE person_profiles;").unwrap();
    }
    if version < 29 {
        db.execute_batch("DROP TABLE meeting_runs; DROP TABLE meeting_events; DROP TABLE meeting_minutes; DROP TABLE meeting_receipts; DROP TABLE requirement_meetings; DROP TABLE meeting_policy;").unwrap();
    }
    if version < 28 {
        db.execute_batch("DROP TRIGGER resident_preference_cleanup; DROP TABLE role_preferences; DROP TABLE role_receipts; DROP TABLE role_observations;").unwrap();
    }
    if version < 27 {
        db.execute("DROP INDEX model_profile_sources", []).unwrap();
    }
    if version < 26 {
        db.execute_batch("DROP TRIGGER model_default_cleanup; DROP TABLE model_defaults; DROP TABLE model_profiles; DROP TABLE model_receipts;").unwrap();
    }
    if version < 25 {
        db.execute("DROP TABLE delivery_plans", []).unwrap();
    }
    if version < 24 {
        db.execute("DROP TABLE secretary_followups", []).unwrap();
    }
    if version < 23 {
        db.execute("DROP TABLE secretary_snapshot_goals", [])
            .unwrap();
    }
    if version < 22 {
        db.execute("DROP TABLE run_environments", []).unwrap();
    }
    if version < 21 {
        db.execute("DROP TABLE handover_receipts", []).unwrap();
    }
    if version < 20 {
        db.execute("DROP TABLE maintenance", []).unwrap();
    }
    if version < 19 {
        db.execute("DROP TABLE delivery_reviews", []).unwrap();
    }
    if version < 18 {
        db.execute("DROP TABLE issue_deliveries", []).unwrap();
    }
    if version < 17 {
        db.execute_batch("DROP TABLE delivery_publications;")
            .unwrap();
    }
    if version < 16 {
        db.execute_batch("DROP TABLE delivery_integrations;")
            .unwrap();
    }
    if version < 15 {
        db.execute_batch("DROP TABLE delivery_steps;").unwrap();
    }
    if version < 14 {
        db.execute_batch(
            "DROP TABLE delivery_events; DROP TABLE delivery_adapters; DROP TABLE delivery_orders;",
        )
        .unwrap();
    }
    if version < 13 {
        db.execute_batch("DROP TABLE snapshot_versions;").unwrap();
    }
    if version < 12 {
        db.execute_batch("DROP TABLE snapshot_resolutions;")
            .unwrap();
    }
    if version < 11 {
        db.execute_batch("DROP TABLE snapshot_compositions;")
            .unwrap();
    }
    if version < 10 {
        db.execute_batch("DROP TABLE snapshot_runs;").unwrap();
    }
    if version < 9 {
        db.execute_batch("DROP TABLE snapshot_migrations;").unwrap();
    }
    if version < 8 {
        db.execute_batch("DROP TABLE snapshot_projects; DROP TABLE snapshot_import_requests; DROP TABLE snapshot_imports;")
            .unwrap();
    }
    if version < 7 {
        db.execute_batch(
            "DROP TABLE snapshot_mappings; DROP TABLE snapshot_pins;
            DROP TABLE snapshots; DROP TABLE snapshot_operations;",
        )
        .unwrap();
    }
    if version < 6 {
        db.execute_batch("DROP TABLE conversation_devices; DROP VIEW conversation_private;")
            .unwrap();
    }
    if version < 5 {
        db.execute_batch(
            "DROP TRIGGER secretary_report; DROP TABLE secretary_subscriptions;
            DROP TABLE secretary_cursor; DROP TABLE secretary_events;
            DROP TABLE secretary_matters; DROP TABLE secretary_messages;",
        )
        .unwrap();
    }
    if version < 4 {
        db.execute_batch("DROP TABLE secretary_requests; DROP TABLE secretary_service;")
            .unwrap();
    }
    if version < 3 {
        db.execute("DROP TABLE project_imports", []).unwrap();
    }
    if version < 2 {
        db.execute("DROP TABLE git_operations", []).unwrap();
    }
    db.execute("UPDATE mpa_format SET min_writer=?", [version])
        .unwrap();
}
