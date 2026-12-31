//! Read models and the pending-work consumer share this pure decision.
//! A possible next action never proves a permission or an actual effect.
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Intent {
    Create,
    Staff,
    Record,
    Execute,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Route {
    Manager,
    Offline,
    NoManager,
    OutsideTerm,
    // Only an independently reviewed exception may supply this fact.
    #[cfg_attr(not(test), allow(dead_code))]
    ApprovedDirect,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum InFlight {
    None,
    Planning,
    Approval,
    Dispatch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Binding {
    Absent,
    Requested,
    Stopped,
    // Set only by a verified creation receipt, never a name match.
    Created,
    Bound,
    Changed,
}

#[derive(Debug, Clone)]
pub(super) struct Facts {
    pub intent: Intent,
    pub root: bool,
    pub terminal: bool,
    pub withdrawn: bool,
    pub authorized: bool,
    pub paused: bool,
    pub unknown: bool,
    pub question: bool,
    pub question_closed: bool,
    pub project: Binding,
    pub needs_appointment: bool,
    pub leader: bool,
    pub execution: bool,
    pub decision: bool,
    pub route: Route,
    pub flight: InFlight,
    pub conflicting: bool,
    pub retired_host: bool,
    pub expired: bool,
    pub manager_changed: bool,
    pub leader_changed: bool,
    pub partial: bool,
    pub review: bool,
    pub sources_ready: bool,
    pub board_required: bool,
    pub staffing_done: bool,
    pub personnel: serde_json::Value,
    pub proposal: Option<Block>,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Block {
    Withdrawn,
    AuthorityChanged,
    Paused,
    Reconcile,
    Unanswered,
    ClarificationClosed,
    ProjectRequired,
    ProjectChanged,
    CreatingProject,
    CreationStopped,
    MissingLeader,
    ExecutionRequired,
    ManagerOffline,
    ManagerRequired,
    ManagerScope,
    Planning,
    PendingApproval,
    DispatchReserved,
    ConflictingEvidence,
    AwaitingExit,
    DecisionExpired,
    ManagerChanged,
    LeaderChanged,
    IncompleteStaffing,
    StaffingStopped,
    StaffingActive,
    ReviewRequired,
    SourceUnavailable,
    BoardApprovalRequired,
    DirectDecisionRequired,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Step {
    ReadOrder,
    Complete,
    Registered,
    BindProject,
    Plan,
    ReserveManager,
    Issue,
    Wait(Block),
}

pub(super) fn decide(f: &Facts) -> Step {
    use Block::*;
    use Step::*;
    if f.root {
        return ReadOrder;
    }
    if f.terminal {
        return Complete;
    }
    if f.withdrawn {
        return Wait(Withdrawn);
    }
    if !f.authorized {
        return Wait(AuthorityChanged);
    }
    if f.paused {
        return Wait(Paused);
    }
    if f.unknown {
        return Wait(Reconcile);
    }
    if f.conflicting || f.decision && (!f.leader || !f.execution || f.project != Binding::Bound) {
        return Wait(ConflictingEvidence);
    }
    if f.question_closed {
        return Wait(ClarificationClosed);
    }
    if f.question {
        return Wait(Unanswered);
    }
    if f.retired_host {
        return Wait(AwaitingExit);
    }
    if f.review {
        return Wait(ReviewRequired);
    }
    if f.intent == Intent::Record {
        return Registered;
    }
    match f.flight {
        InFlight::Planning => return Wait(Planning),
        InFlight::Approval if f.proposal == Some(StaffingActive) => return Wait(StaffingActive),
        InFlight::Approval => return Wait(PendingApproval),
        InFlight::Dispatch => return Wait(DispatchReserved),
        InFlight::None => {}
    }
    match f.project {
        Binding::Changed => return Wait(ProjectChanged),
        Binding::Absent => return Wait(ProjectRequired),
        Binding::Requested => return Wait(CreatingProject),
        Binding::Stopped => return Wait(CreationStopped),
        Binding::Created => return BindProject,
        Binding::Bound => {}
    }
    if f.intent == Intent::Create || f.intent == Intent::Staff && f.staffing_done {
        return Complete;
    }
    if f.board_required {
        return Wait(BoardApprovalRequired);
    }
    if !f.sources_ready {
        return Wait(SourceUnavailable);
    }
    if let Some(block) = f.proposal {
        return Wait(block);
    }
    if f.partial {
        return Wait(IncompleteStaffing);
    }
    if f.staffing_done && !f.execution {
        match f.personnel["appointments"]["execution"]["choice"].as_str() {
            Some("record") => return Registered,
            Some("defer") => return Wait(Paused),
            Some("team_only") => return Wait(ExecutionRequired),
            _ => {}
        }
    }
    if f.manager_changed {
        return Wait(ManagerChanged);
    }
    if f.leader_changed {
        return Wait(LeaderChanged);
    }
    if f.expired {
        return Wait(DecisionExpired);
    }
    match f.route {
        Route::Offline => return Wait(ManagerOffline),
        Route::NoManager => return Wait(ManagerRequired),
        Route::OutsideTerm => return Wait(ManagerScope),
        Route::ApprovedDirect if !f.leader => return Wait(MissingLeader),
        Route::ApprovedDirect if f.intent != Intent::Execute || !f.decision => {
            return Wait(DirectDecisionRequired)
        }
        _ => {}
    }
    if f.intent == Intent::Staff || f.needs_appointment && !f.leader {
        return Plan;
    }
    if !f.leader {
        return Wait(MissingLeader);
    }
    if !f.execution {
        return Wait(ExecutionRequired);
    }
    if f.decision {
        Issue
    } else {
        ReserveManager
    }
}

#[cfg(test)]
mod tests;
