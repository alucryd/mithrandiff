"""Signed Forgejo deliveries through the real review workers and SQLite."""

import hmac
import json
import sqlite3
import time
import uuid

from test_server import CHECKED, DIFF, REPLY, SECRET, serve, walkthrough  # noqa: F401

REPO = "/api/v1/repos/demo/repo"
PR = REPO + "/pulls/1"
RECORDS = {
    "/api/v1/user": {"login": "bot"},
    "/api/v1/user/repos": [],
    PR + ".diff": DIFF,
    PR + "/reviews": [],
    # No CI. Go writes an empty list as null.
    **{f"{REPO}/commits/{sha * 40}/status": {"statuses": None} for sha in "ab"},
}


def deliver(
    sim, action="opened", *, secret=SECRET, delivery=None, comment=None, sender="dev", is_pull=True
):
    data = {
        "action": action,
        "sender": {"username": sender},
        "repository": {"full_name": "demo/repo", "url": "https://untrusted.invalid"},
        "pull_request": {
            "number": 1,
            "head": {"sha": sim.sha},
            "base": {"ref": "main"},
            "user": {"login": "dev"},
            "labels": None,
            "merged": action == "closed",
            "merged_by": {"login": "merger"},
        },
    }
    event = "pull_request"
    if comment:
        event = "issue_comment"
        del data["pull_request"]
        data.update(
            action="created",
            is_pull=is_pull,
            issue={"number": 1},
            comment={"id": 123, "user": {"username": sender}, "body": comment},
        )
    body = json.dumps(data).encode()
    return sim.request(
        "POST",
        "/forgejo/webhook",
        body,
        {
            "X-Forgejo-Event": event,
            "X-Forgejo-Delivery": delivery or uuid.uuid4().hex,
            "X-Forgejo-Signature": hmac.digest(secret.encode(), body, "sha256").hex(),
        },
    )


def test_signed_review_and_platform_isolation(serve, tmp_path):  # noqa: F811
    with serve(forgejo=True, publish=True, records=RECORDS) as sim:
        assert deliver(sim, secret="wrong")[0] == 401
        assert sim.webhook(1, path="/forgejo/webhook")[0] == 401
        assert deliver(sim, delivery="once")[1]["status"] == "processing"
        assert deliver(sim, delivery="once")[1]["status"] == "ignored"
        sim.call().reply()
        walkthrough(sim)
        result = sim.result()
        assert result["pr"]["platform"] == "forgejo"
        assert result["result"]["history_saved"]
        start, review, summary, end = sim.writes
        assert start[0] == end[0] == REPO + "/statuses/" + sim.sha
        assert start[1]["state"] == "pending"
        assert end[1]["state"] == "success"
        assert start[1]["context"] == end[1]["context"] == "Mithrandiff"
        assert review[0] == PR + "/reviews"
        assert review[1]["commit_id"] == sim.sha
        assert review[1]["event"] == "COMMENT"
        inline = review[1]["comments"][0]
        assert inline.keys() == {"new_position", "body", "path"}
        assert inline["path"] == "src/cart.rs" and inline["new_position"] > 0
        assert summary[0] == REPO + "/issues/1/comments"
        assert all(w[2] == "token forge-key" for w in sim.writes)
        assert all(
            path.startswith("/api/v1/") and token == "token forge-key" for path, token in sim.gets
        )
        assert not sim.graphql
    with serve(publish=True) as sim:
        sim.webhook(1)
        sim.call().reply()
        walkthrough(sim)
        assert sim.result()["result"]["history_saved"]
    with sqlite3.connect(tmp_path / "indexes" / "_app.db") as db:
        assert db.execute(
            "SELECT platform,owner FROM pr_review_progress ORDER BY platform"
        ).fetchall() == [("forgejo", "demo"), ("github", "demo")]
        assert db.execute("SELECT DISTINCT owner FROM review_events ORDER BY owner").fetchall() == [
            ("_forgejo/demo",),
            ("demo",),
        ]


def test_filter_and_manual_command(serve):  # noqa: F811
    with serve(
        forgejo=True, filters={"allowed_base_branches": ["release"]}, records=RECORDS
    ) as sim:
        assert deliver(sim)[1]["status"] == "ignored"
        assert deliver(sim, comment="@bot review", is_pull=False)[1]["status"] == "ignored"
        assert deliver(sim, comment="@bot review")[1]["status"] == "processing"
        sim.call().reply()
        assert sim.result()["result"]["status"] == "completed"
        assert deliver(sim, comment="@bot review", sender="bot")[1]["status"] == "ignored"
        assert not sim.writes


def test_supersede_and_merge(serve, tmp_path):  # noqa: F811
    records = RECORDS.copy()
    with serve(forgejo=True, publish=True, records=records) as sim:
        old = sim.sha
        deliver(sim)
        active = sim.call()
        sim.sha = "b" * 40
        deliver(sim, "synchronized")
        assert active.disconnected.wait(3)
        sim.call().reply()
        walkthrough(sim)
        assert sim.result()["result"]["sha"] == sim.sha
        assert [(path, body["state"]) for path, body, _ in sim.writes if "/statuses/" in path] == [
            (REPO + "/statuses/" + old, "pending"),
            (REPO + "/statuses/" + old, "failure"),
            (REPO + "/statuses/" + sim.sha, "pending"),
            (REPO + "/statuses/" + sim.sha, "success"),
        ]
        inline = next(
            body["comments"][0] for path, body, _ in sim.writes if path.endswith("/reviews")
        )
        records[PR + "/reviews"] = [{"id": 17, "comments_count": 3}]
        place = {"path": inline["path"], "position": inline["new_position"]}
        records[PR + "/reviews/17/comments"] = [
            {"id": 8, "user": {"login": "bot"}, "body": inline["body"], **place},
            {"id": 9, "user": {"login": "dev"}, "body": "An answer", **place},
            {"id": 10, "user": {"login": "dev"}, "body": "My own", **place, "position": 999},
        ]
        deliver(sim, "closed")
        with sqlite3.connect(tmp_path / "indexes" / "_app.db") as db:
            for _ in range(100):
                if db.execute(
                    "SELECT owner,signal,comment_line FROM feedback_events ORDER BY id"
                ).fetchall() == [
                    ("_forgejo/demo", "accepted", inline["new_position"]),
                    ("_forgejo/demo", "human_review", 999),
                ]:
                    break
                time.sleep(0.02)
            else:
                raise AssertionError("missing merge feedback")


def test_self_check_and_walkthrough_update(serve):  # noqa: F811
    marker = "<!-- mithrandiff-walkthrough -->"
    records = {
        **RECORDS,
        REPO + "/issues/1/comments": [
            {"id": 7, "user": {"login": "dev"}, "body": marker},
            {"id": 8, "user": {"login": "bot"}, "body": marker},
        ],
    }
    with serve(forgejo=True, publish=True, records=records, review=CHECKED) as sim:
        records[REPO + "/commits/" + sim.sha + "/status"] = {
            "statuses": [
                {"context": "Test", "status": "success"},
                {"context": "Mithrandiff", "status": "pending"},
            ]
        }
        deliver(sim)
        sim.call().reply(REPLY)
        check = sim.call()
        prompt = check.body["messages"][0]["content"]
        assert "\n- Test: success\n\n## Draft comments" in prompt
        check.reply('{"verdicts":[{"index":0,"evidence":"unsupported","reason":"Tests pass."}]}')
        walkthrough(sim)
        assert sim.result()["result"]["findings"] == 0
        assert not any("check-runs" in path for path, _ in sim.gets)
        assert not sim.graphql
        updates = [path for path, _, _ in sim.writes if "/issues/" in path]
        assert updates == [REPO + "/issues/comments/8"]


def test_repository_discovery_and_commands(serve, tmp_path):  # noqa: F811
    sha = "a" * 40
    records = {
        **RECORDS,
        "/api/v1/user/repos": [{"full_name": "demo/repo", "private": True}],
        REPO: {"default_branch": "main"},
        REPO + "/branches/main": {"commit": {"id": sha}},
        REPO + "/git/trees/" + sha: {
            "truncated": False,
            "tree": [{"path": "src/cart.rs", "mode": "100644", "type": "blob"}],
        },
        REPO + "/labels": [{"id": 11, "name": "mithrandiff-paused"}],
    }
    with serve(forgejo=True, publish=True, records=records) as sim:
        with sqlite3.connect(tmp_path / "indexes" / "_app.db") as db:
            for _ in range(150):
                rows = db.execute(
                    "SELECT platform,owner,repo,private,file_count_estimate FROM repos"
                ).fetchall()
                if rows == [("forgejo", "demo", "repo", 1, 1)]:
                    break
                time.sleep(0.02)
            else:
                raise AssertionError(rows)
        for n, command in enumerate(["help", "pause", "resume"], 1):
            assert deliver(sim, comment="@bot " + command)[1]["status"] == "processing"
            for _ in range(150):
                if sum(path.endswith("/comments") for path, _, _ in sim.writes) == n:
                    break
                time.sleep(0.02)
            else:
                raise AssertionError(sim.writes)
        assert "Resolve findings directly in Forgejo" in sim.writes[0][1]["body"]
        assert "reject" not in sim.writes[0][1]["body"]
        assert sim.writes[1][:2] == (REPO + "/issues/1/labels", {"labels": [11]})
        assert sim.writes[3][0] == REPO + "/issues/1/labels/11"
