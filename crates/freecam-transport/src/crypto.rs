use std::sync::atomic::{AtomicU64, Ordering};

use bytes::Bytes;
use chacha20poly1305::{
    ChaCha20Poly1305, Key, Nonce,
    aead::{Aead, KeyInit},
};
use hkdf::Hkdf;
use rand::RngCore;
use sha2::Sha256;
use x25519_dalek::{PublicKey, StaticSecret};

use freecam_protocol::frame::{PacketType, WireFrame, frame_flags};

use crate::TransportError;

/// Ephemeral X25519 keypair generated per session.
pub struct EphemeralKeypair {
    secret: StaticSecret,
    public: PublicKey,
}

impl EphemeralKeypair {
    pub fn generate() -> Self {
        let mut raw = [0u8; 32];
        rand::rngs::OsRng.fill_bytes(&mut raw);
        let secret = StaticSecret::from(raw);
        let public = PublicKey::from(&secret);
        Self { secret, public }
    }

    pub fn public_key_hex(&self) -> String {
        encode_hex(self.public.as_bytes())
    }

    /// Derive bidirectional ChaCha20-Poly1305 keys from peer public key + optional passphrase.
    /// `is_initiator`: true for Desktop, false for Phone (ensures opposite send/recv keys).
    pub fn derive_session(
        self,
        peer_public_hex: &str,
        passphrase: &str,
        is_initiator: bool,
    ) -> Result<SessionCipher, TransportError> {
        let peer_bytes = decode_hex_32(peer_public_hex)?;
        let peer_pub = PublicKey::from(peer_bytes);
        let shared = self.secret.diffie_hellman(&peer_pub);

        let salt = if passphrase.is_empty() {
            b"FreeCamHD-v1-DefaultSalt".as_slice()
        } else {
            passphrase.as_bytes()
        };

        let hk = Hkdf::<Sha256>::new(Some(salt), shared.as_bytes());
        let mut key_a_to_b = [0u8; 32];
        let mut key_b_to_a = [0u8; 32];
        hk.expand(b"FreeCamHD-v1-DesktopToPhone", &mut key_a_to_b)
            .map_err(|e| TransportError::Crypto(format!("hkdf expand failed: {e}")))?;
        hk.expand(b"FreeCamHD-v1-PhoneToDesktop", &mut key_b_to_a)
            .map_err(|e| TransportError::Crypto(format!("hkdf expand failed: {e}")))?;

        let (tx_key, rx_key) = if is_initiator {
            (key_a_to_b, key_b_to_a)
        } else {
            (key_b_to_a, key_a_to_b)
        };

        Ok(SessionCipher {
            tx: ChaCha20Poly1305::new(Key::from_slice(&tx_key)),
            rx: ChaCha20Poly1305::new(Key::from_slice(&rx_key)),
            tx_counter: AtomicU64::new(1),
        })
    }
}

/// Thread-safe bidirectional E2EE cipher using ChaCha20-Poly1305.
pub struct SessionCipher {
    tx: ChaCha20Poly1305,
    rx: ChaCha20Poly1305,
    tx_counter: AtomicU64,
}

impl SessionCipher {
    /// Encrypts an inner `WireFrame` into an authenticated `PacketType::EncryptedEnvelope`.
    pub fn encrypt_frame(&self, inner: &WireFrame) -> Result<WireFrame, TransportError> {
        let plaintext = inner.encode_to_bytes();
        let counter = self.tx_counter.fetch_add(1, Ordering::Relaxed);
        let mut nonce_bytes = [0u8; 12];
        nonce_bytes[4..12].copy_from_slice(&counter.to_le_bytes());
        let nonce = Nonce::from_slice(&nonce_bytes);

        let ciphertext = self
            .tx
            .encrypt(nonce, plaintext.as_ref())
            .map_err(|e| TransportError::Crypto(format!("AEAD encrypt failed: {e}")))?;

        let mut payload = Vec::with_capacity(12 + ciphertext.len());
        payload.extend_from_slice(&nonce_bytes);
        payload.extend_from_slice(&ciphertext);

        Ok(WireFrame::new(
            PacketType::EncryptedEnvelope,
            frame_flags::ENCRYPTED,
            inner.header.sequence,
            inner.header.timestamp_us,
            Bytes::from(payload),
        ))
    }

    /// Decrypts a `PacketType::EncryptedEnvelope` back into the original `WireFrame`.
    pub fn decrypt_frame(&self, envelope: &WireFrame) -> Result<WireFrame, TransportError> {
        if envelope.header.packet_type != PacketType::EncryptedEnvelope {
            return Ok(envelope.clone());
        }
        if envelope.payload.len() < 12 + 16 {
            return Err(TransportError::Crypto("encrypted payload too short".into()));
        }
        let nonce = Nonce::from_slice(&envelope.payload[0..12]);
        let ciphertext = &envelope.payload[12..];

        let plaintext = self.rx.decrypt(nonce, ciphertext).map_err(|_| {
            TransportError::Crypto(
                "AEAD decryption failed (wrong room passphrase or tampered frame)".into(),
            )
        })?;
        Ok(WireFrame::decode_from_slice(&plaintext)?)
    }
}

pub fn encode_hex(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        use std::fmt::Write;
        let _ = write!(&mut s, "{b:02x}");
    }
    s
}

pub fn decode_hex_32(hex: &str) -> Result<[u8; 32], TransportError> {
    if hex.len() != 64 {
        return Err(TransportError::Crypto(format!(
            "expected 64 hex chars for X25519 key, got {}",
            hex.len()
        )));
    }
    let mut out = [0u8; 32];
    for (i, chunk) in hex.as_bytes().chunks_exact(2).enumerate() {
        let s = std::str::from_utf8(chunk)
            .map_err(|_| TransportError::Crypto("invalid utf8 in key hex".into()))?;
        out[i] = u8::from_str_radix(s, 16)
            .map_err(|_| TransportError::Crypto("invalid hex digit in key".into()))?;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn e2ee_roundtrip_and_wrong_passphrase_rejected() {
        let desktop_kp = EphemeralKeypair::generate();
        let phone_kp = EphemeralKeypair::generate();
        let d_pub = desktop_kp.public_key_hex();
        let p_pub = phone_kp.public_key_hex();

        let desktop_cipher = desktop_kp
            .derive_session(&p_pub, "secret-studio-key", true)
            .unwrap();
        let phone_cipher = phone_kp
            .derive_session(&d_pub, "secret-studio-key", false)
            .unwrap();

        let msg = WireFrame::new(PacketType::Ping, 0, 7, 999, b"hello-freecam".as_slice());
        let enc = desktop_cipher.encrypt_frame(&msg).unwrap();
        assert_eq!(enc.header.packet_type, PacketType::EncryptedEnvelope);
        let dec = phone_cipher.decrypt_frame(&enc).unwrap();
        assert_eq!(msg, dec);

        // Wrong passphrase must fail authentication
        let bad_kp = EphemeralKeypair::generate();
        let bad_cipher = bad_kp.derive_session(&d_pub, "wrong-key", false).unwrap();
        assert!(bad_cipher.decrypt_frame(&enc).is_err());
    }
}
