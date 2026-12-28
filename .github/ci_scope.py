"""Select lightweight checks only for a verified develop PR merge tree."""
import os
import re
import subprocess


def lightweight(raw):
    # --raw -z --no-renames emits metadata and a literal filename per entry.
    fields = raw.split(b"\0")
    if not raw or fields.pop() or len(fields) % 2:
        return False
    for header, name in zip(fields[::2], fields[1::2]):
        meta = header.split()
        if len(meta) != 5 or meta[1] not in (b"100644", b"100755"):
            return False
        status = meta[-1]
        if status in (b"A", b"M") and re.fullmatch(rb"docs/[^\n]+\.md", name):
            continue
        # Editing shared fixtures can affect existing integration tests.
        if status == b"A" and re.fullmatch(rb"tests/e2e/[a-z0-9_]+_(parity|test)\.py", name):
            continue
        return False
    return True


def classify():
    base, head = os.getenv("BASE_SHA"), os.getenv("HEAD_SHA")
    if os.getenv("GITHUB_EVENT_NAME") != "pull_request" or os.getenv("GITHUB_BASE_REF") != "develop":
        return False
    if not base or not head:
        return False
    try:
        # Compare the checked-out merge result against the exact base. This
        # includes every commit in the PR, with no API file-count limit.
        parents = subprocess.check_output(["git", "show", "-s", "--format=%P", "HEAD"], text=True)
        if parents.split() != [base, head]:
            return False
        changes = subprocess.check_output(["git", "diff", "--raw", "-z", "--no-renames", "HEAD^1", "HEAD"])
        return lightweight(changes)
    except subprocess.CalledProcessError:
        return False


if __name__ == "__main__":
    print("light=" + ("true" if classify() else "false"))
