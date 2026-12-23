"use strict";

let undoable = [];

async function mark(articles, field, value) {
  const response = await fetch("/articles", {
    method: "PATCH",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify({ ids: articles.map((article) => Number(article.dataset.id)), [field]: value }),
  });
  if (response.status !== 204) throw new Error(`PATCH /articles answered ${response.status}`);

  for (const article of articles) {
    if (article.dataset[field] === String(value)) continue;
    article.dataset[field] = value;
    if (field === "read") countUnread(article.dataset.source, value ? -1 : 1);
  }
}

function countUnread(source, change) {
  for (const count of document.querySelectorAll("[data-unread]")) {
    if (["", source].includes(count.dataset.unread)) count.textContent = Number(count.textContent) + change;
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

document.addEventListener("click", async (event) => {
  const button = event.target.closest("[data-mark], [data-mark-all]");
  if (!button) return;

  const message = document.querySelector("#message");
  message.textContent = "";
  try {
    if (button.dataset.mark) {
      const article = button.closest("article");
      const field = button.dataset.mark;
      await mark([article], field, article.dataset[field] === "false");
    } else {
      message.textContent = (await markAll(button)) ?? "";
    }
  } catch (error) {
    console.error(error);
    message.textContent = "That change was not saved. Check the connection and try again.";
  }
});
