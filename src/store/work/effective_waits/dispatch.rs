//! A bound `after` constrains issuance up to the requested milestone.
//! It does not become a permanent dependency between issued roots.
use super::*;
use action::{After, Receipt};

struct Slot {
    uid: String,
    source: String,
    device: Option<String>,
    goal: Option<String>,
    after: Vec<After>,
}

impl Slot {
    fn load(db: &Connection, op: &str) -> Result<Option<Self>> {
        // Follow only the exact sealed item. A withdrawn assignment or
        // an old project instance must not contribute waits to its successor.
        let mut q=db.prepare_cached(
            "SELECT i.uid,i.source,CASE WHEN m.api_ref IS NOT NULL THEN s.device END,
                d.order_id,coalesce(i.constraints_json->>'$.create.after','[]')
             FROM dispatch_call_items m
             JOIN dispatch_sources s ON s.id=m.source_id AND s.sealed=1 AND s.issuer='0'
             JOIN dispatch_items i ON i.source=s.id AND i.slot=m.item-1 AND i.evidence=m.operation_id
                 AND m.protocol=i.constraints_json->>'dispatch_protocol'
             JOIN project_instances p ON p.uid=i.uid AND p.project=i.constraints_json->>'project'
             LEFT JOIN order_dispatch d ON d.uid=i.uid AND d.source=i.source AND d.slot=i.slot
             WHERE m.operation_id=?1 AND m.op_kind='root'
               AND ((m.protocol=2 AND m.call_id IS NOT NULL AND s.device='local')
                OR (m.protocol=2 AND m.api_ref=?1 AND s.audience=i.uid AND s.session=i.uid
                    AND EXISTS(SELECT 1 FROM secretary_requests r WHERE r.op=m.api_ref AND
                      coalesce(r.body->>'$.receipt.status','') NOT IN ('denied','declined','cancelled')))
                OR (m.protocol=3 AND s.device='local' AND m.assignment_ref=i.constraints_json->>'assignment_ref'
                    AND EXISTS(SELECT 1 FROM assignments a WHERE a.id=m.assignment_ref
                     AND a.source_id=i.source AND a.operation_id=i.evidence AND a.item=i.slot+1
                     AND a.bound_uid=i.uid AND a.withdrawn_ms IS NULL
                     AND a.revision=i.constraints_json->>'assignment_revision')))"
        )?;
        let mut rows = q.query([op])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        Ok(Some(Self {
            uid: row.get(0)?,
            source: row.get(1)?,
            device: row.get(2)?,
            goal: row.get(3)?,
            after: decode(row.get(4)?)?,
        }))
    }

    fn resolve(&self, db: &Connection, dep: &After) -> Result<Option<(String, Slot, Receipt)>> {
        let (op, kind) = match dep {
            After::Operation {
                operation_id,
                receipt,
            } => (operation_id.clone(), *receipt),
            After::Item { item, receipt } if self.device.is_none() => {
                let Some(op)=db.query_row(
                    "SELECT operation_id FROM dispatch_call_items WHERE source_id=? AND op_kind='root' AND item=?",
                    params![self.source,item],|r|r.get::<_,String>(0)).optional()?
                else {return Ok(None)};
                (op, *receipt)
            }
            _ => return Ok(None),
        };
        // Approval is a separate user decision that can precede the
        // work. It has no outgoing waits on submission or acceptance.
        if kind == Receipt::Approved {
            return Ok(None);
        }
        let Some(target) = Self::load(db, &op)? else {
            return Ok(None);
        };
        let same = match &self.device {
            Some(device) => target.device.as_ref() == Some(device) && target.uid == self.uid,
            None => target.device.is_none() && target.source == self.source,
        };
        Ok(same.then_some((op, target, kind)))
    }
}

impl Check<'_> {
    pub(super) fn dispatch_waits(&mut self, uid: &str, op: &str) -> Result<Vec<Wait>> {
        let Some(item) = Slot::load(self.db, op)?.filter(|slot| slot.uid == uid) else {
            return Ok(vec![]);
        };
        self.slot_waits(item, op)
    }

    fn slot_waits(&mut self, item: Slot, op: &str) -> Result<Vec<Wait>> {
        let from = Point::step(&item.uid, "dispatch", op);
        if let Some(goal) = &item.goal {
            if !self.board(&item.uid)?.contains_key(goal) {
                return Ok(vec![]);
            }
            return Ok(vec![Wait(from, Point::order(&item.uid, goal))]);
        }
        let mut waits = vec![];
        for dep in &item.after {
            let Some((target_op, target, kind)) = item.resolve(self.db, dep)? else {
                continue;
            };
            let to = if let Some(goal) = target.goal {
                let Some(state) = self.board(&target.uid)?.get(&goal) else {
                    continue;
                };
                if kind == Receipt::Submitted && state == "SUBMITTED" {
                    continue;
                }
                Point::Order(target.uid, goal)
            } else {
                Point::step(&target.uid, "dispatch", &target_op)
            };
            waits.push(Wait(from.clone(), to));
        }
        Ok(waits)
    }
}

// Called after binding and before issuance. Eligibility and actual
// receipt verification stay with the authenticated dispatch writer.
pub(in crate::store::work) fn check_dispatch(db: &Connection, op: &str) -> Result<()> {
    if !enabled() {
        return Ok(());
    }
    let Some(item) = Slot::load(db, op)? else {
        return conflict("unbound_dispatch_item");
    };
    let mut check = Check::new(db);
    let waits = check.slot_waits(item, op)?;
    if check.cyclic(&waits)? {
        return conflict("circular_wait");
    }
    Ok(())
}
