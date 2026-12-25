//! The user approves exact targets and a frozen roster. The host proposes
//! content and names, never grants itself authority or schedules execution.
use super::*;

fn resolve(
    items: &[Value],
    selector: Option<&str>,
    title: &str,
) -> Result<std::result::Result<Value, Preview>> {
    let mut matches = Vec::new();
    for v in items {
        if let Some(s) = selector {
            if v["id"] == s {
                return Ok(Ok(v.clone()));
            }
            if !people::fold(field(v, title)?).contains(&people::fold(s)) {
                continue;
            }
        }
        matches.push(v)
    }
    match &matches[..] {
        [only] => Ok(Ok((*only).clone())),
        [] => Ok(Err(Preview::Unavailable("no_matching_meeting_or_goal"))),
        _ => Ok(Err(clarify(
            "Which item? · 请选择议题或目标",
            matches
                .iter()
                .map(|v| {
                    format!(
                        "{} · {}",
                        v[title]
                            .as_str()
                            .unwrap_or_default()
                            .chars()
                            .take(96)
                            .collect::<String>(),
                        v["id"].as_str().unwrap_or_default()
                    )
                })
                .collect(),
        )?)),
    }
}

fn names(input: &Value, k: &str) -> Result<Vec<String>> {
    serde_json::from_value(input[k].clone())
        .map_err(|_| Error::Request("invalid_meeting_list".into()))
}

fn question(a: &Value, input: &mut Value) -> Result<()> {
    for k in ["question", "impact"] {
        input[k] = json!(field(a, k)?);
    }
    input["options"] = a.get("options").cloned().unwrap_or(json!([]));
    Ok(())
}

fn orders(board: &Board, parent: Option<&str>) -> Vec<Value> {
    board
        .orders
        .iter()
        .filter(|o| {
            o.parent.as_deref() == parent
                && !matches!(o.state.as_str(), "ACCEPTED" | "CANCELLED" | "SUBMITTED")
        })
        .map(|o| json!({"id":o.id,"title":o.outcome}))
        .collect()
}

pub(super) fn preview(call: &Call<'_>, env: &Value) -> Result<Preview> {
    let db = call.db;
    let a = call.args;
    let op = field(a, "action")?;
    let mut fields = vec!["action", "project"];
    match op {
        "open" => fields.extend([
            "topic",
            "goal",
            "question",
            "impact",
            "options",
            "affected",
            "participants",
            "technical",
        ]),
        "amend" => fields.extend(["meeting", "question", "impact", "options"]),
        "decide" => fields.extend(["meeting", "choice", "answer"]),
        "cancel" => fields.push("meeting"),
        _ => return invalid("invalid_meeting_action"),
    }
    models::check_fields(a, &fields)?;
    let mut targets = call.targets()?;
    if lookup::needs_project_clarification(&targets) {
        return clarify(
            "Which project? · 请选择项目",
            targets
                .iter()
                .map(|t| field(t, "project").map(str::to_owned))
                .collect::<Result<_>>()?,
        );
    }
    let Some(target) = targets.pop() else {
        return Ok(Preview::Unavailable("project_not_found"));
    };
    let project = field(&target, "project")?;
    let uid = field(&target, "instance")?;
    let p = Store::query_project(db, project)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    let mut board = Board::load(db, &p)?;
    if !board.enabled || p.status != "active" || migration_pending(db, project)? {
        return Ok(Preview::Unavailable("requires_active_work_project"));
    }
    let mut input =
        json!({"action":format!("meeting.{op}"),"version":board.version,"expected_instance":uid});
    if op == "open" {
        let selector = a.get("goal").map(|_| field(a, "goal")).transpose()?;
        let goal = match resolve(&orders(&board, None), selector, "title")? {
            Ok(g) => g,
            Err(q) => return Ok(q),
        };
        input["goal"] = goal["id"].clone();
        input["topic"] = json!(field(a, "topic")?);
        input["kind"] = json!(if flag(a, "technical")? {
            "technical"
        } else {
            "reserved"
        });
        question(a, &mut input)?;
        if a.get("participants").is_some() {
            let available = assignment::roster(db, Some(&board))?;
            let mut selected = Vec::new();
            for name in names(a, "participants")? {
                match assignment::select_for_turn(
                    db,
                    call.turn,
                    &available,
                    &name,
                    Some((project, uid)),
                )? {
                    Ok((v, _)) => selected.push(v["id"].clone()),
                    Err(q) => return Ok(q),
                }
            }
            input["participants"] = json!(selected);
        }
        if a.get("affected").is_some() {
            let children = orders(&board, goal["id"].as_str());
            let mut selected = Vec::new();
            for s in names(a, "affected")? {
                match resolve(&children, Some(&s), "title")? {
                    Ok(v) => selected.push(v["id"].clone()),
                    Err(q) => return Ok(q),
                }
            }
            input["affected"] = json!(selected);
        }
    } else {
        let selector = a.get("meeting").map(|_| field(a, "meeting")).transpose()?;
        let m = match resolve(
            &meetings::chat::active_questions(db, uid)?,
            selector,
            "topic",
        )? {
            Ok(m) => m,
            Err(q) => return Ok(q),
        };
        input["meeting_id"] = m["id"].clone();
        if op == "cancel" {
            input["meeting_revision"] = m["revision"].clone();
        } else {
            let q = &m["question"];
            input["question_id"] = q["question_id"].clone();
            input["revision"] = q["revision"].clone();
            if op == "amend" {
                question(a, &mut input)?;
            } else {
                if q["decision"].is_object() {
                    return Ok(Preview::Unavailable("already_answered"));
                }
                if a.get("choice").is_some() {
                    if a.get("answer").is_some() {
                        return invalid("ambiguous_meeting_decision");
                    }
                    let n = integer(a.get("choice"), 1, 12, "invalid_meeting_option")?;
                    input["choice"] = json!(((b'A' + n as u8 - 1) as char).to_string());
                } else {
                    input["choice"] = json!("custom");
                    input["text"] = json!(field(a, "answer")?);
                }
            }
        }
    }
    let installed = entries(&env["installed"])
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>();
    let mut review = dry_run(db, || {
        meetings::chat::review(db, &p, &mut board, &mut input, &installed)
    })?;
    if op == "open" && review["can_open"] != true {
        return Ok(Preview::Unavailable("meeting_participant_unavailable"));
    }
    let accounts = entries(&review["participants"])
        .iter()
        .chain(std::iter::once(&review["summarizer"]))
        .filter(|v| v.is_object())
        .map(|v| {
            (
                v["agent"].as_str().unwrap_or_default().to_owned(),
                json!(staffing::alias(env, &v["runtime"])),
            )
        })
        .collect::<BTreeMap<_, _>>();
    review["accounts"] = json!(accounts);
    Ok(Preview::Plan(
        json!({"kind":"meeting","action":op,"target":target,"input":input,"review":review}),
    ))
}

pub(super) fn apply(tx: &Transaction<'_>, r: &Value, req: &Value) -> Result<ControlOutcome> {
    if req["phase"] == "issue" {
        return conflict("unexpected_issuance");
    }
    let e = &r["effect"];
    let id = field(r, "id")?;
    let project = field(&e["target"], "project")?;
    let mut input = e["input"].clone();
    input["request_id"] = json!(format!("chat-{id}"));
    let installed = entries(&req["platform"]["installed"])
        .iter()
        .filter_map(Value::as_str)
        .collect::<Vec<_>>();
    let mut out = Store::work_tx(tx, project, "0", &input, Some(&installed))?;
    let card = &out.value;
    let revision = if card["question"].is_object() {
        &card["question"]["revision"]
    } else {
        &card["revision"]
    };
    let p_rec = Store::query_project(tx, project)?
        .ok_or_else(|| Error::NotFound("project_not_found".into()))?;
    let post_bv = Board::load(tx, &p_rec)?.version;
    let step = json!({"kind":"meeting","action":e["action"],"project":project,"instance":e["target"]["instance"],
        "id":card["meeting_id"],"phase":card["phase"],"topic":e["review"]["topic"],"revision":revision,
        "board_version":post_bv,"participants":e["review"]["names"],"selection":card["selection"]});
    register(tx, id, "meeting", &step)?;
    out.value = json!({"kind":"meeting","action":e["action"],"project":project,"meeting":step["id"],
        "board_version":post_bv,"question_revision":revision,"phase":step["phase"],"new_execution_authority":false});
    Ok(out)
}
