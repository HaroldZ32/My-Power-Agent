//! Review protection for the legacy personal route only.
pub(crate) fn requests_review(lower: &str) -> bool {
    [
        "审批后",
        "审批通过",
        "批准后",
        "批准再",
        "确认后",
        "确认再",
        "先给我审",
        "先让我审",
        "先给我确认",
        "先让我确认",
        "先给我看",
        "先让我看",
        "等我确认",
        "等我批准",
        "等我审批",
        "等我审核",
        "经我同意",
        "review first",
        "after approval",
        "after i approve",
        "after i review",
        "for my approval",
        "once confirmed",
    ]
    .iter()
    .any(|term| lower.contains(term))
}
