<img src="assets/favicon.svg" width="96" height="96" alt="">

# psychicpaper

A self-hosted daily news page that learns what I want to read and links to the original articles.

In Doctor Who, [psychic paper](https://en.wikipedia.org/wiki/Psychic_paper) is a blank card
that shows people what the Doctor wants them to see.
This one shows me the news I want to see.

**Status:** collecting, reading, saving and rating work. AI ranking comes next.

## Run it

```sh
docker build -t psychicpaper .
docker run -d --name psychicpaper -p 127.0.0.1:8080:8080 -v psychicpaper:/data -e TZ=Europe/Berlin psychicpaper
```

Or without a container: `cargo run --release`.
Then open <http://localhost:8080>.

There is no login, so keep it on a private network.

## Settings

| Variable | Default | Meaning |
|---|---|---|
| `PSYCHICPAPER_LISTEN` | `127.0.0.1:8080`, in the container `0.0.0.0:8080` | Address and port to listen on |
| `PSYCHICPAPER_DB` | `psychicpaper.db`, in the container `/data/psychicpaper.db` | SQLite file, created on first start |
| `PSYCHICPAPER_INTERVAL_MINUTES` | `120` | Time between two checks of a source, a change applies after its next check |
| `TZ` | system time zone, in the container UTC | Decides where a day starts |

`GET /health` answers 200 while the database works.

## Develop

```sh
cargo test
cargo clippy --all-targets
cargo fmt --check
```

## Documents

- [VISION.md](VISION.md): what we are building and why
- [.plans/plan.md](.plans/plan.md): implementation phases, status and open decisions
- [.plans/pitfalls.md](.plans/pitfalls.md): learnings from ten similar projects
