//! Real adapter entry points with disposable login directories.
use agent_channel::orchestrator::{
    host::{HostConfig, HostRole},
    sources::{import_source, sources, SourceKind},
    HarnessKind,
};
use serde_json::json;
use std::{
    fs,
    os::unix::fs::{symlink, PermissionsExt},
    path::Path,
};

fn private(path: &Path, data: &str) {
    fs::write(path, data).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

#[test]
fn aliases_do_not_rebind_revisions_and_mutation_or_missing_files_fail_closed() {
    let state = tempfile::tempdir().unwrap();
    fs::set_permissions(state.path(), fs::Permissions::from_mode(0o700)).unwrap();
    let input = tempfile::tempdir().unwrap();
    let path = input.path().join("auth.json");
    private(&path, r#"{"test":"disposable-first"}"#);
    let a = import_source(state.path(), SourceKind::Pi, "daily", input.path(), None).unwrap();
    private(&path, r#"{"test":"disposable-second"}"#);
    let b = import_source(state.path(), SourceKind::Pi, "daily", input.path(), None).unwrap();
    assert_ne!(a.source_ref.source_id, b.source_ref.source_id);
    let second = import_source(
        state.path(),
        SourceKind::Pi,
        "daily",
        input.path(),
        Some(&a.source_ref),
    )
    .unwrap();
    assert_eq!(second.source_ref.source_id, a.source_ref.source_id);
    assert_eq!(second.source_ref.revision, 2);
    assert!(import_source(
        state.path(),
        SourceKind::Pi,
        "daily",
        input.path(),
        Some(&a.source_ref)
    )
    .is_err());
    let saved = sources(state.path()).unwrap();
    assert_eq!(saved.len(), 3);
    assert!(saved.iter().all(|s| s.available));
    assert!(!json!(saved).to_string().contains("disposable"));
    let dir = state
        .path()
        .join("model-sources")
        .join(&a.source_ref.source_id)
        .join("1");
    private(&dir.join("auth.json"), "edited");
    assert!(!a.source_ref.available(state.path()));
    assert!(b.source_ref.available(state.path()));
    fs::remove_dir_all(&dir).unwrap();
    assert!(!a.source_ref.available(state.path()));
    assert!(second.source_ref.available(state.path()));
    let mut bad = a.source_ref;
    bad.source_id = "../../foreign".into();
    assert!(!bad.available(state.path()));
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(import_source(state.path(), SourceKind::Pi, "bad", input.path(), None).is_err());
    fs::remove_file(&path).unwrap();
    symlink(dir.join("auth.json"), &path).unwrap();
    assert!(import_source(state.path(), SourceKind::Pi, "bad", input.path(), None).is_err());
}

#[test]
fn host_ref_is_bound_to_one_harness_and_keeps_paths_and_material_out_of_config() {
    let root = tempfile::tempdir().unwrap();
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
    private(&root.path().join("gemini.key"), "disposable-secret");
    let input = import_source(
        root.path(),
        SourceKind::AgyGemini,
        "local",
        root.path(),
        None,
    )
    .unwrap();
    let mut config = HostConfig {
        effort: None,
        sub_effort: None,
        harness: HarnessKind::Pi,
        role: HostRole::Subagent,
        agent_id: "991".into(),
        project: "fixture".into(),
        working_dir: root.path().into(),
        state_dir: root.path().into(),
        data_dir: root.path().join("data"),
        model: None,
        source_ref: Some(input.source_ref),
        sub_model: None,
        session_nonce: None,
        daemon_api_base: None,
        admin_socket: None,
        admin_token: None,
        mcp_bin: "agent-channel".into(),
        exec_socket: None,
        excerpt_only: false,
        channel_env: Default::default(),
    };
    assert!(config.validate().is_err());
    config.harness = HarnessKind::Agy;
    config.validate().unwrap();
    let value = json!(config);
    assert_eq!(value["source_ref"]["kind"], "agy-gemini");
    assert!(!value["source_ref"]
        .to_string()
        .contains(root.path().to_str().unwrap()));
    assert!(!format!("{config:?}").contains("disposable-secret"));
}
