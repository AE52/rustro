# Rustro

**Run many coding agents side by side, each in its own git worktree.** Rustro is a native app written in Rust: no
Electron, no browser engine. The terminals live in a small server, so agents keep working when the window is closed.

> Early work in progress. The server and the command line work today; the desktop app and remote access are being built
> in the open. Follow the [issues](https://github.com/AE52/rustro/issues).

## What works

- **A worktree for each job.** Every agent gets its own folder and branch. Work that is not committed is never removed
  by accident.
- **Sessions that stay.** Close the client and come back: the whole screen is there, history included.
- **Any terminal agent.** Claude Code, Codex, Gemini, OpenCode, Aider, or a plain shell.
- **Access levels in the core.** A client may look, type, or start programs. Every request is checked in one place,
  whichever way it came.
- **Slow clients slow nobody down.** One that falls behind gets the current screen instead of a backlog.

## Try it

You need Rust and git, on macOS or Linux.

```sh
cargo build --release
./target/release/rustro server &

rustro=./target/release/rustro
$rustro project add ~/code/my-project     # prints the project's number
$rustro worktree new 1 fix-login          # prints the new folder
$rustro start <folder> claude "Fix the login bug"
$rustro list
$rustro wait 1
```

`rustro help` lists all commands. Add `--json` for output that programs read.

## How it is built

| Part | What it does |
| --- | --- |
| `crates/core` | Terminals, agents, worktrees, access levels and the protocol |
| `crates/cli` | `rustro`: the server and the command line |

The server listens on a socket in a folder that only you can open. It opens no network port.

## Licence

[MIT](LICENSE). Rustro is an independent project and is not affiliated with any of the agents it runs.
