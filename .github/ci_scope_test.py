import os
import subprocess
import unittest
from unittest.mock import patch

from ci_scope import classify, lightweight


def change(name, status="A", mode="100644"):
    return f":000000 {mode} 0000000 1234567 {status}\0{name}\0".encode()


class Scope(unittest.TestCase):
    def test_only_docs_and_new_standalone_scripts(self):
        docs = change("docs/使用说明.md", "M")
        script = change("tests/e2e/chat_control_parity.py")
        self.assertTrue(lightweight(docs + script + change("tests/e2e/dialogue_journeys_test.py")))
        for other in [change("src/lib.rs"), change("docs/a.md\nsrc/lib.rs"),
                      change("docs/file.md", "T", "120000"), change("docs/guide.md", "D"),
                      change("tests/e2e/roadmap_lab.py"), change("tests/e2e/chat_control_parity.py", "M"),
                      change(".github/workflows/ci.yml"), b"truncated"]:
            self.assertFalse(lightweight(docs + other), other)
        self.assertFalse(lightweight(b""))

    @patch.dict(os.environ, GITHUB_EVENT_NAME="pull_request", GITHUB_BASE_REF="develop",
                BASE_SHA="base", HEAD_SHA="head")
    @patch("subprocess.check_output")
    def test_only_verified_develop_merges(self, git):
        git.side_effect = ["base head\n", change("docs/guide.md"), "unexpected head\n",
                           subprocess.CalledProcessError(1, "git")]
        self.assertTrue(classify())
        self.assertFalse(classify())
        self.assertFalse(classify())
        for base in ("release/v1.0.0", "main"):
            with patch.dict(os.environ, GITHUB_BASE_REF=base):
                self.assertFalse(classify())
        for event in ("workflow_dispatch", "merge_group", "push"):
            with patch.dict(os.environ, GITHUB_EVENT_NAME=event):
                self.assertFalse(classify())


if __name__ == "__main__":
    unittest.main()
