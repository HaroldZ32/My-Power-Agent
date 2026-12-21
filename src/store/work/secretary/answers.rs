//! Only the local operator can ask for these structured projections. A link
//! contains a view and scoped keys. No text, tool input or model reply is
//! interpreted as an operation, and every destination verifies the keys again.
use super::*;

const MAX_LINKS: usize = 32;
const MAX_LINES: usize = 12;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Query {
    action: String,
    topic: String,
    project: Option<String>,
    instance: Option<String>,
    agent_id: Option<String>,
    identity: Option<String>,
    group_id: Option<String>,
    meeting_id: Option<String>,
    order_id: Option<String>,
}

#[derive(Default)]
struct Answer {
    lines: Vec<Value>,
    links: Vec<Value>,
}

fn rows(value: &Value) -> &[Value] {
    value.as_array().map(Vec::as_slice).unwrap_or_default()
}

fn brief(title: &Value) -> String {
    title
        .as_str()
        .unwrap_or_default()
        .chars()
        .filter(|c| !c.is_control())
        .take(96)
        .collect()
}

fn link(scope: &Value, view: &str) -> Value {
    json!({"view":view,"project":scope["project"],"instance":scope["instance"]})
}

impl Answer {
    fn push(&mut self, item: Value) {
        if self.links.len() < MAX_LINKS && !self.links.contains(&item) {
            self.links.push(item);
        }
    }

    fn order(&mut self, scope: &Value, id: &Value, relation: &str, title: &Value) {
        if !id.is_string() {
            return;
        }
        let mut target = link(scope, "order");
        target["order_id"] = id.clone();
        target["relation"] = json!(relation);
        if title.is_string() {
            target["name"] = json!(brief(title));
        }
        self.push(target);
    }

    fn person(&mut self, scope: &Value, row: &Value) {
        if !row["agent_id"].is_string() || !row["identity"].is_string() {
            return;
        }
        let mut target = link(scope, "person");
        target["agent_id"] = row["agent_id"].clone();
        target["identity"] = row["identity"].clone();
        target["name"] = json!(brief(&row["display_name"]));
        if row["relation"] == "historical_owner" {
            target["relation"] = row["relation"].clone();
        }
        self.push(target);
    }

    fn meeting(&mut self, scope: &Value, id: &Value) {
        let mut target = link(scope, "meeting");
        target["id"] = id.clone();
        self.push(target);
    }

    fn task(&mut self, scope: &Value, order: &Value) {
        let id = order.get("order_id").unwrap_or(&order["id"]);
        self.order(
            scope,
            id,
            if order["attention"] == true {
                "attention"
            } else if order["decision"] == true {
                "decision"
            } else {
                "task"
            },
            &order["outcome"],
        );
        self.lines.push(
            json!({"kind":"order","order_id":id,"title":brief(&order["outcome"]),
            "phase":order["phase"],"state":order["state"],"next":order["next"],
            "owner":order["owner"],"actor":order["actor"],"blockers":order["blockers"]}),
        );
    }

    fn project(&mut self, summary: &Value, topic: &str) {
        self.push(link(summary, "project"));
        self.lines.push(
            json!({"kind":"project","project":summary["project"],"total":summary["total"],
            "attention":summary["attention"],"decisions":summary["decisions"]}),
        );
        if topic == "decisions" {
            self.push(link(summary, "decisions"));
        } else if topic == "attention" && summary["highlight"]["attention"] != true {
            let mut target = link(summary, "orders");
            target["filter"] = json!("attention");
            self.push(target);
        } else if summary["highlight"].is_object() {
            self.order(
                summary,
                &summary["highlight"]["id"],
                if summary["highlight"]["attention"] == true {
                    "attention"
                } else {
                    "decision"
                },
                &summary["highlight"]["outcome"],
            );
        }
    }

    fn group(&mut self, scope: &Value, row: &Value) {
        let Some(id) = row["group_id"].as_str() else {
            return;
        };
        let mut target = link(scope, "groups");
        target["group_id"] = json!(id);
        target["name"] = json!(brief(&row["name"]));
        self.push(target);
        self.lines.push(
            json!({"kind":"group","group_id":id,"title":brief(&row["name"]),"orders":row["orders"],
            "blocked":row["blocked"],"decisions":row["decisions"],"archived":row["archived"]}),
        );
    }
}

impl Query {
    fn parse(req: &Value) -> Result<Self> {
        let q: Self = serde_json::from_value(req.clone())
            .map_err(|_| Error::Request("invalid_work_question".into()))?;
        if q.action != "work.answer"
            || !matches!(
                q.topic.as_str(),
                "progress" | "attention" | "decisions" | "groups"
            )
            || q.project.is_some() != q.instance.is_some()
            || q.agent_id.is_some() != q.identity.is_some()
            || req.as_object().is_none_or(|values| {
                values.values().any(|v| {
                    v.as_str().is_none_or(|s| {
                        s.is_empty() || s.len() > 256 || s.chars().any(char::is_control)
                    })
                })
            })
        {
            return invalid("invalid_work_question");
        }
        let refs = [&q.agent_id, &q.order_id, &q.group_id, &q.meeting_id]
            .into_iter()
            .flatten()
            .count();
        if refs > 1
            || q.project.is_none() && (refs != 0 || q.topic == "groups")
            || q.topic == "groups" && refs != 0
        {
            return invalid("invalid_work_question");
        }
        Ok(q)
    }

    fn resolve(&self, db: &Connection, answer: &mut Answer) -> Result<()> {
        let summary = if self.project.is_some() {
            overview::read(
                db,
                &json!({"view":"project","project":self.project,"instance":self.instance}),
            )?
        } else {
            let filter = if self.topic == "progress" {
                "all"
            } else {
                &self.topic
            };
            let page = overview::read(
                db,
                &json!({"view":"projects","filter":filter,"limit":MAX_LINES}),
            )?;
            for row in rows(&page["items"]) {
                answer.project(row, &self.topic);
            }
            answer.push(json!({"view":"projects","filter":filter}));
            return Ok(());
        };
        if let Some(id) = &self.meeting_id {
            let (goal, state, title): (String, String, String) = db
                .query_row(
                    "SELECT goal,phase,substr(body->>'topic',1,96)
                FROM requirement_meetings WHERE uid=? AND id=?",
                    params![self.instance, id],
                    |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
                )
                .optional()?
                .ok_or_else(|| Error::NotFound("meeting_not_found".into()))?;
            answer.meeting(&summary, &json!(id));
            answer.order(&summary, &json!(goal), "parent", &Value::Null);
            answer
                .lines
                .push(json!({"kind":"meeting","title":brief(&json!(title)),"state":state}));
        } else if let Some(id) = &self.order_id {
            let mut target = link(&summary, "order");
            target["order_id"] = json!(id);
            let detail = overview::read(db, &target)?;
            let item = &detail["order"];
            answer.task(&summary, item);
            answer.person(
                &summary,
                item.get("historical_owner").unwrap_or(&item["person"]),
            );
            for dep in rows(&item["dependencies"]) {
                answer.order(&summary, dep, "dependency", &Value::Null);
            }
            answer.order(&summary, &item["parent"], "parent", &Value::Null);
            for id in rows(&item["meetings"]) {
                answer.meeting(&summary, id);
            }
            let meetings = overview::read(
                db,
                &json!({"view":"meetings","project":self.project,
                    "instance":self.instance,"order_id":id,"limit":MAX_LINES}),
            )?;
            for m in rows(&meetings["items"]) {
                answer.meeting(&summary, &m["id"]);
            }
            let mut location = link(&summary, "groups");
            location["order_id"] = json!(id);
            answer.push(location);
        } else if let Some(agent) = &self.agent_id {
            let member = workspace::query_filtered(
                db,
                &json!({"action":"people.workspace","project":self.project,
                "instance":self.instance,"agent_id":agent,"identity":self.identity,"section":"orders","limit":MAX_LINES}),
                |row| row["relation"] == "owner" && self.matches(row),
            )?;
            let p = &member["person"];
            answer.person(&summary,&json!({"agent_id":p["id"],"identity":p["identity"],"display_name":p["display_name"]}));
            answer.lines.push(json!({"kind":"person","title":brief(&p["display_name"]),"agent_id":p["id"],"counts":member["counts"]}));
            for item in rows(&member["items"]) {
                answer.task(&summary, item);
            }
        } else if let Some(group) = &self.group_id {
            let detail = groups::query(
                db,
                &json!({"action":"groups.detail","project":self.project,"instance":self.instance,"group_id":group}),
            )?;
            answer.group(&summary, &detail["group"]);
            for item in rows(&detail["orders"])
                .iter()
                .filter(|o| self.matches(o))
                .take(MAX_LINES)
            {
                answer.task(&summary, item);
            }
            for item in rows(&detail["members"]).iter().take(MAX_LINES) {
                answer.person(&summary, item);
            }
        } else if self.topic == "groups" {
            let page = groups::query(
                db,
                &json!({"action":"groups.list","project":self.project,"instance":self.instance}),
            )?;
            for item in rows(&page["groups"]).iter().take(MAX_LINES) {
                answer.group(&summary, item);
            }
            let mut ungrouped = page["ungrouped"].clone();
            if ungrouped.is_object() && ungrouped["orders"] != 0 {
                ungrouped["group_id"] = json!("ungrouped");
                answer.group(&summary, &ungrouped);
            }
            answer.push(link(&summary, "groups"));
        } else {
            answer.project(&summary, &self.topic);
            answer.person(&summary, &summary["leader"]);
            let mut target = link(
                &summary,
                if self.topic == "decisions" {
                    "decisions"
                } else {
                    "orders"
                },
            );
            if self.topic == "attention" {
                target["filter"] = json!("attention");
            }
            answer.push(target.clone());
            target["limit"] = json!(MAX_LINES);
            let page = overview::read(db, &target)?;
            for item in rows(&page["items"]) {
                match item["kind"].as_str() {
                    Some("order") => answer.task(&summary, item),
                    Some("meeting") => answer.meeting(&summary, &item["id"]),
                    _ => (),
                }
            }
            answer.push(link(&summary, "team"));
            answer.push(link(&summary, "groups"));
        }
        answer.push(link(&summary, "project"));
        Ok(())
    }

    fn matches(&self, item: &Value) -> bool {
        match self.topic.as_str() {
            "attention" => item["attention"] == true,
            "decisions" => item["decision"] == true,
            _ => true,
        }
    }
}

pub(super) fn read(db: &Connection, req: &Value) -> Result<Value> {
    let q = Query::parse(req)?;
    let mut answer = Answer::default();
    q.resolve(db, &mut answer)?;
    Ok(
        json!({"status":"answer","reason":"work","topic":q.topic,"project":q.project,"instance":q.instance,
        "observed_ms":now_ms(),"lines":answer.lines,"links":answer.links}),
    )
}
