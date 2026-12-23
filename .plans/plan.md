# Implementation plan

Five phases, each useful on its own.
Phases 1 and 2 need no AI.
Status: phases 1 and 2 are built, their "done when" needs a few days of real use.
Phase 3 is next, it waits for the ratings.

## Decided

- Rust, one binary, one SQLite file, shipped as a container image
- Single user, private network, no login
- Pages rendered on the server, with a little JavaScript for the buttons
- Provider and model configurable per AI action
- No Pi Durable: it is made for long multi-step agents, and we need short independent batches

## Shape

```text
sources -> collect -> articles -> daily page
                         ^
                         |  optional, own tables
              score / cluster / learn
```

The AI part only adds its own data next to the articles.
Without that data, the page falls back to newest first.

## Phase 1: Usable feed

**Goal:** replace visiting six sites by hand.

- Collect on a schedule (default: every 2 hours)
- Retry a failing source after 5 minutes, then double the pause each time, up to once a day
- Daily page: unread articles by day, newest first, filter per source with unread counts
- Mark as read (one, or all shown), undo, history
- Save, and a saved page
- Sources page: add, remove, see errors
- Container image, health check, clean shutdown, settings through environment variables

**Done when**

- All six sources collect for a few days without help.
- Reading and saving works on desktop and phone.
- A restart loses nothing, and one broken source does not affect the others.

**Known limit:** the feed-rs library rejects a whole Atom feed when one entry has an empty title or summary.
The source then shows up as failing. None of the six sources does this today.

**Sources**

| Source | Feed |
|---|---|
| AWS News Blog | <https://aws.amazon.com/blogs/aws/feed/> |
| AWS What's New | <https://aws.amazon.com/about-aws/whats-new/recent/feed/> |
| Hacker News | <https://news.ycombinator.com/rss> |
| Golem | <https://rss.golem.de/rss.php?feed=ATOM1.0> |
| OpenAI | <https://openai.com/news/rss.xml> |
| Anthropic (community) | [feed_anthropic_news.xml][anthropic-feed] |

## Phase 2: Feedback

**Goal:** collect real examples before choosing any AI.

- Three buttons: interested, right topic but weak article, not interested
- Optional short note
- A page for my own rules, starting with the likes and dislikes from the [vision](../VISION.md)

**Done when** about 100 articles are rated.
They become the test set for phase 3.

## Phase 3: Scoring

**Goal:** the best articles come first.

- Research the OpenAI decision API and Jev
- Compare candidates on my rated articles: agreement, cost, speed, effort to run
- Settings per action, for example:

  ```toml
  [ai.scoring]
  provider = "claude"
  model = "haiku"

  [ai.profile]
  provider = "codex"
  model = "..."
  ```

- Score in batches after each collection, and store provider, model and profile version with each score
- Daily page: top picks, then by topic, then collapsed low-ranked articles with a few mixed in as a check

**Only the score is required, reason and topic are optional.**
Decision models return a judgement rather than text, so they could not supply a written reason.

**Done when**

- Scoring beats "newest first" on my rated articles.
- Turning it off, or a failing provider, leaves phase 1 fully working.

## Phase 4: Clustering

**Goal:** one story appears once, with all its sources.

- First without AI: same link in several sources, such as Hacker News linking to an OpenAI post
- Then with AI: different articles about the same event
- Always show which articles were grouped, and allow splitting them

**Done when** repeated stories no longer fill the page, and wrong groups are rare and easy to undo.

## Phase 5: Weekly profile

**Goal:** it learns what I like without me writing rules.

- Once a week, AI rewrites a readable profile from my feedback
- Show what changed, keep every version, allow going back
- My own rules stay separate and always win

**Done when** scores with the learned profile beat scores with my rules alone.

## Open decisions

| Question | Needed by | Leaning |
|---|---|---|
| Accept only known host names, against DNS rebinding? Needs one more setting. | Any time | Decide with Felix |
| Does AI run inside the service or as a second container? | Phase 3 | Inside, switched off by default |
| How do the Claude and Codex programs get into the container? | Phase 3 | A second, larger image variant |
| Which provider for which action? | Phase 3 to 5 | Decide with the test set |

[anthropic-feed]: https://raw.githubusercontent.com/Olshansk/rss-feeds/main/feeds/feed_anthropic_news.xml
