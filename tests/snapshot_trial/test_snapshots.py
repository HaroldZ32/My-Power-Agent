"""The same contract runs against both private, disposable object stores."""
from concurrent.futures import ThreadPoolExecutor
from dataclasses import replace
import os
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from backends import BareGit, Files, key
from snapshots import FORMAT, Ref, SnapshotError, Store, encode, scan


class Contract:
    def setUp(self):
        directory = TemporaryDirectory(prefix="mpa-snapshot-")
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)
        self.source = self.root / "source"
        self.source.mkdir()
        self.store = Store(self.root / "private", "project-a", self.backend)

    def test_empty_tree_and_metadata_survive_roundtrip(self):
        s = self.source
        empty = self.store.capture(s)
        (s / "目录/empty").mkdir(parents=True)
        (s / "目录/a\nb").write_bytes(b"\x00\xff\x01")
        (s / "tool").write_bytes(b"#!/bin/sh\n")
        (s / "tool").chmod(0o755)
        (s / "目录/link").symlink_to("../tool")
        (s / "copy").write_bytes((s / "tool").read_bytes())
        before = scan(s)
        first = self.store.capture(s)
        again = self.store.capture(s)
        self.assertEqual(scan(s), before)
        self.assertEqual(first.root, again.root)
        self.assertNotEqual(first.id, again.id)
        self.assertEqual(self.store.diff(first, again), [])
        self.assertEqual(self.store.diff(empty, first),
                         ["copy", "tool", "目录", "目录/a\nb", "目录/empty", "目录/link"])
        out = self.root / "out"
        # A fresh store instance can resolve references without a warm cache.
        reopened = Store(self.root / "private", "project-a", self.backend)
        reopened.restore(first, out)
        self.assertEqual(scan(out), before)
        self.assertTrue((out / "目录/empty").is_dir())
        self.assertEqual(os.readlink(out / "目录/link"), "../tool")
        self.assertTrue((out / "tool").stat().st_mode & 0o100)
        self.assertFalse((out / "copy").stat().st_mode & 0o100)
        self.assertFalse((out / "tool").samefile(out / "copy"))
        with self.assertRaises(FileExistsError):
            reopened.restore(empty, out)
        self.assertEqual(scan(out), before)

    def test_concurrent_restores_do_not_share_writable_data(self):
        (self.source / "a").write_text("original")
        ref = self.store.capture(self.source)
        outs = [self.root / str(i) for i in range(4)]
        with ThreadPoolExecutor(4) as pool:
            list(pool.map(lambda p: self.store.restore(ref, p), outs))
        (outs[0] / "a").write_text("edit")
        for p in outs[1:] + [self.source]:
            self.assertEqual((p / "a").read_text(), "original")
        self.store.verify(ref)

    def test_unowned_directories_and_links_are_never_claimed(self):
        parent = self.root / "private"
        other = parent / "other"
        other.mkdir()
        (other / "outside").write_text("user data")
        (parent / "link").symlink_to(other, target_is_directory=True)
        for project in ("other", "link"):
            with self.assertRaisesRegex(SnapshotError, "unowned"):
                Store(parent, project, self.backend)
        self.assertEqual([p.name for p in other.iterdir()], ["outside"])
        self.assertEqual((other / "outside").read_text(), "user data")

    def test_pending_merge_cannot_replace_a_directory_holding_new_children(self):
        directory = self.source / "docs"
        directory.mkdir()
        base = self.store.capture(self.source)
        directory.rmdir()
        deletion = self.store.capture(self.source)
        directory.mkdir()
        (directory / "note").write_text("keep me")
        edit = self.store.capture(self.source)
        with self.assertRaisesRegex(SnapshotError, "docs/note"):
            self.store.merge(base, deletion, edit)
        self.store.verify(edit)

    def test_other_projects_and_forged_or_missing_ids_fail_closed(self):
        ref = self.store.capture(self.source)
        other = Store(self.root / "private", "project-b", self.backend)
        there = other.capture(self.source)
        self.assertEqual(there.root, ref.root)
        for bad in (there, replace(ref, root="0" * 64), replace(ref, id="../unsafe"),
                    replace(there, project=ref.project)):
            with self.assertRaises(SnapshotError):
                self.store.restore(bad, self.root / "out")
            with self.assertRaises(SnapshotError):
                self.store.diff(ref, bad)
            with self.assertRaises(SnapshotError):
                self.store.merge(ref, ref, bad)
        self.assertFalse((self.root / "out").exists())

    def test_unsafe_entries_are_reported_together(self):
        s = self.source
        for name in ("Readme", "README", "é", "e\u0301", "NUL.txt"):
            (s / name).write_text(name)
        os.mkfifo(s / "pipe")
        (s / "escape").symlink_to("../outside")
        (s / "absolute").symlink_to("/tmp")
        (s / "child").mkdir()
        (s / "child/up").symlink_to("..")
        (s / "via").symlink_to("child/up/../outside")
        with self.assertRaises(SnapshotError) as raised:
            self.store.capture(s)
        for path in ("Readme", "README", "é", "e\u0301", "pipe", "escape", "absolute", "via", "NUL.txt"):
            self.assertIn(path, str(raised.exception))

    def test_three_way_merges_and_conflicts(self):
        s = self.source
        (s / "shared").write_bytes(b"base")
        base = self.store.capture(s)
        (s / "shared").write_bytes(b"left")
        left = self.store.capture(s)
        (s / "shared").write_bytes(b"base")
        (s / "new").write_bytes(b"right")
        right = self.store.capture(s)
        combined = self.store.merge(base, left, right)
        self.assertEqual(self.store.diff(base, combined), ["new", "shared"])
        self.store.restore(combined, self.root / "result")
        self.assertEqual((self.root / "result/shared").read_bytes(), b"left")
        self.assertEqual((self.root / "result/new").read_bytes(), b"right")
        (s / "shared").write_bytes(b"conflict")
        with self.assertRaisesRegex(SnapshotError, "shared"):
            self.store.merge(base, left, self.store.capture(s))
        (s / "shared").unlink()
        (s / "shared").mkdir()
        (s / "shared/child").touch()
        with self.assertRaisesRegex(SnapshotError, "shared"):
            self.store.merge(base, left, self.store.capture(s))

    def test_corrupt_payload_and_untrusted_manifest_never_escape(self):
        for i, name in enumerate(("item", "../escape", "/absolute", ".git", "a/b")):
            digest = key(b"correct")
            manifest = encode([FORMAT, [[name, "f", digest]]])
            ref = Ref("project-a", str(i) * 32, key(manifest), 1)
            self.store.backend.write(ref, {ref.root: manifest, digest: b"wrong"})
            with self.assertRaisesRegex(SnapshotError, "directory entry" if i else "corrupt"):
                self.store.restore(ref, self.root / "out")
            self.assertFalse((self.root / "out").exists())
            self.assertFalse((self.root / "escape").exists())

    def test_collection_rechecks_pins_and_preserves_shared_blobs(self):
        s = self.source
        (s / "a").write_text("shared")
        first = self.store.capture(s)
        (s / "only").write_text("temporary")
        old = self.store.capture(s)
        (s / "only").unlink()
        (s / "b").write_text("new")
        recent = self.store.capture(s)
        cutoff = recent.created_ms + 1
        # No one can collect versions still inside the retention window.
        self.assertFalse(self.store.preview([], first.created_ms).remove)
        preview = self.store.preview([first, recent], cutoff)
        self.assertEqual(preview.remove, {old.id})
        self.assertNotIn(key(b"shared"), preview.objects)
        self.assertIn(key(b"temporary"), preview.objects)
        self.store.verify(old)
        with self.assertRaisesRegex(SnapshotError, "changed"):
            self.store.collect(preview, [old, first, recent])
        self.store.verify(old)
        self.store.collect(preview, [first, recent])
        with self.assertRaises(SnapshotError):
            self.store.verify(old)
        self.store.verify(first)
        self.store.verify(recent)
        self.store.restore(first, self.root / "out")
        self.assertEqual((self.root / "out/a").read_text(), "shared")

    def test_missing_data_cannot_publish_a_partial_restore(self):
        (self.source / "a").write_bytes(b"data")
        ref = self.store.capture(self.source)
        # Move away all data files, preserving the public reference.
        pool = self.store.backend.path / "objects"
        pool.rename(self.root / "missing")
        pool.mkdir()
        with self.assertRaises(SnapshotError):
            self.store.verify(ref)
        out = self.root / "out"
        with self.assertRaises(SnapshotError):
            self.store.restore(ref, out)
        self.assertFalse(out.exists())


class FileContract(Contract, unittest.TestCase):
    backend = Files


class GitContract(Contract, unittest.TestCase):
    backend = BareGit

    def test_no_configured_remote(self):
        backend = self.store.backend
        self.assertEqual(backend.git("remote"), b"")
        backend.git("config", "remote.forbidden.url", "../elsewhere")
        with self.assertRaisesRegex(SnapshotError, "remote"):
            self.store.capture(self.source)


if __name__ == "__main__":
    unittest.main()
