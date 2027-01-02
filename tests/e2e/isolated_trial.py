#!/usr/bin/python3 -I
"""Linux offline trial installation, optional setup and restart regression.

Use python3 -I -B tests/e2e/isolated_trial.py --release "$PWD/target/release".
All fresh homes contain synthetic logins and inert model tools. Children can
access only the fixture, reviewed build and system files. No model calls.
"""
import argparse
import ctypes as C
import errno
import fcntl
import hashlib
import json
import os
from pathlib import Path
import pty
import re
import select
import shutil
import socket
import stat
import struct
import subprocess as sp
import sys
import tempfile
import termios
import time


HERE = Path(__file__).resolve().parent
SCRIPTS = HERE.parents[1] / 'scripts/trial'
BINS = ('mpa', 'agent-channel', 'agent-memory-tui', 'mpa_project', 'mpa_agent')
SOCKETS = ('admin.sock', 'channel.sock', 'exec.sock')
ASSETS = ('dsh/captain.patch.yml', 'dsh/member.patch.yml', 'dsh/subagent.patch.yml',
          'dsh/guard-plugin.mjs', 'pi/host.mjs', 'pi/extensions/agent-channel.js',
          'pi/package.json', 'codex/hooks/mpa-hook.mjs', 'agy/mpa-hook.mjs')
SYSTEM_PATH = '/usr/local/bin:/usr/bin:/bin'


def require(ok, message):
    if not ok:
        raise RuntimeError(message)


def digest(path):
    result = hashlib.sha256()
    with path.open('rb') as f:
        for block in iter(lambda: f.read(1024 * 1024), b''):
            result.update(block)
    return result.hexdigest()


def write(path, content, mode=0o600):
    path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    with path.open('x', encoding='utf-8') as f:
        f.write(content)
    path.chmod(mode)


def snapshot(root, skip=()):
    """Ignore access times, never follow symlinks."""
    records = {}
    def visit(path):
        if path in skip:
            return
        st = path.lstat()
        value = (st.st_dev, st.st_ino, st.st_mode, st.st_uid, st.st_gid,
                 st.st_mtime_ns, st.st_ctime_ns, st.st_size)
        if stat.S_ISREG(st.st_mode):
            value += (digest(path),)
        elif stat.S_ISLNK(st.st_mode):
            value += (os.readlink(path),)
        elif stat.S_ISDIR(st.st_mode):
            for child in path.iterdir():
                visit(child)
        records[str(path.relative_to(root))] = value
    visit(root)
    return records


def restrict_children(root, release):
    """Fail closed. Apply seccomp to this process and descendants, Landlock on exec."""
    require(sys.platform == 'linux' and os.uname().machine in ('x86_64', 'aarch64'),
            'requires Linux x86_64/aarch64 and Landlock ABI 3+')
    libc = C.CDLL(None, use_errno=True)
    call = libc.syscall
    call.restype = C.c_long
    require(libc.prctl(38, 1, 0, 0, 0) == 0, 'cannot set no_new_privs')
    require(call(444, None, 0, 1) >= 3, 'Landlock ABI 3+ unavailable')
    # Landlock v3 rights through TRUNCATE. Directories and regular files
    # accept different rights. Never grant access to the original user HOME.
    all_fs = (1 << 15) - 1
    read_exec = 1 | 4 | 8
    rules = C.c_uint64(all_fs)
    fd = call(444, C.byref(rules), C.sizeof(rules), 0)
    require(fd >= 0, 'cannot create Landlock ruleset')

    def permit(location, rights):
        p = Path(location)
        if not p.exists():
            return
        if not p.is_dir():
            rights &= 1 | 2 | 4 | (1 << 14)
        handle = os.open(p, os.O_PATH | os.O_CLOEXEC)
        try:
            # struct landlock_path_beneath_attr is packed.
            rule = C.create_string_buffer(struct.pack('=Qi', rights, handle))
            require(call(445, fd, 1, rule, 0) == 0, f'cannot restrict {p}')
        finally:
            os.close(handle)

    permit(root, all_fs)
    for name in BINS:
        permit(release / name, read_exec)
    if (release / 'runtime').is_dir():
        permit(release / 'runtime', read_exec)
    # The daemon constructs its local memory HTTP client during startup.
    # Permit only the OS public CA bundle. The socket filter remains in force.
    for name in ('/etc/ssl/certs/ca-certificates.crt', '/etc/pki/tls/certs/ca-bundle.crt'):
        permit(name, 4)
    for name in ('/usr', '/bin', '/lib', '/lib64', '/etc/alternatives', '/etc/ld.so.cache',
                 '/etc/localtime', '/dev/urandom', '/dev/random'):
        permit(name, read_exec)
    for name in ('/dev/tty', '/dev/null'):
        permit(name, 2 | 4)

    class Cmp(C.Structure):
        _fields_ = [('arg', C.c_uint), ('op', C.c_int), ('a', C.c_uint64), ('b', C.c_uint64)]

    sec = C.CDLL('libseccomp.so.2')
    sec.seccomp_init.argtypes = [C.c_uint32]
    sec.seccomp_init.restype = C.c_void_p
    sec.seccomp_rule_add_array.argtypes = [C.c_void_p, C.c_uint32, C.c_int,
                                           C.c_uint, C.POINTER(Cmp)]
    sec.seccomp_load.argtypes = [C.c_void_p]
    sec.seccomp_release.argtypes = [C.c_void_p]
    sec.seccomp_release.restype = None
    ctx = sec.seccomp_init(0x7fff0000)  # SCMP_ACT_ALLOW
    require(ctx, 'cannot allocate seccomp filter')
    try:
        not_unix = Cmp(0, 1, socket.AF_UNIX, 0)  # SCMP_CMP_NE
        for name in (b'socket', b'socketpair', b'io_uring_setup'):
            nr = sec.seccomp_syscall_resolve_name(name)
            match = None if name == b'io_uring_setup' else C.byref(not_unix)
            require(nr >= 0 and sec.seccomp_rule_add_array(
                ctx, 0x50000 | errno.EPERM, nr, int(match is not None), match) == 0,
                'cannot configure local-only socket filter')
        require(sec.seccomp_load(ctx) == 0, 'cannot enforce local-only socket filter')
    finally:
        sec.seccomp_release(ctx)

    # Popen closes unrelated descriptors before exec. Keep the ruleset open
    # only during preexec_fn, then close it. This test driver is single-threaded.
    def enter():
        if call(446, fd, 0) != 0:
            os._exit(125)
        os.close(fd)
        if os.isatty(0):
            fcntl.ioctl(0, termios.TIOCSCTTY, 0)
    return fd, enter


class Trial:
    def __init__(self, root, release):
        self.root, self.release = root, release
        self.home = root / 'sample user'
        self.base = self.home / '.mpa-try'
        self.private = self.base / 'home'
        self.bin = self.base / 'release/bin'
        self.entry = self.home / '.local/bin/mpa-try'
        self.state, self.data, self.memory = (self.base / k for k in ('state', 'data', 'memory'))
        self.workspaces = self.data / 'workspaces'
        self.cwd, self.source = root / 'empty', root / 'plain source'
        self.project = 'trial-' + os.urandom(5).hex()
        self.fence, self.enter = restrict_children(root, release)
        self.fast_path = False
        self.confirm_preview = False
        self.started = time.monotonic()
        self.stage = 'prepare'

    def log(self, what):
        self.stage = what
        print(f'[{time.monotonic() - self.started:.2f}s] {what}', flush=True)

    def prepare(self, discover):
        self.home.mkdir()
        self.cwd.mkdir()
        default = self.home / '.local/state/my-power-agent'
        shared = self.home / '.local/share/my-power-agent'
        for directory in (default, shared / 'workspaces', shared / 'memory', self.home / 'run'):
            write(directory / 'unchanged', os.urandom(24).hex())
        inherited = 'synthetic-' + os.urandom(16).hex()
        write(self.home / '.dsh/.credentials.yaml', 'token: ' + inherited + '\n')
        write(self.home / '.dsh/cordis.patch.yml', '[]\n')
        write(self.home / '.pi/agent/auth.json', json.dumps({'offline': {'key': inherited}}))
        write(self.home / '.pi/agent/settings.json', '{}\n')
        if discover:
            # Exercise the native DSH and Pi layouts and NVM's version ordering.
            self.tools = dict(dsh=self.home / '.dsh/bin/dsh', pi=self.home / '.pi/agent/bin/pi',
                              node=self.home / '.nvm/versions/node/v22.10.0/bin/node')
            for tool in (*self.tools.values(), self.home / '.nvm/versions/node/v22.9.0/bin/node'):
                write(tool, '#!/bin/sh\nexit 97\n', 0o700)
            install = self.home / '.pi/agent/install'
            write(install / 'current-version', '1.0.0\n')
            self.sdk = install / 'releases/1.0.0/node_modules/@earendil-works/pi-coding-agent/dist/index.js'
        else:
            self.tools = dict.fromkeys(('dsh', 'pi', 'node'), Path('/usr/bin/false').resolve(strict=True))
            self.sdk = self.root / 'demo sdk/dist/index.js'
        write(self.sdk, 'export default {};\n')
        for source in (SCRIPTS / 'trial-stage.py', SCRIPTS / 'mpa-try.ready',
                       SCRIPTS / 'setup.py', HERE / 'lib/trial_setup.py'):
            require(source.is_file() and not source.is_symlink(), f'invalid script {source.name}')
            write(self.root / source.name, source.read_text(encoding='utf-8'), 0o700)
        write(self.root / 'shell-env', 'printf x > "' + str(self.root / 'wrong-bin') + '"\n')
        write(self.home / '.codex/config.toml', '# disposable\n')
        write(self.home / '.gemini/config/plugins/agent-channel/mcp_config.json', '{}\n')
        write(self.home / '.config/mpa/language', 'en\n')
        write(default / 'admin.token', inherited)
        write(self.source / 'plain.txt', os.urandom(24).hex() + '\n')
        self.source_before = snapshot(self.source)
        for name in BINS:
            write(self.entry.parent / name,
                  '#!/bin/sh\nprintf x >> "' + str(self.root / 'wrong-bin') + '"\nexit 97\n', 0o700)
        self.daily = snapshot(self.home, (self.base,))
        self.clean = dict(HOME=str(self.private), PATH=SYSTEM_PATH, TMPDIR=str(self.base / 'tmp'),
                          AGENT_CHANNEL_STATE_DIR=str(self.state), MPA_DATA_DIR=str(self.data),
                          AGENT_MEMORY_DIR=str(self.memory))
        # Deliberate conflicts are all local, synthetic and disposable.
        self.env = dict(HOME=str(self.home), PATH=f'{self.entry.parent}:.::relative:{SYSTEM_PATH}',
                        TERM='xterm-256color', LANG='C.UTF-8', MPA_LANG='en',
                        BASH_ENV=str(self.root / 'shell-env'),
                        XDG_CONFIG_HOME=str(self.home / '.config'), XDG_DATA_HOME=str(shared.parent),
                        XDG_STATE_HOME=str(default.parent), XDG_CACHE_HOME=str(self.home / '.cache'),
                        XDG_RUNTIME_DIR=str(self.home / 'run'), TMPDIR=str(self.home / 'run'),
                        AGENT_CHANNEL_STATE_DIR=str(default), MPA_DATA_DIR=str(shared),
                        AGENT_MEMORY_DIR=str(shared / 'memory'), MPA_HOST_MODE='off',
                        AGENT_CHANNEL_BIN=str(self.entry.parent / 'agent-channel'),
                        MPA_ADMIN_SOCKET=str(default / 'admin.sock'), MPA_ADMIN_HTTP='invalid://disabled',
                        AGENT_MEMORY_ADMIN_ENDPOINT='invalid://disabled', MPA_ADMIN_TOKEN=inherited,
                        AGENT_MEMORY_ADMIN_TOKEN=inherited, AGENT_CHANNEL_TOKEN=inherited,
                        MPA_DSH_CAPTAIN_PATCH=str(self.home / '.dsh/cordis.patch.yml'),
                        MPA_PI_HOST_SCRIPT=str(self.home / 'missing.mjs'), GIT_DIR=str(self.home),
                        GIT_WORK_TREE=str(self.home), PREFIX=str(self.home), BIN_DIR=str(self.entry.parent))
        if discover:
            self.env['MPA_CHAT_RECOVERY'] = 'ON'
        # The installation must win in both directions, including cold starts.
        for name in ('MPA_MEMBER_SUBMIT_ONCE', 'MPA_SINGLE_REVIEW'):
            self.env[name] = 'off' if self.fast_path else 'on'
        self.env['MPA_CONFIRM_PREVIEW'] = 'off' if self.confirm_preview else 'on'
        self.env['MPA_MANAGER_VERIFICATION'] = 'on'

    def popen_options(self, env):
        return dict(cwd=self.cwd, env=env, start_new_session=True,
                    pass_fds=(self.fence,), preexec_fn=self.enter)

    def run(self, *args, env=None, exe=None, reject=False, timeout=16, diagnostic=b''):
        cmd = [exe or 'mpa-try', *args]
        result = sp.run(cmd, stdin=sp.DEVNULL, capture_output=True, timeout=timeout,
                        **self.popen_options(self.env if env is None else env))
        code = result.returncode
        # Do not emit unreviewed stdout, environment, tokens or daemon logs.
        if code != (1 if reject else 0):
            label = 'staging' if exe == '/usr/bin/python3' else 'trial command'
            if code == 125:
                raise RuntimeError('Landlock restriction failed before exec')
            raise RuntimeError(f'{label} returned {code}, expected {1 if reject else 0}')
        if reject:
            require(result.stderr.strip() and result.stderr.startswith(diagnostic),
                    'missing or unexpected rejection diagnostic')
        return result.stdout.decode('utf-8').strip()

    def install(self, discover):
        self.log('offline preflight, new installation and overwrite guards')

        def stage(*more, reject=False, env=None):
            return self.run('-I', '-B', self.root / 'trial-stage.py', '--release', self.release,
                            '--home', self.home, *more, exe='/usr/bin/python3',
                            reject=reject, timeout=45, env=env)

        if discover:
            self.log('automatic discovery of login sources, clients and SDK')
            paths = ()
        else:
            paths = ('--dsh-source-home', self.home / '.dsh',
                     '--pi-source-agent-dir', self.home / '.pi/agent',
                     '--dsh-bin', self.tools['dsh'], '--pi-bin', self.tools['pi'],
                     '--node-bin', self.tools['node'], '--pi-sdk-path', self.sdk)
            for flag in paths[::2]:
                stage(*paths, flag, './invalid', reject=True)
            fake = self.root / 'rejected-login'
            fake.mkdir()
            (fake / 'auth.json').symlink_to(self.home / '.pi/agent/auth.json')
            stage(*paths, '--pi-source-agent-dir', fake, reject=True)
            (fake / 'auth.json').unlink()
            for flag, name in (('--dsh-source-home', '.credentials.yaml'), ('--pi-source-agent-dir', 'auth.json')):
                write(fake / name, '{}', 0o644)
                stage(*paths, flag, fake, reject=True)
            collision = self.root / 'other bin'
            collision.mkdir()
            (collision / 'mpa-try').symlink_to(self.root / 'missing')
            stage(*paths, env={**self.env, 'PATH': f"{collision}:{self.env['PATH']}"}, reject=True)
        inaccessible = self.root / 'unsearchable'
        inaccessible.mkdir(mode=0)
        try:
            pre = json.loads(stage(*paths, env={**self.env, 'PATH': f"{inaccessible}:{self.env['PATH']}"}))
        finally:
            inaccessible.chmod(0o700)
        tools = {key: str(path) for key, path in dict(self.tools, pi_sdk=self.sdk).items()}
        require(pre['tool_paths'] == tools, 'preflight selected unexpected tools')
        require(not pre['installed'] and not self.base.exists() and not self.entry.is_symlink()
                and snapshot(self.home) == self.daily, 'preflight wrote to HOME')
        staged = json.loads(stage(*paths, '--install'))
        require(staged['installed'] and staged['on_path'] and staged['binaries'] == pre['binaries']
                and staged['tool_paths'] == tools
                and Path(staged['entry']) == self.entry, 'unexpected publication report')
        exact = snapshot(self.home)
        stage(*paths, '--install', reject=True)
        require(snapshot(self.home) == exact, 'installer changed an existing trial')
        self.log('installed binaries, plugins and pinned tools')
        require(not any(self.state.iterdir()), 'installer initialized trial state')
        for name in BINS:
            installed = self.bin / name
            require(installed.is_file() and not installed.is_symlink() and os.access(installed, os.X_OK)
                    and digest(installed) == digest(self.release / name), f'binary mismatch: {name}')
        shared = Path('share/my-power-agent/plugins')
        for name in ASSETS:
            p = self.base / 'release' / shared / name
            q = self.private / '.local' / shared / name
            require(p.is_file() and p.stat().st_size and digest(p) == digest(q),
                    f'plugin mismatch: {name}')
        for name in ('.dsh', '.pi', '.codex', '.gemini', '.local/bin/mpa'):
            require(not (self.private / name).exists(), 'unwanted daily installation')
        wrapper = self.base / 'mpa-try'
        require(self.entry.resolve(strict=True) == wrapper and digest(self.entry) == digest(SCRIPTS / 'mpa-try.ready'),
                'launcher identity mismatch')
        for name, expected in self.tools.items():
            require((self.base / 'tool-bin' / name).samefile(expected), f'unexpected {name} binding')
        # Publishing two children changes only their parents' times and sizes.
        # Inodes, permissions and owners of both parents must remain identical.
        after = snapshot(self.home, (self.base, self.entry))
        old = self.daily.copy()
        for directory in ('.', '.local/bin'):
            old[directory] = old[directory][:5] + after[directory][5:]
        require(after == old, 'unexpected changes when linking launcher')
        for login in (self.home / '.pi/agent/auth.json', self.home / '.dsh/.credentials.yaml'):
            login.chmod(0o644)
            try:
                self.run('--version', reject=True, diagnostic=b'mpa-try:')
            finally:
                login.chmod(0o600)
        self.daily = snapshot(self.home, (self.base,))
        # Conflict with the launcher's explicit memory root. This also tests
        # setup's refusal to overwrite a non-empty installation.
        write(self.state / 'memory-config.json',
              json.dumps({'storage': {'data_dir': str(self.home / '.local/share/my-power-agent/memory')}}))

    def check_inputs(self):
        self.log('argument handling, conflicting settings and private paths')
        version = self.run('--version')
        require(version.startswith('mpa ') and version == self.run('--version', env=self.clean,
                                                                  exe=self.release / 'mpa'),
                'unexpected release version')
        print(version, flush=True)
        require(str(self.state) in self.run('--lang', 'zh', 'doctor'), 'doctor used wrong state root')
        for prefix in ((), ('--lang', 'zh'), ('--lang=zh',), ('-p', self.project),
                       ('--lang', 'zh', '--project', self.project)):
            self.run(*prefix, 'install', '--help', reject=True, diagnostic=b'mpa-try:')
        for args in (('--lang', 'bad', 'doctor'), ('--state-dir', str(self.home), 'projects'),
                     ('memory', '--state-dir', str(self.home))):
            self.run(*args, reject=True)
        bad = {k: './invalid' for k in ('MPA_TRY_DSH_SOURCE_HOME', 'MPA_TRY_PI_SOURCE_AGENT_DIR',
                                        'MPA_DSH_BIN', 'MPA_TRY_PI_SDK_PATH')}
        require(self.run('--version', env={**self.env, **bad}) == version,
                'ambient paths overrode the private toolchain')
        # Offline maintenance also requires the intact installed binaries.
        for name in BINS:
            binary, keep = self.bin / name, self.bin / (name + '.saved')
            binary.rename(keep)
            try:
                binary.symlink_to('/usr/bin/true')
                self.run('doctor', '--storage', reject=True, diagnostic=b'mpa-try:')
            finally:
                binary.unlink(missing_ok=True)
                keep.rename(binary)
        temp = self.base / 'tmp'
        temp.chmod(0o750)
        try:
            self.run('--version', reject=True)
        finally:
            temp.chmod(0o700)
        require(not (self.state / 'daemon.pid').exists(), 'unexpected daemon before projects')

    def check_daemon(self, projects=False):
        for name in SOCKETS:
            info = (self.state / name).lstat()
            require(stat.S_ISSOCK(info.st_mode) and info.st_uid == os.geteuid(), 'unexpected socket')
        with socket.socket(socket.AF_UNIX) as s:
            s.settimeout(2)
            s.connect(str(self.state / 'admin.sock'))
            pid, uid, _ = struct.unpack('3i', s.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
        require(uid == os.geteuid() and pid == int((self.state / 'daemon.pid').read_text())
                and Path(f'/proc/{pid}/exe').samefile(self.bin / 'agent-channel'), 'wrong active daemon')
        # The proc directory handle pins this fixture's peer even across PID
        # reuse. Compare only path bindings, never emit the environment.
        proc = os.open(f'/proc/{pid}', os.O_DIRECTORY | os.O_PATH)
        try:
            require(os.path.samestat(os.stat('exe', dir_fd=proc), (self.bin / 'agent-channel').stat()),
                    'trial process changed during validation')
            with os.fdopen(os.open('environ', os.O_RDONLY, dir_fd=proc), 'rb') as stream:
                env = dict(item.split(b'=', 1) for item in stream.read().split(b'\0') if b'=' in item)
            plugins = self.base / 'release/share/my-power-agent/plugins'
            expected = dict(HOME=self.private, AGENT_CHANNEL_BIN=self.bin / 'agent-channel',
                            MPA_DSH_SOURCE_HOME=self.home / '.dsh',
                            MPA_PI_SOURCE_AGENT_DIR=self.home / '.pi/agent',
                            MPA_PI_SDK_PATH=self.sdk, MPA_PI_HOST_SCRIPT=plugins / 'pi/host.mjs',
                            MPA_PI_EXTENSION_SCRIPT=plugins / 'pi/extensions/agent-channel.js')
            for name, path in self.tools.items():
                expected[f'MPA_{name.upper()}_BIN'] = path
            for role in ('captain', 'member', 'subagent'):
                expected[f'MPA_DSH_{role.upper()}_PATCH'] = plugins / f'dsh/{role}.patch.yml'
            require(all(env.get(key.encode()) == os.fsencode(path) for key, path in expected.items()),
                    'trial adapter path mismatch')
            # Match src/secretary/personal.rs recovery_enabled, including case.
            enabled = self.env.get('MPA_CHAT_RECOVERY') in (None, '1', 'on', 'true')
            allowed = (None, b'1', b'on', b'true') if enabled else (b'off',)
            require(env.get(b'MPA_CHAT_RECOVERY') in allowed, 'unexpected chat recovery switch')
            for flag in (b'MPA_MEMBER_SUBMIT_ONCE', b'MPA_SINGLE_REVIEW'):
                require(env.get(flag) == (b'on' if self.fast_path else None),
                        'wrong experiment switch on the running daemon')
            require(env.get(b'MPA_CONFIRM_PREVIEW') == (b'on' if self.confirm_preview else None),
                    'wrong preview confirmation switch on the running daemon')
            paths = env.get(b'PATH', b'').split(b':')
            require(paths[:2] == [os.fsencode(self.bin), os.fsencode(self.base / 'tool-bin')]
                    and all(p.startswith(b'/') for p in paths) and os.fsencode(self.entry.parent) not in paths,
                    'trial tool search path not isolated')
            require(not env.keys() & {b'AGENT_CHANNEL_TOKEN', b'MPA_ADMIN_TOKEN', b'MPA_ADMIN_HTTP',
                                      b'AGENT_MEMORY_ADMIN_TOKEN', b'BASH_ENV', b'GIT_DIR',
                                      b'MPA_MANAGER_VERIFICATION'},
                    'unexpected inherited settings')
        finally:
            os.close(proc)
        require((self.state / 'daemon-launch.lock').is_file(), 'missing daemon launch lock')
        for path in (self.state, self.memory, self.state / 'channel.lock',
                     *((self.workspaces,) if projects else ())):
            fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW)
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
            except BlockingIOError:
                pass
            else:
                raise RuntimeError(f'expected active storage lease for {path.name}')
            finally:
                os.close(fd)
        return pid

    def console(self, *args):
        master, slave = pty.openpty()
        try:
            fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack('HHHH', 38, 132, 0, 0))
            proc = sp.Popen(['mpa-try', *args], stdin=slave, stdout=slave, stderr=slave,
                            **self.popen_options(self.env))
        except BaseException:
            os.close(master)
            raise
        finally:
            os.close(slave)
        output, quit_sent = bytearray(), False
        deadline = time.monotonic() + 14
        try:
            while True:
                left = deadline - time.monotonic()
                require(left > 0 and len(output) < 2_000_000, 'TUI timeout or excessive output')
                if not select.select([master], [], [], left)[0]:
                    raise RuntimeError('TUI did not paint or exit')
                try:
                    chunk = os.read(master, 65536)
                except OSError as exc:
                    if exc.errno == errno.EIO:
                        break
                    raise
                if not chunk:
                    break
                output.extend(chunk)
                if (not quit_sent and b'\x1b[?1049h' in output and
                        re.search('[\u4e00-\u9fff]', output.decode('utf-8', 'ignore'))):
                    os.write(master, b'\x03')  # Crossterm Ctrl+C in raw mode, no conversation.
                    quit_sent = True
            require(proc.wait(timeout=2) == 0 and quit_sent and b'\x1b[?1049l' in output,
                    'Chinese TUI did not restore the terminal normally')
            pref = self.private / '.config/mpa/language'
            require(pref.read_text().strip() == 'zh', 'private preference not saved')
        finally:
            os.close(master)
            if proc.poll() is None:
                proc.terminate()  # Only our own foreground process, never signal a daemon by name.
                proc.wait(timeout=3)

    def import_project(self):
        self.log('plain project preview, confirmation, immutable source')
        args = ('init', '--snapshot-store', self.project, self.source)
        preview = json.loads(self.run(*args))
        require(preview['paths'] == ['plain.txt'] and not preview['excluded'] and not preview['issues']
                and preview.get('digest') and self.project not in self.run('projects'),
                'snapshot preview did not describe the intended single file')
        received = json.loads(self.run(*args, '--confirm', preview['digest']))
        require(received['snapshot']['root'] == preview['root'] and self.project in self.run('projects'),
                'confirmed import missing or different from preview')
        self.run('-p', self.project, 'status')
        require(snapshot(self.source) == self.source_before, 'source changed during import')

    def paused(self, without_sdk=False):
        if without_sdk:
            # Normal startup must fail while the offline commands still work.
            parked = self.sdk.with_suffix('.parked')
            self.sdk.rename(parked)
            try:
                self.run('--version', reject=True)
                report = json.loads(self.run('--lang', 'zh', 'doctor', '--pause', timeout=25))
            finally:
                parked.rename(self.sdk)
        else:
            report = json.loads(self.run('doctor', '--pause', timeout=25))
        pause = report['maintenance']
        roots = dict(state=str(self.state), data=str(self.data), memory=str(self.memory))
        protected = {str(self.state), str(self.workspaces), str(self.memory)}
        require(all(report.get(k) == v == pause.get(k) for k, v in roots.items())
                and set(report['protected_roots']) == protected and len(report['protected_roots']) == 3
                and report['writable'] is False and pause['phase'] == 'paused'
                and pause['host_mode_off'] is False and self.project in pause['projects']
                and re.fullmatch('[0-9a-fA-F]{32}', pause['id']), 'unexpected maintenance receipt')
        require(not any((self.state / p).exists() for p in (*SOCKETS, 'daemon.pid')),
                'daemon still active after pause')
        require(json.loads(self.run('doctor', '--storage')) == report, 'offline receipt differs')
        return report

    def backup_and_restore(self, paused):
        self.log('offline backup, independent verification and isolated restore')
        bundle, restore = self.base / 'offline backup', self.base / 'restore'

        def doctor(*args):
            return json.loads(self.run('doctor', *args, timeout=30))

        backup = doctor('--backup', bundle)
        checksum = digest(bundle / 'manifest.json')
        require(backup['verified'] and backup['sha256'] == checksum
                and backup == doctor('--verify-backup', bundle, '--digest', checksum),
                'backup verification mismatch')
        restored = doctor('--restore', bundle, '--into', restore, '--digest', checksum)
        roots = ('state', 'data', 'memory')
        audit = restored['audit']
        require(restored == doctor('--restore-status', restore)
                and restored['phase'] == 'isolated' and restored['digest'] == checksum
                and restored['source'] == {k: paused[k] for k in roots}
                and restored['target'] == {k: str(restore / 'copy' / k) for k in roots}
                and audit['source_pause'] == paused['maintenance']['id'] and not audit['writable']
                and self.project in audit['projects'] and audit['checked_snapshots'],
                'restored copy or scope mismatch')
        require(doctor('--storage') == paused, 'restore changed original trial')

    def verify_plain(self):
        self.log('start, verify executable and locks, open Chinese console, normal exit')
        self.run('projects')
        first = self.check_daemon()
        require(str(self.memory) in self.run('memory', 'status'), 'memory override not honored')
        self.console('--lang', 'zh')
        require(self.check_daemon() == first, 'TUI changed the daemon')
        self.import_project()
        require(self.check_daemon(projects=True) == first, 'daemon was not reused')
        report = self.paused(without_sdk=True)
        self.backup_and_restore(report)
        self.log('check recovery switches across cold starts and preserved language')
        for index, value in enumerate(('off', '', '1', 'on', 'true')):
            if index:
                report = self.paused()
            self.log(f'cold start with MPA_CHAT_RECOVERY={value!r}')
            self.resume(report)
            self.env['MPA_CHAT_RECOVERY'] = value
            require(self.project in self.run('projects'), 'project missing after relaunch')
            second = self.check_daemon(projects=True)
            require(second != first, 'daemon did not restart')
            first = second
        self.console()
        require(self.check_daemon(projects=True) == first, 'second TUI changed the daemon')

    def resume(self, report):
        pause_id = report['maintenance']['id']
        wrong = ('1' if pause_id[0] != '1' else '2') + pause_id[1:]
        self.run('doctor', '--resume', wrong, reject=True)
        require(json.loads(self.run('doctor', '--storage')) == report, 'wrong ID changed pause')
        resumed = json.loads(self.run('doctor', '--resume', pause_id))
        require(resumed['writable'] is True and not resumed.get('maintenance')
                and not resumed.get('protected_roots') and not (self.state / 'admin.sock').exists(),
                'resume did not release offline')

    def verify_setup(self, fail_pty, team):
        # /proc/<pid>/exe inspection requires the same Landlock domain or
        # an ancestor domain. A single confined process owns the CLI
        # invocations and both daemon launches. This parent checks their peers.
        master, slave = pty.openpty()
        try:
            opts = self.popen_options(self.env)
            opts['pass_fds'] += (master, slave)
            cmd = ['/usr/bin/python3', '-I', '-B', self.root / 'trial_setup.py', str(master), str(slave)]
            child = sp.Popen(cmd, stdin=sp.PIPE, stdout=sp.PIPE, **opts)
        finally:
            os.close(master)
            os.close(slave)

        def setup(action='check', reject=False, selection=team):
            option = f' {selection}' if selection and action != 'launch' else ''
            child.stdin.write((action + option + '\n').encode())
            child.stdin.flush()
            require(select.select([child.stdout], [], [], 35)[0], 'setup runner timed out')
            reply = json.loads(child.stdout.readline())
            require(reply['status'] == int(reject), reply['error'] or f'unexpected {action} status')
            if reject:
                require(reply['error'], 'missing setup rejection diagnostic')
                return reply['error']
            return json.loads(reply['out'])

        with child:
            try:
                self.exercise_team(setup, fail_pty, team or 'pi')
            finally:
                child.stdin.close()
                try:
                    child.wait(timeout=5)
                except sp.TimeoutExpired:
                    child.kill()
                    raise
        require(child.returncode == 0, 'setup runner failed')

    def exercise_team(self, setup, fail_pty, selection):
        team = 'dsh' if self.fast_path else selection

        def experiments(proof):
            return (proof['fast_path'] is self.fast_path and
                    (proof.get('confirm_preview') is True if self.confirm_preview else 'confirm_preview' not in proof))

        self.log('reject existing state, verify read-only preflight')
        setup('apply', reject=True)
        (self.state / 'memory-config.json').rename(self.root / 'parked')
        if self.confirm_preview:
            expected_launcher = self.root / 'mpa-try.ready'
            canonical = expected_launcher.read_bytes()
            try:
                expected_launcher.write_bytes(canonical + b'\n')
                error = setup('apply', reject=True)
                require('matching trial launcher' in error, 'accepted mismatched preview launcher')
            finally:
                expected_launcher.write_bytes(canonical)
        if self.fast_path:
            pending = self.base / 'faststart.pending'
            write(pending, f'dsh-preview:{os.getpid()}' if self.confirm_preview else str(os.getpid()))
            self.run('projects', reject=True, diagnostic=b'mpa-try:')
            setup('apply', reject=True)
            if self.confirm_preview:
                with pending.open() as marker:
                    fcntl.flock(marker, fcntl.LOCK_EX)
                    for text in (f'dsh-preview:{os.getpid()+1}', f'unknown:{os.getpid()}'):
                        pending.write_text(text)
                        self.run('projects', reject=True, diagnostic=b'mpa-try:')
            require(not any(self.state.iterdir()), 'stale pending marker started the trial')
            pending.unlink()
        before = snapshot(self.home)
        pre = setup()
        expected = [dict(harness='dsh', model='deepseek-official/deepseek-v4-flash', effort='high')]
        if team == 'pi':
            expected.append(dict(harness='pi', model='zai-coding-cn/glm-5.3-flash', effort='low'))
        require(pre['state'] == 'pristine' and pre['team'] == team and pre['profiles'] == expected
                and experiments(pre),
                'wrong preflight team')
        require(snapshot(self.home) == before, 'preflight changed HOME')
        if fail_pty:
            self.log('interrupt console creation after staffing and verify automatic pause')
            error = setup('fail-pty', reject=True)
            report = json.loads(self.run('doctor', '--storage'))
            if self.fast_path:
                require((self.base / 'faststart.pending').is_file(),
                        'provisional choice vanished before terminal setup completed')
                pattern = r'dsh-preview:[1-9][0-9]*' if self.confirm_preview else r'[1-9][0-9]*'
                require(re.fullmatch(pattern, pending.read_text()), 'unexpected provisional choice')
            require(f'OSError errno={errno.EMFILE}' in error and (self.base / 'setup-failed').is_file()
                    and not (self.base / 'faststart.json').exists() and report['writable'] is False
                    and report['maintenance']['phase'] == 'paused' and 'studio' in report['maintenance']['projects']
                    and not any((self.state / p).exists() for p in (*SOCKETS, 'daemon.pid')),
                    'incomplete setup was not safely paused')
            self.run('projects', reject=True, diagnostic=b'mpa-try:')
            setup('apply', reject=True)
            require(json.loads(self.run('doctor', '--storage')) == report, 'incomplete setup reopened')
            return
        self.log(f'new studio, scoped manager and two {team} seats with --team {selection}')

        def runtime(receipt):
            # Landlock may block /proc/<pid>/environ in the setup child.
            # check_daemon() always verifies it from the parent.
            observed = receipt.pop('runtime_fast_path')
            require(observed is None or observed is self.fast_path, 'misreported live switches')
            if self.confirm_preview:
                require(receipt.pop('runtime_confirm_preview') is observed, 'misreported live preview switch')

        proof = setup('create')
        runtime(proof)
        require(proof.pop('state') == 'configured' and proof['project'] == 'studio' and proof['team'] == team
                and proof['format'] == (3 if self.confirm_preview else 2) and experiments(proof),
                'wrong project or team')
        proof.pop('elapsed')
        self.project = proof['project']
        first = self.check_daemon(projects=True)

        def verified(receipt):
            runtime(receipt)
            require(receipt.pop('state') == 'verified', 'unexpected setup state')
            receipt.pop('elapsed')
            require(receipt == proof, 'initial setup receipt changed')

        self.log('repeat setup without replacing roles or restarting')
        verified(setup('apply'))
        verified(setup())
        saved = self.base / 'faststart.json'
        require(json.loads(saved.read_text()) == proof, 'setup did not persist team')
        if not self.fast_path:
            # Both old formats (before and after --team) were always off.
            proof['format'] = 1
            legacy = dict(proof)
            legacy.pop('fast_path')
            if team == 'pi':
                legacy.pop('team')
            saved.write_text(json.dumps(legacy))
        original = saved.read_bytes()
        for action in ('check', 'apply'):
            for other in ('pi', 'dsh', 'dsh-fast', 'dsh-preview'):
                if other == selection:
                    continue
                error = setup(action, reject=True, selection=other)
                reason = 'cannot change team' if 'pi' in (other, selection) else 'cannot change experiment'
                require(reason in error, 'selection switch did not reject at receipt')
        verified(setup())
        require(saved.read_bytes() == original, 'verification changed the receipt')
        # Verify setup rejects corrupt selections while its peer is still
        # reachable. After pause and resume, the launcher must reject them too.
        stored = json.loads(original)
        invalid = [dict(stored, confirm_preview=not self.confirm_preview)]
        if self.fast_path:
            invalid.extend(dict(stored, **change) for change in (
                {'fast_path': 1}, {'fast_path': 'on'}, {'fast_path': None}, {'format': 1}, {'team': 'pi'}))
        if self.confirm_preview:
            invalid.extend(dict(stored, confirm_preview=value) for value in (1, 'true', None))
            invalid.extend((dict(stored, format=2), dict(stored, fast_path=False),
                            {k: v for k, v in stored.items() if k != 'confirm_preview'}))
        else:
            invalid.extend((dict(stored, format=3), dict(stored, confirm_preview=False)))
        malformed = [json.dumps(item) for item in invalid]
        if self.confirm_preview:
            malformed.append('{"confirm_preview":false,' + original.decode()[1:])
        try:
            for body in malformed:
                saved.write_text(body)
                setup('apply', reject=True)
                require(saved.read_text() == body, 'setup rewrote a malformed receipt')
        finally:
            saved.write_bytes(original)
        require(self.check_daemon(projects=True) == first, 'unexpected daemon restart')
        self.console()
        self.log('pause, reject setup, cold restart and verify project and identities')
        report = self.paused()
        setup('apply', reject=True)
        try:
            saved.write_text(malformed[0])
            require(json.loads(self.run('doctor', '--storage')) == report, 'maintenance mutation')
        finally:
            saved.write_bytes(original)
        self.resume(report)
        self.log('reject malformed experiment settings before cold launch')
        try:
            for body in malformed:
                saved.write_text(body)
                self.run('projects', reject=True, diagnostic=b'mpa-try:')
                require(not (self.state / 'admin.sock').exists(), 'invalid receipt started daemon')
            saved.write_bytes(original)
            saved.chmod(0o644)
            self.run('projects', reject=True, diagnostic=b'mpa-try:')
        finally:
            saved.chmod(0o600)
            saved.write_bytes(original)
        setup('launch')
        require(self.check_daemon(projects=True) != first, 'daemon did not restart')
        verified(setup())
        self.console()
        self.log('dismiss disposable manager, verify setup will not restore it')

        def director(action, **fields):
            return json.loads(self.run('--no-auto-launch', '--json', 'director',
                                       json.dumps(dict(action=action, **fields)),
                                       exe=self.bin / 'mpa_project', env=self.clean))

        revoked = director('dismiss', epoch=1)
        require(revoked['epoch'] == 2 and revoked['agent'] is None, 'dismissal failed')
        setup('apply', reject=True)
        require(director('manager') == revoked, 'setup changed scope or restored manager')

    def verify(self, scenario):
        configure = scenario != 'plain'
        team = {'interrupted-fast': 'dsh-fast', 'interrupted-preview': 'dsh-preview'}.get(
            scenario, scenario if scenario.startswith('dsh') else None)
        self.fast_path = team in ('dsh-fast', 'dsh-preview')
        self.confirm_preview = team == 'dsh-preview'
        interrupted = scenario.startswith('interrupted')
        self.prepare(discover=configure)
        self.install(discover=configure)
        if not configure:
            self.check_inputs()
        installation = snapshot(self.base / 'release')
        if configure:
            self.verify_setup(fail_pty=interrupted, team=team)
        else:
            self.verify_plain()
        if not interrupted:
            self.paused()
        require(snapshot(self.source) == self.source_before, 'source was modified')
        require(snapshot(self.base / 'release') == installation, 'installed release changed')
        require(snapshot(self.home, (self.base,)) == self.daily and not (self.root / 'wrong-bin').exists(),
                'default state or default executable used')
        require(not any(self.cwd.iterdir()), 'working directory was modified')
        self.log('PASS, default fixtures unchanged, trial paused')

    def cleanup_on_failure(self):
        if (self.state / 'admin.sock').is_socket():
            try:
                self.check_daemon()
                self.run('doctor', '--pause', exe=self.bin / 'mpa', env=self.clean, timeout=25)
                print('Isolated trial paused after failure.', file=sys.stderr)
            except Exception:
                print('Trial shutdown unconfirmed. Inspect its private state before removal.', file=sys.stderr)


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument('--release', required=True, type=Path)
    args = parser.parse_args()
    require(sys.flags.isolated and os.geteuid() == os.getuid(), 'use python3 -I as installation owner')
    os.umask(0o077)
    os.environ.clear()
    release = args.release.resolve(strict=True)
    require(release.is_dir() and release.parent.name == 'target', 'pass a reviewed build under target')
    for name in BINS:
        file = release / name
        require(not file.is_symlink() and file.is_file() and os.access(file, os.X_OK),
                f'missing regular executable {name}')
    require(not (release / 'runtime').is_symlink(), 'runtime cannot be a symlink')
    for scenario in ('plain', 'configured', 'interrupted', 'dsh', 'dsh-fast', 'interrupted-fast',
                     'dsh-preview', 'interrupted-preview'):
        root = Path(tempfile.mkdtemp(prefix='mpa-trial-', dir='/tmp'))
        trial = Trial(root, release)
        try:
            trial.log(f'{scenario} trial')
            trial.verify(scenario)
        except BaseException:
            print('Stopped at', trial.stage, 'retaining', root, file=sys.stderr)
            trial.cleanup_on_failure()
            raise
        finally:
            os.close(trial.fence)
        shutil.rmtree(root)


if __name__ == '__main__':
    main()
