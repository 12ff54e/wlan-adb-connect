use std::env;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::PathBuf;
use tempfile::NamedTempFile;
use wlan_adb_protocol::Secret;

fn key_path() -> Result<PathBuf, String> {
    #[cfg(windows)]
    let base = env::var_os("LOCALAPPDATA").map(PathBuf::from);
    #[cfg(not(windows))]
    let base = env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")));
    Ok(base
        .ok_or("Could not locate the current user's application data directory.")?
        .join("wlan-adb-connect")
        .join("companion.key"))
}

pub fn load() -> Result<(Secret, bool), String> {
    let path = key_path()?;
    let read = || -> Result<Secret, String> {
        let text = fs::read_to_string(&path)
            .map_err(|e| format!("Could not read {}: {e}", path.display()))?;
        Secret::parse(text.trim())
            .map_err(|_| format!("Invalid setup key in {}. Restore the key or remove the file to generate a new one.", path.display()))
    };
    if path.exists() {
        return Ok((read()?, false));
    }
    let parent = path.parent().expect("key is under the user data directory");
    fs::create_dir_all(parent)
        .map_err(|e| format!("Could not create {}: {e}", parent.display()))?;
    let secret = Secret::generate()?;
    let mut file = NamedTempFile::new_in(parent)
        .map_err(|e| format!("Could not create a setup key in {}: {e}", parent.display()))?;
    file.write_all(secret.encode().as_bytes())
        .and_then(|()| file.as_file().sync_all())
        .map_err(|e| format!("Could not save {}: {e}", path.display()))?;
    match file.persist_noclobber(&path) {
        Ok(_) => Ok((secret, true)),
        Err(e) if e.error.kind() == ErrorKind::AlreadyExists => Ok((read()?, false)),
        Err(e) => Err(format!("Could not create {}: {e}", path.display())),
    }
}
