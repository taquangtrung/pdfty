//! Decrypting files encrypted by another tool with every standard method,
//! and encrypting files that pdfty and another reader can open again.

use std::sync::Arc;

use bytes::Bytes;
use pdfty::error::EncryptionError;
use pdfty::filter::{decode, filter_steps};
use pdfty::model::pages;
use pdfty::write::{Encryption, EncryptionAlgorithm, Permissions, SaveMode, SaveOptions, save};
use pdfty::{Dictionary, Object, PdfString, Stream};
use pdfty::{Error, OpenOptions, SecurityHandler, StandardHandler, Store};

const ENCRYPTED: [&str; 5] = ["rc4-40", "rc4-128", "aes-128", "aes-256", "aes-256-compressed"];
/// What the incremental updates below write into the page's content stream.
const NEW_CONTENTS: &[u8] = b"BT /F1 12 Tf 10 10 Td (Changed) Tj ET";
/// What they write into the information dictionary's title.
const NEW_TITLE: &[u8] = b"New Title";

/// A handler of another name that finds keys as the standard one does.
#[derive(Debug)]
struct Renamed(StandardHandler);

impl SecurityHandler for Renamed {
    fn filter(&self) -> &[u8] {
        b"Test.Ren"
    }

    fn file_key(&self, encrypt: &Dictionary, id: &[u8]) -> Result<Option<Vec<u8>>, Error> {
        self.0.file_key(encrypt, id)
    }
}

fn fixture(name: &str) -> Bytes {
    let path = format!("{}/tests/encrypted/{name}.pdf", env!("CARGO_MANIFEST_DIR"));
    Bytes::from(std::fs::read(path).unwrap())
}

fn open(data: Bytes, password: &[u8]) -> Result<Store, Error> {
    Store::open(data, OpenOptions::default().with_password(Some(password.to_vec())))
}

fn title(store: &Store) -> Vec<u8> {
    let info = store.trailer().get(b"Info").and_then(Object::as_reference).unwrap();
    let info = store.get(info).unwrap();
    let Some(Object::String(title)) = info.as_dict().unwrap().get(b"Title") else { panic!("no title") };
    title.bytes.to_vec()
}

fn page_text(store: &Store) -> Vec<u8> {
    let page = &pages(store).unwrap()[0];
    let contents = store.resolve(page.dict.get(b"Contents").unwrap()).unwrap();
    let stream = contents.as_stream().unwrap();
    decode(stream.data.clone(), &filter_steps(&stream.dict).unwrap(), store.limits()).unwrap().data.to_vec()
}

#[test]
fn test_user_and_owner_passwords_decrypt_strings_and_streams() {
    for name in ENCRYPTED {
        for password in [b"user".as_slice(), b"owner"] {
            let store = open(fixture(name), password).unwrap_or_else(|error| panic!("{name}: {error}"));
            assert_eq!(title(&store), b"Secret Title", "{name}");
            assert!(page_text(&store).windows(5).any(|w| w == b"Hello"), "{name}");
        }
    }
}

#[test]
fn test_wrong_password_is_rejected() {
    for name in ENCRYPTED {
        assert!(
            matches!(open(fixture(name), b"nope"), Err(Error::Encryption(EncryptionError::WrongPassword))),
            "{name}"
        );
    }
}

#[test]
fn test_empty_user_password_opens_without_one() {
    let store = Store::open(fixture("aes-128-empty-user"), OpenOptions::default()).unwrap();
    assert_eq!(title(&store), b"Secret Title");
}

#[test]
fn test_full_rewrite_writes_a_decrypted_file() {
    let store = open(fixture("aes-256"), b"user").unwrap();
    let saved = save(&store, SaveMode::FullRewrite, &SaveOptions::default()).unwrap();
    let reopened = Store::open(Bytes::from(saved), OpenOptions::default()).unwrap();
    assert!(!reopened.is_encrypted());
    assert!(reopened.trailer().get(b"Encrypt").is_none());
    assert_eq!(title(&reopened), b"Secret Title");
    assert!(page_text(&reopened).windows(5).any(|w| w == b"Hello"));
}

/// An incremental update of `data`, opened with `password`: a new title
/// in the information dictionary and a new content stream.
fn updated(data: Bytes, password: &[u8]) -> Vec<u8> {
    let mut store = open(data, password).unwrap();
    let info = store.trailer().get(b"Info").and_then(Object::as_reference).unwrap();
    let mut dict = store.get(info).unwrap().as_dict().unwrap().clone();
    dict.insert(b"Title", Object::String(PdfString::literal(NEW_TITLE)));
    store.update(info, Object::Dictionary(dict));
    let contents = pages(&store).unwrap()[0].dict.get(b"Contents").and_then(Object::as_reference).unwrap();
    store.update(contents, Object::Stream(Stream::new(Dictionary::new(), NEW_CONTENTS)));
    save(&store, SaveMode::Incremental, &SaveOptions::default()).unwrap()
}

/// Opens the incremental update `saved` of a file of `data` bytes, which
/// must still be encrypted and still start with the original file.
fn reopened(saved: &[u8], data: &[u8], password: &[u8]) -> Store {
    assert!(saved.starts_with(data));
    let store = open(Bytes::copy_from_slice(saved), password).unwrap();
    assert!(store.is_encrypted());
    store
}

#[test]
fn test_incremental_save_of_encrypted_file_keeps_its_key() {
    for name in ENCRYPTED {
        let data = fixture(name);
        let saved = updated(data.clone(), b"user");
        // Nothing the update adds is in the clear.
        let added = &saved[data.len()..];
        for clear in [NEW_TITLE, NEW_CONTENTS] {
            assert!(
                !added.windows(clear.len()).any(|window| window == clear),
                "{name}: {}",
                String::from_utf8_lossy(clear)
            );
        }
        for password in [b"user".as_slice(), b"owner"] {
            let store = reopened(&saved, &data, password);
            assert_eq!(title(&store), NEW_TITLE, "{name}");
            assert!(page_text(&store).starts_with(NEW_CONTENTS), "{name}");
        }
    }
}

#[test]
fn test_incremental_save_keeps_the_key_of_a_file_with_object_streams() {
    for algorithm in [EncryptionAlgorithm::Aes128, EncryptionAlgorithm::Aes256] {
        let data = Bytes::from(encrypted_copy(algorithm, true));
        let saved = updated(data.clone(), b"new user");
        let store = reopened(&saved, &data, b"new owner");
        assert_eq!(title(&store), NEW_TITLE, "{algorithm:?}");
        assert!(page_text(&store).starts_with(NEW_CONTENTS), "{algorithm:?}");
    }
}

#[test]
fn test_incremental_save_writes_the_encrypt_object_in_the_clear() {
    // What pdfty encrypts keeps `/Encrypt` in an object of its own.
    let data = Bytes::from(encrypted_copy(EncryptionAlgorithm::Aes128, false));
    let mut store = open(data.clone(), b"new user").unwrap();
    let encrypt = store.trailer().get(b"Encrypt").and_then(Object::as_reference).unwrap();
    store.update(encrypt, store.get(encrypt).unwrap().as_ref().clone());
    let saved = save(&store, SaveMode::Incremental, &SaveOptions::default()).unwrap();
    assert_eq!(title(&reopened(&saved, &data, b"new user")), b"Secret Title");
}

fn encrypted_copy(algorithm: EncryptionAlgorithm, object_streams: bool) -> Vec<u8> {
    let store = open(fixture("aes-128"), b"user").unwrap();
    let encryption = Encryption::new(algorithm, b"new user".to_vec(), b"new owner".to_vec())
        .with_permissions(Permissions { copy: false, ..Permissions::default() });
    let options = SaveOptions::default()
        .with_compress_streams(object_streams)
        .with_encryption(Some(encryption))
        .with_object_streams(object_streams);
    save(&store, SaveMode::FullRewrite, &options).unwrap()
}

#[test]
fn test_file_of_another_handler_opens_only_with_that_handler() {
    // A name as long as `Standard` keeps every offset in place.
    let mut saved = encrypted_copy(EncryptionAlgorithm::Aes128, false);
    let at = saved.windows(b"/Standard".len()).position(|window| window == b"/Standard").unwrap();
    saved[at..at + b"/Standard".len()].copy_from_slice(b"/Test.Ren");
    let saved = Bytes::from(saved);
    let unknown = EncryptionError::UnsupportedHandler("Test.Ren".to_owned());
    assert!(matches!(open(saved.clone(), b"new user"), Err(Error::Encryption(error)) if error == unknown));
    let with = |password: &[u8]| {
        let handler = Arc::new(Renamed(StandardHandler::new(password.to_vec())));
        Store::open(saved.clone(), OpenOptions::default().with_handler(handler))
    };
    assert!(matches!(with(b"nope"), Err(Error::Encryption(EncryptionError::WrongPassword))));
    let store = with(b"new user").unwrap();
    assert_eq!(title(&store), b"Secret Title");
    assert!(page_text(&store).starts_with(b"BT"));
}

#[test]
fn test_repaired_file_finds_objects_in_encrypted_object_streams() {
    let mut saved = encrypted_copy(EncryptionAlgorithm::Aes128, true);
    // Point startxref at nothing, so the cross-reference data is rebuilt.
    let at = saved.windows(b"startxref".len()).rposition(|window| window == b"startxref").unwrap();
    saved.truncate(at);
    saved.extend_from_slice(b"startxref\n1\n%%EOF\n");
    let store = open(Bytes::from(saved), b"new user").unwrap();
    assert!(store.is_repaired());
    assert_eq!(title(&store), b"Secret Title");
    assert!(page_text(&store).starts_with(b"BT"));
}

#[test]
fn test_encrypted_save_opens_with_both_new_passwords() {
    for algorithm in [EncryptionAlgorithm::Aes128, EncryptionAlgorithm::Aes256] {
        for object_streams in [false, true] {
            let saved = Bytes::from(encrypted_copy(algorithm, object_streams));
            assert!(!saved.windows(b"Secret Title".len()).any(|window| window == b"Secret Title"));
            for password in [b"new user".as_slice(), b"new owner"] {
                let store = open(saved.clone(), password).unwrap();
                assert!(store.is_encrypted());
                assert_eq!(title(&store), b"Secret Title", "{algorithm:?} {object_streams}");
                assert!(page_text(&store).starts_with(b"BT"), "{algorithm:?} {object_streams}");
            }
            assert!(matches!(open(saved, b"user"), Err(Error::Encryption(_))));
        }
    }
}

#[test]
fn test_encrypted_save_records_permissions() {
    let saved = Bytes::from(encrypted_copy(EncryptionAlgorithm::Aes256, false));
    let store = open(saved, b"new user").unwrap();
    let encrypt = store.trailer().get(b"Encrypt").and_then(Object::as_reference).unwrap();
    let encrypt = store.get(encrypt).unwrap();
    let p = encrypt.as_dict().unwrap().get(b"P").and_then(|p| p.as_integer().ok());
    assert_eq!(p, Some(i64::from(Permissions { copy: false, ..Permissions::default() }.to_p())));
}

#[test]
fn test_permission_bits() {
    assert_eq!(Permissions::default().to_p(), -4);
    assert_eq!(Permissions { print: false, ..Permissions::default() }.to_p(), -8);
    assert_eq!(Permissions { copy: false, ..Permissions::default() }.to_p(), -20);
}

#[test]
fn test_incremental_save_cannot_encrypt() {
    let store = open(fixture("aes-128"), b"user").unwrap();
    let options = SaveOptions::default().with_encryption(Some(Encryption::new(
        EncryptionAlgorithm::Aes256,
        Vec::new(),
        Vec::new(),
    )));
    let saved = save(&store, SaveMode::Incremental, &options);
    assert!(matches!(saved, Err(Error::Encryption(EncryptionError::NeedsFullRewrite))));
}

/// An independent reader opens what pdfty encrypts, if it is installed.
#[test]
fn test_external_reader_opens_encrypted_save() {
    if std::process::Command::new("mutool").arg("-v").output().is_err() {
        return;
    }
    let dir = std::env::temp_dir().join(format!("pdfty-encrypt-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for algorithm in [EncryptionAlgorithm::Aes128, EncryptionAlgorithm::Aes256] {
        let path = dir.join(format!("{algorithm:?}.pdf"));
        std::fs::write(&path, encrypted_copy(algorithm, true)).unwrap();
        for password in ["new user", "new owner"] {
            let output = std::process::Command::new("mutool")
                .args(["draw", "-q", "-p", password, "-F", "txt"])
                .arg(&path)
                .output()
                .unwrap();
            assert!(output.status.success(), "{algorithm:?} {password}: {}", String::from_utf8_lossy(&output.stderr));
        }
        let output = std::process::Command::new("mutool").args(["info", "-p", "new user"]).arg(&path).output().unwrap();
        assert!(String::from_utf8_lossy(&output.stdout).contains("Pages: 1"), "{algorithm:?}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}

/// An independent reader opens what an incremental update of an encrypted
/// file added and decrypts it, if it is installed.
#[test]
fn test_external_reader_reads_an_incremental_update_of_an_encrypted_file() {
    if std::process::Command::new("mutool").arg("-v").output().is_err() {
        return;
    }
    let dir = std::env::temp_dir().join(format!("pdfty-encrypt-update-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    for name in ENCRYPTED {
        let data = fixture(name);
        let info = open(data.clone(), b"user").unwrap().trailer().get(b"Info").and_then(Object::as_reference).unwrap();
        let path = dir.join(format!("{name}.pdf"));
        std::fs::write(&path, updated(data, b"user")).unwrap();
        let drawn = std::process::Command::new("mutool")
            .args(["draw", "-q", "-p", "user", "-F", "txt"])
            .arg(&path)
            .output()
            .unwrap();
        assert!(drawn.status.success(), "{name}: {}", String::from_utf8_lossy(&drawn.stderr));
        let shown = std::process::Command::new("mutool")
            .args(["show", "-p", "user"])
            .arg(&path)
            .arg(info.number.to_string())
            .output()
            .unwrap();
        let shown = String::from_utf8_lossy(&shown.stdout);
        assert!(shown.contains(String::from_utf8_lossy(NEW_TITLE).as_ref()), "{name}: {shown}");
    }
    std::fs::remove_dir_all(&dir).unwrap();
}
