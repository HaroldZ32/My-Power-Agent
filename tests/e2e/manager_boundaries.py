"""Protocol checks for review ownership and appointment changes. No host."""
import argparse

from dispatch_replay import independent_goals
from project_protocol import MEMBER, create, isolated, pair, project, records, request, review


def review_devices(lab):
    """An unsuccessful remote confirmation leaves the original decision open."""
    with lab.serve():
        project(lab)
        reviewer = pair(lab, "confirm")["token"]
        first = pair(lab, "create", "confirm")["token"]
        second = pair(lab, "create", "confirm")["token"]
        for source, other in [(None, reviewer), (first, second)]:
            before = lab.board()
            req = create(lab, dispatch="hold", review="before_dispatch")
            confirm = review(lab, source, req)
            lab.request("conversation", confirm, token=other, code=403 if source is None else 409)
            assert not records(lab, "SELECT op FROM secretary_requests WHERE op=?", confirm["operation_id"])
            assert review(lab, source, req) == confirm and lab.board() == before
            receipt = lab.request("conversation", confirm, token=source)
            assert receipt["status"] == "done" and lab.request("conversation", confirm, token=source) == receipt
            lab.request("conversation", confirm, token=other, code=403 if source is None else 409)
            orders = lab.board()["orders"]
            assert orders[-1]["id"] == receipt["order_id"] and len(orders) == len(before["orders"]) + 1
        print("V03 protocol only. Failed remote confirmations left local and paired reviews intact.")


def requested_review(lab):
    with lab.serve():
        project(lab, manager=True)
        token = pair(lab, "create", "confirm")["token"]
        lab.write(action="automatic", on=True)
        req = create(lab, review="before_dispatch")
        declined = review(lab, token, req, approve=False)
        assert not records(lab, "SELECT operation FROM dispatch_attempts")
        rejected = lab.request("conversation", declined, token=token)
        assert rejected["status"] == "declined"
        assert lab.request("conversation", declined, token=token) == rejected
        lab.request("conversation", dict(declined, approve=True), token=token, code=409)
        assert not records(lab, "SELECT operation FROM dispatch_attempts")
        assert not lab.board()["orders"]
        print("V04 protocol only. Declined review could not start a manager or a root.")


def intake_reuse(lab):
    with lab.serve():
        project(lab)
        token = pair(lab, "create")["token"]

        def member():
            query = request(lab, dict(kind="query"))
            [candidate] = lab.request("conversation", query, token=token)["candidates"]
            return candidate["assignee_ref"]

        bound = member()
        req = create(lab, dispatch="hold", assignee_ref=bound)
        lab.request("conversation", req, token=pair(lab, "create")["token"], code=409)
        lab.write(action="leave", agent=MEMBER)
        lab.write(action="join", agent=MEMBER, harness="pi")
        current = member()
        assert bound != current
        lab.request("conversation", req, token=token, code=409)
        assert not lab.board()["orders"]
        for fields in (dict(assignee_ref=current), {}):
            accepted = create(lab, dispatch="hold", **fields)
            result = lab.request("conversation", accepted, token=token)
            assert result["status"] == "done" and result == lab.request("conversation", accepted, token=token)
        assert len(lab.board()["orders"]) == 2
        print("V06 protocol only. Old and cross-device references rejected. Current and unrelated items issued.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    scenarios = {"V02": independent_goals, "V03": review_devices,
                 "V04": requested_review, "V06": intake_reuse}
    parser.add_argument("--case", choices=scenarios, required=True)
    with isolated() as sandbox:
        scenarios[parser.parse_args().case](sandbox)
