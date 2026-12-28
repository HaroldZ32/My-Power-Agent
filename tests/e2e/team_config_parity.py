"""V12: paired User-0 and default home runs with independent disposable labs."""
from concurrent.futures import ThreadPoolExecutor
from contextlib import ExitStack
from datetime import datetime, timezone
from pathlib import Path
from tempfile import TemporaryDirectory

from hiring_chat import files
from intake_chat import git
from model_discovery_chat import setup_empty_catalog
from personal_tools import model_input, say, setup, turns
from plan_lab import approve, proposed, send
from roadmap_lab import Lab, nonce
from terminal_lab import Terminal
from work_groups import member

PROJECT = "atlas"
LEAD, MEMBER = "9011", "9012"
SPARES = ("9013", "9014", "9015")
OLD, NEW = "fixture/glm-5.3-pro", "fixture/glm-5.4-pro"
PIN = dict(profile_id="shared", revision=1)


def identities(lab):
    return {p["id"]: p for p in lab.api("people", action="list")["people"] if p["role"] != "secretary"}


def address(person):
    return dict(id=person["id"], identity=person["identity"], role="person")


def disabled(api, messages, names):
    """Check the actual tool declarations before reporting a missing capability."""
    available = {name.split("__")[-1] for name in names}
    assert api.unavailable not in available
    expected = set() if getattr(api, "no_tools", False) else {"chat_lookup", "chat_question"}
    assert {name for name in available if name.startswith("chat_")} == expected
    assert model_input(messages)["user"] == api.expected_prompt
    return f"PLANS-OFF-{api.posts} 当前缺少工具 " + api.unavailable


def configure(stack, team, plans=True, no_tools=False):
    lab = Lab(Path(stack.enter_context(TemporaryDirectory(prefix="mpa-team-"))), review_reads=True)
    lab.env["TZ"] = "UTC"
    if not plans:
        lab.env["MPA_CHAT_PLANS"] = "off"
    if no_tools:
        lab.env["MPA_CHAT_TOOLS"] = "off"
    api = setup_empty_catalog(lab, stack, proposed if plans else disabled, ("glm-5.3-pro", "glm-5.4-pro"))
    api.no_tools = no_tools
    lab.new_project(PROJECT)
    for agent in (LEAD, MEMBER, *SPARES):
        lab.spawn(agent)
    for agent in (LEAD, MEMBER):
        lab.write(PROJECT, action="join", agent=agent, harness="pi", model=OLD)
    lab.write(PROJECT, action="leader", agent=LEAD)
    if team:
        model(lab, "create", profile_id="shared", name="Shared", harness="pi", model=OLD, effort="low")
    return lab, api


def model(lab, action, **params):
    req = dict(action=action, request_id=nonce(), version=lab.api("models", action="list")["version"], **params)
    receipt = lab.api("models", **req)
    assert lab.api("models", **req) == receipt
    return receipt


def bind(lab, person, binding, version=0):
    req = dict(action="personal.bind", scope="person", to=address(person), binding=binding,
               version=version, request_id=nonce())
    receipt = lab.api("secretary", **req)
    assert lab.api("secretary", **req) == receipt
    return receipt


def state(lab):
    board = lab.board(PROJECT)
    catalog = lab.api("models", action="list")
    people = identities(lab)
    names = {key: person["display_name"] for key, person in people.items()}
    assert len(names) == len(set(names.values()))
    assert board["leader"] == LEAD and not board["orders"] and not board["active_runs"]
    assert not board["automatic"] and board["seats"][LEAD] == dict(harness="pi", model=OLD)
    chats = {}
    for key, person in people.items():
        page = lab.api("secretary", action="personal.list", to=address(person))
        assert not page["items"] and not page["pending"]
        chat = page.get("model") or {}
        chats[names[key]] = {k: v for k, v in chat.items() if k != "fingerprint"}
    return dict(roles={names[k]: person["role"] for k, person in people.items()},
                catalog={k: catalog[k] for k in ("profiles", "defaults", "version")},
                policy=lab.api("secretary", action="status")["policy"], chats=chats,
                seats={names[k]: seat for k, seat in board["seats"].items()},
                preferences={names[k]: pref for k, pref in board["preferences"].items()},
                version=board["version"], credentials=len(files(lab)))


def snapshot(lab):
    if hasattr(lab, "capture"):
        return lab.capture(lab)
    return state(lab), identities(lab), files(lab), lab.board(PROJECT)


def same(left, right):
    assert left.keys() == right.keys()
    for key in left:
        assert left[key] == right[key], (key, left[key], right[key])


def closed_action(manual, prompt, tool):
    # The control lab runs the same prompt without the planning tools before
    # User 0 performs the independent manual operation in that lab.
    before = snapshot(manual)
    api = manual.apis["desk"]
    api.expected_prompt, api.unavailable = prompt, tool
    with Terminal(manual).open("zh", 134, 44) as tty:
        posts = api.posts
        say(tty, prompt)
        tty.wait(f"PLANS-OFF-{posts}", absent=("正在回复", "方案核对"), timeout=30)
        page = turns(manual)
        assert not page["pending"] and not page["items"][-1].get("calls")
        assert api.posts == posts + 1 and before == snapshot(manual)


def home_action(manual, lab, api, tool, prompt, params):
    """Keep the accepted run separate from refusal, revoked and stale approvals."""
    before = snapshot(lab)
    same(snapshot(manual)[0], before[0])
    closed_action(manual, prompt, tool)
    api.tool = tool
    stale_review = None
    for choice in ("deny", "revoke", "approve"):
        with Terminal(lab).open("zh", 134, 44) as tty:
            send(api, tty, prompt, **params)
            tty.wait("方案核对", also=("仅批准本版", "拒绝"), timeout=30)
            request, = turns(lab)["pending"]
            assert request["kind"] == "plan" and request["tool"] == tool
            assert request["requester"]["id"] == api.owner
            assert request["input"] == params, request["input"]
            assert before == snapshot(lab)
            decision = dict(action="personal.decide", id=request["id"], decision="approve",
                            revision=request["revision"], review_id=request["review_id"])
            if choice == "deny":
                tty.keys("n")
                tty.wait("已拒绝")
                denied = lab.api("secretary", action="personal.request", id=request["id"])
                assert denied["state"] == "denied" and not turns(lab)["pending"]
                lab.request("secretary", decision, code=409)
            elif choice == "revoke":
                assert lab.api("secretary", action="personal.revoke", session=request["session"])["revoked"]
                assert lab.api("secretary", action="personal.request", id=request["id"])["state"] == "revoked"
                stale_review = decision["review_id"]
                rejected = lab.request("secretary", decision, code=409)
                assert rejected["error"] == "inactive_chat_request"
            else:
                assert stale_review and stale_review != request["review_id"]
                rejected = lab.request("secretary", dict(decision, review_id=stale_review), code=409)
                assert rejected["error"] == "stale_review"
                stale = dict(decision, revision=request["revision"] + 1)
                assert lab.request("secretary", stale, code=409)["error"] == "stale_chat_request"
                assert turns(lab)["pending"] == [request] and before == snapshot(lab)
                receipt = approve(lab, api, tty, request)
                assert not turns(lab)["pending"]
                after, posts = snapshot(lab), api.posts
                replay = lab.api("secretary", **decision)
                assert replay["replay"] and replay["result"] == receipt["result"]
                assert snapshot(lab) == after and api.posts == posts
                return request["effect"], receipt
            assert before == snapshot(lab)


def pair(stack, team=False, no_tools=False):
    manual, _ = configure(stack, team, plans=False, no_tools=no_tools)
    home, api = configure(stack, team)
    same(state(manual), state(home))
    return manual, home, api


def configuration():
    with ExitStack() as stack:
        manual, home, api = pair(stack)
        person = identities(manual)[MEMBER]
        cases = [
            ("runtime", "只把 atlas 的 Seat9012 的思考强度调到 high",
             dict(project=PROJECT, people=[MEMBER], effort="high")),
            ("runtime_clean", "把 atlas 的 Seat9012 重置到继承 Pi 默认",
             dict(project=PROJECT, person=MEMBER, clean_mode="reset_inherit", harness="pi")),
            ("profile_create", "新建共享 Pi 实例 shared，使用 glm-5.3-pro，强度 low",
             dict(profile_id="shared", name="Shared", harness="pi", model=OLD, effort="low")),
            ("default_set", "设 shared 为 Pi 全局默认", dict(harness="pi", profile="shared")),
            ("chat_bind", "给 Seat9012 单独绑定聊天实例 shared",
             dict(chat_scope="person", person=MEMBER, profile="shared")),
            ("profile_edit", "把 shared 改成 glm-5.4-pro，保留其余设置", dict(profile="shared", model=NEW)),
            ("default_clear", "清除 Pi 全局默认", dict(harness="pi")),
            ("chat_unbind", "解除 Seat9012 的个人聊天绑定", dict(chat_scope="person", person=MEMBER)),
            ("profile_disable", "停用 shared", dict(profile="shared")),
            ("profile_enable", "重新启用 shared", dict(profile="shared")),
            ("profile_delete", "删除已无引用的 shared", dict(profile="shared")),
            ("service_set", "总经理使用 Pi 的 glm-5.3-pro", dict(service_role="manager", harness="pi", model=OLD)),
        ]
        for action, prompt, params in cases:
            print(f"checking {action}", flush=True)
            tool = "chat_assignment" if action == "runtime" else "chat_model_config"
            effect, receipt = home_action(manual, home, api, tool, prompt, dict(action=action, **params))
            result = receipt["result"]
            assert result["action"] == effect["action"] == action
            if action in ("runtime", "runtime_clean"):
                change = dict(model=OLD, effort="high") if action == "runtime" else dict(inherit=True)
                ref = manual.batch([dict(agent=MEMBER, harness="pi", **change)], PROJECT)[-1]
                assert result["project"] == PROJECT and result["version"] == ref["version"]
                if action == "runtime":
                    seat, = effect["seats"]
                    assert seat["person"]["id"] == MEMBER and result["count"] == 1
                    assert seat["new"] == ref["effects"][0]["new"] and result["created_profiles"] == 0
                else:
                    assert result["person_id"] == MEMBER and result["clean_mode"] == "reset_inherit"
            elif action in ("chat_bind", "chat_unbind"):
                ref = bind(manual, person, PIN) if action == "chat_bind" else bind(manual, person, None, 1)
                assert result["person_id"] == MEMBER and result["chat_scope"] == "person"
                assert result["version"] == ref["version"] and result["binding"] == ref["binding"]
            elif action == "service_set":
                version = manual.api("models", action="service.list")["version"]
                changes = [dict(agent="manager", harness="pi", model=OLD)]
                review = manual.api("models", action="service.preview", version=version, changes=changes)
                req = dict(action="service.apply", request_id=nonce(), version=version,
                           changes=changes, preview=review["preview"])
                ref = manual.api("models", **req)
                assert manual.api("models", **req) == ref
                assert result["service_role"] == "manager" and result["after_session"]
                # The manual top-level version is the precondition. The effect
                # carries the applied policy version and next-session boundary.
                applied, = ref["effects"]
                assert applied["result"] == "next_session" and applied["agent"] == "manager"
                assert result["service_version"] == applied["policy_version"] == version + 1
                for lab in (manual, home):
                    assert lab.api("models", action="service.list")["version"] == version + 1
            else:
                if action == "profile_create":
                    ref = model(manual, "create", profile_id="shared", name="Shared", harness="pi",
                                model=OLD, effort="low")
                elif action == "profile_edit":
                    ref = model(manual, "edit", **PIN, name="Shared", harness="pi", model=NEW, effort="low")
                elif action.startswith("default_"):
                    binding = PIN if action == "default_set" else dict(profile_id=None)
                    ref = model(manual, "default.set", harness="pi", **binding)
                    assert result["harness"] == "pi" and result["role"] == ref["role"]
                else:
                    profile, = manual.api("models", action="list")["profiles"]
                    ref = model(manual, action.removeprefix("profile_"), profile_id="shared",
                                revision=profile["revision"])
                assert result["catalog_version"] == ref["version"]
                assert result["profile_id"] == ref["profile_id"] and result["revision"] == ref["revision"]
                if action.startswith("profile_"):
                    assert result["references_total"] == len(ref["references"])
            same(state(manual), state(home))
            if action == "profile_edit":
                assert state(home)["chats"]["Seat9012"]["binding"] == PIN
            print(f"PASS {action}", flush=True)


def staffing(lab, **plan):
    query = dict(action="staffing", project=PROJECT, expected_instance=lab.board(PROJECT)["instance"])
    preview = lab.api("secretary", step="preview", plan=plan, **query)
    apply = dict(query, step="apply", plan=plan, request_id=nonce(), review_id=preview["review_id"])
    result = lab.api("secretary", **apply)
    assert result["status"] == "done" and lab.api("secretary", **apply) == result
    assert lab.api("secretary", **query, step="receipt", request_id=apply["request_id"]) == result
    return result


def team():
    with ExitStack() as stack:
        manual, home, api = pair(stack, team=True)
        cases = [
            ("hire", "给 atlas 新招 Orchid 和 Rose，都用 shared", {},
             [], {"9201": "Orchid", "9202": "Rose"}),
            ("transfer", "把 Seat9013 调到 atlas，用 shared", dict(people=["9013"]), ["9013"], {}),
            ("mixed", "把 Seat9014 调到 atlas，再新招 Moss，都用 shared",
             dict(people=["9014"]), ["9014"], {"9203": "Moss"}),
            ("fill", "给 atlas 补两人，空闲的优先，不足的招一位叫 Basil，都用 shared",
             {}, ["9015"], {"9204": "Basil"}),
        ]
        for mode, prompt, fields, existing, hires in cases:
            print(f"checking {mode}", flush=True)
            count = len(existing) + len(hires)
            params = dict(mode=mode, project=PROJECT, harness="pi", profile="shared", count=count, **fields)
            if hires:
                params["names"] = list(hires.values())
            before = state(home)
            effect, receipt = home_action(manual, home, api, "chat_staffing", prompt, params)
            assert effect["mode"] == mode and effect["target"]["project"] == PROJECT
            assert "runs" not in effect and effect["target"]["leader"] == LEAD
            assert [p["id"] for p in effect["people"] if not p["create"]] == existing
            assert [p["name"] for p in effect["people"] if p["create"]] == list(hires.values())
            for agent, name in hires.items():
                created = staffing(manual, kind="person", agent=agent, name=name)
                person = identities(manual)[agent]
                assert person["identity"] == created["identity"] and person["display_name"] == name
                assert bind(manual, person, PIN)["binding"] == PIN
            add = [dict(agent=agent, harness="pi", **PIN) for agent in (*existing, *hires)]
            ref = staffing(manual, kind="team", leader=LEAD, add=add)
            assert set(ref["added"]) == set(existing) | set(hires)
            result = receipt["result"]
            assert result["version"] == ref["version"] and result["leader"] == ref["leader"]
            assert result["project"] == ref["project"] and result["joined"] == len(ref["added"]) == count
            assert result["created"] == len(hires) and result["transferred"] == len(existing)
            assert len(result["people"]) == count
            issued = identities(home)
            for row, expected in zip(result["people"], effect["people"]):
                assert row["id"] == expected["id"] and row["name"] == expected["name"]
                assert row["created"] == expected["create"] and row["profile"] == PIN
                person = issued[row["id"]]
                assert person["display_name"] == row["name"]
                assert person["identity"] == expected["reference" if row["created"] else "identity"]
            after = state(home)
            same(state(manual), after)
            assert after["credentials"] == before["credentials"] + len(hires)
            assert all(after["seats"][k] == v for k, v in before["seats"].items())
            assert all(after["chats"][k] == v for k, v in before["chats"].items())
            print(f"PASS {mode}", flush=True)


def role_snapshot(lab):
    boards = {project: lab.board(project) for project in (PROJECT, "side")}
    manager = lab.api("director", action="manager")
    policy = dict(manager.get("policy") or {})
    if "projects" in policy:
        projects = policy["projects"]
        assert all(boards[p]["instance"] == uid for p, uid in projects.items())
        policy["projects"] = sorted(projects)
    people = identities(lab)
    roster = {k: (p["display_name"], p["role"], p["revision"]) for k, p in people.items()}
    view = dict(manager=manager["agent"], epoch=manager["epoch"], policy=policy, roster=roster,
                credentials=len(files(lab)))
    for project, board in boards.items():
        assert not board["active_runs"] and not board["automatic"] and not board["orders"]
        view[project] = {k: board[k] for k in ("leader", "seats", "preferences", "version")}
    return view, manager, people, boards, files(lab)


def appointments():
    with ExitStack() as stack:
        manual, home, api = pair(stack)
        for lab in (manual, home):
            lab.new_project("side")
            for agent in (LEAD, MEMBER):
                lab.write("side", action="join", agent=agent, harness="pi", model=OLD)
            lab.write("side", action="leader", agent=LEAD)
            lab.capture = role_snapshot
        original = identities(home)
        manager = SPARES[0]
        cases = [
            ("appoint", "让 Seat9013 当总经理，管 atlas 到 2098 年 7 月 1 日，只给建议，授权咨询 4 次",
             dict(person=manager, projects=[PROJECT], level=1, until="2098-07-01", advice_calls=4)),
            ("dismiss", "解除总经理职务", {}),
            ("leader", "atlas 负责人换成 Seat9012", dict(project=PROJECT, person=MEMBER)),
            ("rename", "Seat9012 改名为 Rowan", dict(person=MEMBER, name="Rowan")),
            ("leave", "让 Rowan 离开 side 项目，保留 atlas 任职", dict(project="side", person=MEMBER)),
        ]
        for action, prompt, args in cases:
            print(f"checking {action}", flush=True)
            tool = "chat_person" if action in ("rename", "leave") else "chat_assignment"
            effect, receipt = home_action(manual, home, api, tool, prompt, dict(action=action, **args))
            result = receipt["result"]
            assert result["action"] == effect["action"] == action
            if action == "appoint":
                expires = int(datetime(2098, 7, 1, 23, 59, 59, tzinfo=timezone.utc).timestamp()) * 1000
                ref = manual.api("director", action=action, level=1, agent=manager, epoch=0,
                                 projects=[PROJECT], expires_ms=expires, advice_calls=4)
                assert result["epoch"] == ref["epoch"] == 1 and result["expires_ms"] == expires
                assert result["agent"] == manager
            elif action == "dismiss":
                ref = manual.api("director", action=action, epoch=1)
                assert result["epoch"] == ref["epoch"] == 2 and not role_snapshot(home)[0]["manager"]
            elif action == "rename":
                review = manual.api("people", action="preview_rename", id=MEMBER, display_name="Rowan")
                ref = manual.api("people", request_id=nonce(), **review["apply"])["person"]
                assert result["revision"] == ref["revision"] == 2
                assert result["name"] == ref["display_name"] == "Rowan"
                assert result["identity"] == original[MEMBER]["identity"]
            else:
                project = PROJECT if action == "leader" else "side"
                ref = manual.write(project, action=action, agent=MEMBER)
                assert result["project"] == project and result["agent"] == MEMBER
                assert result["version"] == ref["version"]
                if action == "leave":
                    assert result["preserves_identity"] and result["other_projects_preserved"] == 1
                    assert MEMBER not in home.board("side")["seats"]
                assert home.board(PROJECT)["leader"] == MEMBER
            same(role_snapshot(manual)[0], role_snapshot(home)[0])
            assert all(p["identity"] == original[k]["identity"] for k, p in identities(home).items())
            print(f"PASS {action}", flush=True)


def group_query(lab, action, **fields):
    return lab.api("secretary", action="groups." + action, project=PROJECT,
                   instance=lab.board(PROJECT)["instance"], **fields)


def manual_group(lab, **plan):
    version = group_query(lab, "list")["version"]
    preview = group_query(lab, "preview", version=version, plan=plan)
    req = dict(request_id=nonce(), plan=plan, review_id=preview["review_id"], version=version)
    receipt = group_query(lab, "apply", **req)
    assert receipt == group_query(lab, "apply", **req)
    assert receipt == group_query(lab, "receipt", request_id=req["request_id"])
    return receipt


def group_snapshot(lab):
    directory = group_query(lab, "list")
    names = {row["group_id"]: row["name"] for row in directory["groups"]}
    assert len(names) == len(set(names.values()))
    groups = {}
    for gid, name in names.items():
        detail = group_query(lab, "detail", group_id=gid)
        summary = detail["group"]
        groups[name] = dict(contact=summary["contact"], version=summary["version"], archived=summary["archived"],
                            people=sorted(m["agent_id"] for m in detail["members"]),
                            work=[(o["outcome"], o["state"], sorted(names[c] for c in o["collaborators"]))
                                  for o in detail["orders"]],
                            helping=[o["outcome"] for o in detail["collaborating"]])
    board = lab.board(PROJECT)
    assert board == lab.original_board
    return dict(groups=groups, version=directory["version"]), directory, identities(lab), files(lab)


def group_lookup(manual, home, api):
    def inspect(api, messages, names):
        observed = model_input(messages).get("continuation")
        if not observed:
            return "chat_lookup", dict(view="groups", project=PROJECT, group="Core")
        api.observed = observed
        return "OBSERVED-CORE"

    api.script = inspect
    before = group_snapshot(home)
    prompt = "看 atlas 的 Core 组，谁在组里，有哪些工单？"
    closed_action(manual, prompt, "chat_lookup")
    for choice in ("deny", "revoke", "once"):
        with Terminal(home).open("zh", 134, 44) as tty:
            say(tty, prompt)
            tty.wait("读取许可", also=(PROJECT,), timeout=30)
            read, = turns(home)["pending"]
            assert read["resource"]["view"] == "groups"
            decision = dict(action="personal.decide", id=read["id"], revision=read["revision"], decision="once")
            if choice == "deny":
                tty.keys("n")
                tty.wait("已拒绝")
                assert home.api("secretary", action="personal.request", id=read["id"])["state"] == "denied"
                home.api("secretary", action="personal.revoke", session=read["session"])
            elif choice == "revoke":
                home.api("secretary", action="personal.revoke", session=read["session"])
                assert home.api("secretary", action="personal.request", id=read["id"])["state"] == "revoked"
            else:
                wrong = dict(decision, revision=read["revision"] + 1)
                assert home.request("secretary", wrong, code=409)["error"] == "stale_chat_request"
                tty.keys("1", "Enter")
                tty.wait("OBSERVED-CORE", absent=("正在回复",), timeout=30)
                posts = api.posts
                assert home.api("secretary", **decision)["replay"] and api.posts == posts
            if choice != "once":
                home.request("secretary", decision, code=409)
                assert not hasattr(api, "observed")
            assert group_snapshot(home) == before
    api.script = proposed
    result = api.observed
    assert result["state"] == "verified" and result["call_id"] == read["call_id"]
    assert result["instance"] == home.original_board["instance"] and result["group"]["name"] == "Core"
    ref = group_snapshot(manual)[0]["groups"]["Core"]
    assert result["group"]["contact"] == ref["contact"] == "9013"
    assert sorted(m["agent_id"] for m in result["members"]) == ref["people"] == [LEAD, "9013"]
    assert [o["outcome"] for o in result["orders"]] == [o[0] for o in ref["work"]] == ["Audit"]
    assert not result["members_truncated"] and not result["orders_truncated"]
    assert group_snapshot(home) == before
    print("PASS groups read", flush=True)


def groups():
    with ExitStack() as stack:
        manual, home, api = pair(stack, no_tools=True)
        for lab in (manual, home):
            lab.write(PROJECT, action="join", agent="9013", harness="pi", model=OLD)
            lab.write(PROJECT, action="create", outcome="Audit", scope="api", acceptance="Report")
            lab.original_board = lab.board(PROJECT)
            lab.capture = group_snapshot
        roster = {r["agent_id"]: member(r) for r in group_query(manual, "list")["roster"]}
        support = manual_group(manual, kind="create", name="Support", members=[], contact=None)["group_id"]
        manual_group(home, kind="create", name="Support", members=[], contact=None)
        cases = [
            ("create", "atlas 建 Review 组，加 Seat9011、Seat9012，后者联络",
             dict(name="Review", members=[LEAD, MEMBER], contact=MEMBER),
             dict(name="Review", members=[roster[LEAD], roster[MEMBER]], contact=MEMBER)),
            ("rename", "把 atlas 的 Review 组改成 Core", dict(group="Review", name="Core"), dict(name="Core")),
            ("move", "atlas 的 Seat9012 从 Core 调去 Support",
             dict(from_group="Core", group="Support", member=MEMBER), dict(member=roster[MEMBER])),
            ("members", "给 atlas 的 Core 加 Seat9013，当联络人",
             dict(group="Core", add_members=["9013"], contact="9013"),
             dict(members=[roster[LEAD], roster["9013"]], contact="9013")),
            ("assign", "atlas 的 Audit 单归 Core，Support 协作",
             dict(group="Core", order="Audit", collaborators=["Support"]),
             dict(order_id=manual.original_board["orders"][0]["id"], collaborators=[support])),
            ("archive", "归档 atlas 的 Support 组", dict(group="Support"), {}),
        ]
        for action, prompt, args, plan in cases:
            print(f"checking group {action}", flush=True)
            effect, receipt = home_action(manual, home, api, "chat_group", prompt,
                                          dict(action=action, project=PROJECT, **args))
            if action == "move":
                plan.update(group_id=support, **{"from": core})
            elif action != "create":
                plan.update(group_id=support if action == "archive" else core)
            ref = manual_group(manual, kind=action, **plan)
            if action == "create":
                core = ref["group_id"]
            result = receipt["result"]
            assert result["action"] == action and result["instance"] == home.original_board["instance"]
            assert result["group_version"] == ref["version"] and result["review_id"] == effect["group_review_id"]
            stored = group_query(home, "receipt", request_id=result["request_id"])
            assert stored["group_id"] == result["group_id"] and stored["review_id"] == result["review_id"]
            same(group_snapshot(manual)[0], group_snapshot(home)[0])
            if action == "assign":
                group_lookup(manual, home, api)
            print(f"PASS group {action}", flush=True)


RESIDENT = "Willow"
RES_PROJECT = "resbox"


def resident_lab(stack, plans):
    lab = Lab(Path(stack.enter_context(TemporaryDirectory(prefix="mpa-res-"))), review_reads=True)
    if not plans:
        lab.env["MPA_CHAT_PLANS"] = "off"
    # The resident and the secretary use separate loopback login sources.
    lab.account(stack, "work", "", "pi")
    lab.env.update(MPA_PI_SOURCE_AGENT_DIR=str(lab.home / "private-work"), PI_SKIP_VERSION_CHECK="1")
    api = setup(lab, stack, proposed if plans else disabled)
    repo = lab.home / "src"
    repo.mkdir()
    git(lab, repo, "init", "-q", "-b", "main")
    git(lab, repo, "-c", "user.name=Fixture", "-c", "user.email=test@example.invalid",
        "commit", "--allow-empty", "-qm", "init")
    lab.request("projects", dict(name=RES_PROJECT, location=str(repo)), code=201)
    lab.capture = resident_snapshot
    return lab, api


def resident_status(lab, agent):
    return lab.request(f"orchestrator/agents/{agent}/status")


def resident_snapshot(lab):
    people = identities(lab)
    project = lab.request("projects/" + RES_PROJECT)["project"]
    view = dict(credentials=len(files(lab)), people=len(people), assigned=len(project["members"]))
    if not people:
        assert not project["members"] and project["leader_id"] is None
        return view, files(lab)
    agent, = people
    assert people[agent]["display_name"] == RESIDENT
    current = lab.until(lambda: resident_status(lab, agent),
                        lambda p: p["agent"]["lifecycle_status"] in ("idle", "paused", "stopped"), timeout=35)
    row = current["agent"]
    assert row["identity"] == people[agent]["identity"]
    view.update({k: row[k] for k in ("display_name", "harness", "model", "sub_model", "lifecycle_status",
                                     "project_name", "is_leader", "role")})
    if row["project_name"]:
        assert project["leader_id"] == agent and view["assigned"] == 1
    view["running"] = current["host_running"]
    # Consolidated entries can share a timestamp. Preserve duplicate counts, ignore tie order.
    memories = lab.request(f"agents/{agent}/memories")["memories"]
    view["memory"] = sorted(m["content"] for m in memories)
    return view, people, files(lab), row["host_session_id"], current["captain_pid"]


def manual_stop(lab, agent):
    path = f"orchestrator/agents/{agent}/stop"
    current = resident_status(lab, agent)
    record = current["agent"]
    request = dict(confirm_id=agent, expected_identity=record["identity"],
                   expected_project=RES_PROJECT, expected_instance=lab.board(RES_PROJECT)["instance"],
                   expected_host_session_id=record["host_session_id"], expected_pid=current["captain_pid"],
                   expected_status=record["lifecycle_status"])
    assert current["host_running"] and request["expected_host_session_id"] and request["expected_pid"]
    before = resident_snapshot(lab)
    lab.request(path, request, token="no-device", code=401)
    token = (lab.root / "state" / "admin.token").read_text().strip()
    assert lab.request(path, request, token=token, code=400)["error"] == "resident_stop_local_only"
    for key in request:
        wrong = dict(request)
        wrong[key] = -1 if key == "expected_pid" else "obsolete"
        lab.request(path, wrong, code=400 if key == "confirm_id" else 409)
    assert resident_snapshot(lab) == before
    result = lab.request(path, request)
    assert result == dict(ok=True, agent=agent, project=RES_PROJECT, status="stopped")
    lab.request(path, request, code=409)
    return request


def residents():
    with ExitStack() as stack:
        manual, _ = resident_lab(stack, False)
        home, api = resident_lab(stack, True)
        control_id = "9211"
        control_path = f"orchestrator/agents/{control_id}/"
        cases = [
            ("spawn", "创建一个叫 Willow 的常驻人员档案", dict(name=RESIDENT)),
            ("hire", "聘用 Willow 到 resbox 担任负责人，用 Pi 的 fixture/bench",
             dict(person=RESIDENT, project=RES_PROJECT, harness="pi", model="fixture/bench", is_leader=True)),
            ("switch", "把 Willow 的子代理型号换成 fixture/sub-v2",
             dict(person=RESIDENT, sub_model="fixture/sub-v2")),
            ("stop", "停止 Willow 的进程，保留任职", dict(person=RESIDENT)),
            ("restart", "重启 Willow 的进程", dict(person=RESIDENT)),
            ("fire", "把 Willow 从 resbox 解聘，保留档案", dict(person=RESIDENT)),
            ("kill", "确认永久销毁闲置人员 Willow 和历史", dict(person=RESIDENT, confirm_delete_history=True)),
        ]
        for verb, prompt, params in cases:
            action = "resident_" + verb
            print(f"checking {action}", flush=True)
            effect, receipt = home_action(manual, home, api, "chat_person", prompt, dict(action=action, **params))
            result = receipt["result"]
            assert result["action"] == effect["action"] == action
            if verb == "spawn":
                ref = manual.request("orchestrator/agents/spawn", dict(id=control_id, name=RESIDENT), code=201)
                assert ref["agent"]["display_name"] == result["name"] == RESIDENT
                home_id, identity = result["agent"], result["identity"]
                for lab, agent in ((home, home_id), (manual, control_id)):
                    cred = lab.root / "state" / "credentials" / f"agent-{agent}.json"
                    assert cred.stat().st_mode & 0o777 == 0o600
                    lab.request(f"agents/{agent}/memories", dict(content="Willow history", use_llm=False), code=201)
            elif verb == "hire":
                ref = manual.api(control_path + verb, project_name=RES_PROJECT, harness="pi",
                                 model="fixture/bench", is_leader=True)
                assert ref["agent"]["project_name"] == result["project"] == RES_PROJECT
                assert result["is_leader"] and result["model"] == "fixture/bench"
            elif verb == "switch":
                ref = manual.api(control_path + verb, sub_model="fixture/sub-v2")
                assert ref["agent"]["sub_model"] == result["sub_model"] == "fixture/sub-v2"
            elif verb == "stop":
                previous = manual_stop(manual, control_id)
                assert result["status"] == "stopped" and result["keeps_project_assignment"]
            elif verb == "restart":
                manual.api(control_path + verb)
                resident_snapshot(manual)
                manual.request(control_path + "stop", previous, code=409)
                assert resident_status(manual, control_id)["host_running"]
            elif verb == "fire":
                ref = manual.api(control_path + verb, force=False)
                assert ref["fired"] and result["preserves_identity"] and result["preserves_history"]
            else:
                ref = manual.api(control_path + verb, confirm_id=control_id)
                assert ref["killed"] and result["killed"]
            assert result["agent"] == home_id and result["identity"] == identity
            row = resident_snapshot(home)[0]
            same(resident_snapshot(manual)[0], row)
            if verb != "kill":
                assert "Willow history" in row["memory"]
                assert row["running"] == (verb in ("hire", "switch", "restart"))
                assert row["assigned"] == int(verb not in ("spawn", "fire"))
            else:
                assert not row["people"] and not row["assigned"]
                for lab, agent in ((home, home_id), (manual, control_id)):
                    assert f"agent-{agent}.json" not in files(lab)
            print(f"PASS {action}", flush=True)


if __name__ == "__main__":
    if not __debug__:
        raise SystemExit("team_config_parity requires enabled assertions")
    with ThreadPoolExecutor(max_workers=3) as pool:
        runs = [pool.submit(case) for case in (residents, configuration, groups, appointments, team)]
        for run in runs:
            run.result()
