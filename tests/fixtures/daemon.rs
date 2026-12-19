const AGENT_CHANNEL_BIN: &str = env!("CARGO_BIN_EXE_agent-channel");
const MPA_PROJECT_BIN: &str = env!("CARGO_BIN_EXE_mpa_project");
const MPA_AGENT_BIN: &str = env!("CARGO_BIN_EXE_mpa_agent");
static SEQ: AtomicU32 = AtomicU32::new(0);

struct TempWorkspace {
    root: PathBuf,
}

impl TempWorkspace {
    fn new(label: &str) -> Self {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let root = std::env::temp_dir().join(format!(
            "mpa-egm-{label}-{}-{nanos:x}-{seq:x}",
            std::process::id()
        ));
        fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&root)
            .unwrap();
        Self { root }
    }

    fn state_dir(&self) -> PathBuf {
        self.root.join("state")
    }

    fn memory_dir(&self) -> PathBuf {
        self.root.join("memory")
    }

    fn data_dir(&self) -> PathBuf {
        self.root.join("mpa-data")
    }

    fn repo_dir(&self, name: &str) -> PathBuf {
        let p = self.root.join("repos").join(name);
        fs::create_dir_all(&p).unwrap();
        fs::write(p.join("README.md"), format!("# {name}\n")).unwrap();
        p
    }
}

impl Drop for TempWorkspace {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn extract_field(line: &str, key: &str) -> Option<String> {
    let start = line.find(key)? + key.len();
    let rest = &line[start..];
    let end = rest.find([',', ')']).unwrap_or(rest.len());
    Some(rest[..end].trim().to_owned())
}

struct DaemonGuard {
    child: Option<Child>,
    exec_sock: PathBuf,
    #[allow(dead_code)] // Only HTTP tests use the same daemon over both transports.
    admin_http: String,
}

impl DaemonGuard {
    fn spawn_with_env(
        state_dir: &Path,
        memory_dir: &Path,
        data_dir: &Path,
        path_override: Option<&std::ffi::OsStr>,
        extra_env: &[(&str, &str)],
    ) -> Self {
        let mut cmd = Command::new(AGENT_CHANNEL_BIN);
        cmd.arg("--state-dir")
            .arg(state_dir)
            .arg("serve")
            .arg("--memory-dir")
            .arg(memory_dir)
            .arg("--data-dir")
            .arg(data_dir)
            .arg("--admin-http")
            .arg("127.0.0.1:0")
            .env_remove("AGENT_MEMORY_DIR")
            .env_remove("MPA_DATA_DIR")
            .env("MPA_HOST_MODE", "off")
            .stderr(Stdio::piped());
        if let Some(p) = path_override {
            cmd.env("PATH", p);
        }
        for (k, v) in extra_env {
            cmd.env(k, v);
        }
        let mut child = cmd.spawn().unwrap();
        let mut line = String::new();
        let mut reader = BufReader::new(child.stderr.take().unwrap());
        reader.read_line(&mut line).unwrap();
        assert!(
            line.starts_with("Listening"),
            "unexpected daemon banner: {line}"
        );
        std::thread::spawn(move || {
            let mut l = String::new();
            while reader.read_line(&mut l).unwrap_or(0) > 0 {
                l.clear();
            }
        });
        let exec_sock =
            PathBuf::from(extract_field(&line, "exec_sock=").expect("missing exec_sock="));
        Self {
            child: Some(child),
            exec_sock,
            admin_http: extract_field(&line, "admin_http=").expect("missing admin_http="),
        }
    }

    fn stop(&mut self) {
        if let Some(mut c) = self.child.take() {
            unsafe {
                libc::kill(c.id() as libc::pid_t, libc::SIGTERM);
            }
            let _ = c.wait();
        }
    }
}

impl Drop for DaemonGuard {
    fn drop(&mut self) {
        self.stop();
    }
}

fn create_stub_harness_bin_dir(root: &Path, names: &[&str]) -> std::ffi::OsString {
    let stub_dir = root.join("stub-bin");
    fs::create_dir_all(&stub_dir).unwrap();
    for name in names {
        let bin_path = stub_dir.join(name);
        fs::write(&bin_path, "#!/bin/sh\nexit 0\n").unwrap();
        let mut perms = fs::metadata(&bin_path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&bin_path, perms).unwrap();
    }
    let mut paths = vec![stub_dir];
    if let Some(existing) = std::env::var_os("PATH") {
        paths.extend(std::env::split_paths(&existing));
    }
    std::env::join_paths(paths).unwrap()
}

fn run_cli(
    bin: &str,
    state_dir: &Path,
    memory_dir: &Path,
    data_dir: &Path,
    args: &[&str],
    path_override: Option<&std::ffi::OsStr>,
) -> std::process::Output {
    let mut cmd = Command::new(bin);
    cmd.arg("--state-dir")
        .arg(state_dir)
        .arg("--memory-dir")
        .arg(memory_dir)
        .arg("--data-dir")
        .arg(data_dir)
        .args(args)
        .env("AGENT_CHANNEL_BIN", AGENT_CHANNEL_BIN)
        .env_remove("AGENT_MEMORY_DIR")
        .env_remove("MPA_DATA_DIR");
    if let Some(p) = path_override {
        cmd.env("PATH", p);
    }
    cmd.output().unwrap()
}
