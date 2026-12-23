CREATE TABLE feedback (
    article_id INTEGER PRIMARY KEY REFERENCES articles (id),
    rating TEXT NOT NULL CHECK (rating IN ('interested', 'weak_article', 'not_interested')),
    note TEXT,
    rated_at INTEGER NOT NULL
) STRICT;

CREATE TABLE rules (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    text TEXT NOT NULL
) STRICT;

INSERT INTO rules (id, text) VALUES (1, 'Likes: tech, IT, AI and science news.
Dislikes: general news such as politics, finance and local news.');
