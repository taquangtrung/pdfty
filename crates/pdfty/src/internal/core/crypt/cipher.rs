//! Thin wrappers over the RustCrypto ciphers and hashes the handlers use.

use aes::{Aes128, Aes256};
use cbc::cipher::block_padding::{NoPadding, Padding, Pkcs7};
use cbc::cipher::{BlockCipherEncrypt, BlockModeDecrypt, BlockModeEncrypt, KeyIvInit};
use md5::{Digest, Md5};
use rc4::{KeyInit, Rc4, StreamCipher};

use crate::internal::core::error::{EncryptionError, Error, Result};

// ========================================================================
// Constants
// ========================================================================

pub(crate) const AES_BLOCK: usize = 16;
const AES_128_KEY: usize = 16;
const AES_256_KEY: usize = 32;

// ========================================================================
// Ciphers
// ========================================================================

/// RC4 is its own inverse: the same call encrypts and decrypts.
pub(crate) fn rc4(key: &[u8], data: &[u8]) -> Result<Vec<u8>> {
    let mut cipher =
        Rc4::new_from_slice(key).map_err(|_| Error::Encryption(EncryptionError::Cipher("bad RC4 key length")))?;
    let mut out = data.to_vec();
    cipher.apply_keystream(&mut out);
    Ok(out)
}

/// Decrypts PDF AES data: a 16-byte IV, then the CBC ciphertext with PKCS#7
/// padding. Bad padding keeps the data unpadded, and a short last block is
/// dropped, as other readers do.
pub(crate) fn aes_decrypt(key: &[u8], data: &[u8]) -> Result<Vec<u8>> {
    let Some((iv, body)) = data.split_at_checked(AES_BLOCK) else { return Ok(Vec::new()) };
    let body = &body[..body.len() - body.len() % AES_BLOCK];
    let padded = aes_cbc_decrypt::<Pkcs7>(key, iv, body);
    match padded {
        Ok(plain) => Ok(plain),
        Err(_) => aes_cbc_decrypt::<NoPadding>(key, iv, body),
    }
}

/// Encrypts PDF AES data: a random 16-byte IV, then the CBC ciphertext with
/// PKCS#7 padding.
pub(crate) fn aes_encrypt(key: &[u8], data: &[u8]) -> Result<Vec<u8>> {
    let mut out = random_bytes(AES_BLOCK)?;
    let iv = out.clone();
    let body = match key.len() {
        AES_128_KEY => cbc_encryptor::<Aes128>(key, &iv)?.encrypt_padded_vec::<Pkcs7>(data),
        AES_256_KEY => cbc_encryptor::<Aes256>(key, &iv)?.encrypt_padded_vec::<Pkcs7>(data),
        _ => return Err(bad_key()),
    };
    out.extend_from_slice(&body);
    Ok(out)
}

/// AES-CBC without padding, for the key derivation of revision 6.
pub(crate) fn aes_cbc_raw_encrypt(key: &[u8], iv: &[u8], data: &[u8]) -> Result<Vec<u8>> {
    match key.len() {
        AES_128_KEY => Ok(cbc_encryptor::<Aes128>(key, iv)?.encrypt_padded_vec::<NoPadding>(data)),
        AES_256_KEY => Ok(cbc_encryptor::<Aes256>(key, iv)?.encrypt_padded_vec::<NoPadding>(data)),
        _ => Err(bad_key()),
    }
}

/// AES-CBC decryption without padding.
pub(crate) fn aes_cbc_raw_decrypt(key: &[u8], iv: &[u8], data: &[u8]) -> Result<Vec<u8>> {
    aes_cbc_decrypt::<NoPadding>(key, iv, data)
}

fn aes_cbc_decrypt<P: Padding>(key: &[u8], iv: &[u8], data: &[u8]) -> Result<Vec<u8>> {
    let unpad = |_| Error::Encryption(EncryptionError::Cipher("bad AES padding"));
    match key.len() {
        AES_128_KEY => cbc::Decryptor::<Aes128>::new_from_slices(key, iv)
            .map_err(|_| bad_key())?
            .decrypt_padded_vec::<P>(data)
            .map_err(unpad),
        AES_256_KEY => cbc::Decryptor::<Aes256>::new_from_slices(key, iv)
            .map_err(|_| bad_key())?
            .decrypt_padded_vec::<P>(data)
            .map_err(unpad),
        _ => Err(bad_key()),
    }
}

fn cbc_encryptor<C: BlockCipherEncrypt + KeyInit>(key: &[u8], iv: &[u8]) -> Result<cbc::Encryptor<C>> {
    cbc::Encryptor::<C>::new_from_slices(key, iv).map_err(|_| bad_key())
}

fn bad_key() -> Error {
    Error::Encryption(EncryptionError::Cipher("bad AES key or IV length"))
}

/// `len` bytes from the operating system's secure random source.
pub(crate) fn random_bytes(len: usize) -> Result<Vec<u8>> {
    let mut out = vec![0; len];
    getrandom::fill(&mut out).map_err(|error| Error::Encryption(EncryptionError::NoRandomSource(error.to_string())))?;
    Ok(out)
}

/// The MD5 digest of the concatenation of `parts`.
pub(crate) fn md5(parts: &[&[u8]]) -> [u8; 16] {
    let mut hasher = Md5::new();
    for part in parts {
        hasher.update(part);
    }
    hasher.finalize().into()
}
