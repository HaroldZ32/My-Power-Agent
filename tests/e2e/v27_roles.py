"""Exercise live resident roles via offline CLI tool calls, without a model.

MPA_E2E_BIN_DIR must contain the candidate daemon, mpa_agent and mpa_project.
Only the launcher opens its temporary credential file. Keep each old MCP
connection alive across revocation, same-number replacement and restart.
AGY requires --authenticated-discovery to open an ACP session with the
operator's existing login. It does not send model prompts. The driver tests
the same MCP connection against the real resident permission boundaries.
"""
import argparse
import asyncio
from contextlib import asynccontextmanager, AsyncExitStack
import json
from pathlib import Path
import re
import subprocess
import tempfile

import v27_harness as v
from harness_profiles import BINS
from project_protocol import create, isolated, records, review
from roadmap_lab import nonce

LEADER, MEMBER, OTHER = "8731", "8732", "8733"


@asynccontextmanager
async def extension(home, args, settings):
    connected = asyncio.get_running_loop().create_future()

    def accept(reader, writer):
        if connected.done():
            writer.close()
        else:
            connected.set_result((reader, writer))

    socket = str(home / "probe.sock")
    extra = dict(V27_SESSION_SOCKET=socket)
    async with AsyncExitStack() as stack:
        await stack.enter_async_context(await asyncio.start_unix_server(accept, socket))
        if args.kind == "pi":
            _, listed = await stack.enter_async_context(v.pi_tools(home, args, settings, extra))
        else:
            await stack.enter_async_context(v.dsh_tools(home, args, settings, extra))
        reader, writer = await asyncio.wait_for(connected, 12)
        stack.callback(writer.close)
        names = json.loads(await reader.readline())
        v.require(all(n.startswith(v.PREFIX) for n in names), "unexpected tool namespace")
        tools = v.tool_names([n.removeprefix(v.PREFIX) for n in names])
        if args.kind == "pi":
            v.require(listed == tools, "session tools differ from Pi discovery")

        async def call(name, arguments):
            packet = dict(id=nonce(), name=v.PREFIX + name, args=arguments)
            writer.write((json.dumps(packet) + "\n").encode())
            await writer.drain()
            result = json.loads(await reader.readline())
            v.require(packet["id"] == result["id"], "mismatched tool result")
            return result["reply"]

        yield tools, call


@asynccontextmanager
async def session(lab, args, report, actor, role):
    with tempfile.TemporaryDirectory(dir=lab.home, prefix="cli-") as tmp:
        home = Path(tmp)
        (home / "bin").mkdir()
        if args.node:
            (home / "bin/node").symlink_to(args.node)
        if "version" not in report:
            version = await v.command_output(home, [args.host, "--version"])
            v.require(re.fullmatch(r"[\w.+ -]{1,80}", version), "invalid CLI version")
            report["version"] = version
        state = lab.root / "state"
        settings = dict(AGENT_CHANNEL_CREDENTIALS_FILE=str(state / f"credentials/agent-{actor}.json"),
                        AGENT_CHANNEL_STATE_DIR=str(state), MPA_PROJECT_ROLE=role)
        if role in v.CATALOGS:
            settings["MPA_CHAT_PROTOCOL"] = "2"
        if args.kind == "agy":
            from v27_agy_roles import resident
            launch = resident
            report["scope"] = "authenticated_acp_discovery_and_local_mcp_probes"
        else:
            launch = v.codex_tools if args.kind == "codex" else extension
        async with launch(home, args, settings) as (tools, invoke):
            if role in v.CATALOGS:
                v.check_catalog(role, tools)
            else:
                required = {"project_info", "project_plan", "kb_get", "memory_add", "memory_get"}
                v.require(required <= tools and "manager_submit" not in tools and
                          not any(n.startswith("chat_") for n in tools), "resident directory mismatch")
                v.require(("mpa_git_sync" in tools) == (role == "member"), "Git role mismatch")

            async def call(name, *, denied=None, **arguments):
                v.require(name in tools, f"{role}: {name} missing")
                report["step"] = f"{role}/{name}"
                body = await asyncio.wait_for(invoke(name, arguments), 8)
                if args.kind == "codex":
                    body = json.loads(next(part["text"] for part in body["content"] if part["type"] == "text"))
                v.require(body.get("ok") is (denied is None), f"{role}: unexpected {name} result")
                if denied:
                    v.require(body["error"] == denied, f"{role}: {name} expected {denied}")
                    report["denials"][denied] = report["denials"].get(denied, 0) + 1
                return body

            v.require((await call("whoami"))["agent_id"] == actor, "wrong authenticated identity")
            report["catalogs"][role] = len(tools)
            yield call


def hire(lab, kind, actor, project, leader=False):
    lab.api(f"orchestrator/agents/{actor}/hire", project_name=project, harness=kind, is_leader=leader)


def prepare(lab, kind, report):
    markers = {}
    for name, leader in [("a", LEADER), ("b", OTHER)]:
        source = lab.home / f"input-{name}"
        source.mkdir()
        lab.cli("mpa_project", "--no-auto-launch", "--json", "new", "--name", name, "--location", str(source))
        lab.spawn(leader)
        hire(lab, kind, leader, name, True)
        lab.write(name, action="automatic", on=False)
        markers[name] = nonce()
        if name == "b":
            lab.write(name, action="create", scope=nonce(), outcome=markers[name], acceptance=nonce(),
                      dispatch_intent="hold", work_kind="read_only")
    lab.spawn(MEMBER)
    hire(lab, kind, MEMBER, "a")
    lab.api("secretary", action="access", enabled=True, project="a", instance=lab.board()["instance"],
            version=lab.api("secretary", action="status")["version"])
    lab.write(action="automatic", on=True)
    # This check exercises the local review API, independent of any host.
    report["step"] = "local review"
    request = create(lab, delivery="local_only", review="before_dispatch", outcome=markers["a"],
                     scope=nonce(), acceptance=nonce(), verification=nonce())
    approved = review(lab, None, request)
    for forged in (dict(review_id=nonce()), dict(operation_id=nonce())):
        error = lab.request("conversation", dict(approved, **forged), code=409)
        assert error["error"] == "action_review_changed" and not lab.board()["orders"]
    assert review(lab, None, request) == approved
    result = lab.request("conversation", approved)
    assert result["status"] == "done" and lab.request("conversation", approved) == result
    assert records(lab, """SELECT order_id, constraints_json->>'$.create.delivery'
                        FROM order_dispatch WHERE order_id=?""", result["order_id"]) == [
        (result["order_id"], "local_only")]
    report["local_forged_reviews_denied"] = 2
    return markers


def refs(lab, repo):
    result = subprocess.run(["git", "for-each-ref", "--format=%(refname) %(objectname)"],
                            env=lab.env, cwd=repo, check=True, capture_output=True, timeout=5)
    assert result.stdout
    return result.stdout


async def check(lab, args, report, leader, member, markers):
    info = await member("project_info")
    assert info["project_name"] == "a" and info["is_leader"] is False
    assert (await leader("project_info"))["is_leader"] is True
    a, b = lab.board(), lab.board("b")
    view = await leader("project_plan", action="work", request=dict(action="list"))
    assert markers["a"] in str(view) and markers["b"] not in str(view)
    assert not (await member("project_plan", action="work", request=dict(action="list")))["orders"]
    for caller in [leader, member]:
        foreign = dict(action="start", id=b["orders"][0]["id"], version=b["version"],
                       expected_instance=b["instance"], request_id=nonce())
        await caller("project_plan", action="work", request=foreign, denied="stale_project_instance")
        forged = dict(action="grant.apply", expected_instance=a["instance"], request_id=nonce(),
                      version=a["version"], approve=True, goal=a["orders"][0]["id"])
        await caller("project_plan", action="work", request=forged, denied="requires_local_user")
    hub = info["hub_git_path"]
    before = refs(lab, hub)
    await member("mpa_git_sync", action="push", denied="read_only_assignment")
    await member("mpa_git_request_merge", summary=nonce(), request_id=nonce(), denied="only_leader_can_ask_human")
    await leader("ask_human", kind="git_push", prompt=nonce(), request_id=nonce(), denied="local_delivery_only")
    assert refs(lab, hub) == before
    assert lab.board() == a and lab.board("b") == b
    report["project_isolation"] = True

    # The same real host may start and finish its own root. Knowing that
    # exact attempt does not make a different appointment its owner.
    start = dict(action="start", id=a["orders"][0]["id"], expected_instance=a["instance"],
                 version=a["version"], request_id=nonce())
    active = await leader("project_plan", action="work", request=start)
    running = lab.board()
    submit = dict(start, action="submit", version=running["version"], request_id=nonce(),
                  attempt=active["attempt"], evidence=nonce())
    await member("project_plan", action="work", request=submit, denied="stale_order_attempt")
    assert lab.board() == running
    await leader("project_plan", action="work", request=submit)
    done, = lab.board()["orders"]
    assert done["state"] == "SUBMITTED" and done["result"] == submit["evidence"]
    report["owner_submission_only"] = True

    secret, shared = nonce(), nonce()
    item = (await member("memory_add", content=secret, tier="l2", request_id=nonce()))["memory"]["id"]
    await member("kb_upsert", doc_id=shared, title=nonce(), content=shared)
    assert secret in str(await member("memory_get", id=item))
    assert shared in str(await leader("kb_get", doc_id=shared))
    await leader("memory_get", id=item, denied="not_found")
    await leader("memory_feedback", id=item, kind="deprecate", denied="not_found")
    await leader("memory_delete", id=item, denied="not_found")
    assert not (await leader("memory_search", query=secret, scopes=["l1", "l2", "l3"]))["hits"]
    assert secret in str(await member("memory_get", id=item))
    report["private_and_shared"] = True

    lab.api(f"orchestrator/agents/{MEMBER}/fire", force=False)
    assert (await member("whoami"))["agent_id"] == MEMBER
    await member("project_info", denied="agent_not_in_project")
    await member("project_plan", action="work", request=dict(action="list"), denied="agent_not_in_project")
    assert secret in str(await member("memory_get", id=item))
    report["seat_revoked"] = True
    lab.api(f"orchestrator/agents/{MEMBER}/kill", confirm_id=MEMBER)
    await member("whoami", denied="unauthorized")
    lab.spawn(MEMBER)
    hire(lab, args.kind, MEMBER, "b")
    await member("whoami", denied="unauthorized")
    await member("memory_add", content=nonce(), denied="unauthorized")
    await member("project_info", denied="unauthorized")
    report["same_number_replaced"] = True
    return item, secret, shared


async def exercise(args, report):
    report.update(catalogs={}, denials={}, step="create disposable projects")
    with isolated() as lab:
        async with AsyncExitStack() as stack:
            proc = stack.enter_context(lab.serve())
            markers = prepare(lab, args.kind, report)
            leader = await stack.enter_async_context(session(lab, args, report, LEADER, "leader"))
            member = await stack.enter_async_context(session(lab, args, report, MEMBER, "member"))
            item, secret, shared = await check(lab, args, report, leader, member, markers)
            current = await stack.enter_async_context(session(lab, args, report, MEMBER, "member"))
            assert (await current("project_info"))["project_name"] == "b"
            await current("memory_get", id=item, denied="not_found")
            assert shared in str(await current("kb_get", doc_id=shared))
            own = nonce()
            fresh = (await current("memory_add", content=own))["memory"]["id"]
            proc.terminate()
            proc.wait(8)
            stack.enter_context(lab.serve())
            await member("whoami", denied="unauthorized")
            assert (await current("whoami"))["agent_id"] == MEMBER
            after = await current("memory_get", id=fresh)
            assert own in str(after) and secret not in str(after)
            assert shared in str(await current("kb_get", doc_id=shared))
            assert (await current("project_info"))["project_name"] == "b"
            report["restart"] = True
            # A launch profile alone does not confer service authority.
            async with session(lab, args, report, MEMBER, "planning_manager") as planner:
                await planner("manager_submit", assignment_ref=nonce(), revision=1, decision="accept",
                              denied="unknown_operation")
            async with session(lab, args, report, MEMBER, "delegated_manager") as manager:
                await manager("manager_submit", operation_id=nonce(), assignee_ref=nonce(),
                              recommendation="as_requested", denied="unknown_operation")
            async with session(lab, args, report, MEMBER, "personal_secretary") as secretary:
                await secretary("assignment_read", denied="unknown_operation")
                await secretary("assignment_create", item=1, goal=nonce(), intent="execute", denied="unknown_operation")
                await secretary("assignment_revise", item=1, assignment_ref=nonce(), expected_revision=1,
                                changes={"paused": True}, denied="unknown_operation")
                await secretary("assignment_withdraw", item=1, assignment_ref=nonce(), expected_revision=1,
                                denied="unknown_operation")
                await secretary("chat_delivery", action="publish", project="a", method="github",
                                item=1, branch=nonce(), pull_request=True, denied="unknown_operation")
            for table in ("assignments", "assignment_revisions", "assignment_outbox", "assignment_plans",
                          "assignment_hosts", "assignment_attempts", "delivery_orders", "delivery_publications", "git_operations", "goal_grants",
                          "human_questions", "git_grants"):
                assert records(lab, f"SELECT count(*) FROM {table}") == [(0,)]
            report.update(ungranted_service_calls_rejected=True, publications=0, whoami_match=True,
                          catalog_match=True, step="done")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("kind", choices=["codex", "pi", "dsh", "agy"])
    parser.add_argument("--host", type=v.executable, required=True)
    parser.add_argument("--node", type=v.executable)
    parser.add_argument("--authenticated-discovery", action="store_true")
    args = parser.parse_args()
    if (args.kind == "agy") != args.authenticated_discovery:
        parser.error("--authenticated-discovery is required and only valid for AGY")
    if not __debug__ or (args.kind in ("pi", "dsh") and not args.node):
        parser.error("require Python assertions and --node for Pi or DSH")
    args.channel = v.executable(BINS / "agent-channel")
    args.role = "resident_permissions"
    raise SystemExit(v.run(args, exercise, 65))
