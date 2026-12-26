ALTER TABLE articles ADD COLUMN opened_at INTEGER;

-- Articles with the same number tell the same story. The number is the ID of one of them.
ALTER TABLE articles ADD COLUMN story_id INTEGER REFERENCES articles (id);
-- Set when I took the article out of a story, so that nothing puts it back.
ALTER TABLE articles ADD COLUMN split_at INTEGER;
UPDATE articles SET story_id = id;
CREATE INDEX articles_by_story ON articles (story_id);
CREATE INDEX articles_by_link ON articles (rtrim(url, '/'));

ALTER TABLE rules ADD COLUMN version INTEGER NOT NULL DEFAULT 1;

CREATE TABLE verdicts (
    article_id INTEGER PRIMARY KEY REFERENCES articles (id),
    score INTEGER NOT NULL CHECK (score BETWEEN 0 AND 100),
    reason TEXT NOT NULL,
    model TEXT NOT NULL,
    rules_version INTEGER NOT NULL,
    ranked_at INTEGER NOT NULL
) STRICT;

CREATE TABLE chat (
    id INTEGER PRIMARY KEY,
    kind TEXT NOT NULL CHECK (kind IN ('user', 'agent', 'tool', 'error')),
    -- What was said, or what the tool answered.
    text TEXT NOT NULL,
    tool TEXT,
    arguments TEXT,
    -- What the tool changed, in words for me, and how to take it back.
    change TEXT,
    undo TEXT,
    undone_at INTEGER,
    created_at INTEGER NOT NULL
) STRICT;
