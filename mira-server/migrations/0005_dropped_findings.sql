-- Findings the review did not post, each with what stopped it.
ALTER TABLE review_runs ADD COLUMN dropped JSONB NOT NULL DEFAULT '[]';
