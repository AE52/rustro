"use strict";

const TEXTS = {
  en: { pairHelp: "Enter the code that “rustro remote code” shows on your computer.", code: "Code", name: "Name of this device", pairNow: "Connect", lost: "Connection lost. Trying again…", none: "No sessions yet. Start one on your computer.", noBranch: "no branch", send: "Send", back: "Back to the list", keys: "Keys", up: "Up", down: "Down", left: "Left", right: "Right", enter: "Enter", message: "Message", working: "working", waiting: "needs you", idle: "ready", ended: "ended", removed: "This device was removed." },
  tr: { pairHelp: "Bilgisayarında “rustro remote code” komutunun gösterdiği kodu yaz.", code: "Kod", name: "Bu cihazın adı", pairNow: "Bağlan", lost: "Bağlantı koptu. Yeniden deneniyor…", none: "Henüz oturum yok. Bilgisayarından bir tane başlat.", noBranch: "dal yok", send: "Gönder", back: "Listeye dön", keys: "Tuşlar", up: "Yukarı", down: "Aşağı", left: "Sol", right: "Sağ", enter: "Enter", message: "Mesaj", working: "çalışıyor", waiting: "seni bekliyor", idle: "hazır", ended: "bitti", removed: "Bu cihazın bağlantısı kaldırıldı." },
};
const language = navigator.language.startsWith("tr") ? "tr" : "en";
const t = TEXTS[language];
document.documentElement.lang = language;
for (const e of document.querySelectorAll("[data-t]")) e.textContent = t[e.dataset.t];
for (const e of document.querySelectorAll("[data-label]")) e.setAttribute("aria-label", t[e.dataset.label]);

document.getElementById("text").placeholder = t.message;

const $ = (id) => document.getElementById(id);
const JSON_FRAME = 106, DATA = 100, SCREEN = 115;
const KEYS = { esc: "\x1b", tab: "\t", stab: "\x1b[Z", stop: "\x03", enter: "\r" };
const ARROWS = { up: "A", down: "B", right: "C", left: "D" };
const encoder = new TextEncoder(), decoder = new TextDecoder();

let socket = null, state = { projects: [], sessions: [] }, chosen = null, access = "look", retry = 0, timer = 0;
let terminal = null, fit = null;

function show(name) {
  for (const id of ["pair", "list", "session"]) $(id).hidden = id !== name;
}

function frame(kind, ...parts) {
  const length = parts.reduce((n, p) => n + p.length, 0);
  const out = new Uint8Array(5 + length);
  new DataView(out.buffer).setUint32(0, length);
  out[4] = kind;
  let at = 5;
  for (const p of parts) { out.set(p, at); at += p.length; }
  return out;
}

function send(data) {
  if (socket?.readyState !== WebSocket.OPEN) return false;
  socket.send(data);
  return true;
}

let next = 1;
const ask = (request) => send(frame(JSON_FRAME, encoder.encode(JSON.stringify({ id: next++, ...request }))));

function type(text) {
  if (chosen === null || access === "look") return false;
  const id = new Uint8Array(4);
  new DataView(id.buffer).setUint32(0, chosen);
  return send(frame(DATA, id, encoder.encode(text)));
}

// Everything here is text from programs and folders: it is only ever set as text.
function element(name, className, text) {
  const e = document.createElement(name);
  if (className) e.className = className;
  if (text !== undefined) e.textContent = text;
  return e;
}

const nameOf = (s) => s.name || s.title.replace(/^[^\p{L}\p{N}~/]+/u, "").trim() || s.agent;

function drawList() {
  const out = [];
  for (const p of state.projects) {
    const trees = p.worktrees.map((w) => [w, state.sessions.filter((s) => s.cwd === w.path)]).filter(([, all]) => all.length);
    if (!trees.length) continue;
    out.push(element("h2", "", p.name));
    for (const [w, all] of trees) {
      out.push(element("h3", "", w.branch ?? t.noBranch));
      for (const s of all) {
        const row = element("button", `row ${s.status}`);
        row.append(element("i", "dot"), element("b", "", nameOf(s)), element("small", "", t[s.status]));
        row.onclick = () => choose(s.id);
        out.push(row);
      }
    }
  }
  $("list").replaceChildren(...(out.length ? out : [element("p", "empty", t.none)]));
}

function drawHead() {
  const s = state.sessions.find((s) => s.id === chosen);
  if (!s) return leave();
  $("session").className = `${s.status} ${access}`;
  $("title").textContent = nameOf(s);
  $("state").textContent = t[s.status];
}

function draw() {
  if (chosen === null) drawList(); else drawHead();
}

function attach() {
  fit.fit();
  ask({ op: "attach", session: chosen, cols: terminal.cols, rows: terminal.rows });
}

function choose(id) {
  chosen = id;
  show("session");
  drawHead();
  if (!terminal) {
    terminal = new Terminal({
      fontSize: 12, fontFamily: "ui-monospace, Menlo, monospace", scrollback: 5000, cursorBlink: false,
      theme: { background: "#11151c", foreground: "#d7dee8", cursor: "#5cc8d7" },
    });
    fit = new FitAddon.FitAddon();
    terminal.loadAddon(fit);
    terminal.open($("terminal"));
    // The server's own terminal answers programs. Only what a person does goes back.
    terminal.onKey(({ key }) => type(key));
    terminal.textarea.setAttribute("aria-label", t.message);
    new ResizeObserver(() => {
      const size = chosen !== null && access !== "look" && fit.proposeDimensions();
      if (size && (size.cols !== terminal.cols || size.rows !== terminal.rows)) ask({ op: "resize", session: chosen, cols: size.cols, rows: size.rows });
    }).observe($("terminal"));
  }
  terminal.reset();
  attach();
  history.pushState({ session: id }, "");
}

function leave() {
  if (chosen !== null) ask({ op: "detach", session: chosen });
  chosen = null;
  show("list");
  drawList();
}

function take(event) {
  if (event.session) {
    const at = state.sessions.findIndex((s) => s.id === event.session.id);
    if (at < 0) state.sessions.push(event.session); else state.sessions[at] = event.session;
  } else if (event.session_closed !== undefined) {
    state.sessions = state.sessions.filter((s) => s.id !== event.session_closed);
  } else if (event.projects) {
    state.projects = event.projects;
  }
  draw();
}

function receive(data) {
  const bytes = new Uint8Array(data), view = new DataView(data), kind = bytes[4];
  if (kind === JSON_FRAME) {
    const message = JSON.parse(decoder.decode(bytes.subarray(5)));
    if (message.event) return take(message.event);
    if (message.reply?.state) {
      state = message.reply.state;
      if (chosen !== null && state.sessions.some((s) => s.id === chosen)) attach();
      draw();
    }
  } else if (terminal && view.getUint32(5) === chosen) {
    if (kind === SCREEN) {
      terminal.reset();
      terminal.resize(view.getUint16(9), view.getUint16(11));
      terminal.write(bytes.subarray(13));
    } else if (kind === DATA) {
      terminal.write(bytes.subarray(9));
    }
  }
}

async function connect() {
  clearTimeout(timer);
  let device;
  try {
    const answer = await fetch("me");
    if (answer.status === 401) {
      $("lost").hidden = true;
      if (chosen !== null || !$("list").hidden) $("pair-problem").textContent = t.removed;
      chosen = null;
      return show("pair");
    }
    device = await answer.json();
  } catch {
    return again();
  }
  access = device.access;
  const s = new WebSocket(`${location.protocol === "https:" ? "wss" : "ws"}://${location.host}/ws`);
  s.binaryType = "arraybuffer";
  s.onopen = () => {
    socket = s;
    retry = 0;
    $("lost").hidden = true;
    if (chosen === null) show("list");
    ask({ op: "hello", version: 1 });
    ask({ op: "watch" });
  };
  s.onmessage = (e) => receive(e.data);
  s.onclose = () => { socket = null; again(); };
}

function again() {
  $("lost").textContent = t.lost;
  $("lost").hidden = false;
  clearTimeout(timer);
  timer = setTimeout(connect, Math.min(500 * 2 ** retry++, 15000));
}

// A phone that wakes up should not wait for the next try.
document.addEventListener("visibilitychange", () => {
  if (!document.hidden && !socket && !$("lost").hidden) { retry = 0; connect(); }
});
addEventListener("popstate", () => { if (chosen !== null) leave(); });

$("back").onclick = () => history.back();
$("pair").onsubmit = async (e) => {
  e.preventDefault();
  $("pair-problem").textContent = "";
  try {
    const answer = await fetch("pair", { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify({ code: $("code").value, name: $("name").value }) });
    if (answer.ok) { $("code").value = ""; return connect(); }
    $("pair-problem").textContent = (await answer.json()).error;
  } catch {
    $("pair-problem").textContent = t.lost;
  }
};
$("name").value = /iPhone|iPad|Android/.exec(navigator.userAgent)?.[0] ?? "";

// The keyboard of the phone stays as it is when a key here is pressed.
$("keys").onpointerdown = (e) => e.preventDefault();
$("keys").onclick = (e) => {
  const key = e.target.dataset.key;
  if (!key) return;
  type(ARROWS[key] ? `\x1b${terminal.modes.applicationCursorKeysMode ? "O" : "["}${ARROWS[key]}` : KEYS[key]);
};

const text = $("text");
text.oninput = () => { text.style.height = "auto"; text.style.height = `${text.scrollHeight + 2}px`; };
text.onkeydown = (e) => { if (e.key === "Enter" && !e.shiftKey && !e.isComposing) { e.preventDefault(); $("write").requestSubmit(); } };
$("write").onsubmit = (e) => {
  e.preventDefault();
  const message = text.value.replaceAll("\x1b", "");
  const pasted = terminal.modes.bracketedPasteMode && message.includes("\n") ? `\x1b[200~${message}\x1b[201~` : message;
  if (message && !type(pasted)) return;
  // Agents take an Enter that comes together with text for a part of it.
  setTimeout(() => type("\r"), message ? 60 : 0);
  text.value = "";
  text.oninput();
};

connect();
