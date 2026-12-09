use ring::{
    aead, digest,
    rand::{SecureRandom, SystemRandom},
};

fn decode(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2)
        || !s
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}
fn encode(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
pub(crate) fn parse_key(s: &str) -> Option<[u8; 32]> {
    decode(s)?.try_into().ok()
}
fn key(key: &[u8; 32]) -> Option<aead::LessSafeKey> {
    Some(aead::LessSafeKey::new(
        aead::UnboundKey::new(&aead::CHACHA20_POLY1305, key).ok()?,
    ))
}
pub(crate) fn encrypt(key_bytes: &[u8; 32], session_id: &str, plaintext: &str) -> Option<String> {
    let mut nonce = [0u8; 12];
    SystemRandom::new().fill(&mut nonce).ok()?;
    let mut data = plaintext.as_bytes().to_vec();
    key(key_bytes)?
        .seal_in_place_append_tag(
            aead::Nonce::assume_unique_for_key(nonce),
            aead::Aad::from(format!("chaster-bedtime-secret-v2:{session_id}")),
            &mut data,
        )
        .ok()?;
    Some(format!("v2:{}:{}", encode(&nonce), encode(&data)))
}
pub(crate) fn decrypt(key_bytes: &[u8; 32], session_id: &str, ciphertext: &str) -> Option<String> {
    let mut parts = ciphertext.split(':');
    if parts.next()? != "v2" {
        return None;
    }
    let nonce: [u8; 12] = decode(parts.next()?)?.try_into().ok()?;
    let mut data = decode(parts.next()?)?;
    if parts.next().is_some() || data.len() != 80 {
        return None;
    }
    let plain = key(key_bytes)?
        .open_in_place(
            aead::Nonce::assume_unique_for_key(nonce),
            aead::Aad::from(format!("chaster-bedtime-secret-v2:{session_id}")),
            &mut data,
        )
        .ok()?;
    String::from_utf8(plain.to_vec()).ok()
}

pub(crate) fn secret_fingerprint(
    key_bytes: &[u8; 32],
    session_id: &str,
    ciphertext: &str,
) -> Option<[u8; 32]> {
    let plain = decrypt(key_bytes, session_id, ciphertext)
        .filter(|s| crate::configuration::valid_secret(s))?;
    digest::digest(&digest::SHA256, plain.as_bytes())
        .as_ref()
        .try_into()
        .ok()
}

pub(crate) fn plain_fingerprint(secret: &str) -> [u8; 32] {
    digest::digest(&digest::SHA256, secret.as_bytes())
        .as_ref()
        .try_into()
        .expect("SHA-256 digest is 32 bytes")
}
