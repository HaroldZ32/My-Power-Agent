use super::*;

fn prepared(legacy: bool) -> (Store, Value) {
    let (mut s, turn) = setup("chat_model_config.runtime_clean");
    for (harness, model) in [("pi", "fixture/old"), ("codex", "fixture/current")] {
        work(
            &mut s,
            json!({"action":"runtime.set","agent":"8382","harness":harness,"model":model}),
        );
    }
    if legacy {
        s.db.execute("UPDATE work_boards SET body=json_remove(body,'$.appointments.8382') WHERE project='delta'",[]).unwrap();
    }
    let before = board(&s);
    assert_eq!(before.appointments.contains_key("8382"), !legacy);
    assert!(before.preferences["8382"].contains_key("pi"));
    let card = s
        .secretary(&call(
            &turn,
            "chat_model_config",
            json!({
                "action":"runtime_clean","project":"delta","person":"8382",
                "clean_mode":"forget_preference","harness":"pi"
            }),
        ))
        .unwrap()
        .value;
    assert_eq!(card["state"], "needs_review", "{card}");
    assert_eq!(board(&s).version, before.version);
    (s, card)
}

#[test]
fn reviewed_preference_clean_preserves_the_current_seat_and_replays() {
    for legacy in [false, true] {
        let (mut s, card) = prepared(legacy);
        let before = board(&s);
        let done = approve(&mut s, &card).unwrap();
        assert_eq!(done["state"], "done", "{done}");
        let after = board(&s);
        assert_eq!(after.version, before.version + 1);
        assert_eq!(after.appointments, before.appointments);
        assert_eq!(json!(after.seats), json!(before.seats));
        let mut expected = before.preferences;
        expected.get_mut("8382").unwrap().remove("pi").unwrap();
        assert_eq!(json!(after.preferences), json!(expected));
    }
}

#[test]
fn reviewed_preference_clean_rejects_a_different_appointment_or_person() {
    for sql in [
        "UPDATE work_boards SET body=json_set(body,'$.appointments.8382',?) WHERE project='delta'",
        "UPDATE person_profiles SET identity=? WHERE agent='8382'",
    ] {
        let (mut s, card) = prepared(false);
        // Keep the board version fixed to isolate the reviewed seat binding.
        assert_eq!(s.db.execute(sql, [opaque()]).unwrap(), 1);
        let changed = board(&s);
        match approve(&mut s, &card) {
            Ok(reply) => assert!(
                matches!(reply["state"].as_str(), Some("obsolete" | "replaced")),
                "{reply}"
            ),
            Err(err) => assert_eq!(err.code(), "plan_conditions_changed"),
        }
        let after = board(&s);
        assert_eq!(after.version, changed.version);
        assert_eq!(after.appointments, changed.appointments);
        assert_eq!(json!(after.preferences), json!(changed.preferences));
    }
}
