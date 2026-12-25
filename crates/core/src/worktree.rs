//! Git worktrees: each agent works in a folder and on a branch of its own. Git is always started without a shell, and
//! nothing that comes from a client can be taken for an option.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::proto::{Change, Worktree};
use crate::{Result, err, paths};

const MAX_TEXT: usize = 4 << 20;

fn git(dir: &Path, args: &[&str]) -> Result<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "core.quotePath=false"])
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .env("LC_ALL", "C")
        .output()?;
    // `git diff --no-index` ends with 1 when there is a difference.
    if out.status.success() || (args.contains(&"--no-index") && out.status.code() == Some(1)) {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        err(String::from_utf8_lossy(&out.stderr).trim().trim_start_matches("fatal: ").to_owned())
    }
}

/// The top folder of the repository that a path is in.
pub fn top(path: &Path) -> Result<PathBuf> {
    let text = git(path, &["rev-parse", "--show-toplevel"])?;
    Ok(PathBuf::from(text.trim_end_matches('\n')))
}

pub fn list(project: &Path) -> Result<Vec<Worktree>> {
    let text = git(project, &["worktree", "list", "--porcelain", "-z"])?;
    let mut out: Vec<Worktree> = vec![];
    let mut gone = false;
    for field in text.split('\0') {
        if let Some(path) = field.strip_prefix("worktree ") {
            gone = false;
            out.push(Worktree { path: path.into(), branch: None, main: out.is_empty() });
        } else if let (Some(branch), Some(last)) = (field.strip_prefix("branch refs/heads/"), out.last_mut()) {
            last.branch = Some(branch.into());
        } else if field.starts_with("prunable") && !gone {
            gone = true;
            out.pop();
        }
    }
    Ok(out)
}

/// A name that is a folder and a branch: letters, digits, dots, dashes and underscores.
pub fn clean_name(name: &str) -> Result<String> {
    let mut out = String::new();
    for c in name.trim().chars() {
        let c = if c.is_alphanumeric() || matches!(c, '_' | '.') { c } else { '-' };
        if !(matches!(c, '-' | '.') && out.ends_with(c)) {
            out.push(c);
        }
    }
    let out: String = out.trim_matches(['-', '.']).chars().take(80).collect();
    let out = out.trim_end_matches(['-', '.']).to_owned();
    if out.is_empty() || out.ends_with(".lock") { err("this name cannot be used for a branch") } else { Ok(out) }
}

/// A new branch in a new folder under `root`.
pub fn create(project: &Path, root: &Path, name: &str, base: Option<&str>) -> Result<Worktree> {
    let name = clean_name(name)?;
    let folder = project.file_name().map_or_else(|| "project".into(), |n| n.to_string_lossy().into_owned());
    let path = root.join(folder).join(&name);
    if path.exists() {
        return err(format!("{} already exists", path.display()));
    }
    let base = base.filter(|b| !b.is_empty()).unwrap_or("HEAD");
    let commit = git(project, &["rev-parse", "--verify", "--quiet", "--end-of-options", &format!("{base}^{{commit}}")])
        .or_else(|_| err(format!("there is no commit {base}")))?;
    std::fs::create_dir_all(path.parent().unwrap_or(root))?;
    let at = path.to_string_lossy().into_owned();
    git(project, &["worktree", "add", "--no-track", "-b", &name, "--", &at, commit.trim()])?;
    Ok(Worktree { path: paths::real(&path)?.to_string_lossy().into_owned(), branch: Some(name), main: false })
}

/// Removes the folder; the branch stays. Work that is not committed is only given up with `force`.
pub fn remove(project: &Path, path: &str, force: bool) -> Result<()> {
    match list(project)?.iter().find(|w| w.path == path) {
        None => return err("this is not a worktree of the project"),
        Some(w) if w.main => return err("the project's own folder is not removed"),
        Some(_) => {}
    }
    if !force && !changes(Path::new(path))?.is_empty() {
        return err("the worktree has changes that are not committed");
    }
    let mut args = vec!["worktree", "remove"];
    if force {
        args.push("--force");
    }
    git(project, &[&args[..], &["--", path]].concat()).map(drop)
}

pub fn changes(path: &Path) -> Result<Vec<Change>> {
    let text = git(path, &["status", "--porcelain=v1", "-z", "--untracked-files=all"])?;
    let mut fields = text.split('\0');
    let mut out = vec![];
    while let Some(field) = fields.next() {
        let (Some(state), Some(file)) = (field.get(..2), field.get(3..)) else { continue };
        if state.contains(['R', 'C']) {
            fields.next(); // the old name
        }
        out.push(Change { path: file.into(), state: state.into() });
    }
    Ok(out)
}

/// Commits the files as they are now, whole. What else is staged stays staged.
pub fn commit(path: &Path, files: &[String], message: &str) -> Result<()> {
    if message.trim().is_empty() {
        return err("the message is empty");
    }
    let all = git(path, &["status", "--porcelain=v1", "-z", "--untracked-files=all"])?;
    let (mut args, mut unstaged) = (vec![], vec![]);
    let mut fields = all.split('\0');
    while let Some(field) = fields.next() {
        let (Some(state), Some(file)) = (field.get(..2), field.get(3..)) else { continue };
        let old = if state.contains(['R', 'C']) { fields.next() } else { None };
        if files.iter().any(|f| f == file) {
            args.push(file);
            if !state.ends_with(' ') {
                unstaged.push(file);
            }
            // A file that has moved is also gone from where it was.
            args.extend(old.filter(|_| state.contains('R')));
        }
    }
    if args.is_empty() || files.iter().any(|f| !args.contains(&f.as_str())) {
        return err("these files have not changed");
    }
    // Git does not find a file here that is gone and staged as gone.
    if !unstaged.is_empty() {
        git(path, &[&["--literal-pathspecs", "add", "--all", "--"], &unstaged[..]].concat())?;
    }
    git(path, &[&["--literal-pathspecs", "commit", "--quiet", "--cleanup=strip", "-m", message, "--only", "--"], &args[..]].concat()).map(drop)
}

fn branch(path: &Path) -> Result<String> {
    git(path, &["symbolic-ref", "--quiet", "--short", "HEAD"]).map(|b| b.trim().to_owned()).or_else(|_| err("no branch is checked out here"))
}

/// Never by force: what others have pushed stays.
pub fn push(path: &Path) -> Result<()> {
    let branch = branch(path)?;
    let remote = git(path, &["config", "--get", &format!("branch.{branch}.remote")]).unwrap_or_default();
    let remote = Some(remote.trim()).filter(|r| !r.is_empty() && *r != ".").unwrap_or("origin");
    let name = format!("refs/heads/{branch}");
    git(path, &["push", "--quiet", "--set-upstream", "--", remote, &format!("{name}:{name}")]).map(drop)
}

pub fn pull_request(path: &Path, title: &str, body: &str) -> Result<String> {
    let branch = branch(path)?;
    let text = if title.trim().is_empty() { vec!["--fill".to_owned()] } else { vec![format!("--title={title}"), format!("--body={body}")] };
    let out = Command::new("gh")
        .args(["pr", "create", &format!("--head={branch}")])
        .args(text)
        .current_dir(path)
        .env("GH_PROMPT_DISABLED", "1")
        .stdin(std::process::Stdio::null())
        .output();
    match out {
        Ok(out) if out.status.success() => {
            let text = String::from_utf8_lossy(&out.stdout).into_owned();
            text.lines()
                .rev()
                .find(|l| l.starts_with("https://"))
                .map_or_else(|| err("gh did not say where the pull request is"), |l| Ok(l.to_owned()))
        }
        Ok(out) => err(String::from_utf8_lossy(&out.stderr).trim().to_owned()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => err("the gh command is not installed: https://cli.github.com"),
        Err(e) => Err(e.into()),
    }
}

/// What has changed in one file since the last commit. Only a file that `changes` names is read.
pub fn diff(path: &Path, file: &str) -> Result<String> {
    let Some(change) = changes(path)?.into_iter().find(|c| c.path == file) else { return err("this file has not changed") };
    let mut text = if change.state == "??" {
        git(path, &["diff", "--no-ext-diff", "--no-textconv", "--no-index", "--", "/dev/null", file])?
    } else {
        git(path, &["--literal-pathspecs", "diff", "--no-ext-diff", "--no-textconv", "HEAD", "--", file])?
    };
    if text.len() > MAX_TEXT {
        text.truncate(text.floor_char_boundary(MAX_TEXT));
        text.push_str("\n…");
    }
    Ok(text)
}
