//! A selection always refers to the highlighted harness and login revision.
//! A new private choice is saved separately from the seat batch.
use super::*;

impl Panel {
    pub(super) fn allowed(&mut self, target: &Value) -> bool {
        if self.audience == Audience::Work
            && self.board["project_version"].is_object()
            && target["source_ref"]["kind"] == "agy-oauth"
        {
            self.message = tr(
                "Snapshot work requires AGY Gemini.",
                "快照执行需要 AGY Gemini 来源。",
            )
            .into();
            return false;
        }
        true
    }

    pub(super) fn select_service(&mut self, role: &str) {
        let old = &self.board["seats"][role];
        self.selected.insert(role.to_owned());
        self.profiles = true;
        let targets = self.targets();
        let same =
            |p: &&Value| p["harness"] == old["harness"] && p["source_ref"] == old["source_ref"];
        self.index = targets
            .iter()
            .enumerate()
            .filter(|(_, p)| same(p))
            .min_by_key(|(_, p)| {
                (
                    p["profile_id"] != old["profile_id"],
                    p["profile_id"].is_string(),
                )
            })
            .map_or(targets.len(), |(i, _)| i);
        if self.index == targets.len() {
            self.message = tr("Select a login before discovery.", "请先选择登录来源。").into();
        }
    }

    pub(super) fn supports_effort(&self) -> bool {
        items(&self.catalog["capabilities"]).contains(&json!("runtime.effort.v1"))
    }

    pub(super) fn supports_discovery(&self) -> bool {
        items(&self.catalog["capabilities"])
            .iter()
            .any(|v| v == "models.discover.v1")
    }

    pub(super) fn discover(&mut self, sub: bool, refresh: bool) -> Option<Value> {
        if !self.supports_discovery() {
            self.message = tr(
                "Discovery unavailable. Use manual entry.",
                "不支持发现，请手填型号。",
            )
            .into();
            return None;
        }
        let target = if let Some(f) = &self.form {
            json!({"harness":f.fields[2].text.trim(),"source_ref":f.binding})
        } else {
            self.current()
        };
        if !self.allowed(&target) {
            return None;
        }
        if unavailable(&self.catalog, &target) || target["disabled"] == true {
            self.message = tr(
                "Check this login or profile first.",
                "请先检查该登录来源或实例。",
            )
            .into();
            return None;
        }
        if !self
            .installed
            .iter()
            .any(|h| h.as_str() == text(&target["harness"]))
        {
            self.message = tr(
                "Host not detected. Check the installation.",
                "未检测到宿主，请先核对安装。",
            )
            .into();
            return None;
        }
        let (role, scene) = if sub {
            if self.audience != Audience::Resident {
                return None;
            }
            ("subagent", "resident")
        } else {
            match self.audience {
                Audience::Service => (
                    self.selected.first().map_or("secretary", String::as_str),
                    "service",
                ),
                Audience::Resident => ("captain", "resident"),
                Audience::Work if self.selected.is_empty() => ("member", "default"),
                Audience::Work => (
                    if self
                        .editing_ids()
                        .iter()
                        .all(|id| self.board["leader"] == *id)
                    {
                        "leader"
                    } else {
                        "member"
                    },
                    if self.board["project_version"].is_object() {
                        "snapshot"
                    } else {
                        "work"
                    },
                ),
            }
        };
        let scene = if self.audience == Audience::Work && self.board["project_version"].is_object()
        {
            "snapshot"
        } else {
            scene
        };
        let mut req = json!({"action":"discover","role":role,"scene":scene,"harness":target["harness"],
            "refresh":refresh,"source_ref":target["source_ref"]});
        if self.audience != Audience::Service
            && !self.project.is_empty()
            && self.board["instance"].is_string()
        {
            req["project"] = json!(self.project);
            req["instance"] = self.board["instance"].clone();
        }
        Some(req)
    }

    pub(super) fn choose_model(&mut self, model: Option<String>) -> Option<Value> {
        self.choose_setting(model, None)
    }

    pub(super) fn choose_setting(
        &mut self,
        model: Option<String>,
        level: Option<Value>,
    ) -> Option<Value> {
        let target = self.current();
        let h = &target["harness"];
        let source = &target["source_ref"];
        if !self.allowed(&target) {
            return None;
        }
        if unavailable(&self.catalog, &target) || target["disabled"] == true {
            self.message = tr("Login or profile unavailable.", "来源或实例不可用。").into();
            return None;
        }
        let effort = level.unwrap_or_else(|| {
            if target["model"] == json!(model) {
                target["effort"].clone()
            } else {
                Value::Null
            }
        });
        // Reselecting a pinned model at its existing level must keep its
        // exact revision even if its login is the native host account.
        if !self.selected.is_empty()
            && target["profile_id"].is_string()
            && target["revision"].is_number()
            && target["model"] == json!(model)
            && target["effort"] == effort
        {
            return self
                .preview(json!({"profile_id":target["profile_id"],"revision":target["revision"]}));
        }
        if source.is_null()
            && !self.selected.is_empty()
            && self.joining.as_ref().is_none_or(|t| t["pinned"] != true)
        {
            let mut choice = json!({"harness":h,"model":model});
            if self.supports_effort() {
                choice["effort"] = effort;
                // An unbound target is chosen only through an explicit
                // switch of login. Pin that intent in the review digest.
                if self.editing_ids().iter().any(|id| {
                    self.board["preferences"][id][text(h)]["source_ref"].is_object()
                        || self.board["seats"][id]["source_ref"].is_object()
                }) {
                    choice["host_login"] = json!(true);
                }
            }
            return self.preview(choice);
        }
        let matches = |profile: &&Value| {
            profile["harness"] == *h
                && profile["source_ref"] == *source
                && profile["model"] == json!(model)
                && profile["effort"] == effort
                && profile["disabled"] != true
        };
        let profiles = items(&self.catalog["profiles"]);
        if let Some((index, profile)) = profiles
            .iter()
            .enumerate()
            .filter(|(_, p)| matches(p))
            .min_by_key(|(_, p)| p["profile_id"] != target["profile_id"])
        {
            if !self.layered() {
                self.index = index;
            }
            if self.selected.is_empty() {
                self.message = tr(
                    "Matching profile selected. Choose the default scope.",
                    "已选中匹配实例，请选择默认范围。",
                )
                .into();
                return None;
            }
            return self.preview(
                json!({"profile_id":profile["profile_id"],"revision":profile["revision"]}),
            );
        }
        let id = match mint_random_hex(8) {
            Ok(id) => format!("model-{id}"),
            Err(e) => {
                self.message = e.to_string();
                return None;
            }
        };
        let name = model
            .as_deref()
            .filter(|s| s.len() <= 160)
            .unwrap_or_else(|| {
                if model.is_some() {
                    id.as_str()
                } else {
                    "host-default"
                }
            });
        let mut request =
            json!({"action":"create","profile_id":id,"name":name,"harness":h,"model":model});
        if !effort.is_null() {
            request["effort"] = effort;
        }
        if !source.is_null() {
            request["source_ref"] = source.clone();
        }
        self.bind_after_create = true;
        self.catalog_review(request);
        None
    }
}
