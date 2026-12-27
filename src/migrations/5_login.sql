-- At most one row: the ChatGPT login that pays for the AI.
CREATE TABLE login (
    id INTEGER PRIMARY KEY CHECK (id = 1),
    -- Tells OpenAI which installation this is.
    host_id TEXT NOT NULL,
    -- Issued at the first sign-in and used again for all later ones.
    client_id TEXT,
    -- Empty while signed out.
    access TEXT,
    refresh TEXT,
    expires_at INTEGER
) STRICT;
