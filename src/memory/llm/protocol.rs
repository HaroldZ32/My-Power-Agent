//! A single wire path for memory operations and fixed-sample tests.
use super::*;
use crate::memory::config::LlmProtocol;
use std::time::Instant;

pub(super) struct Generation {
    pub text: String,
    pub evidence: Value,
}

impl LlmClient {
    pub(super) async fn generate(
        &self,
        cfg: &LlmConfig,
        system: &str,
        user: &str,
        output: Option<u32>,
    ) -> ProviderResult<Generation> {
        let started = Instant::now();
        cfg.validate_protocol()
            .map_err(|e| ProviderFailure::new("configuration", &e))?;
        let input = batch::estimate(cfg, system, user.len());
        let budget=cfg.limits.output(input,output.unwrap_or(cfg.max_tokens),output.is_none()&&cfg.budget.automatic)
            .map_err(|code|ProviderFailure::new(code,&format!("{code}: estimated {input} input tokens (UTF-8 bytes + framing), reserve 512. Review the model limits and requested output.")))?;
        let mut body = Value::Object(cfg.extra_body.clone());
        body["model"] = json!(cfg.model);
        body[cfg.output_policy.field()] = budget.into();
        if cfg.send_temperature {
            body["temperature"] = json!(cfg.temperature);
        }
        match cfg.protocol {
            LlmProtocol::ChatCompletions => {
                body["messages"] =
                    json!([{"role":"system","content":system},{"role":"user","content":user}]);
            }
            LlmProtocol::Responses => {
                body["instructions"] = system.into();
                body["input"] = user.into();
                body["store"] = false.into();
            }
            LlmProtocol::AnthropicMessages => {
                body["system"] = system.into();
                body["messages"] = json!([{"role":"user","content":user}]);
            }
        }
        let req = self
            .http
            .post(cfg.endpoint())
            .timeout(Duration::from_millis(cfg.timeout_ms))
            .json(&body);
        let value: Value = read_json(
            cfg.protocol.authenticate(req, &cfg.api_key),
            probes::RESPONSE_LIMIT,
        )
        .await?;
        let mut evidence = json!({"estimated_input":input,"count_method":"utf8_bytes","reserved":512,"protocol":cfg.protocol,"output_parameter":cfg.output_policy,"max_tokens":budget,"latency_ms":started.elapsed().as_millis() as u64});
        // Only numeric counters and known status codes are safe diagnostics.
        for field in [
            "prompt_tokens",
            "completion_tokens",
            "total_tokens",
            "input_tokens",
            "output_tokens",
        ] {
            if let Some(n) = value["usage"][field].as_u64() {
                evidence["usage"][field] = n.into();
            }
        }
        for details in ["completion_tokens_details", "output_tokens_details"] {
            if let Some(n) = value["usage"][details]["reasoning_tokens"].as_u64() {
                evidence["usage"]["reasoning_tokens"] = n.into();
            }
        }
        let text = final_text(cfg.protocol, &value, &mut evidence)
            .map_err(|e| e.with_evidence(evidence.clone()))?;
        evidence["nonempty_text"] = true.into();
        Ok(Generation { text, evidence })
    }
}

fn invalid() -> ProviderFailure {
    ProviderFailure::invalid("Missing or invalid final text. Check the protocol and model.".into())
}

fn refused() -> ProviderFailure {
    ProviderFailure::new("refusal", "The provider declined this request.")
}

fn truncated() -> ProviderFailure {
    ProviderFailure::new(
        "length",
        "Generation truncated. Check output budget and input length.",
    )
}

fn interrupted() -> ProviderFailure {
    ProviderFailure::new(
        "interrupted",
        "Generation did not finish. Check the protocol and provider status.",
    )
}

fn filtered() -> ProviderFailure {
    ProviderFailure::new("content_filter", "The provider filtered the reply.")
}

fn blocks(value: &Value, kind: &str, thinking: &mut bool) -> ProviderResult<String> {
    let mut out = String::new();
    for part in value.as_array().ok_or_else(invalid)? {
        match part["type"].as_str() {
            Some(t) if t == kind => out.push_str(part["text"].as_str().ok_or_else(invalid)?),
            Some("thinking" | "redacted_thinking" | "reasoning") => *thinking = true,
            Some("refusal") => return Err(refused()),
            Some("tool_use" | "server_tool_use" | "tool_call") => return Err(interrupted()),
            _ => return Err(invalid()),
        }
    }
    Ok(out)
}

fn final_text(protocol: LlmProtocol, v: &Value, evidence: &mut Value) -> ProviderResult<String> {
    let mut thinking = false;
    let mut text = String::new();
    let reason = match protocol {
        LlmProtocol::ChatCompletions => v["choices"][0]["finish_reason"].as_str(),
        LlmProtocol::Responses => v["status"].as_str(),
        LlmProtocol::AnthropicMessages => v["stop_reason"].as_str(),
    };
    if let Some(
        r @ ("stop"
        | "length"
        | "content_filter"
        | "tool_calls"
        | "aborted"
        | "insufficient_system_resource"
        | "completed"
        | "failed"
        | "incomplete"
        | "end_turn"
        | "max_tokens"
        | "refusal"
        | "stop_sequence"
        | "tool_use"),
    ) = reason
    {
        evidence["finish_reason"] = r.into();
    }
    if !v["error"].is_null() {
        return Err(interrupted());
    }
    match protocol {
        LlmProtocol::ChatCompletions => {
            let msg = &v["choices"][0]["message"];
            if !msg["refusal"].is_null() {
                return Err(refused());
            }
            if !msg["tool_calls"].is_null() || !msg["function_call"].is_null() {
                return Err(interrupted());
            }
            thinking = ["reasoning_content", "reasoning"]
                .iter()
                .any(|k| msg[*k].as_str().is_some_and(|s| !s.is_empty()));
            match reason {
                Some("length") => return Err(truncated()),
                Some("content_filter") => return Err(filtered()),
                Some("stop") | None => {} // Legacy gateways omit finish_reason.
                _ if thinking && msg["content"].as_str().is_none_or(|s| s.trim().is_empty()) => {}
                _ => return Err(interrupted()),
            }
            text = match &msg["content"] {
                Value::String(s) => s.clone(),
                Value::Array(_) => blocks(&msg["content"], "text", &mut thinking)?,
                Value::Null => String::new(),
                _ => return Err(invalid()),
            };
        }
        LlmProtocol::Responses => {
            if !v["incomplete_details"].is_null() || reason != Some("completed") {
                return Err(match v["incomplete_details"]["reason"].as_str() {
                    Some("max_output_tokens") => truncated(),
                    Some("content_filter") => filtered(),
                    _ => interrupted(),
                });
            }
            for item in v["output"].as_array().ok_or_else(invalid)? {
                match item["type"].as_str() {
                    Some("message") if item["role"] == "assistant" => {
                        if !item["status"].is_null() && item["status"] != "completed" {
                            return Err(interrupted());
                        }
                        text.push_str(&blocks(&item["content"], "output_text", &mut thinking)?);
                    }
                    Some("reasoning") => thinking = true,
                    Some("function_call" | "custom_tool_call" | "mcp_call") => {
                        return Err(interrupted())
                    }
                    _ => {}
                }
            }
        }
        LlmProtocol::AnthropicMessages => {
            match reason {
                Some("end_turn" | "stop_sequence") => {}
                Some("max_tokens" | "model_context_window_exceeded") => return Err(truncated()),
                Some("refusal") => return Err(refused()),
                _ => return Err(interrupted()),
            }
            text = blocks(&v["content"], "text", &mut thinking)?;
        }
    }
    if !text.trim().is_empty() {
        Ok(text.trim().into())
    } else if thinking {
        Err(ProviderFailure::new(
            "reasoning_only",
            "Received reasoning without final text. Check the thinking budget.",
        ))
    } else {
        Err(invalid())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use LlmProtocol::*;
    #[test]
    fn incomplete_or_untrusted_responses_never_become_text() {
        let replies = [
            (
                Responses,
                json!({"status":"incomplete","incomplete_details":{"reason":"max_output_tokens"},"output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"partial"}]}]}),
                "length",
            ),
            (
                Responses,
                json!({"status":"completed","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"partial"},{"type":"refusal","refusal":"private"}]}]}),
                "refusal",
            ),
            (
                Responses,
                json!({"status":"completed","output":[{"type":"reasoning","text":"private"}]}),
                "reasoning_only",
            ),
            (
                Responses,
                json!({"status":"failed","output":[{"type":"message","role":"assistant","content":[{"type":"output_text","text":"partial"}]}]}),
                "interrupted",
            ),
            (
                AnthropicMessages,
                json!({"stop_reason":"end_turn","content":[{"type":"thinking","thinking":"private"}]}),
                "reasoning_only",
            ),
            (
                AnthropicMessages,
                json!({"stop_reason":"tool_use","content":[{"type":"text","text":"partial"}]}),
                "interrupted",
            ),
            (
                AnthropicMessages,
                json!({"stop_reason":"max_tokens","content":[{"type":"text","text":"partial"}]}),
                "length",
            ),
            (
                AnthropicMessages,
                json!({"stop_reason":"refusal","content":[{"type":"text","text":"partial"}]}),
                "refusal",
            ),
            (
                ChatCompletions,
                json!({"choices":[{"finish_reason":"stop","message":{"content":"partial","refusal":"private"}}]}),
                "refusal",
            ),
            (
                ChatCompletions,
                json!({"choices":[{"finish_reason":"tool_calls","message":{"content":"partial"}}]}),
                "interrupted",
            ),
            (
                ChatCompletions,
                json!({"choices":[{"finish_reason":"stop","message":{"reasoning_content":"private"}}]}),
                "reasoning_only",
            ),
        ];
        for (protocol, body, code) in replies {
            let mut evidence = json!({});
            let error = final_text(protocol, &body, &mut evidence).err().unwrap();
            assert_eq!(error.code, code);
            assert!(!evidence.to_string().contains("private"));
        }
        for bad in [
            "}{",
            r#"{"title":"private","summary":" "}"#,
            r#"{"title":"private","summary":false}"#,
        ] {
            let error = parse_summary(bad).unwrap_err();
            assert!(!error.to_string().contains("private"));
        }
    }
}
