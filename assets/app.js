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

/** Marking a story as read includes the same story from other sources. */
function wholeStory(article) {
  return [article, ...article.querySelectorAll("[data-id]")];
}

function isShown(article) {
  return !article.closest("details:not([open])");
}

async function split(id) {
  const response = await fetch(`/articles/${id}/split`, { method: "POST" });
  if (response.status !== 204) throw new Error(`Splitting answered ${response.status}`);
  location.reload();
}

/** Shows the answer of the agent as soon as it is there. */
async function followAgent() {
  let log = document.querySelector("#log");
  while (log?.dataset.busy === "true") {
    await new Promise((resolve) => setTimeout(resolve, 1000));
    try {
      const response = await fetch("/agent");
      const page = new DOMParser().parseFromString(await response.text(), "text/html");
      const next = page.querySelector("#log");
      if (!next || next.innerHTML === log.innerHTML) continue;
      log.replaceWith(next);
      log = next;
      document.querySelector("#latest").scrollIntoView({ block: "nearest" });
    } catch (error) {
      console.error(error);
    }
  }
  document.querySelector("#send")?.removeAttribute("disabled");
}

async function markAll(button, undo) {
  if (undo) {
    await mark(undoable, "read", false);
    undoable = [];
  } else {
    const unread = [...document.querySelectorAll('[data-id][data-read="false"]')].filter(isShown);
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

/**
 * Runs actions one after the other, so each one starts from the result of the one before.
 * What a click means is decided before that, so an impatient second click repeats the first instead of undoing it.
 */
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
    const value = article.dataset[field] === "false";
    attempt(() => mark(field === "read" ? wholeStory(article) : [article], field, value));
  } else if (button?.dataset.split !== undefined) {
    attempt(() => split(button.closest("[data-id]").dataset.id));
  } else if (button?.dataset.rate) {
    const rating = article.dataset.rating === button.dataset.rate ? "" : button.dataset.rate;
    attempt(() => rate(article, rating));
  } else if (button?.dataset.markAll !== undefined) {
    const undo = undoable.length > 0;
    attempt(() => markAll(button, undo));
  }
});

// What I open teaches the ranking what I like. A middle click only sends "auxclick".
for (const type of ["click", "auxclick"]) {
  document.addEventListener(type, (event) => {
    const article = event.target.closest("a[target]")?.closest("[data-id]");
    if (article && event.button !== 2) change([article], { opened: true }).catch(console.error);
  });
}

// On a phone, the return key is the only way to start a new line.
document.addEventListener("keydown", (event) => {
  const isSend = event.key === "Enter" && !event.shiftKey && !event.isComposing;
  if (!isSend || event.target.id !== "new-message" || !matchMedia("(pointer: fine)").matches) return;
  event.preventDefault();
  if (!document.querySelector("#send").disabled) event.target.form.requestSubmit();
});

/** The closest article before or after the focused element, or after the place that "Show more" jumped to. */
function neighbour(direction) {
  const focused = document.activeElement;
  const start = focused === document.body ? (document.querySelector(":target") ?? focused) : focused;
  const from = start.closest("article") ?? start;
  const articles = [...document.querySelectorAll("article")].filter(isShown);
  return direction === "next"
    ? articles.find((article) => from.compareDocumentPosition(article) & Node.DOCUMENT_POSITION_FOLLOWING)
    : articles.findLast((article) => from.compareDocumentPosition(article) & Node.DOCUMENT_POSITION_PRECEDING);
}

/** Focuses the title link, so that Enter opens the article without any code. */
function focusArticle(article) {
  article?.querySelector("h3 a").focus({ preventScroll: true });
  article?.scrollIntoView({ block: "nearest" });
  return article;
}

function openFilter(direction) {
  const filter = document.querySelector(".filters [aria-current]")?.[`${direction}ElementSibling`];
  filter?.click();
  return filter;
}

const moves = {
  ArrowDown: () => focusArticle(neighbour("next")),
  ArrowUp: () => focusArticle(neighbour("previous")),
  ArrowRight: () => openFilter("next"),
  ArrowLeft: () => openFilter("previous"),
};
moves.j = moves.ArrowDown;
moves.k = moves.ArrowUp;
moves.l = moves.ArrowRight;
moves.h = moves.ArrowLeft;

document.addEventListener("keydown", (event) => {
  if (event.ctrlKey || event.altKey || event.metaKey || event.shiftKey) return;
  if (event.target.closest("input, textarea")) return;
  // Without anywhere to move, the arrow keys still scroll the page.
  if (moves[event.key]?.()) event.preventDefault();
});

followAgent();

document.addEventListener("change", (event) => {
  const article = event.target.closest("[data-note]")?.closest("article");
  if (article) attempt(() => rate(article, article.dataset.rating));
});

// Leaving the field stores a note, and leaving the page has to do the same.
addEventListener("pagehide", () => document.activeElement?.blur());
