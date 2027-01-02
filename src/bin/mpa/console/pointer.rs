//! Pointer targets use the rectangles and list offsets of the last painted
//! frame. A press is invalid after resize or a change of decision/recipient.
use super::*;
use crossterm::event::{MouseButton, MouseEvent, MouseEventKind};
use personal::Operation;
use ratatui::{layout::Rect, text::Line};
use std::cell::RefCell;
use tokio::sync::watch;
use unicode_segmentation::UnicodeSegmentation;

#[derive(Clone, PartialEq)]
pub(super) enum Target {
    Tab(Tab),
    Contact,
    Pending,
    Conflicts,
    Clear,
    History,
    Records,
    Send,
    Commands,
    Toggle,
    Menu(usize, String),
    Close,
    Row(usize, String),
    Read,
    Edit(usize),
    Pick(usize),
    Confirm(Op, String),
    ReviewNote(String),
    ReviewChanges(String),
    Next,
    Choice(usize),
    Submit,
    Later,
    Cancel,
    Question,
}

#[derive(Clone, PartialEq)]
struct Zone {
    target: Target,
    rect: Rect,
}

#[derive(Clone, PartialEq)]
pub(super) struct Focus {
    tab: Tab,
    peer: String,
    decision: Option<(String, u64)>,
    tray: Option<(String, usize)>,
    dialog: Option<std::mem::Discriminant<Dialog>>,
    menu: bool,
    editing: bool,
}

pub(super) struct Pointer {
    layout: RefCell<Vec<Zone>>,
    down: Option<(Zone, Focus)>,
    pub enabled: bool,
    pub toggle: bool,
    pub interrupt: watch::Receiver<bool>,
}

impl Default for Pointer {
    fn default() -> Self {
        Self {
            layout: RefCell::default(),
            down: None,
            enabled: !matches!(
                std::env::var("MPA_MOUSE").as_deref(),
                Ok("off" | "false" | "0")
            ),
            toggle: false,
            interrupt: watch::channel(false).1,
        }
    }
}

pub(super) fn contains(rect: Rect, x: u16, y: u16) -> bool {
    rect.x <= x && x < rect.right() && rect.y <= y && y < rect.bottom()
}

impl Pointer {
    // Esc may arrive during a local preview or a connection handshake.
    // Keep the receiver from before those awaits for this operation only.
    pub fn begin_operation(&mut self) -> watch::Sender<bool> {
        let (sender, receiver) = watch::channel(false);
        self.interrupt = receiver;
        sender
    }

    pub fn check_interrupt(&self) -> Result<()> {
        if *self.interrupt.borrow() {
            return Err(tr(
                "Interrupted before sending. Draft kept.",
                "已在发送前中断，原稿已保留。",
            )
            .into());
        }
        Ok(())
    }

    pub fn frame(&self) {
        self.layout.borrow_mut().clear()
    }
    pub fn add(&self, rect: Rect, target: Target) {
        if !rect.is_empty() {
            self.layout.borrow_mut().push(Zone { rect, target })
        }
    }
    pub fn text(&self, line: Rect, prefix: &str, label: &str, target: Target) {
        let x = line.x.saturating_add(Line::from(prefix).width() as u16);
        let n = Line::from(label).width() as u16;
        if x.saturating_add(n) <= line.right() {
            self.add(Rect::new(x, line.y, n, 1), target)
        }
    }
    pub fn button(&self, line: Rect, full: &str, label: &str, target: Target) {
        if let Some((prefix, _)) = full.split_once(label) {
            self.text(line, prefix, label, target)
        }
    }
    pub fn release(&mut self) {
        self.down = None
    }
    pub fn reset(&mut self) {
        self.down = None;
        self.frame()
    }
    fn hit(&self, x: u16, y: u16) -> Option<Zone> {
        self.layout
            .borrow()
            .iter()
            .rev()
            .find(|z| contains(z.rect, x, y))
            .cloned()
    }
}

fn insertion(s: &str, width: usize, row: usize, col: usize) -> usize {
    let (mut x, mut y) = (0, 0);
    for (i, g) in s.grapheme_indices(true) {
        let w = Line::from(g).width();
        if g != "\n" && x + w > width {
            if y == row {
                return i;
            }
            x = 0;
            y += 1
        }
        if y == row && (g == "\n" || col < x + w) {
            return i;
        }
        if g == "\n" {
            x = 0;
            y += 1
        } else {
            x += w
        }
    }
    s.len()
}

impl App {
    pub(super) fn focus(&self) -> Focus {
        Focus {
            tab: self.tab,
            peer: text(&self.personal.peer["address"]["identity"]).to_owned(),
            tray: self.personal.tray.as_ref().map(|t| t.focus()),
            decision: self.personal.panel.as_ref().map(|p| {
                (
                    text(&p.request["id"]).to_owned(),
                    p.request["revision"].as_u64().unwrap_or_default(),
                )
            }),
            dialog: self.dialog.as_ref().map(std::mem::discriminant),
            menu: self.composer.menu.is_some(),
            editing: self.editing(),
        }
    }

    fn scroll_at(&mut self, mouse: MouseEvent, up: bool) -> Option<(Op, String)> {
        let (x, y) = (mouse.column, mouse.row);
        let page = if up {
            KeyCode::PageUp
        } else {
            KeyCode::PageDown
        };
        let line = if up { KeyCode::Up } else { KeyCode::Down };
        if let Some(p) = &mut self.personal.panel {
            if contains(p.area, x, y) {
                p.key(KeyEvent::from(
                    if contains(p.choices, x, y) && p.custom.is_none() {
                        line
                    } else {
                        page
                    },
                ));
            }
            return None;
        }
        if self.appearance.showing()
            || self.models.is_some()
            || self.intake.is_some()
            || self.staffing.is_some()
            || self.conference.is_some()
        {
            return self.key(KeyEvent::from(line));
        }
        if self.composer.menu.is_some() {
            return self.menu_key(line);
        }
        if let Some(dialog) = &self.dialog {
            let code = match dialog {
                Dialog::Pick(..) => line,
                Dialog::Confirm(..)
                | Dialog::Briefing(_)
                | Dialog::Coordination(_)
                | Dialog::Notice(..)
                | Dialog::Receipt(..) => page,
                _ => return None,
            };
            return self.key(KeyEvent::from(code));
        }
        let target = self.pointer.hit(x, y)?.target;
        match target {
            Target::Row(..) => self.key(KeyEvent::from(line)),
            Target::Read => self.key(KeyEvent::from(page)),
            _ => None,
        }
    }

    pub(super) fn mouse(&mut self, m: MouseEvent) -> Option<(Op, String)> {
        use MouseEventKind::*;
        if !self.pointer.enabled {
            return None;
        }
        if let Some(tray) = &mut self.personal.tray {
            if tray.note.is_some() {
                match m.kind {
                    ScrollUp => tray.scroll = tray.scroll.saturating_sub(1),
                    ScrollDown => tray.scroll = tray.scroll.saturating_add(1),
                    _ => {}
                }
                return None;
            }
            return match m.kind {
                ScrollUp => self.tray_key(KeyCode::Up.into()),
                ScrollDown => self.tray_key(KeyCode::Down.into()),
                _ => None,
            };
        }
        let focus = self.focus();
        let zone = self.pointer.hit(m.column, m.row);
        match m.kind {
            ScrollUp | ScrollDown => {
                self.pointer.down = None;
                self.scroll_at(m, m.kind == ScrollUp)
            }
            Down(MouseButton::Left) => {
                self.pointer.down = zone.map(|z| (z, focus));
                None
            }
            Up(MouseButton::Left) => {
                let (press, seen) = self.pointer.down.take()?;
                if seen != focus || zone.as_ref() != Some(&press) {
                    return None;
                }
                self.activate(press, m.column, m.row)
            }
            Drag(MouseButton::Left) => {
                if self
                    .pointer
                    .down
                    .as_ref()
                    .is_some_and(|(z, _)| zone.as_ref() != Some(z))
                {
                    self.pointer.down = None
                }
                None
            }
            _ => None,
        }
    }

    fn activate(&mut self, z: Zone, x: u16, y: u16) -> Option<(Op, String)> {
        use Target::*;
        self.notice.clear();
        if let Some(p) = &mut self.personal.panel {
            let decision = p.activate(z.target)?;
            self.personal.panel = None;
            return Some(decision);
        }
        if self.appearance.showing()
            || self.models.is_some()
            || self.intake.is_some()
            || self.staffing.is_some()
        {
            return None;
        }
        if let Some(menu) = &mut self.composer.menu {
            match z.target {
                Menu(i, label) if menu.matches().get(i).is_some_and(|item| item.0 == label) => {
                    menu.selected = i;
                    self.composer.selected_command = true;
                    return self.menu_key(KeyCode::Enter);
                }
                Close => return self.menu_key(KeyCode::Esc),
                _ => return None,
            }
        }
        if let Some(dialog) = &mut self.dialog {
            match (dialog, z.target) {
                (Dialog::Pick(_, selected), Pick(i)) => {
                    *selected = i;
                    return self.key(KeyEvent::from(KeyCode::Enter));
                }
                (Dialog::Confirm(op, value), Confirm(chosen, exact))
                    if *op == chosen && *value == exact =>
                {
                    self.dialog = None;
                    if chosen == Op::Personal(personal::Operation::Send) {
                        return self.confirm_personal();
                    }
                    return Some((chosen, exact));
                }
                (Dialog::Confirm(Op::AcceptText, value), ReviewNote(exact)) if *value == exact => {
                    return self.key(KeyEvent::from(KeyCode::Char('e')));
                }
                (Dialog::Confirm(Op::AcceptText, value), ReviewChanges(exact))
                    if *value == exact =>
                {
                    return self.key(KeyEvent::from(KeyCode::Char('r')));
                }
                (_, Close) => return self.key(KeyEvent::from(KeyCode::Esc)),
                (
                    Dialog::Write(..)
                    | Dialog::Receipt(..)
                    | Dialog::Action(..)
                    | Dialog::Targets(..)
                    | Dialog::Briefing(..)
                    | Dialog::Coordination(..)
                    | Dialog::Meeting(..)
                    | Dialog::Pick(..),
                    Next,
                ) => return self.key(KeyEvent::from(KeyCode::Enter)),
                _ => return None,
            }
        }
        if self.conference.is_some()
            || self.direct.open()
            || self.people_editing() && self.tab == super::Tab::People
            || self.work_editing() && self.tab == super::Tab::Work
        {
            return None;
        }
        match z.target {
            Tab(tab) if self.tab != tab => return self.open_page(tab),
            Toggle => self.pointer.toggle = true,
            Commands if self.editing() => self.search(false),
            Contact => return self.begin(Op::Personal(Operation::Contacts)),
            Clear => return Some((Op::Personal(Operation::Clear), String::new())),
            History => return Some((Op::Personal(Operation::Restore), String::new())),
            Records => return self.begin(Op::Personal(Operation::Records)),
            Conflicts if self.tab == super::Tab::Work => return self.begin(Op::Coordination),
            Pending => return self.begin(Op::Personal(Operation::Pending)),
            Send if self.editing() => return self.compose_key(KeyEvent::from(KeyCode::Enter)),
            Edit(top) if self.editing() => {
                let editor = &mut self.composer.draft.editor;
                editor.cursor = insertion(
                    &editor.text,
                    z.rect.width as usize,
                    top + (y - z.rect.y) as usize,
                    (x - z.rect.x) as usize,
                )
            }
            Row(index, id) if self.rows.get(index).is_some_and(|r| r.id == id) => {
                if self.selected == index {
                    return self.key(KeyEvent::from(KeyCode::Enter));
                }
                self.scroll = 0;
                self.selected = index;
                self.room.forget_review()
            }
            _ => {}
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn button(kind: MouseEventKind) -> MouseEvent {
        MouseEvent {
            kind,
            column: 4,
            row: 2,
            modifiers: KeyModifiers::empty(),
        }
    }

    #[test]
    fn cursor_respects_graphemes_and_line_breaks() {
        let value = "你a\u{301}好\n士";
        for (row, x, expected) in [
            (0, 0, ""),
            (0, 1, ""),
            (0, 2, "你"),
            (0, 3, "你a\u{301}"),
            (1, 1, "你a\u{301}"),
            (1, 2, "你a\u{301}好"),
            (2, 0, "你a\u{301}好\n"),
            (2, 2, value),
        ] {
            assert_eq!(insertion(value, 4, row, x), expected.len())
        }
    }

    #[test]
    fn clicking_a_visible_quit_row_is_an_explicit_selection() {
        let mut app = App {
            tab: Tab::Conversation,
            ..App::default()
        };
        app.pointer.enabled = true;
        app.search(false);
        app.paste("exi");
        let menu = app.composer.menu.as_ref().unwrap();
        let label = menu.matches()[0].0.clone();
        assert!(label.starts_with("/exit "));
        app.pointer
            .add(Rect::new(3, 2, 10, 1), Target::Menu(0, label));
        assert!(app
            .mouse(button(MouseEventKind::Down(MouseButton::Left)))
            .is_none());
        assert!(!app.quit);
        assert!(app
            .mouse(button(MouseEventKind::Up(MouseButton::Left)))
            .is_none());
        assert!(app.quit);
    }
    #[test]
    fn transfer_click_rechecks_ordered_sources_and_cannot_reuse_cancelled_review() {
        let mut app = App {
            tab: Tab::Conversation,
            ..App::default()
        };
        app.pointer.enabled = true;
        app.room.status = json!({"capabilities":["personal.dispatch.v2"]});
        app.personal.model = json!({"fingerprint":"f"});
        app.personal.peer = json!({"address":{"identity":"p","role":"secretary"}});
        app.composer.draft.local_sources = vec!["/a".into(), "/b".into()];
        app.paste(&mint_random_hex(12).unwrap());
        assert!(app.key(KeyEvent::from(KeyCode::Enter)).is_none());
        let Some(Dialog::Confirm(op, value)) = &app.dialog else {
            panic!()
        };
        app.pointer
            .add(Rect::new(3, 2, 10, 1), Target::Confirm(*op, value.clone()));
        assert!(app
            .mouse(button(MouseEventKind::Down(MouseButton::Left)))
            .is_none());
        app.composer.draft.local_sources.reverse();
        assert!(app
            .mouse(button(MouseEventKind::Up(MouseButton::Left)))
            .is_none());
        assert!(app.dialog.is_none());
        app.key(KeyEvent::from(KeyCode::Enter));
        app.key(KeyEvent::from(KeyCode::Esc));
        assert!(app.confirm_personal().is_none());
    }

    #[test]
    fn a_click_cannot_move_between_revisions_or_survive_a_resize() {
        let mut app = App::default();
        app.pointer.enabled = true;
        let request = json!({"kind":"plan","id":"r","revision":1});
        let mut panel = requests::Panel::new(request);
        panel.selection = Some(0);
        app.personal.panel = Some(panel);
        let area = Rect::new(3, 2, 10, 1);
        app.pointer.add(area, Target::Submit);
        let press = button(MouseEventKind::Down(MouseButton::Left));
        let release = button(MouseEventKind::Up(MouseButton::Left));
        assert!(app.mouse(press).is_none());
        app.personal.panel.as_mut().unwrap().request["revision"] = json!(2);
        assert!(app.mouse(release).is_none());
        assert!(app.mouse(press).is_none());
        app.pointer.reset();
        app.pointer.add(area, Target::Submit);
        assert!(app.mouse(release).is_none());
        assert!(app.mouse(press).is_none());
        let (_, decision) = app.mouse(release).unwrap();
        let req: Value = serde_json::from_str(&decision).unwrap();
        assert_eq!(req["revision"], 2);
        assert_eq!(req["decision"], "approve");
        assert!(app.mouse(release).is_none());
    }
}
