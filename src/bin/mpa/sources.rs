//! Login material is imported locally, never sent to the admin endpoint.
use super::*;
use agent_channel::orchestrator::sources::{import_source, sources, SourceKind, SourceRef};

pub(super) fn run(args: &[&str]) -> Result<()> {
    let state = options()?.state_dir;
    let usage=tr(
        "mpa models source list\nmpa models source import KIND ALIAS DIRECTORY [SOURCE_ID PREVIOUS_REVISION]\nKIND = codex | dsh | pi | agy-oauth | agy-gemini\nUse a private directory with 0600 files. See docs/harnesses.md.",
        "mpa models source list\nmpa models source import 类型 别名 私有目录 [来源ID 之前修订]\n类型为 codex、dsh、pi、agy-oauth 或 agy-gemini。文件权限应为 0600。详见 docs/harnesses.md。");
    let value = match args {
        [] | ["list"] => json!(sources(&state)?),
        ["import", kind, alias, input, prev @ ..] => {
            let kind: SourceKind = serde_json::from_value(json!(kind)).map_err(|_| usage)?;
            let prior = match prev {
                [] => None,
                [id, revision] => Some(SourceRef {
                    source_id: id.to_string(),
                    revision: revision.parse().map_err(|_| usage)?,
                    kind,
                }),
                _ => return Err(usage.into()),
            };
            json!(import_source(
                &state,
                kind,
                alias,
                Path::new(input),
                prior.as_ref()
            )?)
        }
        ["-h" | "--help"] => {
            println!("{usage}");
            return Ok(());
        }
        _ => return Err(usage.into()),
    };
    println!("{value:#}");
    Ok(())
}
