-- Analyses of a repository's existing code. `id` is the start in milliseconds.
CREATE TABLE analyses (
    owner TEXT NOT NULL,
    repo TEXT NOT NULL,
    id BIGINT NOT NULL,
    folder TEXT NOT NULL,
    sha TEXT NOT NULL DEFAULT '',
    -- running, completed, failed, cancelled or interrupted
    status TEXT NOT NULL,
    error TEXT NOT NULL DEFAULT '',
    files BIGINT NOT NULL DEFAULT 0,
    done BIGINT NOT NULL DEFAULT 0,
    too_large BIGINT NOT NULL DEFAULT 0,
    tokens BIGINT NOT NULL DEFAULT 0,
    created_by TEXT NOT NULL,
    finished_at BIGINT,
    PRIMARY KEY (owner, repo, id)
);
CREATE TABLE analysis_findings (
    owner TEXT NOT NULL,
    repo TEXT NOT NULL,
    analysis BIGINT NOT NULL,
    number BIGINT NOT NULL,
    -- JSON
    finding TEXT NOT NULL,
    -- Its address, `opening` while GitHub has not confirmed it, or empty.
    issue TEXT NOT NULL DEFAULT '',
    PRIMARY KEY (owner, repo, analysis, number)
);
