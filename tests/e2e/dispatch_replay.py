"""Concurrent and independent submissions via paired HTTP. No simulated model."""
from concurrent.futures import ThreadPoolExecutor
import threading

from project_protocol import MEMBER, create, pair, project, records
from roadmap_lab import nonce


def independent_goals(lab):
    with lab.serve():
        project(lab)
        token = pair(lab, "create")["token"]
        first = create(lab, dispatch="hold")
        second = dict(first, request_id=nonce())
        left, right = [lab.request("conversation", req, token=token) for req in (first, second)]
        assert left["status"] == right["status"] == "done"
        assert left["operation_id"] != right["operation_id"] and left["order_id"] != right["order_id"]
        assert len(lab.board()["orders"]) == 2
        assert all(o["outcome"] == first["operation"]["outcome"] for o in lab.board()["orders"])
        lab.request("conversation", dict(first, operation=dict(first["operation"], outcome=nonce())),
                    token=token, code=409)
        dependent = create(lab, dispatch="hold", after=[dict(operation_id=left["operation_id"], receipt="submitted")])
        waiting = lab.request("conversation", dependent, token=token)
        assert waiting["status"] == "waiting" and waiting["blocked"] == "dependency_receipt_required"
        lab.request("conversation", dependent, token=pair(lab, "create")["token"], code=409)
    with lab.serve():
        for req, result in [(dependent, waiting), (second, right), (first, left)]:
            assert lab.request("conversation", req, token=token) == result
        assert len(lab.board()["orders"]) == 2
        assert records(lab, "SELECT count(*) FROM order_dispatch") == [(2,)]
        print("V02 protocol only. Same outcome, independent requests and single-device dependency verified.")


def device_races(lab):
    """V03. Request keys are in device namespaces. Operation references are scoped."""
    with lab.serve():
        project(lab)
        uid = lab.board()["instance"]
        phone, tablet = pair(lab, "create"), pair(lab, "create")
        key = nonce()
        caps = lab.api("conversation", project="a", action="capabilities")
        assert "conversation.actions.v2" in caps["capabilities"]
        req = dict(project="a", action="work.submit", requires="conversation.actions.v2", request_id=key,
                   expected_instance=uid, expected_policy_version=caps["policy_version"],
                   operation=dict(kind="create", work_kind="read_only", outcome=nonce(), dispatch="hold"))
        first_posts = threading.Barrier(3)

        def submit(_index):
            first_posts.wait(timeout=15)
            return lab.request("conversation", req, token=phone["token"])

        with ThreadPoolExecutor(max_workers=3) as pool:
            first, *duplicates = pool.map(submit, range(3))
        assert all(d["order_id"] == first["order_id"] and d["operation_id"] == first["operation_id"]
                   for d in duplicates)
        left = first
        right = lab.request("conversation", req, token=tablet["token"])
        assert left["status"] == right["status"] == "done"
        assert left["order_id"] != right["order_id"] and left["operation_id"] != right["operation_id"]
        assert "_dispatch_source" not in left
        lab.request("conversation", dict(req, operation=dict(req["operation"], outcome=nonce())), token=phone["token"], code=409)
        lab.write(action="leader", agent=MEMBER)
        ref = dict(action="receipt", project="a", request_id=key)
        assert lab.request("conversation", ref, token=tablet["token"])["operation_id"] == right["operation_id"]
        barrier = threading.Barrier(6)

        def retry(index):
            barrier.wait(timeout=15)
            if index % 2 == 0:
                return lab.request("conversation", req, token=phone["token"])
            return lab.request("conversation", ref, token=phone["token"])

        with ThreadPoolExecutor(max_workers=6) as pool:
            replies = list(pool.map(retry, range(6)))
        assert all(r["operation_id"] == left["operation_id"] and r["order_id"] == left["order_id"]
                   for r in replies)
        assert len(lab.board()["orders"]) == 2
        rows = records(lab, """SELECT s.device,s.request,o.order_id FROM order_dispatch o
                         JOIN dispatch_sources s ON s.id=o.source ORDER BY o.created_ms""")
        assert {d for d, _, _ in rows} == {phone["device_id"], tablet["device_id"]}
        assert {k for _, k, _ in rows} == {key}
        local = lab.api("conversation", **req)
        assert local["order_id"] not in {left["order_id"], right["order_id"]}
        assert lab.api("conversation", **req)["order_id"] == local["order_id"]
        assert len(lab.board()["orders"]) == 3
        lab.api("conversation", action="unpair", project="a", device_id=phone["device_id"])
        lab.request("conversation", req, token=phone["token"], code=401)
        lab.request("conversation", dict(req, request_id=nonce()), token=phone["token"], code=401)
        assert len(lab.board()["orders"]) == 3
        lab.invoke("mpa_project", "delete", "--name", "a", "--force")
        (lab.home / "input-a").rename(lab.home / "prior-a")
        lab.new_project("a", {"check.txt": "replacement"})
        assert lab.board()["instance"] != uid
        fresh = pair(lab, "create")
        lab.request("conversation", ref, token=fresh["token"], code=404)
        lab.request("conversation", req, token=tablet["token"], code=401)
        assert not lab.board()["orders"]
        print("V03 protocol only.", dict(independent_orders=len({left["order_id"], right["order_id"], local["order_id"]}),
                          concurrent_first_posts=1+len(duplicates),
                          authorized_retries=len(replies), prior_owners_revoked=True,
                          recreated_project_roots=0))
