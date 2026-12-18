"""Candidate v1 snapshot format. Restricted to single-writer, disposable trials."""
from collections import defaultdict, deque
from dataclasses import asdict, dataclass
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import stat
import tempfile
import time
import unicodedata

from backends import SnapshotError, key, object_name

FORMAT = "mpa-tree-v1-sha256"


def encode(value):
    return json.dumps(value, ensure_ascii=False, sort_keys=True, separators=(",", ":")).encode()


@dataclass(frozen=True)
class Ref:
    project: str
    id: str
    root: str
    created_ms: int

    def encode(self):
        return encode({"format": FORMAT, **asdict(self)})


@dataclass(frozen=True)
class Collection:
    cutoff: int
    refs: frozenset[Ref]
    remove: frozenset[str]
    objects: frozenset[str]


def safe_name(name):
    if not isinstance(name, str) or not name or name in (".", ".."):
        return False
    if name.casefold() == ".git" or name.endswith((" ", ".")):
        return False
    if re.fullmatch(r"con|prn|aux|nul|(?:com|lpt)[1-9]", name.split(".")[0], re.I):
        return False
    return (
        not any(c in name for c in '\0/\\:*?"<>|')
        and not any(0xD800 <= ord(c) <= 0xDFFF for c in name)
    )


def link_inside(path, target, entries):
    # Interpret every link in the virtual tree. Lexical checks alone miss
    # chains that expand a directory link before a later "..".
    base = path.split("/")[:-1]
    todo = deque(target.split("/"))
    hops = 0
    if not target or target.startswith("/") or "\\" in target or "\0" in target:
        return False
    while todo:
        component = todo.popleft()
        if component in ("", "."):
            continue
        if component == "..":
            if not base:
                return False
            base.pop()
            continue
        if not safe_name(component):
            return False
        kind, value = entries.get("/".join([*base, component]), ("", ""))
        if kind == "l":
            hops += 1
            if hops > 40 or value.startswith("/"):
                return False
            todo.extendleft(reversed(value.split("/")))
        else:
            base.append(component)
    return True


def validate(entries):
    errors = []
    names = {}
    for path, (kind, value) in entries.items():
        parent, _, name = path.rpartition("/")
        if not safe_name(name) or (parent and entries.get(parent) != ("d", "")):
            errors.append(f"invalid path {path}")
        folded = unicodedata.normalize("NFC", path.casefold())
        if folded in names:
            errors.append(f"collision {names[folded]} and {path}")
        names[folded] = path
        if kind == "l" and not link_inside(path, value, entries):
            errors.append(f"unsafe link {path}")
    if errors:
        raise SnapshotError("\n".join(errors))


def scan(source):
    files, entries, errors = {}, {}, []
    if not stat.S_ISDIR(source.lstat().st_mode):
        raise SnapshotError("expected a directory")
    for parent, dirs, names in os.walk(source, onerror=errors.append):
        for name in dirs + names:
            path = Path(parent) / name
            rel = path.relative_to(source).as_posix()
            mode = path.lstat().st_mode
            if stat.S_ISLNK(mode):
                entries[rel] = ("l", os.readlink(path))
            elif stat.S_ISDIR(mode):
                entries[rel] = ("d", "")
            elif stat.S_ISREG(mode):
                data = path.read_bytes()
                digest = key(data)
                files[digest] = data
                entries[rel] = ("x" if mode & 0o111 else "f", digest)
            else:
                errors.append(f"unsupported entry {rel}")
    try:
        validate(entries)
    except SnapshotError as exc:
        errors.append(exc)
    if errors:
        raise SnapshotError("\n".join(map(str, errors)))
    return entries, files


def tree(entries, files):
    """Encode one sorted directory at a time. Unchanged subtrees keep their IDs."""
    children = defaultdict(list)
    objects = {}
    for path, (kind, value) in entries.items():
        parent, _, name = path.rpartition("/")
        children[parent].append((name, kind, value))
        if kind in ("x", "f"):
            objects[value] = files[value]

    def directory(path):
        items = []
        for name, kind, value in sorted(children[path]):
            if kind == "d":
                value = directory(f"{path}/{name}" if path else name)
            items.append([name, kind, value])
        data = encode([FORMAT, items])
        digest = key(data)
        objects[digest] = data
        return digest

    return directory(""), objects


class Store:
    def __init__(self, root, project, backend):
        if not re.fullmatch("[a-z0-9-]{1,64}", project):
            raise SnapshotError("invalid project")
        self.project = project
        directory = root / project
        marker = directory / ".snapshot-trial"
        identity = encode([FORMAT, backend.__name__, project])
        try:
            directory.mkdir(parents=True, mode=0o700)
        except FileExistsError:
            if (directory.is_symlink() or not directory.is_dir() or marker.is_symlink()
                    or not marker.is_file() or marker.read_bytes() != identity):
                raise SnapshotError("unowned trial directory")
        else:
            with marker.open("xb") as f:
                f.write(identity)
        self.backend = backend(directory)

    def capture(self, source):
        return self._save(*scan(source))

    def _save(self, entries, files):
        digest, objects = tree(entries, files)
        ref = Ref(self.project, secrets.token_hex(16), digest, time.time_ns() // 1_000_000)
        self.backend.write(ref, objects)
        return ref

    def _open(self, ref):
        if ref.project != self.project or not re.fullmatch("[a-f0-9]{32}", ref.id):
            raise SnapshotError("invalid project or snapshot")
        entries, files = {}, {}

        def read(digest):
            object_name(digest)
            data = get(digest)
            if key(data) != digest:
                raise SnapshotError(f"corrupt object {digest}")
            return data

        def visit(prefix, digest):
            version, items = json.loads(read(digest))
            if version != FORMAT or not isinstance(items, list):
                raise SnapshotError("unsupported metadata")
            previous = ""
            for name, kind, value in items:
                if not safe_name(name) or name <= previous or not isinstance(value, str):
                    raise SnapshotError("invalid directory entry")
                previous = name
                path = prefix + name
                if kind == "d":
                    entries[path] = ("d", "")
                    visit(path + "/", value)
                elif kind in ("f", "x"):
                    if value not in files:
                        files[value] = read(value)
                    entries[path] = (kind, value)
                elif kind == "l":
                    entries[path] = (kind, value)
                else:
                    raise SnapshotError(f"invalid kind for {path}")

        try:
            get = self.backend.reader(ref)
            visit("", ref.root)
            validate(entries)
        except SnapshotError:
            raise
        except (KeyError, OSError, ValueError, TypeError, RecursionError) as exc:
            raise SnapshotError(f"unreadable snapshot {ref.id}: {exc}") from exc
        return entries, files

    def verify(self, ref):
        self._open(ref)

    def diff(self, left, right):
        a, b = self._open(left)[0], self._open(right)[0]
        return sorted(path for path in a.keys() | b.keys() if a.get(path) != b.get(path))

    def merge(self, base, left, right):
        original, a, b = (self._open(ref) for ref in (base, left, right))
        merged, conflicts = {}, []
        for path in original[0].keys() | a[0].keys() | b[0].keys():
            old, x, y = (version[0].get(path) for version in (original, a, b))
            if x != y and x != old and y != old:
                conflicts.append(path)
                continue
            result = y if x == old else x
            if result:
                merged[path] = result
        if conflicts:
            raise SnapshotError("conflicting paths: " + ", ".join(sorted(conflicts)))
        validate(merged)
        return self._save(merged, a[1] | b[1])

    def preview(self, pins, cutoff):
        """Simulate the holding set from the scheduler using explicit test pins."""
        keep, drop, remove, refs = set(), set(), set(), set()
        pins = set(pins)
        for sid, record in self.backend.records():
            obj = json.loads(record)
            ref = Ref(obj["project"], obj["id"], obj["root"], obj["created_ms"])
            if sid != ref.id or record != ref.encode():
                raise SnapshotError("invalid reference")
            refs.add(ref)
            digest, objects = tree(*self._open(ref))
            if digest != ref.root:
                raise SnapshotError("noncanonical tree")
            if ref in pins or ref.created_ms >= cutoff:
                keep.update(objects)
            else:
                remove.add(ref.id)
                drop.update(objects)
        if not pins.issubset(refs):
            raise SnapshotError("unknown pin")
        return Collection(cutoff, frozenset(refs), frozenset(remove), frozenset(drop - keep))

    def collect(self, plan, pins):
        if self.preview(pins, plan.cutoff) != plan:
            raise SnapshotError("retained snapshots changed since preview")
        if plan.remove:
            self.backend.remove(plan)

    def restore(self, ref, destination):
        if os.path.lexists(destination):
            raise FileExistsError(destination)
        entries, files = self._open(ref)
        stage = Path(tempfile.mkdtemp(dir=destination.parent))
        try:
            for path, (kind, value) in entries.items():
                dest = stage / path
                if kind == "d":
                    dest.mkdir(mode=0o700)
                elif kind == "l":
                    dest.symlink_to(value)
                else:
                    with dest.open("xb") as f:
                        f.write(files[value])
                    dest.chmod(0o700 if kind == "x" else 0o600)
            stage.rename(destination)
        finally:
            if stage.exists():
                shutil.rmtree(stage)
