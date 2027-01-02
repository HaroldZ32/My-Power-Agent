#!/usr/bin/python3 -I
"""Linux, per-user fresh installation. Run with /usr/bin/python3 -I.

Pass --release /path/to/release for a read-only preflight. Add --install to
publish. This runs the supplied release's offline installer, so use a trusted
build. Neither the launcher nor the installer needs tokens on the command line.
"""
import argparse
import ctypes
import hashlib
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import sys
import tempfile


BINS = ("mpa", "agent-channel", "agent-memory-tui", "mpa_project", "mpa_agent")
PLUGINS = Path("share/my-power-agent/plugins")
ASSETS = (
    "agy/hooks.json", "agy/mcp_config.json", "agy/mpa-hook.mjs", "agy/plugin.json",
    "codex/.codex-plugin/plugin.json", "codex/.mcp.json", "codex/config.toml.example",
    "codex/hooks.json", "codex/hooks/mpa-hook.mjs", "dsh/captain.patch.yml",
    "dsh/cordis.patch.yml", "dsh/guard-plugin.mjs", "dsh/member.patch.yml",
    "dsh/subagent.patch.yml", "pi/extensions/agent-channel.js", "pi/host.mjs",
    "pi/mcp.json", "pi/package.json",
)
RUNTIME = Path("home/.local/share/my-power-agent/tools/base")
SDK = Path("node_modules/@earendil-works/pi-coding-agent/dist/index.js")


def require(condition, reason):
    if not condition:
        raise RuntimeError(reason)


def absolute(value):
    text = os.fspath(value)
    require(text.startswith("/") and ":" not in text and
            all(32 <= ord(c) != 127 for c in text), "expected an absolute, single-line path")
    return Path(text)


def real(value):
    return absolute(absolute(value).resolve(strict=True))


def trusted_file(path, *, executable=False):
    info = path.lstat()
    require(stat.S_ISREG(info.st_mode) and info.st_size and info.st_uid in (0, os.geteuid())
            and not info.st_mode & (stat.S_IWOTH | stat.S_ISUID | stat.S_ISGID)
            and os.access(path, os.R_OK | (os.X_OK if executable else 0)),
            f"unsafe or unavailable file: {path}")
    return path


def digest(path):
    with trusted_file(path).open("rb") as stream:
        result = hashlib.sha256()
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            result.update(block)
        return result.hexdigest()


def vacant(path):
    require(not os.path.lexists(path), f"already exists, refusing to overwrite: {path}")


def fresh_destination(home):
    require(home != Path("/") and home.is_dir() and home.stat().st_uid == os.geteuid(),
            "--home must name an existing home owned by the invoking user")
    base = home / ".mpa-try"
    entry = home / ".local/bin/mpa-try"
    vacant(base)
    vacant(entry)
    require(len(os.fsencode(base / "state/channel.sock")) < 108, "Unix socket path too long")
    for directory in (home, home / ".local", entry.parent):
        if os.path.lexists(directory):
            st = directory.lstat()
            require(stat.S_ISDIR(st.st_mode) and st.st_uid == os.geteuid()
                    and not st.st_mode & stat.S_IWOTH, f"unsafe directory: {directory}")
    for directory in os.environ.get("PATH", "").split(":"):
        other = Path(directory or ".") / "mpa-try"
        try:
            st = other.lstat()
        except (FileNotFoundError, NotADirectoryError, PermissionError):
            # An unsearchable PATH component cannot shadow the launcher.
            # The actual destination is checked independently above.
            continue
        require(not stat.S_ISLNK(st.st_mode)
                and not (stat.S_ISREG(st.st_mode) and os.access(other, os.X_OK)),
                "mpa-try already on PATH")
    return base, entry


def selected(explicit, *keys, default=None):
    if explicit is not None:
        return absolute(explicit)
    for key in keys:
        value = os.environ.get(key)
        if value:
            return absolute(value)
    return default


def tool(name, explicit, dirs):
    override = selected(explicit, f"MPA_TRY_{name.upper()}_BIN", f"MPA_{name.upper()}_BIN")
    if override is not None:
        return trusted_file(real(override), executable=True)
    for directory in dirs:
        path = directory / name
        if path.is_file() and os.access(path, os.X_OK):
            return trusted_file(real(path), executable=True)
    raise RuntimeError(f"missing {name}, specify --{name}-bin")


def pi_sdk(explicit, pi, source):
    choice = selected(explicit, "MPA_TRY_PI_SDK_PATH", "MPA_PI_SDK_PATH",
                      "PI_CODING_AGENT_SDK_PATH", "PI_PACKAGE_DIR")
    if choice is not None:
        entry = choice / "dist/index.js" if choice.is_dir() else choice
        require(entry.suffix == ".js", "expected Pi SDK package directory or .js entry")
        return trusted_file(real(entry))
    # Pi's standalone launcher uses install/current-version. Only read this
    # short, non-secret release selector, never login files or session data.
    for root in dict.fromkeys([pi.parent.parent, source]):
        selector = root / "install/current-version"
        if selector.is_file():
            require(trusted_file(selector).stat().st_size <= 128, "invalid Pi release selector")
            version = selector.read_text(encoding="ascii").strip()
            require(re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9._+-]*", version), "invalid Pi version")
            return trusted_file(real(root / "install/releases" / version / SDK))
    for root in [*tuple(pi.parents)[:8], source, pi.parent.parent / "lib"]:
        if (root / SDK).is_file():
            return trusted_file(real(root / SDK))
    raise RuntimeError("Pi SDK missing, specify --pi-sdk-path")


def login_dir(path, filename):
    source = real(path)
    require(source.is_dir() and source.stat().st_uid == os.geteuid(),
            "expected an owned login directory")
    # lstat and access only. Never read or stage either login file.
    file = source / filename
    st = file.lstat()
    require(stat.S_ISREG(st.st_mode) and st.st_size > 0 and st.st_uid == os.geteuid()
            and not st.st_mode & 0o077 and os.access(file, os.R_OK),
            f"expected private readable file login: {filename}")
    return source


def resolve_clients(args, home, release, base):
    dsh_home = login_dir(selected(args.dsh_source_home, "MPA_TRY_DSH_SOURCE_HOME",
                                 "MPA_DSH_SOURCE_HOME", "DSH_HOME", default=home / ".dsh"),
                         ".credentials.yaml")
    pi_home = login_dir(selected(args.pi_source_agent_dir, "MPA_TRY_PI_SOURCE_AGENT_DIR",
                                "MPA_PI_SOURCE_AGENT_DIR", "PI_CODING_AGENT_DIR",
                                default=home / ".pi/agent"), "auth.json")
    # Never search a project directory or arbitrary inherited PATH entries.
    dirs = [home / ".local/bin", dsh_home / "bin", pi_home / "bin", home / ".npm-global/bin"]
    nvm = home / ".nvm/versions/node"
    if nvm.is_dir():
        versions = [d for d in nvm.iterdir() if re.fullmatch(r"v?\d+\.\d+\.\d+", d.name)]
        dirs += [d / "bin" for d in sorted(versions, reverse=True,
                  key=lambda d: tuple(map(int, d.name.lstrip("v").split("."))))]
    dirs += [Path("/usr/local/bin"), Path("/usr/bin"), Path("/bin")]
    dsh = tool("dsh", args.dsh_bin, dirs)
    pi = tool("pi", args.pi_bin, dirs)
    node = tool("node", args.node_bin, [*dirs, release / "runtime/bin"])
    if node == release / "runtime/bin/node":
        node = base / RUNTIME / "bin/node"
    sdk = pi_sdk(args.pi_sdk_path, pi, pi_home)
    require(sdk.suffix == ".js", "expected a Pi SDK JavaScript entry")
    return dsh, pi, node, sdk, dsh_home, pi_home


def verify_release(release, home):
    require(release.is_dir() and release != home / ".local/bin", "expected a reviewed release")
    hashes = {name: digest(trusted_file(release / name, executable=True)) for name in BINS}
    runtime = release / "runtime"
    if os.path.lexists(runtime):
        require(stat.S_ISDIR(runtime.lstat().st_mode), "runtime must be an ordinary directory")
        for name in ("bin/git", "bin/node", "ca-certificates.crt"):
            trusted_file(runtime / name, executable=name.startswith("bin/"))
        for name in ("licenses", "templates"):
            require((runtime / name).is_dir(), f"missing runtime/{name}")
        for path in runtime.rglob("*"):
            st = path.lstat()
            require(stat.S_ISDIR(st.st_mode) or stat.S_ISREG(st.st_mode),
                    "unexpected link or special file in runtime")
    return hashes


def publish(source, dest):
    # A concurrent installer may have created even an empty destination.
    # RENAME_NOREPLACE is atomic, unlike check-then-rename.
    at_fdcwd, rename_noreplace = -100, 1
    rename = ctypes.CDLL(None, use_errno=True).renameat2
    rename.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_uint]
    rename.restype = ctypes.c_int
    if rename(at_fdcwd, os.fsencode(source), at_fdcwd, os.fsencode(dest), rename_noreplace):
        error = ctypes.get_errno()
        raise OSError(error, os.strerror(error), str(dest))


def install(release, launcher, hashes, clients, base, entry):
    stage = Path(tempfile.mkdtemp(prefix=".mpa-try-stage-", dir=base.parent))
    try:
        home = stage / "home"
        for name in ("state", "data", "memory", "run", "tmp", "tool-bin", "home/.config",
                     "home/.cache", "home/.local/share", "home/.local/state"):
            (stage / name).mkdir(mode=0o700, parents=True)
        env = dict(PATH="/usr/bin:/bin", HOME=str(home), TMPDIR=str(stage / "tmp"),
                   XDG_CONFIG_HOME=str(home / ".config"), XDG_CACHE_HOME=str(home / ".cache"),
                   XDG_RUNTIME_DIR=str(stage / "run"), XDG_DATA_HOME=str(home / ".local/share"),
                   XDG_STATE_HOME=str(home / ".local/state"), AGENT_CHANNEL_STATE_DIR=str(stage / "state"),
                   MPA_DATA_DIR=str(stage / "data"), AGENT_MEMORY_DIR=str(stage / "memory"))
        target = stage / "release"
        subprocess.run([release / "mpa", "install", "--no-restart", "--harnesses", "none",
                        "--prefix", target], cwd=home, env=env, stdin=subprocess.DEVNULL,
                       stdout=subprocess.DEVNULL, check=True, timeout=60)
        for name, expected in hashes.items():
            binary = trusted_file(target / "bin" / name, executable=True)
            require(digest(binary) == expected, f"installed binary mismatch: {name}")
        for name in ASSETS:
            require(digest(target / PLUGINS / name) == digest(home / ".local" / PLUGINS / name),
                    f"installed plugin mismatch: {name}")
        if (release / "runtime").is_dir():
            for name in ("bin/git", "bin/node", "ca-certificates.crt"):
                require(digest(release / "runtime" / name) == digest(stage / RUNTIME / name),
                        f"installed runtime mismatch: {name}")
        for name in ("state", "data", "memory"):
            require(not any((stage / name).iterdir()), "installer initialized trial storage")
        for name in (".dsh", ".pi", ".codex", ".gemini", ".local/bin/mpa"):
            vacant(home / name)
        for name, path in zip(("dsh", "pi", "node"), clients[:3]):
            link = stage / "tool-bin" / name
            link.symlink_to(Path("..") / path.relative_to(base) if path.is_relative_to(base) else path)
            trusted_file(real(link), executable=True)
        with (stage / "toolchain").open("x", encoding="utf-8") as out:
            for path in clients:
                print(path, file=out)
        wrapper = stage / "mpa-try"
        with wrapper.open("xb") as out:
            out.write(launcher.read_bytes())
        wrapper.chmod(0o700)
        require(digest(wrapper) == digest(launcher), "launcher mismatch")
        for directory in (entry.parent.parent, entry.parent):
            if not os.path.lexists(directory):
                directory.mkdir(mode=0o700)
        fresh_destination(base.parent)
        identity = stage.lstat()
        publish(stage, base)
        try:
            entry.symlink_to(base / "mpa-try")
        except OSError:
            # A concurrent install, an inaccessible bin directory or a full
            # disk can prevent publication of the link. Put only our own
            # untouched installation back, never remove a competing entry.
            if (os.path.samestat(identity, base.lstat())
                    and all(not any((base / root).iterdir()) for root in ("state", "data", "memory"))):
                publish(base, stage)
            raise
        require(real(entry) == base / "mpa-try", "entry verification failed")
    except BaseException:
        print("Stopped without deleting files. Inspect", stage if stage.exists() else base, file=sys.stderr)
        raise


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--release", required=True, help="absolute directory containing all five binaries")
    parser.add_argument("--launcher", default=Path(__file__).absolute().with_name("mpa-try.ready"),
                        help="absolute path to the trusted launcher from this release")
    parser.add_argument("--home", default=os.environ.get("HOME"))
    for arg in ("dsh-bin", "pi-bin", "node-bin", "pi-sdk-path", "dsh-source-home", "pi-source-agent-dir"):
        parser.add_argument("--" + arg)
    parser.add_argument("--install", action="store_true", help="publish a new installation")
    args = parser.parse_args()
    require(sys.platform == "linux" and sys.flags.isolated and os.geteuid() == os.getuid(),
            "run /usr/bin/python3 -I trial-stage.py as the intended Linux user")
    require(args.home, "missing HOME, specify --home")
    os.umask(0o077)
    require(hasattr(ctypes.CDLL(None), "renameat2"), "Linux renameat2 required for safe publication")
    home = real(args.home)
    require(home == absolute(args.home), "use the canonical absolute HOME for both scripts")
    base, entry = fresh_destination(home)
    release = real(args.release)
    hashes = verify_release(release, home)
    launcher = trusted_file(absolute(args.launcher))
    require(launcher.read_bytes().startswith(b"#!/bin/bash -p\n"), "expected a hardened Bash launcher")
    clients = resolve_clients(args, home, release, base)
    if args.install:
        install(release, launcher, hashes, clients, base, entry)
    print(json.dumps(dict(installed=args.install, entry=str(entry), root=str(base),
                          on_path=str(entry.parent) in os.environ.get("PATH", "").split(":"),
                          binaries=hashes, plugins=len(ASSETS), checked_tools=["pi", "dsh", "node", "Pi SDK"],
                          tool_paths=dict(zip(("dsh", "pi", "node", "pi_sdk"), map(str, clients[:4]))))))
    if str(entry.parent) not in os.environ.get("PATH", "").split(":"):
        print("To use this command in the current shell, add the user .local/bin directory to PATH.",
              file=sys.stderr)


if __name__ == "__main__":
    try:
        main()
    except (RuntimeError, OSError, UnicodeError, subprocess.SubprocessError) as error:
        sys.exit(f"trial-stage: {error}")
