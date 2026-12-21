//! A local preference. Preview is transient until the user explicitly saves it.
use super::*;
use agent_channel::theme::Theme;
use ratatui::{
    layout::{Constraint, Layout, Rect},
    style::{Color, Style, Stylize},
    widgets::{Block, Clear, List, ListState, Paragraph, Wrap},
    Frame,
};

#[derive(Default)]
pub(super) struct Appearance {
    pub saved: Theme,
    preview: Option<usize>,
    error: Option<String>,
}

fn label(t: Theme) -> &'static str {
    match t {
        Theme::Auto => tr("Automatic", "自动"),
        Theme::Dark => tr("Dark", "深色"),
        Theme::Light => tr("Light", "浅色"),
        Theme::High => tr("High contrast", "高对比"),
    }
}

impl Appearance {
    pub fn load() -> Self {
        Self {
            saved: Theme::load(),
            ..Self::default()
        }
    }
    pub fn name(&self) -> &'static str {
        label(self.saved)
    }
    pub fn showing(&self) -> bool {
        self.preview.is_some()
    }
    pub fn open(&mut self) {
        self.preview = Theme::CHOICES.iter().position(|t| *t == self.saved);
        self.error = None;
    }
    pub fn key(&mut self, code: KeyCode) {
        let Some(i) = self.preview else {
            return;
        };
        let n = Theme::CHOICES.len();
        self.error = None;
        match code {
            KeyCode::Esc => self.preview = None,
            KeyCode::Up | KeyCode::Left | KeyCode::BackTab => self.preview = Some((i + n - 1) % n),
            KeyCode::Down | KeyCode::Right | KeyCode::Tab => self.preview = Some((i + 1) % n),
            KeyCode::Char('Y' | 'y') => {
                let choice = Theme::CHOICES[i];
                match choice.save() {
                    Ok(()) => {
                        self.saved = choice;
                        self.preview = None;
                    }
                    Err(e) => {
                        self.error = Some(format!("{} · {e}", tr("Could not save", "保存失败")))
                    }
                }
            }
            _ => {}
        }
    }

    pub fn draw(&self, f: &mut Frame) {
        let Some(i) = self.preview else {
            return;
        };
        let area = f.area();
        if area.width < 32 || area.height < 12 {
            return;
        }
        let width = area.width.saturating_sub(2).min(62);
        let height = area.height.saturating_sub(1).min(13);
        let rect = Rect::new(
            (area.width - width) / 2,
            (area.height - height) / 2,
            width,
            height,
        );
        f.render_widget(Clear, Rect::new(rect.x - 1, rect.y, width + 2, height));
        let block = Block::bordered()
            .border_style(Style::new().fg(Color::Cyan))
            .title(tr(" Theme preview ", " 主题预览 "));
        let inner = block.inner(rect);
        f.render_widget(block, rect);
        let [choices, sample, hint] = Layout::vertical([
            Constraint::Length(4),
            Constraint::Fill(1),
            Constraint::Length(2),
        ])
        .areas(inner);
        let rows = Theme::CHOICES.map(|choice| {
            format!(
                "[{}] {}",
                if choice == self.saved { "x" } else { " " },
                label(choice)
            )
        });
        f.render_stateful_widget(
            List::new(rows)
                .highlight_symbol("› ")
                .highlight_style(Style::new().black().on_cyan().bold()),
            choices,
            &mut ListState::default().with_selected(Some(i)),
        );
        let note=self.error.as_deref().unwrap_or(tr(
            "Automatic uses terminal colors when the background is unknown. [x] marks the saved choice.",
            "自动模式无法判断背景时沿用终端配色。[x] 表示当前设置。"));
        f.render_widget(
            Paragraph::new(note)
                .wrap(Wrap { trim: false })
                .fg(Color::Yellow),
            sample,
        );
        f.render_widget(
            Paragraph::new(tr(
                "↑↓ Preview  Y Save  Esc Back",
                "↑↓ 预览  Y 保存  Esc 返回",
            ))
            .wrap(Wrap { trim: false })
            .bold(),
            hint,
        );
    }

    pub fn paint(&self, f: &mut Frame) {
        let theme = self
            .preview
            .map(|i| Theme::CHOICES[i])
            .unwrap_or(self.saved);
        theme.paint(f.buffer_mut());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn preview_and_cancel_preserve_the_current_choice_and_text() {
        let mut app = App {
            tab: Tab::Conversation,
            ..App::default()
        };
        app.composer.draft.editor.insert("问号?中文");
        app.appearance.saved = Theme::Dark;
        app.begin(Op::Theme);
        for key in [KeyCode::Down, KeyCode::Enter, KeyCode::Esc] {
            app.key(KeyEvent::from(key));
        }
        assert_eq!(app.appearance.saved, Theme::Dark);
        assert!(!app.appearance.showing());
        assert_eq!(app.composer.draft.editor.text, "问号?中文");
    }
}
