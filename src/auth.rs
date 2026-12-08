// SPDX-License-Identifier: AGPL-3.0-or-later
//! Server passwords and room codes: SCRAM-SHA-256 (RFC 5802, RFC 7677), passwords prepared with SASLprep (RFC 4013).
//! Neither is ever sent.

use std::fmt;

use base64::Engine;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD as B64};
use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

/// PBKDF2-HMAC-SHA256 rounds (OWASP's recommendation).
pub const ITERATIONS: u32 = 600_000;
const SALT_LEN: usize = 16;
/// Rounds for room codes: RFC 7677's minimum is plenty for a random 16-character code.
pub const ROOM_ITERATIONS: u32 = 4096;
/// The SCRAM username for the server password, and for a room's code.
pub const SERVER_USER: &str = "server";
pub const ROOM_USER: &str = "room";
const NONCE_LEN: usize = 18;

pub type Key = [u8; 32];

pub fn hmac(key: &[u8], msg: &[u8]) -> Key {
    let mut m = <Hmac<Sha256> as KeyInit>::new_from_slice(key).expect("HMAC takes any key length");
    m.update(msg);
    m.finalize().into_bytes().into()
}

fn sha256(b: &[u8]) -> Key {
    Sha256::digest(b).into()
}

/// SASLprep, so the same password typed in another Unicode form still matches.
pub fn prepare(password: &str) -> Result<String, String> {
    stringprep::saslprep(password)
        .map(|p| p.into_owned())
        .map_err(|e| format!("the password can't be used ({e})"))
}

/// PBKDF2 over a password already through [`prepare`].
pub fn salted_password(prepared: &str, salt: &[u8], iterations: u32) -> Key {
    let mut out = [0; 32];
    pbkdf2::pbkdf2_hmac::<Sha256>(prepared.as_bytes(), salt, iterations, &mut out);
    out
}

pub fn client_key(salted: &Key) -> Key {
    hmac(salted, b"Client Key")
}

pub fn server_key(salted: &Key) -> Key {
    hmac(salted, b"Server Key")
}

/// What both sides sign: RFC 5802's AuthMessage, without channel binding. The server's nonce comes first in `hi`, so
/// the messages are put together here rather than sent.
pub fn auth_message(user: &str, client_nonce: &str, server_nonce: &str, salt: &[u8], iterations: u32) -> String {
    let nonce = format!("{client_nonce}{server_nonce}");
    let salt = STANDARD.encode(salt);
    format!("n={user},r={client_nonce},r={nonce},s={salt},i={iterations},c=biws,r={nonce}")
}

/// The same for a room's code: its tag is the salt.
pub fn room_auth_message(tag: &[u8], client_nonce: &str, server_nonce: &str) -> String {
    auth_message(ROOM_USER, client_nonce, server_nonce, tag, ROOM_ITERATIONS)
}

/// A nonce as RFC 5802 allows: printable ASCII without commas.
pub fn nonce_ok(n: &str) -> bool {
    !n.is_empty() && n.bytes().all(|b| (0x21..=0x7e).contains(&b) && b != b',')
}

/// What the plugin derives from a room code: the tag names the room and is its salt; the server gets the tag and two keys.
pub struct RoomSecrets {
    pub tag: Key,
    pub client_key: Key,
    pub stored_key: Key,
    pub server_key: Key,
}

pub fn room_secrets(code: &str) -> RoomSecrets {
    let tag = hmac(code.as_bytes(), b"stremiosync room tag");
    let salted = salted_password(code, &tag, ROOM_ITERATIONS);
    let client_key = client_key(&salted);
    RoomSecrets {
        tag,
        client_key,
        stored_key: sha256(&client_key),
        server_key: server_key(&salted),
    }
}

/// The server's signature when `proof` shows the secret behind `stored_key`, else None.
pub fn verify(stored_key: &Key, server_key: &Key, auth_message: &str, proof: &[u8]) -> Option<Key> {
    let proof = Key::try_from(proof).ok()?;
    let sig = hmac(stored_key, auth_message.as_bytes());
    let client_key: Key = std::array::from_fn(|i| proof[i] ^ sig[i]);
    bool::from(sha256(&client_key).ct_eq(stored_key)).then(|| server_signature(server_key, auth_message))
}

pub fn client_proof(client_key: &Key, auth_message: &str) -> Key {
    let sig = hmac(&sha256(client_key), auth_message.as_bytes());
    std::array::from_fn(|i| client_key[i] ^ sig[i])
}

pub fn server_signature(server_key: &Key, auth_message: &str) -> Key {
    hmac(server_key, auth_message.as_bytes())
}

pub fn encode(b: &[u8]) -> String {
    B64.encode(b)
}

pub fn decode(s: &str) -> Option<Vec<u8>> {
    B64.decode(s.trim()).ok()
}

pub fn nonce() -> String {
    let mut b = [0u8; NONCE_LEN];
    rand::fill(&mut b);
    encode(&b)
}

/// The server's keys for its password.
#[derive(Clone, PartialEq, Eq)]
pub struct Verifier {
    pub iterations: u32,
    pub salt: Vec<u8>,
    stored_key: Key,
    server_key: Key,
}

impl Verifier {
    pub fn new(password: &str, salt: &[u8], iterations: u32) -> Result<Self, String> {
        let salted = salted_password(&prepare(password)?, salt, iterations);
        Ok(Self {
            iterations,
            salt: salt.to_vec(),
            stored_key: sha256(&client_key(&salted)),
            server_key: server_key(&salted),
        })
    }

    /// With a fresh random salt: made on every start, nothing is stored.
    pub fn generate(password: &str) -> Result<Self, String> {
        let mut salt = [0u8; SALT_LEN];
        rand::fill(&mut salt);
        Self::new(password, &salt, ITERATIONS)
    }

    /// The server's signature when `proof` is right for this connection's nonces, else None.
    pub fn check(&self, client_nonce: &str, server_nonce: &str, proof: &[u8]) -> Option<Key> {
        let am = auth_message(SERVER_USER, client_nonce, server_nonce, &self.salt, self.iterations);
        verify(&self.stored_key, &self.server_key, &am, proof)
    }
}

// never print the keys by accident
impl fmt::Debug for Verifier {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Verifier({} iterations)", self.iterations)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // RFC 7677, section 3: the SCRAM-SHA-256 example exchange
    #[test]
    fn matches_the_rfc_7677_example() {
        let salt = STANDARD.decode("W22ZaJ0SNY7soEsUEjb6gQ==").unwrap();
        let salted = salted_password("pencil", &salt, 4096);
        let rfc = "n=user,r=rOprNGfwEbeRWgbNEkqO,r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,\
                  s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096,c=biws,r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0";
        let (cn, sn) = ("rOprNGfwEbeRWgbNEkqO", "%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0");
        let am = auth_message("user", cn, sn, &salt, 4096);
        assert_eq!(am, rfc.replace(' ', ""));
        let proof = client_proof(&client_key(&salted), &am);
        assert_eq!(STANDARD.encode(proof), "dHzbZapWIk4jUhN+Ute9ytag9zjfMHgsqmmiz7AndVQ=");
        assert_eq!(
            STANDARD.encode(server_signature(&server_key(&salted), &am)),
            "6rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4="
        );
        assert!(nonce_ok(cn) && nonce_ok(sn));
        // and the server side accepts it, with the RFC's username in place of ours
        let v = Verifier::new("pencil", &salt, 4096).unwrap();
        let ours = auth_message(SERVER_USER, cn, sn, &salt, 4096);
        let sig = v.check(cn, sn, &client_proof(&client_key(&salted), &ours));
        assert_eq!(sig, Some(server_signature(&server_key(&salted), &ours)));
    }

    // RFC 4013, section 3: SASLprep's examples, and what that means for a password
    #[test]
    fn passwords_go_through_saslprep() {
        assert_eq!(prepare("I\u{00AD}X").unwrap(), "IX");
        assert_eq!(prepare("\u{00AA}").unwrap(), "a");
        assert_eq!(prepare("\u{2168}").unwrap(), "IX");
        assert!(prepare("\u{0007}").is_err());
        assert!(prepare("\u{0627}\u{0031}").is_err());
        // the same password in two Unicode forms gives the same keys
        let a = Verifier::new("caf\u{e9}", b"salt-salt-salt-1", 1000).unwrap();
        let b = Verifier::new("cafe\u{301}", b"salt-salt-salt-1", 1000).unwrap();
        assert_eq!(a, b);
        assert!(Verifier::generate("bell\u{0007}").is_err());
        // pinned in the plugin's tests too
        let p = prepare("pa\u{AD}ss\u{A0}w\u{2168}rd\u{200B}!").unwrap();
        assert_eq!(p, "pass wIXrd !");
        let ck = client_key(&salted_password(&p, b"protocol-salt-01", 1000));
        assert_eq!(encode(&ck), "IBwvtLBT2zAwcmFSiBYZaCwI8BJZdBQRrrzo-BvG4f4");
    }

    // the test vector in the plugin's protocol.md
    #[test]
    fn shared_vector_with_the_plugin() {
        let salted = salted_password("pw", b"protocol-salt-01", 1000);
        let am = auth_message(
            SERVER_USER,
            "client-nonce-1",
            "server-nonce-1",
            b"protocol-salt-01",
            1000,
        );
        assert_eq!(
            encode(&client_key(&salted)),
            "i9G5-2f3pfIRR4tcuuTXNP-KvnlOw_ExkaeMDb_Na5I"
        );
        assert_eq!(
            encode(&server_key(&salted)),
            "4TyMfnQBwKxxNtrQREL7UVKk6WyXRoGodFLbzzr8oYQ"
        );
        assert_eq!(
            encode(&client_proof(&client_key(&salted), &am)),
            "BOPv39C00MaXFRt44bn9nI7ymvRD8W8tsqdUEwzAZsY"
        );
        assert_eq!(
            encode(&server_signature(&server_key(&salted), &am)),
            "6ecScyqb7Qcjj4w0O0wWnhplitt8HvcSzhcUfC0NvNk"
        );
    }

    // the room test vector in the plugin's protocol.md
    #[test]
    fn shared_room_vector_with_the_plugin() {
        let s = room_secrets("ABCDEFGHJKMNPQRS");
        let am = room_auth_message(&s.tag, "client-nonce-1", "server-nonce-1");
        assert_eq!(encode(&s.tag), "Lsv5Yeb_L6kZHf0nb19RfGq_Etz4W2glZNzYZFzgloA");
        assert_eq!(encode(&s.stored_key), "SNOYNU1PtcEoCjpJ0XLxgZtH6TX2V1ErPbaQvJsPaaM");
        assert_eq!(encode(&s.server_key), "Vgaho_bFGLnwrjFf1bZQ5tPtzPA62gkYGmvwI-nHuUY");
        let proof = client_proof(&s.client_key, &am);
        assert_eq!(encode(&proof), "d_kvBeFY8Sw99x9NymRxLriHJewwZ_CsSnT2T60jg4c");
        let sig = verify(&s.stored_key, &s.server_key, &am, &proof).unwrap();
        assert_eq!(encode(&sig), "htbowNJujOvjUKBaFlfRNQMOk6rWVADqamQlfzG8-JE");
        // a password proof made with the same key doesn't pass for a room proof
        let am2 = auth_message(SERVER_USER, "client-nonce-1", "server-nonce-1", &s.tag, ROOM_ITERATIONS);
        let wrong = client_proof(&s.client_key, &am2);
        assert!(verify(&s.stored_key, &s.server_key, &am, &wrong).is_none());
    }

    #[test]
    fn a_wrong_password_or_a_replayed_proof_is_refused() {
        let v = Verifier::new("secret", b"salt-salt-salt-1", 1000).unwrap();
        let good = Verifier::new("secret", b"salt-salt-salt-1", 1000).unwrap();
        assert_eq!(v, good);
        let am = auth_message(SERVER_USER, "client-nonce", "server-nonce", b"salt-salt-salt-1", 1000);
        let ck = client_key(&salted_password("nope", b"salt-salt-salt-1", 1000));
        assert!(
            v.check("client-nonce", "server-nonce", &client_proof(&ck, &am))
                .is_none()
        );
        let ck = client_key(&salted_password("secret", b"salt-salt-salt-1", 1000));
        let proof = client_proof(&ck, &am);
        assert!(v.check("client-nonce", "server-nonce", &proof).is_some());
        // the same proof on another connection (another server nonce)
        assert!(v.check("client-nonce", "other-nonce", &proof).is_none());
        assert!(v.check("client-nonce", "server-nonce", &proof[..31]).is_none());
        assert!(v.check("client-nonce", "server-nonce", &[]).is_none());
        assert!(!nonce_ok("a,b") && !nonce_ok("a b") && !nonce_ok("") && !nonce_ok("caf\u{e9}"));
    }

    #[test]
    fn every_start_gets_a_fresh_salt() {
        let a = Verifier::generate("hunter2").unwrap();
        let b = Verifier::generate("hunter2").unwrap();
        assert_eq!((a.iterations, a.salt.len()), (ITERATIONS, SALT_LEN));
        assert_ne!(a.salt, b.salt);
        assert!(!format!("{a:?}").contains(&encode(&a.server_key)));
    }
}
