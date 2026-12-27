//! A trial always names an isolated root explicitly. Only setup provisions it.
use evernook_storage::{
    Ledger, Result, authorize, external, pair_in, provision_private_directory,
    verify_private_directory, verify_private_file, write_private,
};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

pub const CAPTURE: &str = "trial-web-capture";
const SCOPES: [&str; 2] = ["capture", "recall"];

pub struct Trial {
    pub root: PathBuf,
    pub host: PathBuf,
    pub book: Ledger,
}

pub fn folder(path: &Path) -> Result<()> {
    if !path.try_exists()? {
        match provision_private_directory(path) {
            Err(e) if e.0 == "already_exists" => {}
            other => other?,
        }
    }
    verify_private_directory(path)
}

pub fn read_file(path: &Path, max: usize) -> Result<Vec<u8>> {
    verify_private_file(path)?;
    let mut bytes = Vec::new();
    fs::File::open(path)?
        .take((max + 1) as u64)
        .read_to_end(&mut bytes)?;
    if bytes.len() > max {
        return Err("file_too_large".into());
    }
    Ok(bytes)
}

impl Trial {
    pub fn setup(requested: &Path) -> Result<Self> {
        let root = external(requested)?;
        folder(&root)?;
        let host = root.join("trial-host");
        if !host.try_exists()? && fs::read_dir(&root)?.next().is_some() {
            return Err("dedicated_trial_directory_required".into());
        }
        folder(&host)?;
        folder(&host.join("workspace"))?;
        folder(&host.join("dsh"))?;
        let memory = root.join("memory");
        let book = if memory.try_exists()? {
            Ledger::open(memory)?
        } else {
            Ledger::create(memory)?
        };
        let trial = Self { root, host, book };
        // Serialize setup across launchers. Never rotate a non-empty credential
        // or accept an existing token with a different entry or broader scopes.
        trial.book.write(|db| {
            let mut missing = Vec::new();
            for scope in SCOPES {
                let file = trial.token_file(scope);
                if !file.try_exists()? || read_file(&file, 128)?.is_empty() {
                    missing.push(scope);
                } else {
                    trial.checked_token(db, scope)?;
                }
            }
            for scope in missing {
                let token = pair_in(db, &format!("trial-web-{scope}"), &[scope])?;
                write_private(&trial.token_file(scope), token.as_bytes())?;
            }
            Ok(())
        })?;
        Ok(trial)
    }

    pub fn open(requested: &Path) -> Result<Self> {
        let root = external(requested)?;
        verify_private_directory(&root)?;
        let host = root.join("trial-host");
        verify_private_directory(&host)?;
        let book = Ledger::open(root.join("memory"))?;
        let trial = Self { root, host, book };
        trial.book.read(|db| {
            for scope in SCOPES {
                trial.checked_token(db, scope)?;
            }
            Ok(())
        })?;
        Ok(trial)
    }

    pub fn token_file(&self, scope: &str) -> PathBuf {
        self.book.root.join(format!("trial-web-{scope}.token"))
    }

    pub fn client(&self, scope: &str, port: u16) -> Result<evernook_host::Client> {
        let token = self.book.read(|db| self.checked_token(db, scope))?;
        evernook_host::Client::new(port, &token)
    }

    fn checked_token(&self, db: &rusqlite::Connection, scope: &str) -> Result<String> {
        let invalid = "invalid_trial_pairing";
        let raw = read_file(&self.token_file(scope), 128)?;
        let token = std::str::from_utf8(&raw).map_err(|_| invalid)?.trim();
        let principal = authorize(db, token, scope).map_err(|_| invalid)?;
        if principal.scopes.len() != 1 || principal.entry != format!("trial-web-{scope}") {
            return Err(invalid.into());
        }
        Ok(token.to_owned())
    }
}
