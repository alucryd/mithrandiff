-- Files the last run could not index. The next one tries them again.
ALTER TABLE index_runs ADD COLUMN missing TEXT[] NOT NULL DEFAULT '{}';
