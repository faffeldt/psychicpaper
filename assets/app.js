"use strict";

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
  for (const count of document.querySelectorAll("[data-count]")) {
    count.textContent = count.closest("details").querySelectorAll('article[data-read="false"]').length;
  }
  if (field === "read") countCards();
}

/** Unread and History are separate lists, so an article leaves the one it is in. */
async function move(articles, read) {
  const moved = articles.filter((article) => article.dataset.read !== String(read));
  await mark(moved, "read", read);
  if (!moved.length || moved.some(isShown)) return;
  if (moved.some((article) => article.contains(document.activeElement))) {
    focusArticle(neighbour("next") ?? neighbour("previous"), document.activeElement.closest("[data-lane]"));
  }
  const undo = document.querySelector("#undo").content.firstElementChild.cloneNode(true);
  undo.addEventListener("click", () => attempt(() => mark(moved, "read", !read)));
  return [read ? "Moved to History." : "Moved to Unread.", undo];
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
  return article.checkVisibility();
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

async function loadPart(selector) {
  const response = await fetch("/?limit=1");
  if (!response.ok) throw new Error(`GET / answered ${response.status}`);
  return new DOMParser().parseFromString(await response.text(), "text/html").querySelector(selector);
}

function linkTo(href, text) {
  const link = document.createElement("a");
  link.href = href;
  link.textContent = text;
  return link;
}

/** The list stays as it is until I ask for the new articles. */
async function checkSources(button) {
  const check = button.closest("#check");
  const status = check.querySelector("[role=status]");
  const spinner = document.createElement("span");
  spinner.className = "spinner";
  button.disabled = true;
  status.replaceChildren(spinner, "Checking the sources…");
  try {
    const response = await fetch("/sources/check", { method: "POST" });
    if (response.status !== 204) throw new Error(`POST /sources/check answered ${response.status}`);
    let now;
    do {
      await new Promise((resolve) => setTimeout(resolve, 1000));
      now = (await loadPart("#check")).dataset;
    } while (now.due !== "0");
    const found = now.newest - check.dataset.newest;
    const news = found === 1 ? "1 new article." : `${found || "No"} new articles.`;
    status.replaceChildren(`${news} `);
    if (found) status.append(linkTo(location.pathname + location.search, "Show"), " ");
    if (now.failing !== "0") status.append(linkTo("/sources", `${now.failing} failing`));
  } catch (error) {
    console.error(error);
    status.textContent = "The check did not work. Try again in a moment.";
  } finally {
    button.disabled = false;
  }
}

/** Shows the progress of the ranking. The list stays as it is until I ask for the new one. */
async function followRanking() {
  const ranking = document.querySelector("#ranking");
  const queue = ranking?.querySelector(".queue");
  if (!queue) return;
  const cancel = ranking.querySelector("[data-cancel]");
  while (ranking.dataset.left !== "0") {
    await new Promise((resolve) => setTimeout(resolve, 2000));
    try {
      const next = await loadPart("#ranking");
      ranking.dataset.left = next?.dataset.left ?? "0";
      cancel.hidden = next?.querySelector("[data-cancel]").hidden ?? true;
      // Only the content changes, so an open queue stays open and keeps its place.
      for (const part of ["summary", ".queued"]) {
        const [old, current] = [queue, next].map((parent) => parent?.querySelector(part));
        if (current && current.innerHTML !== old.innerHTML) old.innerHTML = current.innerHTML;
      }
    } catch (error) {
      console.error(error);
    }
  }
  queue.remove();
  const show = linkTo(location.pathname + location.search, "Show the new order");
  ranking.querySelector("[role=status]").replaceChildren("Ranking is done. ", show);
}

async function markAll() {
  const unread = [...document.querySelectorAll('[data-id][data-read="false"]')].filter(isShown);
  return unread.length ? move(unread, true) : "Everything shown is already read.";
}

async function rate(article, rating) {
  const note = article.querySelector("[data-note]").value.trim() || null;
  await change([article], { feedback: rating ? { rating, note } : null });
  article.dataset.rating = rating;
  for (const button of article.querySelectorAll("[data-rate]")) {
    button.setAttribute("aria-pressed", button.dataset.rate === rating);
  }
  const lane = article.closest("[data-lane]");
  if (!lane || lane.dataset.lane === rating) return;
  const focused = article.contains(document.activeElement);
  const next = focused && (neighbour("next") ?? neighbour("previous"));
  const destination = document.querySelector(`[data-lane="${rating}"]`);
  destination.querySelector(".cards").prepend(article);
  countCards();
  if (focused) focusArticle(next, lane);
}

function countCards() {
  for (const lane of document.querySelectorAll("[data-lane]")) {
    lane.querySelector("h2 span").textContent = lane.querySelectorAll('article[data-read="true"]').length;
  }
}

const board = document.querySelector(".board");
if (board) {
  let dragged;
  board.addEventListener("dragstart", (event) => {
    if (event.target.closest("input")) return;
    dragged = event.target.closest("article");
    event.dataTransfer.effectAllowed = "move";
    event.dataTransfer.setData("application/x-article", dragged.dataset.id);
  });
  board.addEventListener("dragover", (event) => {
    if (!dragged) return;
    const lane = event.target.closest("[data-lane]");
    if (!lane || lane.contains(dragged)) return;
    event.preventDefault();
    lane.classList.add("drop");
  });
  board.addEventListener("dragleave", (event) => {
    const lane = event.target.closest("[data-lane]");
    if (lane && !lane.contains(event.relatedTarget)) lane.classList.remove("drop");
  });
  board.addEventListener("drop", (event) => {
    if (!dragged) return;
    event.preventDefault();
    const lane = event.target.closest("[data-lane]");
    const article = dragged;
    if (lane && !lane.contains(article)) attempt(() => rate(article, lane.dataset.lane));
  });
  board.addEventListener("dragend", () => {
    dragged = null;
    board.querySelector(".drop")?.classList.remove("drop");
  });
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
      if (hint) message.replaceChildren(...[hint].flat());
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
    attempt(() => (field === "read" ? move(wholeStory(article), value) : mark([article], field, value)));
  } else if (button?.dataset.split !== undefined) {
    attempt(() => split(button.closest("[data-id]").dataset.id));
  } else if (button?.dataset.rate) {
    const rating = article.dataset.rating === button.dataset.rate ? "" : button.dataset.rate;
    attempt(() => rate(article, rating));
  } else if (button?.dataset.check !== undefined) {
    checkSources(button);
  } else if (button?.dataset.markAll !== undefined) {
    attempt(markAll);
  }
});

// What I open teaches the ranking what I like. A middle click only sends "auxclick".
for (const type of ["click", "auxclick"]) {
  document.addEventListener(type, (event) => {
    const opened = event.target.closest("a[target]")?.closest("[data-id]");
    if (!opened || event.button > 1) return;
    change([opened], { opened: true }).catch(console.error);
    attempt(() => move(wholeStory(opened.closest("article")), true));
  });
}

// On a phone, the return key is the only way to start a new line.
document.addEventListener("keydown", (event) => {
  const isSend = event.key === "Enter" && !event.shiftKey && !event.isComposing;
  if (!isSend || event.target.id !== "new-message" || !matchMedia("(pointer: fine)").matches) return;
  event.preventDefault();
  if (!document.querySelector("#send").disabled) event.target.form.requestSubmit();
});

function visibleArticles(scope) {
  return [...scope.querySelectorAll("article")].filter(isShown);
}

/** The closest article before or after the focused element, or after the place that "Show more" jumped to. */
function neighbour(direction) {
  const focused = document.activeElement;
  const start = focused === document.body ? (document.querySelector(":target") ?? focused) : focused;
  const from = start.closest("article") ?? start;
  const scope = from.closest("[data-lane]") ?? document;
  const articles = visibleArticles(scope);
  return direction === "next"
    ? articles.find((article) => from.compareDocumentPosition(article) & Node.DOCUMENT_POSITION_FOLLOWING)
    : articles.findLast((article) => from.compareDocumentPosition(article) & Node.DOCUMENT_POSITION_PRECEDING);
}

/** Focuses the title link, so that Enter opens the article without any code. */
function focusArticle(article, emptyLane) {
  const target = article ?? emptyLane;
  if (!target) return;
  (article ? article.querySelector("h3 a") : emptyLane).focus({ preventScroll: true });
  target.scrollIntoView({ block: "nearest", inline: "nearest" });
  return target;
}

function moveSideways(direction) {
  const lane = document.activeElement.closest("[data-lane]");
  if (lane) {
    const target = lane[`${direction}ElementSibling`];
    if (target) {
      const row = visibleArticles(lane).indexOf(document.activeElement.closest("article"));
      const cards = visibleArticles(target);
      focusArticle(cards[Math.max(0, row)] ?? cards.at(-1), target);
    }
    return true;
  }

  const filter = document.querySelector(".filters [aria-current]")?.[`${direction}ElementSibling`];
  filter?.click();
  return filter;
}

const moves = {
  ArrowDown: () => focusArticle(neighbour("next")),
  ArrowUp: () => focusArticle(neighbour("previous")),
  ArrowRight: () => moveSideways("next"),
  ArrowLeft: () => moveSideways("previous"),
};
moves.j = moves.ArrowDown;
moves.k = moves.ArrowUp;
moves.l = moves.ArrowRight;
moves.h = moves.ArrowLeft;

document.addEventListener("keydown", (event) => {
  if (event.ctrlKey || event.altKey || event.metaKey || event.shiftKey) return;
  if (event.target.closest("input, textarea")) return;
  const article = event.target.closest(".board article");
  if (article && ["1", "2", "3"].includes(event.key)) {
    event.preventDefault();
    if (!event.repeat) article.querySelectorAll("[data-rate]")[Number(event.key) - 1].click();
    return;
  }
  const move = moves[event.key];
  if (move && (move() || event.target.closest("[data-lane]"))) event.preventDefault();
});

followAgent();
followRanking();

document.addEventListener("change", (event) => {
  const article = event.target.closest("[data-note]")?.closest("article");
  if (article) attempt(() => rate(article, article.dataset.rating));
});

// Leaving the field stores a note, and leaving the page has to do the same.
addEventListener("pagehide", () => document.activeElement?.blur());
