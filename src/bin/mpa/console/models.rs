//! The settings dialog owns its project snapshot and explicit selection.
//! Changes are sent only from the confirmation view, with the preview digest.
use super::*;
use ratatui::{
    layout::{Constraint, Layout},
    style::{Color, Style, Stylize},
    widgets::{Block, List, ListState, Paragraph, Wrap},
    Frame,
};
use std::collections::BTreeSet;
mod layers;
mod picker;
mod selection;

pub(super) fn display(s: &Value) -> String {
    if s.is_null() {
        return "—".into();
    }
    let h = text(&s["harness"]);
    let model = s["model"]
        .as_str()
        .unwrap_or(tr("host default", "宿主默认"));
    let model = match s["effort"].as_str() {
        Some(level) => format!("{model} · {} {level}", tr("effort", "强度")),
        None => model.to_string(),
    };
    if let Some(id) = s["profile_id"].as_str() {
        let suffix = if s["source_ref"].is_object() {
            format!(" · {}", source_id(&s["source_ref"]))
        } else {
            String::new()
        };
        format!("{h} · {model}  {id}@{}{suffix}", s["revision"])
    } else {
        format!("{h} · {model}")
    }
}

fn source_id(binding: &Value) -> String {
    format!(
        "{}·{}@{}",
        text(&binding["kind"]),
        text(&binding["source_id"]),
        binding["revision"]
    )
}

fn source_info<'a>(catalog: &'a Value, binding: &Value) -> Option<&'a Value> {
    items(&catalog["sources"])
        .iter()
        .find(|s| s["source_ref"] == *binding)
}

fn unavailable(catalog: &Value, profile: &Value) -> bool {
    let binding = &profile["source_ref"];
    binding.is_object() && source_info(catalog, binding).is_none_or(|s| s["available"] != true)
}

pub(super) fn describe_source(catalog: &Value, binding: &Value) -> String {
    if binding.is_null() {
        return tr("Host login", "原宿主登录").into();
    }
    let label = source_info(catalog, binding)
        .filter(|s| s["available"] == true)
        .map(|s| text(&s["alias"]))
        .unwrap_or(tr("Source missing or unavailable", "来源缺失或不可用"));
    format!("{label} · {}", source_id(binding))
}

mod redirect;

pub(super) fn team_preview(board: &Value, h: &str) -> String {
    ["leader", "member"]
        .into_iter()
        .map(|role| {
            let label = if role == "leader" {
                tr("Leader", "负责人")
            } else {
                tr("Member", "成员")
            };
            let d = &board["runtime_defaults"][role][h];
            if let Some(error) = d["error"].as_str() {
                return format!("{label}  ⚠ {error}");
            }
            if d.is_null() {
                return format!("{label}  {h} · {}", tr("host default", "宿主默认"));
            }
            format!(
                "{label}  {} · {}",
                display(&d["runtime"]),
                source(&d["source"])
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn source(v: &Value) -> &str {
    match text(v) {
        "host_default" => tr("host default", "宿主默认"),
        "global_default" => tr("global default", "全局默认"),
        "project_default" => tr("project default", "项目默认"),
        "profile" => tr("profile", "指定实例"),
        "preference" => tr("last choice", "上次选择"),
        "explicit" => tr("explicit", "显式设置"),
        "clear" => tr("service off", "关闭服务模型"),
        "cancel_pending" => tr("withdraw pending change", "撤回待生效项"),
        other => other,
    }
}

pub(super) fn effort_report(last: &Value) -> String {
    effort_line(tr("Effort", "强度"), &last["requested_effort"], last)
}

pub(super) fn saved_effort(runtime: &Value) -> String {
    // Staffing saves a selection for a future run. Roster observations predate it.
    effort_line(tr("Effort", "强度"), &runtime["effort"], &Value::Null)
}

pub(super) fn effort_status(status: &Value, reported: &Value) -> &'static str {
    match text(status) {
        "verified" if !text(reported).trim().is_empty() => tr("verified", "已核实"),
        "rejected" => tr("rejected", "已拒绝"),
        "mismatch" => tr("mismatch", "不符"),
        _ => tr("unverified", "未核实"),
    }
}

fn effort_line(label: &str, requested: &Value, last: &Value) -> String {
    format!(
        "{label} · {} {} → {} → {} · {}",
        tr("requested → sent → reported", "选择 → 下发 → 报告"),
        requested.as_str().unwrap_or("—"),
        last["sent_effort"].as_str().unwrap_or("—"),
        last["effort"].as_str().unwrap_or("—"),
        effort_status(&last["effort_status"], &last["effort"]),
    )
}

pub(super) fn seat_detail(board: &Value, id: &str) -> String {
    let mut lines = vec![
        format!(
            "{}  {}",
            person(board, id),
            if id == "secretary" {
                tr("Secretary", "秘书")
            } else if id == "manager" {
                tr("Manager", "主管")
            } else if board["leader"] == id {
                tr("Leader", "负责人")
            } else {
                tr("Member", "成员")
            }
        ),
        format!(
            "{}  {}",
            tr("Current", "当前"),
            display(&board["seats"][id])
        ),
    ];
    if let Some(sub) = board["sub_models"].get(id) {
        lines.push(format!(
            "{}  {}",
            tr("Sub-model", "子模型"),
            format_args!(
                "{} · {}",
                sub.as_str().unwrap_or("—"),
                board["sub_efforts"][id].as_str().unwrap_or("—")
            )
        ));
    }
    let last = &board["runtime_observations"][id];
    if let Some(run) = last["run"].as_str() {
        lines.push(format!(
            "{} {run} · {}\n{}  {} · {}  {}",
            tr("Last Run", "上次执行"),
            text(&last["harness"]),
            tr("Requested", "请求模型"),
            last["requested"].as_str().unwrap_or("—"),
            tr("Reported", "实际报告"),
            last["actual"].as_str().unwrap_or(tr("unknown", "未知"))
        ));
        lines.push(effort_report(last));
    }
    if let Some(error) = board["runtime_errors"][id].as_str() {
        lines.push(format!("⚠ {error}"))
    }
    if let Some(run) = board["pending_after"][id].as_str() {
        lines.push(format!(
            "{} {run}\n  {}",
            tr("After Run", "收尾后切换"),
            display(&board["pending_runtimes"][id])
        ));
    }
    if let Some(prefs) = board["preferences"][id].as_object() {
        lines.push(tr("Saved choices", "各宿主偏好").into());
        lines.extend(prefs.values().map(display));
    }
    lines.join("\n")
}

fn preview_text(board: &Value, p: &Value) -> String {
    let receipt = p["batch_id"].is_string() || p["request_id"].is_string();
    let title = if let Some(id) = p["batch_id"].as_str() {
        format!(
            "{} · {}  {id}",
            tr("Receipt", "回执"),
            tr("Applied batch", "已应用批次")
        )
    } else if let Some(id) = p["request_id"].as_str() {
        format!("{} {id}", tr("Receipt", "回执"))
    } else {
        tr("Review changes", "核对改动").to_owned()
    };
    let mut lines = vec![format!("{title} · v{}", p["version"])];
    for effect in items(&p["effects"]) {
        let when = match effect["after_run"].as_str() {
            _ if effect["impact"].is_object() => tr("Restart resident host", "重启常驻宿主").into(),
            _ if effect["after_session"] == true => {
                tr("Next service session only", "下次服务会话生效").into()
            }
            Some(id) => format!("{} {id}", tr("after Run", "收尾后")),
            None => tr("immediately", "立即生效").into(),
        };
        lines.push(format!(
            "\n{}  {when}\n  {}\n→ {} · {}",
            person(board, text(&effect["agent"])),
            display(&effect["old"]),
            display(&effect["new"]),
            source(&effect["source"])
        ));
        if effect["impact"].is_object() {
            lines.push(format!(
                "{}  {} → {}\n{}  {} {} · {} {}",
                tr("Sub-model", "子模型"),
                effect["old_sub_model"].as_str().unwrap_or("—"),
                effect["sub_model"].as_str().unwrap_or("—"),
                if receipt {
                    tr("Affected", "涉及")
                } else {
                    tr("Will stop", "将终止")
                },
                effect["impact"]["active_subagents"],
                tr("subagents", "个子会话"),
                effect["impact"]["active_exec_jobs"],
                tr("jobs", "项执行作业")
            ));
        }
        if effect["old_sub_effort"].is_string() || effect["sub_effort"].is_string() {
            lines.push(format!(
                "{}  {} → {}",
                tr("Sub-model effort", "子模型强度"),
                effect["old_sub_effort"].as_str().unwrap_or("—"),
                effect["sub_effort"].as_str().unwrap_or("—")
            ));
        }
        if effect["after_session"] == true {
            lines.push(
                tr(
                    "Appointments and permissions stay unchanged. Review the new login above.",
                    "任期和授权不变，请核对上方的新登录。",
                )
                .into(),
            );
        }
        if let Some(status) = effect["result"].as_str() {
            let label = match status {
                "degraded" => tr("Degraded", "启动失败，已降级"),
                "configured" => tr("Saved, offline", "已配置，宿主离线"),
                "started" => tr("Started", "已启动"),
                "paused" => tr("Paused", "已暂停"),
                "interrupted" => tr("Interrupted, verify restart", "中断，需核对启动状态"),
                "next_session" => tr("Saved for next session", "已保存，下次生效"),
                _ => status,
            };
            lines.push(format!("{label}  {}", text(&effect["reason"])));
        }
        if receipt && effect["new"].is_object() {
            // A saved selection does not establish that a host saw it. Only
            // the captain launched by this switch can report in its receipt.
            let report = if effect["impact"].is_object() {
                &effect["observation"]
            } else {
                &Value::Null
            };
            if let Some(model) = report["actual"].as_str() {
                lines.push(format!("{}  {model}", tr("Reported model", "宿主报告模型")));
            }
            lines.push(effort_line(
                tr("Effort", "强度"),
                &effect["new"]["effort"],
                report,
            ));
            if effect["sub_model"].is_string() {
                lines.push(effort_line(
                    tr("Sub-model effort", "子模型强度"),
                    &effect["sub_effort"],
                    &Value::Null,
                ));
            }
        }
        if !effect["pending"].is_null() {
            lines.push(format!(
                "{}  {}",
                tr("Replaces pending", "替换待生效项"),
                display(&effect["pending"])
            ));
        }
    }
    lines.join("\n")
}

#[derive(Default)]
struct Form {
    picked: bool,
    level: Option<(String, Value)>,
    original: Value,
    binding: Value,
    fields: [Editor; 4],
    index: usize,
}

impl Form {
    fn new(original: Value) -> Self {
        let mut form = Self::default();
        for (i, key) in ["profile_id", "name", "harness", "model"]
            .into_iter()
            .enumerate()
        {
            form.fields[i].insert(text(&original[key]));
        }
        if !original.is_null() {
            form.index = 1
        }
        if original["effort"].is_string() {
            form.level = Some((
                text(&original["model"]).to_owned(),
                original["effort"].clone(),
            ));
        }
        form.binding = original["source_ref"].clone();
        form.original = original;
        form
    }
    fn cycle(&mut self, catalog: &Value, back: bool) {
        let h = self.fields[2].text.trim();
        let mut sources = vec![Value::Null];
        sources.extend(
            items(&catalog["sources"])
                .iter()
                .filter(|s| s["harness"] == h && s["available"] == true)
                .map(|s| s["source_ref"].clone()),
        );
        let i = sources.iter().position(|s| *s == self.binding).unwrap_or(0);
        let next = if back {
            (i + sources.len() - 1) % sources.len()
        } else {
            (i + 1) % sources.len()
        };
        if self.picked && self.binding != sources[next] {
            self.fields[3] = Editor::default();
            self.picked = false;
            self.index = 3;
        }
        if self.binding != sources[next] {
            self.level = None;
        }
        self.binding = sources[next].clone();
    }
    fn body(&self, catalog: &Value) -> String {
        let mut lines = vec![tr(
            "Blank model uses the host default.",
            "模型留空表示宿主默认。",
        )
        .into()];
        for (idx, label) in [
            "ID",
            tr("Name", "名称"),
            "codex/dsh/agy/pi",
            tr("Model", "模型"),
        ]
        .iter()
        .enumerate()
        {
            let mut value = self.fields[idx].text.clone();
            if idx == self.index {
                value.insert(self.fields[idx].cursor, '│');
            }
            lines.push(format!(
                "{} {label}   {value}",
                if idx == self.index { "›" } else { " " }
            ));
        }
        if let Some((model, level)) = &self.level {
            if *model == self.fields[3].text.trim() {
                lines.push(format!(
                    "{}  {}",
                    tr("Effort", "推理强度"),
                    level.as_str().unwrap_or(tr("Host default", "宿主默认"))
                ));
            }
        }
        if items(&catalog["capabilities"]).contains(&json!("model.sources.v1")) {
            lines.push(format!(
                "{} {}  {}",
                if self.index == 4 { "›" } else { " " },
                tr("Login", "登录来源"),
                describe_source(catalog, &self.binding)
            ));
            if self.index == 4 {
                lines.push(tr("← → Select a private source or use the host login. Import with mpa models source.","← → 选私有来源或沿用宿主登录。用 mpa models source 导入。").into());
            }
        }
        lines.join("\n")
    }
    fn request(&self) -> Value {
        let values = self.fields.each_ref().map(|v| v.text.trim());
        let mut r = json!({"action":"create","profile_id":values[0],"name":values[1],"harness":values[2],"model":(!values[3].is_empty()).then_some(values[3])});
        if let Some((_, level)) = self.level.as_ref().filter(|(model, _)| model == values[3]) {
            r["effort"] = level.clone();
        } else if self.original["effort"].is_string() {
            r["effort"] = Value::Null;
        }
        if self.binding.is_object() || self.original["source_ref"].is_object() {
            r["source_ref"] = self.binding.clone();
        }
        if !self.original.is_null() {
            r["action"] = json!("edit");
            r["revision"] = self.original["revision"].clone()
        }
        r
    }
}

#[derive(Default, Copy, Clone, PartialEq, Eq)]
enum Audience {
    #[default]
    Work,
    Resident,
    Service,
}
impl Audience {
    fn name(self) -> &'static str {
        match self {
            Self::Work => tr("On demand", "按需席位"),
            Self::Resident => tr("Resident", "常驻成员"),
            Self::Service => tr("Services", "服务角色"),
        }
    }
    fn action(self, op: &str) -> String {
        let prefix = match self {
            Self::Work => "runtime",
            Self::Resident => "resident",
            Self::Service => "service",
        };
        if self == Self::Work && op == "apply" {
            "runtime.batch".into()
        } else {
            format!("{prefix}.{op}")
        }
    }
}
#[derive(Default)]
pub(super) struct Panel {
    audience: Audience,
    flow: layers::Flow,
    joining: Option<Value>,
    appointment: Option<Value>,
    clear_sub: bool,
    bind_after_create: bool,
    sub_model: Option<(Value, String)>,
    sub_effort: Option<Value>,
    picker: Option<picker::Picker>,
    manual_sub: bool,
    project: String,
    board: Value,
    catalog: Value,
    installed: Vec<HarnessKind>,
    selected: BTreeSet<String>,
    profiles: bool,
    role: usize,
    harness: usize,
    index: usize,
    scroll: u16,
    form: Option<Form>,
    manual: Option<Editor>,
    review: Option<(String, Value)>,
    pub(super) message: String,
}

impl Panel {
    fn members(&self) -> Vec<&str> {
        self.board["seats"]
            .as_object()
            .into_iter()
            .flatten()
            .filter(|(id, seat)| {
                let leader = self.board["leader"] == **id;
                (self.role == 0 || leader == (self.role == 1))
                    && (self.harness == 0
                        || seat["harness"] == HARNESSES[self.harness - 1].as_str())
            })
            .map(|(id, _)| id.as_str())
            .collect()
    }

    fn targets(&self) -> Vec<Value> {
        let mut rows = items(&self.catalog["profiles"]).to_vec();
        rows.extend(HARNESSES.iter().map(|h| json!({"harness":h.as_str()})));
        if self.supports_discovery() {
            rows.extend(items(&self.catalog["sources"]).iter().map(|source|json!({
                "harness":source["harness"],"source_ref":source["source_ref"],"name":describe_source(&self.catalog,&source["source_ref"])
            })));
        }
        rows
    }

    fn current(&self) -> Value {
        self.focus()
            .unwrap_or_else(|| self.targets().get(self.index).cloned().unwrap_or_default())
    }

    fn inspect(&mut self, body: String, request: Value) {
        self.scroll = 0;
        self.review = Some((body, request));
    }

    fn catalog_review(&mut self, mut request: Value) {
        request["version"] = self.catalog["version"].clone();
        let body = format!(
            "{}\n\n{request:#}",
            tr(
                "New settings apply only when selected. Existing Runs keep their inputs.",
                "保存后需另行选用。已领取的 Run 保持原配置。"
            )
        );
        self.bind_appointment(&mut request);
        self.inspect(body, request);
    }

    fn scoped(&self, op: &str, mut request: Value) -> Value {
        request["action"] = json!(self.audience.action(op));
        request["version"] = self.board["version"].clone();
        if self.audience != Audience::Service {
            request["expected_instance"] = self.board["instance"].clone();
        }
        if self.audience == Audience::Resident {
            request["project"] = json!(self.project);
        }
        self.bind_appointment(&mut request);
        request
    }
    fn stage_sub_model(&self, row: &mut Value) {
        if self.clear_sub {
            row["sub_model"] = Value::Null;
            if self.supports_effort() {
                row["sub_effort"] = Value::Null;
            }
        } else if let Some((_, model)) = &self.sub_model {
            row["sub_model"] = json!(model);
            // A manual ID has no level choice. Omit the field so the service
            // can retain a compatible setting or require a fresh selection.
            if self.supports_effort() {
                if let Some(level) = &self.sub_effort {
                    row["sub_effort"] = level.clone();
                }
            }
        }
    }
    fn preview(&mut self, choice: Value) -> Option<Value> {
        if self.selected.is_empty() {
            self.message = tr(
                "Select team members with Space first.",
                "先按空格选择团队成员。",
            )
            .into();
            return None;
        }
        if self.confirm_sub_login(&choice) {
            return None;
        }
        let changes = self
            .editing_ids()
            .iter()
            .map(|id| {
                let mut row = choice.clone();
                row["agent"] = json!(id);
                if self.audience == Audience::Resident {
                    self.stage_sub_model(&mut row);
                }
                row
            })
            .collect::<Vec<_>>();
        self.stage_changes(changes)
    }
    fn show_preview(&mut self, preview: Value) {
        let mut r = self.scoped(
            "apply",
            json!({"preview":preview["preview"],"changes":preview["changes"]}),
        );
        r["version"] = preview["version"].clone();
        if self.audience != Audience::Service {
            r["expected_instance"] = preview["instance"].clone();
        }
        self.inspect(preview_text(&self.board, &preview), r);
    }

    pub(super) fn paste(&mut self, value: &str) {
        if let Some(p) = &mut self.picker {
            p.paste(value);
            return;
        }
        if self.layered() && self.manual.is_none() && self.review.is_none() {
            self.layer_paste(value);
            return;
        }
        if let Some(entry) = &mut self.manual {
            entry.insert(value)
        } else if let Some(f) = &mut self.form {
            if let Some(entry) = f.fields.get_mut(f.index) {
                entry.insert(value)
            }
        }
    }

    pub(super) fn key(&mut self, key: KeyCode) -> Option<Value> {
        use KeyCode::*;
        self.message.clear();
        if let Some((_, r)) = &mut self.review {
            match key {
                Esc | Enter | Char('n') if r.is_null() && self.appointment.is_some() => {
                    return Some(json!({"action":"close"}))
                }
                Esc | Char('n') => {
                    self.bind_after_create = false;
                    if self.layered() {
                        self.sub_model = None;
                        self.sub_effort = None;
                        self.clear_sub = false;
                    }
                    self.review = None;
                    self.scroll = 0;
                }
                Enter if r.is_null() => {
                    self.review = None;
                    self.scroll = 0;
                }
                Char('q') if r.is_null() => return Some(json!({"action":"close"})),
                Down | PageDown => self.scroll = self.scroll.saturating_add(3),
                Up | PageUp => self.scroll = self.scroll.saturating_sub(3),
                Char('y' | 'Y') if !r.is_null() => {
                    if r.get("request_id").is_none() {
                        match mint_random_hex(16) {
                            Ok(k) => r["request_id"] = json!(k),
                            Err(e) => {
                                self.message = e.to_string();
                                return None;
                            }
                        }
                    }
                    return Some(r.clone());
                }
                _ => {}
            }
            return None;
        }
        if let Some(entry) = &mut self.manual {
            match key {
                Esc => {
                    self.manual = None;
                    self.manual_sub = false;
                }
                Enter => {
                    let value = entry.text.trim().to_owned();
                    self.manual = None;
                    if std::mem::take(&mut self.manual_sub) {
                        self.sub_choice((!value.is_empty()).then_some(value));
                        return self.review_sub();
                    }
                    return self.choose_model((!value.is_empty()).then_some(value));
                }
                k => entry.edit(k),
            }
            return None;
        }
        if self.layered() {
            if key == Enter {
                if let Some(choice) = self.flow.saved.take() {
                    return self.preview(choice);
                }
            } else {
                self.flow.saved = None;
            }
            return self.layer_key(key);
        }
        if self.supports_discovery()
            && self.form.as_ref().is_some_and(|f| {
                (key == F(5) && f.index >= 3)
                    || (key == Enter && f.index == 3 && f.fields[3].text.is_empty())
            })
        {
            return self.discover(false, key == F(5));
        }
        if let Some(f) = &mut self.form {
            let source = items(&self.catalog["capabilities"]).contains(&json!("model.sources.v1"));
            match key {
                Esc => self.form = None,
                Up | BackTab => {
                    f.index = if f.index == 4 {
                        3
                    } else if !f.original.is_null() {
                        1
                    } else {
                        f.index.saturating_sub(1)
                    };
                }
                Enter | Tab if f.index < 3 => {
                    f.index = if f.original.is_null() { f.index + 1 } else { 3 };
                }
                Enter | Tab if f.index == 3 && source => {
                    f.index = 4;
                }
                Left | Right | Char(' ') if f.index == 4 => f.cycle(&self.catalog, key == Left),
                Enter | Tab => {
                    let r = f.request();
                    if unavailable(&self.catalog, &r) {
                        self.message =
                            tr("Choose an available login.", "请改选可用的登录来源。").into();
                        return None;
                    }
                    if r["action"] == "edit" && self.supports_effort() {
                        return Some(json!({"action":"review_edit","profile":r}));
                    }
                    self.form = None;
                    self.catalog_review(r)
                }
                k => {
                    if let Some(entry) = f.fields.get_mut(f.index) {
                        let prior = entry.text.clone();
                        entry.edit(k);
                        if f.index == 2 && entry.text != prior {
                            f.binding = Value::Null;
                            f.level = None;
                            if f.picked {
                                f.fields[3] = Editor::default();
                                f.picked = false;
                            }
                        }
                    }
                }
            }
            return None;
        }
        let n = if self.profiles {
            self.targets().len()
        } else {
            self.members().len()
        };
        let target = self.current();
        let has_profile = target["profile_id"].is_string();
        let h = &target["harness"];
        let id = &target["profile_id"];
        let revision = &target["revision"];
        match key {
            Esc | Char('q') => return Some(json!({"action":"close"})),
            Tab
            | BackTab
            | Char(
                'r' | 'w' | 'R' | 'S' | 'c' | 'g' | '1' | '2' | 'n' | 'e' | 'v' | 'x' | 'D' | '?',
            ) if self.appointment.is_some() => {
                self.message = tr(
                    "Choose a profile for this appointment. Manage shared settings in Settings.",
                    "请选择此任职的模型实例。共享设置请到配置页管理。",
                )
                .into();
            }
            Char('r') => return Some(json!({"action":"reload"})),
            Char('w' | 'R' | 'S') => {
                return Some(
                    json!({"action":"audience","value":match key{Char('S')=>"service",Char('R')=>"resident",_=>"work"}}),
                )
            }
            Char('s') if self.audience == Audience::Resident => {
                self.sub_model = None;
                self.sub_effort = None;
                self.clear_sub = !self.clear_sub;
                self.message = if self.clear_sub {
                    tr("Clear sub-model on restart.", "重启时清空子模型。")
                } else {
                    tr("Keep sub-model.", "保留子模型。")
                }
                .into();
            }
            Char('U') if self.audience == Audience::Service => {
                return self.preview(json!({"clear":true}))
            }
            Char('l') => language::toggle(),
            Tab | BackTab => {
                self.profiles = !self.profiles;
                self.index = 0;
                self.scroll = 0;
            }
            Up => {
                self.index = self.index.saturating_sub(1);
                self.scroll = 0;
            }
            Down => {
                self.index = (self.index + 1).min(n.saturating_sub(1));
                self.scroll = 0;
            }
            PageUp => self.scroll = self.scroll.saturating_sub(3),
            PageDown => self.scroll = self.scroll.saturating_add(3),
            Char('f') if !self.profiles && self.audience != Audience::Service => {
                self.role = (self.role + 1) % 3;
                self.index = 0;
            }
            Char('h') if !self.profiles => {
                self.harness = (self.harness + 1) % 5;
                self.index = 0;
            }
            Char(' ') if !self.profiles => {
                let id = self.members().get(self.index)?.to_string();
                if !self.selected.remove(&id) {
                    if self.audience == Audience::Service {
                        self.selected.clear();
                    }
                    self.selected.insert(id);
                }
            }
            Char('a') if !self.profiles && self.audience != Audience::Service => {
                let visible = self
                    .members()
                    .into_iter()
                    .map(String::from)
                    .collect::<Vec<_>>();
                let clear = visible.iter().all(|id| self.selected.contains(id));
                for id in visible {
                    if clear {
                        self.selected.remove(&id);
                    } else {
                        self.selected.insert(id);
                    }
                }
            }
            Char('c') => self.selected.clear(),
            Enter if !self.profiles => {
                let prior = self.selected.clone();
                if self.selected.is_empty() {
                    self.selected
                        .insert(self.members().get(self.index)?.to_string());
                }
                self.edit_people(prior);
            }
            Char('u') if self.audience == Audience::Work => {
                return self.preview(json!({"cancel_pending":true}))
            }
            Char('b') if self.profiles && self.audience == Audience::Resident => {
                return self.discover(true, false)
            }
            Char('d') | F(5) if self.profiles => return self.discover(false, key == F(5)),
            Char('n') => self.form = Some(Form::new(Value::Null)),
            Char('e') if self.profiles && has_profile => self.form = Some(Form::new(target)),
            Char('v') if self.profiles && has_profile => {
                return Some(json!({"action":"references","profile_id":id}))
            }
            Char('x' | 'D') if self.profiles && has_profile => {
                let action = if key == Char('D') {
                    "delete"
                } else if target["disabled"] == true {
                    "enable"
                } else {
                    "disable"
                };
                return Some(
                    json!({"action":"references","profile_id":id,"next":action,"revision":revision}),
                );
            }
            Char('F') if self.profiles => {
                if self.selected.len() != 1 {
                    self.message = tr(
                        "Select one seat to forget a saved choice.",
                        "请先选择一名成员再清除其偏好。",
                    )
                    .into();
                    return None;
                }
                let agent = self.selected.first()?;
                let old = &self.board["preferences"][agent][text(h)];
                if old.is_null()
                    || self.board["seats"][agent]["harness"] == *h
                    || self.board["pending_runtimes"][agent]["harness"] == *h
                {
                    self.message = tr(
                        "Choose an inactive host with a saved choice.",
                        "请选择已保存偏好且未在用的宿主。",
                    )
                    .into();
                    return None;
                }
                let mut r = self.scoped("forget", json!({"harness":h,"agent":agent}));
                if self.audience != Audience::Work {
                    r["expected"] = old.clone();
                }
                self.inspect(
                    format!(
                        "{}  #{agent}\n{}",
                        tr("Forget saved choice", "清除已保存的偏好"),
                        display(old)
                    ),
                    r,
                );
            }
            Char('g' | '1' | '2') if self.profiles => {
                if !has_profile && target["source_ref"].is_object() {
                    self.message = tr(
                        "Save or choose a bound profile first.",
                        "请先保存或选择绑定来源的实例。",
                    )
                    .into();
                    return None;
                }
                if key != Char('g') && !self.allowed(&target) {
                    return None;
                }
                if has_profile
                    && (target["disabled"] == true || unavailable(&self.catalog, &target))
                {
                    self.message = tr("This profile is disabled.", "此实例已停用。").into();
                    return None;
                }
                let mut r = json!({"action":"default.set","harness":h,"profile_id":id});
                if has_profile {
                    r["revision"] = revision.clone()
                }
                if key != Char('g') {
                    if self.project.is_empty() || self.audience == Audience::Service {
                        self.message = tr("Choose a project first.", "请先选择项目。").into();
                        return None;
                    }
                    r["project"] = json!(self.project);
                    r["expected_instance"] = self.board["instance"].clone();
                    r["role"] = json!(if key == Char('1') { "leader" } else { "member" });
                }
                self.catalog_review(r)
            }
            Enter | Char('0' | 'i' | 'm') if self.profiles => {
                let installed = self.installed.iter().any(|kind| kind.as_str() == h);
                if !self.allowed(&target) {
                    return None;
                }
                if !installed || target["disabled"] == true || unavailable(&self.catalog, &target) {
                    self.message = tr(
                        "Host or login unavailable, or profile disabled. Refresh after repair.",
                        "未安装宿主、来源不可用或实例已停用。修复后请刷新。",
                    )
                    .into();
                    return None;
                }
                if target["source_ref"].is_object() {
                    match key {
                        Enter if !has_profile => return self.discover(false, false),
                        Char('0') => return self.choose_model(None),
                        Char('i') => {
                            self.message = tr(
                                "Choose a host row to inherit its defaults.",
                                "请在宿主行继承默认值。",
                            )
                            .into();
                            return None;
                        }
                        _ => {}
                    }
                }
                if key == Char('m') {
                    self.manual = Some(Editor::default());
                    return None;
                }
                let choice = match key {
                    Char('0') => json!({"harness":h,"model":null}),
                    Char('i') => json!({"harness":h,"inherit":true}),
                    _ if has_profile => json!({"profile_id":id,"revision":revision}),
                    _ => json!({"harness":h}),
                };
                return self.preview(choice);
            }
            Char('?') => self.inspect(help().into(), Value::Null),
            _ => {}
        }
        None
    }

    fn details(&self) -> String {
        if self.profiles {
            let p = self.current();
            if p.is_null() {
                return tr(
                    "Choose a login with the arrow keys.",
                    "请用方向键选择登录来源。",
                )
                .into();
            }
            let h = text(&p["harness"]);
            let mut lines = vec![
                display(&p),
                describe_source(&self.catalog, &p["source_ref"]),
            ];
            if let Some((_, model)) = &self.sub_model {
                lines.push(format!("{}  {model}", tr("Staged sub-model", "待选子模型")));
            }
            if !self.installed.iter().any(|v| v.as_str() == h) {
                lines.push(tr("Host not detected", "未检测到宿主").into())
            }
            if p["disabled"] == true {
                lines.push(tr("Disabled", "已停用").into())
            }
            for d in items(&self.catalog["defaults"]) {
                if d["harness"] == h
                    && (d["instance"] == "" || d["instance"] == self.board["instance"])
                {
                    lines.push(format!(
                        "{}  {}@{}",
                        d["role"]
                            .as_str()
                            .filter(|s| !s.is_empty())
                            .unwrap_or(tr("Global", "全局")),
                        text(&d["profile_id"]),
                        d["revision"]
                    ));
                }
            }
            lines.extend(self.selected.iter().map(|id| {
                format!(
                    "{}  {}",
                    person(&self.board, id),
                    display(&self.board["seats"][id])
                )
            }));
            lines.join("\n")
        } else {
            self.members()
                .get(self.index)
                .map(|id| seat_detail(&self.board, id))
                .unwrap_or_else(|| {
                    tr(
                        "No matching seats. Tab opens profiles.",
                        "无匹配席位。Tab 可管理实例。",
                    )
                    .into()
                })
        }
    }

    pub(super) fn draw(&self, f: &mut Frame) {
        if let Some(picker) = &self.picker {
            picker.draw(f, &self.catalog);
            return;
        }
        let area = f.area();
        let narrow = area.width < 82;
        let [title, body, foot] = Layout::vertical([
            Constraint::Length(1),
            Constraint::Min(5),
            Constraint::Length(if narrow { 3 } else { 2 }),
        ])
        .areas(area);
        let heading = if let Some(a) = &self.appointment {
            format!(
                "#{}  ·  {}  {}",
                text(&a["person_id"]),
                self.audience.name(),
                if self.audience == Audience::Service {
                    text(&a["role"])
                } else {
                    &self.project
                }
            )
        } else {
            format!(
                "{}  {}  ·  {} {}",
                self.audience.name(),
                if self.audience == Audience::Service {
                    ""
                } else {
                    &self.project
                },
                self.selected.len(),
                tr("selected", "已选")
            )
        };
        f.render_widget(Paragraph::new(heading).bold().fg(Color::Cyan), title);
        let mut hint = tr(
            "Enter Edit · Space Pick · Tab Profiles · ? Help",
            "回车修改 · 空格勾选 · Tab 实例 · ? 帮助",
        );
        let message = |area: ratatui::layout::Rect, body: &str, f: &mut Frame| {
            let panel = Paragraph::new(body)
                .wrap(Wrap { trim: false })
                .block(Block::bordered());
            let extra = panel
                .line_count(area.width)
                .saturating_sub(area.height as usize);
            f.render_widget(
                panel.scroll((self.scroll.min(extra.min(u16::MAX as usize) as u16), 0)),
                area,
            );
        };
        if let Some((summary, r)) = &self.review {
            message(body, summary, f);
            hint = if r.is_null() {
                tr("↑↓ Read · Esc Back", "↑↓ 阅读 · Esc 返回")
            } else {
                tr(
                    "↑↓ Read · Y Confirm · Esc Cancel",
                    "↑↓ 阅读 · Y 确认 · Esc 取消",
                )
            };
        } else if let Some(entry) = &self.manual {
            let mut value = entry.text.clone();
            value.insert(entry.cursor, '│');
            message(
                body,
                &format!(
                    "{}  {}\n\n{value}",
                    text(&self.current()["harness"]),
                    if self.manual_sub {
                        tr("Sub-model ID · blank clears", "子模型 ID · 留空清除")
                    } else {
                        tr(
                            "Model ID (blank uses host default)",
                            "模型 ID（留空使用宿主默认）",
                        )
                    }
                ),
                f,
            );
            hint = tr("Enter Preview · Esc Cancel", "Enter 预览 · Esc 取消");
        } else if self.layered() {
            self.draw_layer(f, body);
            hint = tr(
                "↑↓ Enter · Search · PgDn More · Esc Back · ? Help",
                "↑↓ 回车 · 输入筛选 · PgDn 详情 · Esc 返回 · ? 帮助",
            );
        } else if let Some(form) = &self.form {
            message(body, &form.body(&self.catalog), f);
            hint = tr(
                "F5 Models · Tab Next · ↑ Back · Esc",
                "F5 模型 · Tab 下一项 · ↑ 上一项 · Esc",
            );
        } else {
            let (name, rows): (String, Vec<String>) = if self.profiles {
                hint = if self.appointment.is_some() {
                    tr(
                        "d Models · m ID · Enter Preview · Esc People",
                        "d 模型 m 手填 Enter 预览 Esc 人员",
                    )
                } else {
                    tr(
                        "d Models · m ID · Enter Preview · Tab Team · R Resident · S Services · ? Help",
                        "d 模型 m 手填 Enter 预览 Tab 团队 R 常驻 S 服务 ? 帮助",
                    )
                };
                (
                    if self.audience == Audience::Resident {
                        if self.clear_sub {
                            tr("b Select · s Clear sub-model", "b 选子模型 · s 清空")
                        } else if self.sub_model.is_some() {
                            tr("b Change · s Reset sub-model", "b 重选子模型 · s 重置")
                        } else {
                            tr("b Select · s Keep sub-model", "b 选子模型 · s 保留")
                        }
                    } else {
                        tr("Profiles", "模型实例")
                    }
                    .into(),
                    self.targets()
                        .iter()
                        .map(|p| {
                            if let Some(label) = p["name"].as_str() {
                                format!(
                                    "{}{} · {}",
                                    if p["disabled"] == true || unavailable(&self.catalog, p) {
                                        "× "
                                    } else {
                                        ""
                                    },
                                    label,
                                    display(p)
                                )
                            } else {
                                format!(
                                    "{} · {}",
                                    text(&p["harness"]),
                                    tr("Last choice", "恢复上次选择")
                                )
                            }
                        })
                        .collect(),
                )
            } else {
                let role = [
                    tr("All", "全部"),
                    tr("Leader", "负责人"),
                    tr("Member", "成员"),
                ][self.role];
                let h = if self.harness == 0 {
                    "*"
                } else {
                    HARNESSES[self.harness - 1].as_str()
                };
                (
                    format!("{role} · {h}"),
                    self.members()
                        .iter()
                        .map(|id| {
                            format!(
                                "{} #{} {}  {}",
                                if self.selected.contains(*id) {
                                    "[x]"
                                } else {
                                    "[ ]"
                                },
                                id,
                                if self.board["leader"] == **id {
                                    "★"
                                } else {
                                    ""
                                },
                                display(&self.board["seats"][*id])
                            )
                        })
                        .collect(),
                )
            };
            let [list, detail] = if narrow {
                Layout::vertical([Constraint::Percentage(46), Constraint::Percentage(54)])
                    .areas(body)
            } else {
                Layout::horizontal([Constraint::Percentage(48), Constraint::Percentage(52)])
                    .areas(body)
            };
            let mut state =
                ListState::default().with_selected((self.index < rows.len()).then_some(self.index));
            f.render_stateful_widget(
                List::new(rows)
                    .block(Block::bordered().title(name))
                    .highlight_style(Style::default().black().on_cyan().bold())
                    .highlight_symbol("› "),
                list,
                &mut state,
            );
            message(detail, &self.details(), f);
        }
        f.render_widget(
            Paragraph::new(if self.message.is_empty() {
                hint
            } else {
                &self.message
            })
            .wrap(Wrap { trim: true })
            .fg(Color::Yellow),
            foot,
        );
    }
}

fn help() -> &'static str {
    tr("Select a project in Settings. w On demand, R Resident, S Services. d opens candidates for the selected login. F5 refreshes, Ctrl+E enters an ID. In resident mode b selects a sub-model and s toggles keep or clear. Review the affected jobs and sessions before restarting. In Services select one role at a time. U removes its model.\n\nSpace toggles one seat. f/h filter role and host. a toggles visible seats, c clears all, Tab opens profiles. Enter previews the selected profile or last choice. m enters a model ID, F forgets an inactive host for one seat, 0 uses host default, i inherits project/global defaults, u withdraws pending choices. Only Y applies a reviewed change.\n\nn New, e Edit, v References, x Disable/enable, D Delete. g Global default, 1 Leader default, 2 Member default. On a host row these keys clear that default. PgUp/PgDn read details. r Reload, l Language. Esc returns.",
       "在配置页先选项目。w 按需席位，R 常驻成员，S 服务角色。d 查所选来源候选，F5 刷新，Ctrl+E 手填。常驻模式 b 选子模型，s 切换保留或清空，重启前核对将终止的会话和作业。服务模式一次选择一个角色，U 解除该角色的模型。\n\n空格切换单人，f/h 筛选角色和宿主，a 切换可见成员，c 清空，Tab 查看实例。Enter 预览所选实例或该宿主上次选择。m 输入模型 ID，F 清除单人未在用的宿主偏好，0 使用宿主原生默认，i 重新继承项目或全局默认，u 撤回待生效项。核对后按 Y 才写入。\n\nn 新建，e 编辑，v 查引用，x 停用或启用，D 删除。g 设全局默认，1 设负责人默认，2 设成员默认。在宿主行操作可清除对应默认值。PgUp/PgDn 阅读详情，r 刷新，l 切换语言，Esc 返回。")
}

impl App {
    pub(super) async fn model_action(&mut self, client: &AdminClient, raw: &str) -> Result<()> {
        let joining = if self.models.is_none() && raw == "staffing" {
            Some(
                self.staffing
                    .as_ref()
                    .ok_or("stale_team_selection")?
                    .member_target()?,
            )
        } else {
            None
        };
        let appointment = if self.models.is_none() && raw.starts_with('{') {
            Some(redirect::validate_appointment(client, raw).await?)
        } else {
            None
        };
        let project = self
            .models
            .as_ref()
            .map(|p| p.project.clone())
            .or_else(|| {
                joining
                    .as_ref()?
                    .get("project")?
                    .as_str()
                    .map(str::to_owned)
            })
            .or_else(|| {
                appointment
                    .as_ref()?
                    .get("project")?
                    .as_str()
                    .map(str::to_owned)
            })
            .unwrap_or_else(|| self.project.clone());
        let mut focus_profile = false;
        let role = if self.models.is_none() {
            match raw.trim_end_matches(".default") {
                "secretary" => Some("secretary"),
                "manager" => Some("manager"),
                _ => None,
            }
        } else {
            None
        };
        let mut audience = match appointment.as_ref().map(|v| text(&v["mode"])) {
            Some("resident") => Audience::Resident,
            Some("service") => Audience::Service,
            _ if role.is_some() => Audience::Service,
            _ => Audience::Work,
        };
        let mut receipt = None;
        let mut note = String::new();
        if let Some(panel) = &mut self.models {
            let req: Value = serde_json::from_str(raw).map_err(|e| e.to_string())?;
            if let Some(target) = &panel.appointment {
                if req["action"] == "discover" {
                    redirect::recheck(client, target).await?;
                } else if req["expected_appointment"] != *target {
                    return Err("appointment_changed_refresh_people".into());
                }
            }
            focus_profile = panel.profiles;
            audience = panel.audience;
            match text(&req["action"]) {
                "staffing.selection" => {
                    let target = panel.joining.as_ref().ok_or("stale_team_selection")?;
                    self.staffing
                        .as_mut()
                        .ok_or("stale_team_selection")?
                        .accept_member(target, &req["choice"], &panel.catalog["profiles"])?;
                    self.models = None;
                    return Ok(());
                }
                "discover" => {
                    panel.start(client, req);
                    return Ok(());
                }
                "audience" => {
                    audience = match text(&req["value"]) {
                        "resident" => Audience::Resident,
                        "service" => Audience::Service,
                        _ => Audience::Work,
                    };
                    focus_profile = false;
                }
                "create" if panel.bind_after_create => {
                    let created = client.models(req).await?;
                    panel.bind_after_create = false;
                    panel.review = None;
                    panel.catalog = client.models(json!({"action":"list"})).await?;
                    let profile_index = items(&panel.catalog["profiles"])
                        .iter()
                        .position(|p| {
                            p["profile_id"] == created["profile_id"]
                                && p["revision"] == created["revision"]
                        })
                        .ok_or("profile_revision_changed")?;
                    if panel.layered() {
                        panel.flow.saved = Some(
                            json!({"profile_id":created["profile_id"],"revision":created["revision"]}),
                        );
                    } else {
                        panel.profiles = true;
                        panel.index = profile_index;
                    }
                    panel.profile_saved(&created)?;
                    panel.message = if panel.selected.is_empty() {
                        tr(
                            "Saved · g Global · 1 Leader · 2 Member",
                            "已保存 · g 全局 · 1 负责人 · 2 成员",
                        )
                    } else {
                        tr(
                            "Profile saved. Enter reviews seat changes.",
                            "已保存实例。回车核对席位改动。",
                        )
                    }
                    .into();
                    return Ok(());
                }
                "runtime.batch" | "resident.apply" | "service.apply" => {
                    let result = if req["action"] == "runtime.batch" {
                        client.work(&panel.project, req).await?
                    } else {
                        focus_profile = false;
                        client.models(req).await?
                    };
                    // A refresh may fail after the write succeeded. Retain
                    // the receipt even then and retire the confirmation.
                    let body = preview_text(&panel.board, &result);
                    panel.inspect(body.clone(), Value::Null);
                    receipt = Some(body);
                }
                "resident.forget" | "service.forget" => {
                    client.models(req).await?;
                    note = tr("Saved choice cleared.", "已清除偏好。").into();
                }
                "runtime.preview" | "resident.preview" | "service.preview" => {
                    let p = if audience == Audience::Work {
                        client.work(&panel.project, req).await?
                    } else {
                        client.models(req).await?
                    };
                    if !p["preview"].is_string()
                        || !p["effects"].is_array()
                        || panel.appointment.as_ref() != p.get("expected_appointment")
                    {
                        return Err("invalid_runtime_preview".into());
                    }
                    panel.check_sub(&p)?;
                    panel.show_preview(p);
                    return Ok(());
                }
                "runtime.forget" => {
                    client.work(&panel.project, req).await?;
                    note = tr("Saved choice cleared.", "已清除偏好。").into();
                }
                "review_edit" => {
                    let profile = &req["profile"];
                    let refs = client
                        .models(json!({"action":"references","profile_id":profile["profile_id"]}))
                        .await?;
                    let old = items(&panel.catalog["profiles"])
                        .iter()
                        .find(|p| {
                            p["profile_id"] == profile["profile_id"]
                                && p["revision"] == profile["revision"]
                        })
                        .ok_or("profile_revision_changed")?;
                    let body = format!(
                        "{}\n{} → {}\n{}\n{:#}",
                        tr(
                            "Save a shared revision. Existing seats keep their pinned choices.",
                            "保存共享实例新修订，已分配的席位保留原绑定。"
                        ),
                        display(old),
                        display(profile),
                        tr("Current references", "当前引用"),
                        refs["references"]
                    );
                    panel.catalog_review(profile.clone());
                    if let Some((text, _)) = &mut panel.review {
                        text.push_str("\n\n");
                        text.push_str(&body);
                    }
                    panel.form = None;
                    return Ok(());
                }
                "references" => {
                    let mut lookup = json!({"action":"references","profile_id":req["profile_id"]});
                    let response = client.models(lookup.clone()).await?;
                    let mut body = format!(
                        "{}\n\n{:#}",
                        tr("Current references", "当前引用"),
                        response["references"]
                    );
                    if let Some(next) = req["next"].as_str() {
                        lookup["action"] = json!(next);
                        lookup["revision"] = req["revision"].clone();
                        lookup["version"] = panel.catalog["version"].clone();
                        body = format!(
                            "{next}  {}@{}\n{body}",
                            text(&req["profile_id"]),
                            req["revision"]
                        );
                        panel.inspect(body, lookup);
                    } else {
                        panel.inspect(body, Value::Null)
                    }
                    return Ok(());
                }
                "reload" => {}
                _ => {
                    let result = client.models(req).await?;
                    note = format!("{} v{}", tr("Saved", "已保存"), result["version"]);
                }
            }
            if panel.appointment.is_some() {
                panel.inspect(receipt.unwrap_or(note), Value::Null);
                return Ok(());
            }
        }
        let catalog = client.models(json!({"action":"list"})).await.map_err(|e| {
            format!(
                "{}  {e}",
                tr(
                    "Use a local daemon supporting model profiles.",
                    "请连接支持模型实例的本机守护进程。"
                )
            )
        })?;
        if !items(&catalog["capabilities"]).contains(&json!("models.v1")) {
            return Err(tr(
                "Upgrade the daemon before editing models.",
                "修改模型前请升级守护进程。",
            )
            .into());
        }
        if appointment.is_some()
            && !items(&catalog["capabilities"]).contains(&json!("models.appointment.v1"))
        {
            return Err(tr(
                "Update the local daemon to edit an appointment from People.",
                "请升级本机服务后再通过人员页编辑任职。",
            )
            .into());
        }
        if let Some(role) = role {
            if !items(&catalog["capabilities"]).contains(&json!("service.models.v1")) {
                self.dialog = Some(Dialog::Write(
                    Op::Talk(Action::Model(role)),
                    Editor::default(),
                ));
                return Ok(());
            }
        }
        let board = match audience {
            Audience::Work if project.is_empty() => Value::Null,
            Audience::Work => client.work(&project, json!({"action":"list"})).await?,
            role => {
                let cap = role.action("models.v1");
                if !items(&catalog["capabilities"]).contains(&json!(cap)) {
                    return Err(tr(
                        "Upgrade the daemon to manage this role.",
                        "请升级守护进程后再配置此角色。",
                    )
                    .into());
                }
                let mut req = json!({"action":role.action("list")});
                if role == Audience::Resident {
                    if project.is_empty() {
                        return Err(tr("Choose a project first.", "请先选择项目。").into());
                    }
                    req["project"] = json!(project);
                }
                client.models(req).await?
            }
        };
        if board["enabled"] == true
            && !items(&board["capabilities"]).contains(&json!("runtime.batch.v1"))
        {
            return Err(tr(
                "Batch settings unavailable. Upgrade the daemon.",
                "服务不支持批量配置，请先升级。",
            )
            .into());
        }
        if let Some(a) = &appointment {
            if board["version"] != a["version"]
                || (audience != Audience::Service && board["instance"] != a["instance"])
                || board["seats"].get(text(&a["agent_id"])).is_none()
            {
                return Err("appointment_changed_refresh_people".into());
            }
        }
        if let Some(target) = &joining {
            if board["instance"] != target["instance"]
                || board["version"] != target["version"]
                || board["seats"][text(&target["agent"])].is_object()
            {
                return Err("stale_team_selection".into());
            }
        }
        self.models = Some(Panel {
            project,
            audience,
            review: receipt.map(|s| (s, Value::Null)),
            profiles: focus_profile || (audience == Audience::Work && board["enabled"] != true),
            catalog,
            board,
            installed: detected(),
            message: note,
            ..Default::default()
        });
        if let Some(target) = joining {
            let panel = self.models.as_mut().unwrap();
            let id = text(&target["agent"]).to_owned();
            if target["leader"] == true {
                panel.board["leader"] = json!(id);
            }
            panel.selected.insert(id);
            panel.profiles = false;
            panel.joining = Some(target);
            panel.edit_people(BTreeSet::new());
        } else if let Some(a) = appointment {
            let panel = self.models.as_mut().unwrap();
            panel.edit_appointment(a);
        } else if let Some(role) = role {
            let panel = self.models.as_mut().unwrap();
            panel.select_service(role);
            if panel.current().is_null() {
                return Ok(());
            }
            if raw.ends_with(".default") {
                if let Some(r) = panel.choose_model(None) {
                    let preview = client.models(r).await?;
                    panel.show_preview(preview);
                }
            } else if panel.supports_discovery() {
                if let Some(request) = panel.discover(false, false) {
                    panel.start(client, request);
                }
            } else {
                panel.key(KeyCode::Char('m'));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ratatui::backend::TestBackend;
    use KeyCode::{Char, Enter, Esc, Tab as Switch};
    fn panel() -> Panel {
        Panel {
            project: "demo".into(),
            board: json!({"instance":"u","version":7,"leader":"1","seats":{
                "1":{"harness":"dsh","model":null},"2":{"harness":"pi","model":"custom"},"3":{"harness":"pi","model":null}
            }}),
            catalog: json!({"version":5,"profiles":[{"harness":"pi","name":"daily","model":"mock/daily","profile_id":"daily","revision":1}]}),
            installed: vec![HarnessKind::Pi],
            ..Default::default()
        }
    }

    #[test]
    fn runtime_receipt_distinguishes_future_launches_from_previous_sessions() {
        let mut p = panel();
        let old = json!({"run":"previous","requested_effort":"max","sent_effort":"max",
            "effort":"max","effort_status":"verified"});
        p.board["runtime_observations"] = json!({"1":old,"2":old,"secretary":old});
        let mut batch = json!({"version":7,"effects":[
            {"agent":"1","new":{"harness":"codex","model":"bench","effort":"low"}},
            {"agent":"2","new":{"harness":"codex","model":"bench","effort":"high"},"after_run":"in-flight"}
        ]});
        let unverified = tr("unverified", "未核实");
        p.show_preview(batch.clone());
        assert!(!p.review.as_ref().unwrap().0.contains(unverified));
        assert!(p.key(Char('q')).is_none());
        assert!(p.review.is_some());
        batch["batch_id"] = json!("work-id");
        let body = preview_text(&p.board, &batch);
        assert!(body.contains(tr("Applied batch", "已应用批次")) && body.contains("work-id"));
        assert!(body.contains("in-flight"));
        assert!(!body.contains("max"));
        assert_eq!(body.matches(unverified).count(), 2, "{body}");
        for level in ["low", "high"] {
            assert!(
                body.contains(&format!("{level} → — → — · {unverified}")),
                "{body}"
            );
        }
        p.inspect(body, Value::Null);
        assert!(p.key(Char('Y')).is_none());
        assert_eq!(p.key(Char('q')).unwrap()["action"], "close");

        let service = json!({"request_id":"service-id","version":8,"effects":[
            {"agent":"secretary","new":{"harness":"codex","model":"bench","effort":"low"},
             "result":"next_session","after_session":true}
        ]});
        let body = preview_text(&p.board, &service);
        assert!(body.contains("service-id") && body.contains("#secretary"));
        assert!(
            body.contains(&format!("low → — → — · {unverified}")),
            "{body}"
        );
        assert!(!body.contains("max"));
    }

    #[test]
    fn runtime_receipt_uses_only_the_matching_captain_report_and_keeps_startup_results() {
        let mut p = panel();
        p.board["runtime_observations"]["3"] = json!({"run":"old","sent_effort":"max",
            "effort":"max","effort_status":"verified"});
        let receipt = json!({"request_id":"resident-id","version":8,"effects":[
            {"agent":"1","impact":{},"result":"started",
             "new":{"harness":"codex","model":"bench","effort":"high"},
             "sub_model":"child","sub_effort":"low",
             "observation":{"run":"new","requested_effort":"high","sent_effort":"high",
                "effort":"high","effort_status":"verified"}},
            {"agent":"2","impact":{},"result":"degraded","reason":"host_effort_mismatch",
             "new":{"harness":"codex","model":"bench","effort":"medium"},
             "observation":{"run":"failed","requested_effort":"medium","sent_effort":"medium",
                "effort":"low","effort_status":"mismatch"}},
            {"agent":"3","impact":{},"result":"started",
             "new":{"harness":"codex","model":"bench","effort":"high"}}
        ]});
        let body = preview_text(&p.board, &receipt);
        assert!(body.contains("host_effort_mismatch") && !body.contains("max"));
        for (values, status) in [
            ("high → high → high", tr("verified", "已核实")),
            ("medium → medium → low", tr("mismatch", "不符")),
            ("low → — → —", tr("unverified", "未核实")),
            ("high → — → —", tr("unverified", "未核实")),
        ] {
            assert!(body.contains(&format!("{values} · {status}")), "{body}");
        }
    }

    #[test]
    fn personal_edit_keeps_one_appointment_through_profile_save_preview_and_confirmation() {
        let mut p = panel();
        p.audience = Audience::Resident;
        p.catalog["version"] = json!(7);
        let mut target = json!({"mode":"resident","agent_id":"2","person_id":"2",
            "identity":"original","appointment":"42","project":"demo","instance":"u",
            "role":"member","version":7});
        p.edit_appointment(target.clone());
        p.catalog_review(json!({"action":"create","profile_id":"new"}));
        let save = p.key(Char('Y')).unwrap();
        assert_eq!(save["expected_appointment"], target);
        assert_eq!(p.key(Char('Y')).unwrap(), save);
        assert!(p.profile_saved(&json!({"version":9})).is_err());
        assert_eq!(p.appointment.as_ref(), Some(&target));
        p.profile_saved(&json!({"version":8})).unwrap();
        p.review = None;
        target["version"] = json!(8);
        let mut preview = p.preview(json!({"profile_id":"new","revision":1})).unwrap();
        assert_eq!(preview["version"], 8);
        assert_eq!(preview["changes"][0]["agent"], "2");
        assert_eq!(preview["expected_appointment"], target);
        preview["preview"] = json!("reviewed");
        preview["effects"] = json!([]);
        p.show_preview(preview);
        let apply = p.key(Char('Y')).unwrap();
        assert_eq!(apply["action"], "resident.apply");
        assert_eq!(apply["expected_appointment"], target);
        assert_eq!(apply["preview"], "reviewed");
        p.inspect("done".into(), Value::Null);
        assert_eq!(p.key(Esc).unwrap()["action"], "close");
    }

    #[test]
    fn personal_edit_leaves_for_people_without_widening_the_selection() {
        let mut p = panel();
        let target = json!({"agent_id":"2","person_id":"2","identity":"current","appointment":"a"});
        p.edit_appointment(target.clone());
        assert_eq!(p.key(Esc).unwrap()["action"], "close");
        p.edit_appointment(target.clone());
        // Opening the saved profile list must not offer global writes or a
        // change of audience while the selection still comes from People.
        assert!(p.key(KeyCode::End).is_none());
        assert!(p.key(Enter).is_none());
        assert_eq!(p.current()["profile_id"], "daily");
        for key in [
            Switch,
            Char('R'),
            Char('n'),
            Char('c'),
            Char('g'),
            Char('D'),
        ] {
            assert!(p.key(key).is_none());
            assert!(p.profiles && p.form.is_none() && p.review.is_none());
        }
        let r = p.key(Enter).unwrap();
        assert_eq!(r["expected_appointment"], target);
        assert_eq!(r["changes"].as_array().unwrap().len(), 1);
        assert_eq!(r["changes"][0]["agent"], "2");
    }

    #[test]
    fn explicit_level_never_reuses_a_different_private_revision() {
        let mut p = panel();
        let login = json!({"kind":"pi","source_id":"same","revision":7});
        p.catalog["sources"] = json!([{"available":true,"source_ref":login}]);
        p.catalog["capabilities"] = json!(["runtime.effort.v1", "models.discover.v1"]);
        p.catalog["profiles"][0]["source_ref"] = login.clone();
        p.catalog["profiles"][0]["effort"] = json!("low");
        p.board["seats"]["2"] = p.catalog["profiles"][0].clone();
        p.selected.insert("2".into());
        p.edit_people(BTreeSet::new());
        assert!(p
            .choose_setting(Some("mock/daily".into()), Some(json!("high")))
            .is_none());
        let req = p.key(Char('Y')).unwrap();
        assert_eq!(req["action"], "create");
        assert_eq!(req["effort"], "high");
        assert_eq!(req["source_ref"], login);
        assert_ne!(req["profile_id"], "daily");
        p.key(Esc);
        let selected = p
            .choose_setting(Some("mock/daily".into()), Some(json!("low")))
            .unwrap();
        assert_eq!(
            selected["changes"],
            json!([{"agent":"2","profile_id":"daily","revision":1}])
        );
    }

    #[test]
    fn exact_native_profile_is_not_detached_when_reselecting_its_level() {
        let mut p = panel();
        p.catalog["capabilities"] = json!(["runtime.effort.v1"]);
        p.board["seats"]["2"] = json!({"harness":"pi","model":"fixture/bench","effort":"high","profile_id":"pinned","revision":2});
        p.selected.insert("2".into());
        p.edit_people(BTreeSet::new());
        let result = p
            .choose_setting(Some("fixture/bench".into()), Some(json!("high")))
            .unwrap();
        assert_eq!(
            result["changes"],
            json!([{"agent":"2","profile_id":"pinned","revision":2}])
        );
    }

    #[test]
    fn switching_to_a_new_host_without_a_preference_reviews_the_child() {
        let mut p = panel();
        p.audience = Audience::Resident;
        p.catalog["capabilities"] = json!(["runtime.effort.v1"]);
        p.board["sub_models"] = json!({"2":"old"});
        p.selected.insert("2".into());
        p.edit_people(BTreeSet::new());
        assert!(p.preview(json!({"harness":"dsh"})).is_none());
        assert_eq!(p.current()["harness"], "dsh");
        p.key(Esc);
        p.board["preferences"]["2"]["dsh"] = json!({"harness":"dsh","model":"last"});
        p.board["sub_preferences"]["2"]["dsh"] = json!({"model":"known","effort":"high"});
        assert_eq!(
            p.preview(json!({"harness":"dsh"})).unwrap()["changes"],
            json!([{"agent":"2","harness":"dsh"}])
        );
    }

    #[test]
    fn inherited_resident_sub_model_uses_the_resolved_login_even_for_matching_aliases() {
        let new = json!({"kind":"pi","source_id":"new","revision":2});
        let old = json!({"kind":"pi","source_id":"old","revision":1});
        for original in [Value::Null, old.clone()] {
            let mut p = panel();
            p.audience = Audience::Resident;
            p.catalog["capabilities"] = json!(["runtime.effort.v1", "models.discover.v1"]);
            p.catalog["sources"] = json!([
                {"alias":"same","harness":"pi","source_ref":old,"available":true},
                {"alias":"same","harness":"pi","source_ref":new,"available":true}
            ]);
            p.board["seats"]["2"]["source_ref"] = original;
            p.board["sub_models"]["2"] = json!("original");
            p.board["runtime_defaults"]["member"]["pi"] = json!({"source":"project_default",
                "runtime":{"harness":"pi","profile_id":"daily","revision":3,"model":"fixture/main","source_ref":new}});
            p.selected.insert("2".into());
            p.edit_people(BTreeSet::new());
            let before = p.board.clone();
            assert!(p.preview(json!({"harness":"pi","inherit":true})).is_none());
            let request = p.key(Enter).unwrap();
            assert_eq!(request["role"], "subagent");
            assert_eq!(request["source_ref"], new);
            p.key(Esc);
            assert_eq!(p.board, before);
            assert_eq!(p.current(), before["seats"]["2"]);
        }
    }

    #[test]
    fn an_unavailable_resident_default_cannot_open_native_sub_model_discovery() {
        let mut p = panel();
        p.audience = Audience::Resident;
        p.catalog["capabilities"] = json!(["runtime.effort.v1", "models.discover.v1"]);
        p.board["seats"]["2"]["source_ref"] = json!({"kind":"pi","source_id":"old","revision":1});
        p.board["sub_models"]["2"] = json!("original");
        p.board["runtime_defaults"]["member"]["pi"] = json!({"error":"source_unavailable"});
        p.selected.insert("2".into());
        p.edit_people(BTreeSet::new());
        let login = p.focus();
        assert!(p.preview(json!({"harness":"pi","inherit":true})).is_none());
        assert_eq!(p.focus(), login);
        assert!(p.message.contains("source_unavailable"));
    }

    #[test]
    fn inherited_resident_sub_model_review_allows_different_defaults_without_children() {
        let mut p = panel();
        p.audience = Audience::Resident;
        p.catalog["capabilities"] = json!(["runtime.effort.v1", "models.discover.v1"]);
        p.board["runtime_defaults"]["member"]["pi"] = json!({"runtime":{"harness":"pi",
           "source_ref":{"kind":"pi","source_id":"general","revision":1}}});
        p.board["runtime_defaults"]["leader"]["pi"] = json!({"runtime":{"harness":"pi",
           "source_ref":{"kind":"pi","source_id":"lead","revision":2}}});
        p.board["seats"]["2"]["harness"] = json!("dsh");
        p.selected.extend(["1".into(), "2".into()]);
        p.edit_people(BTreeSet::new());
        let preview = p.preview(json!({"harness":"pi","inherit":true})).unwrap();
        assert_eq!(preview["action"], "resident.preview");
        assert_eq!(preview["changes"].as_array().unwrap().len(), 2);
        // Switch harness and choose the saved/default option. Each role
        // resolves its own login when neither member has used Pi yet.
        for key in [KeyCode::Down, Enter, KeyCode::End, Enter] {
            assert!(p.key(key).is_none());
        }
        let preview = p.key(Enter).unwrap();
        assert_eq!(
            preview["changes"],
            json!([
                {"agent":"1","harness":"pi"},{"agent":"2","harness":"pi"}
            ])
        );
    }

    #[test]
    fn resident_manual_sub_model_does_not_reset_the_existing_effort() {
        let mut p = panel();
        p.audience = Audience::Resident;
        p.catalog["capabilities"] = json!(["runtime.effort.v1"]);
        p.board["sub_models"] = json!({"2":"small"});
        p.board["sub_efforts"] = json!({"2":"high"});
        p.selected.insert("2".into());
        p.edit_people(BTreeSet::new());
        p.manual_sub = true;
        p.manual = Some(Editor::default());
        p.paste("small");
        let r = p.key(Enter).unwrap();
        assert_eq!(r["changes"][0]["sub_model"], "small");
        assert!(r["changes"][0].get("sub_effort").is_none());
        let primary = json!({"profile_id":"daily","revision":1});
        let r = p.preview(primary.clone()).unwrap();
        assert!(r["changes"][0].get("sub_effort").is_none());
        for level in [Value::Null, json!("low")] {
            p.sub_effort = Some(level.clone());
            for r in [p.review_sub().unwrap(), p.preview(primary.clone()).unwrap()] {
                assert_eq!(r["changes"][0].get("sub_effort"), Some(&level));
            }
        }
        p.sub_choice(None);
        let r = p.review_sub().unwrap();
        assert_eq!(r["changes"][0].get("sub_model"), Some(&Value::Null));
        assert_eq!(r["changes"][0].get("sub_effort"), Some(&Value::Null));
    }

    #[test]
    fn resident_login_switch_requires_an_explicit_sub_model_decision() {
        let mut p = panel();
        p.audience = Audience::Resident;
        let source = json!({"kind":"pi","source_id":"private","revision":4});
        p.catalog["profiles"][0]["source_ref"] = source.clone();
        p.catalog["capabilities"] = json!(["runtime.effort.v1"]);
        p.board["sub_models"] = json!({"2":"small"});
        p.board["sub_efforts"] = json!({"2":"high"});
        p.selected.insert("2".into());
        p.edit_people(BTreeSet::new());
        assert!(p
            .preview(json!({"profile_id":"daily","revision":1}))
            .is_none());
        assert_eq!(p.current()["source_ref"], source);
        p.key(KeyCode::Down);
        let req = p.key(Enter).unwrap();
        assert_eq!(req["action"], "resident.preview");
        assert_eq!(
            req["changes"],
            json!([{"agent":"2","profile_id":"daily","revision":1,"sub_model":null,"sub_effort":null}])
        );
    }

    #[test]
    fn prospective_member_returns_a_choice_without_writing_a_seat() {
        let mut p = panel();
        p.joining = Some(json!({"agent":"9","version":7,"instance":"u"}));
        p.selected.insert("9".into());
        p.edit_people(BTreeSet::new());
        let req = p
            .preview(json!({"profile_id":"daily","revision":1}))
            .unwrap();
        assert_eq!(req["action"], "staffing.selection");
        assert_eq!(
            req["choice"],
            json!({"agent":"9","harness":"pi","profile_id":"daily","revision":1})
        );
        assert!(p.board["seats"]["9"].is_null());
        assert_eq!(p.key(Esc).unwrap()["action"], "close");
    }

    #[test]
    fn entering_a_member_locks_discovery_to_the_exact_login_and_keeps_the_row() {
        let mut p = panel();
        let source = json!({"kind":"pi","source_id":"private","revision":4});
        p.catalog["capabilities"] = json!(["models.discover.v1"]);
        p.catalog["sources"] = json!([
            {"harness":"pi","alias":"same","available":true,"source_ref":{"kind":"pi","source_id":"other","revision":1}},
            {"harness":"pi","alias":"same","available":true,"source_ref":source}
        ]);
        p.board["seats"]["2"]["source_ref"] = source.clone();
        p.key(KeyCode::Down);
        p.key(Enter);
        let req = p.key(Enter).unwrap();
        assert_eq!(req["action"], "discover");
        assert_eq!(req["harness"], "pi");
        assert_eq!(req["source_ref"], source);
        assert_eq!(req["instance"], "u");
        assert_eq!(req["role"], "member");
        p.key(Esc);
        assert!(!p.profiles);
        assert_eq!(p.index, 1);
        p.catalog["sources"][1]["available"] = json!(false);
        p.key(Enter);
        assert!(p.key(Enter).is_none());
        assert!(p.review.is_none());
        assert!(!p.message.is_empty());
    }

    #[test]
    fn mixed_logins_are_chosen_individually_before_one_atomic_preview() {
        let mut p = panel();
        let a = json!({"kind":"pi","source_id":"first","revision":1});
        let b = json!({"kind":"pi","source_id":"second","revision":1});
        p.catalog["capabilities"] = json!(["models.discover.v1"]);
        p.catalog["sources"] = json!([
            {"harness":"pi","alias":"same","available":true,"source_ref":a},
            {"harness":"pi","alias":"same","available":true,"source_ref":b}
        ]);
        p.catalog["profiles"] = json!([
            {"harness":"pi","model":"mock/same","source_ref":b,"profile_id":"new-b","revision":7},
            {"harness":"pi","model":"mock/same","source_ref":a,"profile_id":"new-a","revision":2}
        ]);
        p.board["seats"]["2"]["source_ref"] = a.clone();
        p.board["seats"]["3"]["source_ref"] = b.clone();
        p.selected.extend(["2".to_owned(), "3".to_owned()]);
        for key in [Enter, Enter, KeyCode::End, Enter] {
            assert!(p.key(key).is_none());
        }
        assert!(!p.message.is_empty() && p.review.is_none());
        p.key(KeyCode::Home);
        for reference in [a, b] {
            assert_eq!(p.key(Enter).unwrap()["source_ref"], reference);
            assert!(p.choose_model(Some("mock/same".into())).is_none());
            assert!(p.review.is_none());
        }
        let preview = p.key(Enter).unwrap();
        assert_eq!(preview["action"], "runtime.preview");
        assert_eq!(
            preview["changes"],
            json!([
                {"agent":"2","profile_id":"new-a","revision":2},
                {"agent":"3","profile_id":"new-b","revision":7}
            ])
        );
        p.key(Esc);
        p.key(Esc);
        assert_eq!(p.selected.len(), 2);
        assert!(!p.layered());
    }

    #[test]
    fn unconfigured_service_and_returning_host_use_explicit_login_or_preference() {
        let mut p = panel();
        p.audience = Audience::Service;
        p.board = json!({"version":9,"seats":{"manager":null,"secretary":{"harness":"dsh"}}});
        p.key(Enter);
        assert!(p.key(Enter).is_none());
        assert!(!p.message.is_empty());
        p.key(KeyCode::End);
        p.key(Enter);
        p.key(Enter);
        assert!(p.manual.is_some());
        p.paste("demo");
        let preview = p.key(Enter).unwrap();
        assert_eq!(
            preview["changes"],
            json!([{"agent":"manager","harness":"pi","model":"demo"}])
        );
        let mut p = panel();
        p.board["preferences"]["1"]["pi"] = json!({"harness":"pi","model":"saved"});
        for k in [
            Enter,
            KeyCode::Down,
            KeyCode::Down,
            Enter,
            KeyCode::End,
            Enter,
        ] {
            assert!(p.key(k).is_none())
        }
        assert_eq!(
            p.key(Enter).unwrap()["changes"],
            json!([{"agent":"1","harness":"pi"}])
        );
    }

    #[test]
    fn filters_only_produce_explicit_ids_and_preview_is_not_a_write() {
        let mut p = panel();
        for k in [Char('f'), Char('f'), Char('a'), Char(' '), Switch] {
            assert!(p.key(k).is_none())
        }
        let req = p.key(Enter).unwrap();
        assert_eq!(req["action"], "runtime.preview");
        assert_eq!(
            req["changes"],
            json!([{"agent":"3","profile_id":"daily","revision":1}])
        );
        assert!(req["request_id"].is_null());
        let mut preview = req;
        preview["instance"] = json!("u");
        preview["preview"] = json!("bound");
        preview["effects"] = json!([{"agent":"3","old":{"harness":"pi"},"new":{"harness":"pi","model":"mock/daily"},"after_run":"running"}]);
        p.show_preview(preview.clone());
        assert!(p.key(Esc).is_none());
        assert!(p.review.is_none());
        p.show_preview(preview);
        let edit = p.key(Char('y')).unwrap();
        assert_eq!(edit["version"], 7);
        assert_eq!(edit["preview"], "bound");
        assert_eq!(edit["action"], "runtime.batch");
        assert_eq!(p.key(Char('y')).unwrap(), edit);
    }
    #[test]
    fn resident_and_service_confirmations_cannot_be_sent_as_team_batches() {
        let mut p = panel();
        p.audience = Audience::Resident;
        p.key(Char(' '));
        p.key(Switch);
        let keep = p.key(Enter).unwrap();
        assert_eq!(keep["action"], "resident.preview");
        assert_eq!(keep["project"], "demo");
        assert!(keep["changes"][0].get("sub_model").is_none());
        p.key(Char('s'));
        let mut clear = p.key(Enter).unwrap();
        assert_eq!(clear["changes"][0].get("sub_model"), Some(&Value::Null));
        clear["instance"] = json!("u");
        clear["preview"] = json!("bound");
        clear["effects"] = json!([{"agent":"1","old_sub_model":"legacy-small","sub_model":null,
            "impact":{"active_subagents":4,"active_exec_jobs":2}}]);
        p.show_preview(clear);
        assert!(p.review.as_ref().unwrap().0.contains("legacy-small"));
        let apply = p.key(Char('Y')).unwrap();
        assert_eq!(apply["action"], "resident.apply");
        assert_eq!(apply["expected_instance"], "u");
        let mut p = panel();
        p.audience = Audience::Service;
        p.board = json!({"version":51,"seats":{"secretary":null,"manager":null}});
        p.key(Char('a'));
        assert!(p.selected.is_empty());
        p.key(Char(' '));
        p.key(KeyCode::Down);
        p.key(Char(' '));
        assert_eq!(p.selected.len(), 1);
        p.key(Switch);
        let mut service = p.key(Enter).unwrap();
        assert_eq!(service["action"], "service.preview");
        assert!(service.get("expected_instance").is_none());
        assert!(service.get("project").is_none());
        service["preview"] = json!("bound");
        p.show_preview(service);
        let apply = p.key(Char('Y')).unwrap();
        assert_eq!(apply["version"], 51);
        assert_eq!(apply["action"], "service.apply");
        assert!(apply.get("project").is_none());
        assert!(apply.get("expected_instance").is_none());
    }
    #[test]
    fn login_picker_preserves_exact_revisions_and_does_not_substitute_aliases() {
        let mut p = panel();
        p.profiles = true;
        p.catalog["capabilities"] = json!(["model.sources.v1"]);
        let source = json!({"kind":"pi","source_id":"1234","revision":1});
        let alternative = json!({"kind":"pi","source_id":"abcd","revision":1});
        p.catalog["sources"] = json!([{"harness":"pi","available":true,"alias":"same","source_ref":source},{"harness":"pi","available":true,"alias":"same","source_ref":alternative}]);
        p.key(Char('e'));
        p.key(Enter);
        p.key(Enter);
        p.key(KeyCode::Right);
        p.paste("ignored-at-source-step");
        p.key(Enter);
        assert_eq!(p.key(Char('Y')).unwrap()["source_ref"], source);
        p.key(Esc);
        p.catalog["profiles"][0]["source_ref"] = source;
        p.catalog["sources"][0]["available"] = json!(false);
        p.selected.insert("1".into());
        assert!(p.key(Enter).is_none());
        assert!(!p.message.is_empty());
    }

    #[test]
    fn manual_model_on_a_private_profile_never_drops_the_source_or_uses_an_alias() {
        let mut p = panel();
        let revision = json!({"kind":"pi","source_id":"primary","revision":2});
        p.catalog["profiles"][0]["source_ref"] = revision.clone();
        p.catalog["sources"] =
            json!([{"harness":"pi","alias":"Same","available":true,"source_ref":revision}]);
        p.selected.insert("1".into());
        p.profiles = true;
        p.key(Char('m'));
        p.paste("mock/daily");
        let preview = p.key(Enter).unwrap();
        assert_eq!(
            preview["changes"][0],
            json!({"agent":"1","profile_id":"daily","revision":1})
        );
        p.key(Char('m'));
        p.paste("secondary/daily");
        assert!(p.key(Enter).is_none());
        let create = p.key(Char('Y')).unwrap();
        assert_eq!(create["action"], "create");
        assert_eq!(create["source_ref"], revision);
        assert_eq!(create["model"], "secondary/daily");
        assert!(create["changes"].is_null());
        assert_eq!(p.key(Char('Y')).unwrap(), create);
        p.key(Esc);
        p.catalog["sources"][0]["available"] = json!(false);
        p.key(Char('m'));
        assert!(p.manual.is_none());
    }

    #[test]
    fn explicit_discovery_uses_current_scope_and_never_downgrades_a_private_login() {
        let mut p = panel();
        p.profiles = true;
        p.selected.insert("1".into());
        let source = json!({"kind":"pi","source_id":"current","revision":3});
        p.catalog["capabilities"] = json!(["models.discover.v1"]);
        p.catalog["sources"] =
            json!([{"harness":"pi","alias":"fixture","available":true,"source_ref":source}]);
        p.catalog["profiles"][0]["source_ref"] = source.clone();
        let req = p.key(Char('d')).unwrap();
        assert_eq!(req["action"], "discover");
        assert_eq!(req["source_ref"], source);
        assert_eq!(req["instance"], "u");
        assert_eq!(req["project"], "demo");
        assert_eq!(req["role"], "leader");
        assert_eq!(req["scene"], "work");
        p.catalog["sources"][0]["available"] = json!(false);
        assert!(p.key(Char('d')).is_none());
    }

    #[test]
    fn manual_model_default_and_forget_have_distinct_previews() {
        let mut p = panel();
        p.key(Char(' '));
        p.key(Switch);
        p.key(Char('m'));
        p.paste("local/model");
        assert_eq!(
            p.key(Enter).unwrap()["changes"][0],
            json!({"agent":"1","harness":"pi","model":"local/model"})
        );
        assert_eq!(
            p.key(Char('0')).unwrap()["changes"][0],
            json!({"agent":"1","harness":"pi","model":null})
        );
        assert_eq!(
            p.key(Char('i')).unwrap()["changes"][0],
            json!({"agent":"1","harness":"pi","inherit":true})
        );
        p.board["preferences"]["1"]["pi"] = json!({"harness":"pi","model":"local/old"});
        assert!(p.key(Char('F')).is_none());
        assert!(p.review.as_ref().unwrap().0.contains("local/old"));
        assert_eq!(p.key(Char('Y')).unwrap()["action"], "runtime.forget");
        p.key(Esc);
        assert!(p.key(Char('2')).is_none());
        let request = p.key(Char('Y')).unwrap();
        assert_eq!(request["version"], 5);
        assert_eq!(request["expected_instance"], "u");
        assert_eq!(request["role"], "member");
        assert_eq!(request["profile_id"], "daily");
    }

    #[test]
    fn missing_host_and_small_screens_are_safe() {
        let mut p = panel();
        p.installed.clear();
        p.key(Char('a'));
        p.key(Switch);
        assert!(p.key(Enter).is_none() && !p.message.is_empty());
        p.key(Char('n'));
        p.paste("safe-id");
        for width in [32, 55, 120] {
            let mut term = Terminal::new(TestBackend::new(width, 18)).unwrap();
            term.draw(|f| p.draw(f)).unwrap();
            let text = term
                .backend()
                .buffer()
                .content
                .iter()
                .map(|c| c.symbol())
                .collect::<String>();
            assert!(text.contains("safe-id"));
        }
    }
}
