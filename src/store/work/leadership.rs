use super::*;

impl Order {
    pub(super) fn transfer_action(&self) -> &'static str {
        if self.has_bound_verifier() {
            "reissue_verification"
        } else {
            "reassign"
        }
    }
}

impl Board {
    fn promoted_child(o: &Order, leader: &str) -> bool {
        o.parent.is_some()
            && o.owner == leader
            && !matches!(o.state.as_str(), "CANCELLED" | "ACCEPTED")
    }

    pub(super) fn transfer_task(&self, o: &Order, leader: &str) -> Value {
        let (actor, action) = if o.state == "SUBMITTED" {
            ("0", "user_review")
        } else if self.seats.keys().any(|id| id != leader) {
            (leader, o.transfer_action())
        } else {
            ("0", "add_member")
        };
        json!({"id":o.id,"parent":o.parent,"state":o.state,"version":o.version,
            "next_actor":actor,"action":action})
    }

    pub(super) fn needs_transfer(&self, o: &Order) -> bool {
        self.enabled
            && self
                .leader
                .as_ref()
                .is_some_and(|leader| Self::promoted_child(o, leader))
    }

    pub(super) fn leadership_preview(&self, id: &str) -> Result<Value> {
        if !self.enabled || !self.seats.contains_key(id) {
            return invalid("agent_not_in_project");
        }
        let tasks: Vec<_> = self
            .orders
            .iter()
            .filter(|o| Self::promoted_child(o, id))
            .map(|o| self.transfer_task(o, id))
            .collect();
        let candidates: Vec<_> = self.seats.keys().filter(|a| a.as_str() != id).collect();
        Ok(
            json!({"leader":id,"handover":tasks,"candidates":candidates,"version":self.version,
            "active":self.orders.iter().any(|o|o.run.is_some())}),
        )
    }

    // Resolve transfers in the same board transaction as the appointment.
    // Existing clients may omit them. Surface the outstanding decision in
    // the board view, including after a restart or a subsequent seat change.
    pub(super) fn transfer_children(
        &mut self,
        p: &ProjectRecord,
        id: &str,
        req: &Value,
    ) -> Result<Value> {
        if let Some(transfers) = req.get("transfers") {
            if req.get("expected_instance").is_none() {
                return invalid("missing_project_instance");
            }
            let list = transfers
                .as_array()
                .filter(|l| l.len() <= self.orders.len())
                .ok_or_else(|| Error::Request("invalid_leader_transfers".into()))?;
            for entry in list {
                models::check_fields(entry, &["id", "owner"])?;
                let target = field(entry, "id")?;
                let child = &self.orders[self.index(target)?];
                if !Self::promoted_child(child, id) || child.state == "SUBMITTED" {
                    return conflict("invalid_leader_transfer");
                }
                self.apply(
                    p,
                    "0",
                    &json!({"action":"reassign","id":target,"owner":field(entry,"owner")?}),
                )?;
            }
        }
        let parents: BTreeSet<_> = self
            .orders
            .iter()
            .filter(|o| Self::promoted_child(o, id) && o.state != "SUBMITTED")
            .filter_map(|o| o.parent.clone())
            .collect();
        for parent in parents {
            self.wake_parent(&parent);
        }
        let preview = self.leadership_preview(id)?;
        Ok(json!({"handover":preview["handover"]}))
    }
}
