"""B5. A real Pi restart fails before inference while the next member starts."""
from contextlib import ExitStack
import json
from pathlib import Path
import shutil
import tempfile
import threading

from harness_profiles import MODELS, Model, check_wire, endpoint, login
from roadmap_lab import Lab, Local, nonce


LEADER, FIRST, SECOND = "8671", "8672", "8673"
PROJECT = "residents"


class CountingModel(Model):
    def do_POST(self):
        # Include any inference requests without tools in the no-retry check.
        self.server.posts += 1
        super().do_POST()


def logins(lab, stack):
    binary = shutil.which("pi")
    assert binary, "install Pi first"
    lab.env.update(MPA_PI_BIN=binary, MPA_PI_SOURCE_AGENT_DIR=str(lab.home / "private-initial"),
                   PI_SKIP_VERSION_CHECK="1")
    print("Pi", lab.invoke(binary, "--version").decode().strip(), flush=True)
    for index, (key, owner) in enumerate([("initial", LEADER), ("limited", FIRST), ("full", SECOND)]):
        api = lab.apis[key] = stack.enter_context(endpoint("pi", index))
        api.RequestHandlerClass, api.posts = CountingModel, 0
        api.owner, api.barrier = owner, threading.Barrier(1)
        # The same native model is non-reasoning on the first private login.
        # Pi rejects high during start_session, after the batch was committed.
        if key == "full":
            api.level, api.wire = "high", []
        login(lab.home / ("private-" + key), api)
        if key != "initial":
            lab.refs[key] = lab.import_login(key)


def status(lab, agent):
    return lab.request(f"orchestrator/agents/{agent}/status")


def idle(lab, api, expected):
    state = lab.until(lambda: status(lab, api.owner),
                      lambda s: api.checked >= expected and s["agent"]["lifecycle_status"] == "idle",
                      timeout=45)
    assert state["host_running"] and state["agent"]["host_session_id"]
    assert api.checked == expected


def residents(lab):
    return lab.api("models", action="resident.list", project=PROJECT)


def prepare(lab):
    source = lab.home / "project"
    source.mkdir()
    (source / "README.md").write_text("Disposable resident project.\n")
    lab.invoke("mpa_project", "--no-auto-launch", "new", "--name", PROJECT, "--location", str(source))
    initial = lab.apis["initial"]
    for count, agent in enumerate((LEADER, FIRST, SECOND), 1):
        initial.owner = agent
        lab.spawn(agent)
        lab.api(f"orchestrator/agents/{agent}/hire", project_name=PROJECT, harness="pi",
                model=MODELS["pi"], is_leader=agent == LEADER)
        idle(lab, initial, count)
    for key, ref in lab.refs.items():
        lab.api("models", action="create", name=key, profile_id=key, harness="pi",
                model=MODELS["pi"], source_ref=ref, effort="high",
                version=residents(lab)["version"], request_id=nonce())


def review(lab, changes):
    before = residents(lab)
    args = dict(project=PROJECT, expected_instance=before["instance"],
                version=before["version"], changes=changes)
    plan = lab.api("models", action="resident.preview", **args)
    assert [e["agent"] for e in plan["effects"]] == [c["agent"] for c in changes]
    for effect in plan["effects"]:
        assert effect["impact"]["restart"] and effect["old"] == before["seats"][effect["agent"]]
        assert effect["new"]["source_ref"] == lab.refs[effect["new"]["profile_id"]]
    assert residents(lab) == before
    return dict(action="resident.apply", preview=plan["preview"], request_id=nonce(), **args)


def disconnect(lab, request):
    # Close the original client as soon as the first restart has failed.
    # Wait for the second whoami before any retry can trigger that restart.
    conn = Local(str(lab.root / "state/admin.sock"))
    try:
        conn.request("POST", "/api/v1/models", json.dumps(request), {"Content-Type": "application/json"})
        broken = lab.until(lambda: status(lab, FIRST),
                           lambda s: s["agent"]["lifecycle_status"] == "degraded", timeout=30)
        assert not broken["host_running"]
    finally:
        conn.close()
    idle(lab, lab.apis["full"], 1)


def replay(lab, request):
    before = residents(lab)
    posts = {key: api.posts for key, api in lab.apis.items()}
    receipt = lab.request("models", request)
    assert residents(lab) == before
    assert posts == {key: api.posts for key, api in lab.apis.items()}
    return receipt


def exercise(lab, stack):
    logins(lab, stack)
    limited, full = lab.apis["limited"], lab.apis["full"]
    with lab.serve():
        prepare(lab)
        before = residents(lab)
        request = review(lab, [dict(agent=FIRST, profile_id="limited", revision=1),
                               dict(agent=SECOND, profile_id="full", revision=1)])
        disconnect(lab, request)
        receipt = replay(lab, request)
        failed, started = receipt["effects"]
        assert receipt["request_id"] == request["request_id"]
        encoded = json.dumps(receipt)
        assert all(s not in encoded for s in (str(lab.home), "credentials_path", "session_nonce", "_launch"))
        assert failed["agent"] == FIRST and failed["result"] == "degraded"
        assert "host_effort_not_offered" in failed["reason"]
        assert started["agent"] == SECOND and started["result"] == "started"
        check_wire(full)
        assert limited.posts == 0
        after = residents(lab)
        for effect in receipt["effects"]:
            assert after["seats"][effect["agent"]] == effect["new"]
        reports = after["runtime_observations"]
        assert reports[FIRST]["requested_effort"] == "high"
        assert reports[FIRST]["effort_status"] == "rejected"
        good = reports[SECOND]
        assert good["effort_status"] == "verified"
        assert good["requested_effort"] == good["sent_effort"] == good["effort"] == "high"
        assert good["run"] != before["runtime_observations"][SECOND]["run"]
        assert reports[LEADER] == before["runtime_observations"][LEADER]
        assert after["seats"][LEADER] == before["seats"][LEADER]
        assert replay(lab, request) == receipt
        conflict = dict(request, changes=request["changes"][1:])
        assert lab.request("models", conflict, code=409)["error"] == "request_id_conflict"
        assert residents(lab) == after
        print("First login rejected high before inference. After disconnect the second verified high and whoami.",
              flush=True)

        # Repair only the failed seat, using the original login with its default.
        # An earlier review must not authorize a different immutable revision.
        stale = review(lab, request["changes"][:1])
        revised = lab.api("models", action="edit", profile_id="limited", name="limited", revision=1,
                          harness="pi", model=MODELS["pi"], effort=None, version=after["version"],
                          request_id=nonce())
        assert revised["revision"] == 2 and revised["source_ref"] == lab.refs["limited"]
        assert lab.request("models", stale, code=409)["error"] == "stale_catalog_version"
        assert residents(lab)["runtime_observations"] == reports and limited.posts == 0
        repair = review(lab, [dict(agent=FIRST, profile_id="limited", revision=2)])
        fixed = lab.request("models", repair)
        assert len(fixed["effects"]) == 1 and fixed["effects"][0]["result"] == "started"
        idle(lab, limited, 1)
        final = residents(lab)
        assert final["seats"][FIRST]["revision"] == 2 and final["seats"][FIRST].get("effort") is None
        assert final["runtime_observations"][FIRST]["profile_revision"] == 2
        for agent in (LEADER, SECOND):
            assert final["seats"][agent] == after["seats"][agent]
            assert final["runtime_observations"][agent] == reports[agent]
            live = status(lab, agent)
            assert live["host_running"] and live["agent"]["host_session_id"] == reports[agent]["run"]
        assert lab.apis["initial"].checked == 3 and full.checked == 1
        assert replay(lab, request) == receipt
        assert replay(lab, repair) == fixed
    with lab.serve():
        restored = residents(lab)
        assert restored["seats"] == final["seats"]
        assert restored["runtime_observations"] == final["runtime_observations"]
        assert replay(lab, request) == receipt
        assert replay(lab, repair) == fixed
        print("Stale review rejected, one seat repaired, leader unchanged, receipts intact after daemon restart")


if __name__ == "__main__":
    with ExitStack() as stack:
        home = stack.enter_context(tempfile.TemporaryDirectory(prefix="mpa-resident-"))
        exercise(Lab(Path(home)), stack)
