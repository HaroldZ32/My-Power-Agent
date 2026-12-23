"""Temporary Git HTTP server and the GitHub endpoints exercised by delivery tests."""
import base64
import json
import os
from pathlib import Path
import subprocess
import sys
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlsplit

bare = Path(sys.argv[1])
root = bare.parent
name = "fixture/example"
ref = "refs/heads/"
config = root / "scenario"
pr = root / "pr.json"
identity = dict(id=481, full_name=name)
token = "mpa-loopback-fixture"


def git(*args):
    return subprocess.run(["git", "-C", str(bare), *args], capture_output=True,
                          text=True, check=False).stdout.rstrip()


class Service(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def record(self, action):
        with (root / "calls").open("a") as f:
            print(action, file=f)

    def send(self, code, data):
        body = json.dumps(data).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def hold(self, scenario):
        if self.scenario == scenario:
            import time
            for _ in range(400):
                if config.read_text() != scenario:
                    break
                time.sleep(.025)

    def transfer(self, path, query, data):
        auth = base64.b64encode(("x-access-token:" + token).encode()).decode()
        if self.headers.get("Authorization") != "Basic " + auth:
            return self.send(401, {})
        if path.endswith("/git-receive-pack"):
            self.record("push")
        env = dict(os.environ, GIT_PROJECT_ROOT=str(root), GIT_HTTP_EXPORT_ALL="1",
                   PATH_INFO="/" + bare.name + path.split(".git", 1)[1], QUERY_STRING=query,
                   REQUEST_METHOD=self.command, CONTENT_TYPE=self.headers.get("Content-Type", ""),
                   CONTENT_LENGTH=str(len(data)), REMOTE_USER="fixture", REMOTE_ADDR="127.0.0.1")
        raw = subprocess.check_output(["git", "http-backend"], input=data, env=env)
        if path.endswith("/git-receive-pack"):
            self.hold("pause-push")
        if path.endswith("/git-receive-pack") and self.scenario == "advance":
            git("update-ref", ref + "develop", (root / "next").read_text())
        if path.endswith("/git-receive-pack") and self.scenario == "lose-push":
            return
        headers, body = raw.split(b"\r\n\r\n", 1)
        fields = dict(line.split(": ", 1) for line in headers.decode().split("\r\n"))
        self.send_response(int(fields.pop("Status", "200").split()[0]))
        for k, v in fields.items():
            self.send_header(k, v)
        self.end_headers()
        self.wfile.write(body)

    def respond(self):
        url = urlsplit(self.path)
        self.scenario = config.read_text() if config.exists() else ""
        data = self.rfile.read(int(self.headers.get("Content-Length", "0")))
        if url.path.startswith("/" + name + ".git/"):
            return self.transfer(url.path, url.query, data)
        if self.headers.get("Authorization") != "Bearer " + token:
            return self.send(401, {})
        if self.headers.get("X-GitHub-Api-Version") != "2026-03-10":
            return self.send(400, {})
        base = "/repos/" + name
        if url.path == base and self.command == "GET":
            if self.scenario == "redirect":
                self.send_response(307)
                self.send_header("Location", "/forbidden")
                self.end_headers()
                return
            return self.send(200, dict(identity, id=8) if self.scenario == "moved" else identity)
        if url.path.startswith(base + "/git/ref/heads/") and self.command == "GET":
            target = "refs/" + url.path.split("/git/ref/")[1]
            tip = git("show-ref", "--hash", "--verify", target)
            if not tip:
                return self.send(404, {})
            if self.scenario == "lose-push" and target != ref + "develop":
                return self.send(503, {})
            return self.send(200, dict(ref=target, object=dict(type="commit", sha=tip)))
        if url.path.startswith(base + "/git/commits/") and self.command == "GET":
            commit = url.path.rsplit("/", 1)[1]
            if len(commit) != 40 or git("rev-parse", "--verify", commit) != commit:
                return self.send(404, {})
            tree_id, parent, message = git("show", "-s", "--format=%T%n%P%n%s", commit).split("\n")
            return self.send(200, dict(sha=commit, tree=dict(sha=tree_id), message=message,
                                       parents=[dict(sha=parent)]))
        if url.path == base + "/pulls":
            if self.command == "GET":
                filters = parse_qs(url.query)
                assert filters["state"] == ["all"] and filters["base"] == ["develop"]
                assert filters["head"][0].startswith("fixture:delivery/")
                self.record("list")
                self.hold("pause")
                if not pr.exists():
                    return self.send(200, [])
                result = next((r for r in json.loads(pr.read_text())
                               if "fixture:" + r["head"]["ref"] == filters["head"][0]
                               and r["base"]["ref"] == filters["base"][0]), None)
                if result is None:
                    return self.send(200, [])
                if self.scenario == "lose-pr":
                    return self.send(503, {})
                if self.scenario == "other":
                    result["body"] = "by someone else"
                if self.scenario == "fork":
                    result["head"]["repo"]["id"] = 999
                if self.scenario == "closed":
                    result["state"] = "closed"
                if self.scenario == "duplicate":
                    return self.send(200, [result, dict(result, number=10,
                        html_url="https://github.com/fixture/example/pull/10")])
                return self.send(200, [result])
            self.record("open_pr")
            if self.scenario == "denied":
                return self.send(403, dict(message=token))
            req = json.loads(data)
            assert req["base"] == "develop" and req["head"].startswith("delivery/")
            assert not req.get("maintainer_can_modify", True)
            def side(key):
                return dict(ref=req[key], repo=identity, sha=git("rev-parse", ref + req[key]))
            rows = json.loads(pr.read_text()) if pr.exists() else []
            n = 9 + len(rows)
            result = dict(title=req["title"], body=req["body"], base=side("base"), head=side("head"),
                          state="open", number=n, html_url=f"https://github.com/fixture/example/pull/{n}")
            rows.append(result)
            pr.write_text(json.dumps(rows))
            if self.scenario in ("lose-pr", "drop"):
                return
            return self.send(201, result)
        self.record("unexpected")
        self.send(404, {})

    do_GET = do_POST = respond


with ThreadingHTTPServer(("127.0.0.1", 0), Service) as server:
    print(server.server_port, flush=True)
    server.serve_forever()
