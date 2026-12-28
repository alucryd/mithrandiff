-- Checks not known to be finished. The next start closes what a killed server left.
CREATE TABLE IF NOT EXISTS open_checks (
    platform TEXT NOT NULL,
    repository TEXT NOT NULL,
    pr_number INTEGER NOT NULL,
    sha TEXT NOT NULL,
    -- 0 on Forgejo, which has one status per commit.
    check_id BIGINT NOT NULL,
    installation_id BIGINT,
    PRIMARY KEY (platform, repository, sha, check_id)
);
