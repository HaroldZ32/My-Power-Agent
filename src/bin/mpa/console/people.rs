use super::*;

#[derive(Clone, Default)]
pub(super) struct Panel;

impl App {
    pub(super) fn people_rows(&self) -> Vec<Row> {
        vec![Row::action(
            Op::Refresh,
            tr("People", "人员"),
            tr(
                "People requires a newer local daemon. Open the project team in Conversation.",
                "人员目录需要更新本机服务。可从秘书对话打开项目团队。",
            ),
        )]
    }
    pub(super) fn people_key(&mut self, key: KeyEvent) -> Option<(Op, String)> {
        if key.code == KeyCode::Enter {
            return Some((Op::Refresh, String::new()));
        }
        None
    }
    pub(super) async fn people_action(
        &mut self,
        _client: &AdminClient,
        _value: &str,
    ) -> Result<()> {
        self.reset();
        Ok(())
    }
    pub(super) fn people_editing(&self) -> bool {
        false
    }
    pub(super) fn people_paste(&mut self, _value: &str) {}
    pub(super) fn people_heading(&self) -> String {
        tr("People", "人员").into()
    }
    pub(super) fn people_hints(&self) -> String {
        tr(
            "R Refresh   Esc Back   Q Quit",
            "R 刷新   Esc 返回   Q 退出",
        )
        .into()
    }
}
