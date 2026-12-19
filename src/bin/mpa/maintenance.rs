use super::*;
use agent_channel::{
    admin::ADMIN_SOCK_FILE,
    cli_common::print_json,
    storage::{maintenance::Roots, StorageGuard},
};
use std::time::Duration;

fn roots(opts: &GlobalCliOptions) -> Result<Roots> {
    Roots::resolve(
        &opts.state_dir,
        opts.data_dir.as_deref(),
        opts.memory_dir.as_deref(),
    )
    .map_err(|e| e.to_string())
}

pub(super) async fn pause(opts: GlobalCliOptions) -> Result<()> {
    let roots = roots(&opts)?;
    let existing = || roots.pause_id().map_err(|e| e.to_string());
    let id = if let Some(id) = existing()? {
        id
    } else {
        let admin = AdminClient::connect_unix(opts.state_dir.join(ADMIN_SOCK_FILE));
        match tokio::time::timeout(Duration::from_secs(60), admin.pause(&roots)).await {
            Ok(Ok(id)) => id,
            // A concurrent request may have already closed the socket.
            // Use only an existing local marker, then check the ledger and
            // all three paths under exclusive leases before returning it.
            Ok(Err(e)) => existing()?.ok_or(e)?,
            Err(_) => existing()?
                .ok_or("maintenance_request_timeout: inspect with mpa doctor --storage")?,
        }
    };
    let deadline = tokio::time::Instant::now() + Duration::from_secs(65 * 60);
    let mut delay = Duration::from_millis(25);
    loop {
        if let Some(report) = StorageGuard::try_paused(&roots, &id).map_err(|e| e.to_string())? {
            return print_json(&report);
        }
        if tokio::time::Instant::now() >= deadline {
            return Err("maintenance_timeout: inspect with mpa doctor --storage".into());
        }
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(Duration::from_millis(500));
    }
}

pub(super) fn resume(opts: GlobalCliOptions, id: &str, abort: bool) -> Result<()> {
    let report = StorageGuard::resume(&roots(&opts)?, id, abort).map_err(|e| e.to_string())?;
    print_json(&report)
}

pub(super) fn backup(opts: GlobalCliOptions, dest: &str) -> Result<()> {
    let report = StorageGuard::backup(
        &opts.state_dir,
        opts.data_dir.as_deref(),
        opts.memory_dir.as_deref(),
        Path::new(dest),
    )
    .map_err(|e| e.to_string())?;
    print_json(&report)
}

pub(super) fn verify(dir: &str, digest: Option<&str>) -> Result<()> {
    let report = agent_channel::storage::backup::verify(Path::new(dir), digest)
        .map_err(|e| e.to_string())?;
    print_json(&report)
}

pub(super) async fn restore(dir: &str, dest: &str, digest: &str) -> Result<()> {
    let report = agent_channel::storage::restore::restore(Path::new(dir), Path::new(dest), digest)
        .await
        .map_err(|e| e.to_string())?;
    print_json(&report)
}

pub(super) fn status(dest: &str) -> Result<()> {
    let report =
        agent_channel::storage::restore::status(Path::new(dest)).map_err(|e| e.to_string())?;
    print_json(&report)
}

pub(super) fn retire(
    opts: GlobalCliOptions,
    dir: &str,
    digest: &str,
    recipient: &str,
) -> Result<()> {
    let report = StorageGuard::retire(&roots(&opts)?, Path::new(dir), digest, recipient)
        .map_err(|e| e.to_string())?;
    print_json(&report)
}
pub(super) fn withdraw(opts: GlobalCliOptions, id: &str, proof: &str) -> Result<()> {
    let report = StorageGuard::withdraw(&roots(&opts)?, id, proof).map_err(|e| e.to_string())?;
    print_json(&report)
}
pub(super) async fn activate(dest: &str, dir: &str, digest: &str, proof: &str) -> Result<()> {
    let report = agent_channel::storage::restore::handover::activate(
        Path::new(dest),
        Path::new(dir),
        digest,
        proof,
    )
    .await
    .map_err(|e| e.to_string())?;
    print_json(&report)
}
pub(super) fn abandon(dest: &str, proof: &str) -> Result<()> {
    let report = agent_channel::storage::restore::handover::abandon(Path::new(dest), proof)
        .map_err(|e| e.to_string())?;
    print_json(&report)
}
