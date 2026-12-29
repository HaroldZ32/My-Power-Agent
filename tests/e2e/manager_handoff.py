"""Protocol checks for reply loss and dispatch registration. No model session."""
import argparse
import http.client
import json

from dispatch_replay import device_races, independent_goals
from project_protocol import create, isolated, pair, project, receipt, records, review
from roadmap_lab import nonce


def discard_response(lab, token, req):
    conn = http.client.HTTPConnection(lab.address, timeout=10)
    try:
        conn.request("POST", "/api/v1/conversation", json.dumps(req),
                     {"Authorization": "Bearer " + token, "Content-Type": "application/json"})
        # Wait for commit, then close without consuming the business receipt.
        with conn.getresponse() as response:
            assert response.status == 200, response.status
    finally:
        conn.close()


def registered(lab):
    with lab.serve():
        project(lab, manager=True)
        token = pair(lab, "create", "confirm")["token"]
        req = review(lab, token, create(lab, review="before_dispatch"))
        discard_response(lab, token, req)
        pending = receipt(lab, token, req)
        assert pending["status"] == "waiting" and pending["operation_id"] == req["operation_id"]
        assert not records(lab, "SELECT operation FROM dispatch_attempts")
        lab.write(action="automatic", on=True)
        dispatched = lab.request("conversation", req, token=token)
        # The independent queue may have already observed the disabled host.
        assert dispatched["status"] == "dispatched_to_manager" or dispatched.get("blocked") == "manager_offline"
        assert dispatched["operation_id"] == pending["operation_id"]
        sql = "SELECT operation, attempt, state FROM dispatch_attempts WHERE action='manager'"
        [(operation, attempt, state)] = records(lab, sql)
        assert operation == pending["operation_id"] and attempt and state == "reserved"
    with lab.serve():
        offline = lab.until(lambda: receipt(lab, token, req),
                            lambda r: r.get("blocked") == "manager_offline", timeout=4)
        assert offline["status"] == "waiting"
        assert lab.request("conversation", req, token=token) == offline
        assert receipt(lab, token, req)["operation_id"] == operation
        assert records(lab, sql) == [(operation, attempt, state)]
        assert not lab.board()["orders"]
        print("V01 protocol only. One manager reservation after lost reply, execution grant and restart.")


def issued(lab):
    with lab.serve():
        project(lab)
        token = pair(lab, "create", "confirm")["token"]
        req = review(lab, token, create(lab, dispatch="hold", review="before_dispatch"))
        discard_response(lab, token, req)
    with lab.serve():
        ack = receipt(lab, token, req)
        assert ack["status"] == "done" and ack["operation_id"] == req["operation_id"]
        for _ in range(2):
            replay = lab.request("conversation", req, token=token)
            assert replay["operation_id"] == ack["operation_id"] and replay["order_id"] == ack["order_id"]
        lab.request("conversation", dict(req, operation=dict(req["operation"], outcome=nonce())),
                    token=token, code=409)
        assert [o["id"] for o in lab.board()["orders"]] == [ack["order_id"]]
        print("V01 protocol only. Lost reply, restart and approved retry produced one root.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--case", choices=["V01", "V02", "V03"], required=True)
    parser.add_argument("--registration", action="store_true")
    args = parser.parse_args()
    if args.registration and args.case != "V01":
        parser.error("--registration only applies to V01")
    with isolated() as sandbox:
        {"V01": registered if args.registration else issued,
         "V02": independent_goals, "V03": device_races}[args.case](sandbox)
