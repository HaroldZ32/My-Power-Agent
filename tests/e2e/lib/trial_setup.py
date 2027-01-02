"""Private child of isolated_trial.py. Run setup and its daemon in one Landlock domain."""
import json
import os
from pathlib import Path
import subprocess
import sys


def main():
    home = Path(os.environ["HOME"])
    pair = tuple(map(int, sys.argv[1:]))
    if len(pair) != 2 or not all(os.isatty(fd) for fd in pair):
        raise RuntimeError("expected a dedicated PTY")
    for line in sys.stdin:
        action = line.strip()
        fds = ()
        if action == "launch":
            cmd = [home / ".local/bin/mpa-try", "projects"]
        elif action in ("check", "apply", "create"):
            cmd = ["/usr/bin/python3", "-I", "-B"]
            if action == "create":
                # Supply one dedicated PTY instead of granting access to /dev/pts.
                fds = pair
                cmd += ["-c", f"import pty,runpy,sys; pty.openpty=lambda:{pair}; "
                        "sys.argv.pop(0);runpy.run_path(sys.argv[0], run_name='__main__')"]
            cmd += [home.parent / "setup.py", "--home", home]
            if action != "check":
                cmd.append("--apply")
        else:
            raise RuntimeError("unknown test action")

        with subprocess.Popen(cmd, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE,
                              stderr=subprocess.PIPE, pass_fds=fds) as proc:
            # Close both copies now so setup can see terminal EOF.
            for fd in fds:
                os.close(fd)
            try:
                out, err = proc.communicate(timeout=30)
            except BaseException:
                proc.kill()
                raise
        message = err.decode("utf-8", "replace").strip()
        print(json.dumps(dict(status=proc.returncode, out=out.decode() if action != "launch" else "{}",
                              error=message if message.startswith("faststart stopped at") else "")),
              flush=True)


if __name__ == "__main__":
    main()
