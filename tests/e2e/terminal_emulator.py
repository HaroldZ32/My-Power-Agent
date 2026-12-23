"""Optional Linux check of the actual Konsole renderer in a private Xvfb.

Needs xvfb-run, xauth, dbus-run-session, Konsole, tmux and Pillow with XCB.
No desktop display, session bus, personal profile or login is inherited.
"""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import time

from roadmap_lab import BINS, Lab
from terminal_lab import Terminal


def capture():
    from PIL import ImageGrab

    root = Path.home()
    lab = Lab(root)
    lab.env.update(TERM="xterm-256color", COLORTERM="truecolor", MPA_HOST_MODE="off")
    pref = root / ".config/mpa/theme"
    pref.parent.mkdir(parents=True, exist_ok=True)
    with lab.serve():
        lab.new_project("a")
        for agent in ("8791", "8792"):
            lab.spawn(agent)
            lab.write(action="join", agent=agent, harness="codex")
        lab.write(action="leader", agent="8791")
        for theme, page, focus in (
                ("dark", (14, 21, 32), (85, 218, 201)),
                ("light", (248, 250, 253), (0, 91, 88)),
                ("high-contrast", (0, 0, 0), (100, 255, 241))):
            pref.write_text(theme + "\n")
            with Terminal(lab).open("zh", 92, 27) as tty:
                tty.project_view()
                tty.run("set-option", "status", "off")
                tty.run("set-option", "-as", "terminal-features", ",xterm*:RGB")
                tty.type("/")
                tty.wait("›")
                with subprocess.Popen(["konsole", "--separate", "--nofork",
                                       "--hide-menubar", "--hide-tabbar",
                                       "-e", *tty.args, "attach-session"], cwd=root) as process:
                    try:
                        for menu in ("commands", "people"):
                            if menu == "people":
                                tty.keys("Escape")
                                tty.wait("Enter 发送", absent=("Esc 取消",))
                                tty.type("@")
                                tty.wait("@8791", also=("@8792",))
                                tty.keys("Down")
                            # Let the emulator's transient geometry overlay expire.
                            time.sleep(1.6 if menu == "commands" else .35)
                            deadline = time.monotonic() + 12
                            while True:
                                assert process.poll() is None, ("Konsole closed", process.returncode)
                                image = ImageGrab.grab(xdisplay=os.environ["DISPLAY"])
                                counts = {color: n for n, color in image.getcolors(65536)}
                                background = counts.get(page, 0)
                                selected = counts.get(focus, 0)
                                # Require a wide focus stripe, not just an accent in the header.
                                px = image.load()
                                stripe = max(sum(px[x, y] == focus for x in range(0, image.width, 5))
                                             for y in range(0, image.height, 3))
                                if background > 20000 and selected > 1000 and stripe > 45:
                                    break
                                assert time.monotonic() < deadline, (theme, menu, background, selected)
                                time.sleep(.15)
                            if "MPA_TEST_RENDER_DIR" in os.environ:
                                name = f"{theme}-{menu}.png"
                                image.save(Path(os.environ["MPA_TEST_RENDER_DIR"]) / name)
                            view = tty.run("capture-pane", "-p")
                            assert "›" in view
                            if menu == "people":
                                assert any("›" in line and "@8792" in line for line in view.splitlines())
                            print(theme, menu, "background", background, "focus", selected, flush=True)
                    finally:
                        process.terminate()
                        try:
                            process.wait(timeout=5)
                        except subprocess.TimeoutExpired:
                            process.kill()
                            process.wait()


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="mpa-colors-") as tmp:
        runtime = Path(tmp) / "runtime"
        runtime.mkdir(mode=0o700)
        env = dict(PATH=os.environ["PATH"], HOME=tmp, XDG_RUNTIME_DIR=str(runtime),
                   LANG="C.UTF-8", QT_QPA_PLATFORM="xcb", MPA_E2E_BIN_DIR=str(BINS))
        if len(sys.argv) > 1:
            folder = Path(sys.argv[1]).resolve()
            folder.mkdir(mode=0o700)
            env["MPA_TEST_RENDER_DIR"] = str(folder)
        subprocess.run(["xvfb-run", "-a", "-s", "-screen 0 1152x720x24 -nolisten tcp",
                        "dbus-run-session", "--", sys.executable, "-B", "-c",
                        "from terminal_emulator import capture; capture()"],
                       cwd=Path(__file__).resolve().parent, env=env, check=True, timeout=90)
