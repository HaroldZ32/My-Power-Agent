use super::*;

fn overview(s: &mut Store, mut request: Value) -> Value {
    request["action"] = json!("work.overview");
    let outcome = s
        .execute_control(ControlCommand::Work(delegation(request)))
        .unwrap();
    assert!(outcome.events.is_empty() && outcome.wake.is_none());
    outcome.value
}

#[test]
fn overview_separates_modes_counts_and_private_detail() {
    let f = Fixture::new();
    let mut s = f.open();
    let id = write(&mut s, "demo", goal())["id"].clone();
    let page = overview(&mut s, json!({"view":"projects"}));
    let project = &page["items"][0];
    assert_eq!(project["mode"], "resident");
    assert_eq!(project["members"], 3);
    assert_eq!(project["counts"]["queued"], 1);
    assert!(project["orders"].is_null());
    assert!(!page.to_string().contains("/unused"));
    assert!(!page.to_string().contains("verified"));
    let instance = project["instance"].clone();
    let order = overview(
        &mut s,
        json!({"view":"order","project":"demo","instance":instance,"order_id":id}),
    );
    assert_eq!(order["order"]["acceptance"], "verified");
    assert_eq!(order["order"]["id"], id);
    assert!(s.execute_control(ControlCommand::Work(delegation(json!({
        "action":"work.overview","view":"order","project":"demo","instance":"recreated","order_id":id
    })))).is_err());
    f.db().execute("DELETE FROM project_members", []).unwrap();
    automatic(&mut s, "new");
    write(&mut s, "new", goal());
    let claimed = internal(&mut s, W::Next);
    let summary =
        |s: &mut Store| overview(s, json!({"view":"projects","query":"new"}))["items"][0].clone();
    assert_eq!(summary(&mut s)["mode"], "on_demand");
    assert_eq!(summary(&mut s)["counts"]["starting"], 1);
    complete(
        &mut s,
        &claimed,
        json!({"action":"submit","evidence":"sensitive evidence"}),
    );
    let project = summary(&mut s);
    assert_eq!(project["counts"]["user_review"], 1);
    assert_eq!(project["decisions"], 1);
    assert!(!project.to_string().contains("sensitive evidence"));
    let pending = overview(
        &mut s,
        json!({"view":"decisions","project":"new","instance":project["instance"]}),
    );
    assert_eq!(pending["items"].as_array().unwrap().len(), 1);
}
