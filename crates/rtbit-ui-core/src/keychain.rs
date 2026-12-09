//! Refresh-token store. The real backend is the OS keychain (Secret Service
//! on Linux, Credential Manager on Windows). When that is not available the shell asks for a password again.
//! The token is never written to a file and is never logged.

use std::sync::Mutex;

#[cfg(target_os = "linux")]
const SERVICE: &str = "dev.rusttorrent.rtbit";
#[cfg(target_os = "linux")]
const SCHEMA: &str = "dev.rusttorrent.rtbit";

/// Where a refresh token is kept between launches.
pub trait TokenStore: Clone + Send + Sync + 'static {
    /// Store the token. `None` means the keychain refused or is missing.
    fn store(&self, base_url: &str, refresh_token: &str) -> Option<()>;
    /// The stored token for this daemon, if the keychain has one.
    fn load(&self, base_url: &str) -> Option<Option<String>>;
    /// Drop the stored token. A missing entry is success.
    fn clear(&self, base_url: &str) -> Option<()>;
}

/// The platform keychain. Linux uses the Secret Service over D-Bus; Windows
/// uses Credential Manager generic credentials. Other platforms, and a machine with no keychain, return `None` so the caller
/// falls back to asking for the password. There is no plaintext fallback.
#[derive(Clone, Copy, Debug, Default)]
pub struct OsKeychain;

#[cfg(target_os = "linux")]
impl TokenStore for OsKeychain {
    fn store(&self, base_url: &str, refresh_token: &str) -> Option<()> {
        linux_call(base_url, |collection, attributes| {
            collection
                .create_item(
                    "rustTorrent refresh token",
                    attributes,
                    refresh_token.as_bytes(),
                    true,
                    "text/plain",
                )
                .map(|_| ())
                .ok()
        })
    }

    fn load(&self, base_url: &str) -> Option<Option<String>> {
        linux_call(base_url, |collection, attributes| {
            let found = collection.search_items(attributes).ok()?;
            let Some(item) = found.into_iter().next() else {
                return Some(None);
            };
            let secret = item.get_secret().ok()?;
            String::from_utf8(secret).ok().map(Some)
        })
    }

    fn clear(&self, base_url: &str) -> Option<()> {
        linux_call(base_url, |collection, attributes| {
            let found = collection.search_items(attributes).ok()?;
            for item in found {
                item.delete().ok()?;
            }
            Some(())
        })
    }
}

/// Open the default collection for one call and drop the D-Bus connection
/// afterwards. A missing bus or collection is `None`, which the shell treats
/// as "ask for the password".
#[cfg(target_os = "linux")]
fn linux_call<T>(
    base_url: &str,
    call: impl FnOnce(
        &secret_service::blocking::Collection,
        std::collections::HashMap<&str, &str>,
    ) -> Option<T>,
) -> Option<T> {
    let account = account(base_url);
    let service =
        secret_service::blocking::SecretService::connect(secret_service::EncryptionType::Dh)
            .ok()?;
    let collection = service.get_default_collection().ok()?;
    let mut attributes = std::collections::HashMap::new();
    attributes.insert("service", SERVICE);
    attributes.insert("account", account.as_str());
    attributes.insert("xdg:schema", SCHEMA);
    call(&collection, attributes)
}

#[cfg(windows)]
impl TokenStore for OsKeychain {
    fn store(&self, base_url: &str, refresh_token: &str) -> Option<()> {
        windows::store(&windows::target(base_url), refresh_token)
    }

    fn load(&self, base_url: &str) -> Option<Option<String>> {
        windows::load(&windows::target(base_url))
    }

    fn clear(&self, base_url: &str) -> Option<()> {
        windows::clear(&windows::target(base_url))
    }
}

/// Windows Credential Manager, through the `Cred*W` calls. Each daemon origin
/// is one generic credential named `rustTorrent/<origin>`, persisted for the
/// local machine and user (not roamed). The secret is never logged.
#[cfg(windows)]
mod windows {
    use windows_sys::Win32::Foundation::{ERROR_NOT_FOUND, GetLastError};
    use windows_sys::Win32::Security::Credentials::{
        CRED_PERSIST_LOCAL_MACHINE, CRED_TYPE_GENERIC, CREDENTIALW, CredDeleteW, CredFree,
        CredReadW, CredWriteW,
    };

    /// Prefix of every target name this app writes.
    const PREFIX: &str = "rustTorrent/";
    /// Credential Manager's limit on a generic credential's blob.
    const MAX_BLOB: usize = 5 * 512;

    /// The credential target for one daemon origin.
    pub(super) fn target(base_url: &str) -> String {
        format!("{PREFIX}{}", super::account(base_url))
    }

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    pub(super) fn store(target: &str, secret: &str) -> Option<()> {
        let mut blob = secret.as_bytes().to_vec();
        if blob.len() > MAX_BLOB {
            zero(&mut blob);
            return None;
        }
        let mut target = wide(target);
        let mut user = wide("rustTorrent");
        // SAFETY: every field is plain data; an all-zero CREDENTIALW is the
        // documented empty value, and the fields we need are set below.
        let mut credential: CREDENTIALW = unsafe { std::mem::zeroed() };
        credential.Type = CRED_TYPE_GENERIC;
        credential.TargetName = target.as_mut_ptr();
        credential.UserName = user.as_mut_ptr();
        credential.Persist = CRED_PERSIST_LOCAL_MACHINE;
        credential.CredentialBlobSize = u32::try_from(blob.len()).ok()?;
        credential.CredentialBlob = blob.as_mut_ptr();
        // SAFETY: `credential` and the buffers it points to outlive the call;
        // CredWriteW copies them and keeps no pointer.
        let ok = unsafe { CredWriteW(&credential, 0) } != 0;
        zero(&mut blob);
        ok.then_some(())
    }

    pub(super) fn load(target: &str) -> Option<Option<String>> {
        let target = wide(target);
        let mut found: *mut CREDENTIALW = std::ptr::null_mut();
        // SAFETY: `target` is NUL-terminated; on success `found` points to a
        // buffer we own and free with CredFree below.
        if unsafe { CredReadW(target.as_ptr(), CRED_TYPE_GENERIC, 0, &mut found) } == 0 {
            // SAFETY: no precondition.
            return (unsafe { GetLastError() } == ERROR_NOT_FOUND).then_some(None);
        }
        // SAFETY: CredReadW succeeded, so `found` is a valid CREDENTIALW whose
        // blob is `CredentialBlobSize` bytes (or null when empty).
        let secret = unsafe {
            let credential = &*found;
            let len = credential.CredentialBlobSize as usize;
            let blob = if credential.CredentialBlob.is_null() || len == 0 {
                &mut [][..]
            } else {
                std::slice::from_raw_parts_mut(credential.CredentialBlob, len)
            };
            let secret = std::str::from_utf8(blob).ok().map(str::to_owned);
            zero(blob);
            secret
        };
        // SAFETY: `found` came from CredReadW and is freed once.
        unsafe { CredFree(found.cast()) };
        secret.map(Some)
    }

    pub(super) fn clear(target: &str) -> Option<()> {
        let target = wide(target);
        // SAFETY: `target` is NUL-terminated and outlives the call.
        if unsafe { CredDeleteW(target.as_ptr(), CRED_TYPE_GENERIC, 0) } != 0 {
            return Some(());
        }
        // A missing entry is success, as on Linux.
        // SAFETY: no precondition.
        (unsafe { GetLastError() } == ERROR_NOT_FOUND).then_some(())
    }

    /// Overwrite a buffer that held a secret, in a way the optimiser keeps.
    fn zero(buf: &mut [u8]) {
        for byte in buf.iter_mut() {
            // SAFETY: `byte` is a valid, aligned &mut u8.
            unsafe { std::ptr::write_volatile(byte, 0) };
        }
        std::sync::atomic::compiler_fence(std::sync::atomic::Ordering::SeqCst);
    }

    #[cfg(test)]
    mod tests {
        use super::super::{OsKeychain, TokenStore};

        /// A per-test origin so parallel tests and old runs don't collide.
        fn origin(name: &str) -> String {
            format!("http://wi5418-test.invalid/{name}/{}", std::process::id())
        }

        #[test]
        fn round_trips() {
            let url = origin("round-trip");
            OsKeychain.store(&url, "refresh-1").unwrap();
            assert_eq!(OsKeychain.load(&url).unwrap().as_deref(), Some("refresh-1"));
            // The trailing slash is the same origin, as on Linux.
            assert_eq!(
                OsKeychain.load(&format!("{url}/")).unwrap().as_deref(),
                Some("refresh-1")
            );
            OsKeychain.clear(&url).unwrap();
        }

        #[test]
        fn overwrites() {
            let url = origin("overwrite");
            OsKeychain.store(&url, "refresh-1").unwrap();
            OsKeychain.store(&url, "refresh-2").unwrap();
            assert_eq!(OsKeychain.load(&url).unwrap().as_deref(), Some("refresh-2"));
            OsKeychain.clear(&url).unwrap();
        }

        #[test]
        fn deletes() {
            let url = origin("delete");
            OsKeychain.store(&url, "refresh-1").unwrap();
            OsKeychain.clear(&url).unwrap();
            assert_eq!(OsKeychain.load(&url).unwrap(), None);
            // Clearing again is still success.
            OsKeychain.clear(&url).unwrap();
        }

        #[test]
        fn a_missing_key_is_none_not_an_error() {
            let url = origin("missing");
            assert_eq!(OsKeychain.load(&url).unwrap(), None);
            assert!(OsKeychain.load(&origin("other")).unwrap().is_none());
        }

        #[test]
        fn target_names_are_namespaced() {
            assert_eq!(
                super::target("http://127.0.0.1:3030/"),
                "rustTorrent/http://127.0.0.1:3030"
            );
        }
    }
}

/// No OS keychain on this platform. The shell asks for the password.
#[cfg(not(any(target_os = "linux", windows)))]
impl TokenStore for OsKeychain {
    fn store(&self, _: &str, _: &str) -> Option<()> {
        None
    }

    fn load(&self, _: &str) -> Option<Option<String>> {
        None
    }

    fn clear(&self, _: &str) -> Option<()> {
        None
    }
}

fn account(base_url: &str) -> String {
    base_url.trim().trim_end_matches('/').to_owned()
}

/// In-memory store for tests. It never touches the OS keychain.
#[derive(Clone, Default)]
pub struct MemoryStore {
    inner: std::sync::Arc<Mutex<Option<(String, String)>>>,
}

impl TokenStore for MemoryStore {
    fn store(&self, base_url: &str, refresh_token: &str) -> Option<()> {
        *self.inner.lock().unwrap_or_else(|err| err.into_inner()) =
            Some((account(base_url), refresh_token.to_owned()));
        Some(())
    }

    fn load(&self, base_url: &str) -> Option<Option<String>> {
        let guard = self.inner.lock().unwrap_or_else(|err| err.into_inner());
        Some(
            guard
                .as_ref()
                .and_then(|(stored, token)| (stored == &account(base_url)).then(|| token.clone())),
        )
    }

    fn clear(&self, base_url: &str) -> Option<()> {
        let mut guard = self.inner.lock().unwrap_or_else(|err| err.into_inner());
        if guard
            .as_ref()
            .is_some_and(|(stored, _)| stored == &account(base_url))
        {
            *guard = None;
        }
        Some(())
    }
}

#[cfg(test)]
mod tests {
    use super::{MemoryStore, TokenStore};

    #[test]
    fn memory_store_round_trips_and_clears() {
        let store = MemoryStore::default();
        assert_eq!(store.load("http://127.0.0.1:3030/").unwrap(), None);
        store.store("http://127.0.0.1:3030/", "refresh-1").unwrap();
        assert_eq!(
            store.load("http://127.0.0.1:3030").unwrap().as_deref(),
            Some("refresh-1")
        );
        // A different origin does not see it.
        assert_eq!(store.load("http://127.0.0.1:9").unwrap(), None);
        store.clear("http://127.0.0.1:3030").unwrap();
        assert_eq!(store.load("http://127.0.0.1:3030").unwrap(), None);
    }

    /// A store that refuses every call, the way a missing keychain does.
    #[derive(Clone, Copy)]
    struct Closed;

    impl TokenStore for Closed {
        fn store(&self, _: &str, _: &str) -> Option<()> {
            None
        }
        fn load(&self, _: &str) -> Option<Option<String>> {
            None
        }
        fn clear(&self, _: &str) -> Option<()> {
            None
        }
    }

    #[test]
    fn a_closed_store_does_not_yield_a_token() {
        assert!(Closed.load("http://127.0.0.1:3030").is_none());
    }
}
