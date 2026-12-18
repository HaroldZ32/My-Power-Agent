"""Object backends for generated fixtures. No server or production data is involved."""
from hashlib import sha256
import io
import os
import re
import subprocess


class SnapshotError(ValueError):
    pass


def key(data):
    return sha256(data).hexdigest()


def object_name(digest):
    if not re.fullmatch("[a-f0-9]{64}", digest):
        raise SnapshotError("invalid object digest")
    return f"objects/{digest[:2]}/{digest[2:]}"


class Files:
    def __init__(self, path):
        self.path = path
        for name in ("refs", "objects"):
            (path / name).mkdir(parents=True, mode=0o700, exist_ok=True)

    def write(self, ref, objects):
        for digest, content in objects.items():
            dest = self.path / object_name(digest)
            if not dest.exists():
                dest.parent.mkdir(exist_ok=True, mode=0o700)
                with dest.open("xb") as f:
                    f.write(content)
        with (self.path / "refs" / ref.id).open("xb") as f:
            f.write(ref.encode())

    def records(self):
        for path in sorted((self.path / "refs").iterdir()):
            yield path.name, path.read_bytes()

    def remove(self, plan):
        for sid in plan.remove:
            (self.path / "refs" / sid).unlink()
        for digest in plan.objects:
            (self.path / object_name(digest)).unlink()

    def reader(self, ref):
        if (self.path / "refs" / ref.id).read_bytes() != ref.encode():
            raise SnapshotError("reference mismatch")
        return lambda digest: (self.path / object_name(digest)).read_bytes()


class BareGit:
    """One independent ref per snapshot. Only fixed ASCII object keys enter Git."""
    def __init__(self, path):
        self.path = path
        self.previous = None
        if not (path / "HEAD").exists():
            self.git("init", "--bare", "--template=", "--initial-branch=unused")
        if self.git("rev-parse", "--is-bare-repository").strip() != b"true":
            raise SnapshotError("expected a private bare repository")
        self.local_only()

    def git(self, *args, data=b""):
        env = {
            "PATH": os.pathsep.join(p for p in os.get_exec_path() if os.path.isabs(p)),
            "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": os.devnull,
            "GIT_ALLOW_PROTOCOL": "", "GIT_NO_LAZY_FETCH": "1",
            "GIT_NO_REPLACE_OBJECTS": "1", "GIT_TERMINAL_PROMPT": "0",
        }
        out = subprocess.run(
            ["git", "--git-dir=.", "-c", "core.hooksPath=/dev/null", "-c", "gc.auto=0",
             "-c", "maintenance.auto=false", *args],
            env=env, cwd=self.path, input=data, capture_output=True, timeout=120,
        )
        if out.returncode:
            raise SnapshotError(f"private Git {args[0]} failed: {out.stderr[:200]!r}")
        return out.stdout

    def local_only(self):
        if self.git("remote").strip():
            raise SnapshotError("external remotes are prohibited")
        if (self.path / "objects/info/alternates").is_file():
            raise SnapshotError("shared object pools are prohibited")

    @staticmethod
    def name(ref):
        return "refs/mpa/snapshots/" + ref.id

    def index(self, ref):
        entries = {}
        for row in self.git("ls-tree", "-rz", self.name(ref)).split(b"\0"):
            if not row:
                continue
            header, path = row.split(b"\t", 1)
            mode, kind, oid = header.split()
            if (mode, kind) != (b"100644", b"blob"):
                raise SnapshotError("unexpected Git object")
            entries[path.decode("ascii")] = oid
        return entries

    def write(self, ref, objects):
        self.local_only()
        # Reuse prior blobs by their application digest. Build an independent
        # tree, so dropping an unpinned version need not keep its whole history.
        existing = self.index(self.previous) if self.previous else {}
        stream = io.BytesIO()
        stream.write(f"commit {self.name(ref)}\n".encode())
        stream.write(b"committer Snapshot Trial <fixture@local> 1 +0000\ndata 2\nv1\n")

        def inline(name, content):
            stream.write(f"M 100644 inline {name}\ndata {len(content)}\n".encode())
            stream.write(content)
            stream.write(b"\n")

        inline("snapshot.json", ref.encode())
        for digest, content in objects.items():
            name = object_name(digest)
            if name in existing:
                stream.write(b"M 100644 " + existing[name] + b" " + name.encode() + b"\n")
            else:
                inline(name, content)
        stream.write(b"\ndone\n")
        self.git("fast-import", "--quiet", "--done", data=stream.getvalue())
        self.previous = ref

    def records(self):
        self.local_only()
        for name in self.git("for-each-ref", "--format=%(refname)", "refs/mpa/snapshots/").splitlines():
            path = name.decode("ascii")
            yield path.rsplit("/", 1)[-1], self.git("cat-file", "blob", path + ":snapshot.json")

    def remove(self, plan):
        self.local_only()
        commands = "".join(f"delete refs/mpa/snapshots/{sid}\n" for sid in plan.remove)
        self.git("update-ref", "--stdin", data=commands.encode())
        self.previous = None
        # This experiment has a private single writer and no other consumers.
        self.git("gc", "--quiet", "--prune=now")

    def reader(self, ref):
        self.local_only()
        index = self.index(ref)
        batch = b"".join(oid + b"\n" for oid in index.values())
        raw = io.BytesIO(self.git("cat-file", "--batch", data=batch))
        data = {}
        for name, oid in index.items():
            header = raw.readline().split()
            if len(header) != 3 or header[:2] != [oid, b"blob"]:
                raise SnapshotError(f"missing object {name}")
            data[name] = raw.read(int(header[2]))
            if raw.read(1) != b"\n":
                raise SnapshotError(f"truncated object {name}")
        if data.get("snapshot.json") != ref.encode():
            raise SnapshotError("reference mismatch")
        return lambda digest: data[object_name(digest)]
