use super::*;

fn fixture() -> Store {
    let mut s = store();
    team(&mut s, "provider");
    s.execute_control(ControlCommand::CreateProject {
        name: "caller".into(),
        location: "/unused".into(),
        hub_git_path: "/unused".into(),
    })
    .unwrap();
    write(&mut s, "caller", json!({"action":"enable"}));
    s
}

fn write(s: &mut Store, project: &str, mut args: Value) -> Value {
    let p = Store::query_project(&s.db, project).unwrap().unwrap();
    args["version"] = json!(Board::load(&s.db, &p).unwrap().version);
    args["request_id"] = json!(mint_random_hex(8).unwrap());
    s.work_control(WorkCommand::User {
        project: project.into(),
        request: args,
    })
    .unwrap()
    .value
}

fn pending(s: &Store, args: Value) -> Value {
    let ticket = tool_request(
        &s.db,
        &mint_random_hex(8).unwrap(),
        "chat_governance",
        &args,
    );
    assert_eq!(ticket["state"], "waiting", "{ticket}");
    let r = requests::get(&s.db, ticket["request"].as_str().unwrap()).unwrap();
    assert_eq!(r["kind"], "plan");
    assert_eq!(r["audience"], "human:0");
    r
}

fn decide(s: &mut Store, r: &Value, choice: &str) -> Value {
    let req =
        json!({"action":"personal.decide","id":r["id"],"revision":r["revision"],"decision":choice});
    let response = requests::decide(&s.db, &req).unwrap();
    if response["state"] != "executing" {
        return response;
    }
    let tx = s.db.transaction().unwrap();
    let out = requests::plans::perform(&tx, &json!({"id":r["id"],"resume":false}), 16).unwrap();
    tx.commit().unwrap();
    out.value
}

fn approve(s: &mut Store, args: Value) -> Value {
    let r = pending(s, args);
    let receipt = decide(s, &r, "approve");
    assert_eq!(receipt["state"], "done", "{receipt}");
    let replay = decide(s, &r, "approve");
    assert_eq!(replay["replay"], true);
    assert_eq!(receipt["result"], replay["result"]);
    receipt["result"].clone()
}

fn lookup(s: &mut Store, args: Value) -> Value {
    let key = mint_random_hex(8).unwrap();
    let ticket = tool_request(&s.db, &key, "chat_lookup", &args);
    let r = requests::get(&s.db, ticket["request"].as_str().unwrap()).unwrap();
    assert_eq!(r["kind"], "permission");
    assert_eq!(r["session_allowed"], false);
    assert_eq!(r["max_items"], 6);
    for k in ["object_id", "relation", "knowledge_state", "query"] {
        assert_eq!(r["read_filters"][k], args[k]);
    }
    assert_eq!(decide(s, &r, "once")["state"], "allowed_once");
    let t = launch(&s.db, &key).unwrap();
    finish(&s.db, &json!({"request_id":key,"answer":"checked"})).unwrap();
    t["continuation"].clone()
}

fn grant_args() -> Value {
    json!({"action":"relation_grant","project":"caller","provider":"provider","module":"gateway",
        "applies_to":"v1","permissions":["report","receipt","contract"],"expires_ms":now_ms()+600_000})
}

fn report_args(link: &Value) -> Value {
    json!({"action":"issue_report","project":"caller","relation":link,"category":"contract",
        "expected":"OK","actual":"redacted-after-revoke","impact":"blocked","reproduce":"send request"})
}

#[test]
fn e6_scope_authorize_revoke_and_receipt() {
    let mut s = fixture();
    let args = grant_args();
    let r = pending(&s, args.clone());
    let uid = knowledge::uid(&s.db, "caller").unwrap();
    assert!(relation::list(&s.db, &uid).unwrap().is_empty());
    assert_eq!(decide(&mut s, &r, "deny")["state"], "denied");
    assert!(relation::list(&s.db, &uid).unwrap().is_empty());
    let second = pending(&s, args);
    write(
        &mut s,
        "provider",
        json!({"action":"priority","priority":3}),
    );
    let replaced = decide(&mut s, &second, "approve");
    assert_eq!(replaced["state"], "replaced");
    assert!(relation::list(&s.db, &uid).unwrap().is_empty());
    let revised = requests::get(&s.db, replaced["replacement"].as_str().unwrap()).unwrap();
    let grant = decide(&mut s, &revised, "approve");
    let link = &grant["result"]["object_id"];
    assert!(link.is_string(), "{grant}");
    assert_eq!(
        lookup(&mut s, json!({"view":"relations","project":"provider"}))["items"][0]["id"],
        *link
    );
    let report = approve(&mut s, report_args(link));
    let id = &report["object_id"];
    assert_eq!(
        lookup(&mut s, json!({"view":"issues","project":"provider"}))["items"][0]["id"],
        *id
    );
    let args =
        json!({"action":"issue_authorize","project":"provider","id":id,"round":1,"serial":1});
    let r = pending(&s, args.clone());
    assert_eq!(issue::list(&s.db, &uid).unwrap()[0]["state"], "REPORTED");
    let result = decide(&mut s, &r, "approve");
    assert_eq!(result["result"]["status"], "FIXING", "{result}");
    assert!(result["result"]["repair_goal"].is_string());
    let history = lookup(
        &mut s,
        json!({"view":"issue_history","project":"caller","object_id":id}),
    );
    assert_eq!(history["items"][1]["issue"]["serial"], 2);
    assert!(!history.to_string().contains("repair"));
    let other = approve(&mut s, report_args(link));
    let mut next = args;
    next["id"] = other["object_id"].clone();
    let stale = pending(&s, next);
    write(
        &mut s,
        "caller",
        json!({"action":"relation.revoke","id":link}),
    );
    let rejected = decide(&mut s, &stale, "approve");
    assert_eq!(rejected["state"], "obsolete", "{rejected}");
    assert!(!rejected.to_string().contains("redacted-after-revoke"));
    let projection = lookup(&mut s, json!({"view":"issues","project":"provider"}));
    assert_eq!(projection["items"][0]["state"], "MANUAL");
    assert!(!projection.to_string().contains("redacted-after-revoke"));
    let drift =
        requests::plans::live_receipt_drift_by_id(&s.db, grant["id"].as_str().unwrap()).unwrap();
    assert!(drift.to_string().contains("relation_revoked_or_expired"));
    let local = approve(
        &mut s,
        json!({"project":"caller","action":"issue_risk","id":id,"round":1,"serial":2,"note":"accept locally"}),
    );
    assert_eq!(local["status"], "RISK_ACCEPTED");
    assert!(!local.to_string().contains("redacted-after-revoke"));
}

#[test]
fn e6_knowledge_requires_active_export_and_rechecks_revision() {
    let mut s = fixture();
    let grant = approve(&mut s, grant_args());
    let link = &grant["object_id"];
    let doc = approve(
        &mut s,
        json!({"project":"provider","action":"kb_seed",
        "entry":{"kind":"contract","title":"Public gateway","content":"only exported on request","basis":"Internal only",
        "modules":["gateway"],"applies_to":"v1"}}),
    );
    let id = &doc["object_id"];
    assert_eq!(doc["status"], "ACTIVE");
    let publish = json!({"project":"provider","action":"relation_publish","id":id,"relation":link,"revision":1,"fields":["title"]});
    let pending_publish = pending(&s, publish.clone());
    let exports = json!({"view":"project_knowledge","project":"caller","relation":link});
    assert_eq!(lookup(&mut s, exports.clone())["items"], json!([]));
    assert_eq!(
        decide(&mut s, &pending_publish, "approve")["result"]["status"],
        "PUBLISHED"
    );
    let page = lookup(&mut s, exports.clone());
    assert_eq!(page["items"][0]["entry"]["title"], "Public gateway");
    assert!(!page.to_string().contains("Internal only"));
    assert!(!page.to_string().contains("only exported on request"));
    let stale = pending(
        &s,
        json!({"project":"provider","action":"kb_flag","id":id,"revision":1,"note":"verify"}),
    );
    write(
        &mut s,
        "provider",
        json!({"action":"knowledge.archive","id":id,"revision":1,"note":"old"}),
    );
    assert_eq!(decide(&mut s, &stale, "approve")["state"], "obsolete");
    assert_eq!(lookup(&mut s, exports)["items"], json!([]));
    let archived = lookup(
        &mut s,
        json!({"view":"project_knowledge","project":"provider","knowledge_state":"ARCHIVED"}),
    );
    assert_eq!(archived["items"][0]["id"], *id);
}

#[test]
fn e6_publication_review_lists_all_fields_and_lost_contract_exports() {
    let mut s = fixture();
    let uid = knowledge::uid(&s.db, "provider").unwrap();
    let grant = approve(&mut s, grant_args());
    let link = &grant["object_id"];
    let mut entry = json!({"kind":"contract","title":"Gateway","modules":["gateway"],
        "applies_to":"v1","content":"first edition","basis":"project evidence"});
    let first = approve(
        &mut s,
        json!({"project":"provider","action":"kb_seed","entry":entry}),
    );
    let id = &first["object_id"];
    approve(
        &mut s,
        json!({"project":"provider","action":"relation_publish","id":id,
        "relation":link,"revision":1,"fields":["title"]}),
    );
    let exports =
        json!({"view":"project_knowledge","project":"caller","relation":link,"query":"Gateway"});
    let change =
        json!({"id":id,"revision":1,"from":"ACTIVE","to":"NEEDS_REVIEW","exports_unavailable":1});
    entry["applies_to"] = json!("v2");
    entry["paths"] = json!(["src/lib.rs"]);
    entry["source"] = json!("colleague review");
    entry["alternatives"] = json!("other options");
    let seed = pending(
        &s,
        json!({"project":"provider","action":"kb_seed","entry":entry}),
    );
    assert_eq!(seed["effect"]["publication_changes"], json!([change]));
    decide(&mut s, &seed, "deny");
    let revised = pending(
        &s,
        json!({"project":"provider","action":"kb_seed","entry":entry,
        "id":id,"base":1}),
    );
    assert_eq!(
        revised["effect"]["publication_changes"],
        json!([{
            "id":id,"revision":1,"from":"ACTIVE","to":"SUPERSEDED","exports_unavailable":1
        }])
    );
    decide(&mut s, &revised, "deny");
    let doc = json!({"id":"K-candidate","revision":1,"base":0,"state":"PENDING",
        "author":"8382","entry":entry});
    s.db.execute("INSERT INTO project_knowledge(uid,id,revision,state,author,doc) VALUES(?1,'K-candidate',1,'PENDING','8382',?2)",
        params![uid,doc.to_string()]).unwrap();
    let r = pending(
        &s,
        json!({"project":"provider","action":"kb_approve","id":"K-candidate",
        "revision":1,"note":"approved"}),
    );
    for (k, v) in entry.as_object().unwrap() {
        assert_eq!(r["effect"]["review"][k], *v);
    }
    assert_eq!(r["effect"]["publication_changes"], json!([change]));
    assert_eq!(lookup(&mut s, exports.clone())["items"][0]["id"], *id);
    let receipt = decide(&mut s, &r, "approve");
    assert_eq!(receipt["result"]["status"], "ACTIVE");
    assert!(!receipt.to_string().contains("colleague review"));
    assert_eq!(lookup(&mut s, exports)["items"], json!([]));
    let page = lookup(
        &mut s,
        json!({"view":"project_knowledge","project":"provider","object_id":id}),
    );
    assert_eq!(page["items"][0]["state"], "NEEDS_REVIEW");
}

#[test]
fn e6_pending_review_rejects_unaccepted_evidence_and_forged_approval() {
    let mut s = fixture();
    let uid = knowledge::uid(&s.db, "provider").unwrap();
    for (id, delivery) in [
        ("K-pending", false),
        ("K-not-accepted", true),
        ("K-private", false),
    ] {
        let mut body = json!({"id":id,"revision":1,"base":0,"state":"PENDING","author":"8382",
            "entry":{"title":"Review me","kind":"lesson","content":"entry","basis":"tests"},
            "origin":{"delivery":delivery,"order":"WO-missing","run":"unaccepted"}});
        if id == "K-private" {
            body["entry"]["source"] = json!("/unused/private-source");
        }
        s.db.execute("INSERT INTO project_knowledge(uid,id,revision,state,author,doc) VALUES(?1,?2,1,'PENDING','8382',?3)",
            params![uid,id,body.to_string()]).unwrap();
    }
    let args = json!({"project":"provider","action":"kb_approve","id":"K-pending","revision":1,"note":"verified"});
    let r = pending(&s, args.clone());
    let forged = json!({"action":"personal.decide","decision":"approve","id":r["id"],"revision":1,"_device":"forged"});
    assert!(requests::decide(&s.db, &forged).is_err());
    assert_eq!(decide(&mut s, &r, "approve")["result"]["status"], "ACTIVE");
    let turn = "e6-evidence";
    begin(&s.db, &message(&s.db, turn)).unwrap();
    launch(&s.db, turn).unwrap();
    let mut request = json!({"request_id":turn,"actor":secretary_id(&s.db).unwrap(),"tool":"chat_governance","args":args});
    request["args"]["id"] = json!("K-private");
    assert_eq!(
        requests::tool(&s.db, &request).unwrap_err().code(),
        "private_field"
    );
    request["args"]["id"] = json!("K-not-accepted");
    assert_eq!(
        requests::tool(&s.db, &request).unwrap_err().code(),
        "unaccepted_knowledge_evidence"
    );
    request["args"]["actor"] = json!("0");
    assert_eq!(
        requests::tool(&s.db, &request).unwrap_err().code(),
        "invalid_governance_argument"
    );
    request["args"] = json!({"action":"knowledge.submit","project":"provider"});
    assert_eq!(
        requests::tool(&s.db, &request).unwrap_err().code(),
        "unknown_governance_action"
    );
    finish(&s.db, &json!({"request_id":turn,"answer":"refused"})).unwrap();
    let returned = approve(
        &mut s,
        json!({"project":"provider","action":"kb_return","id":"K-not-accepted","revision":1,"note":"needs accepted work"}),
    );
    assert_eq!(returned["status"], "DRAFT");
}

// Each manual mutation runs against the same database, in a transaction
// rolled back before the independently submitted chat request. Never use the
// proposal's generated command or its expected state as the manual input.
fn paired(s: &mut Store, manual: &str, args: Value, expected: &str) -> Value {
    let project = args["project"].as_str().unwrap();
    let p = Store::query_project(&s.db, project).unwrap().unwrap();
    let version = Board::load(&s.db, &p).unwrap().version;
    let mut cmd = args.clone();
    cmd.as_object_mut().unwrap().remove("project");
    cmd["action"] = json!(manual);
    cmd["version"] = json!(version);
    cmd["request_id"] = json!(mint_random_hex(8).unwrap());
    let tx = s.db.transaction().unwrap();
    let truth = Store::work_tx(&tx, project, "0", &cmd, None).unwrap().value;
    let changed = Board::load(&tx, &p).unwrap().version;
    tx.rollback().unwrap();
    assert_eq!(Board::load(&s.db, &p).unwrap().version, version);
    let denied = pending(s, args.clone());
    assert_eq!(denied["effect"]["target"]["project"], project);
    assert_eq!(
        super::action_matrix::check_pending(&mut s.db, &denied),
        "review"
    );
    assert_eq!(decide(s, &denied, "deny")["state"], "denied");
    assert_eq!(Board::load(&s.db, &p).unwrap().version, version);
    let result = approve(s, args.clone());
    assert_eq!(result["project"], project);
    assert_eq!(result["action"], args["action"]);
    assert_eq!(result["status"], expected, "{manual}");
    assert_eq!(Board::load(&s.db, &p).unwrap().version, changed);
    if truth["state"].is_string() {
        assert_eq!(truth["state"], expected);
    }
    for k in ["version", "revision", "round", "serial", "indexed"] {
        assert_eq!(result[k], truth[k], "{manual}.{k}");
    }
    if truth["id"].is_string() && truth["id"] == args["id"] {
        assert_eq!(result["object_id"], truth["id"]);
    }
    result
}

#[test]
fn v12_issue_transitions_compare_independent_user_zero_commands() {
    let mut s = fixture();
    let grant = paired(&mut s, "relation.grant", grant_args(), "ACTIVE");
    let link = &grant["object_id"];
    let args = report_args(link);
    let report = paired(&mut s, "issue.report", args, "REPORTED");
    let id = &report["object_id"];
    let mut issue = json!({"project":"provider","id":id,"round":1,"serial":report["serial"],
        "action":"issue_triage","note":"gateway failure"});
    let triaged = paired(&mut s, "issue.triage", issue.clone(), "INVESTIGATING");
    issue["serial"] = triaged["serial"].clone();
    issue["action"] = json!("issue_dispute");
    let disputed = paired(&mut s, "issue.dispute", issue.clone(), "DISPUTED");
    let auth = paired(
        &mut s,
        "issue.authorize",
        json!({"action":"issue_authorize",
        "project":"provider","id":id,"round":1,"serial":disputed["serial"]}),
        "FIXING",
    );
    assert_eq!(auth["round"], 2);
    let uid = knowledge::uid(&s.db, "provider").unwrap();
    let current = issue::load(&s.db, id.as_str().unwrap(), &uid).unwrap();
    assert_eq!(auth["repair_goal"], current["repair"]);
    let second = paired(&mut s, "issue.report", report_args(link), "REPORTED");
    let bound = paired(
        &mut s,
        "issue.bind",
        json!({"action":"issue_bind","project":"provider",
        "id":second["object_id"],"serial":1,"round":1,"goal":current["repair"]}),
        "FIXING",
    );
    assert_eq!(
        issue::load(&s.db, second["object_id"].as_str().unwrap(), &uid).unwrap()["repair"],
        current["repair"]
    );
    let cancelled = paired(
        &mut s,
        "issue.cancel",
        json!({"action":"issue_cancel","project":"caller",
        "id":second["object_id"],"serial":bound["serial"],"round":1,"note":"obsolete"}),
        "CANCELLED",
    );
    assert_eq!(cancelled["object_id"], second["object_id"]);
    paired(
        &mut s,
        "relation.revoke",
        json!({"action":"relation_revoke","project":"caller","id":link}),
        "REVOKED",
    );
    let manual = issue::load(&s.db, id.as_str().unwrap(), &uid).unwrap();
    paired(
        &mut s,
        "issue.risk",
        json!({"action":"issue_risk","project":"caller","id":id,
        "serial":manual["serial"],"round":manual["round"],"note":"local disposition"}),
        "RISK_ACCEPTED",
    );
}

#[test]
fn v12_knowledge_compares_independent_user_zero_commands() {
    let mut s = fixture();
    let uid = knowledge::uid(&s.db, "provider").unwrap();
    let link = approve(&mut s, grant_args());
    let seed = paired(
        &mut s,
        "knowledge.seed",
        json!({"action":"kb_seed","project":"provider",
        "entry":{"title":"Gateway","kind":"contract","modules":["gateway"],"applies_to":"v1",
        "basis":"private note","content":"internal explanation"}}),
        "ACTIVE",
    );
    let id = &seed["object_id"];
    paired(
        &mut s,
        "relation.publish",
        json!({"action":"relation_publish","project":"provider",
        "relation":link["object_id"],"id":id,"revision":1,"fields":["title"]}),
        "PUBLISHED",
    );
    let export =
        json!({"view":"project_knowledge","project":"caller","relation":link["object_id"]});
    let page = lookup(&mut s, export.clone());
    assert_eq!(page["items"][0]["entry"]["title"], "Gateway");
    assert!(!page.to_string().contains("private note"));
    paired(
        &mut s,
        "knowledge.reindex",
        json!({"action":"kb_reindex","project":"provider"}),
        "REINDEXED",
    );
    for (op, state) in [("flag", "NEEDS_REVIEW"), ("archive", "ARCHIVED")] {
        paired(
            &mut s,
            &format!("knowledge.{op}"),
            json!({"action":format!("kb_{op}"),
            "project":"provider","id":id,"revision":1,"note":"check"}),
            state,
        );
        assert_eq!(lookup(&mut s, export.clone())["items"], json!([]));
    }
    for (op, state) in [("approve", "ACTIVE"), ("return", "DRAFT")] {
        let draft = format!("K-{op}");
        let body = json!({"id":draft,"revision":1,"base":0,"state":"PENDING","author":"8382",
            "entry":{"title":draft,"kind":"lesson","content":"entry","basis":"tests"},
            "origin":{"delivery":false}});
        s.db.execute("INSERT INTO project_knowledge(uid,id,revision,state,author,doc) VALUES(?1,?2,1,'PENDING','8382',?3)",
            params![uid,draft,body.to_string()]).unwrap();
        paired(
            &mut s,
            &format!("knowledge.{op}"),
            json!({"action":format!("kb_{op}"),
            "project":"provider","id":draft,"revision":1,"note":"review"}),
            state,
        );
    }
}

// Supply accepted fixture evidence to exercise governance transitions only.
// Execution and independent verification of a real snapshot run separately.
#[test]
fn v12_compare_issue_handoff_verification_and_both_review_outcomes() {
    for passed in [true, false] {
        let mut s = fixture();
        for agent in ["8381", "8382"] {
            write(
                &mut s,
                "caller",
                json!({"action":"join","agent":agent,"harness":"codex"}),
            );
        }
        write(&mut s, "caller", json!({"action":"leader","agent":"8381"}));
        let root = write(
            &mut s,
            "caller",
            json!({"action":"create","scope":"login","outcome":"Test","acceptance":"OK"}),
        );
        let child = write(
            &mut s,
            "caller",
            json!({"action":"create","scope":"login","outcome":"Run test","acceptance":"OK",
            "parent":root["id"],"owner":"8382"}),
        );
        let grant = approve(&mut s, grant_args());
        let id = approve(&mut s, report_args(&grant["object_id"]))["object_id"].clone();
        let auth = approve(
            &mut s,
            json!({"action":"issue_authorize","project":"provider","id":id,"serial":1,"round":1}),
        );
        let p = Store::query_project(&s.db, "provider").unwrap().unwrap();
        let mut b = Board::load(&s.db, &p).unwrap();
        let i = b.index(auth["repair_goal"].as_str().unwrap()).unwrap();
        b.orders[i].state = "ACCEPTED".into();
        b.save(&s.db, "provider").unwrap();
        let delivered = paired(
            &mut s,
            "issue.deliver",
            json!({"action":"issue_deliver","project":"provider",
            "id":id,"serial":auth["serial"],"round":1,"release":"1.1","digest":"release-1","tests":"fixture"}),
            "AWAITING_VERSION",
        );
        let verified = paired(
            &mut s,
            "issue.verify",
            json!({"action":"issue_verify","project":"caller",
            "id":id,"serial":delivered["serial"],"round":1,"release":"1.1","digest":"release-1",
            "order":child["id"],"environment":"lab"}),
            "VERIFYING",
        );
        let p = Store::query_project(&s.db, "caller").unwrap().unwrap();
        let mut b = Board::load(&s.db, &p).unwrap();
        let i = b.index(child["id"].as_str().unwrap()).unwrap();
        let order = &mut b.orders[i];
        assert_eq!(order.verifying.as_ref().unwrap()["issue"], id);
        order.state = "ACCEPTED".into();
        order.delivery_run = Some("fixture".into());
        order.result = Some("lab observations".into());
        order.observed = json!({"version":"1.1","digest":"release-1","passed":passed});
        let result = json!({"action":"submit","observed":order.observed,"evidence":order.result});
        s.db.execute(
            "INSERT INTO work_runs(id,project,owner,order_id,started_ms,result,ended_ms)
                VALUES('fixture','caller','8382',?,0,?,1)",
            params![order.id, result.to_string()],
        )
        .unwrap();
        b.save(&s.db, "caller").unwrap();
        let (op, state) = if passed {
            ("resolve", "RESOLVED")
        } else {
            ("reopen", "REOPENED")
        };
        let done = paired(
            &mut s,
            &format!("issue.{op}"),
            json!({"action":format!("issue_{op}"),
            "project":"caller","id":id,"serial":verified["serial"],"round":1,"note":"checked"}),
            state,
        );
        assert_eq!(done["round"], if passed { 1 } else { 2 });
    }
}

#[test]
fn repair_goal_adds_reviewed_checks_only_to_the_provider_order() {
    let mut s = fixture();
    let grant = approve(&mut s, grant_args());
    let report = report_args(&grant["object_id"]);
    let issue = approve(&mut s, report.clone());
    let extra = mint_random_hex(16).unwrap();
    let args = json!({"action":"issue_authorize","project":"provider","id":issue["object_id"],
        "round":1,"serial":1,"additional_acceptance":extra});
    let r = pending(&s, args.clone());
    assert_eq!(r["effect"]["input"]["additional_acceptance"], extra);
    assert_eq!(r["effect"]["review"]["expected"], report["expected"]);
    assert_eq!(decide(&mut s, &r, "deny")["state"], "denied");
    let project = Store::query_project(&s.db, "provider").unwrap().unwrap();
    let mut board = Board::load(&s.db, &project).unwrap();
    assert!(board.orders.is_empty());
    let mut input = r["effect"]["input"].clone();
    let manager = issue::edit(&s.db, &project, &mut board, "manager:8", &input, None).unwrap_err();
    assert_eq!(manager.code(), "requires_user");
    input["additional_acceptance"] = json!("a".repeat(4096));
    let oversized = issue::edit(&s.db, &project, &mut board, "0", &input, None).unwrap_err();
    assert_eq!(oversized.code(), "invalid_acceptance");
    assert!(board.orders.is_empty());
    let result = approve(&mut s, args);
    let b = Board::load(&s.db, &project).unwrap();
    assert_eq!(b.orders.len(), 1);
    assert_eq!(b.orders[0].id, result["repair_goal"]);
    assert_eq!(b.orders[0].acceptance, format!("OK\n{extra}"));
    let history = lookup(
        &mut s,
        json!({"view":"issue_history","project":"caller",
        "object_id":issue["object_id"]}),
    );
    assert!(!history.to_string().contains(&extra));
}

#[test]
fn issue_knowledge_permission_does_not_authorize_reporting() {
    let mut s = fixture();
    let mut grant = grant_args();
    grant["permissions"] = json!(["contract", "issue", "receipt"]);
    let link = approve(&mut s, grant);
    let turn = "issue-knowledge";
    begin(&s.db, &message(&s.db, turn)).unwrap();
    launch(&s.db, turn).unwrap();
    let req = json!({"request_id":turn,"actor":secretary_id(&s.db).unwrap(),"tool":"chat_governance","args":report_args(&link["object_id"])});
    assert_eq!(
        requests::tool(&s.db, &req).unwrap_err().code(),
        "outside_relation"
    );
    let reports: i64 =
        s.db.query_row("SELECT count(*) FROM project_issues", [], |r| r.get(0))
            .unwrap();
    assert_eq!(reports, 0);
}
