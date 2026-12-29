"""Recovery at the protocol boundary. No injected history or synthetic manager advice."""
import argparse

from manager_handoff import issued, registered
from project_protocol import create, isolated, pair, project, receipt, records
from roadmap_lab import nonce


def transport_probe(lab, marker):
    """Exercise the current wire protocol with a random transport marker."""
    page = lab.api("secretary", action="personal.list")
    req = dict(action="personal.send", request_id=nonce(), text=marker,
               to=page["peer"]["address"], fingerprint=page["model"]["fingerprint"])
    turn = lab.api("secretary", dispatch_protocol=2, **req)
    assert turn["request_id"] == req["request_id"] and turn["dispatch_protocol"] == 2
    assert turn["status"] == "queued" and not turn.get("replay")
    return turn


def wait(lab, status, timeout=45):
    return lab.until(lambda: lab.api("secretary", action="personal.list"),
                     lambda p: p["items"] and p["items"][-1]["status"] == status,
                     timeout=timeout)["items"][-1]


def restart(lab, stack, api, *, crash=False):
    if crash:
        api.process.kill()
    else:
        api.process.terminate()
    api.process.wait(15)
    api.process = stack.enter_context(lab.serve())


def held(lab, cancel=False):
    with lab.serve():
        project(lab)
        token = pair(lab, "create")["token"]
        req = create(lab, dispatch="hold")
        first = lab.request("conversation", req, token=token)
        assert first["status"] == "done" and first["execution"] == "hold"
        assert receipt(lab, token, req)["order_id"] == first["order_id"]
        if cancel:
            lab.write(action="cancel", id=first["order_id"], note=nonce())
        [original] = lab.board()["orders"]
        if cancel:
            assert original["state"] == "CANCELLED"

    for recovery in ("off", "on"):
        lab.env["MPA_CHAT_RECOVERY"] = recovery
        with lab.serve():
            assert lab.request("conversation", req, token=token) == first
            [current] = lab.board()["orders"]
            assert (current["id"], current["state"]) == (original["id"], original["state"])
            assert not records(lab, "SELECT order_id FROM work_runs")
            assert not records(lab, "SELECT request_id FROM personal_turns")
    print("Protocol only. Held order receipt persisted across two restarts. Cancelled =", cancel)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    cases = {"lost-reply": issued, "manager-reservation": registered, "order": held,
             "cancel": lambda lab: held(lab, cancel=True)}
    parser.add_argument("case", choices=[*cases, "all"], nargs="?", default="all")
    args = parser.parse_args()
    for name, check in cases.items():
        if args.case in ("all", name):
            with isolated() as sandbox:
                check(sandbox)
