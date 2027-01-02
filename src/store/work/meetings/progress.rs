//! Project the hold on a verified local assignment without exposing a
//! meeting ID, its participants, the transcript or arbitrary failure text.
use super::*;

pub(in crate::store::work) enum Hold {
    Meeting,
    Decision,
    Blocked,
    Stopped {
        stage: &'static str,
        reason: &'static str,
    },
}

impl Meeting {
    fn stopped_hold(&self, reason: &str) -> Hold {
        let stage = match self.phase {
            Preparing => "ready",
            Exchange => "opinion",
            Review if self.draft.is_none() => "summary",
            Review => "review",
            _ => "meeting",
        };
        let reason = match reason {
            "invalid_meeting_text" => "invalid_meeting_text",
            "no_new_material" => "no_new_material",
            "owner_review_needed" => "owner_review_needed",
            "user_deadline" => "user_deadline",
            "meeting_receipt_check_required" => "meeting_receipt_check_required",
            "participant_unavailable" => "participant_unavailable",
            _ => "stopped",
        };
        Hold::Stopped { stage, reason }
    }

    // The secretary has a local summary fallback. Only outstanding
    // participants and the current chair require a working seat.
    fn runtime_missing(&self, db: &Connection, b: &Board) -> Result<bool> {
        if self.resident {
            return Ok(false);
        }
        for c in &self.cells {
            let needed = match self.phase {
                Preparing | Exchange => c.opinion.is_none(),
                Review => self.draft.is_some() && c.agent == self.chair(),
                _ => false,
            };
            if !needed {
                continue;
            }
            if c.role == "manager" {
                match roles::service_seat(db, "manager") {
                    Ok(_) => {}
                    Err(e @ Error::Storage(_)) => return Err(e),
                    Err(_) => return Ok(true),
                }
            } else if b.runtime_errors.contains_key(&c.agent) {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

// A busy participant, a gap between cell claims or a scheduled pre-send
// retry can all leave the goal with no active engineering Run.
pub(in crate::store::work) fn assignment_hold(
    db: &Connection,
    uid: &str,
    p: &ProjectRecord,
    b: &Board,
    root: &Order,
) -> Result<Hold> {
    let mut hold = Hold::Meeting;
    for id in &root.meeting_waits {
        let m = match Meeting::load(db, uid, id) {
            Ok(m) => m,
            Err(e @ Error::Storage(_)) => return Err(e),
            Err(_) => return Ok(Hold::Blocked),
        };
        if m.id != *id
            || m.instance != uid
            || m.project != p.name
            || m.goal != root.id
            || !m.targets.contains_key(&root.id)
            || !matches!(m.phase, Preparing | Exchange | Review | WaitingUser)
            || m.cells.is_empty()
            || !b.dispatch.meeting(b, &m.goal, m.targets.keys())
            || !m.targets_match(b)
            || !m.valid_authority(db, b)?
        {
            return Ok(Hold::Blocked);
        }
        if !m.unconfirmed.is_empty() {
            return Ok(m.stopped_hold("meeting_receipt_check_required"));
        }
        if let Some(reason) = &m.stopped {
            return Ok(m.stopped_hold(reason));
        }
        if m.cells.iter().any(|c| c.failed.is_some()) || m.runtime_missing(db, b)? {
            return Ok(Hold::Blocked);
        }
        if m.phase == WaitingUser {
            hold = Hold::Decision;
        } else if m.expired() {
            return Ok(m.stopped_hold("user_deadline"));
        }
    }
    Ok(hold)
}
