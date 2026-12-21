use super::*;
use rows::row;

fn name(g: &Value) -> String {
    if g["group_id"] == "ungrouped" {
        return tr("Ungrouped", "未分组").into();
    }
    let id = text(&g["group_id"]);
    let tag = id.get(..8).unwrap_or(id);
    format!("{} · {tag}", text(&g["name"]))
}
fn member(m: &Value) -> String {
    format!("{} #{}", text(&m["display_name"]), text(&m["agent_id"]))
}
fn action(plan: &Value) -> &'static str {
    match text(&plan["kind"]) {
        "create" => tr("New group", "新建小组"),
        "rename" => tr("Rename group", "小组改名"),
        "move" => tr("Move member", "调动成员"),
        "members" => tr("Update members", "更新成员"),
        "assign" => tr("Assign order", "分配工单"),
        _ => tr("Archive group", "归档小组"),
    }
}
fn period(v: &Value, start: &str) -> String {
    let time = |s: &Value| {
        s.as_i64()
            .map(conversation::time_label)
            .unwrap_or_else(|| tr("unknown", "未知").into())
    };
    format!("{} – {}", time(&v[start]), time(&v["ended_ms"]))
}

impl Groups {
    pub(in crate::console::people) fn heading(&self) -> String {
        let title = match &self.mode {
            Mode::Browse if self.id().is_empty() => tr("Project groups", "工程小组").into(),
            Mode::Browse => name(&self.detail["group"]),
            Mode::Filter(_) => tr("Search groups", "搜索小组").into(),
            Mode::Name { create: true, .. } => tr("New group", "新建小组").into(),
            Mode::Name { .. } => tr("Rename group", "小组改名").into(),
            Mode::Members { .. } => tr("Select members", "选择成员").into(),
            Mode::Move { .. } => tr("Move member", "调动成员").into(),
            Mode::Assign { .. } => tr("Primary group", "主责组").into(),
            Mode::Review { .. } => tr("Review changes", "核对变更").into(),
        };
        let mut heading = format!("{title} · {}", text(&self.list["project"]));
        if matches!(self.mode, Mode::Browse) && self.id().is_empty() {
            if let Some(archived) = self.archived {
                heading.push_str(if archived {
                    tr(" · Archived", " · 已归档")
                } else {
                    tr(" · Active", " · 在用")
                });
            }
            if !self.filter.is_empty() {
                heading.push_str(&format!(" · {}", self.filter));
            }
        }
        heading
    }

    pub(in crate::console::people) fn hints(&self, ask: bool, width: u16) -> String {
        let fit = |full: &'static str, short: &'static str| {
            if ratatui::text::Span::raw(full).width() <= usize::from(width) {
                full
            } else {
                short
            }
        };
        match self.mode {
            Mode::Browse if self.id().is_empty() => fit(
                tr(
                    "N New  Enter Open  / Find  ? Help",
                    "N 新建  Enter 打开  / 查找  ? 帮助",
                ),
                tr(
                    "N New Enter Open / Find ? Help",
                    "N 新建 Enter 打开 / 查找 ? 帮助",
                ),
            ),
            Mode::Filter(_) => tr("Enter Search  Esc Cancel", "Enter 搜索  Esc 取消"),
            Mode::Browse if ask => tr(
                fit(
                    "M Members  G Assign  A Ask  ? Help",
                    "M Members G Assign A Ask ? Help",
                ),
                "M 成员  G 分配  A 询问  ? 帮助",
            ),
            Mode::Browse => tr(
                fit(
                    "M Members  G Assign  D Groups  ? Help",
                    "M Members G Assign D List ? Help",
                ),
                "M 成员  G 分配  D 小组  ? 帮助",
            ),
            Mode::Members { .. } => fit(
                tr(
                    "Space Member  C Contact  Enter Review  Esc Cancel",
                    "空格 成员  C 联络人  Enter 核对  Esc 取消",
                ),
                tr(
                    "Space✓ C Contact Enter Check Esc",
                    "空格选 C联络人 Enter核对 Esc取消",
                ),
            ),
            Mode::Review { .. } => tr(
                "Y Save  ↑↓ Inspect  Esc Cancel",
                "Y 保存  ↑↓ 逐条核对  Esc 取消",
            ),
            Mode::Assign { .. } => fit(
                tr(
                    "Space Collaborator  Enter Primary  Esc Cancel",
                    "空格 协作组  Enter 主责组  Esc 取消",
                ),
                tr(
                    "Space Collab Enter Primary Esc",
                    "空格 协作 Enter 主责 Esc 取消",
                ),
            ),
            Mode::Name { create: true, .. } => {
                tr("Enter Members  Esc Cancel", "Enter 选成员  Esc 取消")
            }
            _ => tr("Enter Review  Esc Cancel", "Enter 核对  Esc 取消"),
        }
        .into()
    }

    fn label(&self, id: &Value) -> String {
        if id == "ungrouped" {
            return tr("Ungrouped", "未分组").into();
        }
        items(&self.list["groups"])
            .iter()
            .find(|g| g["group_id"] == *id)
            .map(name)
            .unwrap_or_else(|| text(id).into())
    }

    fn contact(&self, id: &Value) -> String {
        items(&self.list["roster"])
            .iter()
            .find(|m| m["agent_id"] == *id)
            .map(member)
            .unwrap_or_else(|| tr("None", "暂无").into())
    }

    fn summary(&self, g: &Value) -> String {
        let mut lines = vec![
            format!("{}  {}", name(g), text(&g["group_id"])),
            format!(
                "{}  {}",
                tr("Contact", "联络人"),
                self.contact(&g["contact"])
            ),
            format!(
                "{} {}  ·  {} {}",
                tr("Members", "成员"),
                g["members"],
                tr("Orders", "工单"),
                g["orders"]
            ),
            format!(
                "{} {}  ·  {} {}",
                tr("Blocked", "阻塞"),
                g["blocked"],
                tr("Decisions", "待决定"),
                g["decisions"]
            ),
        ];
        if g["archived"] == true {
            lines.push(
                tr(
                    "Archived · original orders retained",
                    "已归档 · 保留原工单归属",
                )
                .into(),
            );
        }
        lines.join("\n")
    }

    fn group_row(&self, g: &Value) -> Row {
        let title = if g["archived"] == true {
            format!("{} · {}", tr("Archived", "已归档"), name(g))
        } else {
            name(g)
        };
        row(
            format!("group:{}", text(&g["group_id"])),
            title,
            format!(
                "{} {} · {} {}",
                g["members"],
                tr("members", "人"),
                g["orders"],
                tr("orders", "单")
            ),
            self.summary(g),
        )
    }

    fn detail_rows(&self) -> Vec<Row> {
        let g = &self.detail["group"];
        let summary = self.summary(g);
        let mut out=vec![row("group-info",name(g),tr("Summary","小组概况"),
            format!("{summary}\n\n{}",tr("E Rename · M Members · X Archive\nSelect a member to move with T, or an order to assign with G.",
             "E 改名 · M 成员 · X 归档\n选中成员按 T 调组，选中工单按 G 分配。")))];
        for m in items(&self.detail["members"]) {
            let role = if g["contact"] == m["agent_id"] {
                tr("Contact", "联络人")
            } else {
                rows::role(text(&m["role"]))
            };
            out.push(row(
                format!("member:{}", text(&m["agent_id"])),
                member(m),
                role,
                format!(
                    "{} · {role}\n{}\n\n{}",
                    member(m),
                    summary,
                    tr("Enter Person · T Move", "Enter 个人页 · T 调组")
                ),
            ));
        }
        for (section, prefix, label) in [
            ("orders", "order", tr("Primary", "主责")),
            ("collaborating", "collaborator", tr("Collaborating", "协作")),
        ] {
            for o in items(&self.detail[section]) {
                let state = rows::role(text(&o["phase"]));
                let mut lines = vec![
                    format!("{} · {state}", text(&o["outcome"])),
                    text(&o["order_id"]).into(),
                    format!(
                        "{}  {}",
                        tr("Primary", "主责组"),
                        self.label(&o["group_id"])
                    ),
                ];
                for other in items(&o["collaborators"]) {
                    lines.push(format!(
                        "{}  {}",
                        tr("Collaborator", "协作组"),
                        self.label(other)
                    ));
                }
                if o["suggested_group"].is_string() {
                    lines.push(format!(
                        "{}  {}",
                        tr("Suggested", "建议"),
                        self.label(&o["suggested_group"])
                    ));
                }
                lines.push(
                    tr(
                        "Enter Order · G Assign primary",
                        "Enter 打开工单 · G 分配主责组",
                    )
                    .into(),
                );
                out.push(row(
                    format!("{prefix}:{}", text(&o["order_id"])),
                    text(&o["outcome"]),
                    format!("{label} · {state}"),
                    lines.join("\n"),
                ));
            }
        }
        for (i, m) in items(&self.detail["membership_history"]).iter().enumerate() {
            out.push(row(
                format!("former:{i}"),
                member(m),
                tr("Past membership", "曾经在组"),
                format!("{}\n{}", member(m), period(m, "joined_ms")),
            ));
        }
        for o in items(&self.detail["order_history"]) {
            out.push(row(
                format!("past:{}", text(&o["order_id"])),
                text(&o["order_id"]),
                tr("Past assignment", "历史分配"),
                format!(
                    "{}\n{}\n{}",
                    text(&o["order_id"]),
                    self.label(&o["group_id"]),
                    period(o, "assigned_ms")
                ),
            ));
        }
        out
    }

    fn review_rows(&self, preview: &Value) -> Vec<Row> {
        let plan = &preview["plan"];
        let mut lines = vec![action(plan).into()];
        for key in ["name", "order_id"] {
            if let Some(value) = plan[key].as_str() {
                lines.push(value.into());
            }
        }
        if plan["from"].is_string() {
            lines.push(format!(
                "{}  {}",
                tr("From", "原组"),
                self.label(&plan["from"])
            ));
        }
        if plan["group_id"].is_string() {
            lines.push(format!(
                "{}  {}",
                tr("Group", "小组"),
                self.label(&plan["group_id"])
            ));
        }
        if plan["kind"] == "assign" {
            if let Some(order) = items(&preview["unfinished"])
                .iter()
                .find(|o| o["order_id"] == plan["order_id"])
            {
                lines.push(format!(
                    "{}  {}",
                    tr("Previous primary", "原主责组"),
                    self.label(&order["group_id"])
                ));
                for old in items(&order["collaborators"]) {
                    lines.push(format!(
                        "{}  {}",
                        tr("Previous collaborator", "原协作组"),
                        self.label(old)
                    ));
                }
            }
        }
        for other in items(&plan["collaborators"]) {
            lines.push(format!(
                "{}  {}",
                tr("Collaborator", "协作组"),
                self.label(other)
            ));
        }
        if plan.get("members").is_some() {
            lines.push(format!(
                "{}  {}",
                tr("Contact", "联络人"),
                self.contact(&plan["contact"])
            ));
        }
        lines.push(format!(
            "{} {} · {} {}",
            tr("Affected people", "影响成员"),
            items(&preview["affected"]).len(),
            tr("Open orders", "未完成工单"),
            items(&preview["unfinished"]).len()
        ));
        if plan["kind"] != "assign" {
            lines.push(
                tr(
                    "Existing orders stay with the same group.",
                    "存量工单保留原归属。",
                )
                .into(),
            );
        }
        lines.push(
            tr(
                "Project permissions and execution limits stay unchanged.",
                "工程权限和执行额度保持不变。",
            )
            .into(),
        );
        let mut out = vec![row(
            "review",
            action(plan),
            tr("Y Save · Esc Cancel", "Y 保存 · Esc 取消"),
            lines.join("\n"),
        )];
        for m in items(&preview["affected"]) {
            let kept = items(&plan["members"])
                .iter()
                .any(|a| a["agent_id"] == m["agent_id"]);
            let label = match text(&plan["kind"]) {
                "move" => tr("Move", "调动"),
                "create" | "members" if kept => tr("On new roster", "保留或加入"),
                "archive" | "members" => tr("Leave group", "结束组员关系"),
                _ => tr("Affected", "受影响"),
            };
            out.push(row(
                format!("affected:{}", text(&m["agent_id"])),
                member(m),
                label,
                format!("{} · {label}", member(m)),
            ));
        }
        for o in items(&preview["unfinished"]) {
            out.push(row(
                format!("open:{}", text(&o["order_id"])),
                text(&o["outcome"]),
                tr("Open order", "未完成工单"),
                format!(
                    "{}\n{}\n{} · {}",
                    text(&o["outcome"]),
                    text(&o["order_id"]),
                    self.label(&o["group_id"]),
                    rows::role(text(&o["phase"]))
                ),
            ));
        }
        out
    }

    fn matches(&self, g: &Value) -> bool {
        if self
            .archived
            .is_some_and(|archived| g["archived"] != archived)
        {
            return false;
        }
        let q = self.filter.to_lowercase();
        if q.is_empty()
            || name(g).to_lowercase().contains(&q)
            || text(&g["group_id"]).to_lowercase().contains(&q)
        {
            return true;
        }
        items(&self.list["roster"]).iter().any(|m| {
            let belongs = if g["group_id"] == "ungrouped" {
                items(&m["groups"]).is_empty()
            } else {
                items(&m["groups"]).contains(&g["group_id"])
            };
            belongs
                && q.strip_prefix('#').map_or_else(
                    || member(m).to_lowercase().contains(&q),
                    |id| m["agent_id"] == id,
                )
        })
    }

    pub(in crate::console::people) fn rows(&self) -> Vec<Row> {
        let mut out = match &self.mode {
            Mode::Browse if self.id().is_empty() => items(&self.list["groups"])
                .iter()
                .chain(std::iter::once(&self.list["ungrouped"]))
                .filter(|g| self.matches(g))
                .map(|g| self.group_row(g))
                .collect(),
            Mode::Browse => self.detail_rows(),
            Mode::Name { editor, .. } | Mode::Filter(editor) => {
                let value = format!(
                    "{}▏{}",
                    &editor.text[..editor.cursor],
                    &editor.text[editor.cursor..]
                );
                vec![row(
                    "name",
                    &value,
                    if matches!(self.mode, Mode::Filter(_)) {
                        tr("Group or member", "组名或组员")
                    } else {
                        tr("Group name", "小组名称")
                    },
                    value.clone(),
                )]
            }
            Mode::Members {
                selected, contact, ..
            } => items(&self.list["roster"])
                .iter()
                .map(|m| {
                    let id = text(&m["agent_id"]);
                    let mark = if selected.contains(id) { "[x]" } else { "[ ]" };
                    let role = if contact.as_deref() == Some(id) {
                        tr("Contact", "联络人")
                    } else {
                        rows::role(text(&m["role"]))
                    };
                    row(
                        format!("candidate:{id}"),
                        format!("{mark} {}", member(m)),
                        role,
                        format!(
                            "{}\n{}",
                            member(m),
                            tr(
                                "C selects a contact. No extra permissions are granted.",
                                "按 C 设置联络人，不增加工程权限。"
                            )
                        ),
                    )
                })
                .collect(),
            Mode::Move { .. } | Mode::Assign { .. } => self
                .destination()
                .iter()
                .map(|g| {
                    let mut r = self.group_row(g);
                    if let Mode::Assign { others, .. } = &self.mode {
                        if others.contains(text(&g["group_id"])) {
                            r.subtitle = tr("Collaborator", "协作组").into();
                        }
                    }
                    r
                })
                .collect(),
            Mode::Review { preview, .. } => self.review_rows(preview),
        };
        if out.is_empty() {
            let hint = if matches!(self.mode, Mode::Browse) {
                tr("No matches · X Clear filters", "无匹配小组 · X 清除筛选")
            } else if matches!(self.mode, Mode::Members { .. }) {
                tr(
                    "No members · Enter to review an empty group",
                    "暂无成员 · Enter 核对空组",
                )
            } else {
                tr(
                    "No available group · Esc to return",
                    "暂无可选小组 · Esc 返回",
                )
            };
            out.push(row("empty", hint, "", hint));
        }
        if let Some(receipt) = &self.last_receipt {
            for entry in &mut out {
                entry
                    .detail
                    .push_str(&format!("\n\n{} · {receipt}", tr("Saved", "已保存")));
            }
        }
        out
    }
}
