-- Comma-separated technologies a rule is limited to, or empty for any file.
ALTER TABLE rules ADD COLUMN technologies TEXT NOT NULL DEFAULT '';
-- A JSON list, on top of filter.exclude_patterns.
ALTER TABLE repos ADD COLUMN exclude_patterns TEXT NOT NULL DEFAULT '';
-- A JSON object: true or false for each technology an admin set, the rest is detected.
ALTER TABLE repos ADD COLUMN technologies TEXT NOT NULL DEFAULT '';
