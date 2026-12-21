//! Each choice carries its complete native model ID. In particular an AGY
//! display family is not a model ID that we can send to the host.
use super::*;

pub(super) struct Levels {
    pub menu: ModelMenu,
    pub rows: Vec<OptionRow>,
    pub choices: Vec<(String, Value)>,
    pub status: String,
    pub selected: String,
}

impl Levels {
    pub fn from_row(row: &Value, current: Option<&str>, current_level: &Value) -> Self {
        let cap = &row["effort"];
        let selected = text(&row["selection"]);
        let mut choices = Vec::new();
        let mut rows = Vec::new();
        let mut add = |native: &str, level: Option<&str>| {
            if native.is_empty() {
                return;
            }
            let chosen = current == Some(native)
                && (current_level == &json!(level)
                    || cap["kind"] == "variant" && current_level.is_null());
            rows.push(OptionRow {
                key: json!([native, level]).to_string(),
                provider: String::new(),
                label: level.unwrap_or(tr("Host default", "宿主默认")).to_owned(),
                detail: native.to_owned(),
                current: chosen,
                recent: None,
                compatible: Some(true),
            });
            choices.push((native.to_owned(), json!(level)));
        };
        if cap["kind"] == "variant" {
            if let Some(id) = cap["default_selection"].as_str() {
                add(id, None);
            }
        } else {
            add(selected, None);
        }
        for level in items(&cap["levels"]).iter().filter_map(Value::as_str) {
            match text(&cap["kind"]) {
                "parameter" => add(selected, Some(level)),
                "variant" => {
                    if let Some(native) = cap["variants"][level].as_str() {
                        add(native, Some(level));
                    }
                }
                _ => {}
            }
        }
        let status = match text(&cap["kind"]) {
            "parameter" | "variant" => format!(
                "{} · {} · {} {}",
                text(&cap["evidence"]),
                text(&cap["host_version"]),
                tr("Default", "默认值"),
                cap["default"].as_str().unwrap_or(tr("unknown", "未知"))
            ),
            "unsupported" => tr(
                "No effort setting for this model.",
                "此型号不支持强度设置。",
            )
            .to_owned(),
            _ => tr("Levels unknown. F5 to refresh.", "档位未知，F5 刷新。").to_owned(),
        };
        Self {
            menu: ModelMenu::choices(),
            rows,
            choices,
            status,
            selected: selected.to_owned(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn variants_only_emit_listed_native_selections_and_default_requires_evidence() {
        let mut row = json!({"selection":"v-low","effort":{"kind":"variant","base":"v","levels":["low","high","max"],
            "variants":{"low":"v-low","high":"v-exact-id"}}});
        let choice = Levels::from_row(&row, Some("v-low"), &Value::Null);
        assert_eq!(
            choice.choices,
            vec![
                ("v-low".to_string(), json!("low")),
                ("v-exact-id".to_string(), json!("high"))
            ]
        );
        assert!(choice.rows[0].current);
        row["effort"]["default_selection"] = json!("v");
        assert_eq!(
            Levels::from_row(&row, None, &Value::Null).choices[0],
            ("v".to_string(), Value::Null)
        );
    }

    #[test]
    fn unknown_or_unsupported_models_never_offer_guessed_levels() {
        for kind in ["unknown", "unsupported"] {
            let row =
                json!({"selection":"independent-low","effort":{"kind":kind,"levels":["high"]}});
            assert_eq!(
                Levels::from_row(&row, None, &Value::Null).choices,
                vec![("independent-low".to_string(), Value::Null)]
            );
        }
    }
}
