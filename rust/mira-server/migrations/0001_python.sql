-- The tables of the Python server, new or already there.

CREATE TABLE IF NOT EXISTS users (
    id SERIAL PRIMARY KEY,
    username TEXT UNIQUE NOT NULL,
    password_hash TEXT NOT NULL,
    is_admin BOOLEAN NOT NULL DEFAULT FALSE,
    theme TEXT NOT NULL DEFAULT 'dark',
    created_at TIMESTAMPTZ DEFAULT NOW(),
    last_login_at DOUBLE PRECISION NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS sessions (
    token TEXT PRIMARY KEY,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    created_at TIMESTAMPTZ DEFAULT NOW(),
    expires_at TIMESTAMPTZ NOT NULL
);

CREATE TABLE IF NOT EXISTS repos (
    platform TEXT NOT NULL DEFAULT 'github',
    owner TEXT NOT NULL,
    repo TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending',
    index_mode TEXT NOT NULL DEFAULT 'full',
    files_indexed INTEGER NOT NULL DEFAULT 0,
    file_count_estimate INTEGER NOT NULL DEFAULT 0,
    error TEXT NOT NULL DEFAULT '',
    installation_id INTEGER NOT NULL DEFAULT 0,
    created_at TIMESTAMPTZ DEFAULT NOW(),
    updated_at TIMESTAMPTZ DEFAULT NOW(),
    -- Distinct from updated_at: only set when a real indexing run finishes.
    last_indexed_at TIMESTAMPTZ,
    -- Team coding conventions extracted at indexing time.
    conventions TEXT NOT NULL DEFAULT '',
    -- Repo visibility; keeps private repo names out of a public review.
    -- NULL = not yet known (treated as private until a sync records it).
    private BOOLEAN,
    -- Per-repo auto-review destination-branch policy.
    base_branch_policy TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (platform, owner, repo)
);

CREATE TABLE IF NOT EXISTS webhook_skips (
    id BIGSERIAL PRIMARY KEY,
    created_at DOUBLE PRECISION NOT NULL,
    platform TEXT NOT NULL,
    repository TEXT NOT NULL,
    pr_number INTEGER,
    event TEXT NOT NULL,
    filter_name TEXT NOT NULL,
    reason TEXT NOT NULL,
    delivery_hash TEXT,
    installation_id BIGINT,
    UNIQUE (platform, repository, delivery_hash)
);

CREATE TABLE IF NOT EXISTS webhook_skip_deletions (
    scope_hash TEXT PRIMARY KEY,
    deleted_at DOUBLE PRECISION NOT NULL
);

CREATE TABLE IF NOT EXISTS settings (
    key TEXT PRIMARY KEY,
    value TEXT NOT NULL DEFAULT ''
);

CREATE TABLE IF NOT EXISTS pending_uninstalls (
    installation_id INTEGER PRIMARY KEY,
    owner TEXT NOT NULL,
    created_at TIMESTAMPTZ DEFAULT NOW()
);

CREATE TABLE IF NOT EXISTS global_rules (
    id SERIAL PRIMARY KEY,
    title TEXT NOT NULL,
    content TEXT NOT NULL DEFAULT '',
    enabled BOOLEAN NOT NULL DEFAULT TRUE,
    created_at TIMESTAMPTZ DEFAULT NOW(),
    updated_at TIMESTAMPTZ DEFAULT NOW()
);

CREATE TABLE IF NOT EXISTS pr_review_progress (
    platform TEXT NOT NULL DEFAULT 'github',
    owner TEXT NOT NULL,
    repo TEXT NOT NULL,
    pr_number INTEGER NOT NULL,
    total_paths TEXT NOT NULL DEFAULT '[]',
    reviewed_paths TEXT NOT NULL DEFAULT '[]',
    skipped_paths TEXT NOT NULL DEFAULT '[]',
    chunk_index INTEGER NOT NULL DEFAULT 0,
    last_reviewed_sha TEXT NOT NULL DEFAULT '',
    updated_at TIMESTAMPTZ DEFAULT NOW(),
    PRIMARY KEY (platform, owner, repo, pr_number)
);

-- Contributor analytics
CREATE TABLE IF NOT EXISTS contributors (
    id SERIAL PRIMARY KEY,
    provider TEXT NOT NULL DEFAULT 'github',
    external_login TEXT NOT NULL,
    external_id BIGINT NOT NULL DEFAULT 0,
    display_name TEXT NOT NULL DEFAULT '',
    avatar_url TEXT NOT NULL DEFAULT '',
    is_bot BOOLEAN NOT NULL DEFAULT FALSE,
    created_at DOUBLE PRECISION NOT NULL DEFAULT 0,
    updated_at DOUBLE PRECISION NOT NULL DEFAULT 0,
    UNIQUE (provider, external_login)
);

CREATE TABLE IF NOT EXISTS contributions (
    id SERIAL PRIMARY KEY,
    contributor_id INTEGER NOT NULL REFERENCES contributors(id) ON DELETE CASCADE,
    owner TEXT NOT NULL,
    repo TEXT NOT NULL,
    kind TEXT NOT NULL,
    external_key TEXT NOT NULL,
    pr_number INTEGER NOT NULL DEFAULT 0,
    title TEXT NOT NULL DEFAULT '',
    additions INTEGER NOT NULL DEFAULT 0,
    deletions INTEGER NOT NULL DEFAULT 0,
    changed_files INTEGER NOT NULL DEFAULT 0,
    merged BOOLEAN NOT NULL DEFAULT FALSE,
    event_at DOUBLE PRECISION NOT NULL DEFAULT 0,
    event_day TEXT NOT NULL DEFAULT '',
    created_at DOUBLE PRECISION NOT NULL DEFAULT 0,
    UNIQUE (owner, repo, kind, external_key)
);
CREATE INDEX IF NOT EXISTS idx_contrib_contributor ON contributions(contributor_id, event_at);
CREATE INDEX IF NOT EXISTS idx_contrib_repo ON contributions(owner, repo, event_at);

CREATE TABLE IF NOT EXISTS contribution_days (
    contributor_id INTEGER NOT NULL REFERENCES contributors(id) ON DELETE CASCADE,
    day TEXT NOT NULL,
    commits INTEGER NOT NULL DEFAULT 0,
    prs_opened INTEGER NOT NULL DEFAULT 0,
    prs_merged INTEGER NOT NULL DEFAULT 0,
    reviews INTEGER NOT NULL DEFAULT 0,
    total INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (contributor_id, day)
);

-- Review insights
CREATE TABLE IF NOT EXISTS pull_requests (
    owner TEXT NOT NULL,
    repo TEXT NOT NULL,
    number INTEGER NOT NULL,
    author TEXT NOT NULL DEFAULT '',
    title TEXT NOT NULL DEFAULT '',
    url TEXT NOT NULL DEFAULT '',
    state TEXT NOT NULL DEFAULT 'open',
    draft INTEGER NOT NULL DEFAULT 0,
    created_at DOUBLE PRECISION NOT NULL DEFAULT 0,
    updated_at DOUBLE PRECISION NOT NULL DEFAULT 0,
    first_review_at DOUBLE PRECISION NOT NULL DEFAULT 0,
    merged_at DOUBLE PRECISION NOT NULL DEFAULT 0,
    closed_at DOUBLE PRECISION NOT NULL DEFAULT 0,
    PRIMARY KEY (owner, repo, number)
);
CREATE INDEX IF NOT EXISTS idx_pr_state ON pull_requests(state);

CREATE TABLE IF NOT EXISTS pr_reviewers (
    owner TEXT NOT NULL,
    repo TEXT NOT NULL,
    pr_number INTEGER NOT NULL,
    reviewer TEXT NOT NULL,
    requested_at DOUBLE PRECISION NOT NULL DEFAULT 0,
    responded_at DOUBLE PRECISION NOT NULL DEFAULT 0,
    state TEXT NOT NULL DEFAULT '',
    bare_approval INTEGER NOT NULL DEFAULT 0,
    PRIMARY KEY (owner, repo, pr_number, reviewer)
);

CREATE TABLE IF NOT EXISTS mcp_api_keys (
    id TEXT PRIMARY KEY,
    token_hash TEXT UNIQUE NOT NULL,
    user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    access TEXT NOT NULL CHECK (access IN ('read-only', 'read-write')),
    created_at DOUBLE PRECISION NOT NULL,
    expires_at DOUBLE PRECISION
);
CREATE INDEX IF NOT EXISTS mcp_api_keys_owner ON mcp_api_keys(user_id);

CREATE TABLE IF NOT EXISTS files (
    owner TEXT NOT NULL,
    repo TEXT NOT NULL,
    path TEXT NOT NULL,
    language TEXT NOT NULL DEFAULT '',
    summary TEXT NOT NULL DEFAULT '',
    content_hash TEXT NOT NULL DEFAULT '',
    loc INTEGER NOT NULL DEFAULT 0,
    updated_at DOUBLE PRECISION NOT NULL DEFAULT 0,
    PRIMARY KEY (owner, repo, path)
);

CREATE TABLE IF NOT EXISTS symbols (
    owner TEXT NOT NULL,
    repo TEXT NOT NULL,
    file_path TEXT NOT NULL,
    name TEXT NOT NULL,
    kind TEXT NOT NULL DEFAULT 'function',
    signature TEXT NOT NULL DEFAULT '',
    description TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (owner, repo, file_path, name)
);

CREATE TABLE IF NOT EXISTS imports (
    owner TEXT NOT NULL,
    repo TEXT NOT NULL,
    source_path TEXT NOT NULL,
    target_path TEXT NOT NULL,
    PRIMARY KEY (owner, repo, source_path, target_path)
);

CREATE TABLE IF NOT EXISTS symbol_refs (
    owner TEXT NOT NULL,
    repo TEXT NOT NULL,
    source_path TEXT NOT NULL,
    source_symbol TEXT NOT NULL,
    target_path TEXT NOT NULL,
    target_symbol TEXT NOT NULL,
    PRIMARY KEY (owner, repo, source_path, source_symbol, target_path, target_symbol)
);

CREATE TABLE IF NOT EXISTS directories (
    owner TEXT NOT NULL,
    repo TEXT NOT NULL,
    path TEXT NOT NULL,
    summary TEXT NOT NULL DEFAULT '',
    file_count INTEGER NOT NULL DEFAULT 0,
    updated_at DOUBLE PRECISION NOT NULL DEFAULT 0,
    PRIMARY KEY (owner, repo, path)
);

CREATE TABLE IF NOT EXISTS external_refs (
    owner TEXT NOT NULL,
    repo TEXT NOT NULL,
    file_path TEXT NOT NULL,
    kind TEXT NOT NULL,
    target TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (owner, repo, file_path, kind, target)
);

CREATE TABLE IF NOT EXISTS review_events (
    id SERIAL PRIMARY KEY,
    owner TEXT NOT NULL,
    repo TEXT NOT NULL,
    pr_number INTEGER NOT NULL DEFAULT 0,
    pr_title TEXT NOT NULL DEFAULT '',
    pr_url TEXT NOT NULL DEFAULT '',
    comments_posted INTEGER NOT NULL DEFAULT 0,
    blockers INTEGER NOT NULL DEFAULT 0,
    warnings INTEGER NOT NULL DEFAULT 0,
    suggestions INTEGER NOT NULL DEFAULT 0,
    files_reviewed INTEGER NOT NULL DEFAULT 0,
    lines_changed INTEGER NOT NULL DEFAULT 0,
    tokens_used INTEGER NOT NULL DEFAULT 0,
    duration_ms INTEGER NOT NULL DEFAULT 0,
    categories TEXT NOT NULL DEFAULT '',
    author TEXT NOT NULL DEFAULT '',
    author_avatar_url TEXT NOT NULL DEFAULT '',
    reviewed_paths TEXT NOT NULL DEFAULT '',
    outcome_json TEXT NOT NULL DEFAULT '',
    created_at DOUBLE PRECISION NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS review_comments (
    id SERIAL PRIMARY KEY,
    owner TEXT NOT NULL,
    repo TEXT NOT NULL,
    review_id INTEGER NOT NULL DEFAULT 0,
    pr_number INTEGER NOT NULL DEFAULT 0,
    pr_url TEXT NOT NULL DEFAULT '',
    path TEXT NOT NULL DEFAULT '',
    line INTEGER NOT NULL DEFAULT 0,
    severity TEXT NOT NULL DEFAULT '',
    category TEXT NOT NULL DEFAULT '',
    title TEXT NOT NULL DEFAULT '',
    body TEXT NOT NULL DEFAULT '',
    github_comment_id BIGINT NOT NULL DEFAULT 0,
    created_at DOUBLE PRECISION NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS pr_replies (
    id SERIAL PRIMARY KEY,
    owner TEXT NOT NULL,
    repo TEXT NOT NULL,
    pr_number INTEGER NOT NULL DEFAULT 0,
    pr_url TEXT NOT NULL DEFAULT '',
    author TEXT NOT NULL DEFAULT '',
    author_avatar_url TEXT NOT NULL DEFAULT '',
    body TEXT NOT NULL DEFAULT '',
    comment_path TEXT NOT NULL DEFAULT '',
    comment_line INTEGER NOT NULL DEFAULT 0,
    github_comment_id BIGINT NOT NULL DEFAULT 0,
    in_reply_to_id BIGINT NOT NULL DEFAULT 0,
    created_at DOUBLE PRECISION NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS pr_fingerprints (
    owner TEXT NOT NULL,
    repo TEXT NOT NULL,
    pr_number INTEGER NOT NULL,
    head_sha TEXT NOT NULL DEFAULT '',
    title TEXT NOT NULL DEFAULT '',
    body TEXT NOT NULL DEFAULT '',
    paths TEXT NOT NULL DEFAULT '[]',
    symbols TEXT NOT NULL DEFAULT '[]',
    updated_at DOUBLE PRECISION NOT NULL DEFAULT 0,
    PRIMARY KEY (owner, repo, pr_number)
);

CREATE TABLE IF NOT EXISTS review_context (
    id SERIAL PRIMARY KEY,
    owner TEXT NOT NULL,
    repo TEXT NOT NULL,
    title TEXT NOT NULL,
    content TEXT NOT NULL DEFAULT '',
    created_at DOUBLE PRECISION NOT NULL DEFAULT 0,
    updated_at DOUBLE PRECISION NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS feedback_events (
    id SERIAL PRIMARY KEY,
    owner TEXT NOT NULL,
    repo TEXT NOT NULL,
    pr_number INTEGER NOT NULL DEFAULT 0,
    pr_url TEXT NOT NULL DEFAULT '',
    comment_path TEXT NOT NULL DEFAULT '',
    comment_line INTEGER NOT NULL DEFAULT 0,
    comment_category TEXT NOT NULL DEFAULT '',
    comment_severity TEXT NOT NULL DEFAULT '',
    comment_title TEXT NOT NULL DEFAULT '',
    signal TEXT NOT NULL DEFAULT '',
    actor TEXT NOT NULL DEFAULT '',
    pr_author TEXT NOT NULL DEFAULT '',
    created_at DOUBLE PRECISION NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS learned_rules (
    id SERIAL PRIMARY KEY,
    owner TEXT NOT NULL,
    repo TEXT NOT NULL,
    rule_text TEXT NOT NULL DEFAULT '',
    source_signal TEXT NOT NULL DEFAULT '',
    category TEXT NOT NULL DEFAULT '',
    path_pattern TEXT NOT NULL DEFAULT '',
    sample_count INTEGER NOT NULL DEFAULT 0,
    active INTEGER NOT NULL DEFAULT 1,
    status TEXT NOT NULL DEFAULT 'approved',
    created_by TEXT NOT NULL DEFAULT '',
    created_at DOUBLE PRECISION NOT NULL DEFAULT 0,
    updated_at DOUBLE PRECISION NOT NULL DEFAULT 0
);

CREATE TABLE IF NOT EXISTS package_manifests (
    id SERIAL PRIMARY KEY,
    owner TEXT NOT NULL,
    repo TEXT NOT NULL,
    name TEXT NOT NULL,
    kind TEXT NOT NULL DEFAULT '',
    version TEXT NOT NULL DEFAULT '',
    file_path TEXT NOT NULL DEFAULT '',
    is_dev INTEGER NOT NULL DEFAULT 0,
    updated_at DOUBLE PRECISION NOT NULL DEFAULT 0,
    scan_eligible INTEGER NOT NULL DEFAULT 1
);

CREATE INDEX IF NOT EXISTS idx_pg_pkg_manifest_name
    ON package_manifests(owner, repo, name);

CREATE TABLE IF NOT EXISTS vulnerabilities (
    id SERIAL PRIMARY KEY,
    owner TEXT NOT NULL,
    repo TEXT NOT NULL,
    package_name TEXT NOT NULL,
    ecosystem TEXT NOT NULL,
    package_version TEXT NOT NULL DEFAULT '',
    cve_id TEXT NOT NULL,
    summary TEXT NOT NULL DEFAULT '',
    severity TEXT NOT NULL DEFAULT 'unknown',
    advisory_url TEXT NOT NULL DEFAULT '',
    fixed_in TEXT NOT NULL DEFAULT '',
    first_seen_at DOUBLE PRECISION NOT NULL DEFAULT 0,
    last_seen_at DOUBLE PRECISION NOT NULL DEFAULT 0,
    UNIQUE(owner, repo, package_name, ecosystem, package_version, cve_id)
);

CREATE INDEX IF NOT EXISTS idx_pg_vuln_package
    ON vulnerabilities(owner, repo, package_name, ecosystem, package_version);
CREATE INDEX IF NOT EXISTS idx_pg_vuln_severity
    ON vulnerabilities(severity);

CREATE TABLE IF NOT EXISTS index_runs (
    owner TEXT NOT NULL,
    repo TEXT NOT NULL,
    token TEXT NOT NULL,
    pending BOOLEAN NOT NULL,
    PRIMARY KEY (owner, repo)
);

-- Links between repositories, as edited by admins. Python keeps them in SQLite.
CREATE TABLE IF NOT EXISTS relationship_overrides (
    source_repo TEXT NOT NULL,
    target_repo TEXT NOT NULL,
    status TEXT NOT NULL,
    created_at DOUBLE PRECISION NOT NULL,
    PRIMARY KEY (source_repo, target_repo)
);

CREATE TABLE IF NOT EXISTS custom_edges (
    id SERIAL PRIMARY KEY,
    source_repo TEXT NOT NULL,
    target_repo TEXT NOT NULL,
    reason TEXT NOT NULL,
    created_at DOUBLE PRECISION NOT NULL
);

-- What Python changed in its tables since its first version.
ALTER TABLE webhook_skips ADD COLUMN IF NOT EXISTS installation_id BIGINT;
ALTER TABLE users ADD COLUMN IF NOT EXISTS last_login_at DOUBLE PRECISION NOT NULL DEFAULT 0;
ALTER TABLE repos
    ADD COLUMN IF NOT EXISTS platform TEXT NOT NULL DEFAULT 'github',
    ADD COLUMN IF NOT EXISTS last_indexed_at TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS conventions TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS private BOOLEAN,
    ADD COLUMN IF NOT EXISTS base_branch_policy TEXT NOT NULL DEFAULT '';
ALTER TABLE pr_review_progress
    ADD COLUMN IF NOT EXISTS platform TEXT NOT NULL DEFAULT 'github',
    ADD COLUMN IF NOT EXISTS last_reviewed_sha TEXT NOT NULL DEFAULT '';
ALTER TABLE pr_reviewers ADD COLUMN IF NOT EXISTS bare_approval INTEGER NOT NULL DEFAULT 0;
ALTER TABLE files ADD COLUMN IF NOT EXISTS loc INTEGER NOT NULL DEFAULT 0;
ALTER TABLE review_events
    ADD COLUMN IF NOT EXISTS author TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS author_avatar_url TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS reviewed_paths TEXT NOT NULL DEFAULT '',
    ADD COLUMN IF NOT EXISTS outcome_json TEXT NOT NULL DEFAULT '';
ALTER TABLE feedback_events ADD COLUMN IF NOT EXISTS pr_author TEXT NOT NULL DEFAULT '';
ALTER TABLE learned_rules
    ADD COLUMN IF NOT EXISTS status TEXT NOT NULL DEFAULT 'approved',
    ADD COLUMN IF NOT EXISTS created_by TEXT NOT NULL DEFAULT '';
ALTER TABLE package_manifests ADD COLUMN IF NOT EXISTS scan_eligible INTEGER NOT NULL DEFAULT 1;

DO $$
DECLARE t RECORD;
BEGIN
    -- REAL rounds epoch times to about two minutes. Old values stay rounded.
    FOR t IN
        SELECT table_name, string_agg(
            format('ALTER COLUMN %I TYPE DOUBLE PRECISION', column_name), ', ') AS changes
        FROM information_schema.columns
        WHERE table_schema = current_schema() AND data_type = 'real'
            AND table_name IN ('contributors', 'contributions', 'pull_requests', 'pr_reviewers')
        GROUP BY table_name
    LOOP
        EXECUTE format('ALTER TABLE %I ', t.table_name) || t.changes;
    END LOOP;

    -- The keys had no platform.
    FOR t IN
        SELECT conrelid::regclass AS name, conname, pg_get_constraintdef(oid) AS key
        FROM pg_constraint
        WHERE contype = 'p' AND conrelid IN ('repos'::regclass, 'pr_review_progress'::regclass)
            AND pg_get_constraintdef(oid) NOT LIKE '%platform%'
    LOOP
        EXECUTE format('ALTER TABLE %s DROP CONSTRAINT %I, ADD CONSTRAINT %I %s',
            t.name, t.conname, t.conname, replace(t.key, '(owner', '(platform, owner'));
    END LOOP;

    -- A manifest may list several versions of a package.
    FOR t IN
        SELECT conname FROM pg_constraint
        WHERE contype = 'u' AND conrelid = 'package_manifests'::regclass
    LOOP
        EXECUTE format('ALTER TABLE package_manifests DROP CONSTRAINT %I', t.conname);
    END LOOP;
END $$;
