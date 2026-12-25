//! Devices that may connect from elsewhere. A device is let in once with a short code and then has a key of its own; only
//! a hash of the key is kept here.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::server::Access;
use crate::{Error, Result, err, lock, now, paths};

/// Letters and digits that are not mistaken for each other.
const LETTERS: &[u8; 32] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const CODE_LENGTH: usize = 8;
pub const CODE_LIVES: Duration = Duration::from_secs(300);
/// After so many wrong codes the right one is void, too.
const TRIES: u32 = 5;
const MAX_DEVICES: usize = 50;

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Device {
    pub id: u32,
    pub name: String,
    pub access: Access,
    pub created: u64,
    pub seen: u64,
}

#[derive(Serialize, Deserialize, Clone)]
struct Entry {
    #[serde(flatten)]
    device: Device,
    key_hash: String,
}

#[derive(Serialize, Deserialize, Default)]
struct Saved {
    next: u32,
    devices: Vec<Entry>,
}

struct Code {
    hash: String,
    access: Access,
    until: Instant,
    tries: u32,
}

pub type Cut = Arc<dyn Fn() + Send + Sync>;

struct Inner {
    saved: Saved,
    code: Option<Code>,
    /// How to end the connections that are open, by device.
    open: HashMap<u32, Vec<(u64, Cut)>>,
    next_open: u64,
}

pub struct Devices {
    file: PathBuf,
    inner: Mutex<Inner>,
}

/// Counts as an open connection of a device for as long as it is kept.
pub struct Open {
    devices: Arc<Devices>,
    device: u32,
    number: u64,
}

impl Drop for Open {
    fn drop(&mut self) {
        if let Some(all) = lock(&self.devices.inner).open.get_mut(&self.device) {
            all.retain(|(n, _)| *n != self.number);
        }
    }
}

fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|e| Error(format!("no random numbers: {e}")))?;
    Ok(bytes)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

pub(crate) fn hash(text: &str) -> String {
    hex(&Sha256::digest(text.as_bytes()))
}

/// People type codes in small letters and with spaces or dashes.
fn plain(code: &str) -> String {
    code.chars().filter(char::is_ascii_alphanumeric).map(|c| c.to_ascii_uppercase()).collect()
}

impl Devices {
    pub fn open(home: &Path) -> Result<Self> {
        let file = home.join("devices.json");
        let saved = match std::fs::read(&file) {
            Ok(data) => serde_json::from_slice(&data).or_else(|e| err(format!("{} cannot be read: {e}", file.display())))?,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Saved::default(),
            Err(e) => return Err(e.into()),
        };
        Ok(Devices { file, inner: Mutex::new(Inner { saved, code: None, open: HashMap::new(), next_open: 0 }) })
    }

    fn save(&self, saved: &Saved) -> Result<()> {
        Ok(paths::write_private(&self.file, &serde_json::to_vec_pretty(saved)?)?)
    }

    /// A new code for one device. The code before it is void.
    pub fn new_code(&self, access: Access) -> Result<String> {
        if access == Access::Owner {
            return err("a device cannot be the owner");
        }
        // 256 is a multiple of 32, so every letter is as likely.
        let code: String = random::<CODE_LENGTH>()?.iter().map(|b| LETTERS[usize::from(b % 32)] as char).collect();
        lock(&self.inner).code = Some(Code { hash: hash(&code), access, until: Instant::now() + CODE_LIVES, tries: 0 });
        Ok(format!("{}-{}", &code[..4], &code[4..]))
    }

    /// Gives a device its key for the code. Whether the code was wrong, old or used is not told apart.
    pub fn pair(&self, code: &str, name: &str) -> Result<(Device, String)> {
        let mut inner = lock(&self.inner);
        let wrong = || err("the code is wrong or no longer valid");
        let Some(waiting) = inner.code.as_mut() else { return wrong() };
        if Instant::now() >= waiting.until {
            inner.code = None;
            return wrong();
        }
        if hash(&plain(code)) != waiting.hash {
            waiting.tries += 1;
            if waiting.tries >= TRIES {
                inner.code = None;
            }
            return wrong();
        }
        let access = waiting.access;
        inner.code = None;
        if inner.saved.devices.len() >= MAX_DEVICES {
            return err("there are too many devices; remove one first");
        }
        let name: String = name.chars().filter(|c| !c.is_control()).take(60).collect();
        let name = if name.trim().is_empty() { "device".to_owned() } else { name.trim().to_owned() };
        let key = hex(&random::<32>()?);
        // Numbers are not used again: a removed device must not be mistaken for a new one.
        inner.saved.next += 1;
        let device = Device { id: inner.saved.next, name, access, created: now(), seen: now() };
        inner.saved.devices.push(Entry { device: device.clone(), key_hash: hash(&key) });
        if let Err(e) = self.save(&inner.saved) {
            inner.saved.devices.pop();
            return Err(e);
        }
        Ok((device, key))
    }

    pub fn list(&self) -> Vec<Device> {
        lock(&self.inner).saved.devices.iter().map(|e| e.device.clone()).collect()
    }

    /// The device that a key belongs to.
    pub fn of_key(&self, key: &str) -> Option<Device> {
        let hash = hash(key);
        lock(&self.inner).saved.devices.iter().find(|e| e.key_hash == hash).map(|e| e.device.clone())
    }

    /// Lets a device in. `cut` ends its connection when the device is removed. None: the key is not known (any more).
    pub fn enter(self: &Arc<Self>, key: &str, cut: Cut) -> Option<(Device, Open)> {
        let hash = hash(key);
        let mut inner = lock(&self.inner);
        let entry = inner.saved.devices.iter_mut().find(|e| e.key_hash == hash)?;
        entry.device.seen = now();
        let device = entry.device.clone();
        // Only when it was here last; not worth an error.
        let _ = self.save(&inner.saved);
        inner.next_open += 1;
        let number = inner.next_open;
        inner.open.entry(device.id).or_default().push((number, cut));
        let open = Open { devices: self.clone(), device: device.id, number };
        Some((device, open))
    }

    /// Its key is worth nothing from now on, and what it has open ends.
    pub fn remove(&self, id: u32) -> Result<()> {
        let cuts = {
            let mut inner = lock(&self.inner);
            let Some(at) = inner.saved.devices.iter().position(|e| e.device.id == id) else { return err("there is no such device") };
            let entry = inner.saved.devices.remove(at);
            if let Err(e) = self.save(&inner.saved) {
                inner.saved.devices.insert(at, entry);
                return Err(e);
            }
            inner.open.remove(&id).unwrap_or_default()
        };
        cuts.iter().for_each(|(_, cut)| cut());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicBool, Ordering};

    use super::*;

    fn devices() -> (tempfile::TempDir, Arc<Devices>) {
        let dir = tempfile::tempdir().unwrap();
        let devices = Arc::new(Devices::open(dir.path()).unwrap());
        (dir, devices)
    }

    #[test]
    fn a_code_works_once() {
        let (dir, d) = devices();
        let code = d.new_code(Access::Talk).unwrap();
        let (device, key) = d.pair(&format!(" {} ", code.to_lowercase().replace('-', " ")), "Phone\n").unwrap();
        assert_eq!((device.name.as_str(), device.access), ("Phone", Access::Talk));
        assert!(d.pair(&code, "again").is_err());
        assert_eq!(d.of_key(&key), Some(device));
        assert!(d.of_key("").is_none() && d.of_key(&key[1..]).is_none());
        let saved = std::fs::read_to_string(dir.path().join("devices.json")).unwrap();
        assert!(!saved.contains(&key), "the key itself is not kept");
        assert_eq!(Devices::open(dir.path()).unwrap().list(), d.list());
    }

    #[test]
    fn guessing_makes_the_code_void() {
        let (_dir, d) = devices();
        let code = d.new_code(Access::Look).unwrap();
        for _ in 0..TRIES {
            assert!(d.pair("AAAA-AAAA", "x").is_err());
        }
        assert!(d.pair(&code, "x").is_err());
    }

    #[test]
    fn codes_grow_old_and_replace_each_other() {
        let (_dir, d) = devices();
        let first = d.new_code(Access::Look).unwrap();
        let second = d.new_code(Access::Look).unwrap();
        assert!(d.pair(&first, "x").is_err());
        lock(&d.inner).code.as_mut().unwrap().until = Instant::now();
        assert!(d.pair(&second, "x").is_err());
        assert!(d.new_code(Access::Owner).is_err());
    }

    #[test]
    fn removing_a_device_ends_its_connections() {
        let (_dir, d) = devices();
        let pair = || d.pair(&d.new_code(Access::Full).unwrap(), "x").unwrap();
        let ((one, key), (_, other)) = (pair(), pair());
        let cut = |flag: &Arc<AtomicBool>| -> Cut {
            let flag = flag.clone();
            Arc::new(move || flag.store(true, Ordering::SeqCst))
        };
        let (a, b, gone) = (Arc::default(), Arc::default(), Arc::default());
        let _a = d.enter(&key, cut(&a)).unwrap();
        let _b = d.enter(&other, cut(&b)).unwrap();
        drop(d.enter(&key, cut(&gone)).unwrap());
        d.remove(one.id).unwrap();
        assert_eq!((a.load(Ordering::SeqCst), b.load(Ordering::SeqCst), gone.load(Ordering::SeqCst)), (true, false, false));
        assert!(d.enter(&key, cut(&a)).is_none() && d.remove(one.id).is_err());
        assert_ne!(pair().0.id, one.id);
    }
}
