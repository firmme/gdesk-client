//! A lease is held until rollback completes. A process crash releases the
//! OS lock but leaves the original placement for the next user process.
use anyhow::Result;
use std::{fs::File, path::{Path, PathBuf}, io::Write};

pub(crate) struct Lease {
    path: PathBuf,
    file: File,
}

fn directory() -> PathBuf { crate::identity::home().join("session-layouts") }

impl Lease {
    pub fn save(kind: &str, value: &impl serde::Serialize) -> Result<Self> {
        Self::save_in(&directory(), kind, value)
    }

    fn save_in(dir: &Path, kind: &str, value: &impl serde::Serialize) -> Result<Self> {
        std::fs::create_dir_all(dir)?;
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        tmp.as_file().try_lock()?;
        tmp.write_all(&serde_json::to_vec(value)?)?;
        tmp.as_file().sync_data()?;
        let path = dir.join(format!("{kind}-{:032x}.json", rand::random::<u128>()));
        let file = tmp.persist_noclobber(&path)?;
        Ok(Self { path, file })
    }

    pub fn clear(self) -> bool {
        match std::fs::remove_file(&self.path) {
            Ok(()) => true,
            Err(error) => error.kind() == std::io::ErrorKind::NotFound,
        }
    }
}

pub(crate) fn recover<T: serde::de::DeserializeOwned>(kind: &str, apply: impl FnMut(T) -> bool) -> bool {
    recover_in(&directory(), kind, apply)
}

fn recover_in<T: serde::de::DeserializeOwned>(dir: &Path, kind: &str, mut apply: impl FnMut(T) -> bool) -> bool {
    let entries = match dir.read_dir() {
        Ok(entries) => entries,
        Err(error) => return error.kind() == std::io::ErrorKind::NotFound,
    };
    let mut complete = true;
    let prefix = format!("{kind}-");
    for entry in entries.flatten() {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if !name.starts_with(&prefix) || !name.ends_with(".json")
            || !entry.file_type().is_ok_and(|ty| ty.is_file()) { continue; }
        let path = entry.path();
        let Ok(file) = File::options().read(true).write(true).open(&path) else {
            if path.exists() { complete = false; }
            continue;
        };
        // A live lease belongs to an active session. Never replay it.
        if file.try_lock().is_err() { continue; }
        if !file.metadata().is_ok_and(|m| m.len() <= 16384) { continue; }
        let lease = Lease { path, file };
        if let Ok(record) = serde_json::from_reader(&lease.file)
            && apply(record) { complete &= lease.clear(); } else { complete = false; }
    }
    complete
}

#[test]
fn only_orphaned_records_are_replayed_and_failures_retry() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let lease = Lease::save_in(dir.path(), "window", &42u32)?;
    assert!(recover_in(dir.path(), "window", |_: u32| panic!("live session")));
    drop(lease);
    let mut seen = vec![];
    for success in [false, true, true] {
        assert_eq!(recover_in(dir.path(), "window", |n: u32| { seen.push(n); success }), success);
    }
    assert_eq!(seen, [42, 42]);
    Ok(())
}
