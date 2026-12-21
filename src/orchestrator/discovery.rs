//! Local, read-only model discovery. This path deliberately has no HostConfig,
//! agent token, project workspace, run claim, MCP server or prompt.
pub(crate) mod effort;
mod probe;
use super::{
    agy, environment, host::now_ms, sources::SourceRef, AgyHost, CodexHost, DshHost, HarnessKind,
    PiHost,
};
use crate::control_plane::{ControlError, ControlPlaneHandle};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{HashMap, HashSet},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{Arc, LazyLock, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::{OnceCell, Semaphore};

const LIMIT: usize = 256;
const MAX_WAIT: Duration = Duration::from_secs(15);
const TTL: Duration = Duration::from_secs(60);

#[derive(Deserialize, Serialize, Clone)]
#[serde(deny_unknown_fields)]
struct Request {
    action: String,
    harness: HarnessKind,
    #[serde(default)]
    source_ref: Option<SourceRef>,
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    scene: Option<String>,
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    instance: Option<String>,
    #[serde(default)]
    selection: Option<String>,
    #[serde(default, skip_serializing)]
    refresh: bool,
}

impl Request {
    fn validate(&self) -> Result<(), ControlError> {
        let role = self.role.as_deref().unwrap_or("member");
        let scene = self.scene.as_deref().unwrap_or("work");
        if self.action != "discover"
            || self
                .selection
                .as_deref()
                .is_some_and(|s| environment::model(s).is_none())
            || self.project.is_some() != self.instance.is_some()
            || !matches!(
                role,
                "member" | "leader" | "secretary" | "manager" | "subagent" | "captain"
            )
            || !matches!(
                scene,
                "work" | "snapshot" | "resident" | "service" | "meeting" | "default"
            )
            || role == "subagent" && scene != "resident"
            || self
                .source_ref
                .as_ref()
                .is_some_and(|s| s.validate(self.harness).is_err())
        {
            return Err(ControlError::Invalid("invalid_model_discovery".into()));
        }
        Ok(())
    }
    fn unavailable(&self, reason: &str) -> Value {
        response(
            self,
            None,
            if reason == "discovery_unsupported" {
                "unsupported"
            } else {
                "unavailable"
            },
            Some(reason),
            Models::default(),
        )
    }
}

fn response(
    r: &Request,
    version: Option<&str>,
    scope: &str,
    reason: Option<&str>,
    results: Models,
) -> Value {
    let observed = now_ms();
    let Models {
        rows: mut models,
        truncated,
        agy_offered,
        ..
    } = results;
    if r.harness == HarnessKind::Agy {
        effort::agy(&mut models, version, &agy_offered);
    }
    for item in &mut models {
        if item["effort"].is_null() {
            item["effort"] = effort::unknown();
        }
        item["effort"]["host_version"] = json!(version);
        item["source_ref"] = json!(r.source_ref);
        item["harness"] = json!(r.harness);
    }
    json!({"capabilities":["models.discover.v1","models.effort.v1"],"harness":r.harness,"host_version":version,
        "source_ref":r.source_ref,"role":r.role,"selection":r.selection,"scene":r.scene,"instance":r.instance,
        "scope":if truncated {"partial"} else {scope},"truncated":truncated,
        "reason":if truncated {Some("discovery_truncated")} else {reason},
        "observed_ms":observed,"verified_ms":null,"models":models})
}

fn binary(h: HarnessKind) -> Option<PathBuf> {
    match h {
        HarnessKind::Pi => PiHost::resolve_pi_binary(),
        HarnessKind::Dsh => DshHost::resolve_dsh_binary(),
        HarnessKind::Agy => AgyHost::resolve_agy_binary(),
        HarnessKind::Codex => CodexHost::resolve_codex_binary(),
    }
}

struct Sample {
    at: Instant,
    value: Value,
}
type Shared = Arc<OnceCell<Sample>>;
static ACTIVE: Semaphore = Semaphore::const_new(4);
static CACHE: LazyLock<Mutex<HashMap<String, Shared>>> = LazyLock::new(Default::default);

fn shared(key: String, refresh: bool) -> Option<Shared> {
    let mut map = CACHE.lock().ok()?;
    map.retain(|_, c| {
        c.get().map_or_else(
            || Arc::strong_count(c) > 1,
            |s| s.at.elapsed() < TTL && s.value["scope"] != "unavailable",
        )
    });
    if refresh && map.get(&key).is_some_and(|c| c.initialized()) {
        map.remove(&key);
    }
    if map.len() >= 32 && !map.contains_key(&key) {
        let oldest = map
            .iter()
            .filter_map(|(k, c)| Some((c.get()?.at, k.clone())))
            .min()?
            .1;
        map.remove(&oldest);
    }
    Some(map.entry(key).or_default().clone())
}

// Resolve before looking in the cache. A deleted, modified or suspended source
// must not appear usable merely because its revision has been seen before.
async fn lookup(root: &Path, r: Request) -> Value {
    let state = root.to_owned();
    let Some(bin) = binary(r.harness) else {
        return r.unavailable("host_not_installed");
    };
    let Ok(meta) = std::fs::metadata(&bin) else {
        return r.unavailable("host_not_installed");
    };
    let key = json!([
        state,
        bin,
        meta.dev(),
        meta.ino(),
        meta.size(),
        meta.mtime(),
        meta.mtime_nsec(),
        r
    ])
    .to_string();
    let source = r.source_ref.clone();
    let Ok(Ok(material)) =
        tokio::task::spawn_blocking(move || source.map(|s| s.material(&state)).transpose()).await
    else {
        return r.unavailable("model_source_unavailable");
    };
    if r.scene.as_deref() == Some("snapshot")
        && r.harness == HarnessKind::Agy
        && !agy::snapshot_enabled(r.source_ref.as_ref())
    {
        return r.unavailable("agy_snapshot_requires_gemini");
    }
    // Changes to ambient credentials cannot reliably be detected. Share only
    // in-flight work for default logins. Sealed revisions have a short TTL.
    let Some(cell) = shared(key, r.refresh || r.source_ref.is_none()) else {
        return r.unavailable("discovery_busy");
    };
    cell.get_or_init(|| async {
        let value = match ACTIVE.try_acquire() {
            Ok(_permit) => tokio::time::timeout(MAX_WAIT, probe::run(&r, bin, material))
                .await
                .unwrap_or_else(|_| r.unavailable("discovery_timeout")),
            Err(_) => r.unavailable("discovery_busy"),
        };
        Sample {
            at: Instant::now(),
            value,
        }
    })
    .await
    .value
    .clone()
}

pub(crate) async fn discover(
    control: &ControlPlaneHandle,
    req: Value,
) -> Result<Value, ControlError> {
    let mut r: Request = serde_json::from_value(req)
        .map_err(|_| ControlError::Invalid("invalid_model_discovery".into()))?;
    r.validate()?;
    if let Some(project) = &r.project {
        let view = control
            .work(crate::store::WorkCommand::User {
                project: project.clone(),
                request: json!({"action":"list"}),
            })
            .await?;
        if view["instance"].as_str() != r.instance.as_deref() {
            return Err(ControlError::Conflict("stale_project_instance".into()));
        }
        // Residents use their own launcher even when the same project
        // also has snapshot-backed on-demand work. Still pin the instance.
        if r.scene.as_deref() != Some("resident") && view["project_version"].is_object() {
            r.scene = Some("snapshot".into());
            r.validate()?;
        }
    }
    Ok(lookup(control.state_dir(), r).await)
}

#[derive(Default)]
struct Models {
    rows: Vec<Value>,
    incomplete: bool,
    truncated: bool,
    // Only native IDs in this login's availableModels authorize an AGY
    // variant. currentModelId can also name an unavailable legacy entry.
    agy_offered: HashSet<String>,
}
impl Models {
    fn push(&mut self, provider: Option<&str>, id: &str, selection: &str, current: bool) {
        if self.truncated && !current {
            return;
        }
        if environment::model(id).is_none()
            || environment::model(selection).is_none()
            || provider.is_some_and(|p| environment::model(p).is_none() || p.contains(['/', ':']))
        {
            self.incomplete = true;
            return;
        }
        if let Some(found) = self.rows.iter_mut().find(|m| m["selection"] == selection) {
            if current {
                found["current"] = json!(true)
            }
            return;
        }
        // Free-form labels, descriptions, private URLs and diagnostic fields
        // from the host never cross the local API boundary.
        let row = json!({"provider":provider,"id":id,"display_name":id,"selection":selection,
            "current":current,"status":"candidate","verified_ms":null});
        if self.rows.len() < LIMIT {
            self.rows.push(row);
        } else {
            self.truncated = true;
            // Retain the host's ordering for the first page, reserving the
            // last ordinary slot for a current value discovered late.
            if current {
                if let Some(slot) = self.rows.iter_mut().rev().find(|r| r["current"] != true) {
                    *slot = row;
                }
            }
        }
    }
    fn record(&mut self, selection: &str, capability: Value) {
        if capability.is_null() {
            return;
        }
        if let Some(row) = self.rows.iter_mut().find(|m| m["selection"] == selection) {
            if row["effort"].is_null() || row["effort"] == capability {
                row["effort"] = capability;
            } else {
                // Inconsistent duplicate entries do not establish support.
                row["effort"] = effort::unknown();
            }
        }
    }

    fn acp(&mut self, value: &Value, provider: Option<&str>) -> bool {
        let mut offered = false;
        for opt in value["configOptions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|o| o["id"] == "model" || o["category"] == "model")
        {
            let mut choices = vec![];
            DshHost::collect_option_choices(&opt["options"], &mut choices);
            offered |= !choices.is_empty();
            let current = opt["currentValue"].as_str();
            let mut add = |v: &str| {
                if let Ok([p, id]) = serde_json::from_str::<[String; 2]>(v) {
                    self.push(
                        Some(&p),
                        &id,
                        &DshHost::display_model(v),
                        current == Some(v),
                    );
                } else {
                    self.push(provider, v, v, current == Some(v));
                }
            };
            for (v, _) in choices {
                add(&v);
            }
            if let Some(v) = current {
                add(v)
            }
        }
        let options = &value["models"];
        let current = match provider {
            Some("gemini" | "agy-oauth") => agy::current_model_id(value),
            _ => options["currentModelId"].as_str(),
        };
        for m in options["availableModels"].as_array().into_iter().flatten() {
            if let Some(id) = m["modelId"].as_str() {
                if provider == Some("gemini") && effort::family(id).is_some() {
                    self.agy_offered.insert(id.to_owned());
                }
                self.push(provider, id, id, current == Some(id));
                offered = true;
            }
        }
        if let Some(id) = current {
            self.push(provider, id, id, true)
        }
        offered
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn nested_acp_values_preserve_provider_and_current_without_exporting_metadata() {
        let mut list = Models::default();
        let a = json!(["one", "m"]).to_string();
        let b = json!(["two", "m"]).to_string();
        assert!(list.acp(&json!({"configOptions":[{"category":"model","currentValue":b,"options":[
            {"options":[{"value":a,"name":"SECRET"},{"value":b},{"value":a},{"value":"/private/file"}]}]}]}),None));
        assert_eq!(list.rows.len(), 2);
        assert_eq!(list.rows[0]["selection"], "one/m");
        assert_eq!(list.rows[1]["selection"], "two/m");
        assert_eq!(list.rows[1]["current"], true);
        assert!(list.incomplete);
        assert!(!json!(list.rows).to_string().contains("SECRET"));
        let mut current = Models::default();
        assert!(!current.acp(
            &json!({"models":{"currentModelId":"gemini"}}),
            Some("gemini")
        ));
        assert_eq!(current.rows.len(), 1);
    }

    fn truncated_current(models: Models, harness: &str, version: &str) -> Value {
        let request =
            serde_json::from_value(json!({"action":"discover","harness":harness})).unwrap();
        let result = response(&request, Some(version), "complete", None, models);
        assert_eq!(result["scope"], "partial");
        assert_eq!(result["truncated"], true);
        assert_eq!(result["reason"], "discovery_truncated");
        let rows = result["models"].as_array().unwrap();
        assert_eq!(rows.len(), 256);
        let mut current = rows.iter().filter(|row| row["current"] == true);
        let row = current.next().expect("current model lost to truncation");
        assert!(current.next().is_none());
        let same = rows.iter().filter(|r| r["selection"] == row["selection"]);
        assert_eq!(same.count(), 1);
        row.clone()
    }

    #[test]
    fn truncated_dsh_keeps_nested_current_provider_and_effort() {
        let current = json!(["two", "m0"]).to_string();
        let mut choices: Vec<_> = (0..=LIMIT)
            .map(|i| json!({"value":json!(["one", format!("m{i}")]).to_string()}))
            .collect();
        choices.push(json!({"value":current}));
        let session = json!({"configOptions":[
            {"category":"model","currentValue":current,"options":[{"options":choices}]},
            {"category":"thought_level","options":[{"value":"low"},{"value":"high"}]}
        ]});
        let mut models = Models::default();
        assert!(models.acp(&session, None));
        effort::dsh(&mut models, &session, None);
        let row = truncated_current(models, "dsh", "0.2.2-rc.5");
        assert_eq!(row["provider"], "two");
        assert_eq!(row["id"], "m0");
        assert_eq!(row["selection"], "two/m0");
        assert_eq!(row["effort"]["levels"], json!(["low", "high"]));
        assert_eq!(row["effort"]["evidence"], "dsh.configOptions");
    }

    #[test]
    fn agy_unlisted_current_is_visible_without_supplying_an_effort_variant() {
        let request = serde_json::from_value(json!({"action":"discover","harness":"agy"})).unwrap();
        let mut models = Models::default();
        let high = "gemini-3.1-pro-high";
        let low = "gemini-3.1-pro-low";
        let session =
            json!({"models":{"currentModelId":high, "availableModels":[{"modelId":low}]}});
        assert!(models.acp(&session, Some("gemini")));
        let result = response(&request, Some("1.6.1"), "complete", None, models);
        let rows = result["models"].as_array().unwrap();
        assert_eq!(rows.len(), 2);
        let listed = rows.iter().find(|r| r["selection"] == low).unwrap();
        assert_eq!(listed["effort"]["variants"], json!({"low":low}));
        let current = rows.iter().find(|r| r["selection"] == high).unwrap();
        assert_eq!(current["current"], true);
        assert_eq!(current["effort"]["kind"], "unknown");
    }

    #[test]
    fn truncated_agy_keeps_native_current_even_when_unlisted() {
        let mut available: Vec<_> = (0..=LIMIT)
            .map(|i| json!({"modelId":format!("m{i}")}))
            .collect();
        available.push(json!({"modelId":"gemini-3.1-pro-low"}));
        for level in ["low", "high"] {
            let id = format!("gemini-3.1-pro-{level}");
            let session = json!({"models":{"availableModels":available,"currentModelId":id}});
            let mut models = Models::default();
            assert!(models.acp(&session, Some("gemini")));
            let row = truncated_current(models, "agy", "1.6.1");
            assert_eq!(row["provider"], "gemini");
            assert_eq!(row["id"], id);
            assert_eq!(row["selection"], id);
            if level == "low" {
                assert_eq!(row["effort"]["level"], level);
                assert_eq!(row["effort"]["variants"][level], id);
            } else {
                assert_eq!(row["effort"]["kind"], "unknown");
            }
        }
    }
}
