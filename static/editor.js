// Turns the two plain lists on the edit page into a box per item. The boxes
// write back to the hidden lists, which are what gets saved, so the page still
// works as plain text without this script.
"use strict";

const form = document.getElementById("recipe");
let changed = false;

function element(tag, className, properties = {}) {
  const made = Object.assign(document.createElement(tag), properties);
  if (className) made.className = className;
  return made;
}

function fit(box) {
  box.style.height = "auto";
  const borders = box.offsetHeight - box.clientHeight;
  box.style.height = `${box.scrollHeight + borders}px`;
}

function makeBoxes(source) {
  const kind = source.dataset.boxes;
  const list = element("ol", `boxes ${kind}s`);

  function save() {
    const lines = [...list.children].map((row) => {
      const text = row.firstChild.value.replace(/\s+/g, " ").trim();
      return row.classList.contains("heading") ? `# ${text}`.trim() : text;
    });
    source.value = lines.join("\n");
    changed = true;
  }

  function label() {
    let number = 0;
    for (const row of list.children) {
      const heading = row.classList.contains("heading");
      number = heading ? 0 : number + 1;
      row.firstChild.setAttribute("aria-label", heading ? "Heading" : `${kind} ${number}`);
    }
  }

  function add(text, { heading = false, after = list.lastElementChild } = {}) {
    const row = element("li", heading ? "heading" : "");
    const box = element("textarea", "box", {
      value: text,
      rows: 1,
      placeholder: heading ? "Heading, like For the sauce" : "",
    });
    const tools = element("div", "box-tools");
    const actions = [
      ["↑", "Move up", () => move(row, -1)],
      ["↓", "Move down", () => move(row, 1)],
      ["✕", "Remove", () => remove(row)],
    ];
    for (const [sign, name, action] of actions) {
      // Boxes have keys for these, so Tab goes straight to the next box.
      const button = element("button", "", { type: "button", textContent: sign, title: name, tabIndex: -1 });
      button.setAttribute("aria-label", name);
      button.addEventListener("pointerdown", (event) => event.preventDefault());
      button.addEventListener("click", action);
      tools.append(button);
    }
    row.append(box, tools);
    if (after) after.after(row);
    else list.prepend(row);
    fit(box);
    label();
    return box;
  }

  function move(row, by) {
    const other = by < 0 ? row.previousElementSibling : row.nextElementSibling;
    if (!other) return;
    if (by < 0) other.before(row);
    else other.after(row);
    row.firstChild.focus();
    label();
    save();
  }

  function remove(row) {
    const next = row.nextElementSibling ?? row.previousElementSibling;
    row.remove();
    (next?.firstChild ?? addButton).focus();
    label();
    save();
  }

  // The tools stay on the last box used, even when a button takes the focus.
  list.addEventListener("focusin", (event) => {
    document.querySelector(".boxes .active")?.classList.remove("active");
    event.target.closest("li").classList.add("active");
  });

  list.addEventListener("input", (event) => {
    const box = event.target;
    const lines = box.value.split(/\r?\n/);
    if (lines.length > 1) {
      // Several lines were pasted: one box each.
      const [first, ...rest] = lines.map((line) => line.trim()).filter(Boolean);
      box.value = first ?? "";
      let last = box;
      for (const line of rest) last = add(line, { after: last.parentElement });
      last.focus();
    }
    fit(box);
    save();
  });

  list.addEventListener("keydown", (event) => {
    const box = event.target;
    const row = box.parentElement;
    if (event.isComposing || !box.matches(".box")) return;
    if (event.key === "Enter") {
      // Starts a new box, taking along any text after the cursor.
      event.preventDefault();
      const rest = box.value.slice(box.selectionEnd).trimStart();
      box.value = box.value.slice(0, box.selectionStart).trimEnd();
      fit(box);
      const made = add(rest, { after: row });
      made.focus();
      made.setSelectionRange(0, 0);
      save();
    } else if (event.key === "Backspace" && box.value === "" && list.children.length > 1) {
      event.preventDefault();
      const before = row.previousElementSibling;
      remove(row);
      before?.firstChild.focus();
    } else if (event.altKey && (event.key === "ArrowUp" || event.key === "ArrowDown")) {
      event.preventDefault();
      move(row, event.key === "ArrowUp" ? -1 : 1);
    }
  });

  const addButton = element("button", "link", { type: "button", textContent: `Add ${kind}` });
  addButton.addEventListener("click", () => add("").focus());
  const headingButton = element("button", "link", { type: "button", textContent: "Add heading" });
  headingButton.addEventListener("click", () => add("", { heading: true }).focus());
  const buttons = element("p", "tools");
  buttons.append(addButton, headingButton);

  source.hidden = true;
  source.after(list, buttons);
  for (const line of source.value.split(/\r?\n/).map((line) => line.trim())) {
    if (line === "#" || line.startsWith("# ")) add(line.slice(1).trim(), { heading: true });
    else if (line) add(line);
  }
  if (!list.children.length) add("");

  const title = source.previousElementSibling.querySelector("label");
  title.removeAttribute("for");
  // Boxes wrap differently when the page gets wider or narrower.
  let width = 0;
  new ResizeObserver(([entry]) => {
    if (entry.contentRect.width === width) return;
    width = entry.contentRect.width;
    list.querySelectorAll(".box").forEach(fit);
  }).observe(list);
}

document.querySelector(".plain-help").hidden = true;
document.querySelectorAll("[data-boxes]").forEach(makeBoxes);

const servings = document.getElementById("servings");
for (const button of document.querySelectorAll("[data-step]")) {
  button.hidden = false;
  button.addEventListener("click", () => {
    const now = servings.value.match(/\d+/);
    const next = Math.max(1, (now ? Number(now[0]) : 0) + Number(button.dataset.step));
    if (!now || /^\s*\d+( servings?)?\s*$/i.test(servings.value)) {
      servings.value = next === 1 ? "1 serving" : `${next} servings`;
    } else {
      servings.value = servings.value.replace(/\d+/, next);
    }
    changed = true;
  });
}

form.addEventListener("input", () => (changed = true));
form.addEventListener("submit", () => (changed = false));
addEventListener("beforeunload", (event) => {
  if (changed) event.preventDefault();
});
