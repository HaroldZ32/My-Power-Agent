use super::*;
use unicode_segmentation::UnicodeSegmentation;

pub(in crate::console) fn visible(value: &str) -> String {
    value
        .chars()
        .filter(|c| {
            *c == '\n'
                || !(c.is_control()
                    || matches!(*c,'\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}'))
        })
        .collect()
}

pub(super) fn wrapped(editor: &Editor, width: usize) -> (Vec<String>, usize, usize) {
    let mut lines = vec![String::new()];
    let (mut x, mut cursor) = (0, (0, 0));
    for (i, g) in editor.text.grapheme_indices(true) {
        let w = Line::from(g).width();
        if g != "\n" && x + w > width {
            lines.push(String::new());
            x = 0;
        }
        if i <= editor.cursor {
            cursor = (x, lines.len() - 1);
        }
        if g == "\n" {
            lines.push(String::new());
            x = 0;
        } else {
            lines.last_mut().unwrap().push_str(g);
            x += w;
        }
    }
    if editor.cursor == editor.text.len() {
        if x >= width {
            lines.push(String::new());
            x = 0;
        }
        cursor = (x, lines.len() - 1);
    }
    (lines, cursor.0, cursor.1)
}

impl App {
    pub(super) fn draw_composer(&mut self, f: &mut Frame, body: Rect, hint: Rect, footer: Rect) {
        let (lines, x, y) = wrapped(&self.composer.draft.editor, body.width as usize - 2);
        let height = (lines.len().min(5) as u16 + 2).min(body.height.saturating_sub(3));
        let handoff = self.home_actions();
        let [activity, alert, input] = Layout::vertical([
            Constraint::Fill(1),
            Constraint::Length(u16::from(handoff.is_some())),
            Constraint::Length(height),
        ])
        .areas(body);
        self.timeline(f, activity);
        if let Some(notice) = handoff {
            f.render_widget(Paragraph::new(notice).fg(GOLD).bold(), alert);
        }
        let draft = &self.composer.draft;
        let mode = match draft.action() {
            Action::ModelChat => tr("Send to model", "发送给模型"),
            Action::Private => tr("Local only · no model", "仅本机 · 不调用模型"),
            Action::Chat => tr("Shared message · no model", "共享原话 · 不调用模型"),
            Action::Track => tr("Track a shared matter", "共享待办"),
            _ if draft.review_transfer => tr("Preview before sending", "发送前核对原稿"),
            _ => tr(
                "Local workbench · /home for private chat",
                "本机工作台 · /home 返回私聊",
            ),
        };
        let focused = if self.direct.open() {
            Some(format!(
                "{} · {}",
                self.direct.caption(),
                tr("Only this person", "仅此人")
            ))
        } else if self.personal_home() && draft.action() == Action::Write {
            let m = &self.personal.model;
            Some(if m.is_object() {
                let scope = if self.capability("personal.dispatch.v2") {
                    tr(" · Dispatch v2", " · 派单 v2")
                } else {
                    tr(" · Upgrade daemon to send", " · 请升级守护进程后发送")
                };
                format!(
                    "{} · {} · {}{scope}",
                    text(&m["harness"]),
                    m["model"].as_str().unwrap_or(tr("default", "默认")),
                    tr("Private", "一对一")
                )
            } else {
                tr("Private · model unavailable", "一对一 · 模型不可用").into()
            })
        } else if self.nav.focus.is_object() {
            let focus = &self.nav.focus;
            let key = ["order_id", "agent_id", "group_id", "meeting_id", "project"]
                .into_iter()
                .find_map(|k| focus[k].as_str())
                .unwrap_or_default();
            Some(format!("{} · {key}", tr("Local question", "本机追问")))
        } else {
            None
        };
        let border = panel(focused.as_deref().unwrap_or(mode), ACCENT);
        let inside = border.inner(input);
        f.render_widget(border, input);
        let top = (y + 1).saturating_sub(inside.height as usize);
        self.pointer.add(inside, pointer::Target::Edit(top));
        self.pointer.add(activity, pointer::Target::Read);
        if draft.editor.text.is_empty() {
            f.render_widget(
                Line::from(if self.direct.open() {
                    tr("Private · review before sending", "私人消息 · 发送前核对")
                } else if self.personal_home() && draft.action() == Action::Write {
                    if self.personal.secretary() {
                        tr("Message the secretary…", "发消息给秘书…")
                    } else {
                        tr("Private message…", "一对一消息…")
                    }
                } else if self.nav.focus.is_object() {
                    tr("Ctrl+K · Progress and blockers", "Ctrl+K · 查看进度和阻塞")
                } else {
                    tr(
                        "Write a message or open Ctrl+K",
                        "撰写消息或按 Ctrl+K 打开菜单",
                    )
                })
                .fg(MUTED),
                inside,
            );
        } else {
            let rendered = lines
                .into_iter()
                .skip(top)
                .take(inside.height as usize)
                .map(Line::from)
                .collect::<Vec<_>>();
            f.render_widget(Paragraph::new(rendered), inside);
        }
        if self.dialog.is_none()
            && self.personal.panel.is_none()
            && !self.appearance.showing()
            && self.composer.menu.is_none()
            && self.composer.live.is_empty()
        {
            f.set_cursor_position((inside.x + x as u16, inside.y + (y - top) as u16));
        }
        let narrow = body.width < 60;
        let other;
        let disabled = if self.personal_home() && draft.action() == Action::Write {
            self.send_block()
        } else {
            None
        };
        let status = if !self.notice.is_empty() {
            self.notice.as_str()
        } else if let Some(header) = self
            .personal_home()
            .then(|| self.personal.activity_header())
            .flatten()
        {
            other = header;
            &other
        } else if self.personal_home() && !self.personal.pending.is_empty() {
            tr("Ctrl+O · Pending request", "Ctrl+O · 待处理请求")
        } else if self.personal_home() && !self.personal.other_pending.is_empty() {
            let sender = &self.personal.other_pending[0]["peer"];
            other = format!(
                "Ctrl+O · {} {} · {} #{}",
                self.personal
                    .other_pending
                    .iter()
                    .filter_map(|p| p["count"].as_u64())
                    .sum::<u64>(),
                tr("pending", "待办"),
                view::visible(text(&sender["name"])),
                text(&sender["address"]["id"])
            );
            &other
        } else if let Some(reason) = disabled {
            other = reason;
            &other
        } else if self.composer.disconnected {
            tr("Offline · Ctrl+R reconnect", "已断线 · Ctrl+R 重连")
        } else if !(if self.direct.open() {
            self.direct.reading.following()
        } else if self.personal_home() {
            self.personal.reading.following()
        } else {
            self.composer.reading.following()
        }) {
            tr(
                "Reading history · PgDn to latest",
                "正在阅读历史 · PgDn 到最新",
            )
        } else if self.personal_home() && body.width < 76 {
            tr("? Help  ^F Fold  ^K Search", "? 帮助  ^F 折叠  ^K 搜索")
        } else {
            ""
        };
        f.render_widget(Line::from(status).fg(GOLD), hint);
        let keys = if self.direct.open() {
            if narrow {
                tr(
                    "^D Who  ^A Read  ^K More  Esc",
                    "^D 切换 ^A 已读 ^K 更多 Esc",
                )
            } else {
                tr(
                    "^D Switch  ^A Read  Ctrl+K More  Esc Back",
                    "^D 切换  ^A 已读  Ctrl+K 更多  Esc 返回",
                )
            }
        } else if self.nav.focus.is_object() {
            tr(
                "Enter Ask  ^O Open  Esc Return",
                "Enter 追问 ^O 打开 Esc 返回",
            )
        } else if self.personal_home() {
            if narrow && !draft.editor.text.is_empty() {
                tr(
                    "Enter Send ^D Who ^L Clear ^K",
                    "回车发送 ^D 切换 ^L 清屏 ^K 更多",
                )
            } else if !draft.editor.text.is_empty() {
                tr(
                    " Enter Send   Ctrl+D Switch   Ctrl+L Clear   Ctrl+K More",
                    " Enter 发送   Ctrl+D 切换对话   Ctrl+L 清屏   Ctrl+K 更多",
                )
            } else if narrow {
                tr(
                    "Enter Send ^D Who ^L Clear /",
                    "回车发送 ^D 切换 ^L 清屏 / 更多",
                )
            } else {
                tr(
                    " Enter Send   Ctrl+D Switch   Ctrl+L Clear   / More",
                    " Enter 发送   Ctrl+D 切换对话   Ctrl+L 清屏   / 更多",
                )
            }
        } else if narrow {
            tr(
                "Enter Send  / Menu  ? Help  ^C",
                "回车发送  / 命令  ? 帮助  ^C",
            )
        } else {
            tr(
                " Enter Send   / Menu   Ctrl+P Projects   ? Help",
                " Enter 发送   / 命令   Ctrl+P 项目   ? 帮助",
            )
        };
        if self.personal_home() {
            for (button, target) in [
                ("Ctrl+D", pointer::Target::Contact),
                ("^D", pointer::Target::Contact),
                ("Ctrl+L", pointer::Target::Clear),
                ("^L", pointer::Target::Clear),
                ("Enter", pointer::Target::Send),
                ("回车", pointer::Target::Send),
                ("/", pointer::Target::Commands),
                ("Ctrl+K", pointer::Target::Commands),
                ("^K", pointer::Target::Commands),
            ] {
                self.pointer.button(footer, keys, button, target);
            }
        }
        f.render_widget(Line::from(keys).fg(ACCENT), footer);
        self.draw_choices(f, body);
    }

    pub(super) fn draw_choices(&self, f: &mut Frame, body: Rect) {
        if let Some(menu) = &self.composer.menu {
            let h = (body.height + 1).min(12);
            let popup = Rect::new(body.x, body.bottom() - h.min(body.height), body.width, h);
            f.render_widget(Clear, popup);
            let sign = if menu.options.first().is_some_and(|(_, choice)| {
                matches!(
                    choice,
                    composer::Choice::Personal(
                        personal::Operation::Decisions | personal::Operation::Inspect,
                        _
                    )
                )
            }) {
                tr("Pending ", "待办 ")
            } else if menu.options.first().is_some_and(|(_, choice)| {
                matches!(choice, composer::Choice::Perform(Op::BriefingPick(_)))
            }) {
                tr("Briefing ", "简报事项 ")
            } else if menu.options.first().is_some_and(|(_, choice)| {
                matches!(choice, composer::Choice::Perform(Op::Conflict(_)))
            }) {
                tr("Schedule ", "协调选项 ")
            } else if menu.options.first().is_some_and(|(_, choice)| {
                matches!(
                    choice,
                    composer::Choice::Personal(
                        personal::Operation::Evidence | personal::Operation::MoreRecords,
                        _
                    )
                )
            }) {
                tr("Receipts ", "回执记录 ")
            } else if matches!(
                menu.options.first(),
                Some((_, composer::Choice::Related(..)))
            ) {
                tr("Related work ", "关联工作 ")
            } else if matches!(
                menu.options.first(),
                Some((_, composer::Choice::Suggestion(_)))
            ) {
                tr("Follow-up suggestions ", "追问建议 ")
            } else if menu.contacts {
                tr("Contact ", "联系人 ")
            } else if menu.mention {
                "@"
            } else {
                "/"
            };
            let hits = menu.matches();
            let hint = if matches!(hits.get(menu.selected), Some((_, composer::Choice::Exit)))
                && !self.exit_selected(menu)
            {
                tr("Tab then Enter to quit", "Tab 选择后回车退出")
            } else {
                tr("↑↓ Enter  Esc Cancel", "↑↓ 回车 Esc 取消")
            };
            let title = format!("{sign}{}  ·  {hint}", menu.query);
            // Clear resets both colors, including the foreground inherited
            // from the page. Paint ordinary rows and the empty state too.
            let border = panel(&title, ACCENT).bg(INK).fg(Color::Rgb(235, 241, 248));
            self.pointer.frame();
            let area = border.inner(popup);
            self.pointer.add(
                Rect::new(popup.x, popup.y, popup.width, 1),
                pointer::Target::Close,
            );
            if hits.is_empty() {
                f.render_widget(
                    Paragraph::new(tr("No match · Esc to return", "无匹配项，按 Esc 返回"))
                        .block(border),
                    popup,
                );
            } else {
                let mut state = ListState::default().with_selected(Some(menu.selected));
                let rows = hits.iter().map(|(title, _)| ListItem::new(title.as_str()));
                f.render_stateful_widget(
                    List::new(rows)
                        .block(border)
                        .highlight_symbol("› ")
                        .highlight_style(Style::new().fg(INK).bg(ACCENT).bold()),
                    popup,
                    &mut state,
                );
                for (i, (name, _)) in hits
                    .iter()
                    .enumerate()
                    .skip(state.offset())
                    .take(area.height as usize)
                {
                    self.pointer.add(
                        Rect::new(area.x, area.y + (i - state.offset()) as u16, area.width, 1),
                        pointer::Target::Menu(i, name.clone()),
                    )
                }
            }
        }
    }

    fn timeline(&mut self, f: &mut Frame, rect: Rect) {
        use reading::Section;
        let mut sections = Vec::new();
        let accent = Style::new().fg(ACCENT);
        let muted = Style::new().fg(MUTED);
        if self.direct.open() {
            if self.direct.messages.is_empty() {
                sections.push(Section::new(
                    "welcome".into(),
                    tr("No private messages yet.", "还没有私信。"),
                    muted,
                ));
            }
            for mail in &self.direct.messages {
                let sender = if mail["recipient"] == true {
                    self.direct.caption()
                } else {
                    tr("You", "你").to_owned()
                };
                let read = if mail["recipient"] == true {
                    mail["read_ms"].is_number()
                } else {
                    mail["to"][0]["read_ms"].is_number()
                };
                let receipt = if read {
                    tr("Read", "已读")
                } else if mail["recipient"] == true {
                    tr("Unread", "未读")
                } else {
                    tr("Delivered", "已投递")
                };
                let id = text(&mail["message_id"]);
                sections.push(Section::new(
                    format!("{id}/sender"),
                    format!(
                        "{sender} · {} · {receipt}",
                        conversation::time_label(mail["created_ms"].as_i64().unwrap_or_default())
                    ),
                    accent,
                ));
                sections.push(
                    Section::new(
                        format!("{id}/body"),
                        visible(text(&mail["text"])),
                        Style::new(),
                    )
                    .message(format!("#{} {sender}", mail["seq"])),
                );
                let link = &mail["reference"];
                if link["progress"].is_object() {
                    sections.push(Section::new(
                        format!("{id}/progress"),
                        format!(
                            "{} · {} · {}",
                            visible(text(&link["source"]["project"])),
                            visible(text(&link["source"]["order_id"])),
                            conversation::cards::order_phase(&link["progress"])
                        ),
                        accent,
                    ));
                }
            }
            f.render_widget(self.direct.reading.render(sections, rect), rect);
            return;
        }
        if self.personal_home() {
            let active = self.personal.active();
            let hint = self.personal.escape_hint();
            let now = matter_progress::now();
            for turn in self.personal.visible() {
                let id = text(&turn["request_id"]);
                let seq = &turn["seq"];
                if !turn["result_event"].is_number() {
                    let you = tr("You", "你");
                    sections.push(Section::new(format!("{id}/user"), you, accent.bold()));
                    sections.push(
                        Section::new(
                            format!("{id}/text"),
                            visible(text(&turn["text"])),
                            Style::new(),
                        )
                        .message(format!("#{seq} {you}")),
                    );
                }
                let mut logs = Vec::new();
                // Coalesce identical log lines, keeping other views, requests,
                // versions and times separate. Evidence keeps every call ID.
                let logs_at = |call: &Value| {
                    conversation::time_label(call["observed_ms"].as_i64().unwrap_or_default())
                };
                for group in items(&turn["calls"]).chunk_by(|a, b| {
                    ["tool", "state", "source", "input_version", "request"]
                        .iter()
                        .all(|&key| a[key] == b[key])
                        && logs_at(a) == logs_at(b)
                }) {
                    let call = &group[0];
                    let count = if group.len() > 1 {
                        format!(" ×{}", group.len())
                    } else {
                        String::new()
                    };
                    let source = &call["source"];
                    if source["kind"] == "assignment" {
                        let state = match text(&call["state"]) {
                            "registered" => tr("Assignment registered", "交办已登记"),
                            "revised" => tr("Assignment revised", "交办已修订"),
                            "withdrawn" => tr("Assignment withdrawn", "交办已撤回"),
                            "already_issued" => tr("Order already issued", "已有工单"),
                            "verified" => tr("Assignments checked", "已查询交办"),
                            _ => tr("Assignment receipt", "交办回执"),
                        };
                        logs.push(format!("{state} · {}{count}", logs_at(call)));
                        continue;
                    }
                    let issuer = if call["state"] == "verified" {
                        tr("Verified", "已核实")
                    } else {
                        tr("Tool", "工具")
                    };
                    logs.push(format!(
                        "{} · {} · {} {} · {}{count}",
                        issuer,
                        visible(text(&call["tool"])),
                        visible(text(&source["project"])),
                        visible(requests::topic(text(&source["view"]))),
                        logs_at(call)
                    ));
                }
                if !logs.is_empty() {
                    sections.push(
                        Section::new(format!("{id}/log"), logs.join("\n"), muted)
                            .foldable(format!("#{seq} {}", tr("Tool log", "工具日志"))),
                    );
                }
                if turn["business"].is_object() {
                    sections.push(
                        Section::new(
                            format!("{id}/receipt"),
                            requests::receipt(&turn["business"]),
                            Style::new(),
                        )
                        .foldable(format!("#{seq} {}", tr("Receipt", "回执"))),
                    );
                }
                let handoffs = items(&turn["assignment_handoffs"]);
                for (i, update) in items(&turn["dispatch_updates"]).iter().enumerate() {
                    let reason = update["reason"]
                        .as_str()
                        .or_else(|| update["blocked"].as_str());
                    // The current receipt below the reply supersedes only
                    // this operation's earlier handoff and queue notices.
                    if matches!(
                        text(&update["state"]),
                        "dispatched_to_manager" | "READY" | "issued"
                    ) && reason.is_none()
                        && update["operation_id"].is_string()
                        && handoffs.iter().any(|h| {
                            h["operation_id"] == update["operation_id"]
                                && h["order_id"].is_string()
                                && (update["goal"].is_null() || update["goal"] == h["order_id"])
                        })
                    {
                        continue;
                    }
                    let status = match text(&update["state"]) {
                        "dispatched_to_manager" => {
                            tr("Referred to the manager for a decision", "已转交总经理决定")
                        }
                        "blocked" => tr("Waiting", "等待处理"),
                        "denied" => tr("Declined", "未获授权"),
                        "needs_review" => tr("Review required", "待核对"),
                        "reconcile" => tr("Check receipt", "待对账"),
                        "registered" => tr("Registered", "已登记"),
                        "DRAFT" => tr("Registered draft", "已登记草稿"),
                        "READY" if reason.is_none() => {
                            tr("Order queued at dispatch", "签发时已入队")
                        }
                        "READY" | "issued" => tr("Order issued", "已建单"),
                        value => value,
                    };
                    let mut parts = vec![
                        tr("Dispatch", "交办"),
                        text(&update["operation_id"]),
                        status,
                    ];
                    if let Some(goal) = update["goal"].as_str() {
                        parts.push(goal)
                    }
                    if let Some(reason) = reason.filter(|r| *r != "draft") {
                        parts.push(matter_progress::reason(reason))
                    }
                    sections.push(Section::new(
                        format!("{id}/dispatch/{i}"),
                        visible(&parts.join(" · ")),
                        Style::new(),
                    ));
                }
                for (i, item) in items(&turn["inquiry_answers"]).iter().enumerate() {
                    let role = tr("Leader reply", "负责人答复");
                    sections.push(Section::new(
                        format!("{id}/leader/{i}"),
                        format!(
                            "{} · {} · {} #{} · {}",
                            role,
                            visible(text(&item["project"])),
                            visible(text(&item["name"])),
                            text(&item["id"]),
                            item["observed_ms"]
                        ),
                        accent,
                    ));
                    sections.push(
                        Section::new(
                            format!("{id}/inquiry/{i}"),
                            visible(text(&item["text"])),
                            Style::new(),
                        )
                        .message(format!("#{seq} {role} {}", i + 1)),
                    );
                }
                let label =
                    matter_progress::label(turn, hint == Some(id), self.personal.secretary());
                sections.push(Section::new(format!("{id}/status"), label, accent.bold()));
                if turn["order_receipt"].is_object() {
                    sections.push(Section::new(
                        format!("{id}/order"),
                        requests::order_update(&turn["order_receipt"]),
                        Style::new(),
                    ));
                }
                let activity = self.personal.activities(id);
                for (reference, detail) in activity {
                    sections.push(Section::new(
                        format!("{id}/activity/{reference}"),
                        detail,
                        accent,
                    ));
                }
                let details = matter_progress::details(turn, now);
                if !details.is_empty() {
                    sections.push(Section::new(
                        format!("{id}/progress"),
                        details,
                        if turn["progress"]["stage"] == "reconcile" {
                            Style::new().fg(GOLD)
                        } else {
                            muted
                        },
                    ));
                }
                let value = turn["answer"]
                    .as_str()
                    .or_else(|| match turn["reason"].as_str() {
                        Some("review_required_after_upgrade") => Some(tr(
                            "Review the original receipt. No automatic retry after upgrade.",
                            "升级后未重发，请核对原始回执。",
                        )),
                        Some("agy_effort_requires_gemini") => Some(tr(
                            "AGY host login requires default effort. Keep the model ID and clear the separate effort setting.",
                            "AGY 当前登录方式不支持单独指定推理强度。保留模型 ID，将强度重置为宿主默认。",
                        )),
                        Some("host_effort_not_offered" | "host_effort_rejected" | "host_effort_mismatch") => Some(tr(
                            "The host could not apply the requested effort. Check the levels offered for this model and login.",
                            "宿主无法应用指定的推理强度，请核对该账号和模型支持的档位。",
                        )),
                        Some("native_input_cancelled") => Some(tr(
                            "Question cancelled or unavailable. No answer sent.",
                            "宿主提问已取消或不可用，未发送答案。",
                        )),
                        Some("secretary_no_progress_loop") => Some(tr(
                            "The same actions kept returning identical results. The secretary stopped the loop. Earlier receipts remain available.",
                            "秘书重复执行相同操作，结果一直没变，已停止循环。此前的办理回执仍可查看。",
                        )),
                        Some("lookup_no_progress_loop") => Some(tr(
                            "Stopped repeated identical query with no new progress; existing result unchanged or missing filter/page.",
                            "相同范围与参数的查询连续无进展，已停止重复循环；现有证据未变，如需更多信息请指明页码、筛选条件或范围。",
                        )),
                        other => other.map(matter_progress::reason),
                    })
                    .unwrap_or(if turn["status"] == "generating" && active == Some(id) {
                        &self.personal.live
                    } else {
                        ""
                    });
                if value.is_empty()
                    && self.personal.secretary()
                    && !self.personal.pending.iter().any(|q| q["turn"] == id)
                {
                    if let Some(received) = matter_progress::acknowledgement(turn) {
                        sections.push(Section::new(format!("{id}/reply"), received, muted));
                    }
                } else if !value.is_empty() {
                    sections.push(
                        Section::new(format!("{id}/reply"), visible(value), Style::new())
                            .message(format!("#{seq} {}", tr("Reply", "答复"))),
                    );
                }
                for created in items(&turn["assignment_projects"]) {
                    let state = if created["changed"] == true {
                        format!(
                            "{} {}",
                            tr(
                                "Target changed. Check the original receipt. Current request",
                                "目标已变，请核对原回执。当前申请"
                            ),
                            visible(text(&created["requested"]))
                        )
                    } else if created["verified"] != true {
                        tr(
                            "Creation stopped. No automatic retry.",
                            "建项已停止，不会自动重建。",
                        )
                        .to_owned()
                    } else if created["gap"] == "board_approval_required" {
                        tr(
                            "Created. Enable this project's board to continue staffing.",
                            "已建项。配队前需另行启用此项目看板。",
                        )
                        .to_owned()
                    } else {
                        tr("Project created", "已建项").to_owned()
                    };
                    sections.push(Section::new(
                        format!("{id}/project/{}", text(&created["assignment_ref"])),
                        format!(
                            "{} {} · {} {} · {}",
                            tr("Item", "分项"),
                            created["item"],
                            visible(text(&created["project"])),
                            visible(text(&created["project_ref"])),
                            state
                        ),
                        accent,
                    ));
                }
                for handoff in handoffs {
                    if let Some(order) = handoff["order_id"].as_str() {
                        let route = match text(&handoff["route"]) {
                            "manager" => tr("Dispatched by manager", "总经理已派工"),
                            "secretary_direct" => tr("Approved direct dispatch", "秘书直派已获批"),
                            _ => tr("Order issued", "已签发工单"),
                        };
                        sections.push(Section::new(
                            format!("{id}/handoff/{}", text(&handoff["assignment_ref"])),
                            format!(
                                "{} · {} · {} {} · {route} · {} · {}",
                                tr("Latest receipt", "最新回执"),
                                visible(text(&handoff["project"])),
                                tr("Item", "分项"),
                                handoff["item"],
                                visible(order),
                                if handoff["local_status"].is_object() {
                                    matter_progress::execution(&handoff["local_status"]).into()
                                } else if handoff["progress"].is_object() {
                                    conversation::cards::order_phase(&handoff["progress"])
                                } else if handoff["claimed"] == true {
                                    tr("Claim recorded", "已有领取记录").into()
                                } else if handoff["claimed"] == false {
                                    tr("No claim recorded", "尚无领取记录").into()
                                } else {
                                    tr("Claim unverified", "领取情况待核实").into()
                                }
                            ),
                            accent,
                        ));
                        continue;
                    }
                    let gap = match text(&handoff["gap"]) {
                        _ if handoff["execution_change"] == "project" => tr(
                            "Project instance changed. Execution frozen.",
                            "项目实例已变，原开工许可已冻结",
                        ),
                        _ if handoff["execution_change"] == "manager" => tr(
                            "Manager term changed. Execution frozen.",
                            "总经理任期已变，原开工许可已冻结",
                        ),
                        _ if handoff["execution_change"] == "appointment" => tr(
                            "Appointments changed. Execution frozen.",
                            "任命记录已变，原开工许可已冻结",
                        ),
                        _ if handoff["execution_change"] == "scope" => tr(
                            "Goal or scope changed. Execution frozen.",
                            "目标或权限范围已变，原开工许可已冻结",
                        ),
                        "reconcile" => tr(
                            "Check the original receipts before continuing",
                            "请先核对原回执，暂不继续",
                        ),
                        "dispatch_reserved" => {
                            tr("Awaiting the manager's decision", "已预约，待总经理决定")
                        }
                        "paused" => tr("Execution on hold", "暂缓执行"),
                        "" if handoff["execution_choice"] == "record" => tr(
                            "Appointments verified. Goal recorded only.",
                            "任职已核实，目标仅登记",
                        ),
                        "" if handoff["execution_choice"] == "execute" => tr(
                            "Appointments verified. Awaiting manager decision.",
                            "任职已核实，待总经理决定",
                        ),
                        "missing_leader" => tr("Leader needed", "尚缺负责人"),
                        "unanswered" => {
                            tr("Manager questions in Pending", "总经理提问待答，请查看待办")
                        }
                        "clarification_closed" => tr(
                            "Clarification closed. Revise the assignment to continue.",
                            "提问已关闭，需要继续时请修订交办。",
                        ),
                        "pending_approval" => tr(
                            "Review manager proposal in Pending",
                            "请在待办逐席核对总经理提案",
                        ),
                        "staffing_active" => tr("Checking appointments", "人事办理中"),
                        "staffing_complete" => tr("Appointments verified", "团队任职已核实"),
                        "execution_required" => tr("No execution authorized", "尚未授权开工"),
                        "staffing_stopped" => tr("Proposal closed", "提案已关闭"),
                        "incomplete_staffing" => tr("Check appointments", "任职待核实"),
                        "staffing" => tr("Staffing pending", "待配置团队"),
                        other => matter_progress::reason(other),
                    };
                    sections.push(Section::new(
                        format!("{id}/handoff/{}", text(&handoff["assignment_ref"])),
                        format!(
                            "{} · {} {} · {} #{} · {gap}",
                            visible(text(&handoff["project"])),
                            tr("Item", "分项"),
                            handoff["item"],
                            tr("Planning accepted by manager", "规划已由总经理接手"),
                            visible(text(&handoff["manager"]))
                        ),
                        accent,
                    ));
                }
                for followup in items(&turn["followups"]) {
                    let reply = followup["answer"]
                        .as_str()
                        .or_else(|| followup["reason"].as_str().map(matter_progress::reason))
                        .unwrap_or_default();
                    if reply.is_empty() {
                        continue;
                    }
                    sections.push(
                        Section::new(
                            format!("{id}/followup/{}", text(&followup["request"])),
                            visible(reply),
                            Style::new(),
                        )
                        .message(format!("#{seq} {}", tr("Follow-up", "续答"))),
                    );
                }
            }
            for alert in &self.personal.assignment_alerts {
                let project = alert["project"]
                    .as_str()
                    .unwrap_or_else(|| tr("Original request", "原交办"));
                let message=match text(&alert["reason"]){
                    "manager_reply_unknown"=>tr("Manager reply unknown. Check the original operation before dispatching again.","经理回执未知，请先核查原操作，勿重复派工。"),
                    "manager_reply_pending"=>tr("Already sent to the manager. Wait or inspect the original operation.","已发给经理，请等待或核查原操作。"),
                    "manager_changed"=>tr("Manager appointment changed. Check the appointment.","经理任命已变化，请核查任命。"),
                    "manager_expired"=>tr("Manager term ended. Check the appointment.","经理任期已结束，请核查任命。"),
                    "manager_scope"=>tr("Outside the current manager mandate. Check the appointment.","已超出经理权限范围，请核查任命。"),
                    _ if items(&alert["options"]).iter().any(|v|v=="request_direct_review") =>
                        tr("Manager unavailable. Configure the manager, wait, or request direct dispatch for review.",
                           "经理暂不可用，可配置经理、继续等待，或申请直派审批。"),
                    _=>tr("Manager unavailable. Check Settings or wait.","经理暂不可用，可检查配置或继续等待。")
                };
                sections.push(Section::new(
                    format!("assignment/{}", text(&alert["notice_id"])),
                    format!(
                        "{} · {} #{} · {}",
                        visible(project),
                        tr("Manager", "经理"),
                        visible(text(&alert["manager"])),
                        message
                    ),
                    Style::new().fg(GOLD),
                ));
            }
            for (req, state) in self.personal.outbox.rows(&self.personal.peer["address"]) {
                let key = text(&req["request_id"]);
                if self
                    .personal
                    .turns
                    .iter()
                    .any(|t| personal::outbox::verified(req, t))
                {
                    continue;
                }
                sections.push(Section::new(
                    format!("{key}/user"),
                    tr("You", "你"),
                    accent.bold(),
                ));
                sections.push(Section::new(
                    format!("{key}/text"),
                    visible(text(&req["text"])),
                    Style::new(),
                ));
                sections.push(Section::new(format!("{key}/status"), state, muted));
            }
            if sections.is_empty() {
                let welcome = if self.personal.model.is_object() {
                    tr("What would you like to discuss?", "今天想聊什么？")
                } else if !self.personal.secretary() {
                    tr("/profile Choose a chat model", "/profile 选择个人对话模型")
                } else {
                    tr(
                        "Choose a secretary model in Settings",
                        "请在配置中选择秘书模型",
                    )
                };
                sections.push(Section::new("welcome".into(), welcome, muted));
            }
            f.render_widget(self.personal.reading.render(sections, rect), rect);
            return;
        }
        if self.room.messages.is_empty() && !self.nav.focus.is_object() {
            let welcome = if self.projects.is_empty() {
                tr("/new Open a local project", "/new 打开本机项目")
            } else if self.project.is_empty() {
                tr("/project Choose a project", "/project 选择项目")
            } else {
                tr(
                    "Ask for progress or assign a task",
                    "查进度、交办目标或跟进待办",
                )
            };
            sections.push(Section::new("welcome".into(), welcome, accent.bold()));
            sections.push(Section::new(
                "examples".into(),
                tr(
                    "/help Examples  /chat Message",
                    "/help 示例   /chat 共享消息",
                ),
                muted,
            ));
        }
        // Keep the live project view proportional to the visible tail.
        // Paging up can address the entire loaded stream by message ID.
        let start = if self.composer.reading.following() {
            self.room
                .messages
                .len()
                .saturating_sub(rect.height as usize)
        } else {
            0
        };
        for message in &self.room.messages[start..] {
            let id = &message["message_id"];
            let body = &message["body"];
            let staffing = (message["kind"] == "staffing")
                .then(|| format!("{} · /staff", staffing::summary(&body["need"])));
            let value = ["text", "summary", "goal", "title", "reason"]
                .into_iter()
                .find_map(|k| body[k].as_str())
                .or(staffing.as_deref());
            let speaker = match text(&message["kind"]) {
                "inquiry" => tr("Your question", "代问"),
                "inquiry_answer" => tr("Leader's reply", "负责人答复"),
                "user" => tr("You", "你"),
                "reply" => tr("Secretary", "秘书"),
                "confirmation" => tr("Review", "待确认"),
                "receipt" => tr("Receipt", "回执"),
                "decision" => tr("Decision", "决定"),
                "report" => tr("Report", "汇报"),
                "staffing" => tr("Staffing", "补员"),
                "meeting" => tr("Meeting", "会议"),
                "delivery" => tr("Delivery", "交付"),
                _ => tr("Activity", "动态"),
            };
            let mut header = speaker.to_owned();
            if let Some(name) = message["signature"]["display_name"].as_str() {
                header.push_str(&format!(
                    "  {} #{}",
                    visible(name),
                    text(&message["signature"]["agent"])
                ));
            }
            if self.project.is_empty() {
                header.push_str(&format!("  {}", visible(text(&message["project"]))));
            }
            if let Some(ms) = message["created_ms"].as_i64() {
                header.push_str(&format!("  {}", conversation::time_label(ms)));
            }
            sections.push(Section::new(format!("{id}/header"), header, accent.bold()));
            let section = Section::new(
                format!("{id}/body"),
                visible(value.unwrap_or(tr("Esc to inspect", "按 Esc 查看详情"))),
                Style::new(),
            );
            let label = format!("#{id} {speaker}");
            sections.push(match text(&message["kind"]) {
                "receipt" | "log" | "run_log" | "report" => section.foldable(label),
                _ => section.message(label),
            });
        }
        // Keep a single-line summary, independent of the number and length
        // of goals. The full cards stay available without covering the reply.
        let roots = items(&self.data["progress"]["cards"])
            .iter()
            .filter(|v| v["parent"].is_null())
            .count();
        if roots > 0 {
            sections.push(Section::new(
                "goals".into(),
                format!(
                    "{} {roots} · Ctrl+G {}",
                    tr("Goals", "目标"),
                    tr("Details", "详情")
                ),
                Style::new().fg(GOLD),
            ));
        }
        if let Some(card) = self.proposal_summary() {
            sections.push(
                Section::new("proposal".into(), visible(&card), accent)
                    .message(tr("Proposal", "方案").into()),
            );
        }
        if !self.composer.live.is_empty() {
            sections.push(Section::new(
                "generating".into(),
                tr("Secretary · generating", "秘书 · 生成中"),
                accent,
            ));
            sections.push(Section::new(
                "stream".into(),
                visible(&self.composer.live),
                Style::new(),
            ));
        }
        f.render_widget(self.composer.reading.render(sections, rect), rect);
    }
}
