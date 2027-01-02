//! An unrelated project can rotate the home epoch while a task is open.
//! The old view still expires immediately. Keep only the user's input and
//! a comparison against a freshly authorized inbox, never an approval.
use super::*;
use sha2::{Digest, Sha256};

pub(super) struct Draft {
    id: String,
    binding: [u8; 32],
    input: Dialog,
}

fn binding(app: &App, id: &str) -> Option<[u8; 32]> {
    let board = &app.data["board"];
    if !matches!(app.tab, Tab::Tasks | Tab::Conversation)
        || app.project.is_empty()
        || id.is_empty()
        || board["instance"].as_str()?.is_empty()
        || !board["version"].is_u64()
    {
        return None;
    }
    let order = items(&board["orders"]).iter().find(|o| o["id"] == id)?;
    order["version"].as_u64()?;
    let encoded = serde_json::to_vec(&(
        &app.project,
        &board["instance"],
        &board["version"],
        &board["leader"],
        &board["seats"],
        &board["project_version"],
        order,
    ))
    .ok()?;
    Some(Sha256::digest(encoded).into())
}

impl Draft {
    pub(super) fn capture(app: &App, event: &Value) -> Option<Self> {
        if !matches!(app.tab, Tab::Tasks | Tab::Conversation)
            || event["reset"] == true
            || snapshot::stamp(event).is_none()
        {
            return None;
        }
        let row = app.rows.get(app.selected)?;
        let input =
            match app.dialog.as_ref()? {
                Dialog::Pick(ops, i) if *ops == row.ops && ops.contains(&Op::Rework) => {
                    Dialog::Pick(ops.clone(), *i)
                }
                Dialog::Confirm(Op::AcceptText, _) => {
                    let i = row.ops.iter().position(|op| *op == Op::Accept)?;
                    Dialog::Pick(row.ops.clone(), i)
                }
                Dialog::Write(
                    op @ (Op::Rework | Op::Answer | Op::Accept | Op::Promote),
                    editor,
                ) if row.ops.contains(op) => Dialog::Write(*op, editor.clone()),
                Dialog::Confirm(
                    op @ (Op::Rework | Op::Answer | Op::Accept | Op::Promote),
                    text,
                ) if row.ops.contains(op) => Dialog::Write(
                    *op,
                    Editor {
                        text: text.clone(),
                        cursor: text.len(),
                    },
                ),
                _ => return None,
            };
        Some(Self {
            id: row.id.clone(),
            binding: binding(app, &row.id)?,
            input,
        })
    }

    pub(super) fn resume(self, app: &mut App) {
        let position = app.rows.iter().position(|r| r.id == self.id);
        if let Some(index) = position.filter(|&i| {
            let ops = &app.rows[i].ops;
            app.dialog.is_none()
                && binding(app, &self.id) == Some(self.binding)
                && match &self.input {
                    Dialog::Pick(choices, _) => ops == choices,
                    Dialog::Write(op, _) => ops.contains(op),
                    _ => false,
                }
        }) {
            app.selected = index;
            app.dialog = Some(self.input);
        } else {
            app.nav.picker = Editor::default();
            app.notice = tr("Task changed. Select it again.", "工单已变化，请重新选择").into();
        }
    }
}
