//! A cursor in message content survives reflow and new arrivals. A missing
//! cursor means the reader is following the newest message.
use super::*;
use ratatui::{
    layout::Rect,
    style::Style,
    text::{Line, Span},
    widgets::Paragraph,
};
use std::collections::BTreeSet;
use unicode_segmentation::UnicodeSegmentation;

pub(super) struct Section {
    id: String,
    content: String,
    style: Style,
    label: Option<String>,
}

impl Section {
    pub fn new(id: String, content: impl Into<String>, style: Style) -> Self {
        Self {
            id,
            content: content.into(),
            style,
            label: None,
        }
    }

    pub fn foldable(mut self, label: String) -> Self {
        self.label = Some(label);
        self
    }

    pub fn message(self, label: String) -> Self {
        if self.content.lines().count() > 4 || self.content.graphemes(true).nth(200).is_some() {
            self.foldable(label)
        } else {
            self
        }
    }
}

struct Anchor {
    id: String,
    offset: usize,
}

#[derive(Default)]
pub(super) struct Viewport {
    anchor: Option<Anchor>,
    movement: isize,
    top: usize,
    folded: BTreeSet<String>,
    pub choices: Vec<(String, String)>,
}

struct Row {
    section: usize,
    start: usize,
    end: usize,
}

pub(super) async fn fill_interval<F, Fut>(last: i64, page: &mut Value, mut fetch: F) -> Result<()>
where
    F: FnMut(i64) -> Fut,
    Fut: std::future::Future<Output = Result<Value>>,
{
    let mut pages = Vec::new();
    while let Some(before) = page["next"].as_i64().filter(|n| *n > last) {
        let mut prior = fetch(before).await?;
        if prior["ok"] != page["ok"]
            || prior["peer"]["address"] != page["peer"]["address"]
            || prior["view_epoch"] != page["view_epoch"]
            || prior["snapshot_seq"].as_u64() < page["snapshot_seq"].as_u64()
            || prior["next"].as_i64().is_some_and(|n| n >= before)
        {
            return Err("invalid conversation cursor".into());
        }
        page["next"] = prior["next"].take();
        pages.push(prior["items"].take());
    }
    if !pages.is_empty() {
        let mut all = Vec::new();
        for prior in pages.iter_mut().rev() {
            all.append(prior.as_array_mut().ok_or("missing previous messages")?);
        }
        all.append(page["items"].as_array_mut().ok_or("missing messages")?);
        page["items"] = Value::Array(all);
    }
    Ok(())
}

impl Viewport {
    pub fn following(&self) -> bool {
        self.anchor.is_none() && self.movement == 0
    }

    pub fn follow(&mut self) {
        self.anchor = None;
        self.movement = 0;
    }

    pub fn page_up(&mut self) -> bool {
        self.movement = self.movement.saturating_sub(6);
        self.top.saturating_add_signed(self.movement) == 0
    }

    pub fn page_down(&mut self) {
        self.movement = self.movement.saturating_add(6);
    }

    pub fn toggle(&mut self, id: String) {
        if self.choices.iter().any(|(_, key)| key == &id) && !self.folded.remove(&id) {
            self.folded.insert(id);
        }
    }

    // A reconnect can span more than one page. Fetch the missing interval
    // before joining the old prefix so no skipped row becomes unreachable.
    pub async fn fill_gap<F, Fut>(
        &self,
        current: &[Value],
        page: &mut Value,
        fetch: F,
    ) -> Result<()>
    where
        F: FnMut(i64) -> Fut,
        Fut: std::future::Future<Output = Result<Value>>,
    {
        if self.anchor.is_none() {
            return Ok(());
        }
        let Some(last) = current.last().and_then(|v| v["seq"].as_i64()) else {
            return Ok(());
        };
        fill_interval(last, page, fetch).await
    }

    // Keep the already loaded prefix while reading previous pages. The
    // overlap is replaced with current data, including final streamed text.
    pub fn merge_page(
        &self,
        current: &mut Vec<Value>,
        cursor: &mut Option<i64>,
        page: &Value,
        older: bool,
    ) {
        let mut incoming = items(&page["items"]).to_vec();
        let mut next = page["next"].as_i64();
        if older {
            incoming.append(current);
        } else if next.is_some() && self.anchor.is_some() {
            if let Some(first) = incoming.first().and_then(|v| v["seq"].as_i64()) {
                current.retain(|v| v["seq"].as_i64().is_some_and(|n| n < first));
                if !current.is_empty() {
                    next = *cursor;
                    current.append(&mut incoming);
                    incoming = std::mem::take(current);
                }
            }
        }
        *cursor = next;
        *current = incoming;
    }

    pub fn render(&mut self, mut sections: Vec<Section>, area: Rect) -> Paragraph<'static> {
        let width = usize::from(area.width).max(1);
        let height = usize::from(area.height);
        let mut rows = Vec::new();
        self.choices.clear();
        for (index, section) in sections.iter_mut().enumerate() {
            if let Some(label) = &section.label {
                let folded = self.folded.contains(&section.id);
                let verb = if folded {
                    tr("Expand", "展开")
                } else {
                    tr("Collapse", "折叠")
                };
                let sample: String = section.content.graphemes(true).take(32).collect();
                self.choices.push((
                    format!("/fold {verb} {label} · {}", sample.replace('\n', " ")),
                    section.id.clone(),
                ));
                if folded {
                    section.content = format!("[+] {label} · /fold");
                }
            }
            let (mut start, mut x) = (0, 0);
            for (i, g) in section.content.grapheme_indices(true) {
                let cells = Span::raw(g).width();
                if g == "\n" || (x > 0 && x + cells > width) {
                    rows.push(Row {
                        section: index,
                        start,
                        end: i,
                    });
                    start = if g == "\n" { i + 1 } else { i };
                    x = 0;
                }
                x += cells;
            }
            rows.push(Row {
                section: index,
                start,
                end: section.content.len(),
            });
        }
        self.choices.reverse();
        let bottom = rows.len().saturating_sub(height);
        let origin = self.anchor.as_ref().map_or(bottom, |a| {
            rows.iter()
                .rposition(|row| sections[row.section].id == a.id && row.start <= a.offset)
                .unwrap_or(self.top)
                .min(bottom)
        });
        let delta = std::mem::take(&mut self.movement);
        self.top = origin.saturating_add_signed(delta).min(bottom);
        // Keep the original byte offset across repeated resizes, even when
        // the anchor fits on the last page at an intermediate width.
        if delta != 0 {
            self.anchor = (self.top < bottom).then(|| {
                let row = &rows[self.top];
                Anchor {
                    id: sections[row.section].id.clone(),
                    offset: row.start,
                }
            });
        }
        let visible = rows
            .iter()
            .skip(self.top)
            .take(height)
            .map(|row| {
                let section = &sections[row.section];
                Line::styled(
                    section.content[row.start..row.end].to_string(),
                    section.style,
                )
            })
            .collect::<Vec<_>>();
        Paragraph::new(visible)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::{backend::TestBackend, buffer::Buffer, widgets::Widget, Terminal};

    fn first_line(viewport: &mut Viewport, width: u16, height: u16, extra: &str) -> String {
        let rect = Rect::new(0, 0, width, height);
        let mut buf = Buffer::empty(rect);
        let mut sections = vec![];
        if !extra.is_empty() {
            sections.push(Section::new(
                "older".into(),
                "翻页\n较早的消息",
                Style::new(),
            ));
        }
        sections.push(Section::new(
            "answer".into(),
            "0123456789abcdefghijABCDEFGHIJ♥0123456789abcdefghijABCDEFGHIJ",
            Style::new(),
        ));
        if !extra.is_empty() {
            sections.push(Section::new("live".into(), extra, Style::new()));
        }
        viewport.render(sections, rect).render(rect, &mut buf);
        (0..width).map(|x| buf[(x, 0)].symbol()).collect()
    }

    #[test]
    fn f3_reflow_preserves_original_content_offset_until_paging_back_to_live() {
        let mut reading = Viewport::default();
        first_line(&mut reading, 6, 3, "");
        reading.page_up();
        let expected = first_line(&mut reading, 6, 3, "");
        assert_eq!(expected, "cdefgh");
        let extra = "streaming\n1\n2\n3\n4\n5\nlatest";
        assert!(first_line(&mut reading, 10, 3, extra).contains("cdefgh"));
        first_line(&mut reading, 60, 50, extra);
        assert_eq!(first_line(&mut reading, 6, 3, extra), expected);
        for _ in 0..5 {
            reading.page_down();
            first_line(&mut reading, 6, 3, extra);
        }
        assert!(reading.anchor.is_none());
        assert_eq!(first_line(&mut reading, 6, 3, "live\nnext\nlast"), "live  ");
    }

    fn screen(app: &mut App, width: u16, height: u16) -> String {
        let mut term = Terminal::new(TestBackend::new(width, height)).unwrap();
        let frame = term.draw(|f| app.draw(f)).unwrap();
        (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| frame.buffer[(x, y)].symbol())
                    .collect::<String>()
            })
            .collect::<Vec<_>>()
            .join("\n")
    }

    fn chat() -> App {
        let mut app = App {
            tab: Tab::Conversation,
            ..Default::default()
        };
        app.room.status = json!({"capabilities":["personal.chat.v1","personal.dispatch.v2","personal.contacts.v1"]});
        app.personal.model = json!({"model":"test"});
        app.paste("draft-保留");
        app
    }

    #[test]
    fn assignment_claim_receipt_follows_the_reply_and_supersedes_only_its_own_queue_event() {
        let mut app = chat();
        let answer = mint_random_hex(8).unwrap();
        let order = mint_random_hex(8).unwrap();
        let op = mint_random_hex(8).unwrap();
        let other = mint_random_hex(8).unwrap();
        app.personal.turns = vec![
            json!({"seq":1,"request_id":"a","status":"done","answer":answer,
            "dispatch_updates":[{"operation_id":op,"state":"dispatched_to_manager"},
                {"operation_id":op,"goal":order,"state":"READY"},
                {"operation_id":other,"state":"blocked","reason":"missing_leader"}],
            "assignment_handoffs":[{"project":"delta","item":1,"assignment_ref":"a1",
                "operation_id":op,"order_id":order,"claimed":true,"route":"manager"}]}),
        ];
        let receipt = screen(&mut app, 120, 32);
        assert!(
            receipt.contains(&other) && !receipt.contains(&op),
            "{receipt}"
        );
        assert_eq!(receipt.matches(&order).count(), 1);
        assert!(receipt.find(&answer).unwrap() < receipt.find(&order).unwrap());
        assert!(receipt.contains(tr("Dispatched by manager", "总经理已派工")));
        assert!(receipt.contains(tr("Claim recorded", "已有领取记录")));
        assert!(receipt.contains(tr("Secretary · original reply", "秘书 · 当时的答复")));
        assert!(!receipt.contains(tr("Running", "执行中")));
        for (phase, label) in [
            ("running", tr("Team working", "团队执行中")),
            (
                "submitted",
                tr("Submitted · F6 to review", "已提交，F6 核对验收"),
            ),
            ("accepted", tr("Order accepted", "工单已验收")),
            (
                "reconcile",
                tr(
                    "Unknown outcome · check before retrying",
                    "结果未知，需核查原执行",
                ),
            ),
            (
                "new_unknown",
                tr("Execution unverified", "执行情况无法核对"),
            ),
        ] {
            app.personal.turns[0]["assignment_handoffs"][0]["local_status"] =
                json!({"phase":phase});
            let current = screen(&mut app, 154, 32);
            assert!(
                current.contains(label) && current.contains(&answer),
                "{current}"
            );
            assert!(!current.contains(tr("Claim recorded", "已有领取记录")));
            assert_eq!(app.composer.draft.editor.text, "draft-保留");
            assert!(current.replace(' ', "").contains("draft-保留"), "{current}");
        }
        let handoff = &mut app.personal.turns[0]["assignment_handoffs"][0];
        handoff["local_status"] = json!({"phase":"cancelled","needs_reconciliation":true});
        assert!(screen(&mut app, 154, 32).contains(tr(
            "Cancelled · check prior outcome",
            "已取消，原执行结果仍需核查"
        )));
        let handoff = &mut app.personal.turns[0]["assignment_handoffs"][0];
        handoff["local_status"] = Value::Null;
        handoff["route"] = json!("secretary_direct");
        handoff["claimed"] = json!(false);
        let direct = screen(&mut app, 120, 32);
        assert!(direct.contains(tr("Approved direct dispatch", "秘书直派已获批")));
        assert!(!direct.contains(tr("Dispatched by manager", "总经理已派工")));
        assert!(direct.contains(tr("No claim recorded", "尚无领取记录")));
        let reason = mint_random_hex(6).unwrap();
        app.personal.turns[0]["dispatch_updates"][1]["blocked"] = json!(reason);
        let blocked = screen(&mut app, 120, 32);
        assert!(blocked.contains(&reason) && blocked.contains(&op));
    }

    #[test]
    fn f3_fold_menu_keeps_logs_receipts_and_replies_independent() {
        let mut app = chat();
        app.personal.turns = vec![json!({"seq":1,"request_id":"a","text":"query",
            "calls":[{"tool":"tool-marker"}],"business":{"id":"receipt-marker","revision":1},
            "answer":"answer-marker\n2\n3\n4\n5"})];
        let original = screen(&mut app, 80, 25);
        for marker in ["answer-marker", "tool-marker", "receipt-marker"] {
            assert!(original.contains(marker), "{original}");
        }
        for (marker, part) in [
            ("answer-marker", "a/reply"),
            ("receipt-marker", "a/receipt"),
            ("tool-marker", "a/log"),
        ] {
            app.key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL));
            app.paste(&format!(" {}", tr("Collapse", "折叠")));
            let menu = app.composer.menu.as_mut().unwrap();
            menu.selected = menu
                .matches()
                .iter()
                .position(|(_, choice)| matches!(choice, composer::Choice::Fold(id) if id == part))
                .unwrap();
            assert!(app.key(KeyCode::Enter.into()).is_none());
            let folded = screen(&mut app, 80, 25);
            assert!(!folded.contains(marker), "{folded}");
            assert!(folded.contains("[+]"));
            assert_eq!(app.composer.draft.editor.text, "draft-保留");
        }
        app.key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL));
        app.paste("fold");
        app.key(KeyCode::Enter.into());
        let result = screen(&mut app, 80, 25);
        assert!(result.contains("answer-marker"));
        assert!(!result.contains("tool-marker") && !result.contains("receipt-marker"));
    }

    #[test]
    fn f3_pinned_pages_survive_refresh_overlap_and_stream_updates() {
        let mut app = chat();
        let turn = |seq: i64| json!({"seq":seq,"request_id":seq.to_string(),"text":format!("question-{seq}"),"answer":format!("answer-{seq}")});
        app.personal.turns = (1..=12).map(turn).collect();
        screen(&mut app, 80, 18);
        for _ in 0..5 {
            app.key(KeyCode::PageUp.into());
            screen(&mut app, 80, 18);
        }
        let pinned = screen(&mut app, 80, 18);
        let mut new = (11..=15).map(turn).collect::<Vec<_>>();
        new.push(json!({"seq":16,"request_id":"16","status":"generating","text":"hello"}));
        app.personal.reading.merge_page(
            &mut app.personal.turns,
            &mut app.personal.next,
            &json!({"items":new,"next":11}),
            false,
        );
        assert_eq!(app.personal.turns.len(), 16);
        assert_eq!(app.personal.next, None);
        app.personal
            .delta(&json!({"request_id":"16","text":"test".repeat(500)}));
        app.composer.disconnected = true;
        app.appearance.saved = agent_channel::theme::Theme::Light;
        screen(&mut app, 32, 12);
        app.appearance.saved = agent_channel::theme::Theme::Dark;
        app.composer.disconnected = false;
        assert_eq!(screen(&mut app, 80, 18), pinned);
        assert_eq!(app.composer.draft.editor.text, "draft-保留");
    }

    #[test]
    fn f3_help_menu_and_dispatch_share_unavailability_reasons() {
        let mut app = chat();
        app.composer.disconnected = true;
        let blocked = app.send_block().unwrap();
        assert!(screen(&mut app, 100, 24).contains(&blocked));
        app.key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL));
        app.paste("help");
        app.key(KeyCode::Enter.into());
        assert!(
            matches!(&app.dialog,Some(Dialog::Notice(help)) if help.contains(&blocked) && help.contains("/fold"))
        );
        app.key(KeyCode::Esc.into());
        assert!(app.key(KeyCode::Enter.into()).is_none());
        assert_eq!(app.notice, blocked);
        let disabled = app.personal_block(personal::Operation::Pending).unwrap();
        app.key(KeyEvent::new(KeyCode::Char('k'), KeyModifiers::CONTROL));
        app.paste("pending");
        assert!(app.composer.menu.as_ref().unwrap().matches()[0]
            .0
            .contains(disabled));
        assert!(app.key(KeyCode::Enter.into()).is_none());
        assert_eq!(app.notice, disabled);
        assert_eq!(app.composer.draft.editor.text, "draft-保留");
    }

    #[tokio::test]
    async fn f3_reconnect_fills_gaps_without_crossing_recipients() {
        let old = vec![json!({"seq":1}), json!({"seq":2})];
        let reading = Viewport {
            anchor: Some(Anchor {
                id: "1/text".into(),
                offset: 0,
            }),
            ..Default::default()
        };
        let mut latest = json!({"items":[{"seq":5}],"next":5,"peer":{"address":"a"}});
        reading
            .fill_gap(&old, &mut latest, |n| async move {
                Ok(json!({"items":[{"seq":n-1}],"next":n-1,"peer":{"address":"a"}}))
            })
            .await
            .unwrap();
        assert_eq!(
            latest["items"],
            json!([{"seq":2},{"seq":3},{"seq":4},{"seq":5}])
        );
        assert_eq!(latest["next"], 2);
        latest["next"] = json!(5);
        assert!(reading
            .fill_gap(&old, &mut latest, |_| async move {
                Ok(json!({"items":[{"seq":4}],"next":4,"peer":{"address":"b"}}))
            })
            .await
            .is_err());
    }

    #[test]
    fn f3_project_stream_and_refresh_preserve_the_open_picker_and_reading_position() {
        let mut app = chat();
        app.project = "project".into();
        app.room.messages = vec![
            json!({"message_id":1,"kind":"reply","body":{"text":(1..=20).map(|n|format!("line {n}")).collect::<Vec<_>>().join("\n")}}),
        ];
        screen(&mut app, 65, 15);
        app.key(KeyCode::PageUp.into());
        let first = screen(&mut app, 65, 15);
        assert!(first.contains("line 8"));
        app.room
            .messages
            .push(json!({"message_id":2,"kind":"receipt","body":{"text":"new receipt"}}));
        app.composer.live = "streaming".repeat(100);
        assert_eq!(screen(&mut app, 65, 15), first);
        app.composer.live.clear();
        app.key(KeyEvent::new(KeyCode::Char('f'), KeyModifiers::CONTROL));
        app.scope_changed("project", "");
        assert!(app.composer.menu.is_some());
        assert!(app.key(KeyCode::Enter.into()).is_none());
        let after = screen(&mut app, 65, 15);
        assert!(after.contains("line 8"));
        assert_eq!(app.composer.draft.editor.text, "draft-保留");
        app.scope_changed("project", "new-instance");
        assert!(app.composer.reading.following() && app.composer.reading.choices.is_empty());
    }
}
