"""Rust creates the tables of a new database and takes over those of any Python version."""

from concurrent.futures import ThreadPoolExecutor

import psycopg
import pytest

from conftest import upgrade
from mira.dashboard.db import AppDatabase, _verify_password
from mira.index import pg_store

SCHEMA = """
SELECT table_name, column_name, data_type, is_nullable, column_default
FROM information_schema.columns WHERE table_schema = 'public'
UNION ALL SELECT conrelid::regclass::text, conname, pg_get_constraintdef(oid), '', ''
FROM pg_constraint WHERE connamespace = 'public'::regnamespace AND contype <> 'n'
UNION ALL SELECT tablename, indexname, indexdef, '', ''
FROM pg_indexes WHERE schemaname = 'public'
"""
# The first Python version lacked these. Rust adds the tables in OURS.
ADDED = {
    "webhook_skips": ["installation_id"],
    "users": ["last_login_at"],
    "repos": ["platform", "last_indexed_at", "conventions", "private", "base_branch_policy"],
    "pr_review_progress": ["platform", "last_reviewed_sha"],
    "pr_reviewers": ["bare_approval"],
    "files": ["loc"],
    "review_events": ["author", "author_avatar_url", "reviewed_paths", "outcome_json"],
    "feedback_events": ["pr_author"],
    "learned_rules": ["status", "created_by"],
    "package_manifests": ["scan_eligible"],
}
OURS = {
    "relationship_overrides",
    "custom_edges",
    "rules",
    "review_runs",
    "open_checks",
    "analyses",
    "analysis_findings",
    "_sqlx_migrations",
}
ROW = "INSERT INTO repos (owner, repo, status) VALUES ('demo', 'kept', 'ready')"


def schema(url):
    with psycopg.connect(url) as conn:
        return set(conn.execute(SCHEMA).fetchall())


@pytest.fixture
def create(database):
    """Make another database in the same cluster."""
    names = []

    def run(name):
        with psycopg.connect(database[0], autocommit=True) as conn:
            conn.execute(f"CREATE DATABASE {name}")
        names.append(name)
        return database[0].replace("/postgres?", f"/{name}?")

    yield run
    with psycopg.connect(database[0], autocommit=True) as conn:
        for name in names:
            conn.execute(f"DROP DATABASE {name} WITH (FORCE)")


@pytest.fixture
def python(create, monkeypatch):
    """Create a database with the current Python version."""

    def run(name):
        url = create(name)
        AppDatabase(url, admin_password="from-python")._pg_conn.close()
        with monkeypatch.context() as patch:
            patch.setattr(pg_store, "_pg_conn", None)
            patch.setattr(pg_store, "_schema_initialized", False)
            pg_store.PgIndexStore("demo", "repo", url).claim_index_run()
            pg_store._drop_pg_conn()
        return url

    return run


def test_new_and_old_databases_end_up_the_same(mithrandiff, tmp_path, create, python):
    new, current, old = create("new"), python("current"), python("old")
    reference = schema(current)
    assert len({row[0] for row in reference}) > 25

    with psycopg.connect(old) as conn:
        for table, columns in ADDED.items():
            drops = ", ".join(f"DROP COLUMN {column} CASCADE" for column in columns)
            conn.execute(f"ALTER TABLE {table} {drops}")
        conn.execute("ALTER TABLE repos ADD PRIMARY KEY (owner, repo)")
        conn.execute("ALTER TABLE pr_review_progress ADD PRIMARY KEY (owner, repo, pr_number)")
        conn.execute(
            "ALTER TABLE package_manifests ADD UNIQUE (owner, repo, name, kind, file_path)"
        )
        conn.execute("ALTER TABLE pull_requests ALTER COLUMN merged_at TYPE REAL")
        conn.execute("ALTER TABLE contributors ALTER COLUMN created_at TYPE REAL")
        conn.execute("DROP TABLE index_runs, mcp_api_keys, vulnerabilities")
        conn.execute(ROW)
    assert schema(old) != reference

    assert "created the user admin" in upgrade(mithrandiff, tmp_path, new, ADMIN_PASSWORD="first")
    for url in (current, old):
        # The admin that Python made stays.
        messages = upgrade(mithrandiff, tmp_path, url, ADMIN_PASSWORD="ignored")
        assert "listening on" in messages and "created the user" not in messages
        with psycopg.connect(url) as conn:
            ((stored,),) = conn.execute("SELECT password_hash FROM users").fetchall()
        assert _verify_password("from-python", stored)

    ours = schema(new)
    assert ours == schema(current) == schema(old)
    added = {
        ("index_runs", "missing"),
        ("repos", "exclude_patterns"),
        ("repos", "technologies"),
        ("review_comments", "details"),
    }
    kept = {row for row in ours if row[0] not in OURS and row[:2] not in added}
    assert kept == reference
    with psycopg.connect(old) as conn:
        assert conn.execute("SELECT platform, repo, status FROM repos").fetchall() == [
            ("github", "kept", "ready")
        ]


def test_takes_over_every_kind_of_rule(mithrandiff, tmp_path, python):
    url = python("rules")
    learned = [
        # id, text, signal, active, status, and the state to expect
        (3, "approved", "manual", 1, "approved", "active"),
        (4, "paused", "human_pattern", 0, "approved", "off"),
        (5, "rejected", "reject_pattern", 1, "rejected", "off"),
        (6, "pending", "reject_pattern", 1, "pending", "suggested"),
        (7, "kept", "accept_pattern", 1, "approved", "active"),
        (9, "pointless", "accept_pattern", 1, "pending", None),
    ]
    with psycopg.connect(url) as conn:
        for *row, _ in learned:
            conn.execute(
                "INSERT INTO learned_rules (id, owner, repo, rule_text, source_signal, active, "
                "status, sample_count) VALUES (%s, 'demo', 'repo', %s, %s, %s, %s, 8)",
                row,
            )
        conn.execute(
            "INSERT INTO global_rules (title, content, enabled) VALUES ('On', 'a', true), "
            "('Off', '', false)"
        )
        conn.execute(
            "INSERT INTO review_context (owner, repo, title, content, updated_at) "
            "VALUES ('_gitlab/a/b', 'c', 'Docs', E'x\\ny', 5)"
        )
    for _ in range(2):  # Starting again copies nothing twice.
        assert "listening on" in upgrade(mithrandiff, tmp_path, url)
    with psycopg.connect(url) as conn:
        found = conn.execute(
            "SELECT id, owner, repo, text, source, state, sample_count FROM rules ORDER BY id"
        ).fetchall()
        assert conn.execute("SELECT count(*) FROM learned_rules").fetchone() == (6,)
    assert found == [
        *((r[0], "demo", "repo", r[1], r[2], r[5], 8) for r in learned if r[5]),
        (8, "", "", "On: a", "manual", "active", 0),
        (9, "", "", "Off", "manual", "off", 0),
        (10, "_gitlab/a/b", "c", "Docs: x\ny", "manual", "active", 0),
    ]


def test_the_first_admin_needs_a_password(mithrandiff, tmp_path, create):
    url = create("admins")
    for env in ({}, {"ADMIN_PASSWORD": ""}):
        messages = upgrade(mithrandiff, tmp_path, url, **env)
        assert "Set ADMIN_PASSWORD" in messages and "listening on" not in messages
    messages = upgrade(mithrandiff, tmp_path, url, ADMIN_PASSWORD="first secret")
    assert "listening on" in messages and "first secret" not in messages
    # It is no longer needed, and does not change the password.
    assert "listening on" in upgrade(mithrandiff, tmp_path, url)
    assert "listening on" in upgrade(mithrandiff, tmp_path, url, ADMIN_PASSWORD="second")
    with psycopg.connect(url) as conn:
        ((name, admin, stored),) = conn.execute(
            "SELECT username, is_admin, password_hash FROM users"
        ).fetchall()
    assert (name, admin) == ("admin", True) and _verify_password("first secret", stored)


def test_servers_can_start_together(mithrandiff, tmp_path, python):
    url = python("together")
    with ThreadPoolExecutor(4) as pool:
        runs = [pool.submit(upgrade, mithrandiff, tmp_path, url) for _ in range(4)]
    assert all("listening on" in run.result() for run in runs)
    with psycopg.connect(url) as conn:
        assert conn.execute("SELECT version, success FROM _sqlx_migrations").fetchall() == [
            (1, True),
            (2, True),
            (3, True),
            (4, True),
            (5, True),
            (6, True),
            (7, True),
            (8, True),
            (9, True),
            (10, True),
        ]


def test_a_failed_update_changes_nothing(mithrandiff, tmp_path, python):
    url = python("broken")
    with psycopg.connect(url) as conn:
        conn.execute("DROP TABLE vulnerabilities")
        conn.execute("ALTER TABLE package_manifests RENAME COLUMN owner TO moved")
        conn.execute("DROP INDEX idx_pg_pkg_manifest_name")
    before = schema(url)
    messages = upgrade(mithrandiff, tmp_path, url)
    assert "could not create or update the database tables" in messages
    assert {row for row in schema(url) if row[0] != "_sqlx_migrations"} == before
