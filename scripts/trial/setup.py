#!/usr/bin/python3 -I
"""Set up an empty, private mpa-try immediately after trial-stage.py --install.

Without --apply, either preflight a pristine installation or verify an existing
receipt on the running daemon. Repetition never reconfigures a changed office.
Run before anyone else starts the private installation. No model prompts.
"""
import argparse
import errno
import fcntl
import json
import os
from pathlib import Path
import pty
import secrets
import select
import socket
import stat
import struct
import subprocess
import sys
import termios
import time

PROJECT = "studio"
WORKER = dict(profile_id="studio-pi", revision=1)
OFFICE = dict(profile_id="studio-dsh", revision=1)
PI = dict(harness="pi", model="zai-coding-cn/glm-5.3-flash", effort="low")
DSH = dict(harness="dsh", model="deepseek-official/deepseek-v4-flash", effort="high")
TEAMS = {
    "pi": (WORKER, "Pi · 项目团队", PI),
    "dsh": (OFFICE, "DSH · 秘书、总经理和项目团队", DSH),
}
LABEL = "mpa-try configuration"
CLOCK = time.monotonic()


def check(ok, what):
    if not ok:
        raise RuntimeError(what)


def receipt_fields(pairs):
    fields = dict(pairs)
    check(len(fields) == len(pairs), "duplicate receipt field")
    return fields


def key():
    return secrets.token_hex(16)


def verify_path(p, mode=None, kind=stat.S_ISDIR):
    info = p.lstat()
    check(kind(info.st_mode) and p.resolve(strict=True) == p and info.st_uid == os.getuid()
          and (mode is None or stat.S_IMODE(info.st_mode) == mode), "invalid " + p.name)


class Office:
    def __init__(self, home, team):
        check(home.is_absolute() and home != Path("/") and home == home.resolve(strict=True),
              "--home must be a canonical absolute path")
        self.fast_path = team in ("dsh-fast", "dsh-preview")
        self.confirm_preview = team == "dsh-preview"
        self.runtime_checked = False
        if self.fast_path:
            team = "dsh"
        self.team = team
        self.worker, _, model = TEAMS[team]
        self.seat = {**model, **self.worker}
        self.profiles = [(OFFICE, "DSH · 秘书及总经理", DSH)] if team == "pi" else []
        self.profiles.append(TEAMS[team])
        self.base = base = home / ".mpa-try"
        self.entry = base / "mpa-try"
        self.source = base / PROJECT
        self.state = base / "state"
        self.socket = self.state / "admin.sock"
        self.bin = base / "release/bin"
        self.receipt = base / "faststart.json"
        self.pending = base / "faststart.pending"
        self.cwd = base / "home"
        self.language = self.cwd / ".config/mpa/language"
        self.env = dict(HOME=str(self.cwd), AGENT_CHANNEL_STATE_DIR=str(self.state),
                        AGENT_CHANNEL_BIN=str(self.bin / "agent-channel"), MPA_DATA_DIR=str(base / "data"),
                        AGENT_MEMORY_DIR=str(base / "memory"), TMPDIR=str(base / "tmp"),
                        PATH="/usr/bin:/bin", LANG="C.UTF-8", TERM="xterm-256color")
        verify_path(home)
        for d in (base, self.cwd, self.state, base / "data", base / "memory", base / "tmp", base / "run"):
            verify_path(d, 0o700)
        verify_path(self.entry, 0o700, stat.S_ISREG)
        verify_path(base / "toolchain", 0o600, stat.S_ISREG)
        for name in ("mpa", "mpa_project", "mpa_agent", "agent-channel", "agent-memory-tui"):
            verify_path(self.bin / name, kind=stat.S_ISREG)
        published = home / ".local/bin/mpa-try"
        check(published.is_symlink() and published.resolve(strict=True) == self.entry,
              "launcher does not belong to this installation")
        self.pid = None

    @property
    def experiments(self):
        flags = dict(fast_path=self.fast_path)
        if self.confirm_preview:
            flags["confirm_preview"] = True
        return flags

    def peer(self):
        verify_path(self.socket, kind=stat.S_ISSOCK)
        verify_path(self.state / "daemon.pid", kind=stat.S_ISREG)
        with socket.socket(socket.AF_UNIX) as channel:
            channel.settimeout(2)
            channel.connect(str(self.socket))
            pid, uid, _ = struct.unpack("3i", channel.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
        check(uid == os.getuid() and pid == int((self.state / "daemon.pid").read_text())
              and Path(f"/proc/{pid}/exe").samefile(self.bin / "agent-channel")
              and self.pid in (None, pid), "wrong trial daemon or daemon changed")
        self.pid = pid

    def runtime(self):
        # A live daemon ignores the environment of later clients. Inspect
        # only our authenticated peer and never print its environment.
        self.peer()
        proc = os.open(f"/proc/{self.pid}", os.O_DIRECTORY | os.O_PATH)
        try:
            check(os.path.samestat(os.stat("exe", dir_fd=proc), (self.bin / "agent-channel").stat()),
                  "trial daemon changed")
            try:
                fd = os.open("environ", os.O_RDONLY, dir_fd=proc)
            except PermissionError:
                # A restricted /proc cannot attest runtime flags.
                self.runtime_checked = False
                return
            with os.fdopen(fd, "rb") as stream:
                items = stream.read().split(b"\0")
            for key, enabled in ((b"MPA_MEMBER_SUBMIT_ONCE", self.fast_path),
                                 (b"MPA_SINGLE_REVIEW", self.fast_path),
                                 (b"MPA_CONFIRM_PREVIEW", self.confirm_preview)):
                values = [item[len(key)+1:] for item in items if item.startswith(key + b"=")]
                check(values == [b"on"] if enabled else values in ([], [b"off"]),
                      "running trial daemon has different experiment settings")
            self.runtime_checked = True
        finally:
            os.close(proc)

    def cmd(self, binary, *args, structured=True):
        if self.pid is not None:
            self.peer()
        elif binary != self.entry:
            raise RuntimeError("launch through mpa-try first")
        done = subprocess.run([binary, *args], cwd=self.cwd, env=self.env, stdin=subprocess.DEVNULL,
                              capture_output=True, timeout=15)
        check(not done.returncode, f"{binary.name} command failed with status {done.returncode}")
        return json.loads(done.stdout) if structured else None

    def models(self, action="list", **params):
        return self.cmd(self.entry, "models", json.dumps(dict(action=action, **params)))

    def local(self, program, *args):
        return self.cmd(self.bin / program, "--no-auto-launch", "--admin-socket", self.socket,
                        "--state-dir", self.state, "--json", *args)

    def ask(self, area, action, **params):
        extra = ["--name", PROJECT] if area == "work" else []
        return self.local("mpa_project", area, *extra, json.dumps(dict(action=action, **params)))

    def read_board(self):
        return self.ask("work", "list")

    def require_new(self):
        for d in (self.state, self.base / "data", self.base / "memory"):
            check(not any(d.iterdir()), "expected a never-started installation")
        for p in (self.source, self.receipt, self.pending, self.language, self.base / "setup-failed"):
            check(not os.path.lexists(p), "reserved path already exists")
        if self.fast_path:
            check(self.entry.read_bytes() == Path(__file__).with_name("mpa-try.ready").read_bytes(),
                  "DSH experiments need the matching trial launcher")

    def stop_incomplete(self):
        # Never call this when verifying an existing workspace. Refuse to
        # stop a different process even if the socket was replaced.
        try:
            (self.base / "setup-failed").touch(mode=0o600, exist_ok=False)
        except OSError:
            print("Could not mark incomplete setup. Do not reopen the trial.", file=sys.stderr)
        if self.pid is None and not os.path.lexists(self.socket):
            return
        try:
            self.peer()
            stopped = subprocess.run([self.entry, "doctor", "--pause"], cwd=self.cwd,
                                     env=self.env, stdin=subprocess.DEVNULL,
                                     capture_output=True, timeout=30, check=True)
            report = json.loads(stopped.stdout)
            check(report["maintenance"]["phase"] == "paused"
                  and report["state"] == str(self.state) and report["writable"] is False,
                  "incomplete pause")
        except (OSError, RuntimeError, ValueError, KeyError, TypeError, subprocess.SubprocessError):
            print("Pause unconfirmed. Check the trial identity and run mpa-try doctor --pause.",
                  file=sys.stderr)
        else:
            print("Incomplete trial paused. Keep its files for recovery.", file=sys.stderr)

    def create(self):
        if not self.fast_path:
            return self.configure()
        # Only the setup process can use this provisional choice. A crash
        # leaves an unlocked file that blocks normal launch until inspection.
        with self.pending.open("x", encoding="ascii") as marker:
            fcntl.flock(marker, fcntl.LOCK_EX)
            marker.write(f"dsh-preview:{os.getpid()}" if self.confirm_preview else str(os.getpid()))
            marker.flush()
            os.fsync(marker.fileno())
            self.sync_directory()
            # configure returns only after the console and identity checks
            # and the fsynced final receipt. Persist its directory entry
            # before allowing any ordinary client to open the office.
            proof = self.configure()
            self.sync_directory()
            self.pending.unlink()
            self.sync_directory()
            return proof

    def sync_directory(self):
        fd = os.open(self.base, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
        try:
            os.fsync(fd)
        finally:
            os.close(fd)

    def configure(self):
        global LABEL
        LABEL = "fresh daemon"
        empty = self.models()
        self.runtime()
        check(empty["version"] == 0 and not empty["profiles"] and not empty["defaults"]
              and not self.local("mpa_project", "list")["projects"]
              and not self.local("mpa_agent", "list")["agents"], "expected empty catalog and roster")
        office = self.ask("director", "manager")
        check(office["epoch"] == 0 and office["agent"] is None, "office already occupied")
        uid = self.create_empty_project()
        self.configure_models(empty["version"], uid)
        proof = self.form_team(uid)
        LABEL = "individual direct chats"
        self.chat_profiles(proof, bind=True)
        LABEL = "Chinese console"
        self.console()
        LABEL = "initial verification"
        self.verify(proof, initial=True)
        # Only a fully verified office gets a receipt. Never recover a partial
        # configuration by guessing which existing identities to reuse.
        with self.receipt.open("x", encoding="utf-8") as fh:
            json.dump(proof, fh)
            fh.flush()
            os.fsync(fh.fileno())
        return proof

    def create_empty_project(self):
        global LABEL
        LABEL = "empty project"
        self.source.mkdir(mode=0o700)
        args = ["init", "--snapshot-store", PROJECT, self.source]
        preview = self.cmd(self.entry, *args)
        check(preview["digest"] and preview["paths"] == [] and not preview["excluded"]
              and not preview["issues"] and not any(self.source.iterdir()), "expected empty import")
        result = self.cmd(self.entry, *args, "--confirm", preview["digest"], "--request-id", key())
        board = self.read_board()
        check(board["enabled"] and board["instance"] and not board["seats"] and not board["orders"]
              and board["project_version"]["revision"] == 1 and result["snapshot"]["root"] == preview["root"],
              "unexpected initial snapshot")
        return board["instance"]

    def configure_models(self, version, uid):
        global LABEL
        LABEL = "model profiles and project defaults"
        for binding, name, profile in self.profiles:
            result = self.models("create", request_id=key(), version=version, profile_id=binding["profile_id"],
                                 name=name, **profile)
            check(result["revision"] == 1, "initial revision mismatch")
            version = result["version"]
        for role in ("leader", "member"):
            result = self.models("default.set", request_id=key(), version=version, project=PROJECT,
                                 expected_instance=uid, role=role, harness=self.team, **self.worker)
            version = result["version"]
        LABEL = "service model bindings"
        services = self.models("service.list")
        check(not any(services["seats"].values()), "unexpected service configuration")
        for role in ("secretary", "manager"):
            change = dict(version=services["version"], changes=[dict(agent=role, **OFFICE)])
            preview = self.models("service.preview", **change)
            self.models("service.apply", request_id=key(), preview=preview["preview"], **change)
            services = self.models("service.list")
            check(services["seats"][role] == {**DSH, **OFFICE}, "service seat mismatch")

    def form_team(self, uid):
        global LABEL
        LABEL = f"{self.team} project team"
        self.cmd(self.entry, "-p", PROJECT, "init", self.team, structured=False)
        board = self.read_board()
        seats = board["seats"]
        check(len(seats) == 2 and board["leader"] in seats and board["instance"] == uid
              and all(s == self.seat for s in seats.values()), "team mismatch")
        LABEL = "manager restricted to studio"
        manager = str(secrets.randbits(46) + 100000)
        person = self.local("mpa_agent", "spawn", "--id", manager, "--name", "Mara")
        check(person["agent"]["id"] == manager, "manager identity mismatch")
        check(self.read_board()["instance"] == uid, "instance changed during setup")
        changed = self.ask("director", "appoint", epoch=0, agent=manager, projects=[PROJECT], level=2, watch=False)
        check(changed["policy"] == dict(level=2, projects={PROJECT: uid}, watch=False),
              "unexpected appointment scope")
        return dict(format=3 if self.confirm_preview else 2, project=PROJECT, team=self.team, **self.experiments,
                    instance=uid, manager=manager,
                    leader=board["leader"], member=next(x for x in seats if x != board["leader"]))

    def chat_profiles(self, proof, bind=False):
        people = self.ask("secretary", "personal.contacts")["contacts"]
        addresses = {p["address"]["id"]: p["address"] for p in people if p["address"]["role"] == "person"}
        for role, pf in (("manager", OFFICE), ("leader", self.worker), ("member", self.worker)):
            address = addresses[proof[role]]
            view = self.ask("secretary", "personal.profiles", to=address)
            check(not view["secretary"] and view["default"]["binding"] is None, "unexpected chat default")
            if bind:
                check(view["person"]["version"] == 0, "existing private profile")
                self.ask("secretary", "personal.bind", to=address, scope="person", binding=pf,
                         version=0, request_id=key())
            else:
                check(view["person"]["binding"] == pf, "private profile changed")

    def verify(self, proof, initial=False):
        version = proof["format"]
        check(type(version) is int and version in (1, 2, 3)
              and proof["project"] == PROJECT, "unsupported receipt")
        # Receipts issued before the team option always used Pi.
        check(proof.get("team", "pi") == self.team, "cannot change team in an existing trial")
        choice = proof.get("fast_path", False if version == 1 else None)
        if version == 3:
            check(choice is True and proof.get("confirm_preview") is True and self.team == "dsh",
                  "invalid preview receipt")
        else:
            check("confirm_preview" not in proof and (version != 1 or choice is False),
                  "invalid legacy receipt")
        check(choice is self.fast_path and (version == 3) == self.confirm_preview,
              "cannot change experiment settings in an existing trial")
        self.runtime()
        uid = proof["instance"]
        board = self.read_board()
        check(board["instance"] == uid and board["enabled"] and board["leader"] == proof["leader"]
              and set(board["seats"]) == {proof["leader"], proof["member"]}
              and all(seat == self.seat for seat in board["seats"].values())
              and not board.get("runtime_errors"), "studio changed")
        office = self.ask("director", "manager")
        check(office["agent"] == proof["manager"] and office["epoch"] == 1
              and office["policy"] == dict(level=2, projects={PROJECT: uid}, watch=False),
              "manager or scope changed")
        services = self.models("service.list")
        check(not services["runtime_errors"] and services["seats"] ==
              {k: {**DSH, **OFFICE} for k in ("manager", "secretary")}, "service settings changed")
        catalog = self.models()
        check(catalog["profiles"] == [dict(**pf, **model, disabled=False, deleted=False, name=name)
              for pf, name, model in self.profiles], "model catalog changed")
        check(catalog["defaults"] == [dict(instance=uid, role=role, harness=self.team, **self.worker)
              for role in ("leader", "member")], "model defaults changed")
        self.chat_profiles(proof)
        if initial:
            check(board["project_version"]["revision"] == 1 and not board["orders"]
                  and not board["automatic"] and not board["stopped"] and not board.get("active_runs")
                  and not any(self.source.iterdir()), "expected idle studio")
            startup = self.ask("secretary", "personal.list")
            model = startup["model"]
            check(not startup["items"] and not startup["pending"] and model["binding"] == OFFICE
                  and all(model.get(k) == v for k, v in DSH.items()), "secretary unavailable")
            check(self.language.read_text().strip() == "zh", "Chinese preference not saved")
        self.peer()

    def console(self):
        # MPA saves the language on normal exit from the interactive console.
        # Wait for terminal controls only. Never send a message or inspect prose.
        master, slave = pty.openpty()
        process = None
        try:
            fcntl.ioctl(slave, termios.TIOCSWINSZ, struct.pack("HHHH", 38, 132, 0, 0))
            self.peer()
            process = subprocess.Popen([self.entry, "--lang", "zh"], stdin=slave, stdout=slave,
                                       stderr=slave, cwd=self.cwd, env=self.env, start_new_session=True,
                                       preexec_fn=lambda: fcntl.ioctl(0, termios.TIOCSCTTY, 0))
        except BaseException:
            os.close(master)
            raise
        finally:
            os.close(slave)
        deadline, sent, frame = time.monotonic() + 12, False, bytearray()
        try:
            while True:
                remaining = deadline - time.monotonic()
                check(remaining > 0 and len(frame) < 1_000_000
                      and select.select([master], [], [], remaining)[0], "console timeout")
                try:
                    part = os.read(master, 65536)
                except OSError as e:
                    if e.errno == errno.EIO:
                        break
                    raise
                if not part:
                    break
                frame.extend(part)
                if not sent and b"\x1b[?1049h" in frame and b"\x1b[?2004h" in frame:
                    os.write(master, b"\x03")
                    sent = True
            check(sent and b"\x1b[?1049l" in frame and process.wait(timeout=2) == 0, "console startup failed")
        finally:
            os.close(master)
            if process.poll() is None:
                process.terminate()
                try:
                    process.wait(timeout=3)
                except subprocess.TimeoutExpired:
                    process.kill()
                    process.wait(timeout=3)


def main():
    global LABEL
    os.umask(0o077)
    ap = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    ap.add_argument("--home", required=True, type=Path, help="owner of .mpa-try created by trial-stage.py")
    ap.add_argument("--team", choices=(*TEAMS, "dsh-fast", "dsh-preview"), default="pi",
                    help="studio team (default pi). dsh-fast opts into member submit once and single review. "
                         "dsh-preview also enables confirmation by preview ID")
    ap.add_argument("--apply", action="store_true", help="configure only a pristine, never-started trial")
    args = ap.parse_args()
    check(sys.platform == "linux" and sys.flags.isolated and os.geteuid() == os.getuid(),
          "use /usr/bin/python3 -I as installation owner")
    # Use the daemon's precise allowlist. Unknown values must never opt in.
    recovery = os.environ.get("MPA_CHAT_RECOVERY", "on")
    os.environ.clear()
    office = Office(args.home, args.team)
    if recovery not in ("1", "on", "true"):
        office.env["MPA_CHAT_RECOVERY"] = "off"
    lock = os.open(office.base, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
        check(not os.path.lexists(office.base / "setup-failed"), "incomplete setup, inspect offline")
        if os.path.lexists(office.receipt):
            LABEL = "verify existing trial"
            check(not os.path.lexists(office.pending), "incomplete setup, inspect offline")
            verify_path(office.receipt, 0o600, stat.S_ISREG)
            proof = json.loads(office.receipt.read_text(), object_pairs_hook=receipt_fields)
            office.verify(proof)
            state = "verified"
        else:
            LABEL = "fresh installation preflight"
            office.require_new()
            if not args.apply:
                print(json.dumps(dict(state="pristine", project=PROJECT, team=office.team,
                                      **office.experiments, manager_scope=[PROJECT],
                                      manager_level=2, watch=False, expires_ms=None,
                                      profiles=[model for _, _, model in office.profiles])))
                return
            try:
                proof = office.create()
            except BaseException:
                office.stop_incomplete()
                raise
            state = "configured"
        runtime = {f"runtime_{name}": enabled if office.runtime_checked else None
                   for name, enabled in office.experiments.items()}
        print(json.dumps(dict(proof, state=state, team=office.team, **office.experiments, **runtime,
                              elapsed=round(time.monotonic()-CLOCK, 3))))
    finally:
        os.close(lock)


if __name__ == "__main__":
    try:
        main()
    except (OSError, RuntimeError, subprocess.SubprocessError, ValueError, KeyError, TypeError) as err:
        detail = str(err) if type(err) is RuntimeError else type(err).__name__
        if isinstance(err, OSError):
            detail += f" errno={err.errno} at {Path(err.filename).name if err.filename else 'unknown'}"
        sys.exit(f"faststart stopped at {LABEL} ({detail}). No automatic overwrite or reset.")
