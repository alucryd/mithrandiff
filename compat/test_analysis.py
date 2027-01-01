"""An admin analyzes existing code and opens issues for some of the findings."""

import json
import sqlite3
import time

import httpx
import pytest

from conftest import upgrade
from test_dashboard import PASSWORD, pages, rust_client, sign_in  # noqa: F401
from test_server import serve  # noqa: F401

API = "/api/repos/demo/repo/analysis"
REPOSITORY = (
    "INSERT INTO repos (platform, owner, repo, installation_id, private, exclude_patterns) "
    "VALUES ('github', 'demo', 'repo', 17, {}, '[\"old/*\"]')"
)
TABLES = ("analyses", "analysis_findings", "rules", "repos")


@pytest.fixture(params=["postgres", "sqlite"])
def server(request, mithrandiff, serve, database, pages, tmp_path):  # noqa: F811
    """Start a server with a repository, and run SQL on its database."""
    url, app, _ = database

    def execute(sql):
        if request.param == "postgres":
            app._exec(sql)
            return
        with sqlite3.connect(tmp_path / "indexes" / "_app.db", timeout=5) as db:
            db.execute(sql)

    def clear():
        for table in TABLES:
            app._exec(f"DELETE FROM {table}")

    clear()
    options = {"database": url} if request.param == "postgres" else {}
    if request.param == "sqlite":
        env = {"MIRA_INDEX_DIR": str(tmp_path / "indexes"), "ADMIN_PASSWORD": PASSWORD}
        assert "listening on" in upgrade(mithrandiff, tmp_path, "", **env)

    # One request at a time, unless a test asks for more.
    def start(review=None, **more):
        review = {"self_critique": False, "max_concurrent_chunks": 1, **(review or {})}
        return serve(publish=True, pages=pages, review=review, **options, **more)

    yield start, execute
    clear()


def finding(path, title, line=1, category="bug", quote="one"):
    return {
        "path": path,
        "line": line,
        "severity": "warning",
        "category": category,
        "title": title,
        "body": f"{title} in {path}",
        "confidence": 0.9,
        "existing_code": quote,
        "suggestion": "fixed()",
    }


def answer(call, *findings):
    call.reply(json.dumps({"comments": findings, "summary": ""}))


def ended(client, status="completed"):
    for _ in range(200):
        last = client.get(API).json()
        if last["status"] != "running":
            break
        time.sleep(0.02)
    assert last["status"] == status, last
    return last


def test_analysis_and_issues(server):
    start, execute = server
    with start() as sim, rust_client(sim)() as admin:
        sign_in(admin)
        assert admin.post(API, json={}).status_code == 404
        execute(REPOSITORY.format("false"))
        execute(
            "INSERT INTO rules (owner, repo, content, state, technologies) "
            "VALUES ('', '', 'Check the grain', 'active', 'dbt')"
        )
        assert admin.get(API).json() is None
        sim.files = {
            "src/a.rs": "one\ntwo\n",
            "src/b.rs": "one\n",
            "src/AGENTS.md": "Never panic",
            "old/c.rs": "excluded-canary\n",
            "old/AGENTS.md": "excluded-canary",
            "docs/d.rs": "one\n",
            "dbt/dbt_project.yml": "name: x\n",
            "dbt/e.sql": "one\n",
        }
        size = admin.get(f"{API}-estimate", params={"folder": "/src/"}).json()
        assert size == {"files": 2, "too_large": 0, "tokens": 3}

        # Only the folder. The conventions and the rules for its files apply.
        assert admin.post(API, json={"folder": "src"}).json() == {"status": "running"}
        call = sim.call()
        prompt = str(call.body["messages"])
        assert "src/a.rs" in prompt and "src/b.rs" in prompt and "docs/d.rs" not in prompt
        assert "not a pull request" in prompt and "Never panic" in prompt
        assert "excluded-canary" not in prompt and "Check the grain" not in prompt
        assert admin.post(API, json={}).status_code == 409
        found = [
            finding("src/a.rs", "Panics"),
            finding("src/a.rs", "Leaks", 2, quote="two"),
            finding("src/b.rs", "Injection", category="security"),
        ]
        answer(call, *found)
        last = ended(admin)
        assert (last["files"], last["done"], last["sha"]) == (2, 2, sim.sha)
        assert last["tokens"] > 0 and last["created_by"] == "admin"
        shown = {f["title"]: f for f in last["findings"]}
        assert {title: f["blocked"] for title, f in shown.items()} == {
            "Panics": False,
            "Leaks": False,
            "Injection": True,
        }
        assert sim.writes == []

        def choose(*titles):
            chosen = {"analysis": last["id"], "findings": [shown[t]["number"] for t in titles]}
            return admin.post(f"{API}/issues", json=chosen).json()

        # Public, so this one stays here, but does not hold up the others.
        both = choose("Injection", "Panics")
        assert both["opened"] == 1 and "public repository" in both["error"]
        path, body, _ = sim.writes[0]
        assert (path, body["title"]) == ("/repos/demo/repo/issues", "Panics")
        link = f"https://github.com/demo/repo/blob/{sim.sha}/src/a.rs#L1"
        assert link in body["body"] and "```\nfixed()\n```" in body["body"]
        # Not twice.
        assert choose("Panics") == {"opened": 0, "error": None}
        assert len(sim.writes) == 1

        # A refusal can be repeated. Without an answer, the issue may exist.
        for status, state in ((403, ""), (502, "opening")):
            sim.issue_status = status
            assert choose("Leaks")["error"]
            now = {f["title"]: f["issue"] for f in admin.get(API).json()["findings"]}
            assert now == {
                "Panics": "https://github.com/demo/repo/issues/1",
                "Leaks": state,
                "Injection": "",
            }
        sim.has_issues = False
        assert "turned off" in choose("Leaks")["error"]

        # The next analysis recognises what has an issue, and reads everything else.
        assert admin.post(API, json={}).status_code == 200
        call = sim.call()
        prompt = str(call.body["messages"])
        assert "docs/d.rs" in prompt and "Only for dbt files: Check the grain" in prompt
        assert "excluded-canary" not in prompt
        answer(call, finding("src/a.rs", "May panic"), finding("docs/d.rs", "Panics"))
        similar = {f["path"]: f["similar"] for f in ended(admin)["findings"]}
        assert similar == {"src/a.rs": "https://github.com/demo/repo/issues/1", "docs/d.rs": None}


def agent(sim, client, access="read-only"):
    """Call a tool with a key of whoever is signed in."""
    new = {"name": "a", "current_password": PASSWORD, "access": access}
    key = client.post("/api/auth/mcp-keys", json=new).json()["key"]

    def ask(tool="get_analysis", **arguments):
        call = {"name": tool, "arguments": {"owner": "demo", "repo": "repo"} | arguments}
        body = {"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": call}
        headers = {"Authorization": f"Bearer {key}"}
        answer = httpx.post(f"http://{sim.host}/mcp", json=body, headers=headers).json()
        result = answer["result"]
        return result["content"][0]["text"] if result["isError"] else result["structuredContent"]

    return ask


def test_agents_can_read_an_analysis(server):
    start, execute = server
    with start(mcp="read-only") as sim, rust_client(sim)() as admin:
        sign_in(admin)
        execute(REPOSITORY.format("false"))
        ask = agent(sim, admin)
        assert "no analysis yet" in ask() and "404" in ask(repo="gone")
        # Each is a batch of its own.
        sim.files = {f"{name}.rs": "one\n" + "x = 1\n" * 13_000 for name in "ab"}
        assert admin.post(API, json={}).status_code == 200
        answer(
            sim.call(),
            finding("a.rs", "Panics"),
            finding("a.rs", "Injection", 2, category="security", quote="x = 1"),
        )
        waiting = sim.call()
        # While it runs, the same as the dashboard shows.
        last = ask()
        assert (last["status"], last["done"], last["total"]) == ("running", 1, 2)
        assert last == {**admin.get(API).json(), "total": 2}
        assert [f["blocked"] for f in last["findings"]] == [False, True]
        answer(waiting, finding("b.rs", "Leaks"))
        ended(admin)

        def titles(**arguments):
            last = ask(**arguments)
            assert last["total"] == 3
            return [f["title"] for f in last["findings"]]

        assert titles(limit=2) == ["Panics", "Injection"]
        assert titles(limit=2, offset=2) == ["Leaks"] and titles(offset=9) == []
        assert "from 1 to 200" in ask(limit=0)


def test_findings_are_closed(server):
    start, execute = server
    with start(mcp="read-write") as sim, rust_client(sim)() as admin:
        sign_in(admin)
        execute(REPOSITORY.format("false"))
        sim.files = {"a.rs": "one\ntwo\nthree\n"}
        assert admin.post(API, json={}).status_code == 200
        answer(
            sim.call(),
            finding("a.rs", "Panics"),
            finding("a.rs", "Leaks", 2, quote="two"),
            finding("a.rs", "Injection", 3, category="security", quote="three"),
        )
        last = ended(admin)
        number = {f["title"]: f["number"] for f in last["findings"]}

        def change(path, *titles, **more):
            chosen = {"analysis": last["id"], "findings": [number.get(t, 99) for t in titles]}
            return admin.post(f"{API}/{path}", json=chosen | more)

        def states():
            found = admin.get(API).json()["findings"]
            return {f["title"]: (f["closed"], f["reason"]) for f in found}

        # Also one that must not become an issue.
        both = change("close", "Leaks", "Injection", state="dismissed", reason=" Checked in `b` ")
        assert both.json() == {"changed": 2, "error": None}
        dismissed = ("dismissed", "Checked in `b`")
        assert states() == {"Panics": ("", ""), "Leaks": dismissed, "Injection": dismissed}
        refused = change("issues", "Leaks").json()
        assert refused["opened"] == 0 and "Closed" in refused["error"] and sim.writes == []
        assert change("close", "Leaks", state="open", reason="x").json()["changed"] == 1
        assert states()["Leaks"] == ("", "")
        assert change("close", "Leaks", state="odd").status_code == 422
        assert change("close", state="fixed").status_code == 400
        other = "/api/repos/demo/gone/analysis/close"
        body = {"analysis": last["id"], "findings": [0], "state": "fixed"}
        assert admin.post(other, json=body).status_code == 404

        # An agent does the same, and what has an issue stays as it is.
        ask = agent(sim, admin, "read-write")
        chosen = {"analysis": last["id"], "findings": [number["Panics"]]}
        assert ask("open_issues", **chosen) == {"opened": 1, "error": None}
        assert len(sim.writes) == 1
        chosen["findings"] += [number["Leaks"], 99]
        closed = ask("close_findings", **chosen, state="fixed", reason="#7")
        assert closed["changed"] == 1 and "have an issue" in closed["error"]
        assert states()["Panics"] == ("", "") and states()["Leaks"] == ("fixed", "#7")
        assert "Unknown tool" in agent(sim, admin)("close_findings", **chosen, state="fixed")

        # Closed while its issue is opened: the issue wins. Without one, it can be reopened.
        sim.private = True
        for title, status, state in (
            ("Injection", 502, ("dismissed", "")),
            ("Leaks", 201, ("", "")),
        ):
            change("close", title, state="open")
            sim.issue_status = status
            sim.while_opening = lambda title=title: change("close", title, state="dismissed")
            change("issues", title)
            assert states()[title] == state
        assert change("close", "Injection", state="open").json()["changed"] == 1
        assert states()["Injection"] == ("", "")


def test_analysis_keeps_what_it_found(server):
    start, execute = server
    with start() as sim, rust_client(sim)() as admin:
        sign_in(admin)
        execute(REPOSITORY.format("true"))
        # Each is a batch of its own.
        sim.files = {f"{name}.rs": "one\n" + "x = 1\n" * 13_000 for name in "abcde"}
        assert admin.post(API, json={}).status_code == 200
        answer(sim.call(), finding("a.rs", "Panics", category="security"))
        waiting = sim.call()
        last = admin.get(API).json()
        assert (last["status"], last["done"], last["files"]) == ("running", 1, 5)
        assert [f["blocked"] for f in last["findings"]] == [False]
        assert admin.delete(API).json() == {"status": "cancelling"}
        assert [f["title"] for f in ended(admin, "cancelled")["findings"]] == ["Panics"]
        assert waiting.disconnected.wait(3)
        assert admin.delete(API).json() == {"status": "not_running"}

        # Excluded conventions do not reach the model either.
        execute("UPDATE repos SET exclude_patterns = '[\"src/AGENTS.md\"]'")
        sim.files = {"src/a.rs": "one\n", "src/AGENTS.md": "excluded-canary"}
        assert admin.post(API, json={}).status_code == 200
        call = sim.call()
        assert "excluded-canary" not in str(call.body["messages"])
        answer(call)
        ended(admin)

        # Stop when the model is gone, not after every file.
        sim.expected_error = "analysis of demo/repo failed"
        sim.files = {f"{name}.rs": "x = 1\n" * 13_000 for name in "abcde"}
        assert admin.post(API, json={}).status_code == 200
        for _ in range(3):
            sim.call().reply("private-canary", 400)
        last = ended(admin, "failed")
        assert "did not answer" in last["error"] and last["done"] == 0
        assert sim.calls.empty()

        # Nor does it go on for a repository that was renamed or removed.
        for change in (
            "UPDATE analyses SET repo = 'renamed' WHERE status = 'running'",
            "DELETE FROM repos",
        ):
            assert admin.post(API, json={}).status_code == 200
            call = sim.call()
            execute(change)
            answer(call, finding("a.rs", "Lost"))
            for _ in range(200):
                if not admin.get("/api/activity/running").json():
                    break
                time.sleep(0.02)
            assert admin.get("/api/activity/running").json() == [] and sim.calls.empty()

        # A killed server leaves it as running.
        execute(REPOSITORY.format("true"))
        execute(
            "INSERT INTO analyses (owner, repo, id, folder, status, created_by) "
            "VALUES ('demo', 'repo', 9999999999999, '', 'running', 'admin')"
        )
        ended(admin, "interrupted")


@pytest.mark.parametrize("limit", ["model_slots", "max_concurrent_chunks"])
def test_batches_run_at_once(server, limit):
    start, execute = server
    with start(review={limit: 3, "quality_pass": True}) as sim, rust_client(sim)() as admin:
        sign_in(admin)
        execute(REPOSITORY.format("true"))
        sim.files = {f"{name}.rs": "one\n" + "x = 1\n" * 13_000 for name in "abc"}
        assert admin.post(API, json={}).status_code == 200

        def asked(call):
            text = str(call.body["messages"])
            return next(name for name in "abc" if f"{name}.rs" in text)

        # Both passes of the first batch, and one of the next. Not more.
        calls = {"a": [], "b": [], "c": []}
        for _ in range(3):
            call = sim.call()
            calls[asked(call)].append(call)
        assert [len(c) for c in calls.values()] == [2, 1, 0]
        time.sleep(0.3)
        assert sim.calls.empty()
        # The second batch ends first and is kept, also if the first never does.
        answer(calls["b"].pop(), finding("b.rs", "Leaks"))
        call = sim.call()
        assert asked(call) == "b"
        answer(call)
        assert asked(sim.call()) == "c"
        for _ in range(200):
            if admin.get(API).json()["done"]:
                break
            time.sleep(0.02)
        assert admin.delete(API).json() == {"status": "cancelling"}
        last = ended(admin, "cancelled")
        assert last["done"] == 1
        assert [f["title"] for f in last["findings"]] == ["Leaks"]

        # Nothing is lost or mixed up when all of them end.
        assert admin.post(API, json={}).status_code == 200
        for _ in range(6):
            call = sim.call()
            answer(call, finding(f"{asked(call)}.rs", "Panics"))
        last = ended(admin)
        assert last["done"] == 3
        assert sorted(f["path"] for f in last["findings"]) == ["a.rs", "b.rs", "c.rs"]
        assert sorted(f["number"] for f in last["findings"]) == [0, 1, 2]


def test_only_admins_analyze(serve, database, pages):  # noqa: F811
    url, app, _ = database
    app.register_repo("demo", "repo", 17)
    app.create_user("ann", PASSWORD)
    try:
        options = {"database": url, "pages": pages, "publish": True, "mcp": "read-only"}
        with serve(**options) as sim, rust_client(sim)() as ann:
            sign_in(ann, "ann")
            assert "403" in agent(sim, ann)()
            for method, path in [
                ("GET", API),
                ("GET", f"{API}-estimate"),
                ("POST", API),
                ("DELETE", API),
                ("POST", f"{API}/issues"),
                ("POST", f"{API}/close"),
            ]:
                body = {"analysis": 1, "findings": [1]} if method == "POST" else None
                assert ann.request(method, path, json=body).status_code == 403, path
        with serve(database=url, pages=pages) as sim, rust_client(sim)() as admin:
            sign_in(admin)
            assert admin.post(API, json={}).status_code == 501
    finally:
        app._exec("DELETE FROM users WHERE username = 'ann'")
        app._exec("DELETE FROM repos")
