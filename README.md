<div align="center">

<img src="assets/favicon.svg" width="96" height="96" alt="">

# psychicpaper

**A self-hosted news page that learns what you want to read.**

It collects your RSS and Atom feeds, lets AI sort them by your taste, and links to the original articles.
One container, one SQLite file, works without AI too.

[![Release](https://img.shields.io/github/v/release/faffeldt/psychicpaper?color=a855f7)](https://github.com/faffeldt/psychicpaper/releases)
[![License: MIT](https://img.shields.io/badge/license-MIT-f472b6)](LICENSE)

[Try it](#try-it) · [Host it](#host-it) · [Switch on the AI](#switch-on-the-ai) · [Settings](#settings)

<a href="docs/demo.mp4"><img src="docs/demo.gif" width="960"
  alt="Demo: rating and dragging articles on the board, then telling the agent what to rank higher"></a>

<sub>Made-up articles, really ranked by AI. Waiting times are cut. Click for the sharper video.</sub>

</div>

> [!WARNING]
> **Heavily vibecoded, for my personal use.**
> AI agents wrote most of this. Use it at your own risk.
> Do not expect maintenance, support, or answers to issues and pull requests.
> If you like it, fork it and make it yours.
>
> The page has **no login**. Keep it on a private network, never on the public internet.

## What it does

- **Ranks:** AI scores each article by your rules and ratings, and says why.
  Low ones are collapsed, never hidden.
- **Groups:** the same story from several sources becomes one card.
- **Listens:** tell the agent "less about cloud regions" or "add simonwillison.net".
  Changes to rules, ratings and sources can be undone.
- **Stays finishable:** unread articles retire after 7 days into a collapsed section. Saved ones stay.
  One board with Unread, To rate and Rated. Mark, save, comment, or undo.
- **Fits your hands:** drag and drop, keyboard, phone, light and dark theme.
- **Links, not content:** a click opens the original article.

In Doctor Who, [psychic paper](https://en.wikipedia.org/wiki/Psychic_paper) is a blank card
that shows people what the Doctor wants them to see.
This one shows you the news you want to see.

## Try it

You need a current [Rust](https://rustup.rs) and a C compiler:

```sh
git clone https://github.com/faffeldt/psychicpaper.git
cd psychicpaper
cargo run --release
```

Open <http://localhost:8080>. It starts with six tech feeds, change them under "Sources".
Ranking and the agent stay off until you [switch on the AI](#switch-on-the-ai).

| Key | Action on the board |
|---|---|
| `↑` `↓` or `k` `j` | Previous or next article |
| `←` `→` or `h` `l` | Previous or next column |
| `Enter` | Open the article |
| `1` `2` `3` | Interested, right topic but weak article, not interested |

## Host it

There is no public image, so build your own. Clone the repository on the server and start it:

```sh
docker compose up -d --build
```

It only listens on the server itself. In a tailnet, this gives it an address with HTTPS:

```sh
tailscale serve --bg 8080
```

Open that address, go to "Agent" and sign in to ChatGPT. To run it without AI, remove the two models.

- **Update:** `git pull && docker compose up -d --build`
- **Back up:** everything is in `/data`. The database contains your ChatGPT login, so keep backups private.
  Stop the container before you copy the file.
- **Own user or folder:** any user ID works, as long as it can write to `/data`.

## Switch on the AI

Ranking and the agent are separate, choosing a model switches each one on.
Any provider that speaks the OpenAI Responses API should work, tested is only OpenAI.

```sh
export PSYCHICPAPER_AI_RANKING_MODEL=gpt-6-luna
export PSYCHICPAPER_AI_CHAT_MODEL=gpt-6.2-sol
```

By default it runs on your ChatGPT plan: open "Agent" and sign in.
OpenAI sends the browser back to `127.0.0.1`, which only works when the service runs on the same computer.
Otherwise the browser shows an error, and you paste the address of that page into psychicpaper.

For an API key instead, set `PSYCHICPAPER_AI_KEY`.

A login in [pi](https://pi.dev) works as well, which is handy for development.
Run `/login openai` in pi once, then set this:

```sh
export PSYCHICPAPER_AI_KEY_COMMAND='pi auth print-bearer-token --provider openai --min-expiry 5m'
```

The container image does not include pi.

- **Ranking** scores unread articles until they retire, based on your rules, your ratings, and what you opened or saved.
  New ratings count for articles ranked after them. "Rank again" on the daily page, or asking the agent,
  applies them to all unread ones. Cancel keeps the old score of those that are not done yet.
  Unread can be sorted by rank or age, in both directions. Low ones are collapsed, never hidden. About one in ten of them is shown anyway, to check the ranking.
  Each article also gets up to three topic tags from a fixed list.
- **The agent** changes rules, ratings and sources, starts a new ranking when you ask for it, and explains scores.
  Every change of these is listed in the chat and can be undone.
- **What leaves your server:** rules, ratings with notes, chat messages, the names and hosts of your sources,
  and titles and teasers of articles. Never the full address of a source, unless you write it in the chat.

## Settings

| Variable | Default | Meaning |
|---|---|---|
| `PSYCHICPAPER_LISTEN` | `127.0.0.1:8080`, in the container `0.0.0.0:8080` | Address and port to listen on |
| `PSYCHICPAPER_DB` | `psychicpaper.db`, in the container `/data/psychicpaper.db` | SQLite file, created on first start |
| `PSYCHICPAPER_INTERVAL_MINUTES` | `120` | Time between two checks of a source, a change applies after its next check. A button on the daily page checks all of them right away |
| `PSYCHICPAPER_AI_RANKING_MODEL` | none | Model that scores, tags and groups articles, ranking is off without it |
| `PSYCHICPAPER_AI_CHAT_MODEL` | none | Model for the agent, the agent is off without it |
| `PSYCHICPAPER_AI_KEY` | none, uses the ChatGPT login for OpenAI | Key for the AI provider |
| `PSYCHICPAPER_AI_KEY_COMMAND` | none | Shell command that prints the key, runs before every request |
| `PSYCHICPAPER_AI_URL` | `https://api.openai.com/v1` | Address of the AI provider |
| `TZ` | system time zone, in the container UTC | Decides where a day starts |

`GET /health` answers 200 while the database works.

## Develop

```sh
cargo test
cargo clippy --all-targets
cargo fmt --check
```

Release: every push to `main` that changes the image publishes a new version, Git tags hold the version number.
A `feat:` commit raises the minor version, everything else the patch version.
A breaking change (`feat!:`) raises the major version, but only the minor version before 1.0.
GitHub tests it and publishes the image, which is private.

## Documents

- [VISION.md](VISION.md): what this is for, and what it will not do
- [.plans/plan.md](.plans/plan.md): implementation phases, status and open decisions
- [.plans/pitfalls.md](.plans/pitfalls.md): learnings from ten similar projects

## License

[MIT](LICENSE)
