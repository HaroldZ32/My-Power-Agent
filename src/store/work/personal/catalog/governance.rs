//! The per-operation allowlist drives discovery and dispatch. Never let callers
//! supply the work actor, instance, board version, request key or a raw command.
use super::*;

pub(in crate::store::work::personal) const ACTIONS: &[(&str, &[&str])] = &[
    (
        "relation_grant",
        &[
            "provider",
            "module",
            "applies_to",
            "group",
            "permissions",
            "expires_ms",
        ],
    ),
    ("relation_revoke", &["id"]),
    (
        "relation_publish",
        &["relation", "id", "revision", "fields"],
    ),
    (
        "issue_report",
        &[
            "relation",
            "category",
            "reproduce",
            "expected",
            "actual",
            "impact",
            "reference",
            "blocked",
            "consume_wait",
        ],
    ),
    (
        "issue_authorize",
        &[
            "id",
            "round",
            "serial",
            "write_paths",
            "additional_acceptance",
        ],
    ),
    ("issue_triage", &["id", "round", "serial", "note"]),
    ("issue_bind", &["id", "round", "serial", "goal"]),
    (
        "issue_deliver",
        &[
            "id",
            "round",
            "serial",
            "delivery_id",
            "release",
            "digest",
            "tests",
            "revision",
            "snapshot_id",
            "method",
        ],
    ),
    (
        "issue_verify",
        &[
            "id",
            "round",
            "serial",
            "order",
            "release",
            "digest",
            "environment",
        ],
    ),
    ("issue_resolve", &["id", "round", "serial", "note"]),
    ("issue_reopen", &["id", "round", "serial", "note"]),
    ("issue_dispute", &["id", "round", "serial", "note"]),
    ("issue_risk", &["id", "round", "serial", "note"]),
    ("issue_cancel", &["id", "round", "serial", "note"]),
    ("kb_seed", &["entry", "id", "base"]),
    ("kb_reindex", &[]),
    ("kb_approve", &["id", "revision", "note"]),
    ("kb_return", &["id", "revision", "note"]),
    ("kb_flag", &["id", "revision", "note"]),
    ("kb_archive", &["id", "revision", "note"]),
];

pub(super) fn tool() -> Value {
    let names: Vec<_> = ACTIONS.iter().map(|(name, _)| name).collect();
    let mut props = json!({
        "action":{"type":"string","enum":names},
        "project":{"type":"string","description":"Exact acting project. Caller grants, revokes and reports issues. Provider publishes, triages and authorizes repairs."},
        "id":{"type":"string","description":"Exact R- link for revoke, I- issue for transitions, K- document for publish or review."},
        "additional_acceptance":{"type":"string","description":"For issue_authorize, include any extra acceptance checks the user specified for this repair. The reported expectation is always retained. This adds no execution or write permissions."},
        "permissions":{"type":"array","description":"Grant only the requested capabilities. contract, issue and development allow sharing selected fields of the corresponding knowledge type. development also gates test fields. report lets the caller file issues with the provider. receipt allows issue feedback to the caller. Two-way issue handling requires report and receipt.","minItems":1,"uniqueItems":true,"items":{"type":"string","enum":["contract","issue","development","report","receipt"]}},
        "fields":{"type":"array","minItems":1,"uniqueItems":true,"items":{"type":"string","enum":["title","content","tests"]}},
        "reference":{"type":"object","additionalProperties":false,"required":["id","revision"],"properties":{"id":{"type":"string"},"revision":{"type":"integer","minimum":1}}},
        "entry":{"type":"object","additionalProperties":false,"required":["kind","title","basis","content"],"properties":{}}
    });
    for key in ["round", "serial", "expires_ms", "revision", "base"] {
        props[key] = json!({"type":"integer","minimum":1});
    }
    for key in ["blocked", "write_paths"] {
        props[key] = json!({"type":"array","items":{"type":"string"}});
    }
    for (_, fields) in ACTIONS {
        for &key in *fields {
            if props[key].is_null() {
                props[key] = json!({"type":"string"});
            }
        }
    }
    for key in [
        "kind",
        "title",
        "content",
        "basis",
        "alternatives",
        "tests",
        "applies_to",
        "source",
    ] {
        props["entry"]["properties"][key] = json!({"type":"string"});
    }
    for key in ["paths", "modules"] {
        props["entry"]["properties"][key] = json!({"type":"array","items":{"type":"string"}});
    }
    mcp_tool(
        "chat_governance",
        "Propose a local human review only. Read relations, issues or project_knowledge with chat_lookup to resolve IDs. Never infer approval from a read. relation_grant needs provider, module, applies_to, permissions, expires_ms. relation_publish needs relation, document id, revision and explicit fields. issue_report uses a live caller relation with report permission, category, reproduce, expected, actual and impact. A specific published contract reference is optional. Other issue actions require id, round and serial. authorize creates a repair goal, bind needs goal, deliver needs tests plus delivery_id or release and digest, verify needs order, environment, release and digest. Further decisions require note. kb_seed uses entry, kb_reindex rebuilds only this project index, other kb actions require id, revision and note. Project knowledge only. Do not forward private chat or credentials.",
        &["action","project"], props, false,
    )
}
