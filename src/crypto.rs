//! Encryption of upstream API keys stored in the database (XChaCha20-Poly1305).
//!
//! The 32-byte key lives in its own file (default: `secret.key` next to the database,
//! mode 0600), created on first start. A copy of the database alone does not reveal
//! the upstream keys; keep the key file with backups or the stored keys must be re-entered.

use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use anyhow::{Context, bail};
use chacha20poly1305::aead::{Aead, AeadCore, KeyInit, OsRng};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};

pub struct Secret(XChaCha20Poly1305);

impl Secret {
    pub fn load_or_create(path: &Path) -> anyhow::Result<Self> {
        let bytes = match std::fs::read(path) {
            Ok(b) => b,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let key = XChaCha20Poly1305::generate_key(&mut OsRng);
                let mut f = std::fs::OpenOptions::new()
                    .write(true)
                    .create_new(true)
                    .mode(0o600)
                    .open(path)
                    .with_context(|| format!("creating {}", path.display()))?;
                f.write_all(&key)?;
                key.to_vec()
            }
            Err(e) => return Err(e).with_context(|| format!("reading {}", path.display())),
        };
        if bytes.len() != 32 {
            bail!("{}: expected 32 bytes", path.display());
        }
        Ok(Self(XChaCha20Poly1305::new_from_slice(&bytes)?))
    }

    #[cfg(test)]
    pub fn test() -> Self {
        Self(XChaCha20Poly1305::new(&XChaCha20Poly1305::generate_key(
            &mut OsRng,
        )))
    }

    pub fn encrypt(&self, plain: &str) -> String {
        let nonce = XChaCha20Poly1305::generate_nonce(&mut OsRng);
        let ct = self
            .0
            .encrypt(&nonce, plain.as_bytes())
            .expect("encryption does not fail");
        let mut out = String::from("v1:");
        for b in nonce.iter().chain(ct.iter()) {
            out.push_str(&format!("{b:02x}"));
        }
        out
    }

    pub fn decrypt(&self, stored: &str) -> anyhow::Result<String> {
        let hex = stored.strip_prefix("v1:").context("unknown format")?;
        if hex.len() % 2 != 0 || hex.len() < 48 * 2 {
            bail!("too short");
        }
        let raw = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16))
            .collect::<Result<Vec<u8>, _>>()?;
        let (nonce, ct) = raw.split_at(24);
        let plain = self
            .0
            .decrypt(XNonce::from_slice(nonce), ct)
            .map_err(|_| anyhow::anyhow!("wrong key file or damaged value"))?;
        Ok(String::from_utf8(plain)?)
    }
}

/// The end of a secret, to recognize it in the UI: at most 4 characters and at most a quarter
/// of it, so a short secret is not given away (nothing at all for fewer than 4 characters).
pub fn hint(secret: &str) -> String {
    let chars: Vec<char> = secret.chars().collect();
    let shown = (chars.len() / 4).min(4);
    chars[chars.len() - shown..].iter().collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_tamper() {
        let s = Secret::test();
        let enc = s.encrypt("sk-abc123");
        assert!(enc.starts_with("v1:") && !enc.contains("abc123"));
        assert_eq!(s.decrypt(&enc).unwrap(), "sk-abc123");
        let mut bad = enc.clone();
        bad.replace_range(bad.len() - 2.., "00");
        assert!(s.decrypt(&bad).is_err());
        assert!(Secret::test().decrypt(&enc).is_err());
        assert_eq!(hint("sk-abcdef0123456789"), "6789");
        assert_eq!(hint("sk-abc123"), "23", "9 characters: a quarter, not 4");
        assert_eq!(hint("abcd"), "d");
        assert_eq!(hint("abc"), "");
        assert_eq!(hint(""), "");
        assert_eq!(hint("çğıöşü-çğıöşü-çğ"), "ü-çğ");
    }
}
