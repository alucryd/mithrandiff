-- What the server knows about a posted finding and does not show on the pull request.
ALTER TABLE review_comments ADD COLUMN details JSONB NOT NULL DEFAULT '{}';
