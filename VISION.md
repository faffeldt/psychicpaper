# psychicpaper vision

One calm page per day with the news that matters to me.
It runs on my own server, learns what I like, and always sends me to the original article.

## The problem

- Good sources publish far more than I want to read.
- Existing readers either show everything, or hide things without letting me correct them.
- No open source project we reviewed fits: each one lacks features, does too much, or is hard to steer.

## What it does

1. Collects articles from my sources every few hours, also overnight.
2. Shows them on one page that works well on desktop and phone.
3. Opens the original article when I click a title.
4. Lets me mark articles as read, and save them for later or forever.
5. Lets me steer it: interested, right topic but weak article, not interested.
6. Ranks and groups the articles with AI, and lets me steer it all by talking to an agent.
7. Later: writes a profile of what I like.

## Principles

- **AI is an extension.**
  Collecting, reading and saving work fully without it, and keep working when it fails.
- **Nothing disappears silently.**
  Low-ranked articles, and those unread for a week, are collapsed, never hidden or deleted.
- **I stay in control.**
  My written rules always win over what the AI has learned.
  Every learned change is visible and can be undone.
- **Any AI, per action.**
  Scoring, the agent and the weekly profile each choose their own model.
  Subscriptions (Claude, Codex) come first, API keys stay possible.
- **Simple to host.**
  One container, one SQLite file, a handful of settings.
- **Links, not content.**
  Title, source, time and a short teaser are enough.

## Interests to start with

- **Likes:** tech, IT, AI and science news.
- **Dislikes:** general news such as politics, finance and local news.

## Not planned

- Reading full articles inside the app
- Multiple users, login, or access from the public internet
- Native mobile apps
- Translations, podcasts, text-to-speech, social features
- Deployment, which is handled separately

## It works when

- I open it daily and can finish the page.
- I rarely find something important only by digging through the collapsed articles.
- Turning AI off costs me the ranking, and nothing else.
