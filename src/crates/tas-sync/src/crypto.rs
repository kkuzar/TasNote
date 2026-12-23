//! Key derivation, key wrapping, object encryption.
use crate::SyncError;
use argon2::{Algorithm, Argon2, Params, Version};
use base64::{Engine as _, engine::general_purpose::STANDARD as B64};
use chacha20poly1305::{
    KeyInit, XChaCha20Poly1305, XNonce,
    aead::{Aead, Payload},
};
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

pub(crate) const KEYS_PATH: &str = "keys.json";
const NONCE: usize = 24;
/// Upper bound on the KDF memory read from the bucket, so that a changed `keys.json` cannot exhaust RAM.
const MAX_M_KIB: u32 = 1 << 20;

#[cfg(not(test))]
const KDF: (u32, u32, u32) = (64 * 1024, 3, 1);
#[cfg(test)]
const KDF: (u32, u32, u32) = (64, 1, 1);

type Key = Zeroizing<[u8; 32]>;

#[derive(Serialize, Deserialize)]
struct KeyFile {
    version: u32,
    salt: String,
    m_kib: u32,
    t: u32,
    p: u32,
    nonce: String,
    wrapped_key: String,
}

/// The keys derived from the vault key.
pub(crate) struct Keys {
    cipher: XChaCha20Poly1305,
    name_key: Key,
    /// Public id of this vault, to detect a sync state that belongs to another vault.
    pub(crate) vault_id: String,
}

impl Keys {
    fn from_vault_key(vault: &Key) -> Self {
        let derive = |what: &str| Zeroizing::new(blake3::derive_key(what, vault.as_slice()));
        let id = blake3::Hash::from(*derive("tasnote v1 vault id")).to_hex();
        Keys {
            cipher: XChaCha20Poly1305::new((&*derive("tasnote v1 aead")).into()),
            name_key: derive("tasnote v1 object name"),
            vault_id: id[..32].to_string(),
        }
    }

    /// Creates a new random vault key and the `keys.json` bytes that wrap it.
    pub(crate) fn create(passphrase: &str) -> Result<(Self, Vec<u8>), SyncError> {
        let vault: Key = random()?;
        let salt: Zeroizing<[u8; 16]> = random()?;
        let (m_kib, t, p) = KDF;
        let kek = derive_kek(passphrase, salt.as_slice(), m_kib, t, p)?;
        let nonce: Zeroizing<[u8; NONCE]> = random()?;
        let wrapped = XChaCha20Poly1305::new((&*kek).into())
            .encrypt(
                &XNonce::from(*nonce),
                Payload {
                    msg: vault.as_slice(),
                    aad: KEYS_PATH.as_bytes(),
                },
            )
            .map_err(|_| corrupt("cannot wrap the vault key"))?;
        let file = KeyFile {
            version: 1,
            salt: B64.encode(*salt),
            m_kib,
            t,
            p,
            nonce: B64.encode(*nonce),
            wrapped_key: B64.encode(wrapped),
        };
        let bytes = serde_json::to_vec(&file).map_err(|e| corrupt(&e.to_string()))?;
        Ok((Self::from_vault_key(&vault), bytes))
    }

    /// Unwraps the vault key of an existing `keys.json`.
    pub(crate) fn open(passphrase: &str, bytes: &[u8]) -> Result<Self, SyncError> {
        let file: KeyFile = serde_json::from_slice(bytes).map_err(|_| corrupt(KEYS_PATH))?;
        if file.version != 1 || file.m_kib > MAX_M_KIB || file.t > 16 || file.p > 16 {
            return Err(corrupt("keys.json has unsupported parameters"));
        }
        let b64 = |s: &str| B64.decode(s).map_err(|_| corrupt(KEYS_PATH));
        let nonce = <[u8; NONCE]>::try_from(b64(&file.nonce)?).map_err(|_| corrupt(KEYS_PATH))?;
        let kek = derive_kek(passphrase, &b64(&file.salt)?, file.m_kib, file.t, file.p)?;
        let plain = XChaCha20Poly1305::new((&*kek).into())
            .decrypt(
                &XNonce::from(nonce),
                Payload {
                    msg: &b64(&file.wrapped_key)?,
                    aad: KEYS_PATH.as_bytes(),
                },
            )
            .map(Zeroizing::new)
            .map_err(|_| SyncError::WrongPassphrase)?;
        let vault: Key = Zeroizing::new(
            plain
                .as_slice()
                .try_into()
                .map_err(|_| corrupt(KEYS_PATH))?,
        );
        Ok(Self::from_vault_key(&vault))
    }

    /// Object name of a plaintext chunk: a keyed hash, so that the bucket learns no plaintext hash.
    pub(crate) fn chunk_id(&self, plain: &[u8]) -> String {
        blake3::keyed_hash(&self.name_key, plain)
            .to_hex()
            .to_string()
    }

    /// `nonce || ciphertext`, bound to the object `path`.
    pub(crate) fn seal(&self, path: &str, plain: &[u8]) -> Result<Vec<u8>, SyncError> {
        let nonce: Zeroizing<[u8; NONCE]> = random()?;
        let payload = Payload {
            msg: plain,
            aad: path.as_bytes(),
        };
        let sealed = self
            .cipher
            .encrypt(&XNonce::from(*nonce), payload)
            .map_err(|_| corrupt(path))?;
        Ok([nonce.as_slice(), &sealed].concat())
    }

    pub(crate) fn unseal(&self, path: &str, data: &[u8]) -> Result<Vec<u8>, SyncError> {
        let (nonce, sealed) = data
            .split_first_chunk::<NONCE>()
            .ok_or_else(|| corrupt(path))?;
        let payload = Payload {
            msg: sealed,
            aad: path.as_bytes(),
        };
        self.cipher
            .decrypt(&XNonce::from(*nonce), payload)
            .map_err(|_| corrupt(path))
    }
}

fn corrupt(what: &str) -> SyncError {
    SyncError::Corrupt(what.to_string())
}

fn random<const N: usize>() -> Result<Zeroizing<[u8; N]>, SyncError> {
    let mut out = Zeroizing::new([0u8; N]);
    getrandom::fill(out.as_mut_slice()).map_err(|e| std::io::Error::other(e.to_string()))?;
    Ok(out)
}

fn derive_kek(passphrase: &str, salt: &[u8], m: u32, t: u32, p: u32) -> Result<Key, SyncError> {
    let params = Params::new(m, t, p, Some(32)).map_err(|e| corrupt(&e.to_string()))?;
    let mut key = Zeroizing::new([0u8; 32]);
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password_into(passphrase.as_bytes(), salt, key.as_mut_slice())
        .map_err(|e| corrupt(&e.to_string()))?;
    Ok(key)
}
