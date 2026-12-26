"use strict";

// Runs before the page is drawn, so a chosen theme never flashes in the other colors.
{
  const root = document.documentElement;
  const systemIsDark = matchMedia("(prefers-color-scheme: dark)");

  function applyTheme() {
    root.dataset.theme = localStorage.getItem("theme") ?? (systemIsDark.matches ? "dark" : "light");
  }

  applyTheme();
  systemIsDark.addEventListener("change", applyTheme);

  document.addEventListener("click", (event) => {
    if (!event.target.closest("[data-switch-theme]")) return;
    localStorage.setItem("theme", root.dataset.theme === "dark" ? "light" : "dark");
    applyTheme();
  });
}
