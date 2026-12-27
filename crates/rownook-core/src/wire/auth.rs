//! How a password is proved to a server without sending it.

use crate::session::{Problem, Result};
use aws_lc_rs::rsa::{OAEP_SHA1_MGF1SHA1, OaepPublicEncryptingKey, PublicEncryptingKey};
use curve25519_dalek::edwards::EdwardsPoint;
use ed25519_dalek::hazmat::{ExpandedSecretKey, raw_sign};
use ed25519_dalek::{Signer, SigningKey, VerifyingKey};
use rustls::pki_types::SubjectPublicKeyInfoDer;
use rustls::pki_types::pem::PemObject;
use sha1::Sha1;
use sha2::{Digest, Sha256, Sha512};

fn xor(left: &[u8], right: &[u8]) -> Vec<u8> {
    left.iter().zip(right).map(|(a, b)| a ^ b).collect()
}

/// `mysql_native_password`
pub(crate) fn native(password: &[u8], seed: &[u8]) -> Vec<u8> {
    if password.is_empty() {
        return Vec::new();
    }
    let once = Sha1::digest(password);
    let twice = Sha1::digest(once);
    let mixed = Sha1::new()
        .chain_update(seed)
        .chain_update(twice)
        .finalize();
    xor(&once, &mixed)
}

/// The short proof of `caching_sha2_password`, for a password the server still remembers.
pub(crate) fn caching(password: &[u8], seed: &[u8]) -> Vec<u8> {
    if password.is_empty() {
        return Vec::new();
    }
    let once = Sha256::digest(password);
    let twice = Sha256::digest(once);
    let mixed = Sha256::new()
        .chain_update(twice)
        .chain_update(seed)
        .finalize();
    xor(&once, &mixed)
}

/// A password for the eyes of the server only, with the key it sent.
pub(crate) fn sealed(password: &[u8], seed: &[u8], pem: &[u8]) -> Result<Vec<u8>> {
    let bad = || Problem::garbled("a public key that is none");
    let key = SubjectPublicKeyInfoDer::from_pem_slice(pem).map_err(|_| bad())?;
    let key = PublicEncryptingKey::from_der(&key).map_err(|_| bad())?;
    let key = OaepPublicEncryptingKey::new(key).map_err(|_| bad())?;
    let mut plain = password.to_vec();
    plain.push(0);
    for (byte, mask) in plain.iter_mut().zip(seed.iter().cycle()) {
        *byte ^= mask;
    }
    let mut sealed = vec![0; key.ciphertext_size()];
    let length = key
        .encrypt(&OAEP_SHA1_MGF1SHA1, &plain, &mut sealed, None)
        .map_err(|_| Problem::refused("The password is too long for the key of the server"))?
        .len();
    sealed.truncate(length);
    Ok(sealed)
}

/// `client_ed25519` of `MariaDB`, which takes the hash of the password as a secret key.
pub(crate) fn ed25519(password: &[u8], seed: &[u8]) -> Vec<u8> {
    let secret = ExpandedSecretKey::from_bytes(&Sha512::digest(password).into());
    let public = VerifyingKey::from(EdwardsPoint::mul_base(&secret.scalar));
    raw_sign::<Sha512>(&secret, seed, &public)
        .to_bytes()
        .to_vec()
}

/// `parsec` of `MariaDB`. `salt` is the second message of the server.
pub(crate) fn parsec(password: &[u8], seed: &[u8], salt: &[u8]) -> Result<Vec<u8>> {
    const LARGEST_FACTOR: u8 = 10;
    let [b'P', factor, salt @ ..] = salt else {
        return Err(Problem::garbled("an unknown way to derive a key"));
    };
    if *factor > LARGEST_FACTOR || salt.is_empty() {
        return Err(Problem::garbled("an unreasonable way to derive a key"));
    }
    let mut key = [0; 32];
    pbkdf2::pbkdf2_hmac::<Sha512>(password, salt, 1024 << factor, &mut key);
    let own = random::<32>()?;
    let signed = SigningKey::from_bytes(&key).sign(&[seed, &own].concat());
    Ok([own.to_vec(), signed.to_bytes().to_vec()].concat())
}

pub(crate) fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    aws_lc_rs::rand::fill(&mut bytes)
        .map_err(|_| Problem::refused("The system gave no random numbers"))?;
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_password_is_no_proof() {
        assert_eq!(native(b"", &[1; 20]).len(), 0);
        assert_eq!(caching(b"", &[1; 20]).len(), 0);
    }

    #[test]
    fn refuses_a_key_that_would_take_forever() {
        assert!(parsec(b"x", &[1; 32], &[b'P', 40, 1, 2]).is_err());
        assert!(parsec(b"x", &[1; 32], b"").is_err());
    }

    #[test]
    fn refuses_a_key_that_is_none() {
        assert!(sealed(b"x", &[1; 20], b"-----BEGIN PUBLIC KEY-----\nAAAA").is_err());
    }
}
