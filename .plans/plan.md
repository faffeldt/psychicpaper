# Implementation plan

Five phases, each useful on its own.
Phases 1 and 2 need no AI.
Status: phases 1 to 4 and the agent are built, their "done when" needs real use.
Phase 5 is next.

## Decided

- Rust, one binary, one SQLite file, shipped as a container image
- Single user, private network, no login
- Pages rendered on the server, with a little JavaScript for the buttons
- Model configurable per AI action, with one provider for all of them until a second one is needed
- AI runs inside the service, switched off by default, through one client for the OpenAI Responses API
- No Pi Durable: it is made for long multi-step agents, and we need short independent batches

## Shape

```text
sources -> collect -> articles -> daily page
                         ^
                         |  optional, own tables
           score / group / learn / agent
```

The AI part only adds its own data next to the articles.
Without that data, the page falls back to newest first.

## Phase 1: Usable feed

**Goal:** replace visiting six sites by hand.

- Collect on a schedule (default: every 2 hours)
- Retry a failing source after 5 minutes, then double the pause each time, up to once a day
- Daily page: unread articles by day, newest first, filter per source with unread counts
- The daily page works like an inbox: opening an article or marking it as read moves it to the history, with undo
- New articles and a finished ranking show up without a reload, and the latest arrivals are marked as new
- Unread articles retire 7 days after they were collected, into a collapsed section, unless I save them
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

Built:

- Unread articles are scored in batches of 40, based on rules, ratings, and what was opened or saved.
  A change of the rules scores them again, and so does a button or the agent.
- Each score is stored with its reason, model and rules version.
- Daily page: top picks, not ranked yet, worth a look, then collapsed low-ranked articles.
  About one in ten low ones is shown anyway as a check.
- Sort menu for Unread: by rank or age, in both directions, low-ranked articles stay collapsed
- Each article gets up to three topic tags from a fixed list, in the same request as its score.
- Without a model, or while the provider fails, new articles are still listed.

**Done when**

- Scoring beats "newest first" on my rated articles. **Open:** there were no real ratings to test with.
- Turning it off, or a failing provider, leaves phase 1 fully working.

## Phase 4: Stories

**Goal:** one story appears once, with all its sources.

Built:

- Without AI: the same link in several sources
- With AI: different articles about the same event, decided once together with the first score
- All grouped articles are listed, and each one can be split off for good
- New articles about a story that was read already are collapsed

**Done when** repeated stories no longer fill the page, and wrong groups are rare and easy to undo.

## Agent

**Goal:** steer everything by talking to it.

Built: a chat page. The agent finds and rates articles, rewrites the rules, and adds or removes sources.

- It only has these fixed tools, no shell and no files.
- Every change is shown with an undo button.
- It only loads a new address that the reader has seen in the chat, because article text could talk it into others.

## Phase 5: Weekly profile

**Goal:** it learns what I like without me writing rules.

- Once a week, AI rewrites a readable profile from my feedback
- Show what changed, keep every version, allow going back
- My own rules stay separate and always win

**Done when** scores with the learned profile beat scores with my rules alone.

## Open decisions

| Question | Needed by | Leaning |
|---|---|---|
| Accept only known host names, against DNS rebinding? Needs one more setting. | Before it leaves the tailnet | Left out for now |
| Which model for which action? | Any time | Decide with the test set |

[anthropic-feed]: https://raw.githubusercontent.com/Olshansk/rss-feeds/main/feeds/feed_anthropic_news.xml
