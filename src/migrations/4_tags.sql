-- Topics from the fixed list, separated by commas.
ALTER TABLE verdicts ADD COLUMN tags TEXT NOT NULL DEFAULT '';
-- Makes the unread articles due for ranking again, which tags them.
UPDATE rules SET version = version + 1;
