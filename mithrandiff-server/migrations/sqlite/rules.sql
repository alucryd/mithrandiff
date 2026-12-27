-- "Continue flagging issues in this
-- category" tells the model nothing, so only those that somebody approved are kept.
INSERT INTO rules (id, owner, repo, content, state, source, category, path_pattern, sample_count,
    created_by, created_at, updated_at)
SELECT id, owner, repo, rule_text,
    CASE WHEN status='pending' THEN 'suggested' WHEN status='approved' AND active=1 THEN 'active'
    ELSE 'off' END,
    source_signal, category, path_pattern, sample_count, created_by, created_at, updated_at
FROM learned_rules WHERE source_signal<>'accept_pattern' OR status='approved';

INSERT INTO rules (owner, repo, title, content, state, created_at, updated_at)
SELECT '', '', title, content, CASE WHEN enabled THEN 'active' ELSE 'off' END,
    coalesce(created_at, 0), coalesce(updated_at, 0)
FROM global_rules ORDER BY updated_at, id;
INSERT INTO rules (owner, repo, title, content, state, created_at, updated_at)
SELECT owner, repo, title, content, 'active', created_at, updated_at
FROM review_context ORDER BY updated_at, id;
