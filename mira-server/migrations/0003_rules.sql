-- One list for the rules of all repositories (without an owner), of one repository,
-- and those suggested from feedback. The tables it replaces stay as they are.
CREATE TABLE rules (
    id SERIAL PRIMARY KEY,
    owner TEXT NOT NULL,
    repo TEXT NOT NULL,
    title TEXT NOT NULL DEFAULT '',
    content TEXT NOT NULL DEFAULT '',
    -- What the model reads.
    text TEXT NOT NULL GENERATED ALWAYS AS (
        CASE WHEN title='' THEN content WHEN content='' THEN title
        ELSE title || ': ' || content END
    ) STORED,
    -- suggested, active or off
    state TEXT NOT NULL DEFAULT 'suggested',
    -- manual if a person wrote it
    source TEXT NOT NULL DEFAULT 'manual',
    category TEXT NOT NULL DEFAULT '',
    path_pattern TEXT NOT NULL DEFAULT '',
    sample_count INTEGER NOT NULL DEFAULT 0,
    created_by TEXT NOT NULL DEFAULT '',
    created_at DOUBLE PRECISION NOT NULL DEFAULT 0,
    updated_at DOUBLE PRECISION NOT NULL DEFAULT 0
);
CREATE INDEX idx_rules_repo ON rules (owner, repo);

-- Learnings keep their IDs, which MCP clients may know. "Continue flagging issues in this
-- category" tells the model nothing, so only those that somebody approved are kept.
INSERT INTO rules (id, owner, repo, content, state, source, category, path_pattern, sample_count,
    created_by, created_at, updated_at)
SELECT id, owner, repo, rule_text,
    CASE WHEN status='pending' THEN 'suggested' WHEN status='approved' AND active=1 THEN 'active'
    ELSE 'off' END,
    source_signal, category, path_pattern, sample_count, created_by, created_at, updated_at
FROM learned_rules WHERE source_signal<>'accept_pattern' OR status='approved';
SELECT setval(pg_get_serial_sequence('rules', 'id'), coalesce(max(id), 0) + 1, false) FROM rules;

INSERT INTO rules (owner, repo, title, content, state, created_at, updated_at)
SELECT '', '', title, content, CASE WHEN enabled THEN 'active' ELSE 'off' END,
    coalesce(extract(epoch FROM created_at), 0), coalesce(extract(epoch FROM updated_at), 0)
FROM global_rules ORDER BY updated_at, id;
INSERT INTO rules (owner, repo, title, content, state, created_at, updated_at)
SELECT owner, repo, title, content, 'active', created_at, updated_at
FROM review_context ORDER BY updated_at, id;
