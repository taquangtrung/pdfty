//! The standard security handler: password checks and the file key, for
//! revisions 2 to 6 (RC4 40 to 128 bits, AES-128, AES-256).

use std::ops::Range;

use sha2::{Digest, Sha256, Sha384, Sha512};

use crate::internal::core::crypt::cipher::{
    AES_BLOCK, aes_cbc_raw_decrypt, aes_cbc_raw_encrypt, md5, random_bytes, rc4,
};
use crate::internal::core::error::{EncryptionError, Error, Result};
use crate::internal::core::model::encode_pdf_doc;
use crate::internal::core::syntax::{Dictionary, Object};

// ========================================================================
// Constants
// ========================================================================

/// The padding string of Algorithm 2, appended to short passwords.
const PASSWORD_PADDING: [u8; 32] = [
    0x28, 0xBF, 0x4E, 0x5E, 0x4E, 0x75, 0x8A, 0x41, 0x64, 0x00, 0x4E, 0x56, 0xFF, 0xFA, 0x01, 0x08, 0x2E, 0x2E, 0x00,
    0xB6, 0xD0, 0x68, 0x3E, 0x80, 0x2F, 0x0C, 0xA9, 0xFE, 0x64, 0x53, 0x69, 0x7A,
];
const AES_128_KEY_LEN: usize = 16;
const AES_256_KEY_LEN: usize = 32;
const DEFAULT_KEY_BITS: i64 = 40;
const AES_128_KEY_BITS: i64 = 128;
/// The longest key a crypt filter's `/Length` gives in bytes; longer
/// values are bits, as some writers give them.
const MAX_KEY_BYTES: i64 = 32;
/// The fixed bytes 4 to 11 of the plain `/Perms` block: four 0xFF, then
/// `T` for encrypted metadata and the marker `adb`.
const PERMS_MARKER: [u8; 8] = [0xFF, 0xFF, 0xFF, 0xFF, b'T', b'a', b'd', b'b'];
const PERMS_RANDOM_LEN: usize = 4;
const REVISION_AES_128: i64 = 4;
const REVISION_AES_256: i64 = 6;
const HASH_LEN: usize = 32;
const KEY_HASH_ROUNDS: usize = 50;
const MAX_AES_256_PASSWORD: usize = 127;
const MIN_HASH_ROUNDS: usize = 64;
const MD5_LEN: usize = 16;
const RC4_ROUNDS: u8 = 20;
const REVISION_AES_256_DRAFT: i64 = 5;
const SALT_LEN: usize = 8;
const VALIDATION_INPUT_REPEAT: usize = 64;
/// Where the validation and key salts sit in `/U` and `/O` of revisions 5 and 6.
const VALIDATION_SALT: Range<usize> = HASH_LEN..HASH_LEN + SALT_LEN;
const KEY_SALT: Range<usize> = HASH_LEN + SALT_LEN..HASH_LEN + 2 * SALT_LEN;
const USER_ENTRY_LEN: usize = HASH_LEN + 2 * SALT_LEN;

// ========================================================================
// Data Structures
// ========================================================================

/// The values of an `/Encrypt` dictionary the standard handler needs.
#[derive(Clone, Debug)]
pub(crate) struct StandardParams {
    pub(crate) encrypt_metadata: bool,
    pub(crate) id: Vec<u8>,
    pub(crate) key_len: usize,
    pub(crate) owner: Vec<u8>,
    pub(crate) owner_key: Vec<u8>,
    pub(crate) permissions: i32,
    pub(crate) revision: i64,
    pub(crate) user: Vec<u8>,
    pub(crate) user_key: Vec<u8>,
}

/// A new standard handler for encrypting a file.
#[derive(Debug)]
pub(crate) struct NewHandler {
    pub(crate) file_key: Vec<u8>,
    pub(crate) params: StandardParams,
    /// The encrypted `/Perms` of revision 6; empty for revision 4.
    pub(crate) perms: Vec<u8>,
}

// ========================================================================
// StandardParams
// ========================================================================

impl StandardParams {
    // --------------------------------------------------------------------
    // Creating
    // --------------------------------------------------------------------

    /// Revision 4 with AES-128: Algorithm 3 for `/O`, Algorithm 2 for the
    /// file key and Algorithm 5 for `/U`. An empty owner password is
    /// replaced by the user password, as the algorithm says.
    pub(crate) fn create_aes_128(user: &[u8], owner: &[u8], permissions: i32, id: &[u8]) -> Result<NewHandler> {
        let owner = if owner.is_empty() { user } else { owner };
        let mut digest = md5(&[&pad_password(owner)]).to_vec();
        for _ in 0..KEY_HASH_ROUNDS {
            digest = md5(&[&digest]).to_vec();
        }
        let owner_rc4_key = &digest[..AES_128_KEY_LEN];
        let mut owner_entry = rc4(owner_rc4_key, &pad_password(user))?;
        for round in 1..RC4_ROUNDS {
            owner_entry = rc4(&xor_key(owner_rc4_key, round), &owner_entry)?;
        }
        let mut params = Self {
            encrypt_metadata: true,
            id: id.to_vec(),
            key_len: AES_128_KEY_LEN,
            owner: owner_entry,
            owner_key: Vec::new(),
            permissions,
            revision: REVISION_AES_128,
            user: Vec::new(),
            user_key: Vec::new(),
        };
        let file_key = params.rc4_era_key(user);
        let mut user_entry = rc4(&file_key, &md5(&[&PASSWORD_PADDING, id]))?;
        for round in 1..RC4_ROUNDS {
            user_entry = rc4(&xor_key(&file_key, round), &user_entry)?;
        }
        // The last 16 bytes of /U are arbitrary.
        user_entry.extend_from_slice(&PASSWORD_PADDING[..AES_BLOCK]);
        params.user = user_entry;
        Ok(NewHandler { file_key, params, perms: Vec::new() })
    }

    /// Revision 6 with AES-256: Algorithms 8, 9 and 10, with a random file
    /// key and salts. An empty owner password is replaced by the user
    /// password.
    pub(crate) fn create_aes_256(user: &[u8], owner: &[u8], permissions: i32, id: &[u8]) -> Result<NewHandler> {
        let user = &user[..user.len().min(MAX_AES_256_PASSWORD)];
        let owner = if owner.is_empty() { user } else { &owner[..owner.len().min(MAX_AES_256_PASSWORD)] };
        let file_key = random_bytes(AES_256_KEY_LEN)?;
        let salts = random_bytes(4 * SALT_LEN)?;
        let (user_salts, owner_salts) = salts.split_at(2 * SALT_LEN);
        let mut params = Self {
            encrypt_metadata: true,
            id: id.to_vec(),
            key_len: AES_256_KEY_LEN,
            owner: Vec::new(),
            owner_key: Vec::new(),
            permissions,
            revision: REVISION_AES_256,
            user: Vec::new(),
            user_key: Vec::new(),
        };
        let zero_iv = [0; AES_BLOCK];
        let (user_validation, user_key_salt) = user_salts.split_at(SALT_LEN);
        let mut user_entry = params.hash(user, user_validation, &[])?.to_vec();
        user_entry.extend_from_slice(user_salts);
        params.user_key = aes_cbc_raw_encrypt(&params.hash(user, user_key_salt, &[])?, &zero_iv, &file_key)?;
        let (owner_validation, owner_key_salt) = owner_salts.split_at(SALT_LEN);
        let mut owner_entry = params.hash(owner, owner_validation, &user_entry)?.to_vec();
        owner_entry.extend_from_slice(owner_salts);
        params.owner_key = aes_cbc_raw_encrypt(&params.hash(owner, owner_key_salt, &user_entry)?, &zero_iv, &file_key)?;
        params.owner = owner_entry;
        params.user = user_entry;
        let mut block = permissions.to_le_bytes().to_vec();
        block.extend_from_slice(&PERMS_MARKER);
        block.extend_from_slice(&random_bytes(PERMS_RANDOM_LEN)?);
        let perms = aes_cbc_raw_encrypt(&file_key, &zero_iv, &block)?;
        Ok(NewHandler { file_key, params, perms })
    }

    // --------------------------------------------------------------------
    // Reading
    // --------------------------------------------------------------------

    /// Reads the handler's values from a resolved `/Encrypt` dictionary.
    pub(crate) fn from_dict(dict: &Dictionary, id: &[u8]) -> Result<Self> {
        let bytes = |key: &[u8]| match dict.get(key) {
            Some(Object::String(string)) => string.bytes.to_vec(),
            Some(_) | None => Vec::new(),
        };
        let integer = |key: &[u8]| dict.get(key).and_then(|value| value.as_integer().ok());
        let revision = integer(b"R").ok_or(Error::Encryption(EncryptionError::Malformed("no /R")))?;
        let key_bits = if revision >= REVISION_AES_256_DRAFT {
            256
        } else if revision == 2 {
            DEFAULT_KEY_BITS
        } else if revision == REVISION_AES_128 {
            integer(b"Length").or_else(|| filter_key_bits(dict)).unwrap_or(AES_128_KEY_BITS)
        } else {
            integer(b"Length").unwrap_or(DEFAULT_KEY_BITS)
        };
        let key_len = usize::try_from(key_bits / 8).unwrap_or(0);
        if !(5..=32).contains(&key_len) {
            return Err(Error::Encryption(EncryptionError::UnsupportedKeyLength(key_bits)));
        }
        // Before AES-256 a key is cut from an MD5 digest, so a longer one is
        // a mistake in the file, and only the digest can be meant.
        let key_len = if revision >= REVISION_AES_256_DRAFT { key_len } else { key_len.min(MD5_LEN) };
        Ok(Self {
            encrypt_metadata: !matches!(dict.get(b"EncryptMetadata"), Some(Object::Boolean(false))),
            id: id.to_vec(),
            key_len,
            owner: bytes(b"O"),
            owner_key: bytes(b"OE"),
            // /P is a signed 32-bit value; some writers store it unsigned.
            #[expect(clippy::cast_possible_truncation, reason = "/P is 32 bits by definition")]
            permissions: integer(b"P").unwrap_or(0) as i32,
            revision,
            user: bytes(b"U"),
            user_key: bytes(b"UE"),
        })
    }

    /// The file key, if `password` is the user or the owner password.
    pub(crate) fn file_key(&self, password: &[u8]) -> Result<Option<Vec<u8>>> {
        if self.revision >= REVISION_AES_256_DRAFT {
            return self.aes_256_key(password);
        }
        if let Some(key) = self.rc4_era_file_key(password)? {
            return Ok(Some(key));
        }
        if let Ok(text) = std::str::from_utf8(password)
            && !text.is_ascii()
            && let Some(encoded) = encode_pdf_doc(text)
        {
            return self.rc4_era_file_key(&encoded);
        }
        Ok(None)
    }

    fn rc4_era_file_key(&self, password: &[u8]) -> Result<Option<Vec<u8>>> {
        if let Some(key) = self.user_key_if_valid(password)? {
            return Ok(Some(key));
        }
        let user_password = self.user_password_from_owner(password)?;
        self.user_key_if_valid(&user_password)
    }

    // --------------------------------------------------------------------
    // Revisions 2 to 4
    // --------------------------------------------------------------------

    /// Algorithm 2: the file key computed from a user password.
    fn rc4_era_key(&self, password: &[u8]) -> Vec<u8> {
        let padded = pad_password(password);
        let permissions = self.permissions.to_le_bytes();
        let no_metadata: &[u8] = if self.revision >= 4 && !self.encrypt_metadata { &[0xFF; 4] } else { &[] };
        let mut key = md5(&[&padded, &self.owner, &permissions, &self.id, no_metadata]).to_vec();
        if self.revision >= 3 {
            for _ in 0..KEY_HASH_ROUNDS {
                key = md5(&[&key[..self.key_len]]).to_vec();
            }
        }
        key.truncate(self.key_len);
        key
    }

    /// Algorithms 4 and 5: the key, if the password is the user password.
    fn user_key_if_valid(&self, password: &[u8]) -> Result<Option<Vec<u8>>> {
        let key = self.rc4_era_key(password);
        let valid = if self.revision == 2 {
            rc4(&key, &PASSWORD_PADDING)? == self.user
        } else {
            let mut check = rc4(&key, &md5(&[&PASSWORD_PADDING, &self.id]))?;
            for round in 1..RC4_ROUNDS {
                check = rc4(&xor_key(&key, round), &check)?;
            }
            self.user.get(..AES_BLOCK) == Some(&check[..AES_BLOCK])
        };
        Ok(valid.then_some(key))
    }

    /// Algorithm 7: recovers the user password from the owner password.
    fn user_password_from_owner(&self, owner_password: &[u8]) -> Result<Vec<u8>> {
        let mut digest = md5(&[&pad_password(owner_password)]).to_vec();
        if self.revision >= 3 {
            for _ in 0..KEY_HASH_ROUNDS {
                digest = md5(&[&digest]).to_vec();
            }
        }
        let key = &digest[..self.key_len];
        if self.revision == 2 {
            return rc4(key, &self.owner);
        }
        let mut password = self.owner.clone();
        for round in (0..RC4_ROUNDS).rev() {
            password = rc4(&xor_key(key, round), &password)?;
        }
        Ok(password)
    }

    // --------------------------------------------------------------------
    // Revisions 5 and 6
    // --------------------------------------------------------------------

    /// Algorithm 2.A: the file key of AES-256, from either password.
    fn aes_256_key(&self, password: &[u8]) -> Result<Option<Vec<u8>>> {
        if self.user.len() < USER_ENTRY_LEN || self.owner.len() < USER_ENTRY_LEN {
            return Err(Error::Encryption(EncryptionError::Malformed("/U or /O is too short")));
        }
        let password = &password[..password.len().min(MAX_AES_256_PASSWORD)];
        let user_data = &self.user[..USER_ENTRY_LEN];
        let owner_hash = self.hash(password, &self.owner[VALIDATION_SALT], user_data)?;
        let (salt, extra, wrapped) = if owner_hash[..] == self.owner[..HASH_LEN] {
            (&self.owner[KEY_SALT], user_data, &self.owner_key)
        } else if self.hash(password, &self.user[VALIDATION_SALT], &[])?[..] == self.user[..HASH_LEN] {
            (&self.user[KEY_SALT], &[][..], &self.user_key)
        } else {
            return Ok(None);
        };
        let intermediate = self.hash(password, salt, extra)?;
        let key = aes_cbc_raw_decrypt(&intermediate, &[0; AES_BLOCK], wrapped.get(..HASH_LEN).unwrap_or(&[]))?;
        Ok(Some(key))
    }

    /// The hash of revision 5 (one SHA-256) or 6 (Algorithm 2.B).
    fn hash(&self, password: &[u8], salt: &[u8], user_data: &[u8]) -> Result<[u8; HASH_LEN]> {
        let mut digest = Sha256::new();
        digest.update(password);
        digest.update(salt);
        digest.update(user_data);
        let first: [u8; HASH_LEN] = digest.finalize().into();
        if self.revision == REVISION_AES_256_DRAFT {
            return Ok(first);
        }
        hash_2b(password, first.to_vec(), user_data)
    }
}

/// Algorithm 2.B of ISO 32000-2.
fn hash_2b(password: &[u8], mut key: Vec<u8>, user_data: &[u8]) -> Result<[u8; HASH_LEN]> {
    let mut round = 0;
    loop {
        let block: Vec<u8> = [password, &key, user_data].concat();
        let repeated = block.repeat(VALIDATION_INPUT_REPEAT);
        let encrypted = aes_cbc_raw_encrypt(&key[..AES_BLOCK], &key[AES_BLOCK..2 * AES_BLOCK], &repeated)?;
        let selector = encrypted[..AES_BLOCK].iter().map(|&byte| u32::from(byte)).sum::<u32>() % 3;
        key = match selector {
            0 => Sha256::digest(&encrypted).to_vec(),
            1 => Sha384::digest(&encrypted).to_vec(),
            _ => Sha512::digest(&encrypted).to_vec(),
        };
        round += 1;
        let last = usize::from(*encrypted.last().unwrap_or(&0));
        if round >= MIN_HASH_ROUNDS && last + MIN_HASH_ROUNDS / 2 <= round {
            break;
        }
    }
    let mut out = [0; HASH_LEN];
    out.copy_from_slice(&key[..HASH_LEN]);
    Ok(out)
}

/// A password truncated or padded to 32 bytes.
fn pad_password(password: &[u8]) -> [u8; 32] {
    let mut out = PASSWORD_PADDING;
    let len = password.len().min(out.len());
    out[..len].copy_from_slice(&password[..len]);
    out[len..].copy_from_slice(&PASSWORD_PADDING[..PASSWORD_PADDING.len() - len]);
    out
}

fn xor_key(key: &[u8], round: u8) -> Vec<u8> {
    key.iter().map(|&byte| byte ^ round).collect()
}

/// The key length in bits that the stream crypt filter, `/StmF` in
/// `/CF`, gives with its `/Length`.
fn filter_key_bits(dict: &Dictionary) -> Option<i64> {
    let name = dict.get(b"StmF")?.as_name().ok()?;
    let Some(Object::Dictionary(filters)) = dict.get(b"CF") else { return None };
    let Some(Object::Dictionary(filter)) = filters.get(name) else { return None };
    let length = filter.get(b"Length")?.as_integer().ok()?;
    Some(if length <= MAX_KEY_BYTES { length * i64::from(u8::BITS) } else { length })
}

// ========================================================================
// Tests
// ========================================================================

#[cfg(test)]
mod tests {
    use super::*;
    use crate::internal::core::syntax::Name;

    const ID: &[u8] = b"0123456789abcdef";

    #[test]
    fn test_revision_4_key_length_comes_from_its_crypt_filter() {
        let key_len = |filter_length: Option<i64>| {
            let mut filter = Dictionary::new();
            if let Some(length) = filter_length {
                filter.insert(b"Length", length);
            }
            let filters = Dictionary::from_iter([(Name::from(b"StdCF"), Object::Dictionary(filter))]);
            let mut dict = Dictionary::new();
            dict.insert(b"R", REVISION_AES_128);
            dict.insert(b"StmF", Object::Name(Name::from(b"StdCF")));
            dict.insert(b"CF", Object::Dictionary(filters));
            StandardParams::from_dict(&dict, ID).unwrap().key_len
        };
        // In bytes, in bits, or missing: 128 bits each time.
        assert_eq!(key_len(Some(16)), AES_128_KEY_LEN);
        assert_eq!(key_len(Some(128)), AES_128_KEY_LEN);
        assert_eq!(key_len(None), AES_128_KEY_LEN);
        assert_eq!(key_len(Some(5)), 5);
        // Longer than the digest the key is cut from.
        assert_eq!(key_len(Some(256)), AES_128_KEY_LEN);
    }

    #[test]
    fn test_aes_128_handler_opens_with_both_passwords() {
        let handler = StandardParams::create_aes_128(b"user", b"owner", -4, ID).unwrap();
        assert_eq!(handler.params.file_key(b"user").unwrap(), Some(handler.file_key.clone()));
        assert_eq!(handler.params.file_key(b"owner").unwrap(), Some(handler.file_key));
        assert_eq!(handler.params.file_key(b"wrong").unwrap(), None);
    }

    #[test]
    fn test_aes_256_handler_opens_with_both_passwords() {
        let handler = StandardParams::create_aes_256(b"user", b"owner", -4, ID).unwrap();
        assert_eq!(handler.params.file_key(b"user").unwrap(), Some(handler.file_key.clone()));
        assert_eq!(handler.params.file_key(b"owner").unwrap(), Some(handler.file_key));
        assert_eq!(handler.params.file_key(b"wrong").unwrap(), None);
    }

    #[test]
    fn test_aes_256_perms_decrypt_to_permissions() {
        let handler = StandardParams::create_aes_256(b"", b"", -44, ID).unwrap();
        let plain = aes_cbc_raw_decrypt(&handler.file_key, &[0; AES_BLOCK], &handler.perms).unwrap();
        assert_eq!(plain[..4], (-44_i32).to_le_bytes());
        assert_eq!(plain[4..12], PERMS_MARKER);
    }

    #[test]
    fn test_empty_owner_password_falls_back_to_user() {
        let handler = StandardParams::create_aes_128(b"secret", b"", -4, ID).unwrap();
        assert_eq!(handler.params.file_key(b"").unwrap(), None);
        assert!(handler.params.file_key(b"secret").unwrap().is_some());
    }
}
