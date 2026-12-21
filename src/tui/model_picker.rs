//! Shared keyboard navigation for memory endpoints and harness catalogs.
//! Only a user selection produces an index into the caller's current snapshot.
use super::*;

#[derive(Default)]
pub struct ModelMenu {
    choices_only: bool,
    query: String,
    anchor: Option<String>,
}

pub struct OptionRow {
    /// Stable source / provider / native model identity, never a display label.
    pub key: String,
    pub label: String,
    pub provider: String,
    pub detail: String,
    pub current: bool,
    pub recent: Option<String>,
    pub compatible: Option<bool>,
}

#[derive(PartialEq, Eq, Debug)]
pub enum MenuEvent {
    Cancel,
    Manual,
    Refresh,
    Pick(usize),
    Stay,
}

impl ModelMenu {
    /// A closed choice set such as the levels returned for a single model.
    pub fn choices() -> Self {
        Self {
            choices_only: true,
            ..Self::default()
        }
    }

    pub fn paste(&mut self, s: &str) {
        self.query.extend(
            s.chars()
                .filter(|c| !c.is_control())
                .take(256usize.saturating_sub(self.query.chars().count())),
        );
        self.anchor = None;
    }

    fn filter(&self, rows: &[OptionRow]) -> Vec<usize> {
        let q = self.query.to_lowercase();
        let mut hits = rows
            .iter()
            .enumerate()
            .filter_map(|(i, row)| {
                [&row.label, &row.provider, &row.detail]
                    .into_iter()
                    .any(|t| t.to_lowercase().contains(&q))
                    .then_some(i)
            })
            .collect::<Vec<_>>();
        hits.sort_by_key(|&i| {
            let row = &rows[i];
            (
                row.compatible == Some(false),
                !row.current,
                row.recent.is_none(),
                row.provider.as_str(),
            )
        });
        hits
    }

    fn position(&self, rows: &[OptionRow], indices: &[usize]) -> Option<usize> {
        if let Some(id) = &self.anchor {
            return indices.iter().position(|&index| &rows[index].key == id);
        }
        (!indices.is_empty()).then_some(0)
    }

    pub fn key(&mut self, key: KeyEvent, rows: &[OptionRow]) -> MenuEvent {
        use KeyCode::*;
        let ctrl = key.modifiers.contains(KeyModifiers::CONTROL);
        let empty = rows.is_empty() && self.query.is_empty();
        match key.code {
            Esc => return MenuEvent::Cancel,
            F(5) | Char('r') if key.code == F(5) || ctrl => {
                if self.anchor.is_none() {
                    self.anchor = self.filter(rows).first().map(|&i| rows[i].key.clone());
                }
                return MenuEvent::Refresh;
            }
            Char('/') if self.query.is_empty() => return MenuEvent::Stay,
            Char('e') if (ctrl || empty) && !self.choices_only => return MenuEvent::Manual,
            Char('d') if empty => return MenuEvent::Refresh,
            Enter | Up | Down | PageUp | PageDown | Home | End => {
                let visible = self.filter(rows);
                let selected = self.position(rows, &visible);
                let last = visible.len().saturating_sub(1);
                if key.code == Enter {
                    if let Some(i) = selected.map(|index| visible[index]) {
                        if rows[i].compatible != Some(false) {
                            return MenuEvent::Pick(i);
                        }
                    }
                    return MenuEvent::Stay;
                }
                let index = match key.code {
                    Up => selected.map_or(last, |i| i.saturating_sub(1)),
                    Down => selected.map_or(0, |i| (i + 1).min(last)),
                    PageDown => selected.map_or(0, |i| (i + 8).min(last)),
                    PageUp => selected.map_or(last, |i| i.saturating_sub(8)),
                    End => last,
                    _ => 0,
                };
                self.anchor = visible.get(index).map(|&i| rows[i].key.clone());
            }
            Backspace => {
                self.query.pop();
                self.anchor = None;
            }
            Char(c) if !ctrl => self.paste(&c.to_string()),
            _ => {}
        }
        MenuEvent::Stay
    }

    pub fn draw(
        &self,
        frame: &mut Frame<'_>,
        rows: &[OptionRow],
        source: &str,
        status: &str,
        zh: bool,
    ) {
        let tr = |a: &'static str, b: &'static str| if zh { b } else { a };
        let screen = frame.area();
        let area = if screen.width < 62 || screen.height < 20 {
            screen
        } else {
            centered_rect(90, 78, screen)
        };
        frame.render_widget(Clear, area);
        let visible = self.filter(rows);
        let selected = self.position(rows, &visible);
        let block = Block::bordered()
            .title(format!(" {}/{}  {source} ", visible.len(), rows.len()))
            .border_style(Style::default().fg(Color::Cyan));
        let inner = block.inner(area);
        frame.render_widget(block, area);
        let [search, list, detail, help, shortcuts] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(1),
            Constraint::Length(2),
            Constraint::Length(1),
            Constraint::Length(1),
        ])
        .areas(inner);
        frame.render_widget(
            Line::from(format!("{} {}_", tr("Search", "搜索"), self.query)),
            search,
        );
        let items = visible.iter().map(|&index| {
            let row = &rows[index];
            let state = match (row.compatible, row.current, &row.recent) {
                (Some(false), _, _) => tr("! type", "! 不符"),
                (_, true, _) => tr("current", "当前"),
                (_, _, Some(_)) => tr("passed", "已验证"),
                (None, _, _) => "?",
                _ => " ",
            };
            let color = if row.compatible == Some(false) {
                Color::LightRed
            } else if row.current || row.recent.is_some() {
                Color::Green
            } else {
                Color::Cyan
            };
            ListItem::new(Line::from(vec![
                Span::styled(format!("{state} "), Style::default().fg(color)),
                Span::raw(format!("{}  {}", row.label, row.provider)),
            ]))
        });
        frame.render_stateful_widget(
            List::new(items)
                .highlight_style(
                    Style::default()
                        .bg(Color::DarkGray)
                        .add_modifier(Modifier::BOLD),
                )
                .highlight_symbol("› "),
            list,
            &mut ListState::default().with_selected(selected),
        );
        let message = if let Some(i) = selected {
            let row = &rows[visible[i]];
            let meta = match row.compatible {
                Some(false) => tr("Incompatible type", "类型不符"),
                None => tr("Type unknown", "类型未知"),
                Some(true) => "",
            };
            format!(
                "{meta} {}  {}  {}",
                row.detail,
                row.recent.as_deref().unwrap_or(""),
                row.provider
            )
        } else if rows.is_empty() {
            tr("No candidates yet", "暂无候选").into()
        } else if visible.is_empty() {
            tr("No matches · Backspace", "没有匹配项 · 退格修改").into()
        } else {
            tr("Selection changed · choose again", "列表已变化，请重新选择").into()
        };
        if visible.is_empty() {
            frame.render_widget(
                Paragraph::new(message.clone()).wrap(Wrap { trim: true }),
                list,
            );
        } else {
            frame.render_widget(Paragraph::new(message).wrap(Wrap { trim: true }), detail);
        }
        if !status.is_empty() {
            frame.render_widget(
                Line::styled(status, Style::default().fg(Color::Yellow)),
                help,
            );
        }
        let hint = if self.choices_only {
            tr("↑↓ Enter  F5 ↻  Esc Back", "↑↓ 回车 F5 刷新 Esc 返回")
        } else if rows.is_empty() && self.query.is_empty() {
            tr("d Refresh  e Manual  Esc Back", "d 刷新  e 手填  Esc 返回")
        } else if inner.width < 61 {
            tr("↑↓ Enter  F5 ↻  ^E ID  Esc", "↑↓ 回车 F5 刷新 ^E 手填 Esc")
        } else {
            tr(
                "↑↓ Enter Select   F5 Refresh   Ctrl+E Manual   Esc Back",
                "↑↓ 回车写入草稿   F5 刷新   Ctrl+E 手填   Esc 返回",
            )
        };
        frame.render_widget(
            Line::styled(hint, Style::default().fg(Color::Cyan)),
            shortcuts,
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn row(key: &str, provider: &str) -> OptionRow {
        OptionRow {
            key: key.into(),
            label: "Flash".into(),
            provider: provider.into(),
            detail: String::new(),
            recent: None,
            current: false,
            compatible: None,
        }
    }
    fn key(code: KeyCode) -> KeyEvent {
        KeyEvent::new(code, KeyModifiers::NONE)
    }

    #[test]
    fn refreshing_the_initial_highlight_never_picks_a_replacement() {
        let mut menu = ModelMenu::default();
        let mut rows = vec![row("1", "Alpha"), row("2", "Beta")];
        assert_eq!(menu.key(key(KeyCode::F(5)), &rows), MenuEvent::Refresh);
        rows.remove(0);
        assert_eq!(menu.key(key(KeyCode::Enter), &rows), MenuEvent::Stay);
        assert_eq!(menu.key(key(KeyCode::Down), &rows), MenuEvent::Stay);
        assert_eq!(menu.key(key(KeyCode::Enter), &rows), MenuEvent::Pick(0));
    }

    #[test]
    fn keys_follow_provider_identity_when_the_catalog_changes() {
        let mut menu = ModelMenu::default();
        let mut rows = vec![row("a:one:flash", "Alpha"), row("a:two:flash", "Beta")];
        assert_eq!(menu.key(key(KeyCode::Down), &rows), MenuEvent::Stay);
        rows.swap(0, 1);
        assert_eq!(menu.key(key(KeyCode::Enter), &rows), MenuEvent::Pick(0));
        rows.remove(0);
        assert_eq!(menu.key(key(KeyCode::Enter), &rows), MenuEvent::Stay);
        menu.paste("ALPH");
        assert_eq!(menu.key(key(KeyCode::Enter), &rows), MenuEvent::Pick(0));
        rows[0].compatible = Some(false);
        assert_eq!(menu.key(key(KeyCode::Enter), &rows), MenuEvent::Stay);
    }
}
