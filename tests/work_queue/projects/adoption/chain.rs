//! Store protocol only. The middle project actually claims work with a
//! required input, submits a revision, signs off and approves it for reuse.
//! Leave committed notifications unread until after the attempted sign-off.
use super::*;

fn opaque() -> String {
    mint_random_hex(12).unwrap()
}

fn contract() -> Value {
    json!({"kind":"contract","title":opaque(),"content":opaque(),"basis":opaque(),
        "source":opaque(),"modules":["login"],"applies_to":"v1"})
}

fn project(s: &mut Store, name: &str, owner: &str) {
    s.execute_control(ControlCommand::CreateProject {
        name: name.into(),
        location: "/unused".into(),
        hub_git_path: "/unused".into(),
    })
    .unwrap();
    write(s, name, json!({"action":"enable"}));
    seat(s, name, owner);
    write(s, name, json!({"action":"leader","agent":owner}));
    write(s, name, json!({"action":"automatic","on":true}));
}

fn export(s: &mut Store, provider: &str, link: &Value, doc: &Value, field: &str) -> Value {
    let mut receipt = write(
        s,
        provider,
        json!({"action":"relation.publish","relation":link,
        "id":doc["id"],"revision":doc["revision"],"fields":[field]}),
    );
    receipt.as_object_mut().unwrap().remove("version");
    assert_eq!(
        receipt,
        json!({"relation":link,"id":doc["id"],"revision":doc["revision"],
        "entry":{"kind":"contract","module":"login","applies_to":"v1",(field):doc["entry"][field]}})
    );
    receipt
}

struct Step {
    project: &'static str,
    instance: Value,
    order: Value,
    adoption: Value,
}

impl Step {
    fn require(s: &mut Store, project: &'static str, published: &Value, field: &str) -> Self {
        let id = write(
            s,
            project,
            json!({"action":"create","outcome":opaque(),
            "scope":opaque(),"acceptance":opaque()}),
        )["id"]
            .clone();
        let board = list(s, project);
        let index = board["orders"]
            .as_array()
            .unwrap()
            .iter()
            .position(|o| o["id"] == id)
            .unwrap();
        let order = board["orders"][index].clone();
        let mut request = binding(&board, index, &published["relation"], published);
        request["source"]["fields"] = json!([field]);
        let adoption = user(s, project, request.clone());
        let instance = board["instance"].clone();
        let review = user(
            s,
            project,
            json!({"action":"relation.input.review",
            "expected_instance":instance,"order_id":id,"id":adoption["id"]}),
        );
        assert_eq!(review["entry"], json!({(field):published["entry"][field]}));
        assert_eq!(review["source"], request["source"]);
        assert_eq!(review["step"]["recipient"]["agent_id"], order["owner"]);
        let set = json!({"action":"relation.input.set","order_id":id,"id":adoption["id"],
            "expected_instance":instance,"request_id":opaque(),"version":review["version"],
            "review_id":review["review_id"]});
        assert_eq!(user(s, project, set)["required"], true);
        Self {
            project,
            instance,
            order,
            adoption,
        }
    }

    fn submit(&self, s: &mut Store, published: &Value, knowledge: Value) -> Value {
        let job = next(s, self.order["owner"].as_str().unwrap());
        assert_eq!(job["order_id"], self.order["id"]);
        assert_eq!(job["project"], self.project);
        assert_eq!(job["dependencies"], json!([]));
        assert_eq!(job["knowledge"]["items"], json!([]));
        let links = job["knowledge"]["relations"].as_array().unwrap();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0]["id"], published["relation"]);
        assert_eq!(links[0]["from"], self.instance);
        let payload = job.to_string();
        for foreign in [
            &published["id"],
            &self.adoption["id"],
            &published["entry"]["content"],
            &published["entry"]["title"],
        ] {
            if let Some(value) = foreign.as_str() {
                assert!(!payload.contains(value));
            }
        }
        // A claim carries no projection. The authenticated Run must make
        // its own authorized read, which returns only this hop's fields.
        let read = json!({"op":"project_kb_get","relation":published["relation"],
            "id":published["id"],"revision":published["revision"]});
        assert_eq!(
            s.execute_control(query(&job, read)).unwrap().value,
            json!({"items":[published]})
        );
        let receipt = complete(
            s,
            &job,
            json!({"action":"submit","evidence":opaque(),"knowledge":knowledge}),
        );
        assert_eq!(receipt["state"], "SUBMITTED", "{receipt}");
        job["run"].clone()
    }

    fn decision(&self, s: &mut Store) -> Value {
        json!({"action":"accept","id":self.order["id"],"expected_instance":self.instance,
            "note":opaque(),"version":list(s,self.project)["version"],"request_id":opaque()})
    }

    fn input(&self, s: &mut Store, state: &str, order_state: &str) {
        let view = user(
            s,
            self.project,
            json!({"action":"relation.input.get",
            "expected_instance":self.instance,"order_id":self.order["id"]}),
        );
        assert!(view["version"].is_u64());
        assert_eq!(
            view,
            json!({"order_id":self.order["id"],"id":self.adoption["id"],
            "state":state,"order_state":order_state,"version":view["version"]})
        );
    }

    fn status(&self, s: &mut Store, state: &str, reason: Option<&str>) {
        let view = user(
            s,
            self.project,
            json!({"action":"relation.adoption.status",
            "expected_instance":self.instance,"id":self.adoption["id"]}),
        );
        assert_eq!(
            view,
            json!({"id":self.adoption["id"],"order_id":self.order["id"],
            "order_version":self.order["version"],"expires_ms":4102444800000_i64,
            "state":state,"reason":reason})
        );
    }

    fn address(&self) -> (String, String) {
        (
            self.instance.as_str().unwrap().into(),
            self.adoption["id"].as_str().unwrap().into(),
        )
    }
}

// Count committed calls from their actual ledgers. Denials and retries of
// an existing receipt must add neither a business effect nor another Run.
fn effects(db: &Connection, project: &str) -> Value {
    let mut stmt = db
        .prepare(
            "SELECT action,count(*) FROM (
            SELECT request->>'action' AS action FROM work_log
              WHERE project=?1 AND actor='0' AND request->>'action' IN (
                'accept','cancel','knowledge.seed','knowledge.approve','knowledge.flag',
                'relation.grant','relation.publish','relation.revoke','relation.input.set')
            UNION ALL SELECT v.action FROM version_operations v
              JOIN project_instances i ON i.uid=v.uid WHERE i.project=?1
            UNION ALL SELECT 'run' FROM work_runs WHERE project=?1
        ) GROUP BY action",
        )
        .unwrap();
    let mut rows = stmt.query([project]).unwrap();
    let mut counts = json!({});
    while let Some(row) = rows.next().unwrap() {
        counts[row.get::<_, String>(0).unwrap()] = json!(row.get::<_, i64>(1).unwrap());
    }
    counts
}

#[test]
fn required_input_three_projects_fence_signoff_before_wakes_and_after_restart() {
    let f = Fixture::new();
    let mut s = f.open();
    for (name, owner) in [("a", "9101"), ("b", "9102"), ("c", "9103")] {
        project(&mut s, name, owner);
    }
    let ab = grant(&mut s, "b", "a");
    let a = write(
        &mut s,
        "a",
        json!({"action":"knowledge.seed","entry":contract()}),
    );
    let first = export(&mut s, "a", &ab, &a, "content");
    let middle = Step::require(&mut s, "b", &first, "content");
    let run = middle.submit(&mut s, &first, json!([{"entry":contract()}]));
    let sign = middle.decision(&mut s);
    user(&mut s, "b", sign);
    let pending = user(
        &mut s,
        "b",
        json!({"action":"knowledge.search","state":"PENDING"}),
    );
    let item = &pending["items"][0];
    assert_eq!(item["origin"]["run"], run);
    assert_eq!(item["origin"]["order"], middle.order["id"]);
    assert_eq!(item["origin"]["delivery"], true);
    let b = write(
        &mut s,
        "b",
        json!({"action":"knowledge.approve","id":item["id"],
        "revision":item["revision"],"note":opaque()}),
    );
    let bc = grant(&mut s, "c", "b");
    let second = export(&mut s, "b", &bc, &b, "title");
    let last = Step::require(&mut s, "c", &second, "title");
    last.submit(&mut s, &second, json!([]));
    // The control uses the same relation and consumer but a different
    // revision without the dependency on A.
    let other = write(
        &mut s,
        "b",
        json!({"action":"knowledge.seed","entry":contract()}),
    );
    let independent = export(&mut s, "b", &bc, &other, "content");
    let control = Step::require(&mut s, "c", &independent, "content");
    control.submit(&mut s, &independent, json!([]));
    let sibling = Step::require(&mut s, "c", &second, "title");
    let c = list(&mut s, "c");
    let index = c["orders"]
        .as_array()
        .unwrap()
        .iter()
        .position(|o| o["id"] == sibling.order["id"])
        .unwrap();
    let inspect = preview(&c, index, &bc, &b, json!(["title"]));
    assert_eq!(
        user(&mut s, "c", inspect.clone())["entry"],
        json!({"title":b["entry"]["title"]})
    );
    let read = check(&c, &sibling.adoption);
    assert_eq!(
        user(&mut s, "c", read.clone())["entry"],
        json!({"title":b["entry"]["title"]})
    );
    refused(
        &mut s,
        "c",
        check(&c, &middle.adoption),
        "publication_unavailable",
    );
    refused(&mut s, "c", catalog(&c, &ab), "publication_unavailable");
    refused(
        &mut s,
        "c",
        json!({"action":"knowledge.get","relation":ab,"id":a["id"]}),
        "relation_not_authorized",
    );
    let source = list(&mut s, "a");
    refused(
        &mut s,
        "a",
        catalog(&source, &bc),
        "publication_unavailable",
    );
    refused(
        &mut s,
        "a",
        check(&source, &last.adoption),
        "publication_unavailable",
    );
    let accept = last.decision(&mut s);
    middle.input(&mut s, "active", "ACCEPTED");
    last.input(&mut s, "active", "SUBMITTED");

    let wakes = s.observe_home().unwrap();
    let revoke = json!({"action":"relation.revoke","id":ab,"expected_instance":middle.instance,
        "request_id":opaque(),"version":list(&mut s,"b")["version"]});
    let revoked = user(&mut s, "b", revoke.clone());
    // No refresh, review, notification delivery or explicit rejection by B.
    refused(&mut s, "c", accept.clone(), "required_input_review");
    refused(&mut s, "c", read, "publication_unavailable");
    refused(&mut s, "c", inspect, "publication_unavailable");
    assert!(internal(&mut s, W::Next).is_null());
    middle.input(&mut s, "requires_review", "ACCEPTED");
    last.input(&mut s, "requires_review", "SUBMITTED");
    sibling.input(&mut s, "requires_review", "READY");
    control.input(&mut s, "active", "SUBMITTED");
    middle.status(&mut s, "needs_review", Some("relation_revoked"));
    last.status(&mut s, "recorded", None);
    assert_eq!(
        wakes.take_adoption_wakes(&s).unwrap(),
        vec![middle.address()]
    );
    assert_eq!(
        f.db()
            .query_row(
                "SELECT count(*) FROM project_exports WHERE link=?",
                [ab.as_str().unwrap()],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
        0
    );
    drop(s);
    let mut s = f.open();
    let wakes = s.observe_home().unwrap();
    refused(&mut s, "c", accept, "required_input_review");
    assert_eq!(user(&mut s, "b", revoke), revoked);
    assert!(wakes.take_adoption_wakes(&s).unwrap().is_empty());

    let get = json!({"action":"knowledge.get","relation":bc,"id":b["id"],"revision":b["revision"]});
    assert_eq!(user(&mut s, "c", get)["items"], json!([]));
    let mut sources = catalog(&c, &bc);
    sources["limit"] = json!(1);
    let page = user(&mut s, "c", sources);
    assert!(page.get("next_offset").is_none());
    assert_eq!(
        page["items"],
        json!([{"id":other["id"],"revision":other["revision"],"fields":["content"]}])
    );
    // C cancels just the sibling and retires its own reference. Only B's
    // explicit local review can permanently invalidate the remaining use.
    let closed = write(
        &mut s,
        "c",
        json!({"action":"cancel","id":sibling.order["id"]}),
    );
    let cancel = json!({"action":"relation.adoption.cancel","expected_instance":sibling.instance,
        "id":sibling.adoption["id"],"version":closed["version"],"request_id":opaque()});
    let cancelled = user(&mut s, "c", cancel.clone());
    assert_eq!(user(&mut s, "c", cancel), cancelled);
    assert_eq!(
        wakes.take_adoption_wakes(&s).unwrap(),
        vec![sibling.address()]
    );
    sibling.input(&mut s, "requires_review", "CANCELLED");
    last.status(&mut s, "recorded", None);
    let accept = last.decision(&mut s);
    let flag = json!({"action":"knowledge.flag","id":b["id"],"revision":b["revision"],
        "expected_instance":middle.instance,"note":opaque(),"request_id":opaque(),"version":revoked["version"]});
    let flagged = user(&mut s, "b", flag.clone());
    refused(&mut s, "c", accept, "required_input_review");
    assert_eq!(wakes.take_adoption_wakes(&s).unwrap(), vec![last.address()]);
    assert_eq!(user(&mut s, "b", flag), flagged);
    assert!(wakes.take_adoption_wakes(&s).unwrap().is_empty());
    last.status(&mut s, "needs_review", Some("revision_inactive"));
    sibling.status(&mut s, "cancelled", None);
    control.status(&mut s, "recorded", None);
    let accept = control.decision(&mut s);
    user(&mut s, "c", accept);
    control.input(&mut s, "active", "ACCEPTED");
    assert!(internal(&mut s, W::Next).is_null());

    let db = f.db();
    assert_eq!(
        effects(&db, "a"),
        json!({"knowledge.seed":1,"relation.publish":1})
    );
    assert_eq!(
        effects(&db, "b"),
        json!({"relation.grant":1,"relation.adoption.bind":1,
        "relation.input.set":1,"run":1,"accept":1,"knowledge.approve":1,"knowledge.seed":1,
        "relation.publish":2,"relation.revoke":1,"knowledge.flag":1})
    );
    assert_eq!(
        effects(&db, "c"),
        json!({"relation.grant":1,"relation.adoption.bind":3,
        "relation.input.set":3,"run":2,"cancel":1,"relation.adoption.cancel":1,"accept":1})
    );
}
