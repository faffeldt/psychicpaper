CREATE TABLE sources (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    url TEXT NOT NULL UNIQUE,
    failures INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    last_success_at INTEGER,
    next_fetch_at INTEGER NOT NULL DEFAULT 0,
    removed_at INTEGER
) STRICT;

CREATE TABLE articles (
    id INTEGER PRIMARY KEY,
    source_id INTEGER NOT NULL REFERENCES sources (id),
    external_id TEXT NOT NULL,
    url TEXT NOT NULL,
    title TEXT NOT NULL,
    teaser TEXT,
    published_at INTEGER NOT NULL,
    collected_at INTEGER NOT NULL,
    read_at INTEGER,
    saved_at INTEGER,
    UNIQUE (source_id, external_id)
) STRICT;

INSERT INTO sources (name, url) VALUES
    ('AWS News Blog', 'https://aws.amazon.com/blogs/aws/feed/'),
    ('AWS What''s New', 'https://aws.amazon.com/about-aws/whats-new/recent/feed/'),
    ('Hacker News', 'https://news.ycombinator.com/rss'),
    ('Golem', 'https://rss.golem.de/rss.php?feed=ATOM1.0'),
    ('OpenAI', 'https://openai.com/news/rss.xml'),
    ('Anthropic', 'https://raw.githubusercontent.com/Olshansk/rss-feeds/main/feeds/feed_anthropic_news.xml');
