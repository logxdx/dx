//! The tokens Kotlin hands to Rust, kept in memory only.
//!
//! Kotlin owns the stored key (Android Keystore). At every engine start it hands each saved key here through
//! `nativeSetDebridToken`. Rust never writes one to disk, to a snapshot or to a log. `Token` has no `Debug` text of its
//! own beyond a placeholder, so a stray `{:?}` cannot leak it.

use std::collections::HashMap;
use std::fmt;
use std::sync::LazyLock;

use parking_lot::Mutex;

use super::Service;

/// An API key. Opaque; read it only with [`Token::expose`] at the point of building a request.
#[derive(Clone, PartialEq, Eq)]
pub struct Token(String);

impl Token {
    pub fn new(s: impl Into<String>) -> Token {
        Token(s.into())
    }

    /// The key text. Call only when putting it into a request.
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Token {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Token([key])")
    }
}

#[derive(Default)]
pub struct Tokens {
    map: Mutex<HashMap<Service, Token>>,
}

impl Tokens {
    /// Set a service's key. An empty or blank key forgets it. Returns true when a key was forgotten or replaced
    /// by nothing, so the caller can cancel that service's jobs in the same step (a later part does).
    pub fn set(&self, service: Service, key: &str) -> bool {
        let key = key.trim();
        let mut m = self.map.lock();
        if key.is_empty() {
            m.remove(&service).is_some()
        } else {
            m.insert(service, Token::new(key));
            false
        }
    }

    pub fn get(&self, service: Service) -> Option<Token> {
        self.map.lock().get(&service).cloned()
    }

    pub fn has(&self, service: Service) -> bool {
        self.map.lock().contains_key(&service)
    }
}

/// The process-wide registry. Tokens belong to the process, not to one engine, so a restart of the engine inside the
/// same process keeps them and a new process starts empty until Kotlin hands them over.
pub static TOKENS: LazyLock<Tokens> = LazyLock::new(Tokens::default);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn set_get_forget() {
        let t = Tokens::default();
        assert!(t.get(Service::TorBox).is_none());
        assert!(!t.set(Service::TorBox, "  abc  "));
        assert_eq!(t.get(Service::TorBox).unwrap().expose(), "abc");
        assert!(!t.has(Service::AllDebrid));
        assert!(t.set(Service::TorBox, ""));
        assert!(!t.has(Service::TorBox));
        assert!(!t.set(Service::TorBox, "   "));
    }

    #[test]
    fn debug_never_shows_the_key() {
        let s = format!("{:?}", Token::new("super-secret"));
        assert!(!s.contains("super-secret"));
    }
}
