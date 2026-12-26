//! Invite links and the keys derived from them.
//!
//! A link looks like `https://server/#<room and secret>`. The part after `#` is
//! never sent in a web request, and the app only sends the server a key derived
//! from the secret, so the server cannot read anything sealed with [`Invite::seal`].

use std::fmt;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use hkdf::Hkdf;
use sha2::Sha256;
use url::{Host, Url};

const NONCE: usize = 24;

#[derive(Clone, PartialEq)]
pub struct Invite {
    server: Url,
    room: [u8; 16],
    secret: [u8; 16],
}

/// Never print the secret, even by accident.
impl fmt::Debug for Invite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Invite({})", self.server.host_str().unwrap_or_default())
    }
}

pub fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).expect("Windows random number generator failed");
    bytes
}

pub fn random_key() -> String {
    URL_SAFE_NO_PAD.encode(random::<32>())
}

/// Accepts `party.example.com` or a full address, and insists on encryption
/// unless the server is on this computer.
pub fn parse_server(text: &str) -> Result<Url, String> {
    let text = text.trim();
    let full = if text.contains("://") { text.to_owned() } else { format!("https://{text}") };
    let mut url = Url::parse(&full).map_err(|_| "That server address is not valid.".to_owned())?;
    let local = match url.host() {
        Some(Host::Domain(name)) => name == "localhost",
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        None => return Err("That server address is not valid.".to_owned()),
    };
    match url.scheme() {
        "https" => {}
        "http" if local => {}
        "http" => return Err("This server address is not encrypted. Use one that starts with https://".to_owned()),
        _ => return Err("The server address must start with https://".to_owned()),
    }
    if !url.username().is_empty() || url.password().is_some() {
        return Err("That server address is not valid.".to_owned());
    }
    url.set_path("/");
    url.set_query(None);
    url.set_fragment(None);
    Ok(url)
}

impl Invite {
    pub fn new(server: Url) -> Self {
        Self { server, room: random(), secret: random() }
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let invalid = || "That invite link is not complete. Copy the whole link and try again.".to_owned();
        let (server, code) = text.trim().split_once('#').ok_or_else(invalid)?;
        let bytes: [u8; 32] = URL_SAFE_NO_PAD.decode(code).ok().and_then(|b| b.try_into().ok()).ok_or_else(invalid)?;
        let (room, secret) = bytes.split_at(16);
        Ok(Self { server: parse_server(server)?, room: room.try_into().unwrap(), secret: secret.try_into().unwrap() })
    }

    pub fn link(&self) -> String {
        format!("{}#{}", self.server, URL_SAFE_NO_PAD.encode([self.room, self.secret].concat()))
    }

    pub fn server(&self) -> &Url {
        &self.server
    }

    pub fn room(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.room)
    }

    pub fn socket_url(&self) -> Url {
        let mut url = self.server.join("ws").expect("fixed path");
        let scheme = if url.scheme() == "https" { "wss" } else { "ws" };
        url.set_scheme(scheme).expect("web schemes are interchangeable");
        url
    }

    pub fn create_url(&self) -> Url {
        self.server.join("rooms").expect("fixed path")
    }

    fn derive(&self, purpose: &str) -> [u8; 32] {
        let mut key = [0; 32];
        Hkdf::<Sha256>::new(Some(&self.room), &self.secret)
            .expand(purpose.as_bytes(), &mut key)
            .expect("32 bytes is a valid length");
        key
    }

    pub fn join_key(&self) -> String {
        URL_SAFE_NO_PAD.encode(self.derive("vlc-watch-party v1 join"))
    }

    fn cipher(&self) -> XChaCha20Poly1305 {
        XChaCha20Poly1305::new(&self.derive("vlc-watch-party v1 profile").into())
    }

    pub fn seal(&self, plain: &[u8]) -> String {
        let nonce = random::<NONCE>();
        let sealed = self
            .cipher()
            .encrypt(&XNonce::from(nonce), Payload { msg: plain, aad: &self.room })
            .expect("encrypting a short message cannot fail");
        URL_SAFE_NO_PAD.encode([&nonce[..], &sealed].concat())
    }

    pub fn open(&self, sealed: &str) -> Option<Vec<u8>> {
        let bytes = URL_SAFE_NO_PAD.decode(sealed).ok()?;
        let (nonce, body) = bytes.split_first_chunk::<NONCE>()?;
        self.cipher().decrypt(&XNonce::from(*nonce), Payload { msg: body, aad: &self.room }).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn invite() -> Invite {
        Invite::new(parse_server("party.example.com").unwrap())
    }

    #[test]
    fn links_round_trip() {
        let invite = invite();
        assert!(invite.link().starts_with("https://party.example.com/#"));
        assert_eq!(Invite::parse(&format!("  {}\n", invite.link())).unwrap(), invite);
        assert_eq!(invite.socket_url().as_str(), "wss://party.example.com/ws");
        for bad in ["", "https://party.example.com/", "https://party.example.com/#abc", "nonsense"] {
            assert!(Invite::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn only_this_computer_may_be_unencrypted() {
        for good in ["http://localhost:8080", "http://127.0.0.1:8080", "http://[::1]:8080", "https://1.2.3.4", "host:8443"] {
            assert!(parse_server(good).is_ok(), "{good}");
        }
        for bad in ["http://party.example.com", "http://192.168.1.5:8080", "http://localhost.evil.com", "ftp://x", "file:///c:/x", "https://a@b.com", ""] {
            assert!(parse_server(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn sealing_needs_the_same_invite_and_detects_changes() {
        let invite = invite();
        let sealed = invite.seal(b"hello");
        assert_eq!(invite.open(&sealed).unwrap(), b"hello");
        assert_ne!(sealed, invite.seal(b"hello"));
        assert!(self::invite().open(&sealed).is_none());
        let mut bytes = URL_SAFE_NO_PAD.decode(&sealed).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        assert!(invite.open(&URL_SAFE_NO_PAD.encode(bytes)).is_none());
        assert!(invite.open("").is_none());
        assert!(invite.open("!!").is_none());
    }

    #[test]
    fn debug_output_hides_the_secret() {
        let invite = invite();
        assert_eq!(format!("{invite:?}"), "Invite(party.example.com)");
    }
}
