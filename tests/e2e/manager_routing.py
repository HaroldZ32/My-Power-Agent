"""Structured routing checks. V05 requires an independent generator and an operator."""
import argparse
from pathlib import Path

from manager_boundaries import intake_reuse
from project_protocol import create, isolated, pair, project, records, review


def roles(lab):
    with lab.serve():
        project(lab, manager=False)
        mobile, viewer = pair(lab, "create"), pair(lab)
        before = lab.board()
        base = create(lab)
        lab.request("conversation", base, token=viewer["token"], code=403)
        local = lab.api("conversation", **base)
        remote = lab.request("conversation", base, token=mobile["token"])
        for reply in (local, remote):
            assert reply["status"] == "waiting" and reply["blocked"] == "manager_authorization_required"
            assert "_dispatch_source" not in reply and "_manager" not in reply
        assert local["operation_id"] != remote["operation_id"]
        assert lab.api("conversation", **base) == local
        assert lab.request("conversation", base, token=mobile["token"]) == remote
        direct = create(lab, route="leader", dispatch="hold")
        lab.request("conversation", direct, token=mobile["token"], code=403)
        assert lab.board() == before and not records(lab, "SELECT operation FROM dispatch_attempts")
        issued = lab.api("conversation", **direct)
        assert issued["status"] == "done" and issued["execution"] == "hold"
        assert lab.board()["orders"][-1]["id"] == issued["order_id"]
        print("V04 protocol only. An unconfigured manager stayed blocked. Only local admin bypassed routing.")


def many(lab):
    with lab.serve():
        project(lab)
        token = pair(lab, "create", "confirm")["token"]
        roots = set()
        for i in range(65):
            req = create(lab, dispatch="hold")
            if i < 9:
                req["operation"]["review"] = "before_dispatch"
                req = review(lab, token, req)
            result = lab.request("conversation", req, token=token)
            assert result == lab.request("conversation", req, token=token)
            roots.add(result["order_id"])
        assert len(roots) == 65 and {o["id"] for o in lab.board()["orders"]} == roots
        print("V07 protocol only. One grant, 65 API orders, nine confirmed and every request replayed.")


def isolation(lab):
    with lab.serve():
        project(lab)
        lab.new_project("other")
        mobile = pair(lab, "create")
        for permissions in (["automatic", "confirm"], ["automatic", "confirm", "model"]):
            token = pair(lab, *permissions)["token"]
            req = create(lab)
            req.update(action="work.preview", operation=dict(kind="automatic", on=True,
                       expected_version=lab.board()["version"]))
            lab.request("conversation", req, token=token, code=409)
        cross = dict(create(lab), project="other", expected_instance=lab.board("other")["instance"])
        lab.request("conversation", cross, token=mobile["token"], code=403)
        assert not lab.board("other")["orders"] and not lab.board()["orders"]
        assert not records(lab, "SELECT operation FROM dispatch_attempts")
        print("V08 protocol only. Cross-project access and paired execution grants denied.")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    cases = {"V04": roles, "V06": intake_reuse, "V07": many, "V08": isolation}
    parser.add_argument("--case", choices=[*cases, "V05"], required=True)
    parser.add_argument("--live", action="store_true")
    parser.add_argument("--language", choices=["zh", "en"])
    parser.add_argument("--scenario", choices=["discussion", "read-only", "change", "follow-up"])
    parser.add_argument("--generator-home", type=Path)
    parser.add_argument("--product-home", type=Path)
    parser.add_argument("--model")
    args = parser.parse_args()
    if args.case == "V05":
        if not all((args.live, args.language, args.scenario, args.generator_home, args.product_home, args.model)):
            parser.error("V05 requires --live, --language, --scenario, --generator-home, --product-home and --model")
        from live_routing import run
        run(args)
    else:
        if args.live:
            parser.error("Only V05 can use --live")
        with isolated() as sandbox:
            cases[args.case](sandbox)
