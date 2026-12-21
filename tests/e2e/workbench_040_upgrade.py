"""H4. Exercise a genuine v0.3.0 mailbox and its v0.4.0 upgrade on loopback."""
import argparse
from contextlib import ExitStack
import json
import os
from pathlib import Path
import tempfile

from harness_profiles import MODELS, endpoint, login
from model_meeting import DEV, LEAD, change
from roadmap_lab import BINS, nonce
from workbench_upgrade import UpgradeLab, writer


class Workbench(UpgradeLab):
    def import_login(self, key):
        kind = {"agy": "agy-gemini", "pi": "pi"}[self.apis[key].kind]
        # The two Pi logins deliberately have the same display alias.
        return self.cli("mpa", "models", "source", "import", kind, "daily",
                        str(self.home / ("private-" + key)))["source_ref"]

    def models(self, bins, data=None, **kwargs):
        args = [] if data is None else [json.dumps(data)]
        return self.cli("mpa", "models", *args, bins=bins, **kwargs)

    def intake(self, step, **params):
        return self.api("secretary", action="intake", step=step, **params)


def setup(lab, stack, old):
    lab.select(old)
    assert lab.invoke("mpa", "--version").strip() == b"mpa 0.3.0"
    lab.roots(lab.home / "primary")
    for key, owner in (("left", LEAD), ("right", DEV)):
        lab.account(stack, key, owner, "pi")
    api = lab.apis["native"] = stack.enter_context(endpoint("agy", 2))
    login(lab.home / "private-native", api)
    lab.refs["native"] = lab.import_login("native")
    assert lab.refs["left"]["source_id"] != lab.refs["right"]["source_id"]


def legacy_team(lab, old):
    lab.spawn(LEAD, old)
    for key in lab.refs:
        assert "effort" not in lab.profile(key)
    source = lab.home / "input"
    source.mkdir()
    (source / "README.md").write_text("Disposable project\n")
    draft = lab.intake("start", request_id=nonce(), text="Add tests", project="a", goal="Login coverage",
                       acceptance="Unit and workflow", write_paths=["tests"], location=str(source))
    saved = lab.intake("approve", draft_id=draft["draft_id"], revision=draft["revision"],
                       review_id=draft["review_id"], request_id=nonce())
    receipts = []
    team = [dict(harness="pi", **change(agent, key)) for agent, key in [(LEAD, "left"), (DEV, "right")]]
    for plan in [dict(kind="person", agent=DEV, name="Robin"), dict(kind="team", leader=LEAD, add=team)]:
        req = dict(action="staffing", step="preview", project="a", expected_instance=saved["instance"],
                   draft_id=saved["draft_id"], revision=saved["revision"], plan=plan)
        preview = lab.api("secretary", **req)
        req.update(step="apply", request_id=nonce(), review_id=preview["review_id"])
        receipts.append((req, lab.api("secretary", **req)))
        saved = lab.intake("get", draft_id=saved["draft_id"])
    assert [s["action"] for s in saved["steps"]] == ["import", "person", "team"]
    assert saved["next"] == "goal"
    return saved, receipts


def edit(version, revision, **params):
    return dict(action="edit", version=version, request_id=nonce(), profile_id="left", revision=revision,
                name="Daily", harness="pi", model=MODELS["pi"], **params)


def mixed_clients(lab, old):
    catalog = lab.models(old)
    assert "runtime.effort.v1" in catalog["capabilities"], catalog["capabilities"]
    explicit = lab.models(BINS, edit(catalog["version"], 1, effort="high"))
    assert explicit["effort"] == "high" and explicit["source_ref"] == lab.refs["left"]
    # A pre-effort client sends a rename without an effort or a source.
    kept = lab.models(old, edit(lab.models(old)["version"], 2))
    assert kept["effort"] == "high" and kept["source_ref"] == lab.refs["left"]
    before = lab.models(old)
    changed = edit(before["version"], 3, source_ref=lab.refs["right"])
    assert b"reselect_effort" in lab.invoke("mpa", "models", json.dumps(changed), bins=old, fail=True)
    assert lab.models(old) == before


def exercise(lab, stack, old):
    setup(lab, stack, old)
    with lab.serve(old):
        saved, receipts = legacy_team(lab, old)
        old_catalog = lab.models(BINS)
        assert "runtime.effort.v1" not in old_catalog["capabilities"]
        req = edit(old_catalog["version"], 1, effort="high")
        lab.invoke("mpa", "models", json.dumps(req), bins=BINS, fail=True)
        assert lab.models(BINS) == old_catalog
    box = lab.root / "state/mailbox.sqlite3"
    assert writer(box) == 35
    lab.select(BINS)
    assert lab.cli("agent-channel", "storage-migrate")["writable"]
    with lab.serve():
        mixed_clients(lab, old)
        assert lab.intake("get", draft_id=saved["draft_id"])["steps"] == saved["steps"]
        for req, receipt in receipts:
            assert lab.api("secretary", **req) == receipt


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--legacy-bin-dir", type=Path, required=True)
    legacy_bins = parser.parse_args().legacy_bin_dir.resolve()
    with ExitStack() as stack:
        home = stack.enter_context(tempfile.TemporaryDirectory(prefix="h4-", dir=os.getenv("MPA_E2E_TMPDIR")))
        exercise(Workbench(Path(home)), stack, legacy_bins)
