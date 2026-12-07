// SPDX-License-Identifier: AGPL-3.0-or-later
//! Server passwords and room codes: SCRAM-SHA-256 (RFC 5802, RFC 7677). Neither is ever sent.

use std::fmt;

use base64::Engine;
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use hmac::{Hmac, KeyInit, Mac};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

/// PBKDF2-HMAC-SHA256 rounds (OWASP's recommendation).
pub const ITERATIONS: u32 = 600_000;
const SALT_LEN: usize = 16;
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

pub fn salted_password(password: &str, salt: &[u8], iterations: u32) -> Key {
    let mut out = [0; 32];
    pbkdf2::pbkdf2_hmac::<Sha256>(password.as_bytes(), salt, iterations, &mut out);
    out
}

pub fn client_key(salted: &Key) -> Key {
    hmac(salted, b"Client Key")
}

pub fn server_key(salted: &Key) -> Key {
    hmac(salted, b"Server Key")
}

/// What both sides sign: the server's nonce for this connection, then the client's.
pub fn auth_message(server_nonce: &str, client_nonce: &str) -> String {
    format!("stremiosync,{server_nonce},{client_nonce}")
}

/// The same for a room's code, so a password proof can't pass for a room proof.
pub fn room_message(server_nonce: &str, client_nonce: &str) -> String {
    format!("stremiosync-room,{server_nonce},{client_nonce}")
}

/// What the plugin derives from a room code (random and long, so no PBKDF2); the server gets the tag and two keys.
pub struct RoomSecrets {
    pub tag: Key,
    pub client_key: Key,
    pub stored_key: Key,
    pub server_key: Key,
}

pub fn room_secrets(code: &str) -> RoomSecrets {
    let salted = hmac(code.as_bytes(), b"stremiosync room key");
    let client_key = client_key(&salted);
    RoomSecrets {
        tag: hmac(code.as_bytes(), b"stremiosync room tag"),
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
    pub fn new(password: &str, salt: &[u8], iterations: u32) -> Self {
        let salted = salted_password(password, salt, iterations);
        Self {
            iterations,
            salt: salt.to_vec(),
            stored_key: sha256(&client_key(&salted)),
            server_key: server_key(&salted),
        }
    }

    /// With a fresh random salt: made on every start, nothing is stored.
    pub fn generate(password: &str) -> Self {
        let mut salt = [0u8; SALT_LEN];
        rand::fill(&mut salt);
        Self::new(password, &salt, ITERATIONS)
    }

    pub fn check(&self, auth_message: &str, proof: &[u8]) -> Option<Key> {
        verify(&self.stored_key, &self.server_key, auth_message, proof)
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
    use base64::engine::general_purpose::STANDARD;

    // RFC 7677, section 3: the SCRAM-SHA-256 example exchange
    #[test]
    fn matches_the_rfc_7677_example() {
        let salt = STANDARD.decode("W22ZaJ0SNY7soEsUEjb6gQ==").unwrap();
        let salted = salted_password("pencil", &salt, 4096);
        let am = "n=user,r=rOprNGfwEbeRWgbNEkqO,r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,\
                  s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096,c=biws,r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0";
        let proof = client_proof(&client_key(&salted), am);
        assert_eq!(STANDARD.encode(proof), "dHzbZapWIk4jUhN+Ute9ytag9zjfMHgsqmmiz7AndVQ=");
        assert_eq!(
            STANDARD.encode(server_signature(&server_key(&salted), am)),
            "6rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4="
        );
        // and the server side accepts it, answering with the same signature
        let v = Verifier::new("pencil", &salt, 4096);
        assert_eq!(v.check(am, &proof), Some(server_signature(&server_key(&salted), am)));
    }

    // the test vector in the plugin's protocol.md
    #[test]
    fn shared_vector_with_the_plugin() {
        let salted = salted_password("pw", b"protocol-salt-01", 1000);
        let am = auth_message("server-nonce-1", "client-nonce-1");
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
            "cOhlAyhy9eSLFjFO0w_7Kll4R5OlxEVRGJRskRkVkgc"
        );
        assert_eq!(
            encode(&server_signature(&server_key(&salted), &am)),
            "VOAgCzchGHRG9fpygt-9uFBOPjYPXGzBog8LO4LcB_0"
        );
    }

    // the room test vector in the plugin's protocol.md
    #[test]
    fn shared_room_vector_with_the_plugin() {
        let s = room_secrets("ABCDEFGHJKMNPQRS");
        let am = room_message("server-nonce-1", "client-nonce-1");
        assert_eq!(encode(&s.tag), "Lsv5Yeb_L6kZHf0nb19RfGq_Etz4W2glZNzYZFzgloA");
        assert_eq!(encode(&s.stored_key), "pRnlnF-iFNxM8rQRw-B11tVXI9_0VmF1Vhi2J4GGJEA");
        assert_eq!(encode(&s.server_key), "Af8DPBVeO7fupDB7Lqvp3QMck-SuQtrdEA4KjcZkiNs");
        let proof = client_proof(&s.client_key, &am);
        assert_eq!(encode(&proof), "L2WYCha38oG6tnpqIpF2K3s-KDJ4sT7zZuSM-s77zV8");
        let sig = verify(&s.stored_key, &s.server_key, &am, &proof).unwrap();
        assert_eq!(encode(&sig), "Q17D9UO-VXFKocWyJlZhl3HJtGtnTNloMayTsE8Tsq4");
        // a password proof made with the same key doesn't pass for a room proof
        let wrong = client_proof(&s.client_key, &auth_message("server-nonce-1", "client-nonce-1"));
        assert!(verify(&s.stored_key, &s.server_key, &am, &wrong).is_none());
    }

    #[test]
    fn a_wrong_password_or_a_replayed_proof_is_refused() {
        let v = Verifier::new("secret", b"salt-salt-salt-1", 1000);
        let good = Verifier::new("secret", b"salt-salt-salt-1", 1000);
        assert_eq!(v, good);
        let am = auth_message("server-nonce", "client-nonce");
        let ck = client_key(&salted_password("nope", b"salt-salt-salt-1", 1000));
        assert!(v.check(&am, &client_proof(&ck, &am)).is_none());
        let ck = client_key(&salted_password("secret", b"salt-salt-salt-1", 1000));
        let proof = client_proof(&ck, &am);
        assert!(v.check(&am, &proof).is_some());
        // the same proof on another connection (another server nonce)
        assert!(v.check(&auth_message("other-nonce", "client-nonce"), &proof).is_none());
        assert!(v.check(&am, &proof[..31]).is_none());
        assert!(v.check(&am, &[]).is_none());
    }

    #[test]
    fn every_start_gets_a_fresh_salt() {
        let a = Verifier::generate("hunter2");
        let b = Verifier::generate("hunter2");
        assert_eq!((a.iterations, a.salt.len()), (ITERATIONS, SALT_LEN));
        assert_ne!(a.salt, b.salt);
        assert!(!format!("{a:?}").contains(&encode(&a.server_key)));
    }
}
