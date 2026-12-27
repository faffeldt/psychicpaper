# Pitfalls and learnings

Collected from the docs, source code and issues of ten open source projects.
We did not run any of them.
"Code" means we read it in the source, a number links to the issue.

## Collecting

| Pitfall | Seen in | Our rule |
|---|---|---|
| Weak IDs drop articles, one feed kept 31 of 193. | MrRSS [#1276], rabbithole [#87] | Use the feed's ID, else the link. |
| ID from link + title: an edited title becomes a second article. | feed-rs (code) | Link only, as Hacker News sends no IDs. |
| Same title in another feed is dropped as a duplicate. | newscope (code) | IDs per feed, never compare titles. |
| Deleted articles can return as new. | newscope (code) | Never delete rows. Miniflux remembers deleted IDs instead. |
| Dead feeds slow every refresh, 141 s with 4 of 41 dead. | MrRSS [#1277] | Short timeout, longer pause per failure. |
| Pauses were calculated, but never used. | newscope [#45] | Test that a failing feed is really skipped. |
| Relative links break. | Newsku [#28] | Resolve against the feed address, accept only http(s). |
| Private feed addresses end up in logs. | Edition [#9], rabbithole [#88] | Log the feed name, never the address. |

**From our own feed check**

- OpenAI's feed lists 1,490 articles, so skip anything older than 14 days.
- Golem's RSS feed is ISO-8859-1, so use its Atom feed (UTF-8).
- Hacker News sends "Comments" as its only teaser, so drop teasers without content.
- Anthropic has no official feed that we could find. The community feed can break without notice.

**From building the collector**

- Turning feed HTML into a tree is dangerous: a 48 KB teaser used up gigabytes and crashed the service on every start.
  Cut the text first, then read it tag by tag.
- Doubling the normal interval after a failure is too slow: starting without network cost 4 hours of news.
- feed-rs rejects a whole Atom feed when one entry has an empty title or summary.
- feed-rs unescapes Atom titles twice, so a title that mentions `<dialog>` looks like it contains markup.
- reqwest sends the feed address as `Referer` when it is redirected, which can pass a secret on. We switched that off.

## Storage and hosting

| Pitfall | Seen in | Our rule |
|---|---|---|
| Parallel writes lock SQLite, 11,714 errors in 5 days. | MrRSS [#1277] | One writer, lock at transaction start. |
| Docker setups fail for users. | zenfeed [#5], [#9 (z)], [#13], Syntopica [#6] | One container, no database server. |
| Time zones break in containers. | zenfeed [#14], Miniflux [#3673] | Ship time zone data inside the binary. |
| Settings exist, but do nothing. | newscope [#46] | Few settings, each one tested. |
| An open port exposed API keys. | zenfeed [#43] | Listen on localhost by default. Never show secrets in the UI. |

## Daily use

| Pitfall | Seen in | Our rule |
|---|---|---|
| Saved articles vanish from "Saved" once read. | Edition [#17] | Read and saved are independent. |
| Articles marked read by accident are hard to find. | zenfeed [#12] | Undo in place, plus a history page. |
| No "mark all as read". | feeds.fun [#479] | Per source, and only for articles that were on screen. |
| No built-in schedule, so nothing is collected overnight. | rabbithole [#35] | The service has its own scheduler. |
| Features pile up: speech, translation, social. | MrRSS, Edition | Check ideas against "Not planned" in VISION.md. |

## AI

| Pitfall | Seen in | Our rule |
|---|---|---|
| A failed AI call means the article is never rated. | newscope [#48] | No verdict means still waiting. Try again next run. |
| Scores land on the wrong article. | rabbithole [#89] | Reject answers with missing, double or unknown IDs. |
| Dropped articles make mistakes invisible. | Newsku [#13 (n)] | Collapse them, and mix a few into the page. |
| Topic names multiply or turn to gibberish. | Edition [#25], feeds.fun [#507] | Fixed list, I approve additions. |
| Built for one provider, then rebuilt. | Edition [#8] | Provider and model per action from the start. |
| A hard-coded default model is shut down. | newscope [#57] | Model names live in settings only. |
| Two clients for nearly the same API. | rabbithole [#2] | One OpenAI-compatible client covers most HTTP providers. |
| Articles were sorted into topics before any existed. | Edition [#7] | Steps check their inputs and can be repeated. |
| Article text can contain instructions to the AI. | general risk | All tools off, check the shape of the answer. |

**From our own test** (one batch of 40 articles, made-up profile)

- Haiku, Sonnet, Opus and Codex all returned every article exactly once.
- The other three made the same pick/skip decision as Opus for 36 to 39 of 40 articles.
- All four invented 22 to 27 topic names each, which supports a fixed list.

## Learning from feedback

- **Learning too little:** rabbithole only uses the last 5 likes and 5 dislikes.
- **Learning well:** newscope and news-reader let the AI rewrite a readable profile from feedback.
- **Risk:** a rewritten profile can drift, so keep versions and never touch my own rules.
- **Best button idea:** news-reader's "right topic, weak article". Like/dislike alone cannot express it.
- **Traceability:** rabbithole stores which model and profile produced each score. We should too.

## Subscriptions instead of API keys

- `claude -p` [counts against the plan][claude-plan] today. A planned billing change is paused, not cancelled.
- `claude -p` uses `ANTHROPIC_API_KEY` whenever it is set, so remove it from that process.
- `claude --bare` ignores the subscription login, so we cannot use it.
- `claude setup-token` creates a [one-year token][claude-auth], which suits a container.
- OpenAI [recommends API keys][codex-auth] for automation and treats ChatGPT login as an advanced option.
- Codex rewrites its login file, so it needs its own writable copy. Never share it between machines.
- `pi auth print-bearer-token --provider openai` prints a token for the normal OpenAI API and renews it when needed.
  With such a token, the API only accepts streamed requests with a list as input.
- ["Sign in with ChatGPT"][siwc] needs no approval for open-source and self-hosted apps, and is what we use.
  It only redirects to `http://127.0.0.1`, any port works. There is no device code, so a server needs the pasted address.
- Every refresh replaces the refresh token. Losing one answer, or using a token twice, ends the login.

[#1276]: https://github.com/DevXDojo/MrRSS/issues/1276
[#1277]: https://github.com/DevXDojo/MrRSS/issues/1277
[#87]: https://github.com/DanielBlei/rabbithole/issues/87
[#88]: https://github.com/DanielBlei/rabbithole/issues/88
[#89]: https://github.com/DanielBlei/rabbithole/issues/89
[#35]: https://github.com/DanielBlei/rabbithole/issues/35
[#2]: https://github.com/DanielBlei/rabbithole/issues/2
[#45]: https://github.com/umputun/newscope/issues/45
[#46]: https://github.com/umputun/newscope/issues/46
[#48]: https://github.com/umputun/newscope/issues/48
[#57]: https://github.com/umputun/newscope/issues/57
[#28]: https://github.com/lamarios/newsku/issues/28
[#13 (n)]: https://github.com/lamarios/newsku/issues/13
[#7]: https://github.com/obra/edition/issues/7
[#8]: https://github.com/obra/edition/issues/8
[#9]: https://github.com/obra/edition/issues/9
[#17]: https://github.com/obra/edition/issues/17
[#25]: https://github.com/obra/edition/issues/25
[#5]: https://github.com/glidea/zenfeed/issues/5
[#9 (z)]: https://github.com/glidea/zenfeed/issues/9
[#12]: https://github.com/glidea/zenfeed/issues/12
[#13]: https://github.com/glidea/zenfeed/issues/13
[#14]: https://github.com/glidea/zenfeed/issues/14
[#43]: https://github.com/glidea/zenfeed/issues/43
[#6]: https://github.com/ZanebonoAlter/Syntopica/issues/6
[#3673]: https://github.com/miniflux/v2/issues/3673
[#479]: https://github.com/Tiendil/feeds.fun/issues/479
[#507]: https://github.com/Tiendil/feeds.fun/issues/507
[claude-plan]: https://support.claude.com/en/articles/15036540-use-the-claude-agent-sdk-with-your-claude-plan
[claude-auth]: https://code.claude.com/docs/en/authentication
[siwc]: https://developers.openai.com/siwc/token-sharing-open-source
[codex-auth]: https://learn.chatgpt.com/docs/auth/ci-cd-auth.md
