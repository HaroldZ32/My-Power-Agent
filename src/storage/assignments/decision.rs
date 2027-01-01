use super::*;

impl Evidence<'_> {
    fn conflict(&self, op: &str) -> Option<Disposition> {
        // Missing mapping means we cannot attribute a new effect. It must
        // not hide an independent conflict, live reservation or decision.
        if let Some(m) = self.mapping {
            let linked = |r: &Value| r["source"] == m["source"] && r["item"] == m["item"];
            if self.assignment.is_some_and(|a| {
                !linked(a) || m["protocol"] != 3 || a["assignment"] != m["assignment"]
            }) || m["protocol"] == 3 && self.assignment.is_none()
                || self.staffing.iter().any(|d| !linked(d))
                || self.slot.is_some_and(|s| !linked(s) || m["kind"] != "root")
                || !self.attempts.is_empty() && self.slot.is_none()
            {
                return Some(reconcile("dispatch", "mapping_mismatch"));
            }
        }
        // Older records may have only the original slot and attempts.
        if let Some(s) = self.slot {
            let matches_slot = |r: &Value| {
                r["uid"] == s["uid"] && r["source"] == s["source"] && r["item"] == s["item"]
            };
            if self.attempts.iter().any(|t| !matches_slot(t))
                || self.assignment.is_some_and(|a| !matches_slot(a))
            {
                return Some(reconcile("dispatch", "mapping_mismatch"));
            }
        }
        // Both protocol-2 channels and assignments use the same manager
        // ticket. Direct issuance need not have a manager at all.
        let manager = self
            .attempts
            .iter()
            .copied()
            .find(|t| t["action"] == "manager" && t["current"] == 1);
        if self.slot.is_some_and(|s| {
            s["order_id"].is_string()
                && (s["manager_required"] == 1 || self.assignment.is_some() && s["direct"] != 1)
        }) && manager.is_none_or(|t| t["state"] != "completed")
        {
            return Some(reconcile("dispatch", "missing_manager_receipt"));
        }
        if manager.is_some_and(|t| {
            t["state"] == "completed"
                && (t["ticket_matches"] != true
                    || t["manager_operation"] != op
                    || t["manager_attempt"] != t["attempt"]
                    || t["same_assignee"] != 1
                    || match self.assignment {
                        Some(a) => {
                            t["manager_assignment"] != a["assignment"]
                                || t["manager_revision"] != a["revision"]
                        }
                        None => {
                            !t["manager_assignment"].is_null() || !t["manager_revision"].is_null()
                        }
                    })
        }) {
            return Some(reconcile("dispatch", "manager_receipt_mismatch"));
        }
        if let (Some(a), Some(s)) = (self.assignment, self.slot) {
            if s["order_id"].is_string() {
                if a["needs_appointment"] == 1 && s["appointment_bound"] != true
                    || s["approval"].is_string()
                        && (a["needs_appointment"] != 1 || s["appointment_bound"] != true)
                {
                    return Some(reconcile("staffing", "appointment_mismatch"));
                }
                if s["direct"] == 1
                    && !self.reviews.iter().any(|q| {
                        approvals::approved(q)
                            && q["direct"] == 1
                            && q["request"] == s["direct_request"]
                            && q["revision"] == s["direct_revision"]
                            && q["review"] == s["direct_review"]
                            && q["assignment"] == a["assignment"]
                            && q["assignment_revision"] == a["revision"]
                            && q["uid"] == s["uid"]
                    })
                {
                    return Some(reconcile("review", "direct_approval_mismatch"));
                }
            }
        }
        if self.mapping.is_some_and(|m| m["api_ref"].is_string()) && self.ledger.is_none() {
            return Some(reconcile("workbench", "missing_receipt"));
        }
        if let Some(w) = self.ledger {
            let creation = w["creates_root"] == 1;
            if self.mapping.is_some_and(|m| {
                m["api_ref"] != op
                    || w["source"] != m["source"]
                    || (m["kind"] == "root") != creation
            }) || w["source_matches"] != true
                || w["receipt"] != 1
                || w["receipt_operation"] != op
                || creation
                    && w["state"] == "done"
                    && (!w["order_id"].is_string() || self.root.is_none())
                || self.slot.is_some_and(|s| {
                    s["source"] != w["source"]
                        || s["uid"] != w["uid"]
                        || s["order_id"] != w["order_id"]
                })
                || creation && w["order_id"].is_string() && w["state"] != "done"
                || w["state"] == "declined" && w["approved"] != "false"
            {
                return Some(reconcile("workbench", "receipt_mismatch"));
            }
            let manager_review = manager
                .is_some_and(|t| t["state"] == "completed" && t["review_requested"] == 1)
                && w["pre_review"] != 1;
            if (manager_review || w["state"] == "needs_review" || w["revision"] == 2)
                && (!manager_review
                    || w["revision"] != 2
                    || w["requires_confirm"] != 1
                    || w["review"].as_str().is_none_or(str::is_empty)
                    || !match w["state"].as_str() {
                        Some("needs_review") => w["approved"].is_null(),
                        Some("declined") => w["approved"] == "false",
                        Some("done") => w["approved"] == "true",
                        _ => false,
                    })
            {
                return Some(reconcile("review", "workbench_review_mismatch"));
            }
        }
        if self.slot.is_some_and(|s| {
            self.reviews
                .iter()
                .any(|r| r["uid"].is_string() && r["uid"] != s["uid"])
        }) {
            return Some(reconcile("review", "project_mismatch"));
        }
        None
    }

    // prepare_assignment archives the replaced manager's constraints on
    // the cancelled attempt. Its advice could never issue a root by itself.
    // Only a strictly older revision of this assignment can be ignored.
    fn retired_manager(&self, t: &Value) -> bool {
        let (Some(a), Some(slot)) = (self.assignment, self.slot) else {
            return false;
        };
        t["current"] == 0
            && t["action"] == "manager"
            && t["state"] == "cancelled"
            && t["receipt"] == 1
            && t["prior_protocol"] == 3
            && t["prior_assignment"] == a["assignment"]
            && t["prior_uid"] == slot["uid"]
            && matches!((t["prior_revision"].as_i64(),slot["revision"].as_i64(),a["revision"].as_i64()),
                (Some(prior),Some(current),Some(latest)) if prior > 0 && prior < current && current <= latest)
    }

    pub(super) fn decision(&self, op: &str) -> Disposition {
        let mapping = self.mapping;
        if let Some(conflict) = self.conflict(op) {
            return conflict;
        }
        let root = mapping.is_some_and(|m| m["kind"] == "root");
        let slot = self.slot;
        let assignment = self.assignment;
        let uid = slot
            .map(|s| &s["uid"])
            .or_else(|| assignment.map(|a| &a["uid"]))
            .unwrap_or(&Value::Null);
        let withdrawn = assignment.is_some_and(|a| a["withdrawn"] == 1);
        for t in &self.attempts {
            if matches!(t["state"].as_str(), Some("unknown" | "sent")) {
                return reconcile("dispatch", "unconfirmed_send");
            }
            if t["state"] == "completed" && t["receipt"] != 1
                || t["current"] != 1 && t["state"] != "unsent" && !self.retired_manager(t)
            {
                return reconcile("dispatch", "contradictory_attempt");
            }
        }
        if self.planning.iter().any(|p| {
            p["phase"] == "reconcile"
                || p["sent"] == 1 && p["receipt"] != 1 && p["revoked"] != 1 && p["phase"].is_null()
        }) {
            return reconcile("runtime", "manager_host_unknown");
        }
        if self.reviews.iter().any(|r| {
            approvals::unsettled(r)
                || r["state"] == "executing"
                || r["state"] == "done" && r["receipt"] != 1
                || !r["receipt_operation"].is_null() && r["receipt_operation"] != op
        }) {
            return reconcile("review", "unverified_decision");
        }

        if self.reviews.iter().any(|r| {
            r["state"] == "done"
                && r["decision"] == "approve"
                && (!approvals::approved(r)
                    || r["tool"] == "chat_goal"
                        && r["order_id"].is_string()
                        && (r["receipt_order"] != r["order_id"] || r["receipt_operation"] != op))
        }) {
            return reconcile("review", "receipt_mismatch");
        }
        if self.reviews.iter().any(|r| {
            r["tool"] == "chat_import"
                && (r["state"] == "done" || r["import_step"] == true)
                && (!approvals::approved(r) || r["import_bound"] != true)
        }) {
            return reconcile("intake", "import_receipt_mismatch");
        }
        if let Some(s) = slot {
            if assignment.is_some_and(|a| {
                a["uid"] != s["uid"]
                    || a["assignment"] != s["assignment"]
                    || !s["order_id"].is_null() && a["revision"] != s["revision"]
            }) {
                return reconcile("dispatch", "assignment_mismatch");
            }
            if !s["order_id"].is_null() && (s["same_constraints"] != 1 || withdrawn) {
                return reconcile("dispatch", "order_mismatch");
            }
            if !s["order_id"].is_null()
                && (self.root.is_none()
                    || self.root.is_some_and(|r| {
                        r["state"] != "completed" || r["order_id"] != s["order_id"]
                    }))
            {
                return reconcile("dispatch", "missing_root_receipt");
            }
        }
        if let Some(attempt) = self.root {
            if attempt["state"] == "completed" {
                if (assignment.is_some()
                    || self.ledger.is_some()
                    || mapping.is_some_and(|m| m["protocol"] == 2))
                    && (attempt["receipt_operation"] != op || attempt["receipt_uid"] != *uid)
                    || !attempt["order_id"].is_string()
                    || !slot.is_some_and(|s| s["order_id"] == attempt["order_id"])
                    || attempt["receipt_operation"].is_string()
                        && attempt["receipt_operation"] != op
                    || attempt["receipt_uid"].is_string() && attempt["receipt_uid"] != *uid
                {
                    return reconcile("dispatch", "missing_or_conflicting_order");
                }
                if root {
                    return recorded("issued_root");
                }
            }
        }
        if self
            .planning
            .iter()
            .any(|p| !p["phase"].is_null() && p["phase"] != "released")
        {
            return pending("runtime", "verify_host_exit");
        }

        if self.attempts.iter().any(|t| {
            t["current"] == 1 && matches!(t["state"].as_str(), Some("reserved" | "unsent"))
        }) {
            return pending("dispatch", "unfinished_reservation");
        }
        if withdrawn {
            return closed("withdrawn");
        }
        if self.reviews.iter().any(|r| {
            matches!(
                r["state"].as_str(),
                Some("pending" | "deferred" | "item_pending" | "item_deferred")
            )
        }) {
            return pending("review", "open_decision");
        }
        if let Some(d) = self.staffing.iter().max_by_key(|r| r["revision"].as_i64()) {
            match d["phase"].as_str() {
                Some("cancelled" | "obsolete") => return closed("inactive_draft"),
                Some("applied") => {}
                _ => return pending("staffing", "open_draft"),
            }
        }
        if let Some(r) = self.ledger {
            if r["state"] == "needs_review" {
                return pending("review", "open_decision");
            }
            if matches!(
                r["state"].as_str(),
                Some("waiting" | "queued" | "pending" | "dispatching" | "dispatched_to_manager")
            ) {
                return pending("dispatch", "workbench_waiting");
            }
            if mapping.is_none()
                && matches!(r["state"].as_str(), Some("done" | "declined" | "denied"))
            {
                return history("missing_workbench_mapping");
            }
            if r["state"] == "denied" {
                return closed("denied");
            }
            if r["state"] == "declined" {
                return closed("declined");
            }
            if !r["order_id"].is_null() && root {
                return reconcile("workbench", "receipt_mismatch");
            }
            if !root && r["state"] == "done" {
                return recorded("workbench_receipt");
            }
            return reconcile("workbench", "unsettled_receipt");
        }
        if self.root.is_some_and(|t| t["state"] == "completed") {
            return history("missing_root_mapping");
        }

        // Revising an assignment revokes open cards without closing the new
        // revision. Keep historical receipts in the integrity checks above.
        let current = |r: &Value| {
            assignment.is_none_or(|a| {
                r["assignment"] == a["assignment"] && r["assignment_revision"] == a["revision"]
            })
        };
        if self
            .reviews
            .iter()
            .any(|r| current(r) && r["state"] == "done" && r["decision"] == "approve")
        {
            if !root && mapping.is_some() {
                return recorded("review_receipt");
            }
            if mapping.is_none() {
                return history("missing_review_mapping");
            }
            return pending("dispatch", "approved_without_issuance");
        }
        if self.reviews.iter().any(|r| {
            current(r)
                && (matches!(
                    r["state"].as_str(),
                    Some("declined" | "denied" | "expired" | "revoked" | "cancelled")
                ) || matches!(r["decision"].as_str(), Some("reject" | "decline")))
        }) {
            return closed("decision_closed");
        }
        if self.root.is_some_and(|t| t["state"] == "cancelled") {
            return closed("dispatch_cancelled");
        }
        if assignment.is_some_and(|a| a["paused"] == 1) {
            return pending("assignment", "paused");
        }
        if assignment.is_some() {
            return pending("assignment", "unissued");
        }
        history("insufficient_links")
    }
}
