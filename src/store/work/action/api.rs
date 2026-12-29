//! Structured operations exposed by the project conversation resource.
//! No project selector is accepted inside an operation.
use super::*;

pub const CAPABILITY: &str = "conversation.actions.v2";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Answer {
    Order {
        order_id: String,
        order_version: u64,
        note: String,
    },
    Question {
        question_id: String,
        revision: u64,
        note: String,
    },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Operation {
    Query {},
    Create(Box<Create>),
    Answer(Answer),
    Move {
        order_id: String,
        order_version: u64,
        position: u64,
        board_version: u64,
    },
    Rework {
        order_id: String,
        submission_version: u64,
        note: String,
    },
    Automatic {
        expected_version: u64,
        on: bool,
    },
}

impl Operation {
    pub fn decode(input: &Value, instance: &str) -> Result<Self> {
        if input["kind"] == "create" {
            let mut create = decode_create(input, Entry::Api(instance), true)?.remove(0);
            create.write_scope.validate(create.work_kind)?;
            // project_ref is derived again on the server when the item
            // is bound. It must never be serialized into a client request.
            create.project_ref = None;
            return Ok(Self::Create(Box::new(create)));
        }
        let op: Self = serde_json::from_value(input.clone())
            .map_err(|_| Error::Request("invalid_work_operation".into()))?;
        if input.get("note").is_some() {
            super::super::field(input, "note")?;
        }
        for key in ["order_id", "question_id"] {
            if input.get(key).is_some() {
                check_ref(super::super::field(input, key)?)?;
            }
        }
        Ok(op)
    }

    pub fn kind(&self) -> &'static str {
        match self {
            Self::Query {} => "query",
            Self::Create(_) => "create",
            Self::Answer(_) => "answer",
            Self::Move { .. } => "move",
            Self::Rework { .. } => "rework",
            Self::Automatic { .. } => "automatic",
        }
    }

    pub fn requires_confirmation(&self) -> bool {
        match self {
            Self::Create(create) => create.review == Review::BeforeDispatch,
            Self::Automatic { .. } => true,
            _ => false,
        }
    }
}
