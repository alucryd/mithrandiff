-- `fixed`, `dismissed`, or empty while it is open.
ALTER TABLE analysis_findings ADD COLUMN closed TEXT NOT NULL DEFAULT '';
-- Why, if somebody said.
ALTER TABLE analysis_findings ADD COLUMN reason TEXT NOT NULL DEFAULT '';
