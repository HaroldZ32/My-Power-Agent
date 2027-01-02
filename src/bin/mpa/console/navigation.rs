//! The secretary keeps the only editable conversation. Visiting read-only
//! projections must not move a draft to the project under the cursor.
use super::*;

const TABS: [Tab; 4] = [Tab::Conversation, Tab::Work, Tab::People, Tab::Settings];

#[derive(Default)]
pub(super) struct Navigation {
    pub(super) focus: Value,
    pub(super) stream: Option<agent_channel::admin_client::ProjectEventStream>,
    pub(super) seq: u64,
    pub(super) origin: Option<Box<App>>,
    // Only the secretary's F6 shortcut returns straight from a text review.
    pub(super) text_home: bool,
    pub(super) picker: Editor,
    back: Vec<Page>,
    positions: [Position; 4],
}

#[derive(Default)]
struct Position {
    index: usize,
    id: String,
    scroll: u16,
}

struct Page {
    destination: Tab,
    tab: Tab,
    position: Position,
    browsing: bool,
    work: Option<work::Panel>,
    people: Option<people::Panel>,
}

impl Navigation {
    pub(super) fn invalidate(&mut self) {
        self.text_home = false;
        self.back.clear();
        self.positions = Default::default();
        self.stream = None;
        self.seq = 0;
        if let Some(origin) = &mut self.origin {
            origin.disconnect_views();
        }
    }

    pub(super) fn reset_conversation(&mut self) {
        self.positions[0] = Position::default();
    }

    pub(super) fn drop_project(&mut self, instance: &Value) {
        self.back.retain(|p| {
            p.work
                .as_ref()
                .is_none_or(|w| w.snapshot["instance"] != *instance)
                && p.people
                    .as_ref()
                    .is_none_or(|panel| !panel.includes(instance))
        });
    }
}

// A gap is an explicit request for a new snapshot. The next event may
// start a new sequence, so it cannot be compared with the old stream.
pub(super) fn accept_event(last: &mut u64, seq: u64) -> bool {
    if seq != 0 && seq <= *last {
        return false;
    }
    *last = seq;
    true
}

impl Tab {
    fn position(self) -> Option<usize> {
        TABS.iter().position(|tab| *tab == self)
    }
}

impl App {
    fn position(&self) -> Position {
        Position {
            index: self.selected,
            id: self
                .rows
                .get(self.selected)
                .map(|r| r.id.clone())
                .unwrap_or_default(),
            scroll: self.scroll,
        }
    }

    fn restore(&mut self, position: &Position) {
        let same = self
            .rows
            .iter()
            .position(|row| !position.id.is_empty() && row.id == position.id);
        self.selected = same
            .unwrap_or(position.index)
            .min(self.rows.len().saturating_sub(1));
        self.scroll = if same.is_some() || position.id.is_empty() {
            position.scroll
        } else {
            0
        };
    }

    pub(super) fn switch(&mut self, tab: Tab) {
        if self.tab != tab {
            self.composer.draft.expire_mention();
        }
        if let Some(i) = self.tab.position() {
            self.nav.positions[i] = self.position();
        }
        if !matches!(tab, Tab::Work | Tab::People) {
            self.nav.stream = None;
        }
        self.tab = tab;
        self.selected = 0;
        self.reset();
        if let Some(i) = tab.position() {
            let position = std::mem::take(&mut self.nav.positions[i]);
            self.restore(&position);
        }
    }

    pub(super) fn push_page(&mut self) {
        self.push_for(self.tab);
    }

    fn push_for(&mut self, destination: Tab) {
        if self.nav.back.len() >= 32 {
            self.nav.back.remove(0);
        }
        self.nav.back.push(Page {
            destination,
            tab: self.tab,
            position: self.position(),
            browsing: self.composer.browsing,
            work: (self.tab == Tab::Work).then(|| self.work.clone()),
            people: (self.tab == Tab::People).then(|| self.people.clone()),
        });
    }

    pub(super) fn back_page(&mut self) {
        let Some(index) = self
            .nav
            .back
            .iter()
            .rposition(|page| page.destination == self.tab)
        else {
            self.switch(Tab::Conversation);
            return;
        };
        let page = self.nav.back.remove(index);
        if let Some(panel) = page.people {
            self.people = panel;
        }
        if let Some(panel) = page.work {
            self.work = panel;
        }
        self.composer.browsing = page.browsing;
        self.switch(page.tab);
        self.restore(&page.position);
    }

    pub(super) fn next_page(&mut self, reverse: bool) -> Option<(Op, String)> {
        let i = self.tab.position()?;
        self.open_page(TABS[(i + if reverse { 3 } else { 1 }) % TABS.len()])
    }

    pub(super) fn open_page(&mut self, tab: Tab) -> Option<(Op, String)> {
        self.switch(tab);
        match self.tab {
            Tab::Work => Some((Op::Work, String::new())),
            Tab::People => Some((Op::People, String::new())),
            Tab::Conversation | Tab::Settings
                if self.room.stream.is_none()
                    && (self.room.status.is_null() || self.composer.disconnected) =>
            {
                Some((Op::Refresh, String::new()))
            }
            _ => None,
        }
    }

    pub(super) async fn visit(&mut self, client: &AdminClient, op: Op, value: &str) -> Result<()> {
        if op == Op::Work && !value.is_empty() {
            let req: Value = serde_json::from_str(value).map_err(|_| "invalid_work_query")?;
            if matches!(
                text(&req["view"]),
                "activity" | "meeting" | "arrange" | "staff" | "ask"
            ) {
                return self.open_activity(client, &req).await;
            }
        }
        let tab = if op == Op::Work {
            Tab::Work
        } else {
            Tab::People
        };
        let crossing = self.tab != tab;
        if crossing {
            self.push_for(tab);
            self.switch(tab);
        }
        if self.nav.stream.is_none()
            && (self.composer.disconnected || !self.capability("work.overview.v1"))
        {
            match client.secretary(json!({"action":"status"})).await {
                Ok(status) => self.room.status = status,
                Err(error) => {
                    if crossing {
                        self.back_page();
                    }
                    return Err(error);
                }
            }
        }
        if self.nav.stream.is_none() && self.capability("work.overview.events.v1") {
            self.nav.stream = client.subscribe_work_updates().await.ok();
            self.nav.seq = 0;
            self.composer.disconnected = self.nav.stream.is_none();
        }
        let position = self.position();
        let instance = self.work.snapshot["instance"].clone();
        let result = if tab == Tab::Work {
            self.work_action(client, value, crossing).await
        } else {
            self.people_action(client, value).await
        };
        if result.is_err() && crossing {
            self.back_page();
        } else if value.is_empty()
            && self.tab == tab
            && (tab != Tab::Work || self.work.snapshot["instance"] == instance)
        {
            self.restore(&position);
        }
        result
    }

    pub(super) fn capability(&self, name: &str) -> bool {
        items(&self.room.status["capabilities"])
            .iter()
            .any(|cap| cap == name)
    }

    pub(super) fn choices(&self, ops: &[Op]) -> Vec<Op> {
        let needle = self.nav.picker.text.to_lowercase();
        ops.iter()
            .copied()
            .filter(|op| needle.is_empty() || self.pick_label(*op).to_lowercase().contains(&needle))
            .collect()
    }

    pub(super) fn page_help(&mut self) {
        let help = if self.tab == Tab::Settings {
            tr("↑↓ Select · Enter Open · PgUp/PgDn Details\nP Projects · R Refresh · L 中文\nAdd someone in Conversation with /staff.\nTab / Shift+Tab Pages · Esc Back · Q Quit\nOnly the local administrator can change settings.",
               "↑↓ 选择 · Enter 打开 · PgUp/PgDn 详情\nP 项目 · R 刷新 · L English\n增员请到秘书对话输入 /staff。\nTab / Shift+Tab 切页 · Esc 返回 · Q 退出\n仅本机管理员可修改配置。")
        } else if !self.editing() {
            tr("↑↓ Select · Enter Actions · PgUp/PgDn Read\nI Write · P Projects · / Jump · R Refresh · L Language · Q Quit",
                "↑↓ 选择 · 回车查看操作 · PgUp/PgDn 阅读\nI 输入 · P 项目 · / 跳转 · R 刷新 · L 语言 · Q 退出")
        } else if self.direct.open() {
            tr("Enter Review · Ctrl+N New line · PgUp/PgDn Read\nCtrl+K Search actions and fold long messages\nCtrl+D Switch · Ctrl+A Mark read · Ctrl+R Refresh\nCtrl+W Idle replies · Ctrl+F Inquiry · Ctrl+X Revoke\nEsc Return",
               "Enter 复核 · Ctrl+N 换行 · PgUp/PgDn 阅读\nCtrl+K 搜索操作、折叠长消息\nCtrl+D 切换 · Ctrl+A 已读 · Ctrl+R 刷新\nCtrl+W 空闲回复 · Ctrl+F 代问 · Ctrl+X 撤销\nEsc 返回")
        } else if self.personal_home() {
            tr("Enter Send · Ctrl+N New line · ↑↓ History\nPgUp/PgDn Read · Ctrl+F or /fold Collapse or expand a message, log or receipt\nCtrl+D Switch · Ctrl+O Pending · Ctrl+L Clear · /history Restore\n/ Commands · Ctrl+K Search with a draft · /project Shared view · /work Overview\nEsc Interrupt or browse · Ctrl+R Reconnect\nTab / Shift+Tab Pages · /exit or Ctrl+C Quit\nWhile browsing, L switches language and Q quits.",
                "Enter 发送 · Ctrl+N 换行 · ↑↓ 历史\nPgUp/PgDn 阅读 · Ctrl+F 或 /fold 分别折叠和展开消息、工具日志、回执\nCtrl+D 切换对话 · Ctrl+O 待办 · Ctrl+L 清屏 · /history 恢复\n/ 命令 · Ctrl+K 保留草稿并搜索 · /project 共享视图 · /work 工作看板\nEsc 中断或浏览 · Ctrl+R 重连\nTab / Shift+Tab 切页 · /exit 或 Ctrl+C 退出\n浏览时按 L 切换语言，按 Q 退出。")
        } else {
            tr("Enter Send · Ctrl+N New line · ↑↓ History\nPgUp/PgDn Read · Ctrl+F or /fold Collapse or expand · Ctrl+K Search\n/staff Add people · / Commands · @ Mention · Ctrl+P Projects\nCtrl+G Goals · Ctrl+O Related work · /theme Colors · /work Overview\nEsc Browse · I Write · Ctrl+R Refresh\nTab / Shift+Tab Pages · Ctrl+C Quit\nIn browse mode use ↑↓ and Enter, PgUp/PgDn to read, L for 中文.\nOpen a project for tasks and team. /ask requests separate permission for a model call.",
               "Enter 发送 · Ctrl+N 换行 · ↑↓ 历史\nPgUp/PgDn 阅读 · Ctrl+F 或 /fold 展开和折叠 · Ctrl+K 搜索\n/staff 增员 · / 命令 · @ 选人 · Ctrl+P 项目\nCtrl+G 目标 · Ctrl+O 关联工作 · /theme 主题 · /work 工作看板\nEsc 浏览 · I 输入 · Ctrl+R 刷新\nTab / Shift+Tab 切页 · Ctrl+C 退出\n浏览时 ↑↓ 选择，Enter 打开，PgUp/PgDn 读详情，L English。\n工单和团队需要先选项目。/ask 调用模型前单独确认。")
        };
        let mut help = help.to_owned();
        if self.editing() && self.personal_home() {
            if self.composer.draft.action() == Action::Write {
                if let Some(reason) = self.send_block() {
                    help.push_str(&format!("\nEnter · {reason}"));
                }
            }
            for (key, action) in [
                ("Ctrl+D", personal::Operation::Contacts),
                ("Ctrl+O", personal::Operation::Pending),
            ] {
                if let Some(reason) = self.personal_block(action) {
                    help.push_str(&format!("\n{key} · {reason}"));
                }
            }
        }
        self.dialog = Some(Dialog::Notice(help));
    }
}
