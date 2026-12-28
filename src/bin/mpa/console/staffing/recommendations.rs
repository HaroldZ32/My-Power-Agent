//! Local recommendations are editable picks. Only a second, ordinary
//! staffing review can commit seats. Existing seats go to the model panel.
use super::*;

pub(in crate::console) fn recommend_hint(raw: &str) -> bool {
    matches!(
        raw.trim()
            .trim_end_matches(['。', '.'])
            .to_ascii_lowercase()
            .as_str(),
        "看看谁有空，给我安排一个负责人和两名工程成员"
            | "看看谁有空,给我安排一个负责人和两名工程成员"
            | "推荐团队"
            | "推荐人选"
            | "recommend a team"
            | "suggest a team"
            | "/recommend"
    )
}

// Keep decimal input exact, including a zero quote. An absent quote
// cannot pass any cap, even a zero one.
fn micros(raw: &str) -> Option<i64> {
    let (whole, fraction) = raw.split_once('.').unwrap_or((raw, ""));
    if whole.is_empty()
        || fraction.len() > 6
        || !whole
            .bytes()
            .chain(fraction.bytes())
            .all(|b| b.is_ascii_digit())
    {
        return None;
    }
    format!("{whole}{fraction:0<6}").parse().ok()
}

pub(super) fn amount(n: &Value) -> String {
    let Some(n) = n.as_u64() else {
        return tr("unknown", "未知").into();
    };
    let v = format!("{}.{:06}", n / 1000000, n % 1000000);
    v.trim_end_matches('0').trim_end_matches('.').into()
}

impl Panel {
    pub(super) fn suggestion_request(&self) -> Value {
        let mut request = self.request("recommend");
        let mut plan = json!({"kind":"recommend","reserved":self.add.iter().map(|p| &p["agent"]).collect::<Vec<_>>()});
        if self.need["id"].is_string() {
            plan["need_id"] = self.need["id"].clone();
        } else {
            plan["members"] = json!(self.wanted.unwrap_or(2));
        }
        if !self.leader.is_empty() {
            plan["leader"] = json!(self.leader);
        }
        if self.budget.is_object() {
            plan["budget"] = self.budget.clone();
        }
        request["plan"] = plan;
        request
    }

    pub(in crate::console) fn suggest(&mut self) -> Dispatch {
        self.send(self.suggestion_request())
    }

    pub(super) fn adjust(&mut self, key: &str, raw: &str) -> Dispatch {
        match key {
            "target" => {
                let Ok(n @ 0..) = raw.parse::<i64>() else {
                    return self.error(tr(
                        "Enter a nonnegative number of people",
                        "人数请输入非负整数",
                    ));
                };
                self.wanted = Some(n);
            }
            "cap" => {
                let Some((currency, n)) = raw.split_once(' ') else {
                    return self.error(tr("Use e.g. CNY 0.25", "例如 CNY 0.25"));
                };
                let currency = currency.to_ascii_uppercase();
                let Some(max) = micros(n.trim()).filter(|_| {
                    currency.len() == 3 && currency.bytes().all(|c| c.is_ascii_uppercase())
                }) else {
                    return self.error(tr("Use e.g. CNY 0.25", "例如 CNY 0.25"));
                };
                if self.budget["currency"] != currency {
                    self.budget = json!({"currency":currency,"quotes":[]});
                }
                self.budget["max_per_call_micros"] = json!(max);
            }
            "quote" => {
                let Some(value) = micros(raw) else {
                    return self.error(tr(
                        "Enter a price with up to six decimal places",
                        "请输入不超过六位小数的单价",
                    ));
                };
                let runtime = &self.view["models"][self.selection]["runtime"];
                let quotes = self.budget["quotes"].as_array_mut()?;
                quotes.retain(|q| {
                    q["profile_id"] != runtime["profile_id"] || q["revision"] != runtime["revision"]
                });
                quotes.push(json!({"profile_id":runtime["profile_id"],"revision":runtime["revision"],"micros_per_call":value}));
            }
            _ => return None,
        }
        self.suggest()
    }

    pub(super) fn suggestion_key(&mut self, key: KeyCode) -> Dispatch {
        use KeyCode::*;
        match key {
            Left | Right => {
                let count = self.count().max(1);
                self.selection = (self.selection + if key == Left { count - 1 } else { 1 }) % count;
                self.scroll = 0;
            }
            Char('c') if !self.need.is_object() => self.edit("target", String::new()),
            Char('b') => self.edit("cap", String::new()),
            Char('p') => {
                if !self.budget.is_object() {
                    return self.error(tr(
                        "b Set a currency and cap first",
                        "请先按 b 设置币种和上限",
                    ));
                }
                if !self.view["models"][self.selection]["runtime"]["profile_id"].is_string() {
                    return self.error(tr("M Save a profile first", "先按 M 保存模型实例"));
                }
                self.edit("quote", String::new());
            }
            Delete => {
                self.budget = Value::Null;
                return self.suggest();
            }
            Char('n') => {
                self.page = Page::Team;
                self.selection = 0;
                self.edit("id", String::new());
            }
            Enter => {
                let proposal = &self.view["suggestion"];
                if !proposal.is_object() {
                    return self.error(tr(
                        "n New member · M Models · Esc Wait",
                        "n 新成员 · M 配模型 · Esc 等待",
                    ));
                }
                if let Some(id) = proposal["leader"].as_str() {
                    self.leader = id.to_owned();
                }
                self.add.extend_from_slice(items(&proposal["add"]));
                self.page = Page::Team;
                self.selection = 0;
                self.scroll = 0;
                self.message = tr(
                    "l/m Edit · Enter Review · ⌫ Undo",
                    "l/m 改选 · 回车核对 · ⌫ 移除",
                )
                .into();
            }
            _ => (),
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn price_is_exact_and_never_transfers_to_a_different_currency_or_revision() {
        assert_eq!(micros("1.001"), Some(1001000));
        assert_eq!(micros("0.000001"), Some(1));
        assert_eq!(amount(&json!(0)), "0");
        for bad in ["-1", "4e1", "1.0000001", "NaN", "9999999999999999999999"] {
            assert_eq!(micros(bad), None);
        }
        let mut p = Panel {
            view: json!({"models":[{"runtime":{"profile_id":"p","revision":2}}]}),
            ..Default::default()
        };
        p.adjust("cap", "USD 0.0123");
        p.adjust("quote", "0.010");
        assert_eq!(
            p.budget["quotes"][0],
            json!({"profile_id":"p","revision":2,"micros_per_call":10000})
        );
        p.adjust("cap", "CNY 0.0100");
        assert_eq!(p.budget["quotes"], json!([]));
        assert_eq!(
            p.suggestion_request()["plan"]["budget"]["max_per_call_micros"],
            10000
        );
    }
}
