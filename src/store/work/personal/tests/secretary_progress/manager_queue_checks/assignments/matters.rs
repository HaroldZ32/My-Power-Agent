use super::*;

pub(super) fn detail(s: &mut Store, r: &Value) -> Result<Value> {
    Ok(s.secretary(
        &json!({"action":"personal.matter","assignment_ref":r["assignment_ref"],
        "revision":r["revision"],"operation_id":r["operation_id"]}),
    )?
    .value)
}

fn page(s: &mut Store) -> Value {
    s.secretary(&json!({"action":"personal.matters"}))
        .unwrap()
        .value
}

#[test]
fn assignment_matters_page_is_private_and_scoped_before_counts() {
    let (mut s, mut t) = lab(false, false);
    let mut refs = vec![];
    for _ in 0..10 {
        refs.push(create(&mut s, &t, 1, false));
        t = next(&mut s, &t);
    }
    advance(&mut s);
    let first = page(&mut s);
    assert_eq!(
        first["counts"],
        json!({"decision":10,"active":0,"review":0,"closed":0}),
        "{first}"
    );
    assert_eq!(first["items"].as_array().unwrap().len(), 8);
    let tail = s
        .secretary(&json!({"action":"personal.matters","lane":"decision","after":first["cursor"]}))
        .unwrap()
        .value;
    assert!(tail["cursor"].is_null());
    assert_eq!(tail["items"].as_array().unwrap().len(), 2);
    let mut ids = Vec::new();
    for row in [&first, &tail] {
        for entry in row["items"].as_array().unwrap() {
            assert_eq!(entry["reason"], "manager_offline");
            assert_eq!(entry["alert"]["item"], entry["item"]);
            assert_eq!(entry["actions"], json!(["history"]));
            assert!(entry["alert"]["notice_id"].is_string());
            ids.push(entry["assignment_ref"].clone());
        }
    }
    assert_eq!(
        ids,
        refs.iter()
            .rev()
            .map(|r| r["assignment_ref"].clone())
            .collect::<Vec<_>>()
    );
    assert_eq!(orders(&s), 0);
    assert_eq!(count(&s, "SELECT count(*) FROM dispatch_attempts"), 0);
    for k in ["to", "identity", "device", "audience", "project"] {
        assert!(s
            .secretary(&json!({"action":"personal.matters",(k):mint_random_hex(10).unwrap()}))
            .is_err());
    }
    s.db.execute("DELETE FROM chat_sessions", []).unwrap();
    assert!(detail(&mut s, &refs[0]).is_err());
    assert_eq!(
        page(&mut s),
        json!({"items":[],"cursor":null,"counts":{"decision":0,"active":0,"review":0,"closed":0}})
    );
    assert!(s
        .secretary(&json!({"action":"personal.matters","after":first["cursor"]}))
        .is_err());
}

#[test]
fn assignment_matters_expansion_requires_current_operation_and_revision() {
    let (mut s, t) = lab(false, false);
    let rec = create(&mut s, &t, 1, false);
    advance(&mut s);
    let initial = detail(&mut s, &rec).unwrap();
    let turn = next(&mut s, &t);
    edit(&mut s, &turn, &rec, false).unwrap();
    advance(&mut s);
    assert!(detail(&mut s, &initial).is_err());
    let mut updated = page(&mut s)["items"][0].clone();
    let live = detail(&mut s, &updated).unwrap();
    assert_eq!(live["origin_turn"], initial["origin_turn"]);
    assert_eq!(live["history"]["revisions"][0]["kind"], "revise");
    assert_eq!(live["history"]["revisions"][1]["kind"], "create");
    updated["operation_id"] = json!(mint_random_hex(32).unwrap());
    assert!(detail(&mut s, &updated).is_err());
    verify(&s);
}
