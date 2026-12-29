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
