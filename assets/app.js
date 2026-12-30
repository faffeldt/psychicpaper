"use strict";

let lastAction = Promise.resolve();
let wakeUp;

async function change(articles, fields) {
  const response = await fetch("/articles", {
    method: "PATCH",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ ids: articles.map((article) => Number(article.dataset.id)), ...fields }),
    keepalive: true,
  });
  if (response.status !== 204) throw new Error(`PATCH /articles answered ${response.status}`);
}

const board = document.querySelector(".board");

function loadBoard() {
  return loadPart(location.pathname + location.search);
}

function showBoard(page) {
  for (const column of board.querySelectorAll("[data-lane]")) {
    const next = page.querySelector(`#${column.id}`);
    const cards = column.querySelector(".cards");
    const scroll = cards.scrollTop;
    for (const { dataset } of cards.querySelectorAll("details[open]")) {
      next.querySelector(`[data-section="${dataset.section}"]`)?.setAttribute("open", "");
    }
    const count = next.querySelector("h2 span").textContent;
    column.querySelector("h2 span").textContent = count;
    document.querySelector(`.lane-tabs a[href="#${column.id}"] span`).textContent = count;
    cards.replaceChildren(...next.querySelector(".cards").children);
    cards.scrollTop = scroll;
  }
  const filters = document.querySelector(".filters");
  const offset = filters.scrollLeft;
  filters.replaceChildren(...page.querySelector(".filters").children);
  filters.scrollLeft = offset;
  showProgress(page);
  markNew();
}

/** Shows how far the check and the ranking are, without touching the articles. */
function showProgress(page) {
  Object.assign(board.dataset, page.querySelector(".board").dataset);
  const update = (part, apply) => {
    const [old, current] = [document, page].map((parent) => parent.querySelector(part));
    if (old && current) apply(old, current);
  };
  for (const part of ["[data-rank-again]", "[data-cancel]", ".queue"]) {
    update(part, (old, current) => (old.hidden = current.hidden));
  }
  // Only the content changes, so an open queue stays open and keeps its place.
  for (const part of ["#notice", ".queue summary", ".queued"]) {
    update(part, (old, current) => {
      if (old.innerHTML !== current.innerHTML) old.innerHTML = current.innerHTML;
    });
  }
}

/** Marks the latest arrivals in Unread. They stay marked until something newer arrives. */
function markNew() {
  const { newest, due } = board.dataset;
  let { seen = newest, newSince = seen } = localStorage;
  if (newest !== seen) newSince = seen;
  // The sources of one check answer one after the other, and everything they bring is new.
  if (due === "0") Object.assign(localStorage, { seen: newest, newSince });
  const unread = board.querySelector("#unread");
  for (const item of unread.querySelectorAll("[data-id]")) {
    // On the very first visit everything is new, so marking it would not help.
    item.toggleAttribute("data-new", newSince > 0 && item.dataset.id - newSince > 0);
  }
  const label = (scope) => `${scope.querySelectorAll("[data-new]").length} new`;
  const toggle = unread.querySelector("[data-only-new]");
  toggle.textContent = label(unread);
  toggle.hidden = !unread.querySelector("[data-new]");
  if (toggle.hidden) toggle.setAttribute("aria-pressed", false);
  for (const collapsed of unread.querySelectorAll("details:has([data-new])")) {
    collapsed.querySelector("summary").dataset.arrived = label(collapsed);
  }
}

// Let the server regroup stories, dates and ratings, including saved articles pinned above the ratings.
async function updateBoard(articles, fields) {
  await change(articles, fields);
  let page;
  try {
    page = await loadBoard();
  } catch (error) {
    console.error(error);
    return "Saved. Reload the board to see the change.";
  }
  const active = document.activeElement;
  const lane = active.closest("[data-lane]");
  const card = active.closest("article");
  const row = lane && visibleArticles(lane).indexOf(card);
  showBoard(page);
  if (!lane) return;
  const remaining = visibleArticles(lane);
  const same = remaining.find((item) => item.dataset.id === card?.dataset.id);
  if (same && active.matches("[data-note]")) {
    const input = same.querySelector("[data-note]");
    input.value = active.value;
    toggleComment(same);
  } else {
    focusArticle(same ?? remaining[row] ?? remaining.at(-1), lane);
  }
}

/** Shows what changed without me. The article I am looking at stays where it is, unless I am at the top. */
async function refreshBoard() {
  const page = await loadBoard();
  // The next sync tries again.
  if (board.matches(".dragging") || document.activeElement.matches("[data-note]")) return;
  const cards = board.querySelector("#unread .cards");
  const { top } = cards.getBoundingClientRect();
  const visible = visibleArticles(cards).find((article) => article.getBoundingClientRect().bottom > top);
  const position = visible?.getBoundingClientRect().top;
  const focused = document.activeElement.closest(".board article");
  const [visibleId, focusedId] = [visible, focused].map((article) => article?.querySelector("h4").id);
  showBoard(page);
  const find = (id) => document.getElementById(id)?.closest("article");
  const same = find(visibleId);
  if (cards.scrollTop && same && isShown(same)) cards.scrollTop += same.getBoundingClientRect().top - position;
  find(focusedId)?.querySelector("h4 a").focus({ preventScroll: true });
}

async function move(articles, read) {
  const moved = articles.filter((article) => article.dataset.read !== String(read));
  if (!moved.length) return;
  const error = await updateBoard(moved, { read });
  if (error) return error;
  const undo = document.querySelector("#undo").content.firstElementChild.cloneNode(true);
  undo.addEventListener("click", () => attempt(() => updateBoard(moved, { read: !read })));
  return [read ? "Marked as read." : "Marked as unread.", undo];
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

async function loadPart(path) {
  const response = await fetch(path, { signal: AbortSignal.timeout(10_000) });
  if (!response.ok) throw new Error(`GET ${path} answered ${response.status}`);
  return new DOMParser().parseFromString(await response.text(), "text/html").querySelector(".reader");
}

/** Loads the board again when there are new articles, and once when a ranking is done. */
async function sync() {
  const page = await loadPart("/?limit=1");
  const was = board.dataset;
  const now = { ...page.querySelector(".board").dataset };
  const isRanked = now.running !== "true" && (was.running === "true" || now.left - was.left < 0);
  if (now.newest !== was.newest || isRanked) await enqueue(refreshBoard);
  else showProgress(page);
  return now;
}

async function followBoard() {
  for (;;) {
    const isBusy = board.dataset.due > 0 || board.dataset.left > 0;
    await new Promise((resolve) => {
      wakeUp = resolve;
      setTimeout(resolve, isBusy ? 2000 : 30_000);
    });
    if (!document.hidden) await sync().catch(console.error);
  }
}

async function checkSources(button) {
  const status = document.querySelector("#check [role=status]");
  const { newest } = board.dataset;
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
      now = await sync();
    } while (now.due !== "0");
    const found = now.newest - newest;
    status.replaceChildren(found === 1 ? "1 new article." : `${found || "No"} new articles.`);
    if (now.failing !== "0") {
      const link = document.createElement("a");
      link.href = "/sources";
      link.textContent = `${now.failing} failing`;
      status.append(link);
    }
    wakeUp();
  } catch (error) {
    console.error(error);
    status.textContent = "The check did not work. Try again in a moment.";
  } finally {
    button.disabled = false;
  }
}

async function markAll() {
  const unread = [...document.querySelectorAll('#unread [data-id][data-read="false"]')].filter(isShown);
  return unread.length ? move(unread, true) : "Everything shown is already read.";
}

function rate(article, rating) {
  const note = article.querySelector("[data-note]").value.trim() || null;
  return updateBoard([article], { feedback: rating ? { rating, note } : null });
}

function toggleComment(article) {
  const input = article.querySelector("[data-note]");
  const button = article.querySelector("[data-comment]");
  input.hidden = !input.hidden;
  button.setAttribute("aria-expanded", !input.hidden);
  (input.hidden ? button : input).focus();
}

if (board) {
  const tabs = document.querySelector(".lane-tabs");
  const visibleLane = new IntersectionObserver((entries) => {
    for (const entry of entries) {
      const tab = tabs.querySelector(`a[href="#${entry.target.id}"]`);
      if (entry.intersectionRatio >= 0.5) tab.setAttribute("aria-current", "location");
      else tab.removeAttribute("aria-current");
    }
  }, { root: board, threshold: 0.5 });
  for (const lane of board.children) visibleLane.observe(lane);

  document.querySelector(".filters [aria-current]")?.scrollIntoView({ block: "nearest", inline: "nearest" });
  let dragged;
  function dropTarget(event) {
    if (!dragged) return;
    const target = event.target.closest("[data-drop-save], [data-drop-rating], [data-lane]");
    if (!target || target.contains(dragged) || target.id === "rated") return;
    if (target.id === "unread" && (dragged.dataset.removed === "true" || dragged.dataset.read === "false")) {
      return;
    }
    return target;
  }

  board.addEventListener("dragstart", (event) => {
    if (event.target.closest("input")) return;
    dragged = event.target.closest("article");
    if (!dragged) return;
    event.dataTransfer.effectAllowed = "move";
    event.dataTransfer.setData("application/x-article", dragged.dataset.id);
    board.classList.add("dragging");
  });
  board.addEventListener("dragover", (event) => {
    const target = dropTarget(event);
    if (!target) return;
    event.preventDefault();
    target.classList.add("drop");
  });
  board.addEventListener("dragleave", (event) => {
    const target = event.target.closest(".drop");
    if (target && !target.contains(event.relatedTarget)) target.classList.remove("drop");
  });
  board.addEventListener("drop", (event) => {
    const target = dropTarget(event);
    if (!target) return;
    event.preventDefault();
    const article = dragged;
    attempt(() => {
      if (target.dataset.dropRating) return rate(article, target.dataset.dropRating);
      if (target.hasAttribute("data-drop-save")) return updateBoard([article], { saved: true });
      if (target.id === "unread") return move(wholeStory(article), false);
      if (article.dataset.rating) return rate(article, "");
      return move(wholeStory(article), true);
    });
  });
  board.addEventListener("dragend", () => {
    dragged = null;
    board.classList.remove("dragging");
    board.querySelector(".drop")?.classList.remove("drop");
  });
}

/** Runs actions one after the other, so each one starts from the result of the one before. */
function enqueue(action) {
  const result = lastAction.then(action);
  lastAction = result.catch(() => {});
  return result;
}

/** What a click means is decided before this, so an impatient second click repeats the first instead of undoing it. */
function attempt(action) {
  const message = document.querySelector("#message");
  message.textContent = "";
  enqueue(async () => {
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
    attempt(() => (field === "read" ? move(wholeStory(article), value) : updateBoard([article], { saved: value })));
  } else if (button?.hasAttribute("data-comment")) {
    toggleComment(article);
  } else if (button?.dataset.split !== undefined) {
    attempt(() => split(button.closest("[data-id]").dataset.id));
  } else if (button?.dataset.rate) {
    const rating = article.dataset.rating === button.dataset.rate ? "" : button.dataset.rate;
    attempt(() => rate(article, rating));
  } else if (button?.dataset.onlyNew !== undefined) {
    button.setAttribute("aria-pressed", button.getAttribute("aria-pressed") === "false");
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
  (article ? article.querySelector("h4 a") : emptyLane).focus({ preventScroll: true });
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

  if (board && direction === "next") {
    const first = board.firstElementChild;
    return focusArticle(visibleArticles(first)[0], first);
  }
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
  if (event.target.matches("[data-note]") && event.key === "Enter" && !event.isComposing) {
    event.preventDefault();
    toggleComment(event.target.closest("article"));
    return;
  }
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
if (board) {
  markNew();
  followBoard();
  document.addEventListener("visibilitychange", () => wakeUp());
}

document.addEventListener("change", (event) => {
  const article = event.target.closest("[data-note]")?.closest("article");
  if (!article) return;
  const note = event.target.value.trim() || null;
  attempt(async () => {
    await change([article], { note });
    for (const input of board.querySelectorAll(`article[data-id="${article.dataset.id}"] [data-note]`)) {
      if (input !== document.activeElement) input.value = note ?? "";
    }
  });
});

// Leaving the field stores a note, and leaving the page has to do the same.
addEventListener("pagehide", () => document.activeElement?.blur());
