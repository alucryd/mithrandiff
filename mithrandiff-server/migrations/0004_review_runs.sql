-- How each review went, also those that posted nothing.
CREATE TABLE review_runs (
    id SERIAL PRIMARY KEY,
    owner TEXT NOT NULL,
    repo TEXT NOT NULL,
    pr_number INTEGER NOT NULL,
    -- Its row in review_events, if it got that far.
    review_id INTEGER,
    -- completed, incomplete, skipped, stale, cancelled or failed
    status TEXT NOT NULL,
    error TEXT NOT NULL DEFAULT '',
    steps JSONB NOT NULL DEFAULT '[]',
    duration_ms INTEGER NOT NULL DEFAULT 0,
    created_at DOUBLE PRECISION NOT NULL DEFAULT 0
);
CREATE INDEX idx_review_runs_pr ON review_runs (owner, repo, pr_number);
