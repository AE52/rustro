# Rustro

**Run many coding agents side by side, each in its own git worktree.** Rustro is a native app written in Rust: no
Electron, no browser engine. The terminals live in a small server, so agents keep working when the window is closed.

> Early work. It is used and tested on macOS and Linux; there is no release yet. Follow the
> [issues](https://github.com/AE52/rustro/issues).

## What it does

- **A worktree for each job.** Every agent gets its own folder and branch. Work that is not committed is never removed
  by accident.
- **Sessions that stay.** Close the window and come back: the whole screen is there, history included. After a restart
  of the computer the sessions are still listed, and a conversation with Claude Code can be gone on with.
- **Any terminal agent.** Claude Code, Codex, Gemini, OpenCode, Aider, or a plain shell.
- **Know who needs you.** Claude Code says itself through its hooks whether it works, waits or is done; the others are
  read from their titles. The app tells you with a notification.
- **From change to pull request.** See what an agent changed, choose files, commit, push, and open a pull request.
- **From your phone.** Pair a device with a one-time code and watch or answer your agents in the browser.
- **Setup commands, approved first.** What a repository wants to run in new worktrees (`.rustro/setup`) is shown to you
  before it runs, and again whenever it changes.

## Try it

You need Rust and git, on macOS or Linux. On Linux the app also needs a Vulkan driver and
[these packages](.github/workflows/ci.yml).

```sh
cargo build --release
./target/release/rustro-app
```

The app starts the server by itself. The command line does the same things:

```sh
rustro=./target/release/rustro
$rustro project add ~/code/my-project     # prints the project's number
$rustro worktree new 1 fix-login          # prints the new folder
$rustro start <folder> claude "Fix the login bug"
$rustro wait 1
$rustro show 1
```

`rustro help` lists all commands. Add `--json` for output that programs read.

## Remote access

It is off until you turn it on, and the server only ever listens on your own machine. Bring your own way in, such as
Tailscale or a Cloudflare tunnel, and tell Rustro the name it has there:

```sh
rustro remote on 7420 my-computer.example.ts.net
rustro remote code talk      # a code for one device; valid for five minutes
```

A device may **look**, **talk** (type into sessions) or have **full** access (start programs, too). Every request is
checked in one place, whichever way it came. `rustro remote devices` lists the devices, and a removed one is out at once.

## How it is built

| Part | What it does |
| --- | --- |
| `crates/core` | Terminals, agents, worktrees, access levels and the protocol |
| `crates/cli` | `rustro`: the server and the command line |
| `crates/remote` | The way in for other devices, and the panel they show |
| `crates/app` | The desktop app, drawn with [GPUI](https://www.gpui.rs) |

The server listens on a socket in a folder that only you can open.

## Licence

[MIT](LICENSE). Rustro is an independent project and is not affiliated with any of the agents it runs.
