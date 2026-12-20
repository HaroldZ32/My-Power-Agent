//! Only the installer may replace a running daemon. Never signal a PID from disk.
use super::*;
use crate::storage::{maintenance::Roots, StorageGuard};
use sha2::{Digest, Sha256};
use std::os::unix::ffi::OsStrExt;
use std::{fs, io};

fn digest(path: &Path) -> io::Result<[u8; 32]> {
    let mut hash = Sha256::new();
    io::copy(&mut File::open(path)?, &mut hash)?;
    Ok(hash.finalize().into())
}

// Existing v0.2.0 launchers already identify managed launches with
// --require-storage-format. Exclude manual servers with a roster, HTTP,
// different binary, custom arguments, or different storage overrides.
fn managed_image(
    stream: &UnixStream,
    bin: &Path,
    opts: &DaemonLaunchOptions,
) -> io::Result<Option<PathBuf>> {
    let peer = stream.peer_cred()?;
    let Some(pid) = peer
        .pid()
        .filter(|_| peer.uid() == rustix::process::geteuid().as_raw())
    else {
        return Ok(None);
    };
    let proc = PathBuf::from(format!("/proc/{pid}"));
    let image = proc.join("exe");
    let running = fs::read_link(&image)?;
    let mut replaced = bin.as_os_str().to_owned();
    replaced.push(" (deleted)");
    if running != bin && running.as_os_str() != replaced {
        return Ok(None);
    }
    let cmd = fs::read(proc.join("cmdline"))?;
    let mut args = cmd.strip_suffix(&[0]).unwrap_or(&cmd).split(|b| *b == 0);
    let _program = args.next();
    let format = crate::storage::FORMAT.to_string();
    let mut expected: Vec<&[u8]> = vec![
        b"--state-dir",
        opts.state_dir.as_os_str().as_bytes(),
        b"serve",
        b"--require-storage-format",
        format.as_bytes(),
    ];
    if let Some(dir) = &opts.memory_dir {
        expected.extend([b"--memory-dir".as_slice(), dir.as_os_str().as_bytes()]);
    }
    if let Some(dir) = &opts.data_dir {
        expected.extend([b"--data-dir".as_slice(), dir.as_os_str().as_bytes()]);
    }
    Ok(args.eq(expected).then_some(image))
}

fn release(version: &str) -> Result<[u32; 3], String> {
    let mut parts = version.split('.');
    let mut numbers = [0; 3];
    for n in &mut numbers {
        *n = parts
            .next()
            .and_then(|v| v.parse().ok())
            .ok_or("unknown service version")?;
    }
    if parts.next().is_some() {
        return Err("unknown service version".into());
    }
    Ok(numbers)
}

impl AdminClient {
    /// Return the backup location only when this installation actually replaced
    /// a managed service. An existing maintenance fence always belongs to its owner.
    pub async fn install_with_upgrade(
        opts: &DaemonLaunchOptions,
        bin: &Path,
        candidate: &Path,
        install: impl FnOnce() -> Result<(), String>,
    ) -> Result<Option<PathBuf>, String> {
        let files_only = || install().map(|()| None);
        let state = &opts.state_dir;
        let socket = state.join(ADMIN_SOCK_FILE);
        if opts.admin_socket.is_some() || !opts.auto_launch || !socket.exists() {
            return files_only();
        }
        let error = |e: io::Error| e.to_string();
        ensure_private_dir(state).map_err(error)?;
        let _lock = acquire_launch_lock(&state.join("daemon-launch.lock")).await?;
        let stream = match tokio::time::timeout(
            Duration::from_secs(2),
            UnixStream::connect(&socket),
        )
        .await
        {
            Ok(Ok(s)) => s,
            Ok(Err(e))
                if matches!(
                    e.kind(),
                    io::ErrorKind::ConnectionRefused | io::ErrorKind::NotFound
                ) =>
            {
                return files_only()
            }
            _ => return Err("cannot check local daemon socket".into()),
        };
        let bin = bin.canonicalize().map_err(error)?;
        let Some(image) = managed_image(&stream, &bin, opts).map_err(error)? else {
            return Err("unmanaged or differently configured daemon. Restart it separately".into());
        };
        let installed = digest(candidate).map_err(error)?;
        let old = digest(&image).map_err(error)?;
        if old == installed {
            return files_only();
        }
        let client = Self::connect_unix(socket.clone());
        let health = tokio::time::timeout(Duration::from_secs(3), client.health())
            .await
            .map_err(|_| "daemon health timed out")??;
        if !health.ok
            || !health.control_plane
            || release(&health.version)? > release(env!("CARGO_PKG_VERSION"))?
        {
            return Err("cannot automatically replace a newer or unhealthy daemon".into());
        }
        if !health.upgrade_pause {
            // Older daemons cannot check sessions under their lifecycle locks.
            // Defer if any worker thread owns a live child process.
            let tasks = image.parent().unwrap().join("task");
            for task in fs::read_dir(tasks).map_err(error)? {
                let children = task.map_err(error)?.path().join("children");
                if !fs::read(children).map_err(error)?.is_empty() {
                    return Err("upgrade_busy: retry when legacy daemon workers are idle".into());
                }
            }
            let agents =
                tokio::time::timeout(Duration::from_secs(5), client.list_orchestrator_agents())
                    .await
                    .map_err(|_| "cannot check legacy agents")??;
            if agents
                .iter()
                .any(|a| a.pid.is_some() || a.subagent_pid.is_some())
            {
                return Err("upgrade_busy: stop legacy resident sessions first".into());
            }
        }
        let roots = Roots::resolve(state, opts.data_dir.as_deref(), opts.memory_dir.as_deref())
            .map_err(|e| e.to_string())?;
        crate::storage::maintenance::ensure_unmarked(state).map_err(|e| e.to_string())?;
        let pause = Self::request_unix(
            stream,
            Method::POST,
            "/api/v1/maintenance/pause?upgrade=true",
            Some(json!(roots)),
        );
        let response = tokio::time::timeout(Duration::from_secs(60), pause)
            .await
            .map_err(|_| "pause timed out. Inspect mpa doctor --storage")??;
        let id = Self::pause_id(&response)?;
        let recover = |e: Box<dyn std::error::Error>| {
            format!("{e}. Inspect mpa doctor --storage (pause {id})")
        };
        let report = StorageGuard::wait_paused(&roots, &id)
            .await
            .map_err(recover)?;
        let paused_host_off = Some(report.paused_host_mode_off());
        let backup = roots
            .state
            .with_file_name(format!("mpa-before-upgrade-{id}"));
        let checkpoint = StorageGuard::backup(
            &roots.state,
            Some(&roots.data),
            Some(&roots.memory),
            &backup,
        )
        .map_err(|e| e.to_string())
        .and_then(|_| files_only());
        if let Err(e) = checkpoint {
            // No new daemon has opened storage. Resume only the original
            // verified build. After a migration, never try an old writer.
            if digest(&bin).ok() == Some(old) {
                StorageGuard::resume(&roots, &id, false).map_err(recover)?;
                Self::launch_locked(opts, &bin, paused_host_off)
                    .await
                    .map_err(|_| "old daemon restart failed. Inspect daemon.log")?;
                return Err(format!("upgrade failed, previous service restored: {e}"));
            }
            return Err(format!("{e}. Inspect mpa doctor --storage (pause {id})"));
        }
        if digest(&bin).map_err(error)? != installed {
            return Err(format!(
                "installation changed while paused. Inspect mpa doctor --storage (pause {id})"
            ));
        }
        StorageGuard::resume(&roots, &id, false).map_err(recover)?;
        let client = Self::launch_locked(opts, &bin, paused_host_off)
            .await
            .map_err(|_| {
                format!(
                    "restart failed. Check daemon.log. Backup {}",
                    backup.display()
                )
            })?;
        let health = tokio::time::timeout(Duration::from_secs(3), client.health())
            .await
            .map_err(|_| "daemon health timed out")??;
        let stream = tokio::time::timeout(Duration::from_secs(2), UnixStream::connect(&socket))
            .await
            .map_err(|_| "daemon connection timed out")?
            .map_err(error)?;
        let image = managed_image(&stream, &bin, opts)
            .map_err(error)?
            .ok_or("unexpected daemon after upgrade")?;
        if health.version != env!("CARGO_PKG_VERSION")
            || digest(&image).map_err(error)? != installed
        {
            return Err("unexpected daemon version after upgrade".into());
        }
        Ok(Some(backup))
    }
}
