"""M76 receipts from authenticated resident actions. No model or clock simulation."""
import argparse

from project_protocol import LEADER, create, isolated, pair, project, receipt, records, request, work
from roadmap_lab import nonce


def cards(lab):
    page = lab.api("secretary", action="personal.list")
    return [t for t in page["items"] if t.get("source") == "order_result"]


def visible(lab, n):
    current = lab.until(lambda: cards(lab), lambda rows: len(rows) == n, timeout=5)
    ids = [t["request_id"] for t in current]
    assert len(set(ids)) == n and all(t["status"] == "done" for t in current)
    events = records(lab, """SELECT visible_ref FROM order_events
                        WHERE kind GLOB 'root_*' AND visible_ref IS NOT NULL ORDER BY seq""")
    assert [(i,) for i in ids] == events
    assert not records(lab, "SELECT id FROM chat_calls")
    return ids


def revoked(lab, ids, markers):
    items = cards(lab)
    assert [t["request_id"] for t in items] == ids
    for item in items:
        ref = item["request_id"]
        for view in [item, lab.api("secretary", action="personal.receipt", request_id=ref),
                     lab.api("secretary", action="personal.interrupt", request_id=ref)]:
            assert view["order_receipt"] == {"status": "unavailable"}
            assert all(marker not in str(view) for marker in markers)


def issue(lab, token):
    req = create(lab, scope=nonce(), acceptance=nonce(), verification=nonce())
    issued = lab.request("conversation", req, token=token)
    assert issued["status"] == "done"
    root = issued["order_id"]
    claim = work(lab, LEADER, "start", id=root)
    assert receipt(lab, token, req)["order_id"] == root
    assert lab.request("conversation", req, token=token) == issued
    return req, root, claim["attempt"]


def exercise(lab, case):
    with lab.serve() as daemon:
        project(lab, resident=True)
        device = pair(lab, "create", "delivery_read", "answer")
        token = device["token"]
        lab.write(action="automatic", on=True)
        req, root, attempt = issue(lab, token)
        assert not cards(lab)
        if case == "V19":
            notes = [nonce(), nonce()]
            work(lab, LEADER, "wait", id=root, attempt=attempt, note=notes[0], options=[])
            first = visible(lab, 1)
            other_req, other, next_attempt = issue(lab, token)
            work(lab, LEADER, "wait", id=other, attempt=next_attempt, note=notes[1], options=[])
            ids = visible(lab, 2)
            assert ids[:1] == first
            assert [t["order_receipt"]["question"] for t in cards(lab)] == notes
            assert records(lab, """SELECT order_id FROM order_events
                WHERE kind='root_question' ORDER BY seq""") == [(root,), (other,)]
            assert receipt(lab, token, other_req)["order_id"] == other
            assert visible(lab, 2) == ids
            lab.api("conversation", action="unpair", project="a", device_id=device["device_id"])
            receipt(lab, token, req, code=401)
            receipt(lab, token, other_req, code=401)
            revoked(lab, ids, notes)
        else:
            work(lab, LEADER, "submit", id=root, attempt=attempt, evidence=nonce())
            assert lab.board()["orders"][0]["state"] == "SUBMITTED"
            if case == "V17":
                # Kill only this disposable daemon immediately after the
                # submission response. No claim about the exact publish phase.
                daemon.kill()
                daemon.wait(timeout=5)
                ids = None
            else:
                ids = visible(lab, 1)
                query = request(lab, dict(kind="query"))
                assert lab.request("conversation", query, token=token)
                assert visible(lab, 1) == ids
            if case == "V18":
                lab.write(action="rework", id=root, note=nonce())
                claim = work(lab, LEADER, "start", id=root)
                work(lab, LEADER, "submit", id=root, attempt=claim["attempt"], evidence=nonce())
                second = visible(lab, 2)
                assert ids == second[:1] and claim["attempt"] != attempt
                lab.write(action="accept", id=root, note=nonce())
                assert lab.board()["orders"][0]["state"] == "ACCEPTED"
                assert records(lab, """SELECT state FROM order_events
                    WHERE kind='root_submitted' ORDER BY seq""") == [("superseded",), ("accepted",)]
                ids = second
                assert [c["order_receipt"]["status"] for c in cards(lab)] == ["superseded", "accepted"]
    for _ in range(2):
        with lab.serve():
            if case == "V19":
                revoked(lab, ids, notes)
                receipt(lab, token, req, code=401)
            else:
                current = visible(lab, 2 if case == "V18" else 1)
                if ids is not None:
                    assert current == ids
                ids = current
                assert lab.request("conversation", req, token=token)["order_id"] == root
            assert not records(lab, "SELECT order_id FROM work_runs")
    print(case, "protocol only. Checked resident receipts and two restarts. No model or elapsed-time claim.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--case", required=True, choices=("V16", "V17", "V18", "V19"))
    args = parser.parse_args()
    with isolated() as sandbox:
        exercise(sandbox, args.case)
