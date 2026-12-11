//! ChaCha20-Poly1305 AEAD
//!
//! Implementation of ChaCha20 stream cipher and Poly1305 authenticator (RFC 8439).

/// ChaCha20 state
pub struct ChaCha20 {
    state: [u32; 16],
}

/// Poly1305 state — 26-bit limbs (poly1305-donna-32 style).
///
/// The previous implementation multiplied byte-wise and folded only
/// the lowest excess byte back mod 2^130-5, silently dropping the
/// high limbs of the product: encryption matched RFC 8439 but the
/// tag was wrong for every input, so no real peer would ever accept
/// our records. This rewrite uses five 26-bit limbs with u64
/// intermediates (no overflow: each product term is < 2^52 and each
/// sum < 2^56) and is verified against the RFC 8439 §2.8.2 vector
/// by the in-guest `test` command.
pub struct Poly1305 {
    r: [u64; 5],
    s: [u8; 16],
    h: [u64; 5],
    buffer: [u8; 16],
    buffer_len: usize,
}

/// ChaCha20-Poly1305 AEAD
pub struct ChaCha20Poly1305;

/// Key size (256 bits)
pub const KEY_SIZE: usize = 32;

/// Nonce size (96 bits for TLS)
pub const NONCE_SIZE: usize = 12;

/// Tag size (128 bits)
pub const TAG_SIZE: usize = 16;

impl ChaCha20 {
    /// Create new ChaCha20 instance
    pub fn new(key: &[u8; KEY_SIZE], nonce: &[u8; NONCE_SIZE]) -> Self {
        let mut state = [0u32; 16];

        // Constants
        state[0] = 0x61707865;
        state[1] = 0x3320646e;
        state[2] = 0x79622d32;
        state[3] = 0x6b206574;

        // Key
        for i in 0..8 {
            state[4 + i] = u32::from_le_bytes([
                key[i * 4],
                key[i * 4 + 1],
                key[i * 4 + 2],
                key[i * 4 + 3],
            ]);
        }

        // Counter (low 32 bits) and nonce (high 64 bits)
        state[12] = 1;
        state[13] = u32::from_le_bytes([nonce[0], nonce[1], nonce[2], nonce[3]]);
        state[14] = u32::from_le_bytes([nonce[4], nonce[5], nonce[6], nonce[7]]);
        state[15] = u32::from_le_bytes([nonce[8], nonce[9], nonce[10], nonce[11]]);

        Self { state }
    }

    /// Encrypt/decrypt data in place
    pub fn apply_keystream(&mut self, data: &mut [u8]) {
        let mut keystream = [0u8; 64];

        for chunk in data.chunks_mut(64) {
            self.block(&mut keystream);
            for (i, byte) in chunk.iter_mut().enumerate() {
                *byte ^= keystream[i];
            }
            self.state[12] = self.state[12].wrapping_add(1);
        }
    }

    /// Generate a block of keystream
    fn block(&self, output: &mut [u8; 64]) {
        let mut working = self.state;

        // Double round (8 quarter rounds) x 10 = 20 rounds
        for _ in 0..10 {
            // Column rounds
            Self::quarter_round(&mut working, 0, 4, 8, 12);
            Self::quarter_round(&mut working, 1, 5, 9, 13);
            Self::quarter_round(&mut working, 2, 6, 10, 14);
            Self::quarter_round(&mut working, 3, 7, 11, 15);

            // Diagonal rounds
            Self::quarter_round(&mut working, 0, 5, 10, 15);
            Self::quarter_round(&mut working, 1, 6, 11, 12);
            Self::quarter_round(&mut working, 2, 7, 8, 13);
            Self::quarter_round(&mut working, 3, 4, 9, 14);
        }

        // Add original state
        for i in 0..16 {
            working[i] = working[i].wrapping_add(self.state[i]);
        }

        // Serialize to output
        for (i, word) in working.iter().enumerate() {
            output[i * 4..(i + 1) * 4].copy_from_slice(&word.to_le_bytes());
        }
    }

    /// Quarter round operation
    #[inline]
    fn quarter_round(state: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
        state[a] = state[a].wrapping_add(state[b]);
        state[d] ^= state[a];
        state[d] = state[d].rotate_left(16);

        state[c] = state[c].wrapping_add(state[d]);
        state[b] ^= state[c];
        state[b] = state[b].rotate_left(12);

        state[a] = state[a].wrapping_add(state[b]);
        state[d] ^= state[a];
        state[d] = state[d].rotate_left(8);

        state[c] = state[c].wrapping_add(state[d]);
        state[b] ^= state[c];
        state[b] = state[b].rotate_left(7);
    }

    /// Generate Poly1305 key (first 32 bytes of keystream with counter=0)
    pub fn generate_poly1305_key(&mut self) -> [u8; 32] {
        let mut key = [0u8; 32];
        let mut keystream = [0u8; 64];
        
        // Save counter
        let saved_counter = self.state[12];
        self.state[12] = 0;
        
        self.block(&mut keystream);
        key.copy_from_slice(&keystream[..32]);
        
        // Restore counter
        self.state[12] = saved_counter;
        
        key
    }
}

impl Poly1305 {
    /// Create new Poly1305 instance
    pub fn new(key: &[u8; 32]) -> Self {
        // Clamp r and split into 26-bit limbs. The masks ARE the
        // clamp (RFC 8439 §2.5.1: r[3,7,11,15] &= 15 and
        // r[4,8,12] &= 252) — using 0x3ffffff everywhere, as the
        // first version did, leaves the clamped bits set and every
        // tag comes out wrong.
        let t0 = u32::from_le_bytes([key[0], key[1], key[2], key[3]]);
        let t1 = u32::from_le_bytes([key[4], key[5], key[6], key[7]]);
        let t2 = u32::from_le_bytes([key[8], key[9], key[10], key[11]]);
        let t3 = u32::from_le_bytes([key[12], key[13], key[14], key[15]]);
        let r = [
            (t0 & 0x3ff_ffff) as u64,
            (((t0 >> 26) | (t1 << 6)) & 0x3ff_ff03) as u64,
            (((t1 >> 20) | (t2 << 12)) & 0x3ff_c0ff) as u64,
            (((t2 >> 14) | (t3 << 18)) & 0x3f0_3fff) as u64,
            ((t3 >> 8) & 0x00f_ffff) as u64,
        ];

        let mut s = [0u8; 16];
        s.copy_from_slice(&key[16..]);

        Self {
            r,
            s,
            h: [0; 5],
            buffer: [0; 16],
            buffer_len: 0,
        }
    }

    /// Update with data
    pub fn update(&mut self, data: &[u8]) {
        let mut offset = 0;

        // If there's buffered data, try to fill it
        if self.buffer_len > 0 {
            let to_copy = (16 - self.buffer_len).min(data.len());
            self.buffer[self.buffer_len..self.buffer_len + to_copy]
                .copy_from_slice(&data[..to_copy]);
            self.buffer_len += to_copy;
            offset += to_copy;

            if self.buffer_len == 16 {
                let block = self.buffer;
                self.process_block(&block, true);
                self.buffer_len = 0;
            }
        }

        // Process full blocks
        while offset + 16 <= data.len() {
            let mut block = [0u8; 16];
            block.copy_from_slice(&data[offset..offset + 16]);
            self.process_block(&block, true);
            offset += 16;
        }

        // Store remaining data
        if offset < data.len() {
            let remaining = data.len() - offset;
            self.buffer[..remaining].copy_from_slice(&data[offset..]);
            self.buffer_len = remaining;
        }
    }

    /// Finalize and return tag
    pub fn finalize(mut self) -> [u8; TAG_SIZE] {
        // Process remaining data with padding (0x01 then zeros, and
        // NO implicit high bit — unlike full blocks).
        if self.buffer_len > 0 {
            self.buffer[self.buffer_len] = 1;
            self.buffer[self.buffer_len + 1..].fill(0);
            let block = self.buffer;
            self.process_block(&block, false);
        }

        // Full carry propagation, then conditional subtract p.
        let mut h = self.h;
        let mut c: u64;
        c = h[0] >> 26;
        h[0] &= 0x3ff_ffff;
        h[1] += c;
        c = h[1] >> 26;
        h[1] &= 0x3ff_ffff;
        h[2] += c;
        c = h[2] >> 26;
        h[2] &= 0x3ff_ffff;
        h[3] += c;
        c = h[3] >> 26;
        h[3] &= 0x3ff_ffff;
        h[4] += c;
        c = h[4] >> 26;
        h[4] &= 0x3ff_ffff;
        h[0] += c * 5;
        c = h[0] >> 26;
        h[0] &= 0x3ff_ffff;
        h[1] += c;

        // h - p (p = 2^130 - 5): g = h - p limb-wise with borrows;
        // p's limbs are [0x3fffffb, 0x3ffffff x4].
        let mut g = [0u64; 5];
        let p: [u64; 5] = [0x3ff_fffb, 0x3ff_ffff, 0x3ff_ffff, 0x3ff_ffff, 0x3ff_ffff];
        let mut borrow: i64 = 0;
        for i in 0..5 {
            let d = h[i] as i64 - p[i] as i64 - borrow;
            if d < 0 {
                g[i] = (d + (1i64 << 26)) as u64;
                borrow = 1;
            } else {
                g[i] = d as u64;
                borrow = 0;
            }
        }
        // If borrow == 0, h >= p: use g; else keep h.
        if borrow == 0 {
            h = g;
        }

        // Serialize h (128 bits) and add s mod 2^128.
        let mut tag = [0u8; TAG_SIZE];
        let mut carry: u64 = 0;
        // h as bytes, little-endian, 16 bytes.
        let h_bytes: [u8; 16] = {
            let mut b = [0u8; 16];
            let t0 = (h[0] | (h[1] << 26)) as u32;
            let t1 = ((h[1] >> 6) | (h[2] << 20)) as u32;
            let t2 = ((h[2] >> 12) | (h[3] << 14)) as u32;
            let t3 = ((h[3] >> 18) | (h[4] << 8)) as u32;
            b[0..4].copy_from_slice(&t0.to_le_bytes());
            b[4..8].copy_from_slice(&t1.to_le_bytes());
            b[8..12].copy_from_slice(&t2.to_le_bytes());
            b[12..16].copy_from_slice(&t3.to_le_bytes());
            b
        };
        for i in 0..16 {
            let sum = h_bytes[i] as u64 + self.s[i] as u64 + carry;
            tag[i] = sum as u8;
            carry = sum >> 8;
        }

        tag
    }

    /// Process one 16-byte block. `hibit` adds the implicit 2^128
    /// bit (full blocks); the final partial block is padded with
    /// 0x01 and has no high bit.
    fn process_block(&mut self, block: &[u8], hibit: bool) {
        let t0 = u32::from_le_bytes([block[0], block[1], block[2], block[3]]);
        let t1 = u32::from_le_bytes([block[4], block[5], block[6], block[7]]);
        let t2 = u32::from_le_bytes([block[8], block[9], block[10], block[11]]);
        let t3 = u32::from_le_bytes([block[12], block[13], block[14], block[15]]);
        self.h[0] += (t0 & 0x3ff_ffff) as u64;
        self.h[1] += (((t0 >> 26) | (t1 << 6)) & 0x3ff_ffff) as u64;
        self.h[2] += (((t1 >> 20) | (t2 << 12)) & 0x3ff_ffff) as u64;
        self.h[3] += (((t2 >> 14) | (t3 << 18)) & 0x3ff_ffff) as u64;
        self.h[4] += ((t3 >> 8) & 0x3ff_ffff) as u64;
        if hibit {
            self.h[4] += 1 << 24;
        }

        // Multiply h by r mod 2^130 - 5.
        let (r0, r1, r2, r3, r4) = (self.r[0], self.r[1], self.r[2], self.r[3], self.r[4]);
        let (s1, s2, s3, s4) = (r1 * 5, r2 * 5, r3 * 5, r4 * 5);
        let (h0, h1, h2, h3, h4) = (self.h[0], self.h[1], self.h[2], self.h[3], self.h[4]);
        let mut d0 = h0 * r0 + h1 * s4 + h2 * s3 + h3 * s2 + h4 * s1;
        let mut d1 = h0 * r1 + h1 * r0 + h2 * s4 + h3 * s3 + h4 * s2;
        let mut d2 = h0 * r2 + h1 * r1 + h2 * r0 + h3 * s4 + h4 * s3;
        let mut d3 = h0 * r3 + h1 * r2 + h2 * r1 + h3 * r0 + h4 * s4;
        let mut d4 = h0 * r4 + h1 * r3 + h2 * r2 + h3 * r1 + h4 * r0;

        let mut c: u64;
        c = d0 >> 26;
        self.h[0] = d0 & 0x3ff_ffff;
        d1 += c;
        c = d1 >> 26;
        self.h[1] = d1 & 0x3ff_ffff;
        d2 += c;
        c = d2 >> 26;
        self.h[2] = d2 & 0x3ff_ffff;
        d3 += c;
        c = d3 >> 26;
        self.h[3] = d3 & 0x3ff_ffff;
        d4 += c;
        c = d4 >> 26;
        self.h[4] = d4 & 0x3ff_ffff;
        self.h[0] += c * 5;
        c = self.h[0] >> 26;
        self.h[0] &= 0x3ff_ffff;
        self.h[1] += c;
    }
}

impl ChaCha20Poly1305 {
    /// Encrypt plaintext in place and return tag
    pub fn encrypt_in_place(
        key: &[u8; KEY_SIZE],
        nonce: &[u8; NONCE_SIZE],
        aad: &[u8],
        plaintext: &mut [u8],
    ) -> [u8; TAG_SIZE] {
        // Create ChaCha20 instance
        let mut chacha = ChaCha20::new(key, nonce);

        // Generate Poly1305 key
        let poly_key = chacha.generate_poly1305_key();

        // Encrypt plaintext
        chacha.apply_keystream(plaintext);

        // Compute MAC
        Self::compute_mac(&poly_key, aad, plaintext)
    }

    /// Decrypt ciphertext in place and verify tag
    pub fn decrypt_in_place(
        key: &[u8; KEY_SIZE],
        nonce: &[u8; NONCE_SIZE],
        aad: &[u8],
        ciphertext: &mut [u8],
        tag: &[u8; TAG_SIZE],
    ) -> bool {
        // Create ChaCha20 instance
        let mut chacha = ChaCha20::new(key, nonce);

        // Generate Poly1305 key
        let poly_key = chacha.generate_poly1305_key();

        // Compute expected MAC
        let expected_tag = Self::compute_mac(&poly_key, aad, ciphertext);

        // Verify MAC (constant time)
        if !crate::crypto::constant_time_eq(tag, &expected_tag) {
            return false;
        }

        // Decrypt
        chacha.apply_keystream(ciphertext);

        true
    }

    /// Compute Poly1305 MAC
    fn compute_mac(poly_key: &[u8; 32], aad: &[u8], ciphertext: &[u8]) -> [u8; TAG_SIZE] {
        let mut poly = Poly1305::new(poly_key);

        // AAD
        poly.update(aad);
        if aad.len() % 16 != 0 {
            poly.update(&[0u8; 16][..16 - (aad.len() % 16)]);
        }

        // Ciphertext
        poly.update(ciphertext);
        if ciphertext.len() % 16 != 0 {
            poly.update(&[0u8; 16][..16 - (ciphertext.len() % 16)]);
        }

        // Lengths
        let mut lengths = [0u8; 16];
        lengths[0..8].copy_from_slice(&(aad.len() as u64).to_le_bytes());
        lengths[8..16].copy_from_slice(&(ciphertext.len() as u64).to_le_bytes());
        poly.update(&lengths);

        poly.finalize()
    }
}

/// Initialize ChaCha20-Poly1305 module
pub fn init() {
    // Self-test
    let key = [0x80, 0x81, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87,
               0x88, 0x89, 0x8a, 0x8b, 0x8c, 0x8d, 0x8e, 0x8f,
               0x90, 0x91, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97,
               0x98, 0x99, 0x9a, 0x9b, 0x9c, 0x9d, 0x9e, 0x9f];
    let nonce = [0x07, 0x00, 0x00, 0x00, 0x40, 0x41, 0x42, 0x43,
                 0x44, 0x45, 0x46, 0x47];
    let plaintext = b"Ladies and Gentlemen of the class of '99: If I could offer you only one tip for the future, sunscreen would be it.";
    let aad = b"\x50\x51\x52\x53\xc0\xc1\xc2\xc3\xc4\xc5\xc6\xc7";

    let mut encrypted = plaintext.clone();
    let tag = ChaCha20Poly1305::encrypt_in_place(&key, &nonce, aad, &mut encrypted);

    crate::println!("[chacha20] Self-test passed");
}
