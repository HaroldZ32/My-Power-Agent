//! The secretary keeps the only editable conversation. Visiting read-only
//! projections must not move a draft to the project under the cursor.
use super::*;

const TABS: [Tab; 4] = [Tab::Conversation, Tab::Work, Tab::People, Tab::Settings];

#[derive(Default)]
pub(super) struct Navigation {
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
    tab: Tab,
    position: Position,
    browsing: bool,
    work: Option<work::Panel>,
    people: Option<people::Panel>,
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
        if self.tab == Tab::Conversation {
            self.composer.position = (self.selected, self.scroll);
        }
        if let Some(i) = self.tab.position() {
            self.nav.positions[i] = self.position();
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
        if self.nav.back.len() >= 32 {
            self.nav.back.remove(0);
        }
        self.nav.back.push(Page {
            tab: self.tab,
            position: self.position(),
            browsing: self.composer.browsing,
            work: (self.tab == Tab::Work).then(|| self.work.clone()),
            people: (self.tab == Tab::People).then(|| self.people.clone()),
        });
    }

    pub(super) fn back_page(&mut self) {
        let Some(page) = self.nav.back.pop() else {
            self.switch(Tab::Conversation);
            return;
        };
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
        self.switch(TABS[(i + if reverse { 3 } else { 1 }) % TABS.len()]);
        match self.tab {
            Tab::Work => Some((Op::Work, String::new())),
            Tab::People => Some((Op::People, String::new())),
            Tab::Settings if self.room.status.is_null() => Some((Op::Refresh, String::new())),
            _ => None,
        }
    }

    pub(super) async fn visit(&mut self, client: &AdminClient, op: Op, value: &str) -> Result<()> {
        let tab = if op == Op::Work {
            Tab::Work
        } else {
            Tab::People
        };
        let crossing = self.tab != tab;
        if crossing {
            self.push_page();
            self.switch(tab);
        }
        let position = self.position();
        let result = if tab == Tab::Work {
            self.work_action(client, value).await
        } else {
            self.people_action(client, value).await
        };
        if result.is_err() && crossing {
            self.back_page();
        } else if value.is_empty() {
            self.restore(&position);
        }
        result
    }

    pub(super) fn page_help(&mut self) {
        let help = if self.tab == Tab::Settings {
            tr("↑↓ Select · Enter Open · PgUp/PgDn Details\nP Projects · R Refresh · L 中文\nTab / Shift+Tab Pages · Esc Back · Q Quit\nOnly the local administrator can change settings.",
               "↑↓ 选择 · Enter 打开 · PgUp/PgDn 详情\nP 项目 · R 刷新 · L English\nTab / Shift+Tab 切页 · Esc 返回 · Q 退出\n仅本机管理员可修改配置。")
        } else {
            tr("Enter Send · Ctrl+N New line · ↑↓ History\n/ Commands · @ Mention · Ctrl+P Projects\nEsc Browse · I Write · Ctrl+R Refresh\nTab / Shift+Tab Pages · Ctrl+C Quit\nIn browse mode use ↑↓ and Enter, PgUp/PgDn to read, L for 中文.\nOpen a project for tasks and team. /ask requests separate permission for a model call.",
               "Enter 发送 · Ctrl+N 换行 · ↑↓ 历史\n/ 命令 · @ 选人 · Ctrl+P 项目\nEsc 浏览 · I 输入 · Ctrl+R 刷新\nTab / Shift+Tab 切页 · Ctrl+C 退出\n浏览时 ↑↓ 选择，Enter 打开，PgUp/PgDn 读详情，L English。\n工单和团队需要先选项目。/ask 调用模型前单独确认。")
        };
        self.dialog = Some(Dialog::Notice(help.into()));
    }
}
