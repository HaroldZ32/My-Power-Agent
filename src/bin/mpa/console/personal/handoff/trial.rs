//! Produce an isolated local view of the reviewed candidate. The copy
//! is never run, promoted, re-imported or sent to a model by this action.
use super::*;

impl Review {
    pub(super) fn display_body(&self) -> String {
        if let Some(path) = &self.trial_path {
            format!("{}\n{path:?}\n{}\n\n{}",
            tr("Trial folder · still awaiting review", "本机试用目录 · 仍待验收"),
            tr("Inspect files before running anything. Edits here do not change the submission.",
               "运行前请先检查文件。修改副本不会改变提交。"), self.body)
        } else if self.trial_root.is_some() {
            format!(
                "{}\n{}",
                tr(
                    "T  Make a private trial copy here · no acceptance or execution",
                    "T  生成本机试用副本 · 不验收，不运行"
                ),
                self.body
            )
        } else {
            self.body.clone()
        }
    }

    fn check_candidate(&self, board: &Value) -> Result<()> {
        let r = &self.request;
        let goal = items(&board["orders"])
            .iter()
            .find(|g| g["id"] == r["id"])
            .ok_or(STALE)?;
        let review = promotion::Review::new(board, goal).ok_or(STALE)?;
        let mut expected = review.request(text(&r["note"]));
        expected["version"] = board["version"].clone();
        expected["expected_instance"] = board["instance"].clone();
        let root = self.trial_root.as_deref().ok_or(STALE)?;
        if board["project"] != self.project
            || &expected != r
            || goal["integration"]["verification"]["root"] != root
        {
            return Err(STALE.into());
        }
        Ok(())
    }

    fn apply_trial(&mut self, receipt: &Value) -> Result<()> {
        let path = receipt["path"]
            .as_str()
            .filter(|s| std::path::Path::new(s).is_absolute() && !s.contains(char::is_control))
            .ok_or(STALE)?;
        let dir = std::path::Path::new(path);
        if self.trial_path.is_some()
            || dir.file_name().is_none()
            || dir
                .components()
                .any(|c| c == std::path::Component::ParentDir)
            || view::visible(path) != path
            || receipt["id"] != self.request["snapshot_id"]
            || receipt["root"] != self.trial_root.as_deref().ok_or(STALE)?
        {
            return Err(STALE.into());
        }
        self.trial_path = Some(path.into());
        Ok(())
    }
}

impl App {
    pub(in crate::console) fn trial_offer(&self) -> bool {
        self.personal
            .handoff
            .as_ref()
            .is_some_and(|r| r.trial_root.is_some() && r.trial_path.is_none())
    }

    pub(in crate::console::personal) async fn try_handoff(
        &mut self,
        client: &AdminClient,
        shown: &str,
    ) -> Result<()> {
        let mut review = self.personal.handoff.take().ok_or(STALE)?;
        if !client.uses_local_socket()
            || !self.personal_home()
            || !self.personal.secretary()
            || !self.personal.cursor.related_ready()
            || review.trial_path.is_some()
            || review.display_body() != shown
        {
            return Err(STALE.into());
        }
        let project = &review.project;
        review.check_candidate(&client.work(project, json!({"action":"list"})).await?)?;
        self.check_review_session(client).await?;
        let r = &review.request;
        let view = client
            .snapshots(json!({
                "project":project, "action":"restore", "id":r["snapshot_id"], "request_id":nonce()?,
                "expected":{"instance":r["expected_instance"],"root":review.trial_root}
            }))
            .await?;
        review.check_candidate(&client.work(project, json!({"action":"list"})).await?)?;
        self.check_review_session(client).await?;
        review.apply_trial(&view)?;
        self.show_review(Operation::AcceptReady, review);
        Ok(())
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    #[test]
    fn project_only_assignment_or_inherited_version_hides_directory_delivery() {
        let board =
            json!({"project":opaque(),"instance":opaque(),"project_version":{"revision":1}});
        let mut goal = json!({"integration":{"revision":1,"snapshot_id":opaque()}});
        assert!(local_order(&board, &goal).is_some());
        goal["dispatch_scope"] = json!({"local_only":true});
        assert!(local_order(&board, &goal).is_none());
        let mut inherited = board;
        inherited["project_version"]["local_only"] = json!(true);
        goal["dispatch_scope"]["local_only"] = json!(false);
        assert!(local_order(&inherited, &goal).is_none());
    }

    fn opaque() -> String {
        nonce().unwrap()
    }

    pub(in crate::console::personal::handoff) fn pending() -> (Review, Value) {
        let (id, check, leader, verifier, run, checks, evidence, snapshot, root) = (
            opaque(),
            opaque(),
            opaque(),
            opaque(),
            opaque(),
            opaque(),
            opaque(),
            opaque(),
            opaque(),
        );
        let b = json!({"project":opaque(),"instance":opaque(),"leader":leader,"enabled":true,
          "status":"active","version":16,"project_version":{"revision":3,"snapshot_id":opaque()},
          "orders":[
            {"id":id,"state":"SUBMITTED","version":7,"owner":leader,"outcome":opaque(),
              "acceptance":opaque(),"result":opaque(),"delivery_run":opaque(),
              "integration":{"kind":"goal","id":opaque(),"state":"ready","check_id":check,
                "revision":3,"submission_version":7,"snapshot_id":snapshot,
                "verification":{"owner":verifier,"order_id":check,"version":4,"run":run,
                    "checks":checks,"evidence":evidence,"passed":true,"snapshot_id":snapshot,"root":root}}},
            {"id":check,"parent":id,"state":"ACCEPTED","owner":verifier,"delivery_run":run,
             "version":4,"result":evidence,"acceptance":checks}]});
        let mut request = promotion::Review::new(&b, &b["orders"][0])
            .unwrap()
            .request(&opaque());
        request["version"] = b["version"].clone();
        request["expected_instance"] = b["instance"].clone();
        (
            Review {
                project: text(&b["project"]).to_owned(),
                body: opaque(),
                request,
                local: None,
                trial_root: Some(root),
                trial_path: None,
            },
            b,
        )
    }

    #[test]
    fn trial_copy_requires_the_same_verified_submission_and_receipt() {
        let (mut r, b) = pending();
        r.check_candidate(&b).unwrap();
        for key in [
            "/instance",
            "/project",
            "/version",
            "/orders/0/id",
            "/orders/0/version",
            "/orders/0/state",
            "/orders/0/integration/id",
            "/orders/0/integration/snapshot_id",
            "/orders/0/integration/verification/run",
            "/orders/0/integration/verification/root",
            "/orders/1/delivery_run",
            "/orders/1/state",
        ] {
            let mut changed = b.clone();
            *changed.pointer_mut(key).unwrap() = json!(opaque());
            assert!(r.check_candidate(&changed).is_err(), "{key}");
        }
        let receipt = json!({"id":r.request["snapshot_id"],"root":r.trial_root,"path":format!("/{}",opaque())});
        for key in ["id", "root", "path"] {
            let mut bad = receipt.clone();
            bad[key] = json!(opaque());
            assert!(r.apply_trial(&bad).is_err());
        }
        for path in ["/", "/tmp/../other", "/tmp/\nname", "/tmp/\u{202E}name"] {
            let mut bad = receipt.clone();
            bad["path"] = json!(path);
            assert!(r.apply_trial(&bad).is_err());
        }
        let original = r.request.clone();
        r.apply_trial(&receipt).unwrap();
        assert!(r.display_body().contains(text(&receipt["path"])));
        assert_eq!(r.request, original);
        assert!(r.trial_path.is_some());
        assert!(r.apply_trial(&receipt).is_err());
    }

    #[test]
    fn trial_key_neither_accepts_nor_retargets_rework() {
        let (r, b) = pending();
        let mut app = App {
            tab: Tab::Conversation,
            ..Default::default()
        };
        app.show_review(Operation::AcceptReady, r);
        let (op, shown) = app.key(KeyCode::Char('t').into()).unwrap();
        assert!(matches!(op, Op::Personal(Operation::TryReady)));
        let r = app.personal.handoff.as_ref().unwrap();
        assert_eq!(r.display_body(), shown);
        assert_eq!(r.request["action"], "version.promote");
        let (_, args) = app.submission_actions().unwrap();
        let rework: Value = serde_json::from_str(&args).unwrap();
        assert_eq!(rework["order_version"], b["orders"][0]["version"]);
        assert_eq!(rework["id"], b["orders"][0]["id"]);
        assert_eq!(rework["instance"], b["instance"]);
    }
}
