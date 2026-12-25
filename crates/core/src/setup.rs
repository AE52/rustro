//! What a repository wants to be run in a new worktree, from its file `.rustro/setup`. That is code of the repository, so
//! it only runs after the user has seen and approved exactly this text for this project.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use crate::devices::hash;
use crate::{Result, err, lock, paths};

pub const FILE: &str = ".rustro/setup";
const MAX: u64 = 64 << 10;

pub struct Approved {
    file: PathBuf,
    /// Hashes of a project's folder and a text.
    known: Mutex<BTreeSet<String>>,
}

impl Approved {
    pub fn open(home: &Path) -> Result<Self> {
        let file = home.join("approved.json");
        let known = match std::fs::read(&file) {
            Ok(data) => serde_json::from_slice(&data)?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeSet::new(),
            Err(e) => return Err(e.into()),
        };
        Ok(Approved { file, known: Mutex::new(known) })
    }

    pub fn has(&self, project: &Path, text: &str) -> bool {
        lock(&self.known).contains(&key(project, text))
    }

    pub fn add(&self, project: &Path, text: &str) -> Result<()> {
        let mut known = lock(&self.known);
        known.insert(key(project, text));
        Ok(paths::write_private(&self.file, &serde_json::to_vec_pretty(&*known)?)?)
    }
}

fn key(project: &Path, text: &str) -> String {
    hash(&format!("{}\0{text}", project.display()))
}

/// The text of a worktree's file. None: there is none.
pub fn read(worktree: &Path) -> Result<Option<String>> {
    let top = worktree.canonicalize()?;
    let file = match top.join(FILE).canonicalize() {
        Ok(file) => file,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    // A link must not show files from elsewhere to a device that may only look.
    let about = file.metadata()?;
    if !file.starts_with(&top) || !about.is_file() || about.len() > MAX {
        return err(format!("{FILE} is not a small file of the worktree"));
    }
    let text = std::fs::read_to_string(&file).or_else(|_| err(format!("{FILE} is not text")))?;
    if text.chars().any(is_hidden) {
        return err(format!("{FILE} has characters that cannot be seen"));
    }
    Ok(Some(text).filter(|t| !t.trim().is_empty()))
}

/// Characters that make a text look different from what a shell reads.
fn is_hidden(c: char) -> bool {
    (c.is_control() && !matches!(c, '\n' | '\t'))
        || matches!(c, '\u{ad}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{2028}'..='\u{202e}' | '\u{2060}'..='\u{206f}' | '\u{feff}' | '\u{e0000}'..='\u{e007f}')
}

/// The first command that goes wrong ends it. On Windows PowerShell runs the text.
pub fn command(text: &str) -> Vec<String> {
    if cfg!(windows) {
        return ["powershell.exe", "-NoProfile", "-Command", &format!("$ErrorActionPreference = 'Stop'; {text}")].map(String::from).to_vec();
    }
    ["/bin/sh", "-e", "-c", text].map(String::from).to_vec()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_plain_file_of_the_worktree_is_read() {
        let dir = tempfile::tempdir().unwrap();
        let tree = dir.path().join("tree");
        std::fs::create_dir_all(tree.join(".rustro")).unwrap();
        let file = tree.join(FILE);
        assert_eq!(read(&tree).unwrap(), None);
        for (text, good) in [("bun install\n\techo ğ\n", true), ("echo a\u{202e}b", false), ("echo a\rrm b", false), ("a\u{200b}b", false)] {
            std::fs::write(&file, text).unwrap();
            assert_eq!(read(&tree).is_ok(), good, "{text:?}");
        }
        std::fs::write(&file, " \n").unwrap();
        assert_eq!(read(&tree).unwrap(), None);
        std::fs::remove_file(&file).unwrap();
        std::fs::write(dir.path().join("secret"), "x").unwrap();
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("../../secret", &file).unwrap();
            assert!(read(&tree).is_err());
        }
    }

    #[test]
    fn a_text_is_approved_for_one_project() {
        let dir = tempfile::tempdir().unwrap();
        let (a, b) = (Path::new("/a"), Path::new("/b"));
        Approved::open(dir.path()).unwrap().add(a, "make").unwrap();
        let known = Approved::open(dir.path()).unwrap();
        assert!(known.has(a, "make") && !known.has(b, "make") && !known.has(a, "make x"));
    }
}
