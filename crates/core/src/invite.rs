//! Invites and the keys derived from them.
//!
//! An invite looks like `vlcwp://server/<room and secret>`. It is deliberately not
//! a web address: a browser would hand the secret to a page the server controls.
//! The app only sends the server a key derived from the secret, so the server
//! cannot read anything sealed with [`Invite::seal`].

use std::fmt;

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use hkdf::Hkdf;
use sha2::{Digest, Sha256};
use url::{Host, Url};

const SCHEME: &str = "vlcwp://";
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

/// Accepts `party.example.com` or a full address. Always encrypted, except to a
/// server on this computer, which is always plain.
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
        "http" | "https" if local => url.set_scheme("http").expect("web schemes are interchangeable"),
        "https" => {}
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
    /// A new party and its host key. The room ID is a fingerprint of the host key,
    /// so guests cannot recreate the room as host when the real host is away.
    pub fn new(server: Url) -> (Self, String) {
        let host_key = random_key();
        let room = Sha256::digest(&host_key)[..16].try_into().unwrap();
        (Self { server, room, secret: random() }, host_key)
    }

    pub fn parse(text: &str) -> Result<Self, String> {
        let invalid = || "That is not a complete invite. Copy the whole invite and try again.".to_owned();
        let (server, code) = text.trim().strip_prefix(SCHEME).and_then(|rest| rest.split_once('/')).ok_or_else(invalid)?;
        let bytes: [u8; 32] = URL_SAFE_NO_PAD.decode(code).ok().and_then(|b| b.try_into().ok()).ok_or_else(invalid)?;
        let (room, secret) = bytes.split_at(16);
        Ok(Self { server: parse_server(server)?, room: room.try_into().unwrap(), secret: secret.try_into().unwrap() })
    }

    pub fn link(&self) -> String {
        let server = &self.server[url::Position::BeforeHost..url::Position::AfterPort];
        format!("{SCHEME}{server}/{}", URL_SAFE_NO_PAD.encode([self.room, self.secret].concat()))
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
        Invite::new(parse_server("party.example.com").unwrap()).0
    }

    #[test]
    fn links_round_trip() {
        let invite = invite();
        assert!(invite.link().starts_with("vlcwp://party.example.com/"));
        assert_eq!(Invite::parse(&format!("  {}\n", invite.link())).unwrap(), invite);
        assert_eq!(invite.socket_url().as_str(), "wss://party.example.com/ws");
        for bad in ["", "vlcwp://party.example.com/", "vlcwp://party.example.com/abc", "https://party.example.com/", "nonsense"] {
            assert!(Invite::parse(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn the_port_and_plain_local_servers_survive_the_trip() {
        for (server, socket) in [("localhost:8080", "ws://localhost:8080/ws"), ("https://[::1]:9", "ws://[::1]:9/ws"), ("example.com:8443", "wss://example.com:8443/ws")] {
            let (invite, _) = Invite::new(parse_server(server).unwrap());
            assert_eq!(Invite::parse(&invite.link()).unwrap().socket_url().as_str(), socket);
        }
    }

    #[test]
    fn the_room_belongs_to_the_host_key() {
        // The same example is checked by the server's tests.
        let host_key = "CCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCCC";
        assert_eq!(URL_SAFE_NO_PAD.encode(&Sha256::digest(host_key)[..16]), include_str!("../../../protocol/room-id.txt").trim());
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
