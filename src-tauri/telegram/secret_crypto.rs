//! Secret chat crypto: DH key exchange, AES-256-IGE encryption, and the
//! MTProto 2.0 per-message key derivation.
//!
//! Reference: <https://core.telegram.org/api/end-to-end>. The shared key is
//! established with Diffie-Hellman over the parameters from
//! `messages.getDhConfig`. Each message is then encrypted with a key and IV
//! derived per-message from the shared key, the message plaintext, and a
//! direction offset (`x = 0` for the originator, `x = 8` for the peer).

use aes::cipher::{BlockDecrypt, BlockEncrypt, KeyInit};
use aes::{Aes256, Block};
use num_bigint::BigUint;
use num_traits::{One, Zero};
use sha1::Sha1;
use sha2::{Digest, Sha256};

/// DH parameters from Telegram's `messages.getDhConfig`.
#[derive(Clone, Debug)]
pub struct DhParams {
    /// Generator g (usually 2, 3, 5, 6, or 7).
    pub g: i32,
    /// Safe prime modulus p (2048 bits for secret chats).
    pub p: Vec<u8>,
    /// Server-provided random bytes, to be mixed with client entropy.
    pub random: Vec<u8>,
}

/// The direction of a message within a secret chat. The originator of the
/// chat uses offset 0; the peer uses offset 8.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Originator,
    Peer,
}

impl Direction {
    /// The `x` offset used in the key derivation formulas.
    pub fn offset(self) -> usize {
        match self {
            Self::Originator => 0,
            Self::Peer => 8,
        }
    }
}

/// The per-message AES key and IV, derived from the shared key, plaintext,
/// and direction.
#[derive(Clone, Debug)]
pub struct MessageKeys {
    /// The 16-byte message key (128 middle bits of SHA256 of the padded data).
    pub msg_key: [u8; 16],
    /// The 32-byte AES-256 key.
    pub aes_key: [u8; 32],
    /// The 32-byte AES-256 IGE initialization vector.
    pub aes_iv: [u8; 32],
}

/// Modular exponentiation: `base^exp mod modulus`.
pub fn mod_pow(base: &BigUint, exp: &BigUint, modulus: &BigUint) -> BigUint {
    if modulus.is_zero() {
        return BigUint::zero();
    }
    base.modpow(exp, modulus)
}

/// Generate a 2048-bit private key `a` from the server random mixed with
/// client entropy.
pub fn generate_private_key(random: &[u8]) -> Result<BigUint, String> {
    if random.len() != 256 {
        return Err("Invalid DH random length".into());
    }
    let mut key = zeroize::Zeroizing::new([0u8; 256]);
    getrandom::fill(&mut key[..]).map_err(|_| "Missing system entropy")?;
    for (byte, server) in key.iter_mut().zip(random) {
        *byte ^= server;
    }
    let candidate = BigUint::from_bytes_be(&key[..]);
    if candidate.is_zero() || candidate.is_one() {
        return Err("Invalid DH private key".into());
    }
    Ok(candidate)
}

/// Compute `g^a mod p` for the DH exchange.
pub fn compute_public_key(params: &DhParams, private: &BigUint) -> Result<Vec<u8>, String> {
    let g = BigUint::from(params.g.unsigned_abs());
    let p = BigUint::from_bytes_be(&params.p);
    if p.is_zero() {
        return Err("Invalid DH parameters: modulus is zero".into());
    }
    let public = mod_pow(&g, private, &p);
    Ok(public.to_bytes_be())
}

/// Compute the shared secret `(g^b)^a mod p`.
pub fn compute_shared_secret(
    params: &DhParams,
    our_private: &BigUint,
    their_public: &[u8],
) -> Result<Vec<u8>, String> {
    let p = BigUint::from_bytes_be(&params.p);
    if p.is_zero() {
        return Err("Invalid DH parameters: modulus is zero".into());
    }
    let their_public_big = BigUint::from_bytes_be(their_public);
    let secret = mod_pow(&their_public_big, our_private, &p);
    let mut bytes = secret.to_bytes_be();
    // The shared key must be exactly 256 bytes; pad with leading zeros.
    if bytes.len() < 256 {
        let mut padded = vec![0u8; 256 - bytes.len()];
        padded.extend_from_slice(&bytes);
        bytes = padded;
    }
    Ok(bytes)
}

/// Telegram encodes the final eight SHA-1 bytes as a TL long.
pub fn key_fingerprint(shared_key: &[u8]) -> i64 {
    let mut hasher = Sha1::new();
    hasher.update(shared_key);
    let digest = hasher.finalize();
    let mut bytes = [0; 8];
    bytes.copy_from_slice(&digest[12..]);
    i64::from_le_bytes(bytes)
}

/// Compute the `msg_key` for outgoing data: the 128 middle bits of
/// `SHA256(substr(key, 88+x, 32) + padded_plaintext)`.
pub fn compute_msg_key(
    shared_key: &[u8],
    padded_plaintext: &[u8],
    direction: Direction,
) -> [u8; 16] {
    let x = direction.offset();
    let mut hasher = Sha256::new();
    hasher.update(&shared_key[88 + x..88 + x + 32]);
    hasher.update(padded_plaintext);
    let hash = hasher.finalize();
    let mut msg_key = [0u8; 16];
    msg_key.copy_from_slice(&hash[8..24]);
    msg_key
}

/// Derive the AES key and IV from an explicit `msg_key` and the shared key.
///
/// This is what decryption uses: the sender transmits `msg_key` alongside the
/// ciphertext, so both sides can derive the AES key/IV before decrypting.
pub fn derive_aes_from_msg_key(
    shared_key: &[u8],
    msg_key: &[u8; 16],
    direction: Direction,
) -> ([u8; 32], [u8; 32]) {
    let x = direction.offset();
    // sha256_a = SHA256(msg_key + substr(key, x, 36))
    let mut sha256_a = Sha256::new();
    sha256_a.update(msg_key);
    sha256_a.update(&shared_key[x..x + 36]);
    let sha256_a = sha256_a.finalize();

    // sha256_b = SHA256(substr(key, 40+x, 36) + msg_key)
    let mut sha256_b = Sha256::new();
    sha256_b.update(&shared_key[40 + x..40 + x + 36]);
    sha256_b.update(msg_key);
    let sha256_b = sha256_b.finalize();

    // aes_key = substr(sha256_a, 0, 8) + substr(sha256_b, 8, 16) + substr(sha256_a, 24, 8)
    let mut aes_key = [0u8; 32];
    aes_key[0..8].copy_from_slice(&sha256_a[0..8]);
    aes_key[8..24].copy_from_slice(&sha256_b[8..24]);
    aes_key[24..32].copy_from_slice(&sha256_a[24..32]);

    // aes_iv = substr(sha256_b, 0, 8) + substr(sha256_a, 8, 16) + substr(sha256_b, 24, 8)
    let mut aes_iv = [0u8; 32];
    aes_iv[0..8].copy_from_slice(&sha256_b[0..8]);
    aes_iv[8..24].copy_from_slice(&sha256_a[8..24]);
    aes_iv[24..32].copy_from_slice(&sha256_b[24..32]);

    (aes_key, aes_iv)
}

/// Derive the per-message AES key and IV for MTProto 2.0 secret chats.
///
/// `plaintext` is the fully-padded serialized `DecryptedMessage` (length
/// prepended, then random padding to a multiple of 16). The derivation uses
/// the direction offset `x` (0 for the originator, 8 for the peer).
pub fn derive_message_keys(
    shared_key: &[u8],
    plaintext: &[u8],
    direction: Direction,
) -> MessageKeys {
    let msg_key = compute_msg_key(shared_key, plaintext, direction);
    let (aes_key, aes_iv) = derive_aes_from_msg_key(shared_key, &msg_key, direction);
    MessageKeys {
        msg_key,
        aes_key,
        aes_iv,
    }
}

/// Streaming AES-256-IGE state. The IV seeds the previous ciphertext and
/// previous plaintext, in order, and the chaining state carries across calls.
pub(crate) struct IgeStream {
    cipher: Aes256,
    prev_plain: [u8; 16],
    prev_cipher: [u8; 16],
    encrypt: bool,
}

impl IgeStream {
    pub(crate) fn new(key: &[u8; 32], iv: &[u8; 32], encrypt: bool) -> Self {
        let mut prev_plain = [0; 16];
        let mut prev_cipher = [0; 16];
        prev_cipher.copy_from_slice(&iv[..16]);
        prev_plain.copy_from_slice(&iv[16..]);
        Self {
            cipher: Aes256::new_from_slice(key).expect("Secret key is AES-256 sized"),
            prev_plain,
            prev_cipher,
            encrypt,
        }
    }

    /// Transform one 16-byte-aligned slice, carrying chaining state forward.
    pub(crate) fn apply(&mut self, data: &mut [u8]) {
        debug_assert!(data.len() % 16 == 0);
        for chunk in data.chunks_exact_mut(16) {
            if self.encrypt {
                let mut block = [0u8; 16];
                for i in 0..16 {
                    block[i] = chunk[i] ^ self.prev_cipher[i];
                }
                let mut encrypted: Block = block.into();
                self.cipher.encrypt_block(&mut encrypted);
                for i in 0..16 {
                    encrypted[i] ^= self.prev_plain[i];
                }
                self.prev_plain.copy_from_slice(chunk);
                self.prev_cipher.copy_from_slice(&encrypted);
                chunk.copy_from_slice(&encrypted);
            } else {
                let mut block = [0u8; 16];
                for i in 0..16 {
                    block[i] = chunk[i] ^ self.prev_plain[i];
                }
                let mut decrypted: Block = block.into();
                self.cipher.decrypt_block(&mut decrypted);
                let mut plain = [0u8; 16];
                for i in 0..16 {
                    plain[i] = decrypted[i] ^ self.prev_cipher[i];
                }
                self.prev_plain = plain;
                self.prev_cipher.copy_from_slice(chunk);
                chunk.copy_from_slice(&plain);
            }
        }
    }
}

/// AES-256-IGE encryption.
///
/// The IV seeds the previous ciphertext and previous plaintext, in order.
pub fn aes_ige_encrypt(data: &[u8], key: &[u8; 32], iv: &[u8; 32]) -> Result<Vec<u8>, String> {
    if data.len() % 16 != 0 {
        return Err("Data must be a multiple of 16 bytes".into());
    }
    let cipher = Aes256::new_from_slice(key).map_err(|_| "Invalid AES key")?;

    let mut result = Vec::with_capacity(data.len());
    let mut prev_plain = &iv[16..];
    let mut prev_cipher = [0u8; 16];
    prev_cipher.copy_from_slice(&iv[..16]);

    for chunk in data.chunks_exact(16) {
        let mut block = [0u8; 16];
        for i in 0..16 {
            block[i] = chunk[i] ^ prev_cipher[i];
        }
        let mut encrypted: Block = block.into();
        cipher.encrypt_block(&mut encrypted);
        for i in 0..16 {
            encrypted[i] ^= prev_plain[i];
        }
        prev_plain = chunk;
        result.extend_from_slice(&encrypted);
        prev_cipher.copy_from_slice(&encrypted);
    }
    Ok(result)
}

/// AES-256-IGE decryption.
pub fn aes_ige_decrypt(data: &[u8], key: &[u8; 32], iv: &[u8; 32]) -> Result<Vec<u8>, String> {
    if data.len() % 16 != 0 {
        return Err("Data must be a multiple of 16 bytes".into());
    }
    let cipher = Aes256::new_from_slice(key).map_err(|_| "Invalid AES key")?;

    let mut result = Vec::with_capacity(data.len());
    let mut prev_cipher = [0u8; 16];
    prev_cipher.copy_from_slice(&iv[..16]);
    let mut prev_plain = [0; 16];
    prev_plain.copy_from_slice(&iv[16..]);

    for chunk in data.chunks_exact(16) {
        let mut block = [0u8; 16];
        for i in 0..16 {
            block[i] = chunk[i] ^ prev_plain[i];
        }
        let mut decrypted: Block = block.into();
        cipher.decrypt_block(&mut decrypted);

        let mut plain = [0u8; 16];
        for i in 0..16 {
            plain[i] = decrypted[i] ^ prev_cipher[i];
        }
        result.extend_from_slice(&plain);
        prev_plain = plain;
        prev_cipher.copy_from_slice(chunk);
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mod_pow_matches_known_values() {
        // 2^10 mod 1000 = 24
        assert_eq!(
            mod_pow(
                &BigUint::from(2u32),
                &BigUint::from(10u32),
                &BigUint::from(1000u32)
            ),
            BigUint::from(24u32)
        );
        // 3^13 mod 5 = 2 (3^13 = 1594323; 1594323 mod 5 = 3... let's verify: 3^1=3,3^2=4,3^3=2,3^4=1 cycle of 4; 13 mod 4 = 1, so 3^13 mod 5 = 3)
        assert_eq!(
            mod_pow(
                &BigUint::from(3u32),
                &BigUint::from(13u32),
                &BigUint::from(5u32)
            ),
            BigUint::from(3u32)
        );
        // a^0 mod m = 1
        assert_eq!(
            mod_pow(
                &BigUint::from(7u32),
                &BigUint::zero(),
                &BigUint::from(11u32)
            ),
            BigUint::one()
        );
    }

    #[test]
    fn private_key_is_256_bytes_and_nonzero() {
        let random = vec![9u8; 256];
        let key = generate_private_key(&random).unwrap();
        assert!(!key.is_zero());
        assert!(key.bits() <= 2048);
    }

    #[test]
    fn shared_key_is_padded_to_256_bytes() {
        let params = DhParams {
            g: 2,
            // A small prime for the test; real params are 2048 bits.
            p: vec![0xFF; 32],
            random: vec![1, 2, 3],
        };
        let private = BigUint::from(3u64);
        // g^private mod p for a tiny p; just check the shape.
        let public = compute_public_key(&params, &private).unwrap();
        let secret = compute_shared_secret(&params, &private, &public).unwrap();
        assert_eq!(secret.len(), 256);
    }

    #[test]
    fn ige_round_trips() {
        let key = [0x11u8; 32];
        let iv = [0x22u8; 32];
        let plaintext = b"sixteen bytes!!!";
        let encrypted = aes_ige_encrypt(plaintext, &key, &iv).unwrap();
        assert_eq!(encrypted.len(), 16);
        let decrypted = aes_ige_decrypt(&encrypted, &key, &iv).unwrap();
        assert_eq!(decrypted, plaintext);
    }

    #[test]
    fn ige_multi_block_round_trips() {
        let key = [0x33u8; 32];
        let iv = [0x44u8; 32];
        let plaintext: Vec<u8> = (0..64u8).collect(); // 4 blocks
        let encrypted = aes_ige_encrypt(&plaintext, &key, &iv).unwrap();
        assert_eq!(encrypted.len(), 64);
        assert_eq!(
            &encrypted[..32],
            &[
                115, 7, 106, 10, 63, 127, 83, 15, 120, 24, 52, 154, 129, 245, 122, 226, 126, 63,
                168, 172, 38, 245, 58, 199, 142, 108, 245, 109, 49, 103, 4, 187
            ]
        );
        let decrypted = aes_ige_decrypt(&encrypted, &key, &iv).unwrap();
        assert_eq!(decrypted, plaintext);
    }

    #[test]
    fn ige_rejects_non_block_aligned_input() {
        let key = [0u8; 32];
        let iv = [0u8; 32];
        assert!(aes_ige_encrypt(b"not 16 bytes", &key, &iv).is_err());
        assert!(aes_ige_decrypt(b"not 16 bytes", &key, &iv).is_err());
    }
    #[test]
    fn ige_stream_matches_whole_buffer_transform() {
        let key = [0x55u8; 32];
        let iv = [0x66u8; 32];
        let plaintext: Vec<u8> = (0..96u8).collect();
        let whole = aes_ige_encrypt(&plaintext, &key, &iv).unwrap();
        let mut streamed = plaintext.clone();
        let mut cipher = IgeStream::new(&key, &iv, true);
        for chunk in streamed.chunks_exact_mut(32) {
            cipher.apply(chunk);
        }
        assert_eq!(streamed, whole);
        let mut restored = whole.clone();
        let mut decipher = IgeStream::new(&key, &iv, false);
        for chunk in restored.chunks_exact_mut(48) {
            decipher.apply(chunk);
        }
        assert_eq!(restored, plaintext);
    }

    #[test]
    fn message_keys_differ_by_direction() {
        let shared_key: Vec<_> = (0..=255u8).collect();
        let plaintext = b"hello world!!!!!"; // 16 bytes
        let originator = derive_message_keys(&shared_key, plaintext, Direction::Originator);
        let peer = derive_message_keys(&shared_key, plaintext, Direction::Peer);
        assert_ne!(originator.aes_key, peer.aes_key);
        assert_ne!(originator.aes_iv, peer.aes_iv);
        assert_eq!(originator.msg_key.len(), 16);
        assert_eq!(originator.aes_key.len(), 32);
        assert_eq!(originator.aes_iv.len(), 32);
    }

    #[test]
    fn key_fingerprint_is_stable() {
        assert_eq!(
            key_fingerprint(&(0..=255u8).collect::<Vec<_>>()),
            0xc8df57a46e58d132u64 as i64
        );
        let key = vec![0x55u8; 256];
        let fp1 = key_fingerprint(&key);
        let fp2 = key_fingerprint(&key);
        assert_eq!(fp1, fp2);
    }
}
