"""The dashboard's accounts must answer like Python and share its rows."""

import asyncio
import hashlib
import json
import re
import subprocess
import sys
import time
from contextlib import asynccontextmanager
from pathlib import Path

import httpx
import pytest
from fastapi import FastAPI
from fastapi.testclient import TestClient
from mcp import ClientSession, StdioServerParameters
from mcp.client.stdio import stdio_client
from mcp.client.streamable_http import streamable_http_client

from conftest import renamed
from mira import config
from mira.config import FilterConfig, ReviewConfig
from mira.dashboard.auth import AuthMiddleware, create_auth_router
from mira.dashboard.db import WebhookSkip
from mira.index.pg_store import PgIndexStore
from mira.index.store import ExternalRef, FileSummary, SymbolInfo
from mira.mcp_server import create_server
from mira.platforms.mcp import MCPHttp
from mira.review_outcome import ReviewOutcome
from test_server import CLEAN, DIFF, REPLY, SECRET, add_thread, serve  # noqa: F401
from test_tools import grep, read, use

PASSWORD = "synthetic"


@pytest.fixture
def pages(tmp_path):
    root = tmp_path / "dist"
    (root / "assets").mkdir(parents=True)
    (root / "index.html").write_text("<title>Mira</title>")
    (root / "assets" / "app.js").write_text("run()")
    (tmp_path / "private.txt").write_text("private-canary")
    return root


@pytest.fixture
def clean(database):
    url, app, _ = database
    yield url, app
    app._exec("DELETE FROM users WHERE username <> 'admin'")
    app._exec("DELETE FROM sessions")
    app._exec("DELETE FROM mcp_api_keys")
    app._exec(
        "DELETE FROM settings WHERE key IN ('bot_name', 'setup_complete', 'global_review_overrides', 'indexing_model', 'review_model', 'security_model', 'indexing_temperature', 'review_thinking_mode', 'security_thinking_mode', 'critique_thinking_mode', 'walkthrough_thinking_mode', 'api_style')"
    )
    app.update_password(1, PASSWORD)
    app.set_user_theme(1, "dark")


def python_client(app):
    server = FastAPI()
    server.add_middleware(AuthMiddleware, db=app)
    server.include_router(create_auth_router(app))
    return lambda: TestClient(server)


def rust_client(sim):
    return lambda: httpx.Client(base_url=f"http://{sim.host}", timeout=20)


def sign_in(client, name="admin", password=PASSWORD, **headers):
    body = {"username": name, "password": password}
    return client.post("/api/auth/login", json=body, headers=headers)


def journey(connect):
    """What an admin and a member do, as comparable answers."""
    seen = []
    ids = {}

    def note(response):
        body = response.json()
        for row in body if isinstance(body, list) else [body, body.get("user") or {}]:
            if row.get("username", "admin") != "admin":
                ids[row["username"]] = row["id"]
            row.update(
                {k: "set" for k in ("id", "key", "last_login_at", "created_at") if row.get(k)}
            )
            row.update({k: "set" for k in ("expires_at",) if row.get(k)})
        if isinstance(body, list):
            for row in body:
                row.pop("theme", None)  # Python lists its default instead of the user's.
        # Validation messages are written differently.
        body = "invalid" if response.status_code == 422 else body
        seen.append(
            (response.request.method, response.request.url.path, response.status_code, body)
        )
        return response

    def paths(seen):
        numbers = {f"/{number}": f"/<{name}>" for name, number in ids.items()}
        for method, path, status, body in seen:
            for number, name in numbers.items():
                path = path.replace(number, name)
            yield method, path, status, body

    with connect() as admin, connect() as member, connect() as other:
        note(admin.get("/api/auth/me"))
        note(sign_in(admin, password="wrong"))
        note(sign_in(admin, name="nobody"))
        note(admin.post("/api/auth/login", json={"username": "admin"}))
        note(sign_in(admin))
        note(admin.get("/api/auth/me"))
        note(admin.put("/api/auth/theme", json={"theme": "light"}))
        note(admin.put("/api/auth/theme", json={"theme": "pink"}))
        note(admin.get("/api/auth/me"))

        new = {"username": "ann", "password": "first é"}
        note(admin.post("/api/auth/users", json=new))
        note(admin.get("/api/auth/users"))
        note(admin.delete("/api/auth/users/1"))

        note(sign_in(member, "ann", "first é"))
        note(sign_in(other, "ann", "first é"))
        note(member.get("/api/auth/users"))
        note(member.post("/api/auth/users", json=new))
        note(member.delete("/api/auth/users/1"))
        note(member.post("/api/auth/users/1/password", json={"new_password": "x"}))

        def change(current, new):
            body = {"current_password": current, "new_password": new}
            return note(member.post("/api/auth/change-password", json=body))

        change("wrong", "second")
        change("first é", "")
        change("first é", "second")
        note(member.get("/api/auth/me"))
        note(other.get("/api/auth/me"))  # The old password's session has ended.

        def key(client, **body):
            return note(client.post("/api/auth/mcp-keys", json={"name": "cli", **body}))

        key(member, current_password="wrong")
        key(member, current_password="second", access="read-write")
        key(member, current_password="second", name="  ")
        key(member, current_password="second", name="x" * 81)
        key(member, current_password="second", expires_in_days=0)
        key(member, current_password="second", access="everything")
        made = member.post(
            "/api/auth/mcp-keys",
            json={"name": " cli ", "current_password": "second", "expires_in_days": 30},
        )
        assert made.headers["cache-control"] == "no-store"
        secret = made.json()["key"]
        note(made)
        listed = member.get("/api/auth/mcp-keys").json()
        assert secret not in str(listed)
        note(member.get("/api/auth/mcp-keys"))
        assert admin.delete(f"/api/auth/mcp-keys/{listed[0]['id']}").status_code == 404
        assert member.delete(f"/api/auth/mcp-keys/{listed[0]['id']}").json() == {"ok": True}
        key(admin, current_password=PASSWORD, access="read-write")

        user = ids["ann"]
        note(admin.post(f"/api/auth/users/{user}/password", json={"new_password": ""}))
        note(admin.post(f"/api/auth/users/{user}/password", json={"new_password": "third"}))
        note(member.get("/api/auth/me"))
        note(sign_in(member, "ann", "third"))
        note(admin.delete(f"/api/auth/users/{user}"))
        note(member.get("/api/auth/me"))
        note(admin.post("/api/auth/logout"))
        note(admin.get("/api/auth/me"))
    return list(paths(seen))


def test_accounts_answer_like_python(serve, clean, pages):  # noqa: F811
    url, app = clean
    python = journey(python_client(app))
    app.set_user_theme(1, "dark")
    app._exec("DELETE FROM mcp_api_keys")
    app._exec("UPDATE users SET last_login_at = 0")
    with serve(database=url, pages=pages) as sim:
        rust = journey(rust_client(sim))
    assert len(rust) > 35
    for ours, theirs in zip(rust, python, strict=True):
        assert ours == theirs


def test_sessions_passwords_and_keys_work_in_both(serve, clean, pages):  # noqa: F811
    url, app = clean
    legacy = hashlib.sha256(b"mira_salt_v1:" + PASSWORD.encode()).hexdigest()
    app._exec(f"UPDATE users SET password_hash = '{legacy}' WHERE id = 1")
    with serve(database=url, pages=pages) as sim:
        rust, python = rust_client(sim)(), python_client(app)()
        with rust, python:
            # Protected at the start, before anyone signs in.
            ((wrapped,),) = app._rows("SELECT password_hash FROM users WHERE id = 1")
            assert wrapped.startswith("sha256-pbkdf2$") and legacy not in wrapped
            assert sign_in(rust, password="wrong").status_code == 401
            assert sign_in(rust, password=legacy).status_code == 401
            first = sign_in(rust)
            # Without HTTPS a Secure cookie would never come back.
            assert "Secure" not in first.headers["set-cookie"]
            python.cookies.set("mira_session", rust.cookies["mithrandiff_session"])
            assert python.get("/api/auth/me").json()["username"] == "admin"
            # The old hash was replaced by one Python accepts.
            assert app._rows("SELECT password_hash FROM users WHERE id = 1")[0][0] != wrapped
            assert app.authenticate("admin", PASSWORD)
            body = {"name": "k", "current_password": PASSWORD, "access": "read-write"}
            key = rust.post("/api/auth/mcp-keys", json=body).json()["key"]
            user, writes = app.validate_mcp_key(key)
            assert user.username == "admin" and writes

            cookie = sign_in(rust_client(sim)(), **{"X-Forwarded-Proto": "https"}).headers[
                "set-cookie"
            ]
            theirs = sign_in(TestClient(python.app, base_url="https://testserver"))
            parts = [set(c.lower().split("; ")[1:]) for c in (cookie, theirs.headers["set-cookie"])]
            assert parts[0] == parts[1]

            app._exec("UPDATE sessions SET expires_at = NOW() - INTERVAL '1 second'")
            assert rust.get("/api/auth/me").json() == {"error": "Session expired"}


def test_wrong_passwords_are_limited(serve, clean, pages):  # noqa: F811
    with serve(database=clean[0], pages=pages) as sim, rust_client(sim)() as client:
        near, far = ({"X-Forwarded-For": f"192.0.2.{n}"} for n in (1, 2))
        # Right ones do not count.
        codes = [sign_in(client, **near).status_code for _ in range(2)]
        codes += [sign_in(client, password="wrong", **near).status_code for _ in range(10)]
        assert codes == [200] * 2 + [401] * 10
        refused = sign_in(client, **near)
        assert refused.status_code == 429 and "15 minutes" in refused.json()["error"]
        assert sign_in(client, **far).status_code == 200

        # Someone signed in cannot guess the password elsewhere, with one shared limit.
        def change(password):
            body = {"current_password": password, "new_password": PASSWORD}
            return client.post("/api/auth/change-password", json=body, headers=far).status_code

        def key(password):
            body = {"name": "k", "current_password": password}
            return client.post("/api/auth/mcp-keys", json=body, headers=far).status_code

        assert [change(PASSWORD), key(PASSWORD)] == [200, 201]
        assert [f("wrong") for f in (change, key) * 5] == [400, 403] * 5
        assert [change(PASSWORD), key(PASSWORD)] == [429] * 2
        assert sign_in(client, **far).status_code == 429


def test_pages_and_unknown_paths(serve, clean, pages):  # noqa: F811
    url, app = clean
    with serve(database=url, pages=pages) as sim, rust_client(sim)() as client:
        for path in ("/", "/repos/demo/repo", "/login"):
            page = client.get(path)
            assert page.status_code == 200 and "<title>Mira" in page.text
        script = client.get("/assets/app.js")
        assert script.text == "run()" and "javascript" in script.headers["content-type"]
        for path in ("/%2e%2e/private.txt", "/assets/..%2f..%2fprivate.txt"):
            assert "canary" not in client.get(path).text
        # A page must never answer for the API.
        for path in ("/api/version", "/api/stats", "/api/repos/demo/repo", "/api/nonsense"):
            assert client.get(path).status_code == 401
        assert client.get("/mcp").status_code == client.post("/mcp").status_code == 404
        assert client.get("/health").json() == {"status": "ok"}

        # Another site's form cannot send JSON.
        form = client.post(
            "/api/auth/login", content='{"username":"a","password":"private-canary"}'
        )
        assert form.status_code == 422 and "canary" not in form.text

        sign_in(client)
        assert client.get("/api/indexing/estimate").status_code == 501
        assert client.get("/api/setup/status").json() == {"setup_complete": False, "repo_count": 0}
        assert client.get("/api/version").json()["bot_name"] == "miracodeai"
        app.set_setting("bot_name", "acme")
        app.set_setting("setup_complete", "true")
        assert client.get("/api/version").json()["bot_name"] == "acme"
        assert client.get("/api/setup/status").json()["setup_complete"]


def test_dashboard_is_off_unless_asked(serve, database, mithrandiff, pages, tmp_path):  # noqa: F811
    with serve(database=database[0]) as sim, rust_client(sim)() as client:
        assert client.get("/").status_code == client.get("/api/auth/me").status_code == 404
    config = tmp_path / "deployment.yaml"
    for env, reason in [
        ({"MITHRANDIFF_UI_DIST": str(pages), "MIRA_INDEX_DIR": str(tmp_path)}, "ADMIN_PASSWORD"),
        ({"MITHRANDIFF_UI_DIST": str(tmp_path), "DATABASE_URL": database[0]}, "index.html"),
    ]:
        env |= {
            "MITHRANDIFF_WEBHOOK_SECRET": SECRET,
            "MITHRANDIFF_GIT_TOKEN": "x",
            "TEST_MODEL_KEY": "x",
        }
        result = subprocess.run(
            [mithrandiff, "serve", "--config", str(config), "--port", "0"],
            env=env,
            capture_output=True,
            text=True,
            timeout=20,
        )
        assert result.returncode != 0 and reason in result.stderr


OUTCOME = json.loads(ReviewOutcome(None, 3, 2, 0, 1, "partial", "incomplete").to_json())
OUTCOMES = [
    OUTCOME | {"diagnostics": {"review_model": "private-canary"}},
    OUTCOME | {"status": "complete"},
    OUTCOME | {"version": 1.0},
    OUTCOME | {"drafted": 2},
    OUTCOME | {"drafted": 3, "delivered": True},
    OUTCOME | {"delivered": 0, "unknown": 0, "status": "not_attempted", "coverage": "skipped"},
    OUTCOME | {"coverage": "everything"},
    {k: v for k, v in OUTCOME.items() if k != "drafted"},
    [],
    "",
]
POLICIES = {
    "": '{"mode":"override","branches":[" dev* ","main"]}',
    "2": '{"mode":"disable","branches":["stale"]}',
    "3": '{"mode":"override","branches":[" "]}',
    "4": "damaged",
}


@pytest.fixture
def history(clean, monkeypatch, tmp_path):
    """Rows for every page, and Python's dashboard on the same database."""
    url, app = clean
    monkeypatch.setenv("DATABASE_URL", url)
    monkeypatch.setenv("MIRA_INDEX_DIR", str(tmp_path / "indexes"))
    from mira.dashboard import api

    monkeypatch.setattr(api, "_app_db", app)
    tables = [
        "repos",
        "files",
        "symbols",
        "imports",
        "external_refs",
        "review_events",
        "review_comments",
        "pr_replies",
        "learned_rules",
        "rules",
        "package_manifests",
        "vulnerabilities",
        "webhook_skips",
    ]

    def clear():
        for table in tables:
            app._exec(f"DELETE FROM {table}")

    clear()
    for suffix, policy in POLICIES.items():
        app.register_repo("demo", f"repo{suffix}", 7)
        app.set_repo_base_branch_policy("demo", f"repo{suffix}", policy)
    app.set_repo_status("demo", "repo", "ready", files_indexed=3, bump_last_indexed=True)
    app.set_repo_status("demo", "repo2", "failed", error="no access")
    app.register_repo("group/sub", "app", platform="gitlab")
    app.register_repo("demo", "repo", platform="gitlab")
    now = int(time.time())
    # The last one is not in the registry, so nothing may show it.
    for owner in ("demo", "_gitlab/group/sub", "_gitlab/demo", "gone"):
        repo = "app" if "sub" in owner else "repo"
        slug = f"{owner.removeprefix('_gitlab/')}/{repo}"
        store = PgIndexStore(owner, repo, url)
        for path in ("src/b.py", "src/a.py", "Z.py"):
            store.upsert_summary(
                FileSummary(
                    path,
                    "python",
                    f"{owner} é",
                    [
                        SymbolInfo("one", "function", "one()", ""),
                        SymbolInfo("two", "class", "", ""),
                    ],
                    ["src/c.py"],
                    external_refs=[ExternalRef(path, "docker_image", "x/y", "")],
                    loc=12,
                )
            )
        for i, stored in enumerate(OUTCOMES):
            event = store.record_review(
                i // 2 + 1,
                f"Élan {i} 100%",
                f"https://example.test/{slug}/pull/{i // 2 + 1}",
                3,
                1,
                i % 2,
                suggestions=1,
                files_reviewed=2,
                lines_changed=30,
                tokens_used=2_000_000_000,
                duration_ms=1500,
                categories="bug, style,,bug" if i % 3 else "",
                created_at=now - i * 5 * 86400 - len(owner),
                author="ann",
                author_avatar_url="https://example.test/ann.png",
                reviewed_paths='["src/a.py"]' if i % 2 else "damaged",
                outcome_json=json.dumps(stored) if stored != "" else "",
            )
            comment = {"path": "src/a.py", "line": 3, "severity": "4", "title": "T", "body": "B"}
            store.add_review_comments(event.id, i // 2 + 1, event.pr_url, [comment])
        store.record_reply(1, "", "bob", "Fixed", comment_path="src/a.py", in_reply_to_id=2**40)
        for path, version in [
            ("package.json", "^1"),
            ("package-lock.json", "1.2"),
            ("b/package.json", "^1"),
        ]:
            names = ["React", "zod"] if path == "package.json" else ["react"]
            found = [
                {
                    "name": n,
                    "kind": "npm",
                    "version": version,
                    "is_dev": n == "zod",
                    "file_path": path,
                }
                for n in names
            ]
            store.replace_manifest_packages(path, found)
        for severity in ("low", "critical", "odd"):
            found = [{"cve_id": f"CVE-{severity}", "summary": "S", "severity": severity}]
            store.replace_vulnerabilities_for_package(f"p-{severity}", "npm", "1", found)
    app.record_webhook_skip(WebhookSkip(now, "github", "a/b", 3, "pull_request", "author", "bot"))
    app.record_webhook_skip(WebhookSkip(now - 5, "gitlab", "a/b", None, "push", "branch", "x"))
    server = FastAPI()
    server.add_middleware(AuthMiddleware, db=app)
    server.include_router(create_auth_router(app))
    server.include_router(api.router)
    yield url, lambda: TestClient(server)
    clear()


def test_read_only_pages_answer_like_python(serve, history, pages):  # noqa: F811
    url, connect = history
    repo = "/api/repos/demo/repo"
    nested = "/api/repos/group/sub/app"
    paths = [
        "/api/repos",
        *(
            f"{base}{view}"
            for base in (repo, nested, "/api/repos/demo/repo2", "/api/repos/gone/repo")
            for view in (
                "",
                "/reviews",
                "/reviews?limit=2",
                "/packages",
                "/vulnerabilities",
                "/branch-policy",
            )
        ),
        "/api/repos/demo/repo3/branch-policy",
        "/api/repos/demo/repo4/branch-policy",
        "/api/activity",
        "/api/activity?limit=3",
        "/api/activity?repo=demo/repo2",
        "/api/activity?repo=group/sub/app&limit=4",
        "/api/activity?q=%C3%A9LAN+BUG&limit=5",
        "/api/activity?q=%231+sub/app",
        "/api/activity?q=100%25",
        "/api/activity?q=nothing_",
        "/api/activity/skipped-webhooks",
        "/api/activity/demo/repo/1",
        "/api/activity/demo/repo/5",
        "/api/activity/demo/repo/99",
        "/api/activity/gone/repo/1",
        *(f"/api/stats{period}" for period in ("", "?period=day", "?period=week", "?period=month")),
        *(f"/api/stats/timeseries{p}" for p in ("", "?period=week", "?period=month")),
        "/api/indexing/status",
    ]

    def normal(body, path):
        if path.startswith("/api/stats"):
            if isinstance(body, dict):
                body.pop("total_groups")  # No page shows it.
            else:
                for point in body:  # Shared with the totals, and ignored by the page.
                    point.pop("duration_ms", None), point.pop("files_reviewed", None)
        if path.startswith("/api/activity/demo") and "runs" in body:
            assert body.pop("runs") == []  # Python does not keep how a review went.
            for review in body["reviews"]:
                assert review.pop("steps") == review.pop("dropped") == []
                assert all(c.pop("details") == {} for c in review["comments"])
        for row in body if isinstance(body, list) else [body]:
            if row.get("last_indexed"):
                row["last_indexed"] = row["last_indexed"][:26].ljust(26, "0")
        return body

    with serve(database=url, pages=pages) as sim, rust_client(sim)() as rust, connect() as python:
        sign_in(rust)
        sign_in(python)
        for path in paths:
            ours, theirs = rust.get(path), python.get(path)
            assert ours.status_code == theirs.status_code, path
            assert "canary" not in ours.text, path
            assert normal(ours.json(), path) == normal(theirs.json(), path), path
        assert len(rust.get(f"{repo}/reviews").json()) == len(OUTCOMES)
        assert rust.get(f"{repo}/reviews").json()[0]["outcome"]["delivered"] == 2
        # Views that are not ported must not look like empty repositories.
        for view in ("files", "blast-radius.svg", "blast-radius?changed_paths=a", "rules"):
            assert rust.get(f"{repo}/{view}").status_code == 501
        assert rust.post("/api/repos/sync").status_code == 501


@pytest.fixture
def people(history, clean):
    """Pull requests in every state, their reviewers and who did what."""
    app = clean[1]
    tables = "contribution_days", "contributions", "contributors", "pull_requests", "pr_reviewers"

    def clear():
        for table in (*tables, "feedback_events"):
            app._exec(f"DELETE FROM {table}")

    clear()
    now, day = time.time(), 86400
    ages = [0.5, 2, 5, 9, 13, 40, 400]
    for i in range(28):
        opened = now - ages[i % 7] * day - i * 3600
        reviewed = opened + (i % 5) * 20000 if i % 4 else 0
        state = ("open", "merged", "closed", "open")[i // 7]
        number = i + 1
        app.upsert_pull_request(
            "demo",
            "repo",
            number,
            author="ann",
            state=state,
            draft=i % 6 == 0,
            created_at=opened,
            updated_at=opened + day,
            merged_at=opened + 30000 if state == "merged" else 0,
        )
        app.set_pr_first_review("demo", "repo", number, reviewed)
        for j, name in enumerate(("bob", "cy", "Zoé")):
            app.upsert_pr_reviewer(
                "demo",
                "repo",
                number,
                name,
                requested_at=opened if (i + j) % 3 else 0,
                responded_at=reviewed + j if (i * j) % 4 != 1 and reviewed else 0,
                state=("approved", "commented", "changes_requested")[(i + j) % 3],
                bare_approval=int(i % 2),
            )
    app.upsert_contributor("gitlab", "bob", avatar_url="https://example.test/wrong.png")
    app.upsert_contributor("github", "idle [bot]", is_bot=True)
    for i, kind in enumerate(
        ("commit", "pr_opened", "pr_merged", "review", "commit", "commit") * 3
    ):
        for login in ("ann", "bob"):
            app.record_contribution_for_login(
                "github",
                login,
                "demo",
                f"repo{i % 3}",
                kind,
                f"{login}-{i}",
                event_at=now - ages[i % 7] * day,
                avatar_url=f"https://example.test/{login}.png",
                additions=i,
                deletions=2,
            )
    for owner in ("demo", "_gitlab/demo", "gone"):
        store = PgIndexStore(owner, "repo", clean[0])
        for signal in ("accepted", "accepted", "rejected", "human_review"):
            store.record_feedback(1, "", "a.py", 1, "bug", "4", "T", signal, "bob", pr_author="ann")
    yield app, clear
    clear()


def test_insights_answer_like_python(serve, history, people, pages):  # noqa: F811
    url, connect = history
    app, clear = people
    everyone = [
        *(f"/api/review-insights/summary{q}" for q in ("", "?days=1", "?days=30&stale_days=10")),
        *(f"/api/review-insights/reviewers{q}" for q in ("", "?days=3", "?days=900")),
        *(f"/api/contributors/ann{q}" for q in ("", "?period=day", "?period=month")),
        "/api/contributors/bob",
        "/api/contributors/idle%20%5Bbot%5D",
        "/api/contributors/nobody",
    ]
    app.create_user("ann", "member")
    with serve(database=url, pages=pages) as sim, rust_client(sim)() as rust, connect() as python:
        sign_in(rust, "ann", "member")
        assert {rust.get(path).status_code for path in everyone} == {403}
        sign_in(rust)
        sign_in(python)

        def compare():
            for path in everyone:
                ours, theirs = rust.get(path), python.get(path)
                assert ours.status_code == theirs.status_code, path
                ours, theirs = ours.json(), theirs.json()
                for row in ours + theirs if isinstance(ours, list) else []:
                    # Python can show the picture of the same name on another platform.
                    assert "wrong" not in row["avatar_url"] or row in theirs
                    row.pop("avatar_url")
                assert ours == theirs, path

        compare()
        summary = rust.get(everyone[0]).json()
        assert len(summary["health"]) == 3 and summary["rubber_stamps"] and summary["stale_prs"]
        reviewers = rust.get("/api/review-insights/reviewers").json()
        assert {r["reviewer"] for r in reviewers} == {"bob", "cy", "Zoé"}
        for method, path in [("GET", ""), ("GET", "/summary"), ("POST", "/refresh")]:
            assert rust.request(method, f"/api/contributors{path}").status_code == 501
        clear()
        compare()


def running(client, *states, seconds=5):
    """Wait until the work on the board is in these states."""
    deadline = time.monotonic() + seconds
    while True:
        works = client.get("/api/activity/running").json()
        active = [
            (work["kind"], work["pr_number"], [s["name"] for s in work["steps"] if s["active"]])
            for work in works
        ]
        if active == list(states):
            return works
        assert time.monotonic() < deadline, works
        time.sleep(0.02)


def test_shows_what_is_running(serve, clean, pages):  # noqa: F811
    url, app = clean
    llm = {"max_retries": 2, "retry_min_wait": 0}
    review = {"walkthrough": False, "agentic_tools": True, "agentic_max_hops": 1}
    files = {"src/cart.rs": "cart\n"}
    with (
        serve(database=url, pages=pages, review=review, llm=llm, files=files) as sim,
        rust_client(sim)() as admin,
    ):
        assert admin.get("/api/activity/running").status_code == 401
        sign_in(admin)
        assert admin.get("/api/activity/running").json() == []
        sim.webhook(1)
        first = sim.call()
        sim.webhook(2)
        works = running(admin, ("review", 1, ["review"]), ("review", 2, ["waiting"]))
        assert works[0]["owner"] == "demo" and works[0]["pr_title"]
        assert works[1]["pr_title"] is None and works[0]["id"] != works[1]["id"]
        first.reply(status=500)
        again = sim.call()
        step = running(admin, ("review", 1, ["review"]), ("review", 2, ["waiting"]))[0]["steps"][-1]
        assert step["model"] == "reviewer" and step["requests"] == 2 and not step["failed"]
        assert step["notes"] == ["Asked again after: model HTTP 500"]
        app.create_user("member", PASSWORD, is_admin=False)
        with rust_client(sim)() as member:
            sign_in(member, "member")
            for work in member.get("/api/activity/running").json():
                assert not any({"notes", "error"} & step.keys() for step in work["steps"])
        use(again, read("src/cart.rs"), read("nowhere"), grep("absent"), ("unknown", {}))
        again = sim.call()
        step = running(admin, ("review", 1, ["review"]), ("review", 2, ["waiting"]))[0]["steps"][-1]
        assert (step["files_read"], step["searches"], step["empty"]) == (2, 1, 2)
        assert step["notes"][-3:] == [
            "file not found at PR head: `nowhere`.",
            "no content matches for `absent` (scanned 1 files)",
            "Took all steps it may take",
        ]
        again.reply(CLEAN)
        sim.result()
        second = sim.call()
        running(admin, ("review", 2, ["review"]))
        sim.webhook(2, "closed")  # Nothing would be posted, so it stops.
        assert second.disconnected.wait(3)
        running(admin)


def test_shows_what_a_review_cost(serve, clean, pages):  # noqa: F811
    """What was cached and thought, and whether the second look was worth it."""
    url, app = clean
    app.register_repo("demo", "repo")
    review = {"walkthrough": False, "agentic_tools": True, "second_look": True}
    options = {"publish": True, "database": url, "pages": pages, "review": review}
    with serve(**options) as sim, rust_client(sim)() as admin:
        sign_in(admin)
        sim.webhook(64)
        use(sim.call(), ("submit_review", CLEAN))
        found = json.loads(REPLY)
        wrong = {**found["comments"][0], "path": "nowhere.rs"}
        found["comments"].append(wrong)
        call = sim.call()
        use(call, ("submit_review", json.dumps(found)))
        status, body = call.response.get()
        body["usage"]["prompt_tokens_details"] = {"cached_tokens": 8}
        body["usage"]["completion_tokens_details"] = {"reasoning_tokens": 3}
        call.response.put((status, body))
        assert sim.result()["result"]["findings"] == 1
        (review,) = admin.get("/api/activity/demo/repo/64").json()["reviews"]
        (step,) = [step for step in review["steps"] if step["name"] == "review"]
        assert (step["tokens"], step["cached_tokens"], step["thinking_tokens"]) == (30, 8, 3)
        assert (step["second_look_found"], step["second_look_kept"]) == (2, 1)


def test_shows_how_each_review_went(serve, clean, pages):  # noqa: F811
    url, app = clean
    app.register_repo("demo", "repo")
    llm = {"max_retries": 1, "review_reasoning_effort": "high"}
    review = {"walkthrough": False}
    options = {"publish": True, "database": url, "pages": pages, "review": review, "llm": llm}
    with serve(**options) as sim, rust_client(sim)() as admin, rust_client(sim)() as member:
        sign_in(admin)
        app.create_user("member", PASSWORD, is_admin=False)
        sign_in(member, "member")

        def shown(client):
            return client.get("/api/activity/demo/repo/61").json()

        sim.webhook(61)
        old = sim.call()
        sim.sha = "b" * 40
        sim.webhook(61, "synchronize")  # Replaces the first review.
        assert old.disconnected.wait(3)
        sim.call().reply(CLEAN)
        assert sim.result()["result"]["status"] == "completed"
        (review,), (run,) = shown(admin)["reviews"], shown(admin)["runs"]
        assert [step["name"] for step in review["steps"]] == ["reading", "review", "posting"]
        step = review["steps"][1]
        assert (step["model"], step["effort"], step["requests"]) == ("reviewer", "high", 1)
        assert not step["active"] and step["tokens"] > 0
        assert run["status"] == "cancelled" and run["steps"][-1]["name"] == "review"
        logs = "/api/repos/demo/repo/review-logs?failures_only=false&pr_number=61"
        (log,) = admin.get(logs).json()
        assert log["steps"] == review["steps"]

        sim.sha = "c" * 40
        sim.webhook(61, "synchronize")
        sim.call().reply(status=400)
        sim.result()
        assert shown(admin)["reviews"][0]["steps"][1]["error"] == "model HTTP 400"
        for view in (shown(member)["reviews"][0], shown(member)["runs"][0]):
            assert view["steps"] and "error" not in view
            assert not any({"notes", "error"} & step.keys() for step in view["steps"])
        assert shown(member)["reviews"][0]["steps"][1]["failed"]


def test_shows_a_first_review_that_failed(serve, clean, pages):  # noqa: F811
    url, app = clean
    app.register_repo("demo", "repo")
    with (
        serve(publish=True, database=url, pages=pages, review={"walkthrough": False}) as sim,
        rust_client(sim)() as admin,
    ):
        sign_in(admin)
        assert admin.get("/api/activity/demo/repo/63").status_code == 404
        sim.diff = "--- a/x\n+++ b/x\n@@ -1 +1 @@\n-lost\n"
        sim.webhook(63)
        assert sim.result()["result"]["status"] == "failed"
        (event,) = admin.get("/api/activity?q=%2363+demo").json()["events"]
        assert (event["pr_number"], event["outcome"]["coverage"]) == (63, "failed")
        assert admin.get("/api/activity?q=other").json()["events"] == []
        found = admin.get("/api/activity/demo/repo/63").json()
        assert found["reviews"] == [] and found["runs"][0]["error"] == "truncated diff hunk"


def test_keeps_the_findings_it_does_not_post(serve, clean, pages):  # noqa: F811
    url, app = clean
    app.register_repo("demo", "repo")
    kept = json.loads(REPLY)["comments"][0] | {"confidence": 0.95, "severity": "warning"}

    def draft(title, **changes):
        body = " ".join(f"{title}{n}" for n in range(9))
        return kept | {"title": title, "body": body, "category": title} | changes

    lines = "".join(f"+    line_{n}();\n" for n in range(1, 60))
    drafts = [
        kept | {"title": "Kept"},
        kept | {"title": "Kept", "confidence": 0.9, "body": "A NUL \x00 inside"},
        draft("Outside", line=900),
        draft("Elsewhere", path="other.rs"),
        draft("Unsure", confidence=0.1),
        draft("Wrong", path="long.rs", line=10),
        draft("Ungraded", path="long.rs", line=30),
        draft("Known", path="long.rs", line=50),
    ]
    options = {"publish": True, "database": url, "pages": pages}
    review = {"walkthrough": False, "self_critique": True, "auto_resolve_conversations": False}
    with serve(review=review, **options) as sim, rust_client(sim)() as admin:
        sign_in(admin)
        sim.diff = f"{DIFF}--- /dev/null\n+++ b/long.rs\n@@ -0,0 +1,59 @@\n{lines}"
        add_thread(sim, "Known", path="long.rs", line=50)
        sim.webhook(62)
        sim.call().reply(json.dumps({"comments": drafts}))
        grades = [
            {"index": 0, "evidence": "proven", "reason": "It\x00 does."},
            {"index": 1, "evidence": "unsupported", "reason": "It is\x00 fine."},
            {"index": 3, "evidence": "proven"},
        ]
        sim.call().reply(json.dumps({"verdicts": grades}))
        assert sim.result()["result"]["history_saved"]
        (review,) = admin.get("/api/activity/demo/repo/62").json()["reviews"]
        assert [c["title"] for c in review["comments"]] == ["Kept"]
        assert (review["outcome"]["drafted"], review["outcome"]["retained"]) == (8, 1)
        dropped = {(c["title"], c["by"]): c["reason"] for c in review["dropped"]}
        assert dropped == {
            ("Outside", "diff"): "The line is not in the diff",
            ("Elsewhere", "diff"): "The file is not in this part of the diff",
            ("Unsure", "confidence"): "Confidence 0.10 is below 0.70",
            ("Kept", "duplicate"): "Same as src/cart.rs:9 Kept",
            ("Wrong", "self_check"): "Self-check, unsupported: It is fine.",
            ("Ungraded", "self_check"): "The self-check gave no verdict on it",
            ("Known", "open"): "Still open from an earlier review",
        }
        known = {"confidence": 0.95, "found_by": "review", "second_look": False}
        assert review["comments"][0]["details"] == known | {"self_check": "proven: It does."}

        def found(query=""):
            rows = admin.get(f"/api/repos/demo/repo/review-findings{query}").json()
            return [f for f in rows if f["pr_number"] == 62]  # Other tests leave some too.

        (posted,) = [f for f in found() if f["posted"]]
        assert (
            posted.items()
            >= {
                **known,
                "self_check": "proven: It does.",
                "title": "Kept",
                "severity": "warning",
                "follow_up": False,
                "pr_number": 62,
                "outcome": None,
            }.items()
        )
        assert all(f["outcome"] is None for f in found() if not f["posted"])  # Missing would fail.
        others = {f["title"]: (f["by"], f["found_by"]) for f in found() if not f["posted"]}
        assert others["Wrong"] == ("self_check", "review") and len(found()) == 8
        checks = {f["title"]: f["self_check"] for f in found() if not f["posted"]}
        assert checks["Wrong"] == "unsupported: It is fine." and checks["Unsure"] == ""
        for signal in ("accepted", "rejected"):  # A rejection counts more.
            app._exec(
                "INSERT INTO feedback_events (owner, repo, pr_number, comment_path, comment_title,"
                " signal) VALUES ('demo', 'repo', 62, 'src/cart.rs', 'Kept', %s)",
                (signal,),
            )
            assert [f["outcome"] for f in found("?limit=1") if f["posted"]] == [signal]
        assert admin.get("/api/repos/demo/repo/review-findings?limit=0").status_code == 422


def limits(schema, shared):
    """The part of a Pydantic schema that Rust checks."""
    if "$ref" in schema:
        schema = shared[schema["$ref"].rsplit("/", 1)[1]]
    names = ("type", "minimum", "maximum", "maxLength", "enum")
    # Rust must learn any other kind of limit before Python uses it.
    known = {*names, "title", "description", "default", "$defs", "properties", "items"}
    assert schema.keys() <= known | {"additionalProperties"}, schema
    found = {name: schema[name] for name in names if name in schema}
    if "items" in schema:
        found["items"] = limits(schema["items"], shared)
    if isinstance(schema.get("additionalProperties"), dict):
        found["values"] = limits(schema["additionalProperties"], shared)
    if "properties" in schema:
        fields = schema["properties"].items()
        found["fields"] = {name: limits(field, shared) for name, field in fields}
    return found


def test_setting_limits_match_python():
    """Rust reads a copy. Print `expected` as JSON to replace it."""
    expected = {"defaults": {}, "limits": {}}
    for name, model in (("filter", FilterConfig), ("review", ReviewConfig)):
        schema = model.model_json_schema()
        expected["limits"][name] = limits(schema, schema.get("$defs", {}))
        expected["defaults"][name] = model().model_dump(mode="json")
    # Our own additions.
    expected["defaults"]["review"] |= {
        "quality_pass": False,
        "model_slots": 0,
        "ci_wait_minutes": 15,
    }
    expected["limits"]["review"]["fields"]["quality_pass"] = {"type": "boolean"}
    slots = {"type": "integer", "minimum": 0, "maximum": 20}
    expected["limits"]["review"]["fields"]["model_slots"] = slots
    wait = {"type": "integer", "minimum": 0, "maximum": 60}
    expected["limits"]["review"]["fields"]["ci_wait_minutes"] = wait
    copy = Path(__file__).parents[1] / "mithrandiff-server/src/options.json"
    assert json.loads(copy.read_text()) == expected


# What Rust ignores, and what the Review Policy tab of a repository shows.
HIDDEN = {
    "allowed_base_branch_overrides",
    "ensemble_runs",
    "ensemble_temperature",
    "jit_java_go",
    "max_chunks_per_review",
    "overlap",
    "python_call_verification",
}


def test_the_settings_page_shows_every_setting():
    root = Path(__file__).parents[1]
    options = json.loads((root / "mithrandiff-server/src/options.json").read_text())
    page = (root / "ui/src/components/review-settings.tsx").read_text()
    for section, limits in options["limits"].items():
        shown = re.findall(rf'\b{section}\(\s*"(\w+)"', page)
        assert len(shown) == len(set(shown))
        assert set(shown) == set(limits["fields"]) - HIDDEN


def same_errors(status, body):
    """Validation messages are written differently, but name the same field."""
    if status == 422:
        return "invalid"
    if isinstance(body, dict) and isinstance(body.get("detail"), dict):
        return body["detail"].get("field")
    if isinstance(body, dict) and status == 400:
        return "refused"
    return body


def rules_journey(connect, app):
    """Every change to learnings and policies, as an admin and as two members."""
    for name in ("ann", "bob"):
        app.create_user(name, PASSWORD)
    seen = []
    ids = {}

    def plain(value, table):
        if isinstance(value, list):
            return [plain(v, table) for v in value]
        if not isinstance(value, dict):
            return value
        rest = {k: v for k, v in value.items() if not k.endswith("_at")}
        if rest.get("status") == "rejected":
            rest["active"] = False  # In Python it can still say that it is active.
        if "id" in rest:
            rest["id"] = ids.setdefault((table, rest["id"]), len(ids))
        return rest

    with connect() as admin, connect() as ann, connect() as bob:
        for client, name in ((admin, "admin"), (ann, "ann"), (bob, "bob")):
            sign_in(client, name)

        def call(client, method, path, body=None):
            answer = client.request(method, path, json=body)
            table = next((t for t in ("learned",) if t in path), "repository")
            found = plain(answer.json(), table)
            drop_ours(found)
            step = f"{len(seen)} {method} {body}"
            seen.append((step, answer.status_code, same_errors(answer.status_code, found)))
            return answer.json()

        for repo in ("demo/repo", "group/sub/app"):
            base = f"/api/repos/{repo}/branch-policy"
            call(ann, "PUT", base, {"mode": "inherit"})
            for body in (
                {"mode": "override", "branches": ["main", "release/*"]},
                {"mode": "override"},
                {"mode": "override", "branches": []},
                {"mode": "override", "branches": [" "]},
                {"mode": "other"},
                {},
            ):
                call(admin, "PUT", base, body)
                call(admin, "GET", base)
            call(admin, "PUT", base, {"mode": "inherit"})
            call(admin, "GET", base)
        call(admin, "PUT", "/api/repos/gone/repo/branch-policy", {"mode": "inherit"})

        for repo in ("demo/repo", "group/sub/app"):
            base = f"/api/learned-rules/{repo}"
            learned = {"rule_text": "Check é", "category": "bug", "path_pattern": "src/**"}
            call(admin, "POST", base, {"rule_text": "By an admin"})
            call(ann, "POST", base, {})
            made = f"{base}/{call(ann, 'POST', base, learned)['id']}"
            for client in (ann, bob, admin):
                call(client, "GET", made)
            for path in ("approve", "reject"):
                call(ann, "POST", f"{made}/{path}")
                call(admin, "POST", f"{made}/{path}")
                for client in (ann, bob, admin):
                    call(client, "GET", made)
            call(ann, "PATCH", f"{made}/active", {"active": False})
            call(admin, "PATCH", f"{made}/active", {})
            for query in ("", "?limit=1", "?status=rejected", "?status=odd", "?limit=-4"):
                call(bob, "GET", f"/api/learned-rules{query}")
            other = made.replace(repo, "demo/repo2")
            for method, path in (("GET", ""), ("POST", "/approve")):
                call(admin, method, other + path)
        call(admin, "GET", "/api/learned-rules")
        call(ann, "POST", "/api/learned-rules/gone/repo", {"rule_text": "x"})
    return seen


def test_learnings_and_policies_answer_like_python(serve, history, clean, pages):  # noqa: F811
    url, connect = history
    app = clean[1]
    theirs = rules_journey(connect, app)
    app._exec("DELETE FROM users WHERE username <> 'admin'")
    with serve(database=url, pages=pages) as sim:
        ours = rules_journey(rust_client(sim), app)
    for mine, python in zip(ours, theirs, strict=True):
        assert mine == renamed(python)


def test_one_list_of_rules(serve, history, clean, pages):  # noqa: F811
    url, _ = history
    app = clean[1]
    for name in ("ann", "bob"):
        app.create_user(name, PASSWORD)
    with serve(database=url, pages=pages) as sim:
        launch = rust_client(sim)
        with launch() as admin, launch() as ann, launch() as bob:
            for client, name in ((admin, "admin"), (ann, "ann"), (bob, "bob")):
                sign_in(client, name)

            def call(client, method, path="", body=None, status=200):
                answer = client.request(method, f"/api/rules{path}", json=body)
                assert answer.status_code == status, answer.text
                return answer.json()

            everywhere = call(admin, "POST", body={"title": " Tabs é ", "content": "Use tabs"})
            assert (everywhere["owner"], everywhere["repo"]) == ("", "")
            assert (everywhere["text"], everywhere["state"]) == ("Tabs é: Use tabs", "active")
            nested = {"owner": "group/sub", "repo": "app", "content": "Check"}
            mine = call(ann, "POST", body=nested)
            assert (mine["owner"], mine["state"], mine["created_by"]) == (
                "group/sub",
                "suggested",
                "ann",
            )
            call(admin, "POST", body={"title": " ", "content": "\n"}, status=422)
            call(admin, "POST", body={"owner": "gone", "repo": "repo", "title": "x"}, status=404)
            call(admin, "POST", body={"owner": "demo", "title": "x"}, status=404)

            path = f"/{mine['id']}"
            moved = {"owner": "demo", "repo": "repo", "title": "Moved"}
            call(bob, "PUT", path, moved, 403)
            assert call(ann, "PUT", path, moved)["text"] == "Moved"
            for method, body in (("PATCH", {"state": "active"}), ("DELETE", None)):
                call(ann, method, path, body, 403)
            call(admin, "PATCH", path, {"state": "suggested"}, 422)
            assert call(admin, "PATCH", path, {"state": "active"})["state"] == "active"
            # Once approved, it is no longer theirs to change.
            call(ann, "PUT", path, moved, 403)
            assert call(admin, "PATCH", path, {"state": "off"})["state"] == "off"

            assert {r["id"] for r in call(bob, "GET")} == {everywhere["id"], mine["id"]}
            assert [r["id"] for r in call(bob, "GET", "?state=off")] == [mine["id"]]
            # MCP clients see the rules of repositories.
            (seen,) = bob.get("/api/learned-rules").json()
            assert (seen["rule_text"], seen["status"], seen["active"]) == (
                "Moved",
                "rejected",
                False,
            )
            call(admin, "DELETE", path)
            for method, body in (("PUT", moved), ("PATCH", {"state": "off"})):
                call(admin, method, path, body, 404)


def test_learnings_need_a_text(serve, history, clean, pages):  # noqa: F811
    with serve(database=history[0], pages=pages) as sim, rust_client(sim)() as admin:
        sign_in(admin)
        empty = admin.post("/api/learned-rules/demo/repo", json={"rule_text": " "})
        assert (empty.status_code, empty.json()) == (422, {"detail": "The rule is empty"})


def test_scope_of_a_repository(serve, history, clean, pages):  # noqa: F811
    url, _ = history
    clean[1].create_user("ann", PASSWORD)
    path = "/api/repos/demo/repo/scope"
    wanted = {"exclude_patterns": [" tests/*.xml ", "", "*.snap"], "technologies": {"rust": False}}
    saved = {"exclude_patterns": ["tests/*.xml", "*.snap"], "technologies": {"rust": False}}
    with serve(database=url, pages=pages) as sim, rust_client(sim)() as admin:
        sign_in(admin)
        sim.files = {"finance/dbt_project.yml": "", "finance/a.sql": "", "a.rs": ""}
        assert admin.get(path).json() == {
            "exclude_patterns": [],
            "technologies": {},
            "detected": ["dbt", "rust", "sql"],
        }
        assert admin.put(path, json=wanted).json() == saved
        sim.branch_status = 500
        sim.expected_error = "technologies not detected for demo/repo"
        assert admin.get(path).json() == saved | {"detected": None}
        for body, status in [
            (saved | {"exclude_patterns": ["[z-a]"]}, 400),
            (saved | {"technologies": {"cobol": True}}, 422),
            ({}, 422),
        ]:
            assert admin.put(path, json=body).status_code == status, body
        assert admin.put("/api/repos/gone/repo/scope", json=saved).status_code == 404
        assert admin.get("/api/repos/gone/repo/scope").status_code == 404
        with rust_client(sim)() as ann:
            sign_in(ann, "ann")
            assert ann.put(path, json=saved).status_code == 403
            # Only admins make the server ask GitHub.
            assert ann.get(path).json() == saved
        damage = "UPDATE repos SET {} = 'not json' WHERE repo = 'repo'"
        for column in ("exclude_patterns", "technologies"):
            clean[1]._exec(damage.format(column))
            response = admin.get(path)
            assert (response.status_code, "damaged" in response.text) == (500, True)
            assert admin.put(path, json=saved).json() == saved

        rule = {"content": "Declare the grain", "technologies": ["rust", "dbt", "dbt"]}
        made = admin.post("/api/rules", json=rule).json()
        assert made["technologies"] == "dbt,rust"
        changed = admin.put(f"/api/rules/{made['id']}", json=rule | {"technologies": ["dbt"]})
        assert changed.json()["technologies"] == "dbt"
        rule["technologies"] = ["cobol"]
        assert admin.post("/api/rules", json=rule).status_code == 422


STEPS = ("security", "critique", "walkthrough", "indexing")


def drop_ours(value):
    """Python does not have these settings."""
    if isinstance(value, dict):
        for name in ("quality_pass", "model_slots", "ci_wait_minutes", "technologies"):
            value.pop(name, None)
        value = list(value.values())
    if isinstance(value, list):
        for item in value:
            drop_ours(item)


def drop_steps(models):
    """Python has one thinking mode for all of these."""
    for name in STEPS:
        for key in (f"{name}_thinking_mode", f"config_{name}_thinking_mode"):
            models.pop(key, None)


SETTINGS = [
    {"filter": {"max_comments": 7}, "review": {"pr_summary": False, "unknown": 1}},
    {"filter": {"allowed_base_branch_overrides": {"demo/repo": ["main"]}}},
    {"filter": {"max_comments": 0}},
    {"filter": {"confidence_threshold": 1.5}},
    {"filter": {"confidence_threshold": "high"}},
    {"filter": {"blocked_authors": ["a", 1]}},
    {"filter": {"category_confidence_thresholds": {"bug": 0.5, "style": "x"}}},
    {"filter": []},
    {"review": {"pr_summary": "perhaps"}},
    {"review": {"custom_instructions": "x" * 4001}},
    {"review": {"overlap": {"max_candidates": 0}}},
    {"llm": {"model": "x"}},
    {},
]


def test_settings_answer_like_python(serve, history, clean, pages, monkeypatch, tmp_path):  # noqa: F811
    url, connect = history
    app = clean[1]
    app.create_user("ann", PASSWORD)
    models = {"indexing_model": " tiny ", "review_model": "local/big"}
    changes = [
        models,
        {**models, "security_model": "guard", "indexing_temperature": 0.5},
        {**models, "review_thinking_mode": "high", "api_style": "responses"},
        {**models, "indexing_temperature": "omit"},
        {**models, "indexing_temperature": None},
        {**models, "indexing_temperature": -1},
        {**models, "indexing_temperature": "warm"},
        {**models, "review_thinking_mode": "huge"},
        {**models, "api_style": "soap"},
        {"review_model": "x"},
        {"indexing_model": "", "review_model": ""},
    ]
    monkeypatch.setenv("TEST_MODEL_KEY", "model-key")
    llm = {
        "indexing_model": "indexer",
        "indexing_temperature": 0.25,
        "walkthrough_reasoning_effort": "xhigh",
    }
    with serve(database=url, pages=pages, llm=llm, filters={"max_comments": 9}) as sim:
        monkeypatch.setattr(config, "_global_defaults", {})
        config.set_global_defaults(tmp_path / "deployment.yaml")
        monkeypatch.chdir(pages)
        with rust_client(sim)() as rust, rust_client(sim)() as member, connect() as python:
            for client, name in ((rust, "admin"), (member, "ann"), (python, "admin")):
                sign_in(client, name)

            def both(method, path, body=None):
                answers = [c.request(method, path, json=body) for c in (rust, python)]
                ours, theirs = [(a.status_code, a.json()) for a in answers]
                drop_steps(ours[1])
                assert (ours[0], same_errors(*ours)) == (theirs[0], same_errors(*theirs)), body
                return ours[1]

            def settings():
                ours, theirs = [c.get("/api/admin/settings").json() for c in (rust, python)]
                drop_ours(ours)
                assert ours["overrides"] == theirs["overrides"]
                for section in ("filter", "review"):
                    assert ours["effective"][section] == theirs["effective"][section]
                return ours

            found = settings()
            assert found["effective"]["filter"]["max_comments"] == 9
            assert found["limits"]["review"]["fields"]["pr_summary"]["enum"][0] == "disable"
            rust.put("/api/admin/settings", json={"overrides": {"filter": {"max_comments": 4}}})
            found = rust.get("/api/admin/settings").json()
            assert found["effective"]["filter"]["max_comments"] == 4
            assert found["configured"]["filter"]["max_comments"] == 9
            for overrides in SETTINGS:
                both("PUT", "/api/admin/settings", {"overrides": overrides})
                settings()
            both("PUT", "/api/admin/settings", {"overrides": 3})
            # Python stores this, but reviews in Rust could not use it.
            bad = {"filter": {"category_confidence_thresholds": {"bug": 2}}}
            refused = rust.put("/api/admin/settings", json={"overrides": bad})
            assert refused.status_code == 400 and refused.json()["detail"]["message"]

            assert both("GET", "/api/settings/models")["review_options"][0]["label"] == "a big one"
            for change in changes:
                both("PUT", "/api/settings/models", change)
                both("GET", "/api/settings/models")
            assert app.get_setting("setup_complete") == "true"

            def steps(**change):
                answer = rust.put("/api/settings/models", json={**models, **change})
                found = rust.get("/api/settings/models").json()
                return answer.status_code, [found[f"{name}_thinking_mode"] for name in STEPS]

            assert steps() == (200, ["", "", "", ""])
            assert steps(critique_thinking_mode="low") == (200, ["", "low", "", ""])
            # What is not sent stays, and an empty value clears it.
            assert steps(security_thinking_mode="max") == (200, ["max", "low", "", ""])
            assert steps(critique_thinking_mode="huge") == (400, ["max", "low", "", ""])
            assert steps(critique_thinking_mode="") == (200, ["max", "", "", ""])
            assert steps(indexing_thinking_mode="low") == (200, ["max", "", "", "low"])
            found = rust.get("/api/settings/models").json()
            assert found["config_walkthrough_thinking_mode"] == "xhigh"

            assert member.get("/api/settings/models").status_code == 200
            assert member.put("/api/settings/models", json=models).status_code == 403
            assert member.get("/api/admin/settings").status_code == 403
            assert member.put("/api/admin/settings", json={"overrides": {}}).status_code == 403


def test_models_without_a_list(serve, history, pages, monkeypatch, tmp_path):  # noqa: F811
    """Both fall back to the models they know."""
    url, connect = history
    llm = {"base_url": "http://127.0.0.1:9/v1"}
    with serve(database=url, pages=pages, llm=llm) as sim, rust_client(sim)() as rust:
        sim.expected_error = "Mithrandiff could not list the models"
        monkeypatch.setattr(config, "_global_defaults", {})
        config.set_global_defaults(tmp_path / "deployment.yaml")
        monkeypatch.chdir(pages)
        with connect() as python:
            sign_in(rust)
            sign_in(python)
            ours, theirs = [c.get("/api/settings/models").json() for c in (rust, python)]
    drop_steps(ours)
    assert ours == theirs
    assert ours["review_options"][0]["recommended"]


FAILURE = {
    "stage": "security",
    "chunk": 1,
    "paths": ["src/a.py"],
    "reason": "timeout",
    "hops": None,
    "diagnostics": ["hop_cap"],
}
DIAGNOSTICS = {
    "review_model": "big",
    "fallback_model": None,
    "api_style": "chat",
    "total_chunks": 2,
    "failure_count": 1,
    "failures": [FAILURE],
}
LOGS = [
    OUTCOME | {"diagnostics": DIAGNOSTICS | {"private": "private-canary"}},
    {"diagnostics": DIAGNOSTICS},
    OUTCOME | {"diagnostics": DIAGNOSTICS | {"failures": [FAILURE | {"stage": "odd"}]}},
    OUTCOME | {"diagnostics": DIAGNOSTICS | {"failure_count": 0, "failures": []}},
    {**OUTCOME, "retained": 2, "delivered": 2, "failed": 0, "unknown": 0, "status": "complete"},
]


async def agent(url, key, work, **options):
    """Run `work` with Python's own MCP client."""
    headers = {"Authorization": f"Bearer {key}"}
    async with (
        httpx.AsyncClient(base_url=url, headers=headers, timeout=20, **options) as http,
        streamable_http_client(f"{url}/mcp", http_client=http) as (read, write, _),
        ClientSession(read, write) as session,
    ):
        await session.initialize()
        return await work(session)


async def local_agent(command, url, work, *args, **env):
    """Run `work` with a `mithrandiff mcp` or `mira mcp` process."""
    options = {"command": str(command), "args": ["mcp", "--url", url, *args], "env": env}
    async with (
        stdio_client(StdioServerParameters(**options)) as (read, write),
        ClientSession(read, write) as session,
    ):
        assert (await session.initialize()).instructions
        return await work(session)


def tool_calls(rule):
    """Every tool, with what it accepts and what it refuses."""
    repo = {"owner": "demo", "repo": "repo"}
    nested = {"owner": "group/sub", "repo": "app"}
    models = {
        "indexing_model": "tiny",
        "review_model": "",
        "security_model": "",
        "indexing_temperature": None,
        "review_thinking_mode": "high",
        "api_style": "chat",
    }
    return [
        ("list_repositories", {}),
        ("list_reviews", repo),
        ("list_reviews", {**nested, "limit": 2}),
        ("list_reviews", {**repo, "limit": 0}),
        ("list_reviews", {**repo, "limit": 201}),
        ("list_reviews", {"owner": "demo"}),
        ("list_reviews", {"owner": "..", "repo": "repo"}),
        ("list_reviews", {"owner": "gone", "repo": "repo"}),
        ("list_review_logs", repo),
        ("list_review_logs", {**repo, "limit": 3}),
        ("list_review_logs", {**repo, "limit": 51}),
        ("list_review_logs", {**repo, "failures_only": False, "limit": 50}),
        ("list_review_logs", {**repo, "failures_only": False, "pr_number": 90}),
        ("list_review_logs", {**repo, "pr_number": 0}),
        ("list_learnings", {}),
        ("list_learnings", {"status": "all", "limit": 1}),
        ("list_learnings", {"status": "odd"}),
        ("get_learning", {**repo, "rule_id": rule}),
        ("get_learning", {**repo, "rule_id": 999999}),
        ("get_settings", {}),
        ("get_models", {}),
        ("get_models", {"include_catalog": True}),
        ("nonsense", {}),
        *(
            ("review_learning", {**repo, "rule_id": rule, "action": action})
            for action in ("disable", "enable", "reject", "approve", "odd")
        ),
        ("review_learning", {**repo, "rule_id": 999999, "action": "approve"}),
        ("list_learnings", {"status": "approved"}),
        ("create_learning", {**repo, "rule_text": " "}),
        ("update_settings", {"section": "filter", "changes": {"max_comments": 3}}),
        ("update_settings", {"section": "review", "changes": {"pr_summary": "append"}}),
        ("update_settings", {"section": "filter", "changes": {"max_comments": 0}}),
        ("update_settings", {"section": "filter", "changes": {"odd": 1}}),
        ("update_settings", {"section": "filter", "changes": {}}),
        ("update_settings", {"section": "llm", "changes": {"model": "x"}}),
        ("get_settings", {}),
        ("update_settings", {"section": "filter", "changes": {"max_comments": None}}),
        ("get_settings", {}),
        ("set_models", models),
        ("set_models", {**models, "api_style": "soap"}),
        ("set_models", {k: v for k, v in models.items() if k != "api_style"}),
        ("get_models", {}),
    ]


def test_mcp_answers_like_python(mithrandiff, serve, history, clean, pages, monkeypatch, tmp_path):  # noqa: F811
    url, _ = history
    app = clean[1]
    index = PgIndexStore("demo", "repo", url)
    for i, stored in enumerate(LOGS):
        index.record_review(
            90,
            f"Log {i}",
            "https://example.test/90",
            0,
            0,
            0,
            created_at=int(time.time()) + 100 + i,
            outcome_json=json.dumps(stored),
        )
    ann = app.create_user("ann", PASSWORD)
    keys = {
        "admin": app.create_mcp_key(1, "a", "read-write", None),
        "reader": app.create_mcp_key(1, "b", "read-only", None),
        "member": app.create_mcp_key(ann.id, "c", "read-only", None),
        "session": app.create_session(ann.id),
    }

    async def conversation(session):
        def shown(result):
            text = [json.loads(c.text) if not result.isError else c.text for c in result.content]
            # Reasons for bad arguments are written differently.
            if result.isError:
                same = re.match(
                    r".*?(?:Mira|Mithrandiff) HTTP (400: \w+\.\w+|400|.*)|[^:]*", text[0]
                )
                text = renamed(same.group())
            return result.isError, text, result.structuredContent

        listed = (await session.list_tools()).tools
        # Python does not have these.
        ours = {
            "list_vulnerabilities",
            "list_findings",
            "get_analysis",
            "open_issues",
            "close_findings",
        }
        listed = [tool for tool in listed if tool.name not in ours]
        for tool in listed:
            if tool.name == "review_learning":  # Rejected and off are the same here.
                tool.description = ""
            if tool.name == "list_review_logs":  # Python has no steps.
                tool.description = tool.description.partition("\nSteps have")[0]
            # Python does not have it.
            tool.inputSchema["properties"].pop("technologies", None)
        await session.send_ping()
        return [t.model_dump() for t in listed], [
            (name, args, *shown(await session.call_tool(name, args)))
            for name, args in tool_calls(rule)
        ]

    def reset():
        app._exec("DELETE FROM settings")
        app._exec("DELETE FROM learned_rules")
        # A fixed ID and time, so both servers can show the same.
        app._exec(
            "INSERT INTO learned_rules (id, owner, repo, rule_text, source_signal, category, "
            "path_pattern, sample_count, active, status, created_by, created_at, updated_at) "
            "VALUES (?, 'demo', 'repo', 'Check é', 'manual', 'bug', '', 1, 1, 'pending', "
            "'ann', 5, 5)",
            (rule,),
        )
        app._exec("DELETE FROM rules")
        app._exec(
            "INSERT INTO rules (id, owner, repo, content, category, sample_count, created_by, "
            "created_at, updated_at) VALUES (?, 'demo', 'repo', 'Check é', 'bug', 1, 'ann', 5, 5)",
            (rule,),
        )

    def timeless(found):
        tools, calls = found
        for *_, texts, data in calls:
            rows = data.get("result", [data]) if data else []
            for row in [*rows, *(t for t in texts if isinstance(t, dict))]:
                drop_steps(row)
                drop_ours(row)
                row.pop("steps", None)
                if row.get("rule_text"):
                    row["updated_at"] = 0
                if row.get("last_indexed"):
                    row["last_indexed"] = row["last_indexed"][:26].ljust(26, "0")
        return tools, calls

    rule = 7000
    with serve(database=url, pages=pages, mcp="read-write") as sim:
        monkeypatch.setattr(config, "_global_defaults", {})
        config.set_global_defaults(tmp_path / "deployment.yaml")
        monkeypatch.setenv("TEST_MODEL_KEY", "model-key")
        monkeypatch.chdir(pages)
        from mira.dashboard import api

        dashboard = FastAPI()
        dashboard.add_middleware(AuthMiddleware, db=app)
        dashboard.include_router(api.router)
        python = MCPHttp(dashboard, allow_writes=True)

        @asynccontextmanager
        async def running():
            async with python.run():
                yield {"transport": httpx.ASGITransport(app=python)}

        async def theirs(key):
            async with running() as options:
                return await agent("http://mira.test", key, conversation, **options)

        for name, key in keys.items():
            reset()
            ours = timeless(asyncio.run(agent(f"http://{sim.host}", key, conversation)))
            left = app.get_global_review_overrides(), app.get_setting("review_thinking_mode")
            reset()
            # One registry serves one event loop.
            python = MCPHttp(dashboard, allow_writes=True)
            expected = timeless(asyncio.run(theirs(key)))
            assert ours[0] == expected[0], name
            for mine, other in zip(ours[1], expected[1], strict=True):
                assert mine == other, name
            assert "canary" not in str(ours)
            assert left == (
                app.get_global_review_overrides(),
                app.get_setting("review_thinking_mode"),
            )
            assert bool(left[0]) == (name == "admin")
            assert len(ours[0]) == (11 if name in ("admin", "session") else 7)

        # Others can suggest a learning. An admin's applies at once.
        for name, status in (("session", "pending"), ("admin", "approved")):
            args = {"owner": "group/sub", "repo": "app", "rule_text": " Tabs "}
            args["technologies"] = ["rust", "dbt"]

            async def create(session, args=args):
                return await session.call_tool("create_learning", args)

            made = asyncio.run(agent(f"http://{sim.host}", keys[name], create))
            assert made.structuredContent["status"] == status
            assert made.structuredContent["rule_text"] == "Tabs"
            assert made.structuredContent["technologies"] == "dbt,rust"

        # Python's `mira mcp` works with this server too.
        async def local():
            cookies = {"mira_session": keys["session"]}
            base = f"http://{sim.host}"
            async with httpx.AsyncClient(base_url=base, cookies=cookies) as client:
                return await create_server(client).call_tool("list_repositories", {})

        assert asyncio.run(local())[1]["result"]

        # Both commands show the same, whoever signs in.
        both = (mithrandiff, Path(sys.executable).with_name("mira"))
        for args in ((), ("--allow-writes",)):
            for session in (keys["session"], app.create_session(1)):
                found = []
                for command in both:
                    reset()
                    talk = local_agent(
                        command, f"http://{sim.host}", conversation, *args, MIRA_SESSION=session
                    )
                    found.append(timeless(asyncio.run(talk)))
                assert found[0][0] == found[1][0]
                for mine, other in zip(found[0][1], found[1][1], strict=True):
                    assert mine == other
                assert len(found[0][0]) == (11 if args else 7)


def test_mcp_needs_a_valid_key(serve, history, clean, pages):  # noqa: F811
    url, _ = history
    app = clean[1]
    key = app.create_mcp_key(1, "a", "read-write", None)
    listing = {"jsonrpc": "2.0", "id": 1, "method": "tools/list"}

    def post(sim, token=None, body=listing, **headers):
        if token:
            headers["Authorization"] = f"Bearer {token}"
        return httpx.post(f"http://{sim.host}/mcp", json=body, headers=headers)

    with serve(database=url, mcp="read-only") as sim:
        tools = post(sim, key).json()["result"]["tools"]
        assert tools and all(t["annotations"]["readOnlyHint"] for t in tools)
        refused = post(sim)
        assert refused.status_code == 401 and refused.headers["www-authenticate"] == "Bearer"
        assert post(sim, key + "x").status_code == 401
        session = app.create_session(1)
        assert post(sim, Cookie=f"mithrandiff_session={session}").status_code == 401
        assert post(sim, session).status_code == 200
        assert post(sim, key, Origin="https://other.example").status_code == 403
        assert post(sim, key, Origin=f"http://{sim.host}").status_code == 200
        assert post(sim, key, **{"MCP-Protocol-Version": "1999-01-01"}).status_code == 400
        assert post(sim, key, [listing]).status_code == 400
        assert post(sim, key, {"jsonrpc": "2.0", "method": "x"}).status_code == 202
        unknown = post(sim, key, {**listing, "method": "resources/list"}).json()
        assert unknown["error"]["code"] == -32601
        write = {"name": "set_models", "arguments": {}}
        body = {**listing, "method": "tools/call", "params": write}
        assert post(sim, key, body).json()["result"]["isError"]
        assert httpx.get(f"http://{sim.host}/mcp").status_code == 405
        # The dashboard itself stays off, and a key does not sign in to it.
        assert httpx.get(f"http://{sim.host}/api/version").status_code == 404
        app._exec("UPDATE mcp_api_keys SET expires_at=?", (time.time() - 1,))
        assert post(sim, key).status_code == 401
    with serve(database=url, pages=pages, mcp="read-write") as sim:
        app._exec("UPDATE mcp_api_keys SET expires_at=NULL")
        cookies = {"mithrandiff_session": key}
        for headers in ({}, {"Authorization": f"Bearer {key}"}):
            answer = httpx.get(f"http://{sim.host}/api/version", cookies=cookies, headers=headers)
            assert answer.status_code == 401
        app._exec("DELETE FROM mcp_api_keys")
        assert post(sim, key).status_code == 401
        # Python made the key above. Ours start with the new name.
        with httpx.Client(base_url=f"http://{sim.host}") as client:
            sign_in(client)
            body = {"name": "k", "current_password": PASSWORD, "access": "read-only"}
            key = client.post("/api/auth/mcp-keys", json=body).json()["key"]
        assert key.startswith("mithrandiff_mcp_") and post(sim, key).status_code == 200


def test_local_mcp_signs_in_and_out(mithrandiff, serve, history, clean, pages):  # noqa: F811
    url, _ = history
    app = clean[1]
    listing = b'{"jsonrpc":"2.0","id":1,"method":"tools/list"}\n'
    account = {"MITHRANDIFF_USERNAME": "admin", "MITHRANDIFF_PASSWORD": PASSWORD}

    def start(base, **env):
        command = [mithrandiff, "mcp", "--url", base]
        pipes = dict.fromkeys(("stdin", "stdout", "stderr"), subprocess.PIPE)
        return subprocess.Popen(command, env=env, **pipes)

    def sessions():
        return app._rows("SELECT count(*) FROM sessions")[0][0]

    # `/mcp` itself is off.
    with serve(database=url, pages=pages) as sim:
        base = f"http://{sim.host}"
        before = sessions()
        for stop in ("close", "signal"):
            with start(base + "/", **account) as run:
                run.stdin.write(b"\nnot json\n" + listing)
                run.stdin.flush()
                assert json.loads(run.stdout.readline())["error"]["code"] == -32700
                assert json.loads(run.stdout.readline())["result"]["tools"]
                assert sessions() == before + 1
                if stop == "signal":
                    run.terminate()
                    assert run.wait(5) == 0
                assert run.communicate(timeout=5) == (b"", b"") and run.returncode == 0
            assert sessions() == before

        for env, reason in [
            ({}, "set MITHRANDIFF_SESSION or both"),
            ({"MITHRANDIFF_USERNAME": "admin"}, "set MITHRANDIFF_SESSION or both"),
            ({**account, "MITHRANDIFF_PASSWORD": "wrong-canary"}, "HTTP 401"),
        ]:
            out, err = start(base, **env).communicate(timeout=5)
            assert out == b"" and reason in err.decode() and "canary" not in err.decode()

        call = b'{"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"get_models"}}\n'
        out, _ = start(base, MITHRANDIFF_SESSION="expired").communicate(call, timeout=5)
        assert "Check Mithrandiff credentials or renew MITHRANDIFF_SESSION" in out.decode()
    out, err = start(base, **account).communicate(timeout=5)
    assert out == b"" and "Could not reach" in err.decode()
