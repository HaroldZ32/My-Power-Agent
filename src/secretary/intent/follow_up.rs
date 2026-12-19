//! Parse only the explicit, post-acceptance part of a user utterance.
//! The result describes desired outputs. It contains no external authority.
use super::*;
use crate::orchestrator::git::validate_git_branch_name;

pub(crate) struct FollowUp {
    pub deliveries: Vec<Value>,
    pub morning: bool,
}

fn pull_request(input: &str) -> Option<Value> {
    let t = starts(input, &["再向", "向"])?;
    let (base, pr) = t.split_once('提')?;
    let base = base.trim();
    let pr = pr.trim().strip_prefix("一个").unwrap_or(pr.trim()).trim();
    if !pr.eq_ignore_ascii_case("PR")
        || base == "HEAD"
        || base.starts_with("refs/")
        || !base.chars().all(|c| word(c) || matches!(c, '.' | '/'))
        || validate_git_branch_name(base).is_err()
    {
        return None;
    }
    Some(
        json!({"method":"github","base_ref":format!("refs/heads/{base}"),"pull_request":true,"merge":false}),
    )
}

fn requested(tail: &str) -> bool {
    ["源码包", "明天早上", "明天上午", "自动合并"]
        .iter()
        .any(|key| tail.contains(key))
        || (tail.contains('提') && tail.to_ascii_uppercase().contains("PR"))
}

// A v23 service would otherwise accept the entire utterance as one goal.
// A transport requirement is consumed before idempotency and never changes
// the meaning or identity of requests from older clients.
pub(crate) fn require_support(mut r: Value) -> Value {
    if r["action"] == "send"
        && r.get("requires").is_none()
        && r["text"]
            .as_str()
            .and_then(|s| s.trim().split_once(['。', '\n']))
            .is_some_and(|(_, tail)| requested(tail))
    {
        r["requires"] = json!("secretary.followups.v1");
    }
    r
}

pub(super) fn split(text: &str) -> Option<(&str, Option<FollowUp>)> {
    let Some((head, tail)) = text.split_once(['。', '\n']) else {
        return Some((text, None));
    };
    if !requested(tail) {
        return Some((text, None));
    }
    let mut clauses: Vec<_> = tail
        .split(['。', '\n', '，', ','])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    let morning = matches!(
        clauses.last(),
        Some(
            &"明天早上告诉我进度"
                | &"明天上午告诉我进度"
                | &"明天早上汇报进度"
                | &"明天上午汇报进度"
        )
    );
    if morning {
        clauses.pop();
    }
    let mut deliveries = Vec::new();
    if let Some(first) = clauses.first_mut() {
        *first = starts(first, &["通过后", "验收后", "测试通过后", "验收通过后"])?;
        if matches!(
            *first,
            "给我一个源码包" | "给我源码包" | "导出源码包" | "导出一个源码包"
        ) {
            deliveries.push(json!({"method":"archive"}));
            clauses.remove(0);
        }
        if let Some(t) = clauses.first() {
            deliveries.push(pull_request(t)?);
            clauses.remove(0);
            if matches!(
                clauses.first(),
                Some(&"先别合并" | &"不要合并" | &"不要自动合并")
            ) {
                clauses.remove(0);
            }
        }
        if !clauses.is_empty() || deliveries.is_empty() {
            return None;
        }
    }
    if !morning && deliveries.is_empty() {
        return None;
    }
    Some((
        head.trim(),
        Some(FollowUp {
            deliveries,
            morning,
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn followup_extracts_only_explicit_targets_and_treats_a_branch_as_data() {
        let projects = BTreeSet::from(["app".to_owned(), "develop".to_owned()]);
        let run = |text: &str| parse(&json!({"text":text}), &projects);
        let pr = run("app 交办 测试。验收后向 develop 提 PR，先别合并。");
        assert_eq!(pr.project.as_deref(), Some("app"));
        let f = pr.follow_up.unwrap();
        assert!(!f.morning);
        assert_eq!(f.deliveries.len(), 1);
        assert_eq!(f.deliveries[0]["base_ref"], "refs/heads/develop");
        assert_eq!(f.deliveries[0]["merge"], false);
        let tar = run("给 app 下单 测试。通过后导出源码包。")
            .follow_up
            .unwrap();
        assert_eq!(tar.deliveries, vec![json!({"method":"archive"})]);
        let goal = run("app 交办 整理记录。合并重复条目。");
        assert_eq!(goal.operation["outcome"], "整理记录。合并重复条目");
        assert!(goal.follow_up.is_none());
        for note in [
            "向 HEAD 提 PR",
            "向 refs/heads/topic 提 PR",
            "向 -opt 提一个 PR",
            "向 a/b.lock 提 PR",
            "向 develop 提 PR，自动合并",
            "给我一个源码包，再部署到线上",
            "向 develop 提 PR，再授权推送",
        ] {
            let invalid = run(&format!("app 交办 测试。验收后{note}。"));
            assert!(
                invalid.invalid_follow_up && invalid.operation.is_null(),
                "{note}"
            );
        }
        assert!(
            run("接管这个项目，让团队测试。通过后向 develop 提一个 PR。")
                .project
                .is_none()
        );
        assert!(run("app 交办 测试。通过后导出源码包？").operation.is_null());
    }
}
