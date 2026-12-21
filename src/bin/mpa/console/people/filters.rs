use super::*;

#[derive(Clone)]
pub(super) struct Chooser {
    pub title: String,
    pub options: Vec<(String, Value)>,
}

impl Panel {
    pub(super) fn filter(&self, key: &str) -> Chooser {
        let mut empty = self.query.clone();
        let obj = empty.as_object_mut().unwrap();
        obj.remove("cursor");
        obj.remove(key);
        if key == "project" {
            obj.remove("instance");
        }
        let mut options = vec![(tr("All", "全部").into(), empty.clone())];
        let title = match key {
            "project" => {
                for p in items(&self.data["projects"]) {
                    let mut next = empty.clone();
                    next["project"] = p["project"].clone();
                    next["instance"] = p["instance"].clone();
                    options.push((text(&p["project"]).into(), next));
                }
                tr("Project scope", "工程范围")
            }
            "from_ms" => {
                for (days, label) in [
                    (1, tr("Last 24 hours", "最近 24 小时")),
                    (7, tr("Last 7 days", "最近 7 天")),
                    (30, tr("Last 30 days", "最近 30 天")),
                ] {
                    let mut next = empty.clone();
                    next[key] = json!(self.data["observed_ms"]
                        .as_i64()
                        .unwrap_or_default()
                        .saturating_sub(days * 86_400_000)
                        .max(0));
                    options.push((label.into(), next));
                }
                tr("Activity since", "活动时间")
            }
            _ => {
                let (title, keys): (&str, &[&str]) = match key {
                    "state" if self.section() == "runs" => (
                        tr("Run status", "执行状态"),
                        &[
                            "STARTING",
                            "RUNNING",
                            "FINISHING",
                            "READY",
                            "WAITING",
                            "FAILED",
                            "SUBMITTED",
                            "CANCELLED",
                            "RECORDED",
                            "UNKNOWN",
                        ],
                    ),
                    "state" => (
                        tr("Order status", "工单状态"),
                        &[
                            "READY",
                            "DRAFT",
                            "RUNNING",
                            "WAITING",
                            "FAILED",
                            "SUBMITTED",
                            "ACCEPTED",
                            "CANCELLED",
                        ],
                    ),
                    "role" => (
                        tr("Role", "职位"),
                        &["leader", "member", "secretary", "manager"],
                    ),
                    _ => (
                        tr("Workload", "负载"),
                        &[
                            "idle", "assigned", "active", "queued", "waiting", "review", "failed",
                        ],
                    ),
                };
                for v in keys {
                    let mut next = empty.clone();
                    next[key] = json!(v);
                    options.push((rows::role(v).into(), next));
                }
                title
            }
        };
        Chooser {
            title: title.into(),
            options,
        }
    }
}
