//! Where Rustro keeps its files. RUSTRO_HOME moves all of them, for tests and for a second instance.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

pub fn user_home() -> PathBuf {
    std::env::var_os("HOME").or_else(|| std::env::var_os("USERPROFILE")).map_or_else(|| PathBuf::from("."), PathBuf::from)
}

pub fn home() -> PathBuf {
    if let Some(dir) = std::env::var_os("RUSTRO_HOME").filter(|d| !d.is_empty()) {
        return dir.into();
    }
    if cfg!(target_os = "macos") {
        user_home().join("Library/Application Support/Rustro")
    } else if cfg!(windows) {
        std::env::var_os("LOCALAPPDATA").map_or_else(|| user_home().join("AppData/Local"), PathBuf::from).join("Rustro")
    } else {
        std::env::var_os("XDG_STATE_HOME").map_or_else(|| user_home().join(".local/state"), PathBuf::from).join("rustro")
    }
}

/// The path without links, written as git writes it.
pub fn real(path: impl AsRef<Path>) -> io::Result<PathBuf> {
    let real = path.as_ref().canonicalize()?;
    if cfg!(windows) {
        let text = real.to_string_lossy();
        return Ok(text.strip_prefix(r"\\?\").unwrap_or(&text).replace('\\', "/").into());
    }
    Ok(real)
}

/// Creates a folder that only this user can open. The socket in it is protected by that. On Windows the folders of a user
/// are closed to other users already.
pub fn private_dir(dir: &Path) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// Replaces a file in one step, readable by this user only.
pub fn write_private(path: &Path, data: &[u8]) -> io::Result<()> {
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    let mut options = fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(&tmp)?;
    file.write_all(data)?;
    file.sync_all()?;
    fs::rename(&tmp, path)
}
