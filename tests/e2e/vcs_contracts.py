"""Offline contract examples only. Neither method is enabled in MPA.

Run with Python 3, svn, svnlook, svnadmin and hg. Only disposable local
repositories are used. A receipt represents one tested regular file.
"""

import hashlib
import json
import os
import re
import subprocess
import tempfile
from dataclasses import asdict, dataclass, replace
from pathlib import Path
from xml.etree import ElementTree


@dataclass(frozen=True)
class Receipt:
    method: str
    repository: str
    path: str
    base: str
    revision: str
    digest: str


def run(root, *args, reject=False):
    proc = subprocess.run(args, cwd=root, stdin=subprocess.DEVNULL,
                          capture_output=True, timeout=30, check=False)
    if (proc.returncode != 0) != reject:
        raise AssertionError((args, proc.returncode, proc.stderr.decode(errors="replace")))
    return proc.stdout


def checked_file(root, name):
    # The examples deliberately cover a narrow path subset.
    node = root
    for part in name.split("/"):
        if (part in ("", ".", "..") or part.casefold() in (".hg", ".svn", ".git")
                or part.startswith("-") or "\\" in part or ":" in part):
            raise ValueError("unsafe path")
        node = node / part
        if node.is_symlink():
            raise ValueError("link in delivery path")
    return node


def sample(root):
    (root / "src").mkdir()
    name = "src/login check.txt"
    node = checked_file(root, name)
    node.write_bytes(b"old\n")
    link = root / "link"
    link.symlink_to("src")
    for bad in ("/absolute", "src/../file", ".svn/x", "src/.HG/a", ".git/a",
                "-argument", "a//b", "link/file", "a\\b"):
        try:
            checked_file(root, bad)
        except ValueError:
            continue
        raise AssertionError(bad)
    link.unlink()
    return name, node


def digest(data):
    return hashlib.sha256(data).hexdigest()


def check_receipt(receipt, read):
    persisted = Receipt(**json.loads(json.dumps(asdict(receipt))))
    assert read(persisted)
    for k, v in (("method", "other"), ("base", receipt.revision),
                 ("digest", "0" * 64), ("revision", receipt.base),
                 ("repository", "elsewhere"), ("path", "src/other")):
        assert not read(replace(persisted, **{k: v})), k
    assert not read(replace(persisted, digest=digest(b"old\n")))
    print(receipt.method, "receipt verified at", receipt.revision, receipt.path, receipt.digest)


def svn(root):
    repo, a, b = (root / p for p in ("svn-repo", "svn-a", "svn-b"))
    run(root, "svnadmin", "create", repo)
    config = root / "svn-config"
    config.mkdir()

    def client(tree, *args, reject=False):
        return run(tree, "svn", "--non-interactive", "--no-auth-cache", "--config-dir",
                   config, *args, reject=reject)

    def look(op, *args):
        return run(root, "svnlook", op, repo, *args)

    client(root, "checkout", repo.as_uri(), a)
    name, node = sample(a)
    client(a, "add", "src")
    client(a, "commit", "-m", "baseline")
    base = look("youngest").strip().decode()
    client(root, "checkout", repo.as_uri(), b)
    node.write_bytes(b"corrected\n")
    client(a, "commit", "-m", "approved", name)
    uid = look("uuid").strip().decode()
    tip = look("youngest").strip().decode()
    assert int(tip) == int(base) + 1
    receipt = Receipt("svn", uid, name, base, tip, digest(node.read_bytes()))

    def read(r):
        return (r.method == "svn" and r.repository == uid and r.path == name
                and r.base == base and r.revision == tip
                and digest(look("cat", "-r", r.revision, name)) == r.digest)

    checked_file(b, name).write_bytes(b"conflict\n")
    client(b, "commit", "-m", "stale", name, reject=True)
    client(b, "update", "--accept", "postpone")
    status = ElementTree.fromstring(client(b, "status", "--xml", name))
    assert status.find("target/entry/wc-status").get("item") == "conflicted"
    assert look("youngest").strip().decode() == tip
    check_receipt(receipt, read)


def mercurial(root):
    a, b = root / "hg-a", root / "hg-b"

    def hg(tree, *args, reject=False):
        return run(tree, "hg", "--noninteractive", *args, reject=reject)

    def node_id(tree, rev):
        value = hg(tree, "log", "-r", rev, "--template", "{node}").decode()
        assert re.fullmatch("[0-9a-f]{40}", value)
        return value

    hg(root, "init", a)
    name, node = sample(a)
    hg(a, "add", name)
    hg(a, "commit", "-m", "baseline")
    base = node_id(a, ".")
    hg(root, "clone", "--pull", a, b)
    node.write_bytes(b"corrected\n")
    hg(a, "commit", "-m", "approved", name)
    tip = node_id(a, ".")
    assert tip != base and node_id(a, "p1(.)") == base
    # Bind the target identity separately from its root changeset.
    uid = a.name + "@" + node_id(a, "0")
    receipt = Receipt("mercurial", uid, name, base, tip, digest(node.read_bytes()))

    def read(r):
        return (r.method == "mercurial" and r.repository == uid and r.path == name
                and r.base == base and r.revision == tip
                and digest(hg(a, "cat", "-r", r.revision, name)) == r.digest)

    checked_file(b, name).write_bytes(b"conflict\n")
    hg(b, "commit", "-m", "divergent change")
    hg(b, "push", a, reject=True)
    hg(b, "pull", a)
    hg(b, "merge", "-r", tip, "--tool", "internal:fail", reject=True)
    assert ("U " + name).encode() in hg(b, "resolve", "--list").splitlines()
    assert node_id(a, "tip") == tip
    check_receipt(receipt, read)


if __name__ == "__main__":
    if not __debug__:
        raise RuntimeError("run without -O")
    with tempfile.TemporaryDirectory(prefix="mpa-contract-") as d:
        home = Path(d).resolve()
        os.environ.update(HOME=str(home), HGRCPATH=os.devnull, HGPLAIN="1",
                          HGUSER="Test <fixture@example.invalid>", LC_ALL="C",
                          XDG_CONFIG_HOME=str(home))
        svn(home)
        mercurial(home)
