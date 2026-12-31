"""One binary serves a local dashboard and the PostgreSQL compatibility tests."""

import sqlite3

from conftest import upgrade
from mira.dashboard.db import AppDatabase
from mira.index.store import IndexStore
from test_dashboard import PASSWORD, pages, rust_client, sign_in  # noqa: F401
from test_server import REPLY, serve, walkthrough  # noqa: F401


def test_local_dashboard(mithrandiff, tmp_path, serve, pages):  # noqa: F811
    root = tmp_path / "indexes"
    env = {"MIRA_INDEX_DIR": str(root), "ADMIN_PASSWORD": PASSWORD}
    assert "listening on" in upgrade(mithrandiff, tmp_path, "", **env)
    with sqlite3.connect(root / "_app.db") as db:
        db.execute("INSERT INTO repos(owner,repo,status) VALUES ('demo','repo','ready')")
        db.execute("INSERT INTO contributors(provider,external_login) VALUES ('github','ann')")
        db.execute(
            "INSERT INTO package_manifests(owner,repo,name,kind,file_path) VALUES ('demo','repo','foo','npm','package-lock.json')"
        )
    with serve(pages=pages, publish=True) as sim, rust_client(sim)() as client:
        assert sign_in(client).status_code == 200
        sim.webhook(1)
        sim.call().reply(REPLY)
        walkthrough(sim)
        assert sim.result()["result"]["history_saved"] is True
        rule = client.post("/api/rules", json={"content": "Check docs"})
        assert rule.json()["state"] == "active"
        for path in [
            "repos",
            "activity",
            "activity?q=Test",
            "activity/demo/repo/1",
            "stats",
            "stats/timeseries?period=week",
            "repos/demo/repo",
            "repos/demo/repo/reviews",
            "repos/demo/repo/review-logs",
            "repos/demo/repo/packages",
            "repos/demo/repo/vulnerabilities",
            "repos/demo/repo/blast-radius",
            "contributors/ann",
            "review-insights/summary",
            "review-insights/reviewers",
            "relationships",
            "relationships/overrides",
            "relationships/custom",
            "packages/search",
            "vulnerabilities",
            "vulnerabilities/summary",
            "rules",
            "learned-rules",
            "activity/skipped-webhooks",
        ]:
            result = client.get("/api/" + path)
            assert result.status_code == 200, (path, result.text)
        assert client.get("/api/packages/search").json()[0]["is_dev"] is False
        assert client.get("/api/activity").json()["events"][0]["pr_number"] == 1
        assert client.get("/api/stats").json()["review_stats"]["total_reviews"] == 1
    with serve(pages=pages) as sim, rust_client(sim)() as client:
        assert sign_in(client).status_code == 200
        assert client.get("/api/rules").json()[0]["text"] == "Check docs"
        review = client.get("/api/activity/demo/repo/1").json()["reviews"][0]
        assert review["steps"] and review["comments"][0]["path"] == "src/cart.rs"
        (log,) = client.get("/api/repos/demo/repo/review-logs?failures_only=false").json()
        assert log["steps"] == review["steps"]
        found = client.get("/api/repos/demo/repo/review-findings").json()
        assert found[0]["posted"] and found[0]["confidence"] and found[0]["found_by"] == "review"


def test_an_older_database_is_updated(mithrandiff, tmp_path):
    root = tmp_path / "indexes"
    env = {"MIRA_INDEX_DIR": str(root)}
    assert "listening on" in upgrade(mithrandiff, tmp_path, "", **env)
    with sqlite3.connect(root / "_app.db") as db:
        db.execute("INSERT INTO rules(owner,repo,content) VALUES ('','','Kept')")
        db.execute("ALTER TABLE rules DROP COLUMN technologies")
        db.execute("ALTER TABLE repos DROP COLUMN technologies")
        db.execute("ALTER TABLE repos DROP COLUMN exclude_patterns")
        db.execute("ALTER TABLE review_comments DROP COLUMN details")
        db.execute("DROP TABLE analyses")
        db.execute("DROP TABLE analysis_findings")
        db.execute("PRAGMA user_version=1")
    for _ in range(2):
        assert "listening on" in upgrade(mithrandiff, tmp_path, "", **env)
    with sqlite3.connect(root / "_app.db") as db:
        assert db.execute("SELECT content, technologies FROM rules").fetchall() == [("Kept", "")]
        assert db.execute("SELECT exclude_patterns, technologies FROM repos").fetchall() == []
        assert db.execute("SELECT details FROM review_comments").fetchall() == []
        assert db.execute("PRAGMA user_version").fetchone() == (4,)


def test_python_sqlite_import(mithrandiff, tmp_path, serve, pages):  # noqa: F811
    root = tmp_path / "indexes"
    root.mkdir()
    app = AppDatabase(str(root / "_app.db"), admin_password=PASSWORD)
    app.close()
    with sqlite3.connect(root / "_relationships.db") as db:
        from mira.index.relationships import _OVERRIDES_SCHEMA

        db.executescript(_OVERRIDES_SCHEMA)
        db.execute(
            "INSERT INTO custom_edges(source_repo,target_repo,reason) VALUES ('demo/repo','group/sub/repo','uses')"
        )

    for owner in ("demo", "_gitlab/group/sub"):
        path = root / owner / "repo.db"
        path.parent.mkdir(parents=True)
        IndexStore(str(path)).close()
        with sqlite3.connect(path) as db:
            db.execute("INSERT INTO files(path,summary) VALUES ('src/a.rs','Old summary')")
            db.execute("INSERT INTO review_events(pr_number) VALUES (7)")
            db.execute("INSERT INTO review_comments(review_id,pr_number) VALUES (1,7)")
            db.execute("INSERT INTO review_context(title) VALUES ('Keep this')")
    for _ in range(2):
        assert "listening on" in upgrade(mithrandiff, tmp_path, "", MIRA_INDEX_DIR=str(root))
    with serve(pages=pages) as sim, rust_client(sim)() as client:
        assert sign_in(client).status_code == 200
        assert client.get("/api/relationships/custom").json()[0]["reason"] == "uses"
        assert {rule["owner"] for rule in client.get("/api/rules").json()} == {"demo", "group/sub"}
    with sqlite3.connect(root / "_app.db") as db:
        assert db.execute("SELECT COUNT(*) FROM files").fetchone() == (2,)
        assert db.execute("SELECT COUNT(*) FROM rules").fetchone() == (2,)
        assert db.execute(
            "SELECT e.owner FROM review_events e JOIN review_comments c ON e.id=c.review_id AND e.owner=c.owner ORDER BY 1"
        ).fetchall() == [("_gitlab/group/sub",), ("demo",)]


def test_failed_import_rolls_back(mithrandiff, tmp_path):
    root = tmp_path / "indexes"
    (root / "demo").mkdir(parents=True)
    env = {"MITHRANDIFF_INDEX_DIR": str(root)}
    with sqlite3.connect(root / "_app.db") as db:
        db.execute("CREATE TABLE repos (owner TEXT, repo TEXT, PRIMARY KEY(owner,repo))")
        db.execute("INSERT INTO repos VALUES ('demo','repo')")
    bad = root / "demo/repo.db"
    bad.write_text("invalid database")
    assert "cannot import SQLite indexes" in upgrade(mithrandiff, tmp_path, "", **env)
    with sqlite3.connect(root / "_app.db") as db:
        assert db.execute("PRAGMA user_version").fetchone() == (0,)
        assert db.execute("SELECT * FROM repos").fetchone() == ("demo", "repo")
    bad.unlink()
    assert "listening on" in upgrade(mithrandiff, tmp_path, "", **env)
    with sqlite3.connect(root / "_app.db") as db:
        assert db.execute("SELECT platform FROM repos").fetchone() == ("github",)
        db.execute("PRAGMA user_version=999")
    assert "updated by another version" in upgrade(mithrandiff, tmp_path, "", **env)
