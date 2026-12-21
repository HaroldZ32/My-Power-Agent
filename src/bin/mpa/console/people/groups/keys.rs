use super::*;

impl App {
    pub(in crate::console::people) fn group_key(&mut self, key: KeyEvent) -> Option<(Op, String)> {
        use KeyCode::*;
        let ask = self.capability("work.links.v1");
        let state = self.people.groups.as_mut()?;
        let row = self
            .rows
            .get(self.selected)
            .map(|r| r.id.as_str())
            .unwrap_or_default();
        if state.editing() && key.code == Esc {
            state.mode = Mode::Browse;
            self.selected = state.focus;
            self.reset();
            return None;
        }
        if let Mode::Filter(editor) = &mut state.mode {
            if key.code == Enter {
                state.filter = editor.text.trim().to_owned();
                state.mode = Mode::Browse;
                self.selected = 0;
            } else {
                editor.edit(key.code);
            }
            self.reset();
            return None;
        }
        if let Mode::Name { editor, create } = &mut state.mode {
            if key.code == Enter {
                let name = editor.text.trim().to_owned();
                if name.is_empty() {
                    return None;
                }
                if *create {
                    state.mode = Mode::Members {
                        name: Some(name),
                        selected: BTreeSet::new(),
                        contact: None,
                    };
                    self.selected = 0;
                } else {
                    return state
                        .preview(json!({"kind":"rename","group_id":state.id(),"name":name}));
                }
            } else {
                editor.edit(key.code);
            }
            self.reset();
            return None;
        }
        if state.editing() {
            let last = self.rows.len().saturating_sub(1);
            match key.code {
                Up => self.selected = self.selected.saturating_sub(1),
                Down => self.selected = (self.selected + 1).min(last),
                Home => self.selected = 0,
                End => self.selected = last,
                PageDown => {
                    self.scroll = self.scroll.saturating_add(self.detail_step.max(1));
                    return None;
                }
                PageUp => {
                    self.scroll = self.scroll.saturating_sub(self.detail_step.max(1));
                    return None;
                }
                _ => {
                    let action = state.edit_key(key.code, self.selected);
                    self.reset();
                    return action;
                }
            }
            self.scroll = 0;
            return None;
        }
        state.focus = self.selected;
        state.last_receipt = None;
        let detail = &state.detail;
        let member = items(&detail["members"])
            .iter()
            .find(|m| row.strip_prefix("member:") == m["agent_id"].as_str());
        let order = ["orders", "collaborating", "order_history"]
            .iter()
            .flat_map(|k| items(&detail[*k]))
            .find(|o| row.split_once(':').map(|(_, id)| id) == o["order_id"].as_str());
        match key.code {
            Char('/') if state.id().is_empty() => {
                let mut editor = Editor::default();
                editor.insert(&state.filter);
                state.mode = Mode::Filter(editor);
            }
            Char('f' | 'F') if state.id().is_empty() => {
                state.archived = match state.archived {
                    None => Some(false),
                    Some(false) => Some(true),
                    Some(true) => None,
                };
            }
            Char('x' | 'X') if state.id().is_empty() => {
                state.filter.clear();
                state.archived = None;
            }
            Char('?') => {
                self.dialog=Some(Dialog::Notice(tr(
                   "/ Group or member · F Active / archived / all · X Clear filters in list\nN Create · E Rename · M Members · T Move selected member\nG Assign selected order · X Archive · D Group list\nSpace toggles members or collaborators. C sets or clears a contact.\nEnter reviews. Only Y saves. Esc cancels. R refreshes.\nContacts do not receive project permissions.",
                   "/ 查组或组员 · F 在用 / 归档 / 全部 · 列表中 X 清除筛选\nN 新建 · E 改名 · M 成员 · T 调动所选成员\nG 分配所选工单 · X 归档 · D 小组列表\n空格选择成员或协作组，C 设置或清除联络人。\nEnter 核对，Y 确认保存，Esc 取消，R 刷新。\n联络人不会获得工程管理权限。"
                ).into()));
                return None;
            }
            Enter if row.starts_with("group:") => {
                return group_route(&state.list, row.strip_prefix("group:"))
            }
            Enter if member.is_some() => {
                let m = member?;
                return request(
                    json!({"action":"people.workspace","project":state.list["project"],
                    "instance":state.list["instance"],"agent_id":m["agent_id"],"identity":m["identity"]}),
                    true,
                );
            }
            Enter if order.is_some() => return order_link(order?),
            Char('a' | 'A') if ask && !state.id().is_empty() => {
                return Some((
                    Op::Work,
                    json!({"view":"ask","project":state.list["project"],
                  "instance":state.list["instance"],"group_id":state.id()})
                    .to_string(),
                ))
            }
            Char('d' | 'D') if !state.id().is_empty() => return group_route(&state.list, None),
            Char('d' | 'D') => return request(Panel::default().query, true),
            Char('n' | 'N') if matches!(text(&state.list["status"]), "active" | "paused") => {
                state.mode = Mode::Name {
                    editor: Editor::default(),
                    create: true,
                };
            }
            Char('e' | 'E') if state.editable() => {
                let mut editor = Editor::default();
                editor.insert(text(&detail["group"]["name"]));
                state.mode = Mode::Name {
                    editor,
                    create: false,
                };
            }
            Char('m' | 'M') if state.editable() => {
                state.mode = Mode::Members {
                    name: None,
                    selected: items(&detail["members"])
                        .iter()
                        .map(|m| text(&m["agent_id"]).to_owned())
                        .collect(),
                    contact: detail["group"]["contact"].as_str().map(str::to_owned),
                };
            }
            Char('x' | 'X') if state.editable() => {
                return state.preview(json!({"kind":"archive","group_id":state.id()}));
            }
            Char('t' | 'T') if state.editable() && member.is_some() => {
                state.mode = Mode::Move {
                    member: member?.clone(),
                };
            }
            Char('g' | 'G')
                if row.starts_with("order:") && order.is_some_and(|o| o["closed"] != true) =>
            {
                let order = order?;
                let target = order["suggested_group"]
                    .as_str()
                    .unwrap_or_else(|| text(&order["group_id"]));
                state.mode = Mode::Assign {
                    order: order.clone(),
                    others: items(&order["collaborators"])
                        .iter()
                        .filter(|id| {
                            items(&state.list["groups"])
                                .iter()
                                .any(|g| g["group_id"] == **id && g["archived"] != true)
                        })
                        .map(|v| text(v).to_owned())
                        .collect(),
                };
                self.selected = state
                    .destination()
                    .iter()
                    .position(|g| g["group_id"] == target)
                    .unwrap_or_default();
                self.reset();
                return None;
            }
            _ => return None,
        }
        self.selected = 0;
        self.reset();
        None
    }
}

impl Groups {
    fn edit_key(&mut self, key: KeyCode, index: usize) -> Option<(Op, String)> {
        use KeyCode::*;
        let id = self.id().to_owned();
        let choice = self
            .destination()
            .get(index)
            .map(|v| text(&v["group_id"]).to_owned());
        let plan = match &mut self.mode {
            Mode::Members {
                name,
                selected,
                contact,
            } => {
                let roster = items(&self.list["roster"]);
                if key == Enter {
                    let members = roster
                        .iter()
                        .filter(|m| selected.contains(text(&m["agent_id"])))
                        .map(reference)
                        .collect::<Vec<_>>();
                    if let Some(name) = name {
                        json!({"kind":"create","name":name,"members":members,"contact":contact})
                    } else {
                        json!({"kind":"members","group_id":id,"members":members,"contact":contact})
                    }
                } else {
                    let agent = text(&roster.get(index)?["agent_id"]);
                    match key {
                        Char(' ') => {
                            if !selected.insert(agent.into()) {
                                selected.remove(agent);
                                if contact.as_deref() == Some(agent) {
                                    *contact = None;
                                }
                            }
                        }
                        Char('c' | 'C') => {
                            if contact.as_deref() == Some(agent) {
                                *contact = None;
                            } else {
                                selected.insert(agent.into());
                                *contact = Some(agent.into());
                            }
                        }
                        _ => (),
                    }
                    return None;
                }
            }
            Mode::Move { member } if key == Enter => {
                json!({"kind":"move","from":id,"group_id":choice?,"member":reference(member)})
            }
            Mode::Assign { order, others } => {
                let target = choice?;
                if key == Char(' ') && target != "ungrouped" && !others.insert(target.clone()) {
                    others.remove(&target);
                }
                if key != Enter {
                    return None;
                }
                let collaborators = others.iter().filter(|g| *g != &target).collect::<Vec<_>>();
                json!({"kind":"assign","group_id":target,"order_id":order["order_id"],"collaborators":collaborators})
            }
            Mode::Review { apply, .. } if matches!(key, Char('y' | 'Y')) => {
                let request = apply.clone();
                return self.command(request);
            }
            _ => return None,
        };
        self.preview(plan)
    }
}
