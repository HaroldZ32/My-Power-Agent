//! A project can be the subject of a question in a message that delegates
//! work elsewhere. Keep the original text and the offsets of those clauses.
//! Only the projection used for assignment can omit them.
use super::*;

#[derive(Default)]
pub(super) struct Topics(BTreeMap<(usize, usize), BTreeSet<String>>);

impl Topics {
    pub(super) fn note(&mut self, project: &str, start: usize, clause: &str) {
        self.0
            .entry((start, start + clause.len()))
            .or_default()
            .insert(project.to_owned());
    }

    pub(super) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn items(self, original: &str, projects: &[Named]) -> Result<Vec<FrozenItem>> {
        // A reservation on the same project or a shared instruction must
        // remain in force, even if another clause looks like a request.
        let omitted: BTreeSet<_> = self
            .0
            .into_iter()
            .filter(|(_, names)| !projects.iter().any(|p| names.contains(&p.project)))
            .map(|(range, _)| range)
            .collect();
        if omitted.is_empty() {
            return parts(original, projects);
        }
        let masked = mask(original, &omitted)?;
        let mut items = parts(&masked, projects)?;
        for item in &mut items {
            item.constraints["conversation_clauses"] = json!(omitted);
            // The storage contract requires contiguous original evidence.
            // Keep independent instructions following an intervening
            // question in the same list as other authenticated qualifiers.
            if !original.contains(&item.evidence) {
                let start = masked
                    .find(&item.evidence)
                    .ok_or_else(|| Error::Conflict("invalid_dispatch_item".into()))?;
                let end = start + item.evidence.len();
                let mut cursor = start;
                let mut excerpts = Vec::new();
                for &(left, right) in omitted.range((start, 0)..(end, 0)) {
                    excerpts.push(original[cursor..left].trim());
                    cursor = right;
                }
                excerpts.push(original[cursor..end].trim());
                let mut chunks = excerpts.into_iter().filter(|s| !s.is_empty());
                item.evidence = chunks
                    .next()
                    .ok_or_else(|| Error::Conflict("missing_dispatch_evidence".into()))?
                    .into();
                let mut shared = entries(&item.constraints["shared_clauses"]).to_vec();
                shared.extend(chunks.map(Value::from));
                item.constraints["shared_clauses"] = json!(shared);
            }
        }
        Ok(items)
    }
}

fn mask(original: &str, omitted: &BTreeSet<(usize, usize)>) -> Result<String> {
    let mut masked = String::with_capacity(original.len());
    let mut cursor = 0;
    for &(left, right) in omitted {
        let Some(keep) = original
            .get(cursor..left)
            .filter(|_| original.get(left..right).is_some())
        else {
            return conflict("invalid_dispatch_item");
        };
        masked.push_str(keep);
        masked.extend(std::iter::repeat_n(' ', right - left));
        cursor = right;
    }
    masked.push_str(&original[cursor..]);
    Ok(masked)
}

pub(in crate::store::work::personal::requests::plans::delegation) fn instruction(
    turn: &Value,
    item: &FrozenItem,
) -> Result<Option<String>> {
    let Some(raw) = item.constraints.get("conversation_clauses") else {
        return Ok(None);
    };
    let omitted = serde_json::from_value(raw.clone())
        .map_err(|_| Error::Conflict("invalid_dispatch_item".into()))?;
    prompt_text(&mask(field(turn, "text")?, &omitted)?).map(Some)
}
