//! `SCRAM-SHA-256`: both sides prove that they know the password, and neither sends it.

use crate::session::{Problem, Result};
use crate::wire::auth::random;
use aws_lc_rs::{constant_time, hmac};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use sha2::{Digest, Sha256};

/// A server that wants more only wants to keep this machine busy.
const MOST_TURNS: u32 = 5_000_000;
/// No channel binding, in base64.
const HEADER: &str = "biws";

pub(crate) struct Scram {
    nonce: String,
    proof_of_server: Vec<u8>,
}

fn sign(key: &[u8], text: &[u8]) -> Vec<u8> {
    let key = hmac::Key::new(hmac::HMAC_SHA256, key);
    hmac::sign(&key, text).as_ref().to_vec()
}

fn garbled() -> Problem {
    Problem::garbled("no answer to the password")
}

/// The part of a message that starts with `name`.
fn part<'a>(message: &'a str, name: &str) -> Result<&'a str> {
    message
        .split(',')
        .find_map(|part| part.strip_prefix(name)?.strip_prefix('='))
        .ok_or_else(garbled)
}

impl Scram {
    pub(crate) fn new() -> Result<Self> {
        Ok(Self {
            nonce: STANDARD.encode(random::<18>()?),
            proof_of_server: Vec::new(),
        })
    }

    /// The name of the user is the one of the first message, so it is empty here.
    fn opening(&self) -> String {
        format!("n=,r={}", self.nonce)
    }

    pub(crate) fn first(&self) -> String {
        format!("n,,{}", self.opening())
    }

    /// Answers the salt of the server. This takes a while on purpose.
    pub(crate) fn second(&mut self, password: &str, challenge: &str) -> Result<String> {
        let nonce = part(challenge, "r")?;
        let salt = STANDARD
            .decode(part(challenge, "s")?)
            .map_err(|_| garbled())?;
        let turns: u32 = part(challenge, "i")?.parse().map_err(|_| garbled())?;
        if !nonce.starts_with(&self.nonce) || nonce == self.nonce {
            return Err(Problem::garbled("the answer to another question"));
        }
        if turns == 0 || turns > MOST_TURNS {
            return Err(Problem::garbled("an unreasonable way to derive a key"));
        }
        let password = stringprep::saslprep(password).unwrap_or_else(|_| password.into());
        let mut salted = [0; 32];
        pbkdf2::pbkdf2_hmac::<Sha256>(password.as_bytes(), &salt, turns, &mut salted);
        let key = sign(&salted, b"Client Key");
        let last = format!("c={HEADER},r={nonce}");
        let all = format!("{},{challenge},{last}", self.opening());
        let signature = sign(&Sha256::digest(&key), all.as_bytes());
        let proof: Vec<u8> = key.iter().zip(&signature).map(|(a, b)| a ^ b).collect();
        self.proof_of_server = sign(&sign(&salted, b"Server Key"), all.as_bytes());
        Ok(format!("{last},p={}", STANDARD.encode(proof)))
    }

    /// Whether the server knows the password too.
    pub(crate) fn check(&self, end: &str) -> Result<()> {
        let proof = STANDARD.decode(part(end, "v")?).map_err(|_| garbled())?;
        if self.proof_of_server.is_empty()
            || constant_time::verify_slices_are_equal(&proof, &self.proof_of_server).is_err()
        {
            return Err(Problem::refused(
                "The server does not know the password, so it is not the one that was meant",
            ));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The example of RFC 7677, whose first message names a user.
    #[test]
    fn follows_the_standard_and_checks_the_server() {
        let mut scram = Scram {
            nonce: "rOprNGfwEbeRWgbNEkqO".to_owned(),
            proof_of_server: Vec::new(),
        };
        let challenge = "r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,s=W22ZaJ0SNY7soEsUEjb6gQ==,i=4096";
        let answer = scram.second("pencil", challenge).unwrap();
        assert!(
            answer.starts_with("c=biws,r=rOprNGfwEbeRWgbNEkqO%hvYDpWUa2RaTCAfuxFIlj)hNlF$k0,p=")
        );
        let proof = STANDARD.encode(&scram.proof_of_server);
        assert_eq!(scram.check(&format!("v={proof}")), Ok(()));
        assert!(
            scram
                .check("v=6rriTRBi23WpRR/wtup+mMhUZUn/dB5nLTJRsjl95G4=")
                .is_err()
        );
        assert!(scram.check("e=other-error").is_err());
    }

    #[test]
    fn refuses_a_challenge_that_is_none() {
        let mut scram = Scram::new().unwrap();
        let nonce = scram.nonce.clone();
        for challenge in [
            String::new(),
            "r=other,s=AAAA,i=4096".to_owned(),
            format!("r={nonce},s=AAAA,i=4096"),
            format!("r={nonce}x,s=AAAA,i=0"),
            format!("r={nonce}x,s=AAAA,i=4000000000"),
            format!("r={nonce}x,s=?,i=4096"),
        ] {
            assert!(scram.second("x", &challenge).is_err(), "{challenge}");
        }
        assert!(scram.check("v=").is_err());
    }
}
