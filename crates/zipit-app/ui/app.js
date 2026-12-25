// Shows what zipit sends and passes on what the user chooses. Every sentence about files
// is made in Rust. Names from disks and archives are only ever set as text.
"use strict";

const { invoke, Channel } = window.__TAURI__.core;
const $ = (id) => document.getElementById(id);
const all = (selector, inside = document) => [...inside.querySelectorAll(selector)];
const screens = all(".screen");

let mode = "balanced";
let waiting; // shows "Reading…" only if it takes a moment
let returnTo; // what had the focus before something was done with the open archive
let announced = 0;

function call(command, args) {
  return invoke(command, args).catch((problem) => {
    hear({ is: "failed", title: "Something went wrong in zipit", detail: String(problem) });
  });
}

/** Read aloud by screen readers. */
function say(text) {
  $("said").textContent = text;
}

function hear(message) {
  switch (message.is) {
    case "progress": return progress(message);
    case "hover": return document.body.classList.toggle("over", message.over);
    case "askToStop": return askToStop(message);
    case "askToSave": return askToSave(message);
  }
  clearTimeout(waiting);
  if (message.is === "reading" || message.quick) {
    waiting = setTimeout(() => show(message), 200);
  } else {
    show(message);
  }
}

function show(message) {
  const screen = $(message.is);
  for (const element of all("[data-text]", screen)) {
    const text = message[element.dataset.text];
    element.textContent = text;
    element.title = text;
    element.hidden = text === "";
  }
  // It is only kept to be corrected, or if just the destination was changed.
  if (message.is === "open" ? message.fresh : message.is !== "reading") forget();
  if (["start", "open", "done"].includes(message.is) || (message.is === "pack" && message.fresh)) resetOptions(message.kind);
  fill[message.is]?.(message);
  for (const other of screens) other.hidden = other !== screen;
  for (const dialog of [$("stop"), $("save")]) if (dialog.open) dialog.close();
  menu(false);
  screen.scrollTop = 0;
  const before = ["open", "pack"].includes(message.is) && !message.fresh && !message.wrong && returnTo;
  const first = before?.offsetParent ? before : all("[data-first]", screen).find((element) => !element.hidden);
  first?.focus({ preventScroll: true });
  if (first === password) password.select();
  say([message.title ?? message.big, message.about, message.detail, message.warning, ...(message.lines ?? [])].filter(Boolean).join(". "));
}

const fill = {
  options() {
    for (const button of all("[data-kind]")) button.toggleAttribute("data-first", isPressed(button));
  },
  start({ ask }) {
    $("ask").hidden = !ask;
  },
  open({ lock, wrong, action, fresh, canChange, changes = 0, partly = false, folder, list, ...can }) {
    const secret = lock === "names";
    $("secret").hidden = lock === "none";
    password.toggleAttribute("data-first", lock !== "none");
    $("wrong").textContent = wrong ? "That password is wrong" : "";
    files.hidden = $("above-list").hidden = secret;
    $("extract-to").hidden = secret || changes > 0;
    $("cancel").hidden = changes > 0;
    $("unsaved").hidden = $("discard").hidden = changes === 0;
    $("extract").textContent = action;
    $("test").hidden = secret || partly || changes > 0 || action === $("test").textContent;
    $("extract-to").querySelector("button").hidden = partly;
    files.classList.toggle("partly", partly);
    $("fixed").textContent = canChange ?? "";
    $("tools").hidden = Boolean(canChange);
    $("refused").textContent = "";
    picked = can;
    tools();
    if (fresh) openFolder("");
    else if (list !== undefined && list !== shownList) reload(folder);
    shownList = list;
  },
  working() {
    announced = 0;
    $("bar").setAttribute("aria-label", $("working").querySelector("h1").textContent);
    progress({ read: 0, packed: 0, left: "Getting ready", soFar: "" });
  },
  asking({ examples, choices }) {
    $("examples").replaceChildren(...examples.map((name) => line("li", name, "")));
    for (const button of all("[data-answer]")) button.hidden = !choices.includes(button.dataset.answer);
    // The safe choice comes first.
    for (const button of all("[data-answer]")) {
      const safe = button.dataset.answer === choices[0];
      button.toggleAttribute("data-first", safe);
      button.className = safe ? "primary" : "quiet";
    }
  },
  done({ percent, lines, leftOut }) {
    $("saved").hidden = percent === null;
    $("kept").style.width = `${percent}%`;
    $("lines").replaceChildren(...lines.map((text) => Object.assign(document.createElement("p"), { textContent: text })));
    $("left-out").hidden = leftOut.length === 0;
    $("left-out").replaceChildren(...leftOut.map(([name, reason]) => line("li", name, reason)));
  },
  checksum({ sums, files: list }) {
    const one = list.length === 0;
    for (const part of [$("sums"), $("comparing"), $("more-sums-line")]) part.hidden = !one;
    $("sum-list").hidden = one;
    $("sum-list").toggleAttribute("data-first", !one);
    $("sum-list").replaceChildren(...list.map(([name, sum]) => line("li", name, sum)));
    $("sums").replaceChildren(...sums.map(sumElement));
    $("compare").value = "";
    $("match").textContent = "";
  },
  tested({ problems }) {
    $("problems").hidden = problems.length === 0;
    $("problems").replaceChildren(...problems.map(([name, reason]) => line("li", name, reason)));
  },
};

function line(tag, name, size) {
  const element = document.createElement(tag);
  for (const [kind, text] of [["name", name], ["size", size]]) {
    element.append(Object.assign(document.createElement("span"), { className: kind, textContent: text }));
  }
  element.title = name;
  return element;
}

function sumElement([kind, sum], i) {
  const element = Object.assign(document.createElement("div"), { hidden: i > 0 });
  const text = (className, textContent) => Object.assign(document.createElement("span"), { className, textContent });
  const button = Object.assign(document.createElement("button"), { className: "link", textContent: "Copy" });
  button.setAttribute("aria-label", `Copy ${kind}`);
  button.dataset.copy = sum;
  element.append(text("muted", kind), text("sum", sum), button);
  return element;
}

function showMoreSums() {
  for (const element of $("sums").children) element.hidden = false;
  $("more-sums-line").hidden = true;
  $("sums").children[1].querySelector("button").focus();
}

async function copy(button) {
  try {
    await navigator.clipboard.writeText(button.dataset.copy);
    button.textContent = "Copied";
  } catch {
    button.textContent = "Can't copy";
  }
  say(button.textContent);
  setTimeout(() => (button.textContent = "Copy"), 2000);
}

let comparing = 0;
$("compare").addEventListener("input", async () => {
  const mine = ++comparing;
  const answer = await call("compare", { text: $("compare").value });
  if (mine === comparing && answer !== undefined) $("match").textContent = answer;
});

function progress({ read, packed, left, soFar }) {
  const percent = Math.floor(read);
  $("read").style.width = `${read}%`;
  $("packed").style.width = `${packed}%`;
  $("percent").textContent = `${percent}%`;
  $("left").textContent = left;
  $("so-far").textContent = soFar;
  $("bar").setAttribute("aria-valuenow", percent);
  const tens = percent - (percent % 10);
  if (tens > announced) {
    announced = tens;
    say(`${tens}%`);
  }
}

function askToSave({ title }) {
  $("save-title").textContent = title;
  if (!$("save").open) $("save").showModal();
}

/** The answer to it. */
function leave(save) {
  $("save").close();
  if (save) start("leave", { save });
  else call("leave", { save, password: null });
}

function askToStop({ title, detail }) {
  $("stop-title").textContent = title;
  $("stop-detail").textContent = detail;
  if (!$("stop").open) $("stop").showModal();
}

// The contents of an archive: one stop for Tab, then arrow keys, Enter and Backspace.
const files = $("files");
let folder = "";
let request = 0; // answers to older requests are ignored
let complete = true;
let loading = false;
let shownList; // which list this is, as it changes with every change
let picked = {}; // what can be done with the lines that are picked
let wanted; // the new path of the line that just got another name

function goTo(path) {
  folder = path;
  request += 1;
  $("where").hidden = path === "";
  $("folder").textContent = path.replaceAll("/", " › ");
}

function openFolder(path, select = 0) {
  goTo(path);
  [complete, loading] = [false, false];
  files.replaceChildren();
  files.removeAttribute("aria-activedescendant");
  return more(select);
}

/** Shows what has changed, at the same place in the list. */
async function reload(path) {
  const [index, top, count] = [chosen(), files.scrollTop, files.childElementCount];
  const line = wanted ?? files.children[index]?.dataset.path;
  wanted = undefined;
  goTo(path);
  [complete, loading] = [false, true];
  const [mine, rows] = [request, []];
  do {
    const part = await call("rows", { folder, from: rows.length });
    if (mine !== request || !part) return;
    rows.push(...part);
    complete = part.length < 500;
  } while (!complete && rows.length < count);
  loading = false;
  files.replaceChildren(...rows.map(rowElement));
  files.scrollTop = top;
  const same = rows.findIndex((row) => row.path === line);
  if (same >= 0 || index >= 0) choose(same >= 0 ? same : index);
  tools();
}

async function more(select) {
  if (loading || complete) return;
  loading = true;
  const mine = request;
  const rows = await call("rows", { folder, from: files.childElementCount });
  if (mine !== request || !rows) return;
  [loading, complete] = [false, rows.length < 500];
  const first = files.childElementCount;
  files.append(...rows.map((row, i) => rowElement(row, first + i)));
  // The list starts at the top, and the screen must not move under the pointer.
  if (select !== undefined) choose(select, false);
  tools();
}

function rowElement(row, i) {
  const was = row.state.renamed?.was;
  const fate = { deleted: "will be deleted", added: "will be added" }[row.state];
  const element = line("div", row.name, fate ?? (was === undefined ? row.size : ""));
  element.id = `file-${i}`;
  element.setAttribute("role", "option");
  element.setAttribute("aria-selected", "false");
  element.setAttribute("aria-checked", { all: true, some: "mixed", none: false }[row.picked]);
  element.prepend(Object.assign(document.createElement("span"), { className: "tick" }));
  element.dataset.path = row.path;
  element.classList.toggle("folder", row.folder);
  element.classList.toggle("deleted", row.state === "deleted");
  if (was !== undefined) {
    element.querySelector(".name").append(Object.assign(document.createElement("span"), { className: "was", textContent: ` was ${was}` }));
  }
  if (fate || was !== undefined) {
    const undo = Object.assign(document.createElement("button"), { className: "link undo", textContent: "Undo", tabIndex: -1 });
    undo.setAttribute("aria-label", `Undo ${row.name}`);
    element.querySelector(".size").before(undo);
  }
  const about = fate ?? (was === undefined ? row.size : `was ${was}`);
  if (row.folder || fate || was !== undefined) {
    element.setAttribute("aria-label", [row.name, ...(row.folder ? ["folder"] : []), about].join(", "));
  }
  return element;
}

function choose(at, visible = true) {
  const element = files.children[Math.max(0, Math.min(at, files.childElementCount - 1))];
  if (!element) return;
  const before = files.querySelector('[aria-selected="true"]');
  before?.setAttribute("aria-selected", "false");
  element.setAttribute("aria-selected", "true");
  // Tab leads only to the button of this line.
  for (const [row, stop] of [[before, -1], [element, 0]]) {
    const undo = row?.querySelector(".undo");
    if (undo) undo.tabIndex = stop;
  }
  if (visible) element.scrollIntoView({ block: "nearest" });
  files.setAttribute("aria-activedescendant", element.id);
}

const chosen = () => [...files.children].findIndex((row) => row.getAttribute("aria-selected") === "true");

function up() {
  if (folder !== "") openFolder(folder.includes("/") ? folder.slice(0, folder.lastIndexOf("/")) : "");
}

files.addEventListener("scroll", () => {
  if (files.scrollTop + 2 * files.clientHeight > files.scrollHeight) more();
});
/** Picks these lines to extract, or puts them back. */
async function pick(path, rows, on) {
  // Then it is all or nothing.
  if (files.classList.contains("partly")) return;
  for (const row of rows) row.setAttribute("aria-checked", on);
  const mine = request;
  const answer = await call("pick", { path, on });
  if (!answer) return;
  if (mine === request) {
    $("extract").textContent = answer.action;
    picked = answer;
    tools();
  }
  say(answer.action);
}

const isPicked = (row) => row.getAttribute("aria-checked") === "true";

// Changes to the archive. Only "Save changes" writes them.

/** Shows the buttons for what is picked. */
function tools() {
  $("delete").hidden = !picked.delete;
  $("rename").hidden = !lineToRename();
}

const lineToRename = () => picked.rename && [...files.children].find((row) => row.dataset.path === picked.rename && canRename(row));
const canRename = (row) => !$("tools").hidden && !row.classList.contains("deleted");

/** Returns why it isn't possible, or nothing. */
async function change(command, args) {
  // Some buttons are gone afterwards.
  returnTo = files;
  $("refused").textContent = "";
  const problem = await call(command, args);
  if (problem) $("refused").textContent = problem;
  return problem;
}

/** Lets the user type a new name in the line. */
function editName(row) {
  if (!row || !canRename(row) || row.querySelector(".new-name")) return;
  const path = row.dataset.path;
  const parent = path.slice(0, path.lastIndexOf("/") + 1);
  const old = path.slice(parent.length);
  const shown = row.querySelector(".name");
  const input = Object.assign(document.createElement("input"), { className: "new-name", value: old, autocomplete: "off", spellcheck: false });
  input.setAttribute("aria-label", "New name");
  let done = false;
  async function finish(keep, leaving) {
    if (done || !input.isConnected) return;
    done = true;
    const name = input.value.trim();
    if (keep && name !== "" && name !== old) {
      wanted = parent + name;
      const problem = await change("rename", { path, name });
      if (!problem) return;
      wanted = undefined;
      if (!leaving) {
        done = false;
        return input.focus();
      }
    }
    input.remove();
    shown.hidden = false;
    if (!leaving) files.focus();
  }
  input.addEventListener("keydown", (event) => {
    // The keys belong to the text now.
    event.stopPropagation();
    if (event.isComposing || !["Enter", "Escape"].includes(event.key)) return;
    event.preventDefault();
    finish(event.key === "Enter", false);
  });
  // Not if only another window is in front.
  input.addEventListener("blur", () => document.hasFocus() && finish(true, true));
  shown.hidden = true;
  shown.after(input);
  input.focus();
  const ending = row.classList.contains("folder") ? 0 : old.lastIndexOf(".");
  input.setSelectionRange(0, ending > 0 ? ending : old.length);
}

files.addEventListener("click", ({ target, detail, ctrlKey }) => {
  const row = target.closest("[role=option]");
  if (!row || target.closest(".new-name")) return;
  if (target.closest(".undo")) return change("undo", { path: row.dataset.path });
  const isFolder = row.classList.contains("folder");
  const toPick = ctrlKey || target.closest(".tick");
  if (toPick || !isFolder) choose([...files.children].indexOf(row));
  if (toPick) pick(row.dataset.path, [row], !isPicked(row));
  else if (isFolder) openFolder(row.dataset.path);
  else if (detail === 2) start("view", { name: row.dataset.path });
});
files.addEventListener("keydown", (event) => {
  // This is for the button in the line.
  if (event.target !== files && ["Enter", " "].includes(event.key)) return;
  const page = Math.max(1, Math.floor(files.clientHeight / (files.firstElementChild?.offsetHeight || 1)) - 1);
  const steps = { ArrowDown: 1, ArrowUp: -1, PageDown: page, PageUp: -page, Home: -Infinity, End: Infinity };
  const row = files.children[chosen()];
  if (event.key in steps) choose(chosen() + steps[event.key]);
  else if (event.key === "a" && event.ctrlKey) pick(folder, files.children, ![...files.children].every(isPicked));
  else if (event.key === "Delete") change("delete", { path: row?.dataset.path ?? null });
  else if (event.key === "F2") editName(row);
  else if (event.key === " ") row && pick(row.dataset.path, [row], !isPicked(row));
  else if (event.key !== "Enter") return;
  else if (row?.classList.contains("folder")) openFolder(row.dataset.path);
  else if (row) start("view", { name: row.dataset.path });
  event.preventDefault();
});
$("up").addEventListener("click", () => {
  up();
  files.focus();
});

// The password of an archive
const password = $("password");

function forget() {
  password.value = "";
  reveal(false);
}

function reveal(shown) {
  password.type = shown ? "text" : "password";
  $("reveal").textContent = shown ? "Hide" : "Show";
  $("reveal").setAttribute("aria-label", `${$("reveal").textContent} the password`);
}

/** Does something with what is shown, once there is a password if it needs one. */
function start(command, args) {
  const secret = !$("open").hidden && !$("secret").hidden;
  if (secret && password.value === "") {
    $("wrong").textContent = "Enter the password first";
    return password.focus();
  }
  returnTo = document.activeElement;
  call(command, { ...args, password: secret ? password.value : null });
}

// Options for a new archive. They stay as they are until there is another one.
const secrets = [$("new-password"), $("again")];

const isPressed = (button) => button.ariaPressed === "true";
const pressedIn = (selector) => all(selector).find(isPressed);

/** Chooses one of several buttons. */
function press(selector, chosen) {
  for (const button of all(selector)) button.setAttribute("aria-pressed", button === chosen);
}

function openOptions() {
  show({ is: "options", title: "Options" });
}

function resetOptions(kind = "zipit") {
  for (const input of secrets) input.value = "";
  $("part-size").value = "";
  $("recycle").checked = $("exe").checked = false;
  revealNew(false);
  split($("options").querySelector('[data-split=""]'));
  problems({ password: "", split: "" });
  pickType(kind);
}

async function pickType(kind) {
  press("[data-kind]", document.querySelector(`[data-kind="${kind}"]`));
  // Only a .zipit can extract itself.
  if (kind !== "zipit") $("exe").checked = false;
  const about = await call("about_type", { kind });
  if (!about || pressedIn("[data-kind]").dataset.kind !== kind) return;
  $("about-type").textContent = about.kind;
  $("about-password").textContent = about.password;
  for (const element of [...secrets, $("show-new")]) {
    element.disabled = !about.canHavePassword;
    if (element.disabled) element.value = "";
  }
  if (!about.canHavePassword) $("password-problem").textContent = "";
  if (!$("options").hidden) say(`${about.kind} ${about.password}`);
}

function split(button) {
  press("[data-split]", button);
  $("other-size").hidden = button.dataset.split !== "other";
  $("split-problem").textContent = "";
}

function revealNew(shown) {
  for (const input of secrets) input.type = shown ? "text" : "password";
  // What can be read doesn't have to be typed twice.
  $("again").hidden = shown;
  $("again").value = shown ? "" : $("new-password").value;
  $("show-new").textContent = shown ? "Hide" : "Show";
  $("show-new").setAttribute("aria-label", `${$("show-new").textContent} the password`);
}

function problems({ password, split }) {
  $("password-problem").textContent = password;
  $("split-problem").textContent = split;
}

async function useOptions() {
  const parts = pressedIn("[data-split]").dataset.split;
  returnTo = $("show-options");
  const found = await call("use_options", { choices: {
    kind: pressedIn("[data-kind]").dataset.kind,
    password: secrets[0].value,
    again: $("again").hidden ? null : $("again").value,
    split: parts === "other" ? $("part-size").value : parts || null,
    recycle: $("recycle").checked,
    exe: $("exe").checked,
  } });
  if (!found) return;
  problems(found);
  if (found.password) $("again").focus();
  else if (found.split) $("part-size").focus();
}

$("exe").addEventListener("change", () => {
  if ($("exe").checked) pickType("zipit");
});

for (const input of [...secrets, $("part-size")]) {
  input.addEventListener("keydown", (event) => {
    if (event.key === "Enter") useOptions();
  });
}

const go = () => start("go", { packing: mode });

password.addEventListener("keydown", (event) => {
  if (event.key === "Enter") go();
});

// Themes
function menu(open) {
  $("themes").hidden = !open;
  $("settings").setAttribute("aria-expanded", open);
  $("menu-note").textContent = "";
  if (!open) return;
  for (const button of all("[data-pick]")) {
    button.setAttribute("aria-pressed", button.dataset.pick === theme);
    button.querySelector("i").dataset.theme = coloursOf(button.dataset.pick);
  }
}

/** Problems are shown here, because behind this a job may be running. */
function pickTheme(name) {
  useTheme(name);
  menu(false);
  $("settings").focus();
  invoke("set_theme", { theme: name }).catch((problem) => {
    menu(true);
    $("menu-note").textContent = String(problem);
  });
}

// The default app: only Windows' own settings can change it.
async function defaultApp(choose, note) {
  // After an answer the question isn't asked again, unless Windows' settings didn't open.
  $("ask-text").textContent = "";
  if ($("ask").contains(document.activeElement)) document.querySelector(".drop").focus();
  for (const button of all("#ask button")) button.hidden = true;
  let text = choose ? "Pick zipit for each type you want." : "";
  await invoke("default_app", { choose }).catch((problem) => (text = String(problem)));
  note.textContent = text;
  $("ask").hidden = $("ask-text").textContent === "";
}

// About
$("version").textContent = window.zipitVersion;

function about() {
  menu(false);
  // The focus returns here when it closes.
  $("settings").focus();
  $("about-problem").textContent = "";
  $("about").showModal();
}

/** Problems are shown here for the same reason. */
function showFile(file) {
  invoke("show_file", { file }).catch((problem) => ($("about-problem").textContent = String(problem)));
}

systemDark.addEventListener("change", () => useTheme(theme));

// The second click of a double click may hit something that only appeared after the first:
// "Cancel" is where "Pack" was. Clicking the same thing quickly several times is fine.
let clicked;
document.addEventListener("click", (event) => {
  const hit = event.target.closest("button, [role=option]");
  if (event.detail < 2) clicked = hit;
  else if (hit !== clicked) event.stopImmediatePropagation();
}, true);

document.addEventListener("click", ({ target }) => {
  const button = target.closest("button");
  const { call: command, answer, mode: picked, kind, split: parts, pick: newTheme, go: main, show: file, copy: sum } = button?.dataset ?? {};
  if (button === $("settings")) return menu($("themes").hidden);
  if (!target.closest("#themes")) menu(false);
  if (command) call(command);
  else if (main !== undefined) go();
  else if (button === $("test")) start("test");
  else if (button === $("rename")) editName(lineToRename());
  else if (button === $("delete")) change("delete", { path: null });
  else if (button === $("discard")) change("discard");
  else if (button === $("stay")) $("save").close();
  else if (button === $("dont-save")) leave(false);
  else if (button === $("do-save")) leave(true);
  else if (answer) call("answer", { choice: answer });
  else if (button === $("show-options")) openOptions();
  else if (button === $("done-options")) useOptions();
  else if (button === $("show-new")) revealNew($("new-password").type === "password");
  else if (kind) pickType(kind);
  else if (parts !== undefined) {
    split(button);
    if (parts === "other") $("part-size").focus();
  } else if (button === $("reveal")) reveal(password.type === "password");
  else if (button === $("go-on")) $("stop").close();
  else if (button === $("about-zipit")) about();
  else if (button === $("about-close")) $("about").close();
  else if (button === $("default-app")) defaultApp(true, $("menu-note"));
  else if (button === $("choose-default")) defaultApp(true, $("ask-text"));
  else if (button === $("no-default")) defaultApp(false, $("ask-text"));
  else if (file) showFile(file);
  else if (sum) copy(button);
  else if (button === $("more-sums")) showMoreSums();
  else if (newTheme) pickTheme(newTheme);
  else if (picked) {
    mode = picked;
    press("[data-mode]", button);
  }
});

document.addEventListener("keydown", (event) => {
  if (document.querySelector("dialog[open]")) return;
  if (event.key === "Escape") {
    if (!$("themes").hidden) {
      menu(false);
      $("settings").focus();
    } else if (!$("open").hidden) {
      // Asks first if there are changes.
      call("home");
    } else {
      all("[data-escape]").find((button) => button.offsetParent)?.click();
    }
  } else if (event.key === "z" && event.ctrlKey && !$("open").hidden && event.target !== password) {
    change("undo", { path: null });
  } else if (event.key === "Backspace" && !$("open").hidden && event.target !== password) {
    up();
  }
});

// Nothing in the page can be dragged out, and there is no browser menu.
for (const event of ["dragstart", "contextmenu"]) {
  document.addEventListener(event, (e) => e.preventDefault());
}

const page = new Channel();
page.onmessage = hear;
call("hello", { page });
