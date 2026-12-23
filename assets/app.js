"use strict";

let undoable = [];
let lastAction = Promise.resolve();

async function change(articles, fields) {
  const response = await fetch("/articles", {
    method: "PATCH",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ ids: articles.map((article) => Number(article.dataset.id)), ...fields }),
    keepalive: true,
  });
  if (response.status !== 204) throw new Error(`PATCH /articles answered ${response.status}`);
}

async function mark(articles, field, value) {
  await change(articles, { [field]: value });
  for (const article of articles) {
    if (article.dataset[field] === String(value)) continue;
    article.dataset[field] = value;
    if (field === "read") countUnread(article.dataset.source, value ? -1 : 1);
  }
}

function countUnread(source, difference) {
  for (const count of document.querySelectorAll("[data-unread]")) {
    if (["", source].includes(count.dataset.unread)) count.textContent = Number(count.textContent) + difference;
  }
}

async function markAll(button) {
  if (undoable.length) {
    await mark(undoable, "read", false);
    undoable = [];
  } else {
    const unread = [...document.querySelectorAll('article[data-read="false"]')];
    if (!unread.length) return "Everything shown is already read.";
    await mark(unread, "read", true);
    undoable = unread;
  }
  button.dataset.markAll = undoable.length ? "done" : "";
}

async function rate(article, rating) {
  const note = article.querySelector("[data-note]").value.trim() || null;
  await change([article], { feedback: rating ? { rating, note } : null });
  article.dataset.rating = rating;
  for (const button of article.querySelectorAll("[data-rate]")) {
    button.setAttribute("aria-pressed", button.dataset.rate === rating);
  }
}

/** Runs actions one after the other, so each one starts from the result of the one before. */
function attempt(action) {
  const message = document.querySelector("#message");
  message.textContent = "";
  lastAction = lastAction.then(async () => {
    try {
      const hint = await action();
      if (hint) message.textContent = hint;
    } catch (error) {
      console.error(error);
      message.textContent = "That change was not saved. Check the connection and try again.";
    }
  });
}

document.addEventListener("click", (event) => {
  const button = event.target.closest("button");
  const article = button?.closest("article");
  if (button?.dataset.mark) {
    const field = button.dataset.mark;
    attempt(() => mark([article], field, article.dataset[field] === "false"));
  } else if (button?.dataset.rate) {
    const { rate: rating } = button.dataset;
    attempt(() => rate(article, article.dataset.rating === rating ? "" : rating));
  } else if (button?.dataset.markAll !== undefined) {
    attempt(() => markAll(button));
  }
});

document.addEventListener("change", (event) => {
  const article = event.target.closest("[data-note]")?.closest("article");
  if (article) attempt(() => rate(article, article.dataset.rating));
});

// Leaving the field stores a note, and leaving the page has to do the same.
addEventListener("pagehide", () => document.activeElement?.blur());
