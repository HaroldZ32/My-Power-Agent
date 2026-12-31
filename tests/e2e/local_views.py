"""Local terminal regression. Only navigation, profile updates and daemon boundaries."""
from contextlib import ExitStack
from pathlib import Path
from tempfile import TemporaryDirectory

from roadmap_lab import Lab, nonce
from terminal_lab import Terminal


def exercise(root):
    lab = Lab(root)
    with ExitStack() as stack:
        server = stack.enter_context(lab.serve())
        lab.new_project("a")
        lab.spawn("8974")
        ui = stack.enter_context(Terminal(lab).open("zh", 115, 32))
        ui.project_view()
        ui.keys("C-d")
        ui.wait("联系人")
        ui.type("8974")
        ui.keys("Enter")
        ui.wait("仅此人", also=("Seat8974",), absent=("处理中…",))
        print("workbench and direct", flush=True)
        ui.keys("C-d")
        ui.wait("联系人", also=("Seat8974",))
        review = lab.api("people", action="preview_rename", id="8974", display_name="Current8974")
        lab.api("people", request_id=nonce(), **review["apply"])
        ui.wait("Current8974", also=("仅此人",), absent=("Seat8974", "联系人"))
        print("scope changed during contact selection", flush=True)
        server.terminate()
        server.wait(8)
        ui.wait("连接中断", absent=("Current8974", "Seat8974"))
        server = stack.enter_context(lab.serve())
        ui.keys("C-r")
        ui.wait("Current8974", also=("仅此人",), absent=("连接中断",))
        print("authorized after reconnect", flush=True)
        ui.keys("Escape")
        ui.wait("本机工作台", absent=("Current8974", "仅此人"))
        server.terminate()
        server.wait(8)
        ui.wait("连接中断", absent=("Current8974",))
        stack.enter_context(lab.serve())
        ui.keys("C-r")
        ui.wait("本机工作台", absent=("连接中断", "仅此人", "处理中…"))
        print("workbench restored across restart", flush=True)


if __name__ == "__main__":
    with TemporaryDirectory(prefix="mpa-views-") as home:
        exercise(Path(home))
