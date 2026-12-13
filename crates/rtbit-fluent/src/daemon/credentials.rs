//! The managed daemon's admin password: generated once, kept in the OS keychain, handed to
//! `rtbit auth provision` on stdin.

use std::io::Write;
use std::process::Stdio;
use std::time::Duration;

use rtbit_ui_core::TokenStore;

use super::launch::{Launcher, StderrTail};

/// Keychain entry that holds the app's daemon password (the default `SupervisorConfig::keychain_key`).
pub const KEYCHAIN_KEY: &str = "local-daemon";
/// The admin account the app creates on its daemon.
pub const ADMIN_USERNAME: &str = "admin";

/// `rtbit auth provision` exit code: credentials already exist (WI-5410).
const EXIT_ALREADY_PROVISIONED: i32 = 4;

/// The admin password. Its `Debug` output hides the value so it can't reach a log by accident.
#[derive(Clone, PartialEq, Eq)]
pub struct AdminPassword(String);

impl AdminPassword {
    /// 32 random bytes from the OS generator, as 64 hex characters.
    pub fn generate() -> Self {
        let bytes: [u8; 32] = rand::random();
        Self(bytes.iter().map(|b| format!("{b:02x}")).collect())
    }

    pub fn expose(&self) -> &str {
        &self.0
    }

    /// Whether this has the shape [`generate`](Self::generate) makes, so nobody has ever seen it.
    #[must_use]
    pub fn is_generated(&self) -> bool {
        self.0.len() == 64
            && self
                .0
                .bytes()
                .all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
    }
}

impl std::fmt::Debug for AdminPassword {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("AdminPassword(..)")
    }
}

/// What `rtbit auth provision` reported.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProvisionOutcome {
    /// The admin account was created with our password.
    Created,
    /// Credentials already existed and were left alone.
    AlreadyProvisioned,
}

/// The password to sign in with, and how provisioning went.
#[derive(Debug)]
pub struct Provisioned {
    /// `None` when the daemon's credentials were made outside the app (a standalone install),
    /// so the generated password would not work and the user must sign in themselves.
    pub password: Option<AdminPassword>,
    pub outcome: ProvisionOutcome,
}

/// Make sure the daemon has an admin account whose password the keychain holds.
///
/// A stored password is reused, so provisioning happens once per machine. A new password is
/// stored and read back *before* `rtbit` sees it, so the app never provisions a password it
/// failed to keep.
pub fn ensure_provisioned(
    store: &impl TokenStore,
    launcher: &Launcher,
    username: &str,
    keychain_key: &str,
) -> Result<Provisioned, String> {
    let stored = store
        .load(keychain_key)
        .ok_or("the OS keychain is not available to keep the daemon password")?;
    if let Some(password) = stored {
        let password = AdminPassword(password);
        let outcome = provision(launcher, username, &password)?;
        return Ok(Provisioned {
            password: Some(password),
            outcome,
        });
    }

    let password = AdminPassword::generate();
    store
        .store(keychain_key, password.expose())
        .ok_or("could not save the daemon password in the OS keychain")?;
    if store.load(keychain_key).flatten().as_deref() != Some(password.expose()) {
        return Err("the OS keychain did not keep the daemon password".to_owned());
    }
    match provision(launcher, username, &password)? {
        ProvisionOutcome::Created => Ok(Provisioned {
            password: Some(password),
            outcome: ProvisionOutcome::Created,
        }),
        ProvisionOutcome::AlreadyProvisioned => {
            // Someone else set the daemon up; our new password is not its password.
            let _ = store.clear(keychain_key);
            Ok(Provisioned {
                password: None,
                outcome: ProvisionOutcome::AlreadyProvisioned,
            })
        }
    }
}

/// Keep a password the daemon accepted (typed in the local sign-in form after the stored one went
/// stale, or just set in Settings > Web UI) under `keychain_key`, so the next launch signs in on
/// its own. Read back like a generated one; when the keychain does not keep it, the old entry is
/// cleared too, because it is now wrong.
pub fn remember_password(
    store: &impl TokenStore,
    keychain_key: &str,
    password: &AdminPassword,
) -> Result<(), String> {
    if store.store(keychain_key, password.expose()).is_none()
        || store.load(keychain_key).flatten().as_deref() != Some(password.expose())
    {
        let _ = store.clear(keychain_key);
        return Err("the OS keychain did not keep the daemon password".to_owned());
    }
    Ok(())
}

impl AdminPassword {
    /// A password the user typed. It gets the same redacted `Debug` as a generated one.
    #[must_use]
    pub fn from_user(password: String) -> Self {
        Self(password)
    }
}

/// Run `rtbit auth provision -u <username>` with the password on stdin.
fn provision(
    launcher: &Launcher,
    username: &str,
    password: &AdminPassword,
) -> Result<ProvisionOutcome, String> {
    let mut child = launcher
        .provision_command(username)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|err| format!("could not run rtbit auth provision: {err}"))?;
    // Read on a thread so a chatty child never blocks; the password goes only to stdin.
    let stderr = StderrTail::drain(child.stderr.take());
    if let Some(mut stdin) = child.stdin.take() {
        // A write error shows up as the exit status below.
        let _ = writeln!(stdin, "{}", password.expose());
    }
    let status = child
        .wait()
        .map_err(|err| format!("rtbit auth provision did not finish: {err}"))?;
    match status.code() {
        Some(0) => Ok(ProvisionOutcome::Created),
        Some(EXIT_ALREADY_PROVISIONED) => Ok(ProvisionOutcome::AlreadyProvisioned),
        _ => {
            stderr.settle(Duration::from_millis(500));
            Err(stderr.explain(format!("rtbit auth provision failed ({status})")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{AdminPassword, KEYCHAIN_KEY, remember_password};
    use rtbit_ui_core::{MemoryStore, TokenStore};

    #[test]
    fn remember_password_stores_under_the_given_key() {
        let store = MemoryStore::default();
        let password = AdminPassword::from_user("typed-in-form".into());
        remember_password(&store, "some-key", &password).unwrap();
        assert_eq!(
            store.load("some-key").flatten().as_deref(),
            Some("typed-in-form")
        );
        assert_eq!(store.load(KEYCHAIN_KEY).flatten(), None);
    }

    /// A keychain that has an entry but refuses new writes.
    #[derive(Clone, Default)]
    struct RefusesStore(MemoryStore);

    impl TokenStore for RefusesStore {
        fn store(&self, _: &str, _: &str) -> Option<()> {
            None
        }
        fn load(&self, key: &str) -> Option<Option<String>> {
            self.0.load(key)
        }
        fn clear(&self, key: &str) -> Option<()> {
            self.0.clear(key)
        }
    }

    /// WI-5412: the daemon took the new password but the keychain did not, so the stale entry goes.
    #[test]
    fn a_failed_keychain_store_clears_the_stale_password() {
        let store = RefusesStore::default();
        store.0.store(KEYCHAIN_KEY, "old").unwrap();
        let password = AdminPassword::from_user("chosen".into());
        assert!(remember_password(&store, KEYCHAIN_KEY, &password).is_err());
        assert_eq!(store.load(KEYCHAIN_KEY).unwrap(), None);
    }

    #[test]
    fn generated_passwords_are_long_random_and_hidden_from_debug() {
        let a = AdminPassword::generate();
        let b = AdminPassword::generate();
        assert_eq!(a.expose().len(), 64);
        assert!(a.expose().bytes().all(|c| c.is_ascii_hexdigit()));
        assert!(a.is_generated());
        assert!(!AdminPassword::from_user("chosen by me".into()).is_generated());
        assert_ne!(a, b);
        assert!(!format!("{a:?}").contains(a.expose()));
    }
}
