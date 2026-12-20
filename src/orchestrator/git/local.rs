//! Run Git in an already-open local directory. No shell, network transport,
//! user hooks or inherited Git overrides except for the ignore-file lookup.
type Result<T> = std::result::Result<T, &'static str>;
use std::ffi::OsString;
use std::fs::{self, File};
use std::os::unix::{ffi::OsStringExt, fs::MetadataExt, io::AsRawFd};
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};
use std::sync::Arc;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::time::{timeout, Duration};

const LIMIT: Duration = Duration::from_secs(60);
const IO: &str = "git_delivery_io";
const TIMEOUT: &str = "git_delivery_timeout";

pub(crate) struct Repo {
    dir: Arc<File>,
    path: PathBuf,
    pub id: String,
}

impl Repo {
    pub fn open(path: &Path) -> Result<Self> {
        let path = path
            .canonicalize()
            .map_err(|_| "git_repository_unavailable")?;
        let dir = File::open(&path).map_err(|_| "git_repository_unavailable")?;
        let meta = dir.metadata().map_err(|_| IO)?;
        if !meta.is_dir() {
            return Err("git_repository_unavailable");
        }
        let id = format!("{}:{}", meta.dev(), meta.ino());
        Ok(Self {
            dir: Arc::new(dir),
            path,
            id,
        })
    }

    /// Create only the single reviewed leaf under the pinned directory.
    pub(crate) fn create_private_child(&self, name: &std::ffi::OsStr) -> Result<()> {
        if !matches!(Path::new(name).components().next(),Some(std::path::Component::Normal(s)) if s==name)
        {
            return Err("invalid_project_source");
        }
        self.still_here()?;
        rustix::fs::mkdirat(&*self.dir, name, rustix::fs::Mode::RWXU)
            .map_err(|_| "intake_directory_changed")?;
        self.still_here()
    }

    pub fn path(&self) -> Result<&str> {
        self.path.to_str().ok_or("git_invalid_repository_path")
    }

    pub fn still_here(&self) -> Result<()> {
        let meta = fs::symlink_metadata(&self.path).map_err(|_| "git_repository_changed")?;
        let old = self.dir.metadata().map_err(|_| IO)?;
        if !meta.is_dir() || meta.dev() != old.dev() || meta.ino() != old.ino() {
            return Err("git_repository_changed");
        }
        Ok(())
    }

    // Even update-ref --no-deref follows directory symlinks below refs
    // and logs. Verify every existing path component, including dangling
    // links, and reject shared files that would be appended in place.
    pub fn local_paths(&self, reference: &str) -> Result<()> {
        const UNSAFE: &str = "git_unsafe_repository_path";
        for relative in [
            "HEAD",
            "logs/HEAD",
            "packed-refs",
            "objects/pack",
            "worktrees",
            "reftable/tables.list",
            reference,
            &format!("logs/{reference}"),
        ] {
            let mut path = self.path.clone();
            for part in Path::new(relative).components() {
                let std::path::Component::Normal(segment) = part else {
                    return Err(UNSAFE);
                };
                path.push(segment);
                match fs::symlink_metadata(&path) {
                    Ok(meta) if meta.is_dir() || (meta.is_file() && meta.nlink() == 1) => {}
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => break,
                    _ => return Err(UNSAFE),
                }
            }
        }
        Ok(())
    }

    fn base(&self) -> Command {
        // A relative PATH entry would resolve inside the untrusted Git dir.
        let path = std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into());
        let path = std::env::join_paths(std::env::split_paths(&path).filter(|p| p.is_absolute()))
            .ok()
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| "/usr/bin:/bin".into());
        let mut cmd = Command::new("git");
        let dir = self.dir.clone();
        // SAFETY: fchdir is async-signal-safe. The descriptor stays open
        // through fork and is close-on-exec. No path lookup after validation.
        unsafe {
            cmd.pre_exec(move || {
                if libc::fchdir(dir.as_raw_fd()) != 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
        cmd.env_clear()
            .env("PATH", path)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            // Pack exclusions and connectivity checks must see the same real
            // commit graph. Disabling replace refs alone still honors info/grafts.
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("GIT_GRAFT_FILE", "/dev/null")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_ALLOW_PROTOCOL", "")
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .args([
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "core.fsmonitor=false",
                "-c",
                "commit.gpgsign=false",
                "-c",
                "log.showSignature=false",
                "-c",
                "gc.auto=0",
                "-c",
                "maintenance.auto=false",
                "-c",
                "user.name=MPA Delivery",
                "-c",
                "user.email=delivery@mpa.invalid",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        cmd
    }

    pub(crate) fn command(&self, args: &[&str]) -> Command {
        let mut cmd = self.base();
        cmd.arg("--git-dir=.").args(args);
        cmd
    }

    // Read only the effective ignore path with Git's usual precedence and
    // conditional includes. Never pass the rest of the user's global config
    // to status/add/commit (in particular hooks, filters and transports).
    async fn excludes_file(&self) -> Result<Option<PathBuf>> {
        let mut query = self.base();
        for key in [
            "HOME",
            "XDG_CONFIG_HOME",
            "GIT_CONFIG_GLOBAL",
            "GIT_CONFIG_SYSTEM",
            "GIT_CONFIG_NOSYSTEM",
        ] {
            query.env_remove(key);
            if let Some(value) = std::env::var_os(key) {
                query.env(key, value);
            }
        }
        let out = timeout(
            LIMIT,
            query
                .args([
                    "--git-dir=.git",
                    "--work-tree=.",
                    "config",
                    "--null",
                    "--path",
                    "--get",
                    "core.excludesFile",
                ])
                .output(),
        )
        .await
        .map_err(|_| "git_import_timeout")?
        .map_err(|_| "git_import_ignore_failed")?;
        match out.status.code() {
            Some(0) => {
                let mut bytes = out.stdout;
                if bytes.pop() != Some(0) || bytes.contains(&0) {
                    return Err("git_import_ignore_failed");
                }
                Ok(Some(OsString::from_vec(bytes).into()))
            }
            Some(1) => {
                let config = std::env::var_os("XDG_CONFIG_HOME")
                    .filter(|s| !s.is_empty())
                    .map(PathBuf::from)
                    .or_else(|| {
                        std::env::var_os("HOME")
                            .filter(|s| !s.is_empty())
                            .map(|home| PathBuf::from(home).join(".config"))
                    });
                Ok(config.map(|path| path.join("git/ignore")))
            }
            _ => Err("git_import_ignore_failed"),
        }
    }

    pub async fn worktree(&self, args: &[&str]) -> Result<Output> {
        self.still_here()?;
        let mut cmd = self.base();
        if args.first() == Some(&"clone") {
            cmd.env("GIT_ALLOW_PROTOCOL", "file");
        } else if args.starts_with(&["--git-dir=.git", "--work-tree=."]) {
            if let Some(path) = self.excludes_file().await? {
                let mut setting = OsString::from("core.excludesFile=");
                setting.push(path);
                cmd.arg("-c").arg(setting);
            }
            self.still_here()?;
        }
        timeout(LIMIT, cmd.args(args).output())
            .await
            .map_err(|_| "git_import_timeout")?
            .map_err(|_| "git_import_io")
    }

    pub async fn run(&self, args: &[&str]) -> Result<Output> {
        timeout(LIMIT, self.command(args).output())
            .await
            .map_err(|_| TIMEOUT)?
            .map_err(|_| IO)
    }

    pub async fn git(&self, args: &[&str]) -> Result<String> {
        let out = self.run(args).await?;
        if !out.status.success() {
            return Err("git_delivery_command_failed");
        }
        Ok(String::from_utf8(out.stdout)
            .map_err(|_| IO)?
            .trim_end_matches('\n')
            .to_owned())
    }

    // The possibly large pack is streamed through a private file, never a
    // command argument, untrusted URL, or an in-memory output buffer.
    pub async fn pack(&self, revisions: &str, out: File) -> Result<()> {
        let mut child = self
            .command(&["pack-objects", "--stdout", "--revs"])
            .stdin(Stdio::piped())
            .stdout(out)
            .spawn()
            .map_err(|_| IO)?;
        let mut input = child.stdin.take().ok_or(IO)?;
        input
            .write_all(revisions.as_bytes())
            .await
            .map_err(|_| IO)?;
        drop(input);
        if !timeout(LIMIT, child.wait())
            .await
            .map_err(|_| TIMEOUT)?
            .map_err(|_| IO)?
            .success()
        {
            return Err("git_pack_failed");
        }
        Ok(())
    }

    pub async fn install(&self, pack: File) -> Result<()> {
        let mut cmd = self.command(&["index-pack", "--stdin", "--strict"]);
        cmd.stdin(pack).stdout(Stdio::null());
        if !timeout(LIMIT, cmd.status())
            .await
            .map_err(|_| TIMEOUT)?
            .map_err(|_| IO)?
            .success()
        {
            return Err("git_pack_verification_failed");
        }
        Ok(())
    }

    /// Git holds the verified refs until commit or EOF. On cancellation the
    /// pipe closes and update-ref rolls back instead of leaving lock files.
    pub(crate) async fn lock(&self, changes: &str, reason: &str) -> Result<Transaction> {
        let mut child = self
            .command(&[
                "update-ref",
                "--stdin",
                "--no-deref",
                "--create-reflog",
                "-m",
                reason,
            ])
            .stdin(Stdio::piped())
            .kill_on_drop(false)
            .spawn()
            .map_err(|_| IO)?;
        let mut out = BufReader::new(child.stdout.take().ok_or(IO)?).lines();
        let mut input = child.stdin.take().ok_or(IO)?;
        timeout(LIMIT, async {
            input
                .write_all(format!("start\n{changes}prepare\n").as_bytes())
                .await
                .map_err(|_| IO)?;
            for expected in ["start: ok", "prepare: ok"] {
                if out.next_line().await.map_err(|_| IO)?.as_deref() != Some(expected) {
                    return Err("git_ref_lock_failed");
                }
            }
            Ok(())
        })
        .await
        .map_err(|_| TIMEOUT)??;
        child.stdin = Some(input);
        child.stdout = Some(out.into_inner().into_inner());
        Ok(Transaction(child))
    }
}

pub(crate) struct Transaction(Child);
impl Transaction {
    pub async fn abort(self) -> Result<()> {
        self.finish(b"abort\n", b"abort: ok\n").await
    }

    pub async fn commit(self) -> Result<()> {
        self.finish(b"commit\n", b"commit: ok\n").await
    }

    async fn finish(mut self, command: &[u8], ack: &[u8]) -> Result<()> {
        let mut input = self.0.stdin.take().ok_or(IO)?;
        input.write_all(command).await.map_err(|_| IO)?;
        drop(input);
        let out = timeout(LIMIT, self.0.wait_with_output())
            .await
            .map_err(|_| TIMEOUT)?
            .map_err(|_| IO)?;
        if !out.status.success() || out.stdout != ack {
            return Err("git_commit_uncertain");
        }
        Ok(())
    }
}
