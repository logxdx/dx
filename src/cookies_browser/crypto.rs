//! The ciphers behind Chromium's cookie encryption: PBKDF2-HMAC-SHA1 key derivation, AES-128-CBC (Linux, macOS)
//! and AES-256-GCM (Windows).

use sha1::{Digest, Sha1};

fn hmac_sha1(key: &[u8], parts: &[&[u8]]) -> [u8; 20] {
    let mut k = [0u8; 64];
    if key.len() > 64 {
        k[..20].copy_from_slice(&Sha1::digest(key));
    } else {
        k[..key.len()].copy_from_slice(key);
    }
    let mut inner = Sha1::new();
    inner.update(k.map(|b| b ^ 0x36));
    for p in parts {
        inner.update(p);
    }
    let ih = inner.finalize();
    let mut outer = Sha1::new();
    outer.update(k.map(|b| b ^ 0x5c));
    outer.update(ih);
    outer.finalize().into()
}

/// PBKDF2-HMAC-SHA1, one block (enough for keys up to 20 bytes).
pub fn pbkdf2_sha1(password: &[u8], salt: &[u8], iterations: u32, out: &mut [u8]) {
    assert!(out.len() <= 20);
    let mut u = hmac_sha1(password, &[salt, &1u32.to_be_bytes()]);
    let mut t = u;
    for _ in 1..iterations {
        u = hmac_sha1(password, &[&u]);
        for (a, b) in t.iter_mut().zip(u) {
            *a ^= b;
        }
    }
    out.copy_from_slice(&t[..out.len()]);
}

/// Chromium's AES key from a password: PBKDF2-HMAC-SHA1, salt `saltysalt`, 16 bytes.
pub fn chromium_key(password: &[u8], iterations: u32) -> [u8; 16] {
    let mut k = [0u8; 16];
    pbkdf2_sha1(password, b"saltysalt", iterations, &mut k);
    k
}

/// AES-128-CBC with Chromium's IV (16 spaces) and PKCS#7 padding; None when the padding is wrong (the wrong key).
pub fn aes128_cbc_decrypt(key: &[u8; 16], data: &[u8]) -> Option<Vec<u8>> {
    use aes::cipher::{block_padding::Pkcs7, BlockDecryptMut, KeyIvInit};
    if data.is_empty() || !data.len().is_multiple_of(16) {
        return None;
    }
    cbc::Decryptor::<aes::Aes128>::new(key.into(), &[b' '; 16].into()).decrypt_padded_vec_mut::<Pkcs7>(data).ok()
}

/// AES-256-GCM: `data` is nonce (12 bytes), ciphertext, tag (16 bytes). None when the tag doesn't check.
#[cfg(windows)]
pub fn aes256_gcm_decrypt(key: &[u8], data: &[u8]) -> Option<Vec<u8>> {
    use aes_gcm::aead::{Aead, KeyInit};
    if data.len() < 12 + 16 || key.len() != 32 {
        return None;
    }
    let cipher = aes_gcm::Aes256Gcm::new_from_slice(key).ok()?;
    cipher.decrypt(aes_gcm::Nonce::from_slice(&data[..12]), &data[12..]).ok()
}

#[cfg(not(windows))]
pub fn aes256_gcm_decrypt(_key: &[u8], _data: &[u8]) -> Option<Vec<u8>> {
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    #[test]
    fn pbkdf2_rfc6070() {
        let mut k = [0u8; 20];
        pbkdf2_sha1(b"password", b"salt", 1, &mut k);
        assert_eq!(hex(&k), "0c60c80f961f0e71f3a9b524af6012062fe037a6");
        pbkdf2_sha1(b"password", b"salt", 2, &mut k);
        assert_eq!(hex(&k), "ea6c014dc72d6f8ccd1ed92ace1d41f0d8de8957");
        pbkdf2_sha1(b"password", b"salt", 4096, &mut k);
        assert_eq!(hex(&k), "4b007901b765489abead49d926f721d065a429c1");
    }

    #[test]
    fn chromium_linux_v10_key() {
        // PBKDF2-HMAC-SHA1("peanuts", "saltysalt", 1)[..16], the key every Chromium on Linux uses for v10.
        assert_eq!(hex(&chromium_key(b"peanuts", 1)), "fd621fe5a2b402539dfa147ca9272778");
    }

    /// A v10 value made with `printf 'hello' | openssl enc -aes-128-cbc -K fd621fe5a2b402539dfa147ca9272778
    /// -iv 20202020202020202020202020202020`.
    #[test]
    fn decrypts_known_v10_vector() {
        let key = chromium_key(b"peanuts", 1);
        let ct = [0xceu8, 0x9b, 0x84, 0x9d, 0x98, 0x4a, 0x1c, 0xed, 0xb8, 0xba, 0x4e, 0xea, 0x78, 0x2c, 0x26, 0x80];
        assert_eq!(aes128_cbc_decrypt(&key, &ct).as_deref(), Some(&b"hello"[..]));
        assert_eq!(aes128_cbc_decrypt(&chromium_key(b"", 1), &ct), None, "wrong key: bad padding");
    }
}
