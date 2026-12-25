// Tries the phone panel in a browser: pairs, opens a session, types, loses the server, is removed.
// node crates/remote/tests/panel.mjs <the rustro program> <a folder for its files>, with playwright installed.
import { execFileSync, spawn } from "node:child_process";
import { mkdirSync, rmSync } from "node:fs";
import { resolve } from "node:path";

const pw = await import(process.env.PLAYWRIGHT ?? "playwright");
const [bin, dir] = process.argv.slice(2).map((p) => resolve(p));
const home = `${dir}/home`, repo = `${dir}/demo`;
rmSync(home, { recursive: true, force: true }); rmSync(repo, { recursive: true, force: true }); mkdirSync(repo, { recursive: true });
const env = { ...process.env, RUSTRO_HOME: home };
const git = (...a) => execFileSync("git", ["-C", repo, "-c", "user.name=T", "-c", "user.email=t@example.com", ...a]);
git("init", "-q", "-b", "main"); git("commit", "-q", "--allow-empty", "-m", "first");
const r = (...a) => execFileSync(bin, a, { env, encoding: "utf8" }).trim();
const sleep = (ms) => new Promise((f) => setTimeout(f, ms));
const serve = async () => { const p = spawn(bin, ["server"], { env, stdio: "ignore" }); for (let i = 0; i < 50; i++) { try { r("list"); return p; } catch { await sleep(100); } } throw new Error("no server"); };
let failed = 0;
const check = (name, ok, more = "") => { console.log(ok ? "ok  " : "FAIL", name, more); if (!ok) failed++; };
let server = await serve();
const port = 20000 + process.pid % 20000;
const browser = await pw.chromium.launch();
try {
  check("off at first", r("remote") === "off");
  r("remote", "on", String(port));
  r("project", "add", repo);
  const id = r("start", repo, "shell");
  const context = await browser.newContext({ ...pw.devices["iPhone 14"], defaultBrowserType: undefined, locale: "tr-TR" });
  const page = await context.newPage(), problems = [];
  page.on("pageerror", (e) => problems.push(e.message));
  page.on("console", (m) => { if (m.type() === "error" && !/401|403|ERR_CONNECTION/.test(m.text())) problems.push(m.text()); });
  await page.goto(`http://localhost:${port}/`);
  await page.waitForSelector("#pair:not([hidden])");
  await page.screenshot({ path: `${dir}/1-pair.png` });
  await page.fill("#code", "AAAA-AAAA"); await page.click("#pair button");
  await page.waitForFunction(() => document.querySelector("#pair-problem").textContent);
  check("a wrong code is refused", await page.isVisible("#pair"));
  await page.fill("#code", r("remote", "code", "talk").toLowerCase()); await page.click("#pair button");
  await page.waitForSelector("#list .row");
  await page.screenshot({ path: `${dir}/2-list.png` });
  await page.click("#list .row");
  const screen = () => page.evaluate(() => { const b = terminal.buffer.active; return Array.from({ length: b.length }, (_, i) => b.getLine(i).translateToString(true)).join("\n"); });
  const until = async (text) => { for (let i = 0; i < 80; i++) { if ((await screen()).includes(text)) return true; await sleep(100); } return false; };
  await sleep(500);
  await page.fill("#text", "echo toplam-$((40+2)) çğış; stty size"); await page.click("#write button");
  check("what is written arrives", await until("toplam-42 çğış"));
  const size = await page.evaluate(() => `${terminal.rows} ${terminal.cols}`);
  check("the program has the phone's size", await until(size), size);
  await page.fill("#text", "sleep 100"); await page.click("#write button"); await sleep(300);
  await page.click("[data-key=stop]"); await page.fill("#text", "echo son-$((1+1))"); await page.click("#write button");
  check("Ctrl-C stops a program", await until("son-2"));
  check("nothing is wider than the screen", await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth));
  await page.screenshot({ path: `${dir}/3-session.png` });
  await page.reload(); await page.waitForSelector("#list .row");
  check("the device is still known after a reload", true);
  await page.click("#list .row");
  check("the screen comes back", await until("toplam-42"));
  r("shutdown"); await page.waitForSelector("#lost:not([hidden])");
  check("a lost connection is shown", true);
  server = await serve();
  await page.waitForSelector("#lost", { state: "hidden", timeout: 20000 });
  check("it comes back by itself", (await page.innerText("#list")).length > 0);
  await sleep(300); r("remote", "remove", "1");
  await page.waitForSelector("#pair:not([hidden])", { timeout: 20000 });
  check("a removed device is out at once", true);
  await page.screenshot({ path: `${dir}/4-removed.png` });
  check("no errors in the page", problems.length === 0, problems.join(" | "));
} catch (e) { check("ran to the end", false, e.message.split("\n")[0]); }
finally { await browser.close(); try { r("shutdown"); } catch {} if (server.exitCode === null) server.kill(); }
process.exit(failed ? 1 : 0);
