"""V5/V9. Review a meeting and its live question in a private conversation."""
from contextlib import ExitStack
from pathlib import Path
import re
import tempfile

from assignment_chat import LEAD, DEV, OTHER, seats
from personal_tools import setup, say, turns
from plan_lab import approve, pending, proposed, send
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal

OPEN = dict(reserve_decision=True, action="open", project="a", topic="Login contract", question="How many attempts?",
            impact="Changes the login verifier", options=["Three", "Five"])
AMEND = dict(action="amend", project="a", question="Per device?", impact="Changes account lockout",
             options=["One device", "Across devices"])


def lookup(api, messages, names):
    prompt = str(messages)
    if "verified" in prompt and "awaiting_answer" in prompt:
        assert "Across devices" in prompt and "Per device?" in prompt
        assert "display_names" not in prompt and "invitation" not in prompt
        assert not re.search(r"""["'](?:calls|max_calls|max_rounds|round_seconds|timeout_seconds)["']\s*:""",
                             prompt.replace("\\", ""))
        return "VERIFIED-REVISION"
    return "chat_lookup", dict(view="meetings", project="a")


def exercise(lab):
    with ExitStack() as stack:
        engine = lab.account(stack, "engineering", LEAD, "pi")
        api = setup(lab, stack, proposed)
        api.tool = "chat_meeting"
        lab.profile("engineering")
        seats(lab)
        lab.write(action="create", outcome="Login", scope="Account", acceptance="Verify lockout",
                  dispatch_intent="hold", hold=True)
        b = lab.board()
        uid = b["instance"]
        meetings = lambda: lab.work(action="meeting.list", expected_instance=uid)["items"]
        with Terminal(lab).open("zh", 136, 45) as tty:
            send(api, tty, "a 的登录任务开个会，先讨论允许试几次，我来拍板。", **OPEN)
            req = pending(lab, tty)
            tty.wait("发起会议", also=("Login contract", "How many attempts?", "冻结名单", LEAD, DEV, "决定权保留给你"))
            assert not meetings() and lab.board()==b
            tty.keys("n")
            tty.wait("已拒绝")
            assert not meetings() and lab.board()==b
            send(api, tty, "还是按刚才的想法开会，锁定重试次数。", **OPEN)
            req = pending(lab, tty)
            decision = approve(lab, api, tty, req)
            placed, = meetings()
            assert placed["meeting_id"] == decision["result"]["meeting"]
            assert placed["question"]["revision"]==1 and placed["question"]["options"]==OPEN["options"]
            assert set(placed["display_names"])=={LEAD,DEV} and engine.posts==0
            lab.spawn(OTHER)
            lab.write(action="join", agent=OTHER, harness="pi", profile_id="engineering", revision=1)
            send(api, tty, "换个讨论问题，改为只锁一台还是所有设备。", **AMEND)
            req = pending(lab, tty)
            tty.wait("修订问题", also=("Per device?", "Across devices", "原答案与按钮失效"))
            assert req["effect"]["review"]["prior"]["question"]==placed["question"]
            assert meetings()[0]["question"]==placed["question"]
            assert approve(lab, api, tty, req)["result"]["question_revision"]==2
            changed, = meetings()
            assert set(changed["display_names"])=={LEAD,DEV}
            assert changed["question"]["options"]==AMEND["options"]
            stale=dict(action="meeting.decide", meeting_id=placed["meeting_id"], question_id=placed["question"]["question_id"],
                       revision=1, choice="A", expected_instance=uid, request_id=nonce())
            lab.request("projects/a/work", stale, code=409)
            assert not meetings()[0]["question"]["decision"]
            api.script = lookup
            say(tty, "现在 a 的会议在讨论什么？")
            review = lab.env.get("MPA_SECRETARY_REVIEW_READS") == "1"
            if review:
                tty.wait("在议会议问题和候选项", also=("每次最多 3 场",), timeout=30)
                permission, = turns(lab)["pending"]
                assert permission["resource"]["view"] == "meetings"
                tty.keys("1", "Enter")
            tty.wait("VERIFIED-REVISION", absent=("正在回复",), timeout=30)
            page = turns(lab)
            assert not page["pending"] and page["items"][-1]["starts"] == (2 if review else 1)
            assert meetings()[0] == changed
            api.script = proposed
            send(api, tty, "a 登录会议采用跨设备计数。", action="decide", project="a", choice=2)
            req = pending(lab, tty)
            tty.wait("答复会议", also=("你的决定  Across devices", "Per device?"))
            assert not meetings()[0]["question"]["decision"]
            assert approve(lab, api, tty, req)["completed"][0]["selection"]=="Across devices"
            decided, = meetings()
            assert decided["question"]["decision"]["selection"]=="Across devices" and "calls" not in decided
            send(api, tty, "取消 a 这次登录会议。", action="cancel", project="a", meeting="Login")
            req = pending(lab, tty)
            tty.wait("取消会议", also=("相关任务仍待解决", "原答复  Across devices"))
            assert approve(lab, api, tty, req)["result"]["phase"]=="CANCELLED"
            assert not turns(lab)["pending"] and not engine.posts and "manual" in lab.board()["orders"][0]["blockers"]
            print("V9 meeting rejected, frozen pair, replaced question, stale choice refused, answered then cancelled",
                  api.posts, "Pi requests")


if __name__=="__main__":
    for review in (False, True):
        with tempfile.TemporaryDirectory(prefix="mpa-mtg-") as root:
            exercise(Lab(Path(root), review_reads=review))
