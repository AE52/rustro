//! The projects that Rustro knows.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::proto::Project;
use crate::{Result, err, paths, worktree};

#[derive(Serialize, Deserialize, Default)]
struct Saved {
    projects: Vec<Entry>,
}

#[derive(Serialize, Deserialize, Clone)]
struct Entry {
    id: String,
    path: PathBuf,
}

pub struct Store {
    file: PathBuf,
    saved: Saved,
}

impl Store {
    /// A file that cannot be read is an error, not an empty list: the next change would overwrite it.
    pub fn open(home: &Path) -> Result<Self> {
        let file = home.join("projects.json");
        let saved = match std::fs::read(&file) {
            Ok(data) => serde_json::from_slice(&data).or_else(|e| err(format!("{} cannot be read: {e}", file.display())))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Saved::default(),
            Err(e) => return Err(e.into()),
        };
        Ok(Store { file, saved })
    }

    fn save(&self) -> Result<()> {
        Ok(paths::write_private(&self.file, &serde_json::to_vec_pretty(&self.saved)?)?)
    }

    pub fn add(&mut self, path: &str) -> Result<Project> {
        let top = worktree::top(Path::new(path))?.canonicalize()?;
        if let Some(e) = self.saved.projects.iter().find(|e| e.path == top) {
            return Ok(project(e));
        }
        let id = (1..).map(|n: u32| n.to_string()).find(|id| self.saved.projects.iter().all(|e| e.id != *id)).unwrap_or_default();
        let entry = Entry { id, path: top };
        self.saved.projects.push(entry.clone());
        self.save()?;
        Ok(project(&entry))
    }

    /// Only forgets it; nothing on the disk changes.
    pub fn remove(&mut self, id: &str) -> Result<()> {
        let before = self.saved.projects.len();
        self.saved.projects.retain(|e| e.id != id);
        if self.saved.projects.len() == before { err("there is no such project") } else { self.save() }
    }

    pub fn path(&self, id: &str) -> Result<PathBuf> {
        self.saved.projects.iter().find(|e| e.id == id).map_or_else(|| err("there is no such project"), |e| Ok(e.path.clone()))
    }

    pub fn projects(&self) -> Vec<Project> {
        self.saved.projects.iter().map(project).collect()
    }
}

fn project(e: &Entry) -> Project {
    Project {
        id: e.id.clone(),
        name: e.path.file_name().map_or_else(|| "/".into(), |n| n.to_string_lossy().into_owned()),
        path: e.path.to_string_lossy().into_owned(),
        worktrees: worktree::list(&e.path).unwrap_or_default(),
    }
}
