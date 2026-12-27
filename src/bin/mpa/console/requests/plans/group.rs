use super::*;

fn person_tag(m: &Value) -> String {
    format!("{} #{}", label(&m["name"]), label(&m["id"]))
}

pub(super) fn review(e: &Value, lines: &mut Vec<String>) {
    let proj = label(&e["target"]["project"]);
    let gver = &e["group_version"];
    let bver = &e["target"]["version"];
    match text(&e["action"]) {
        "create" => {
            lines.push(format!(
                "{}  {} · {proj} ({} v{gver}, {} v{bver})",
                tr("Create project group", "新建项目小组"),
                label(&e["group"]["name"]),
                tr("groups", "编组"),
                tr("board", "看板"),
            ));
            if e["group"]["same_name_existing_count"].as_u64().unwrap_or(0) > 0 {
                lines.push(format!(
                    "{} {}",
                    tr(
                        "Note · existing live group(s) with same name:",
                        "提示 · 当前工程已有同名活动小组数："
                    ),
                    e["group"]["same_name_existing_count"],
                ));
            }
        }
        "rename" => {
            lines.push(format!(
                "{}  {} ({}) → {} · {proj} (v{gver})",
                tr("Rename project group", "修改小组名称"),
                label(&e["group"]["before_name"]),
                label(&e["group"]["group_id"]),
                label(&e["group"]["name"]),
            ));
        }
        "archive" => {
            lines.push(format!(
                "{}  {} ({}) · {proj} (v{gver})",
                tr("Archive project group", "归档项目小组"),
                label(&e["group"]["name"]),
                label(&e["group"]["group_id"]),
            ));
        }
        "members" => {
            lines.push(format!(
                "{}  {} ({}) · {proj} ({} → {} {}, v{gver})",
                tr("Update group members & contact", "调整小组成员与联络人"),
                label(&e["group"]["name"]),
                label(&e["group"]["group_id"]),
                e["group"]["before_members_count"],
                e["group"]["after_members_count"],
                tr("members", "人"),
            ));
        }
        "move" => {
            lines.push(format!(
                "{}  {} · {} ({}) → {} ({}) · {proj} (v{gver})",
                tr("Move member between groups", "跨小组调动成员"),
                person_tag(&e["moved_member"]),
                label(&e["from_group"]["name"]),
                label(&e["from_group"]["group_id"]),
                label(&e["group"]["name"]),
                label(&e["group"]["group_id"]),
            ));
            if e["contact_summary"]["source_contact_cleared"] == true {
                lines.push(
                    tr(
                        "Source group contact cleared because contact moved out",
                        "转出成员原为来源组联络人，转出后来源组联络人自动清空",
                    )
                    .into(),
                );
            }
        }
        "assign" => {
            let after_g = if e["group"]["group_id"] == "ungrouped" {
                tr("Ungrouped", "未分组").to_owned()
            } else {
                format!(
                    "{} ({})",
                    label(&e["group"]["name"]),
                    label(&e["group"]["group_id"])
                )
            };
            let before_g = if e["work_order"]["before_group_id"] == "ungrouped" {
                tr("Ungrouped", "未分组").to_owned()
            } else {
                format!(
                    "{} ({})",
                    label(&e["work_order"]["before_group_name"]),
                    label(&e["work_order"]["before_group_id"])
                )
            };
            lines.push(format!(
                "{}  {} ({}) · {before_g} → {after_g} · {proj}",
                tr("Assign work order to group", "工单归组"),
                label(&e["work_order"]["id"]),
                label(&e["work_order"]["outcome"]),
            ));
            let collabs = items(&e["collaborators"]);
            if !collabs.is_empty() {
                let c_txt = collabs
                    .iter()
                    .map(|c| format!("{} ({})", label(&c["name"]), label(&c["group_id"])))
                    .collect::<Vec<_>>()
                    .join(", ");
                lines.push(format!(
                    "{}  {c_txt}",
                    tr("Collaborating groups", "协作小组"),
                ));
            }
        }
        _ => {}
    }

    if e["member_movements"].is_object() {
        let added = items(&e["member_movements"]["added"]);
        if !added.is_empty() {
            let txt = added
                .iter()
                .map(|m| {
                    let src = if m["from"] == "ungrouped" {
                        tr("from ungrouped", "原未分组").to_owned()
                    } else {
                        let gs = items(&m["existing_groups"])
                            .iter()
                            .map(|g| label(&g["group_id"]))
                            .collect::<Vec<_>>()
                            .join("+");
                        format!("{} {gs}", tr("also in", "兼属"))
                    };
                    format!("{} ({src})", person_tag(m))
                })
                .collect::<Vec<_>>()
                .join(", ");
            lines.push(format!("{}  {txt}", tr("Joining group", "转入成员")));
        }
        let removed = items(&e["member_movements"]["removed"]);
        if !removed.is_empty() {
            let txt = removed
                .iter()
                .map(|m| {
                    let dst = if m["destination"] == "ungrouped" {
                        tr("→ ungrouped", "→ 未分组").to_owned()
                    } else {
                        let gs = items(&m["remaining_groups"])
                            .iter()
                            .map(|g| label(&g["group_id"]))
                            .collect::<Vec<_>>()
                            .join("+");
                        format!("{} {gs}", tr("remains in", "保留于"))
                    };
                    format!("{} ({dst})", person_tag(m))
                })
                .collect::<Vec<_>>()
                .join(", ");
            lines.push(format!("{}  {txt}", tr("Leaving group", "移出成员")));
        }
    }

    if e["contact_summary"].is_object() && text(&e["action"]) != "move" {
        let cs = &e["contact_summary"];
        let before_c = if cs["before"].is_object() {
            person_tag(&cs["before"])
        } else {
            tr("none", "无").into()
        };
        let after_c = if cs["after"].is_object() {
            person_tag(&cs["after"])
        } else {
            tr("none", "无").into()
        };
        if before_c != after_c || cs["after"].is_object() {
            lines.push(format!(
                "{}  {before_c} → {after_c}",
                tr("Group contact", "小组联络人"),
            ));
        }
    }

    let linked = items(&e["linked_orders"]);
    if !linked.is_empty() {
        let sample = linked
            .iter()
            .take(5)
            .map(|o| format!("{} ({})", label(&o["id"]), label(&o["state"])))
            .collect::<Vec<_>>()
            .join(", ");
        lines.push(format!(
            "{} ({})  {sample}",
            tr("Linked open orders", "关联未结工单"),
            e["linked_orders_total"],
        ));
    }

    lines.push(
        tr(
            "Collaboration metadata only · grants no project role and triggers 0 runs",
            "仅变更项目内编组协作元数据 · 不授予项目职责，0 次工程运行",
        )
        .into(),
    );
}

pub(super) fn receipt(item: &Value) -> String {
    let proj = label(&item["project"]);
    let gid = label(&item["group_id"]);
    let gname = label(&item["group_name"]);
    let gver = &item["group_version"];
    match text(&item["action"]) {
        "create" => format!(
            "{} {gname} ({gid}) · {proj} · v{gver}",
            tr("Created group", "已新建小组"),
        ),
        "rename" => format!(
            "{} {gname} ({gid}) · {proj} · v{gver}",
            tr("Renamed group", "已改名小组"),
        ),
        "archive" => format!(
            "{} {gname} ({gid}) · {proj} · v{gver}",
            tr("Archived group", "已归档小组"),
        ),
        "members" => format!(
            "{} {gname} ({gid}) · {proj} · v{gver}",
            tr("Updated group members", "已更新小组成员"),
        ),
        "move" => format!(
            "{} #{} · {} → {gid} · {proj} · v{gver}",
            tr("Moved group member", "已跨组调动成员"),
            label(&item["member"]),
            label(&item["from_group_id"]),
        ),
        "assign" => format!(
            "{} {} → {gid} · {proj} · v{gver}",
            tr("Assigned order group", "已更新工单归组"),
            label(&item["order_id"]),
        ),
        _ => format!("{} {gid} · {proj}", tr("Group updated", "已更新小组")),
    }
}
