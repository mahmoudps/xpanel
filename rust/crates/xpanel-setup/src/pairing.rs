//! Who may use the page. It answers the network before the server has an owner, so only the code
//! shown in the terminal opens it: whoever reads that terminal is already root here.

use rand::RngExt as _;
use sha2::{Digest, Sha256};

/// No letter or digit that reads like another one.
const LETTERS: &[u8] = b"23456789ABCDEFGHJKMNPQRSTUVWXYZ";
pub const COOKIE: &str = "__Host-xpanel-setup";

type Print = [u8; 32];

fn print_of(text: &str) -> Print {
    Sha256::digest(text.as_bytes()).into()
}

/// Compares two digests in a time that tells nothing about where they differ.
fn same(a: &Print, b: &Print) -> bool {
    a.iter().zip(b).fold(0u8, |diff, (x, y)| diff | (x ^ y)) == 0
}

pub struct Pairing {
    code: String,
    sessions: Vec<Print>,
}

impl Pairing {
    pub fn new() -> Self {
        Self {
            code: new_code(),
            sessions: Vec::new(),
        }
    }

    /// The code to show now. Each one opens one browser.
    pub fn code(&self) -> &str {
        &self.code
    }

    /// The new session's token for the right code, which is then used up; none for a wrong one.
    pub fn pair(&mut self, given: &str) -> Option<String> {
        let plain = |code: &str| {
            code.chars()
                .filter(char::is_ascii_alphanumeric)
                .collect::<String>()
                .to_ascii_uppercase()
        };
        if !same(&print_of(&plain(given)), &print_of(&plain(&self.code))) {
            return None;
        }
        self.code = new_code();
        let token: String = {
            let mut rng = rand::rng();
            (0..32)
                .map(|_| format!("{:02x}", rng.random::<u8>()))
                .collect()
        };
        self.sessions.push(print_of(&token));
        Some(token)
    }

    pub fn knows(&self, token: &str) -> bool {
        let print = print_of(token);
        self.sessions
            .iter()
            .fold(false, |known, held| known | same(held, &print))
    }
}

fn new_code() -> String {
    let mut rng = rand::rng();
    let mut code: String = (0..8)
        .map(|_| char::from(LETTERS[rng.random_range(0..LETTERS.len())]))
        .collect();
    code.insert(4, '-');
    code
}

/// The session token a `Cookie` header carries.
pub fn token_of(cookies: &str) -> Option<&str> {
    cookies
        .split(';')
        .filter_map(|pair| pair.trim().split_once('='))
        .find_map(|(name, value)| (name == COOKIE).then_some(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_code_opens_one_browser_and_then_is_another() {
        let mut pairing = Pairing::new();
        let code = pairing.code().to_owned();
        assert_eq!(code.len(), 9);
        assert!(pairing.pair("").is_none());
        assert!(pairing.pair("AAAA-AAAA").is_none());
        assert_eq!(pairing.code(), code, "a wrong code changes nothing");
        let token = pairing
            .pair(&code.to_lowercase().replace('-', " "))
            .unwrap();
        assert!(pairing.knows(&token));
        assert!(!pairing.knows(""));
        assert_ne!(pairing.code(), code);
        assert!(pairing.pair(&code).is_none(), "a used code opens nothing");
        let next = pairing.code().to_owned();
        let second = pairing.pair(&next).unwrap();
        assert!(pairing.knows(&token) && pairing.knows(&second) && token != second);
    }

    #[test]
    fn the_session_is_read_from_its_own_cookie_alone() {
        assert_eq!(token_of("a=1; __Host-xpanel-setup=abc; b=2"), Some("abc"));
        assert_eq!(token_of("xpanel-setup=abc"), None);
        assert_eq!(token_of(""), None);
    }
}
