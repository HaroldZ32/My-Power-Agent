use super::*;

fn single() -> Value {
    json!({"action":"create","project_ref":"p1","outcome":"r1","work_kind":"change"})
}

fn one(value: &Value) -> Create {
    decode_create(value, Entry::Directory, true)
        .unwrap()
        .remove(0)
}

#[test]
fn binding_belongs_to_the_entry_and_survives_replay() {
    let mut input = single();
    let first = one(&input);
    assert_eq!(first.item, 1);
    assert_eq!(first.dispatch, Dispatch::Execute);
    assert_eq!(first.review, Review::Policy);
    assert_eq!(first.route, Route::Appointed);
    assert_eq!(first.delivery, Delivery::Policy);
    assert_eq!(first.meeting_when, MeetingWhen::None);
    assert!(!first.reserve_decision);
    assert_eq!(
        decode_create(&input, Entry::Bound("p2"), true)
            .unwrap_err()
            .code(),
        "stale_project_instance"
    );
    input.as_object_mut().unwrap().remove("project_ref");
    assert!(decode_create(&input, Entry::Directory, true).is_err());
    assert_eq!(
        decode_create(&input, Entry::Bound("p1"), true).unwrap()[0],
        first
    );
    input["pending"] = json!("q1");
    assert!(one(&input).project_ref.is_none());
    assert!(decode_create(&input, Entry::Bound("p1"), true).is_err());
    input["project_ref"] = json!("p1");
    assert!(decode_create(&input, Entry::Directory, true).is_err());

    let mut operation = json!({"kind":"create","work_kind":"change","outcome":"r1"});
    assert_eq!(
        decode_create(&operation, Entry::Api("p1"), true).unwrap()[0],
        first
    );
    operation["project_ref"] = json!("p1");
    assert!(decode_create(&operation, Entry::Api("p1"), true).is_err());
    operation["project_ref"] = Value::Null;
    assert!(decode_create(&operation, Entry::Api("p1"), true).is_err());
}

#[test]
fn schemas_close_every_action_and_data_is_projected_by_type() {
    let mut input = single();
    let fields = json!({"scope":"s1","acceptance":"a1","verification":"v1","review":"before_dispatch",
        "dispatch":"hold","route":"leader","assignee_ref":"u1","meeting_when":"after_work",
        "reserve_decision":true,"delivery":"local_only","require_independent":true,"no_reply":true,
        "after":[{"operation_id":"o1","receipt":"approved"}],
        "write_scope":{"mode":"restricted","allow":["a/b","a"],"exclude":["a/c"]}});
    input
        .as_object_mut()
        .unwrap()
        .extend(fields.as_object().unwrap().clone());
    assert!(decode_create(&input, Entry::Directory, false).is_err());
    let item = one(&input);
    assert_eq!(item.write_scope.allow, ["a"]);
    let stored = json!(item);
    assert_eq!(
        serde_json::from_value::<Create>(stored.clone()).unwrap(),
        item
    );
    let full = goal_schema(Entry::Directory, true);
    assert_eq!(full["additionalProperties"], false);
    let props = &full["properties"];
    for field in stored.as_object().unwrap().keys() {
        assert!(props.get(field).is_some(), "{field}");
        assert_eq!(props["items"]["items"]["properties"][field], props[field]);
    }
    for field in ["scope", "verification", "acceptance"] {
        assert!(create_schema(Entry::Directory, false)["properties"]
            .get(field)
            .is_none());
    }
    for nested in [
        &props["items"]["items"],
        &props["write_scope"],
        &props["after"]["items"],
    ] {
        assert_eq!(nested["additionalProperties"], false);
    }
    let api = create_schema(Entry::Api("p1"), true);
    assert!(api["properties"].get("project_ref").is_none());
    assert!(api["properties"].get("items").is_none());
    let safe = item.safe_args();
    for key in [
        "outcome",
        "scope",
        "acceptance",
        "verification",
        "after",
        "assignee_ref",
        "write_scope",
        "project_ref",
    ] {
        assert!(safe.get(key).is_none(), "{key}");
    }
    assert_eq!(safe["delivery"], "local_only");
    assert_eq!(safe["dispatch"], "hold");
    assert_eq!(safe["review"], "before_dispatch");
    assert_eq!(safe["meeting_when"], "after_work");
    assert_eq!(safe["reserve_decision"], true);
}

#[test]
fn reject_unknown_legacy_and_authority_fields() {
    for key in [
        "project",
        "goal",
        "version",
        "uid",
        "agent_id",
        "approved",
        "grant",
        "minutes",
        "max_calls",
        "write_paths",
        "meeting_first",
        "plan",
        "request_id",
        "items",
    ] {
        let mut input = single();
        input[key] = Value::Null;
        assert!(
            decode_create(&input, Entry::Directory, true).is_err(),
            "{key}"
        );
    }
    for (key, value) in [
        ("dispatch", json!("queue")),
        ("dispatch", json!({"execute":null})),
        ("write_scope", json!({"mode":{"unrestricted":null}})),
        (
            "after",
            json!([{"operation_id":"o","receipt":{"approved":null}}]),
        ),
        ("item", json!(0)),
        ("item", json!(-1)),
        ("item", json!(u64::MAX)),
        ("work_kind", json!(null)),
        ("write_scope", json!(["restricted", ["a"], []])),
        ("write_scope", json!({"mode":"restricted","grant":true})),
        ("write_scope", json!({"allow":["a"]})),
        (
            "after",
            json!([{"item":1,"operation_id":"op","receipt":"accepted"}]),
        ),
        ("after", json!([{"operation_id":"op","receipt":"done"}])),
        (
            "after",
            json!([{"operation_id":"op","receipt":"approved","approved":true}]),
        ),
    ] {
        let mut input = single();
        input[key] = value;
        assert!(
            decode_create(&input, Entry::Directory, true).is_err(),
            "{input}"
        );
    }
    let mut input = single();
    input.as_object_mut().unwrap().remove("work_kind");
    assert!(decode_create(&input, Entry::Directory, true).is_err());
}

#[test]
fn existing_goals_require_verified_keys_without_create_fields() {
    let mut input = json!({"action":"publish","order_id":"d1","revision":2});
    assert!(matches!(
        decode_goal(&input, Entry::Bound("p1"), true),
        Ok(Goal::Existing(_))
    ));
    input["action"] = json!("rework");
    assert!(decode_goal(&input, Entry::Bound("p1"), true).is_err());
    input["note"] = json!("n1");
    assert!(decode_goal(&input, Entry::Bound("p1"), true).is_ok());
    input["revision"] = json!(0);
    assert!(decode_goal(&input, Entry::Bound("p1"), true).is_err());
    input["revision"] = json!(2);
    input["outcome"] = json!("r1");
    assert!(decode_goal(&input, Entry::Bound("p1"), true).is_err());
    input.as_object_mut().unwrap().remove("outcome");
    input["goal"] = json!("d1");
    assert!(decode_goal(&input, Entry::Bound("p1"), true).is_err());
}

#[test]
fn batch_checks_unique_item_numbers_and_cycles_without_reordering() {
    let mut input = json!({"action":"create","items":[
        {"item":4,"project_ref":"p1","outcome":"r1","work_kind":"change","after":[{"item":2,"receipt":"accepted"}]},
        {"project_ref":"p1","outcome":"r1","work_kind":"change","after":null},
        {"project_ref":"p2","outcome":"r1","work_kind":"change","after":[{"item":4,"receipt":"submitted"}]}
    ]});
    let items = decode_create(&input, Entry::Directory, true).unwrap();
    assert_eq!(items.iter().map(|v| v.item).collect::<Vec<_>>(), [4, 2, 3]);
    input["items"][1]["after"] = json!([{"item":3,"receipt":"approved"}]);
    assert_eq!(
        decode_create(&input, Entry::Directory, true)
            .unwrap_err()
            .code(),
        "cyclic_dispatch_dependency"
    );
    input["items"][1]["after"][0]["item"] = json!(9);
    assert_eq!(
        decode_create(&input, Entry::Directory, true)
            .unwrap_err()
            .code(),
        "unknown_dispatch_item"
    );
    input["items"][1]["item"] = json!(4);
    assert_eq!(
        decode_create(&input, Entry::Directory, true)
            .unwrap_err()
            .code(),
        "duplicate_dispatch_item"
    );
}

fn unrestricted() -> WriteLimits<'static> {
    static ROOT: std::sync::LazyLock<[String; 1]> = std::sync::LazyLock::new(|| [".".into()]);
    WriteLimits {
        inbound: ROOT.as_slice(),
        current: ROOT.as_slice(),
        parent: None,
        plan: None,
    }
}

#[test]
fn omitted_and_empty_are_layer_specific() {
    let mut input = single();
    for scope in [
        Value::Null,
        json!({"mode":"unrestricted","allow":null,"exclude":[]}),
    ] {
        input["write_scope"] = scope;
        assert_eq!(one(&input), one(&single()));
    }
    let change = one(&input);
    assert!(change
        .effective_scope(unrestricted())
        .unwrap()
        .allows("a/new"));
    for limits in [
        WriteLimits {
            inbound: &[],
            ..unrestricted()
        },
        WriteLimits {
            current: &[],
            ..unrestricted()
        },
        WriteLimits {
            plan: Some(&[]),
            ..unrestricted()
        },
    ] {
        assert_eq!(
            change.effective_scope(limits).unwrap_err().code(),
            "empty_write_scope"
        );
    }
    input["write_scope"] = json!({"mode":"unrestricted","exclude":["a"]});
    assert_eq!(
        one(&input)
            .effective_scope(unrestricted())
            .unwrap_err()
            .code(),
        "conflicting_write_scope"
    );
    input["write_scope"] = json!({"mode":"restricted","allow":[],"exclude":null});
    assert_eq!(
        one(&input)
            .effective_scope(unrestricted())
            .unwrap_err()
            .code(),
        "missing_write_scope"
    );
    input["work_kind"] = json!("read_only");
    input["write_scope"] = json!({"mode":"restricted","allow":["a"]});
    assert_eq!(
        one(&input)
            .effective_scope(unrestricted())
            .unwrap_err()
            .code(),
        "read_only_goal_has_writes"
    );
    input["write_scope"] = Value::Null;
    let readonly = one(&input).effective_scope(unrestricted()).unwrap();
    assert!(readonly.allow.is_empty());
    assert_eq!(
        change
            .effective_scope(WriteLimits {
                parent: Some(&readonly),
                ..unrestricted()
            })
            .unwrap_err()
            .code(),
        "empty_write_scope"
    );
}

#[test]
fn project_relative_write_limits_keep_same_named_outputs_distinct() {
    let mut input = single();
    input["write_scope"] =
        json!({"mode":"restricted","allow":["result","new/result"],"exclude":["source"]});
    let change = one(&input);
    for (chosen, other) in [("result", "new/result"), ("new/result", "result")] {
        let scope = change
            .effective_scope(WriteLimits {
                plan: Some(&[chosen.to_owned()]),
                ..unrestricted()
            })
            .unwrap();
        assert!(scope.allows(chosen));
        assert!(!scope.allows(other));
        assert!(!scope.allows("source"));
    }
    input["write_scope"]["allow"] = json!(["result"]);
    let root = one(&input).effective_scope(unrestricted()).unwrap();
    assert!(root.allows("result"));
    assert!(!root.allows("new/result"));
    input["write_scope"] =
        json!({"mode":"restricted","allow":["new","other"],"exclude":["new/source"]});
    let scoped = one(&input).effective_scope(unrestricted()).unwrap();
    assert!(!scoped.allows("new/source"));
    assert!(!scoped.allows("new/source/file"));
    assert!(scoped.allows("other/source"));
    assert!(scoped.allows("new/result"));
}

#[test]
fn user_project_parent_and_plan_are_intersected_by_subtree() {
    let mut input = single();
    input["write_scope"] = json!({"mode":"restricted","allow":null,"exclude":["a/gen"]});
    let parent = one(&input).effective_scope(unrestricted()).unwrap();
    input["write_scope"] =
        json!({"mode":"restricted","allow":["a","b","c"],"exclude":["a/lib/future"]});
    let child = one(&input);
    let inbound = ["a".into(), "c".into()];
    let current = ["a/lib".into(), "a/gen".into(), "b".into()];
    let plan = ["a".into(), "b".into(), "c".into()];
    let limits = WriteLimits {
        inbound: &inbound,
        current: &current,
        parent: Some(&parent),
        plan: Some(&plan),
    };
    let result = child.effective_scope(limits).unwrap();
    assert_eq!(result.allow, ["a/lib"]);
    assert_eq!(result.exclude, ["a/gen", "a/lib/future"]);
    assert!(result.allows("a/lib/future2"));
    assert!(!result.allows_subtree("a/lib"));
    assert!(result.allows_subtree("a/lib/new"));
    for path in [
        "a/lib/future/x",
        "a/libx",
        "a/gen/x",
        "b",
        "c",
        "a/lib/../future",
        "a/lib/.git/x",
        "a/lib//x",
    ] {
        assert!(!result.allows(path), "{path}");
    }
    assert_eq!(
        child
            .effective_scope(WriteLimits {
                plan: Some(&["a/gen".into()]),
                ..limits
            })
            .unwrap_err()
            .code(),
        "empty_write_scope"
    );
}

#[test]
fn amendments_preserve_prior_exclusions_and_never_widen_disjoint_scopes() {
    let mut input = single();
    input["write_scope"] = json!({"mode":"restricted","allow":["a"],"exclude":["a/b/old"]});
    let old = one(&input).write_scope;
    let change = WorkKind::Change;
    assert_eq!(old.narrow(&WriteScope::default(), change).unwrap(), old);
    input["write_scope"] = json!({"mode":"restricted","allow":["a/b","x"],"exclude":["a/b/new"]});
    let scoped = old.narrow(&one(&input).write_scope, change).unwrap();
    assert_eq!(scoped.allow, ["a/b"]);
    assert_eq!(scoped.exclude, ["a/b/new", "a/b/old"]);
    for path in ["a/c", "a/b/old", "a/b/new"] {
        input["write_scope"] = json!({"mode":"restricted","allow":[path]});
        assert_eq!(
            scoped
                .narrow(&one(&input).write_scope, change)
                .unwrap_err()
                .code(),
            "empty_write_scope"
        );
    }
}

#[test]
fn malformed_one_item_scope_is_never_erased_by_a_wider_root() {
    let batch = json!({"action":"create","items":[
        {"outcome":"r1","work_kind":"change","write_scope":{"mode":"restricted","allow":[".","a/../x"]}},
        {"outcome":"r2","work_kind":"change","write_scope":{"mode":"restricted","allow":[]}},
        {"outcome":"r3","work_kind":"change","write_scope":{"mode":"restricted","exclude":["a"]}}
    ]});
    let items = decode_create(&batch, Entry::Bound("p1"), true).unwrap();
    assert_eq!(
        items[0].effective_scope(unrestricted()).unwrap_err().code(),
        "invalid_write_paths"
    );
    assert_eq!(
        items[1].effective_scope(unrestricted()).unwrap_err().code(),
        "missing_write_scope"
    );
    let third = items[2].effective_scope(unrestricted()).unwrap();
    assert!(third.allows("a1"));
    assert!(!third.allows("a/new"));
    assert!(!third.allows_subtree("."));
}
