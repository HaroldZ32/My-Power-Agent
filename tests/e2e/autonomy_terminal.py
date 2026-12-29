"""Bilingual V06/V10 evidence from the normal Home, Work and Schedule screens."""
import argparse
from contextlib import ExitStack
import json
from pathlib import Path
from tempfile import TemporaryDirectory

from autonomy_legacy import LegacyLab
from manager_routing import Dispatch, MANAGER, personnel, records
from terminal_lab import Terminal


def save(tty, folder, action, expected, absent=()):
    frame = tty.wait(expected[0], also=expected[1:], absent=absent)
    with (folder / f"{action}-{tty.lang}.txt").open("x", encoding="utf8") as output:
        output.write(frame)


class Reviews(Dispatch):
    def wait(self, **kwargs):
        turn, pending = super().wait(**kwargs)
        if not pending and self.api.tool == "chat_order":
            assert turn["business"]["state"] == "done"
            action = self.api.params["action"]
            for lang in ("zh", "en"):
                zh = lang == "zh"
                with Terminal(self.lab).open(lang, 134, 42) as tty:
                    save(tty, self.frames, action, [
                        "总经理已办理" if zh else "Handled by manager", f"#{MANAGER}",
                        "· " + action + " ·", turn["business"]["id"]],
                        absent=["方案核对" if zh else "Review plan"])
        return turn, pending

    def decide(self, request, decision):
        assert decision == "deny"
        appointment_count = len(request["effect"]["personnel_changes"])
        hiring = request["tool"] == "chat_staffing"
        issuer = MANAGER if hiring else self.api.owner
        for lang in ("zh", "en"):
            zh = lang == "zh"
            title = ("总经理" if zh else "Manager") if hiring else ("秘书" if zh else "Secretary")
            markers = [
                ("方案核对 · " if zh else "Review plan · ") + title + f" #{issuer}",
                ("提案人  " if zh else "Proposed by  ") + title + f" #{issuer}",
                ("涉及任职  " if zh else "Appointments affected  ") + str(appointment_count)]
            if hiring:
                markers.extend([("转交人  秘书" if zh else "Via  Secretary") + f" #{self.api.owner}",
                                ("调度人" if zh else "Dispatcher") + f" #{MANAGER}"])
            with Terminal(self.lab).open(lang, 134, 42) as tty:
                save(tty, self.frames, f"review-{self.sent}", markers,
                     absent=["跨项目协调" if zh else "Cross-project scheduling"])
        return super().decide(request, decision)


def holds(d):
    lab = d.lab
    held, = lab.board("other")["orders"]
    assert held["state"] == "LOCKED" and held["hold"] and lab.board("a")["stopped"]
    before = [lab.board(project) for project in ("a", "other")]
    calls = d.api.posts + d.trace.posts
    for lang in ("zh", "en"):
        zh = lang == "zh"
        with Terminal(lab).open(lang, 134, 42) as tty:
            tty.keys("Tab")
            save(tty, d.frames, "work", [
                "全部工程" if zh else "Projects  1/2",
                "工程已停止" if zh else "Project stopped",
                "待我处理 0" if zh else "Your decisions 0"])
            tty.keys("c")
            save(tty, d.frames, "schedule", [
                held["id"], "工单暂缓" if zh else "Order on hold",
                "解除这张工单的暂缓" if zh else "Release this order's hold",
                "正常等待 1" if zh else "Normal wait 1",
                "待你决定 0" if zh else "For you 0"])
            tty.keys("Escape")
            save(tty, d.frames, "returned", [
                "工程已停止" if zh else "Project stopped"],
                absent=["工单暂缓" if zh else "Order on hold"])
    assert [lab.board(project) for project in ("a", "other")] == before
    assert records(lab, "SELECT count(*) FROM work_runs") == [(0,)]
    assert records(lab, "SELECT count(*) FROM chat_requests") == [(0,)]
    assert d.api.posts + d.trace.posts == calls
    print("AUTONOMY " + json.dumps(dict(user_actions=6, model_requests=0, roots=0, runs=0,
                                        approvals=0, dispatches=0, notifications=0)))


if __name__ == "__main__":
    parser = argparse.ArgumentParser()
    parser.add_argument("--case", choices=["V06", "V10"], required=True)
    parser.add_argument("--report", type=Path, required=True)
    args = parser.parse_args()
    args.report.mkdir(mode=0o700, parents=True)
    with TemporaryDirectory(prefix="autonomy-home-") as home, ExitStack() as stack:
        desk = Reviews(LegacyLab(Path(home)), stack)
        desk.frames = args.report
        desk.bind()
        if args.case == "V06":
            personnel(desk)
        else:
            holds(desk)
