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
  if ($("stop").open) $("stop").close();
  menu(false);
  screen.scrollTop = 0;
  const before = ["open", "pack"].includes(message.is) && !message.fresh && !message.wrong && returnTo;
  const first = before?.offsetParent ? before : all("[data-first]", screen).find((element) => !element.hidden);
  first?.focus({ preventScroll: true });
  if (first === password) password.select();
  say([message.title ?? message.big, message.about, message.detail, ...(message.lines ?? [])].filter(Boolean).join(". "));
}

const fill = {
  options() {
    for (const button of all("[data-kind]")) button.toggleAttribute("data-first", isPressed(button));
  },
  start({ ask }) {
    $("ask").hidden = !ask;
  },
  open({ lock, wrong, action, fresh }) {
    const secret = lock === "names";
    $("secret").hidden = lock === "none";
    password.toggleAttribute("data-first", lock !== "none");
    $("wrong").textContent = wrong ? "That password is wrong" : "";
    files.hidden = $("extract-to").hidden = secret;
    $("extract").textContent = action;
    $("test").hidden = secret || action === $("test").textContent;
    if (fresh) openFolder("");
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
    for (const button of all("[data-answer]")) button.toggleAttribute("data-first", button.dataset.answer === choices[0]);
  },
  done({ percent, lines, leftOut }) {
    $("saved").hidden = percent === null;
    $("kept").style.width = `${percent}%`;
    $("lines").replaceChildren(...lines.map((text) => Object.assign(document.createElement("p"), { textContent: text })));
    $("left-out").hidden = leftOut.length === 0;
    $("left-out").replaceChildren(...leftOut.map(([name, reason]) => line("li", name, reason)));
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

function askToStop({ title }) {
  $("stop-title").textContent = title;
  if (!$("stop").open) $("stop").showModal();
}

// The contents of an archive: one stop for Tab, then arrow keys, Enter and Backspace.
const files = $("files");
let folder = "";
let request = 0; // answers to older requests are ignored
let complete = true;
let loading = false;

function openFolder(path, select = 0) {
  folder = path;
  request += 1;
  [complete, loading] = [false, false];
  files.replaceChildren();
  files.removeAttribute("aria-activedescendant");
  $("where").hidden = path === "";
  $("folder").textContent = path.replaceAll("/", " › ");
  return more(select);
}

async function more(select) {
  if (loading || complete) return;
  loading = true;
  const mine = request;
  const rows = await call("rows", { folder, from: files.childElementCount });
  if (mine !== request || !rows) return;
  [loading, complete] = [false, rows.length < 500];
  const first = files.childElementCount;
  files.append(...rows.map((row, i) => {
    const element = line("div", row.name, row.size);
    element.id = `file-${first + i}`;
    element.setAttribute("role", "option");
    element.setAttribute("aria-selected", "false");
    element.setAttribute("aria-checked", { all: true, some: "mixed", none: false }[row.picked]);
    element.prepend(Object.assign(document.createElement("span"), { className: "tick" }));
    element.dataset.path = row.path;
    if (row.folder) {
      element.className = "folder";
      element.setAttribute("aria-label", `${row.name}, folder, ${row.size}`);
    }
    return element;
  }));
  if (select !== undefined) choose(select);
}

function choose(at) {
  const element = files.children[Math.max(0, Math.min(at, files.childElementCount - 1))];
  if (!element) return;
  files.querySelector('[aria-selected="true"]')?.setAttribute("aria-selected", "false");
  element.setAttribute("aria-selected", "true");
  element.scrollIntoView({ block: "nearest" });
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
  for (const row of rows) row.setAttribute("aria-checked", on);
  const mine = request;
  const action = await call("pick", { path, on });
  if (action && mine === request) $("extract").textContent = action;
  if (action) say(action);
}

const isPicked = (row) => row.getAttribute("aria-checked") === "true";

files.addEventListener("click", ({ target, detail, ctrlKey }) => {
  const row = target.closest("[role=option]");
  if (!row) return;
  const isFolder = row.classList.contains("folder");
  const toPick = ctrlKey || target.closest(".tick");
  if (toPick || !isFolder) choose([...files.children].indexOf(row));
  if (toPick) pick(row.dataset.path, [row], !isPicked(row));
  else if (isFolder) openFolder(row.dataset.path);
  else if (detail === 2) start("view", { name: row.dataset.path });
});
files.addEventListener("keydown", (event) => {
  const page = Math.max(1, Math.floor(files.clientHeight / (files.firstElementChild?.offsetHeight || 1)) - 1);
  const steps = { ArrowDown: 1, ArrowUp: -1, PageDown: page, PageUp: -page, Home: -Infinity, End: Infinity };
  const row = files.children[chosen()];
  if (event.key in steps) choose(chosen() + steps[event.key]);
  else if (event.key === "a" && event.ctrlKey) pick(folder, files.children, ![...files.children].every(isPicked));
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
  const { call: command, answer, mode: picked, kind, split: parts, pick: newTheme, go: main, show: file } = button?.dataset ?? {};
  if (button === $("settings")) return menu($("themes").hidden);
  if (!target.closest("#themes")) menu(false);
  if (command) call(command);
  else if (main !== undefined) go();
  else if (button === $("test")) start("test");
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
    } else {
      all("[data-escape]").find((button) => button.offsetParent)?.click();
    }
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
