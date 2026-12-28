"""M68 E6. Cross-project governance through the default home and an isolated Pi loopback."""
from contextlib import ExitStack
from pathlib import Path
import tempfile
import time

from personal_tools import model_input, setup, turns
from plan_lab import approve, pending, proposed, send
from roadmap_lab import Lab
from terminal_lab import Terminal


def exercise(lab):
    def script(api, messages, names):
        assert "chat_governance" in str(names)
        if api.tool == "chat_lookup":
            continuation = model_input(messages).get("continuation") or {}
            if continuation.get("state") == "verified":
                api.read = continuation
                return f"CHECKED-{api.number}"
        return proposed(api, messages, names)

    with ExitStack() as stack:
        api = setup(lab, stack, script)
        for project in ("caller", "provider"):
            lab.new_project(project)
        lab.spawn("8421")
        lab.write("provider", action="join", agent="8421", harness="pi")
        lab.write("provider", action="leader", agent="8421")
        with Terminal(lab).open("zh", 140, 42) as tty:
            def plan(text, **args):
                api.tool = "chat_governance"
                send(api, tty, text, **args)
                return pending(lab, tty)

            def read(text, **args):
                api.tool = "chat_lookup"
                send(api, tty, text, **args)
                tty.wait("读取许可", also=("允许一次",), timeout=30)
                request, = turns(lab)["pending"]
                assert not request["session_allowed"]
                tty.keys("1", "Enter")
                tty.wait(f"CHECKED-{api.number}", absent=("正在回复",), timeout=30)
                return api.read["items"]

            grant = dict(action="relation_grant", project="caller", provider="provider",
                         module="gateway", applies_to="v1", permissions=["contract", "report", "receipt"],
                         expires_ms=int(time.time() * 1000) + 600000)
            text = "请为 caller 和 provider 建立 gateway 合同、报告和回执关系，十分钟后过期。"
            plan(text, **grant)
            tty.wait("授权项目关系", also=("provider", "caller"))
            tty.keys("n")
            tty.wait("已拒绝")
            assert not lab.work("caller", action="relation.list")["items"]

            original = plan(text, **grant)
            lab.write("provider", action="priority", priority=17)
            tty.keys("1", "Enter")
            tty.wait("旧版已失效", timeout=30)
            revised, = turns(lab)["pending"]
            assert revised["replaces"] == original["id"]
            assert not lab.work("caller", action="relation.list")["items"]
            link = approve(lab, api, tty, revised)["result"]["object_id"]
            links = read("请查 provider 的授权范围。", project="provider", view="relations")
            assert links[0]["id"] == link
            req = plan("请给 provider 报告接口异常，调用方是 caller。",
                       project="caller", action="issue_report", relation=link,
                       category="contract", actual="BAD-GATEWAY", expected="OK",
                       reproduce="Send request", impact="Blocked")
            issue = approve(lab, api, tty, req)["result"]["object_id"]
            issues = read("请查 provider 的待处理问题。", project="provider", view="issues")
            assert issues[0]["id"] == issue and issues[0]["actual"] == "BAD-GATEWAY"

            req = plan("授权 provider 建立这个问题的修复目标。", action="issue_authorize",
                       project="provider", id=issue, serial=1, round=1)
            assert not lab.board("provider")["orders"]
            receipt = approve(lab, api, tty, req)
            assert receipt["result"]["status"] == "FIXING"
            assert lab.board("provider")["orders"][0]["id"] == receipt["result"]["repair_goal"]
            req = plan("请收回 caller 的这项授权。", action="relation_revoke", project="caller", id=link)
            assert approve(lab, api, tty, req)["result"]["status"] == "REVOKED"
            issues = read("撤权后再核对问题状态。", project="provider", view="issues")
            assert issues[0]["state"] == "MANUAL" and "BAD-GATEWAY" not in str(issues)
            req = plan("发布 provider 的接口说明。", project="provider", action="kb_seed",
                       entry=dict(kind="contract", title="Gateway", content="Success requires OK",
                                  basis="Specification", modules=["gateway"], applies_to="v1"))
            doc = approve(lab, api, tty, req)["result"]["object_id"]
            req = plan("把 provider 接口说明标为待核对。", project="provider", action="kb_flag",
                       id=doc, revision=1, note="Verify next revision")
            assert approve(lab, api, tty, req)["result"]["status"] == "NEEDS_REVIEW"
            docs = read("查一下待复核的项目知识。", view="project_knowledge",
                        project="provider", knowledge_state="NEEDS_REVIEW")
            assert docs[0]["id"] == doc and docs[0]["revision"] == 1
            print("E6 relation, issue authorization, revocation, knowledge and scoped reads passed")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="mpa-e6-") as tmp:
        exercise(Lab(Path(tmp), review_reads=True))
