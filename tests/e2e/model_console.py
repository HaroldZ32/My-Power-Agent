"""Exercise the model settings menu through a real bilingual terminal."""
from pathlib import Path
import re
import shutil
import tempfile

import pexpect

from roadmap_lab import BINS, Lab


def exercise(lab, language, dimensions):
    lab.env.update(TERM="xterm-256color", MPA_HOST_MODE="off", MPA_PI_BIN=shutil.which("true"))
    with lab.serve():
        lab.new_project("a")
        for agent in ("8621", "8622", "8623"):
            lab.spawn(agent)
            lab.write(action="join", agent=agent, harness="pi")
        lab.write(action="leader", agent="8621")
        before = lab.board()
        child = pexpect.spawn(str(BINS / "mpa"), ["--lang", language], env=lab.env, cwd=str(lab.home),
                              encoding="utf-8", dimensions=dimensions, timeout=10)

        def expect(en, zh):
            label = en if language == "en" else zh
            # Full-width glyphs are positioned with individual cursor movements.
            child.expect(r"(?:\x1b\[[0-9;?]*[A-Za-z])*".join(map(re.escape, label)))

        try:
            expect("Conversation", "对话")
            child.send("/project\r\x1b[B\r")
            expect("Try", "试")
            child.send("\x1b[Z")
            child.send("\x1b[B" * 3 + "\r")
            expect("On demand", "按需席位")
            child.send("n")
            expect("Blank model", "模型留空")
            child.send("daily\rDaily\rpi\rfixture/test\r\r")
            expect("New settings", "保存后需")
            assert lab.api("models", action="list")["profiles"] == []
            child.send("Y")
            expect("Saved", "已保存")
            assert lab.api("models", action="list")["profiles"][0]["model"] == "fixture/test"
            # Select all three, excluding the Leader.
            child.send("a \t\r")
            expect("Review changes", "核对改动")
            child.send("n")
            expect("Profiles", "模型实例")
            assert lab.board()["version"] == before["version"]
            child.send("\r")
            expect("Review changes", "核对改动")
            child.send("Y")
            expect("batch", "批次")
            b = lab.board()
            assert b["version"] == before["version"] + 1
            assert b["seats"]["8621"] == before["seats"]["8621"]
            assert all(b["seats"][a]["profile_id"] == "daily" for a in ("8622", "8623"))
            child.send("q")
            expect("Refreshed", "已刷新")
            child.send("q")
            child.expect(pexpect.EOF)
            print(language, f"{dimensions[1]}x{dimensions[0]}", "daily@1, cancel then apply 2/3, v",
                  b["version"])
        except (pexpect.TIMEOUT, pexpect.EOF) as err:
            raise AssertionError(f"{language} terminal: {child.before[-800:]!r}") from err
        finally:
            child.close(force=True)


if __name__ == "__main__":
    for lang, size in [("en", (16, 48)), ("zh", (12, 32))]:
        with tempfile.TemporaryDirectory(prefix="models-ui-") as home:
            exercise(Lab(Path(home)), lang, size)
