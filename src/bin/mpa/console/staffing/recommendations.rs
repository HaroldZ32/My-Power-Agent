//! Local recommendations are editable picks. Only a second, ordinary
//! staffing review can commit seats. Existing seats go to the model panel.
use super::*;

pub(in crate::console) fn recommend_hint(raw: &str) -> bool {
    matches!(
        raw.trim()
            .trim_end_matches(['。', '.'])
            .to_ascii_lowercase()
            .as_str(),
        "看看谁有空，给我安排一个负责人和两名工程成员"
            | "看看谁有空,给我安排一个负责人和两名工程成员"
            | "推荐团队"
            | "推荐人选"
            | "recommend a team"
            | "suggest a team"
            | "/recommend"
    )
}

impl Panel {
    pub(super) fn suggestion_request(&self) -> Value {
        let mut request = self.request("recommend");
        let mut plan = json!({"kind":"recommend","reserved":self.add.iter().map(|p| &p["agent"]).collect::<Vec<_>>()});
        if self.need["id"].is_string() {
            plan["need_id"] = self.need["id"].clone();
        } else {
            plan["members"] = json!(self.wanted.unwrap_or(2));
        }
        if !self.leader.is_empty() {
            plan["leader"] = json!(self.leader);
        }
        request["plan"] = plan;
        request
    }

    pub(in crate::console) fn suggest(&mut self) -> Dispatch {
        self.send(self.suggestion_request())
    }

    pub(super) fn adjust_target(&mut self, raw: &str) -> Dispatch {
        let Ok(n @ 0..) = raw.parse::<i64>() else {
            return self.error(tr(
                "Enter a nonnegative number of people",
                "人数请输入非负整数",
            ));
        };
        self.wanted = Some(n);
        self.suggest()
    }

    pub(super) fn suggestion_key(&mut self, key: KeyCode) -> Dispatch {
        use KeyCode::*;
        match key {
            Left | Right => {
                let count = self.count().max(1);
                self.selection = (self.selection + if key == Left { count - 1 } else { 1 }) % count;
                self.scroll = 0;
            }
            Char('c') if !self.need.is_object() => self.edit("target", String::new()),
            Char('n') => {
                self.page = Page::Team;
                self.selection = 0;
                self.edit("id", String::new());
            }
            Enter => {
                let proposal = &self.view["suggestion"];
                if !proposal.is_object() {
                    return self.error(tr(
                        "n New member · M Models · Esc Wait",
                        "n 新成员 · M 配模型 · Esc 等待",
                    ));
                }
                if let Some(id) = proposal["leader"].as_str() {
                    self.leader = id.to_owned();
                }
                self.add.extend_from_slice(items(&proposal["add"]));
                self.page = Page::Team;
                self.selection = 0;
                self.scroll = 0;
                self.message = tr(
                    "l/m Edit · Enter Review · ⌫ Undo",
                    "l/m 改选 · 回车核对 · ⌫ 移除",
                )
                .into();
            }
            _ => (),
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recommend_panel_only_edits_the_requested_headcount() {
        let mut p = Panel::default();
        for key in [KeyCode::Char('b'), KeyCode::Char('p'), KeyCode::Delete] {
            assert!(p.suggestion_key(key).is_none());
            assert!(p.editor.is_none());
        }
        p.adjust_target("4");
        assert_eq!(
            p.suggestion_request()["plan"],
            json!({"kind":"recommend","members":4,"reserved":[]})
        );
    }
}
