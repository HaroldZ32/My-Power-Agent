"""M59 V5/V6: Secretary live host model discovery, colloquial matching, and uncertainty reporting."""
import contextlib
import json
from pathlib import Path
import shutil
import tempfile

from harness_profiles import endpoint
from personal_tools import Chat, model_input, say, turns
from roadmap_lab import BINS, Lab, nonce
from terminal_lab import Terminal


def write_pi_source(folder, api, model_ids):
    folder.mkdir(mode=0o700, exist_ok=True)
    auth = folder / "auth.json"
    auth.write_text(json.dumps(dict(fixture=dict(type="api_key", key=api.secret))))
    auth.chmod(0o600)
    models = [
        dict(id=mid, name=mid, contextWindow=65536, maxTokens=4096, reasoning=mid.endswith("-pro"))
        for mid in model_ids
    ]
    cfg = folder / "models.json"
    cfg.write_text(json.dumps(dict(providers=dict(fixture=dict(
        baseUrl=api.base + "/v1", api="openai-completions", models=models
    )))))
    cfg.chmod(0o600)


def setup_empty_catalog(lab, stack, script, model_ids=("glm-5.3-flash", "glm-5.3", "glm-5.4"), *, bins=BINS):
    tool = shutil.which("pi")
    assert tool, "pi binary required"
    lab.env["MPA_PI_BIN"] = tool
    api = lab.apis["desk"] = stack.enter_context(endpoint("pi", 0))
    api.RequestHandlerClass = Chat
    api.prompts, api.requests, api.script = [], [], script
    folder = lab.home / "private-desk"
    write_pi_source(folder, api, model_ids)
    ambient = lab.home / "ambient-pi"
    write_pi_source(ambient, api, model_ids)
    lab.env["MPA_PI_SOURCE_AGENT_DIR"] = str(ambient)
    ref = lab.cli("mpa", "models", "source", "import", "pi", "desk", str(folder))["source_ref"]
    lab.refs["desk"] = ref
    api.process = stack.enter_context(lab.serve(bins))
    # Configure secretary directly via service.apply WITHOUT creating any profile or default!
    status = lab.api("models", action="service.list")
    req = dict(version=status["version"], changes=[dict(
        agent="secretary", harness="pi", model="fixture/" + model_ids[-1]
    )])
    preview = lab.api("models", action="service.preview", **req)
    lab.api("models", action="service.apply", request_id=nonce(), preview=preview["preview"], **req)
    listed = lab.api("models", action="list")
    assert not listed["profiles"] and not listed["defaults"], listed
    api.owner = lab.api("secretary", action="status")["agent_id"]
    return api


def exercise(lab):
    def script(api, messages, names):
        tools = [m["content"] for m in messages if m["role"] == "tool"]
        if api.case == "empty_colloquial":
            if tools:
                data = json.loads(tools[-1])
                assert data["state"] == "verified", data
                assert data["empty_catalog"] is True, data
                assert data["saved_profiles"] == [], data
                # The running secretary contributes a real observation (D4).
                # Catalog discovery alone must not verify the candidate.
                assert 0 < data["verified_ms"] <= data["observed_ms"], data
                flash, = [m for m in data["discoverable_models"][0]["models"] if m["id"] == "glm-5.3-flash"]
                assert flash["verified_ms"] is None and flash["verification_state"] == "unknown", flash
                assert data["match_result"]["match_state"] == "unique_match", data
                assert data["match_result"]["unique"]["selection"] == "fixture/glm-5.3-flash", data
                assert data["match_result"]["unique"]["candidate_ref"].startswith("cand-"), data
                assert len(data["discoverable_models"]) == 1, data
                assert data["discoverable_models"][0]["total_discovered"] == 3, data
                return "UNIQUE-FLASH-FOUND"
            return "chat_lookup", dict(view="models", harness="pi", query="GLM5.3 Flash")
        if api.case == "counter_53":
            if tools:
                data = json.loads(tools[-1])
                assert data["match_result"]["match_state"] == "unique_match", data
                assert data["match_result"]["unique"]["selection"] == "fixture/glm-5.3", data
                return "COUNTER-53-EXACT"
            return "chat_lookup", dict(view="models", harness="pi", query="glm-5.3")
        if api.case == "no_match":
            if tools:
                data = json.loads(tools[-1])
                assert data["match_result"]["match_state"] == "no_match", data
                assert data["match_result"]["unique"] is None, data
                return "NO-MATCH-REPORTED"
            return "chat_lookup", dict(view="models", harness="pi", query="glm-5.9")
        if api.case == "two_sources":
            if tools:
                data = json.loads(tools[-1])
                assert data["match_result"]["match_state"] == "ambiguous_multiple_sources", data
                assert data["match_result"]["unique"] is None, data
                return "AMBIGUOUS-SOURCES-REPORTED"
            return "chat_lookup", dict(view="models", harness="pi", query="GLM5.3 Flash", refresh=True)
        if api.case == "pick_account":
            if tools:
                data = json.loads(tools[-1])
                assert data["match_result"]["match_state"] == "unique_match", data
                assert data["match_result"]["unique"]["account"] == "backup", data
                return "ACCOUNT-FILTER-EXACT"
            return "chat_lookup", dict(view="models", harness="pi", account="backup", query="GLM5.3 Flash")
        if api.case == "missing_account":
            if tools:
                data = json.loads(tools[-1])
                assert data["incomplete"] is True, data
                assert "model_source_unavailable" in data["reasons"], data
                assert data["match_result"]["match_state"] == "uncertain_incomplete_discovery", data
                assert data["match_result"]["unique"] is None, data
                return "MISSING-ACCOUNT-NO-FALLBACK"
            return "chat_lookup", dict(view="models", harness="pi", account="nonexistent", query="GLM5.3 Flash")
        raise AssertionError(api.case)

    with contextlib.ExitStack() as stack:
        api = setup_empty_catalog(lab, stack, script)
        before_models = lab.api("models", action="list")
        with Terminal(lab).open("zh", 120, 36) as tty:
            # 1. Empty catalog + colloquial "GLM5.3 Flash" resolves uniquely via live Pi discovery.
            api.case = "empty_colloquial"
            say(tty, "查一下 Pi 上有没有 GLM5.3 Flash")
            tty.wait("UNIQUE-FLASH-FOUND", absent=("正在回复", "读取许可"), timeout=45)
            # 2. Counter-example "glm-5.3" matches only glm-5.3, never glm-5.3-flash.
            api.case = "counter_53"
            say(tty, "再查 glm-5.3")
            tty.wait("COUNTER-53-EXACT", absent=("正在回复", "读取许可"), timeout=45)
            # 3. Non-existent model reports no_match clearly.
            api.case = "no_match"
            say(tty, "有没有 glm-5.9")
            tty.wait("NO-MATCH-REPORTED", absent=("正在回复", "读取许可"), timeout=45)
            # 4. Import a second Pi source offering the same model -> ambiguous_multiple_sources.
            backup_folder = lab.home / "private-backup"
            write_pi_source(backup_folder, api, ("glm-5.3-flash", "glm-5.3", "glm-5.4"))
            lab.cli("mpa", "models", "source", "import", "pi", "backup", str(backup_folder))
            api.case = "two_sources"
            say(tty, "现在再核对 GLM5.3 Flash")
            tty.wait("AMBIGUOUS-SOURCES-REPORTED", absent=("正在回复", "读取许可"), timeout=45)
            # 5. Explicit account alias disambiguates without falling back.
            api.case = "pick_account"
            say(tty, "只看 backup 账号的 GLM5.3 Flash")
            tty.wait("ACCOUNT-FILTER-EXACT", absent=("正在回复", "读取许可"), timeout=45)
            # 6. Missing explicit account reports unavailable, never silently substitutes another source.
            api.case = "missing_account"
            say(tty, "只看 nonexistent 账号")
            tty.wait("MISSING-ACCOUNT-NO-FALLBACK", absent=("正在回复", "读取许可"), timeout=45)
        # Read-only discovery must NEVER auto-create any saved profile or default!
        after_models = lab.api("models", action="list")
        assert after_models["profiles"] == [] and after_models["defaults"] == []
        assert after_models["version"] == before_models["version"]
        assert not turns(lab)["pending"]
        print("M59 V5/V6 empty catalog discovery, colloquial matching, counter-examples, multi-source & no-fallback OK",
              api.posts, "Pi chat posts")


if __name__ == "__main__":
    with tempfile.TemporaryDirectory(prefix="m59-discovery-") as home:
        exercise(Lab(Path(home)))
