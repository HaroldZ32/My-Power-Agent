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
        action, _, options = line.strip().partition(" ")
        team, _, effort = options.partition(" ")
        fds = ()
        if action == "launch":
            cmd = [home / ".local/bin/mpa-try", "projects"]
        elif action in ("check", "apply", "create", "fail-pty"):
            cmd = ["/usr/bin/python3", "-I", "-B"]
            if action in ("create", "fail-pty"):
                # Keep /dev/pts closed. Simulate a PTY allocation failure only
                # on the disposable third install, after the office is staffed.
                if action == "create":
                    fds = pair
                    allocate = f"return {pair}"
                else:
                    allocate = "raise OSError(errno.EMFILE, 'fixture')"
                cmd += ["-c", "import errno,pty,runpy,sys\n"
                        f"def allocate(): {allocate}\n"
                        "pty.openpty=allocate\nsys.argv.pop(0)\n"
                        "runpy.run_path(sys.argv[0], run_name='__main__')"]
            cmd += [home.parent / "setup.py", "--home", home]
            if team:
                cmd += ["--team", team]
            if effort:
                cmd += ["--dsh-effort", effort]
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
        message = next((line for line in err.decode("utf-8", "replace").splitlines()
                        if line.startswith("faststart stopped at ")), "")
        print(json.dumps(dict(status=proc.returncode, out=out.decode() if action != "launch" else "{}",
                              error=message)),
              flush=True)


if __name__ == "__main__":
    main()
