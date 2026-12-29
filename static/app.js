// Extras that need the browser's help. Everything else works without this.
"use strict";

for (const button of document.querySelectorAll("[data-print], [data-copy]")) button.hidden = false;

function copyText(text) {
  // The modern clipboard only exists on https pages, and this app is usually
  // opened over plain http on a home network.
  if (window.isSecureContext && navigator.clipboard) return navigator.clipboard.writeText(text);
  const box = document.createElement("textarea");
  box.value = text;
  box.readOnly = true;
  box.className = "offscreen";
  document.body.append(box);
  box.select();
  box.setSelectionRange(0, text.length);
  const copied = document.execCommand("copy");
  box.remove();
  return copied ? Promise.resolve() : Promise.reject();
}

document.addEventListener("click", async (event) => {
  const button = event.target.closest("[data-print], [data-copy]");
  if (!button) return;
  if ("print" in button.dataset) return window.print();
  // An address on this server is stored as a path.
  const text = button.dataset.copy.startsWith("/")
    ? location.origin + button.dataset.copy
    : button.dataset.copy;
  const label = (button.dataset.label ??= button.textContent);
  try {
    await copyText(text);
    button.textContent = "Copied";
  } catch {
    prompt("Copy this:", text);
  }
  button.focus();
  setTimeout(() => (button.textContent = label), 2000);
});

// Ticks grocery items without reloading, so the page doesn't jump.
document.addEventListener("submit", async (event) => {
  const button = event.target.querySelector(".tick");
  if (!button) return;
  event.preventDefault();
  const done = button.value === "1";
  button.disabled = true;
  try {
    const body = new URLSearchParams({ done: button.value });
    const answer = await fetch(event.target.action, { method: "POST", body });
    if (!answer.ok) throw new Error(answer.status);
    button.value = done ? "0" : "1";
    button.setAttribute("aria-pressed", done);
    const copy = document.querySelector("[data-list]");
    if (copy) {
      const open = document.querySelectorAll('.tick[aria-pressed="false"]');
      copy.dataset.copy = [...open].map((tick) => tick.textContent.trim()).join("\n");
    }
  } catch {
    alert("That change couldn’t be saved. Check that you’re connected to your home network.");
  }
  button.disabled = false;
  button.focus();
});

// The menu closes when something else is clicked, or with Escape.
const menu = document.querySelector(".menu");
document.addEventListener("click", (event) => {
  if (menu && !menu.contains(event.target)) menu.open = false;
});
menu?.addEventListener("keydown", (event) => {
  if (event.key !== "Escape") return;
  menu.open = false;
  menu.querySelector("summary").focus();
});

// Shows matching recipes while typing. Links wait until they are complete.
const find = document.querySelector(".find");
if (find) {
  const box = find.elements.q;
  const status = document.getElementById("status");
  let waiting;
  let request;

  async function search() {
    request?.abort();
    request = new AbortController();
    const query = new URLSearchParams(new FormData(find));
    if (!box.value.trim()) query.delete("q");
    const address = query.size ? `/?${query}` : "/";
    try {
      const answer = await fetch(address, { signal: request.signal });
      if (!answer.ok) return;
      const found = new DOMParser().parseFromString(await answer.text(), "text/html").getElementById("results");
      const shown = document.getElementById("results");
      if (!found || !shown) return;
      shown.replaceWith(found);
      document.querySelector(".cookbook > [role=alert]")?.remove();
      history.replaceState(null, "", address);
      const count = Number(found.dataset.count);
      status.textContent = count === 1 ? "1 recipe" : `${count} recipes`;
    } catch {
      // A newer search took over, or the server is out of reach. Enter still works.
    }
  }

  box.addEventListener("input", (event) => {
    clearTimeout(waiting);
    const typed = box.value.trim();
    if (/:\/\/|^\S*\.\S*$/.test(typed)) {
      request?.abort();
      if (event.inputType === "insertFromPaste" && /^https?:\/\/\S+$/.test(typed)) find.requestSubmit();
      return;
    }
    waiting = setTimeout(search, 120);
  });
  find.addEventListener("submit", () => {
    clearTimeout(waiting);
    request?.abort();
    find.classList.add("busy");
    if (/:\/\//.test(box.value)) status.textContent = "Getting the recipe";
  });
  addEventListener("pageshow", () => find.classList.remove("busy"));
}
