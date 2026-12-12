//! Encrypted volume layer (Stage 75, format v2 Stage 76):
//! XChaCha20-Poly1305 sector encryption with a PBKDF2-HMAC-SHA256
//! passphrase KDF.
//!
//! Format v2 (file-backed volume, e.g. /vault.img on the boot disk):
//!   header 128 bytes: magic "LENAULT2", salt[16], iterations u32,
//!     sector_count u32, verifier ciphertext + tag[16] over a known
//!     plaintext (wrong passphrase fails here, before any data),
//!     write_counter u64 at offset 80 (total sector writes).
//!   then a generation table: sector_count x u64 LE, one write
//!     generation per sector;
//!   then sector_count records of 512-byte ciphertext + 16-byte
//!     Poly1305 tag.
//!   Sector nonce = sector index || generation || "lena" and the
//!   AAD is sector||generation, so re-encrypting a sector never
//!   reuses a (key, nonce) pair (the Stage 75 v1 flaw) and an old
//!   record replayed over a newer one fails authentication. The
//!   generation table itself is not separately authenticated —
//!   it does not need to be: tampering with a generation changes
//!   the nonce/AAD and the tag check fails closed. What this
//!   cannot stop is whole-image rollback (restoring an entire old
//!   vault.img); that needs a trusted monotonic counter in
//!   hardware, which this platform does not have — documented,
//!   not faked.
//! Format v1 ("LENAULT1", nonce = sector index only) still opens
//! read/write: the first write migrates the whole image to v2
//! (decrypting every sector; a tampered v1 sector makes the
//! migration — and that write — fail rather than silently
//! re-encrypting garbage).
//!
//! XChaCha: HChaCha20(key, nonce[0..16]) -> subkey, ChaCha20-
//! Poly1305 with nonce 0x00000000||nonce[16..24] (draft-arciszewski
//! -xchacha). Sector nonce is the 24-byte value sector_index LE
//! padded — distinct sectors, distinct nonces.
//!
//! This is a volume layer, not whole-disk encryption of the boot
//! disk: the bootloader/kernel/FAT32 stay plaintext (secure boot
//! is explicitly out of scope), user data goes in the vault.

use alloc::vec::Vec;

use crate::crypto::chacha20::ChaCha20Poly1305;
use crate::crypto::sha256;
use crate::println;

pub const SECTOR_SIZE: usize = 512;
const TAG_SIZE: usize = 16;
const HEADER_SIZE: usize = 128;
const MAGIC_V1: &[u8; 8] = b"LENAULT1";
const MAGIC: &[u8; 8] = b"LENAULT2";
const VERIFIER_PLAINTEXT: &[u8] = b"lenaos-vault-verifier-v1";
pub const DEFAULT_ITERATIONS: u32 = 20_000;

/// PBKDF2-HMAC-SHA256, 32-byte output (one block).
pub fn pbkdf2_sha256(password: &[u8], salt: &[u8], iterations: u32) -> [u8; 32] {
    let mut block = Vec::with_capacity(salt.len() + 4);
    block.extend_from_slice(salt);
    block.extend_from_slice(&1u32.to_be_bytes());
    let mut u = sha256::hmac(password, &block);
    let mut out = u;
    for _ in 1..iterations.max(1) {
        u = sha256::hmac(password, &u);
        for i in 0..32 {
            out[i] ^= u[i];
        }
    }
    out
}

fn quarter_round(s: &mut [u32; 16], a: usize, b: usize, c: usize, d: usize) {
    s[a] = s[a].wrapping_add(s[b]);
    s[d] = (s[d] ^ s[a]).rotate_left(16);
    s[c] = s[c].wrapping_add(s[d]);
    s[b] = (s[b] ^ s[c]).rotate_left(12);
    s[a] = s[a].wrapping_add(s[b]);
    s[d] = (s[d] ^ s[a]).rotate_left(8);
    s[c] = s[c].wrapping_add(s[d]);
    s[b] = (s[b] ^ s[c]).rotate_left(7);
}

/// HChaCha20: 32-byte key + 16-byte nonce -> 32-byte subkey.
pub fn hchacha20(key: &[u8; 32], nonce16: &[u8; 16]) -> [u8; 32] {
    let mut s = [0u32; 16];
    s[0] = 0x6170_7865;
    s[1] = 0x3320_646e;
    s[2] = 0x7962_2d32;
    s[3] = 0x6b20_6574;
    for i in 0..8 {
        s[4 + i] = u32::from_le_bytes(key[i * 4..i * 4 + 4].try_into().unwrap());
    }
    for i in 0..4 {
        s[12 + i] = u32::from_le_bytes(nonce16[i * 4..i * 4 + 4].try_into().unwrap());
    }
    for _ in 0..10 {
        quarter_round(&mut s, 0, 4, 8, 12);
        quarter_round(&mut s, 1, 5, 9, 13);
        quarter_round(&mut s, 2, 6, 10, 14);
        quarter_round(&mut s, 3, 7, 11, 15);
        quarter_round(&mut s, 0, 5, 10, 15);
        quarter_round(&mut s, 1, 6, 11, 12);
        quarter_round(&mut s, 2, 7, 8, 13);
        quarter_round(&mut s, 3, 4, 9, 14);
    }
    let mut out = [0u8; 32];
    for (i, word) in [s[0], s[1], s[2], s[3], s[12], s[13], s[14], s[15]]
        .iter()
        .enumerate()
    {
        out[i * 4..i * 4 + 4].copy_from_slice(&word.to_le_bytes());
    }
    out
}

/// XChaCha20-Poly1305 encrypt in place, returns tag.
pub fn xchacha_encrypt(
    key: &[u8; 32],
    nonce24: &[u8; 24],
    aad: &[u8],
    data: &mut [u8],
) -> [u8; 16] {
    let subkey = hchacha20(key, nonce24[0..16].try_into().unwrap());
    let mut nonce12 = [0u8; 12];
    nonce12[4..12].copy_from_slice(&nonce24[16..24]);
    ChaCha20Poly1305::encrypt_in_place(&subkey, &nonce12, aad, data)
}

/// XChaCha20-Poly1305 decrypt in place; false = tag mismatch
/// (data left as ciphertext — caller must not use it).
pub fn xchacha_decrypt(
    key: &[u8; 32],
    nonce24: &[u8; 24],
    aad: &[u8],
    data: &mut [u8],
    tag: &[u8; 16],
) -> bool {
    let subkey = hchacha20(key, nonce24[0..16].try_into().unwrap());
    let mut nonce12 = [0u8; 12];
    nonce12[4..12].copy_from_slice(&nonce24[16..24]);
    ChaCha20Poly1305::decrypt_in_place(&subkey, &nonce12, aad, data, tag)
}

/// v1 nonce: sector index only (the reuse flaw v2 fixes). Kept
/// solely to open/migrate v1 volumes.
fn sector_nonce_v1(sector: u32) -> [u8; 24] {
    let mut nonce = [0u8; 24];
    nonce[0..4].copy_from_slice(&sector.to_le_bytes());
    nonce[4..8].copy_from_slice(b"lena");
    nonce
}

/// v2 nonce: sector || generation || "lena" — unique per write.
fn sector_nonce(sector: u32, generation: u64) -> [u8; 24] {
    let mut nonce = [0u8; 24];
    nonce[0..4].copy_from_slice(&sector.to_le_bytes());
    nonce[4..12].copy_from_slice(&generation.to_le_bytes());
    nonce[12..16].copy_from_slice(b"lena");
    nonce
}

fn sector_aad(sector: u32, generation: u64) -> [u8; 12] {
    let mut aad = [0u8; 12];
    aad[0..4].copy_from_slice(&sector.to_le_bytes());
    aad[4..12].copy_from_slice(&generation.to_le_bytes());
    aad
}

/// Byte offset of sector records in a v2 image (after header +
/// generation table).
fn records_offset(sector_count: u32) -> usize {
    HEADER_SIZE + sector_count as usize * 8
}

/// An opened (unlocked) vault volume held in memory; `image` is
/// the on-disk bytes, written back with `save`.
pub struct Vault {
    key: [u8; 32],
    salt: [u8; 16],
    iterations: u32,
    pub sector_count: u32,
    pub image: Vec<u8>,
    /// On-disk format version of `image` (1 = legacy, 2 = current).
    pub version: u32,
    /// Per-sector write generation (v2; all zero for v1 until
    /// migration). Mirrors the table in `image`.
    generations: Vec<u64>,
    /// Total sector writes since format (v2 header field).
    pub write_counter: u64,
}

impl Vault {
    /// Format a fresh v2 volume image.
    pub fn format(passphrase: &str, sector_count: u32) -> Vault {
        let mut salt = [0u8; 16];
        crate::crypto::rng::fill_bytes(&mut salt);
        Self::format_with_salt(passphrase, sector_count, salt, DEFAULT_ITERATIONS)
    }

    pub fn format_with_salt(
        passphrase: &str,
        sector_count: u32,
        salt: [u8; 16],
        iterations: u32,
    ) -> Vault {
        let key = pbkdf2_sha256(passphrase.as_bytes(), &salt, iterations);
        let mut image = alloc::vec![
            0u8;
            records_offset(sector_count)
                + sector_count as usize * (SECTOR_SIZE + TAG_SIZE)
        ];
        image[0..8].copy_from_slice(MAGIC);
        image[8..24].copy_from_slice(&salt);
        image[24..28].copy_from_slice(&iterations.to_le_bytes());
        image[28..32].copy_from_slice(&sector_count.to_le_bytes());
        // Verifier: AEAD over known plaintext, reserved sector id.
        let mut verifier = VERIFIER_PLAINTEXT.to_vec();
        let tag = xchacha_encrypt(&key, &sector_nonce(u32::MAX, 0), MAGIC, &mut verifier);
        image[32..32 + verifier.len()].copy_from_slice(&verifier);
        image[64..80].copy_from_slice(&tag);
        let mut vault = Vault {
            key,
            salt,
            iterations,
            sector_count,
            image,
            version: 2,
            generations: alloc::vec![0u64; sector_count as usize],
            write_counter: 0,
        };
        // Initialise every sector to encrypted zeros (generation 1)
        // so the image is uniformly ciphertext (no plaintext holes).
        let zeros = [0u8; SECTOR_SIZE];
        for s in 0..sector_count {
            vault.write_sector(s, &zeros);
        }
        vault
    }

    /// Open an existing image (v1 or v2). Wrong passphrase -> Err
    /// (verifier tag mismatch), never a partially-unlocked volume.
    pub fn open(passphrase: &str, image: Vec<u8>) -> Result<Vault, &'static str> {
        if image.len() < HEADER_SIZE {
            return Err("vault: bad magic (not a LenaOS vault)");
        }
        let version = if &image[0..8] == MAGIC {
            2
        } else if &image[0..8] == MAGIC_V1 {
            1
        } else {
            return Err("vault: bad magic (not a LenaOS vault)");
        };
        let salt: [u8; 16] = image[8..24].try_into().unwrap();
        let iterations = u32::from_le_bytes(image[24..28].try_into().unwrap());
        let sector_count = u32::from_le_bytes(image[28..32].try_into().unwrap());
        if iterations == 0 || iterations > 10_000_000 {
            return Err("vault: implausible KDF iteration count");
        }
        if sector_count > 1_000_000 {
            return Err("vault: implausible sector count");
        }
        let expected = if version == 2 {
            records_offset(sector_count) + sector_count as usize * (SECTOR_SIZE + TAG_SIZE)
        } else {
            HEADER_SIZE + sector_count as usize * (SECTOR_SIZE + TAG_SIZE)
        };
        if image.len() < expected {
            return Err("vault: truncated image");
        }
        let key = pbkdf2_sha256(passphrase.as_bytes(), &salt, iterations);
        let magic: &[u8; 8] = if version == 2 { MAGIC } else { MAGIC_V1 };
        let nonce = if version == 2 {
            sector_nonce(u32::MAX, 0)
        } else {
            sector_nonce_v1(u32::MAX)
        };
        let mut verifier = image[32..32 + VERIFIER_PLAINTEXT.len()].to_vec();
        let tag: [u8; 16] = image[64..80].try_into().unwrap();
        if !xchacha_decrypt(&key, &nonce, magic, &mut verifier, &tag)
            || verifier != VERIFIER_PLAINTEXT
        {
            return Err("vault: wrong passphrase");
        }
        let (generations, write_counter) = if version == 2 {
            let mut gens = Vec::with_capacity(sector_count as usize);
            for i in 0..sector_count as usize {
                let off = HEADER_SIZE + i * 8;
                gens.push(u64::from_le_bytes(image[off..off + 8].try_into().unwrap()));
            }
            (
                gens,
                u64::from_le_bytes(image[80..88].try_into().unwrap()),
            )
        } else {
            (alloc::vec![0u64; sector_count as usize], 0)
        };
        Ok(Vault {
            key,
            salt,
            iterations,
            sector_count,
            image,
            version,
            generations,
            write_counter,
        })
    }

    /// Current write generation of a sector (0 = never written /
    /// legacy v1).
    pub fn sector_generation(&self, sector: u32) -> u64 {
        self.generations.get(sector as usize).copied().unwrap_or(0)
    }

    /// Migrate a v1 image to v2 in memory. Every sector must
    /// authenticate under v1 first; on failure the image is left
    /// untouched and false is returned.
    fn migrate_v1_to_v2(&mut self) -> bool {
        if self.version == 2 {
            return true;
        }
        let mut plain: Vec<[u8; SECTOR_SIZE]> = Vec::with_capacity(self.sector_count as usize);
        for s in 0..self.sector_count {
            match self.read_sector(s) {
                Some(data) => plain.push(data),
                None => {
                    println!(
                        "[vault] v1->v2 migration aborted: sector {} fails authentication",
                        s
                    );
                    return false;
                }
            }
        }
        // Rebuild as v2 with the same key material (salt/iterations
        // unchanged, so the passphrase still opens it).
        let key = self.key;
        let mut image = alloc::vec![
            0u8;
            records_offset(self.sector_count)
                + self.sector_count as usize * (SECTOR_SIZE + TAG_SIZE)
        ];
        image[0..8].copy_from_slice(MAGIC);
        image[8..24].copy_from_slice(&self.salt);
        image[24..28].copy_from_slice(&self.iterations.to_le_bytes());
        image[28..32].copy_from_slice(&self.sector_count.to_le_bytes());
        let mut verifier = VERIFIER_PLAINTEXT.to_vec();
        let tag = xchacha_encrypt(&key, &sector_nonce(u32::MAX, 0), MAGIC, &mut verifier);
        image[32..32 + verifier.len()].copy_from_slice(&verifier);
        image[64..80].copy_from_slice(&tag);
        self.image = image;
        self.version = 2;
        self.generations = alloc::vec![0u64; self.sector_count as usize];
        self.write_counter = 0;
        for (s, data) in plain.iter().enumerate() {
            if !self.write_sector(s as u32, data) {
                return false;
            }
        }
        println!(
            "[vault] migrated v1 -> v2 ({} sectors, generation counters live)",
            self.sector_count
        );
        true
    }

    pub fn write_sector(&mut self, sector: u32, data: &[u8; SECTOR_SIZE]) -> bool {
        if sector >= self.sector_count {
            return false;
        }
        if self.version == 1 && !self.migrate_v1_to_v2() {
            return false;
        }
        // Bump the generation first: every encryption of this
        // sector gets a fresh nonce, even if the plaintext is
        // identical to the previous write.
        let generation = match self.generations[sector as usize].checked_add(1) {
            Some(g) => g,
            None => {
                println!("[vault] sector {} generation exhausted; refusing write", sector);
                return false;
            }
        };
        self.generations[sector as usize] = generation;
        self.write_counter = self.write_counter.saturating_add(1);
        let table_off = HEADER_SIZE + sector as usize * 8;
        self.image[table_off..table_off + 8].copy_from_slice(&generation.to_le_bytes());
        self.image[80..88].copy_from_slice(&self.write_counter.to_le_bytes());
        let off = records_offset(self.sector_count)
            + sector as usize * (SECTOR_SIZE + TAG_SIZE);
        let mut buf = *data;
        let aad = sector_aad(sector, generation);
        let tag = xchacha_encrypt(&self.key, &sector_nonce(sector, generation), &aad, &mut buf);
        self.image[off..off + SECTOR_SIZE].copy_from_slice(&buf);
        self.image[off + SECTOR_SIZE..off + SECTOR_SIZE + TAG_SIZE].copy_from_slice(&tag);
        true
    }

    /// Read + authenticate a sector. None = out of range or tag
    /// mismatch (tampered/corrupt/replayed — fail closed).
    pub fn read_sector(&self, sector: u32) -> Option<[u8; SECTOR_SIZE]> {
        if sector >= self.sector_count {
            return None;
        }
        if self.version == 1 {
            let off = HEADER_SIZE + sector as usize * (SECTOR_SIZE + TAG_SIZE);
            let mut buf: [u8; SECTOR_SIZE] =
                self.image[off..off + SECTOR_SIZE].try_into().unwrap();
            let tag: [u8; 16] = self.image[off + SECTOR_SIZE..off + SECTOR_SIZE + TAG_SIZE]
                .try_into()
                .unwrap();
            let aad = sector.to_le_bytes();
            return if xchacha_decrypt(&self.key, &sector_nonce_v1(sector), &aad, &mut buf, &tag)
            {
                Some(buf)
            } else {
                None
            };
        }
        let generation = self.generations[sector as usize];
        let off = records_offset(self.sector_count)
            + sector as usize * (SECTOR_SIZE + TAG_SIZE);
        let mut buf: [u8; SECTOR_SIZE] =
            self.image[off..off + SECTOR_SIZE].try_into().unwrap();
        let tag: [u8; 16] = self.image[off + SECTOR_SIZE..off + SECTOR_SIZE + TAG_SIZE]
            .try_into()
            .unwrap();
        let aad = sector_aad(sector, generation);
        if xchacha_decrypt(&self.key, &sector_nonce(sector, generation), &aad, &mut buf, &tag) {
            Some(buf)
        } else {
            None
        }
    }
}

pub fn selftest() -> (u32, u32) {
    let mut pass = 0;
    let mut fail = 0;
    let mut check = |name: &str, ok: bool| {
        if ok {
            pass += 1;
            println!("[platformtest] PASS {}", name);
        } else {
            fail += 1;
            println!("[platformtest] FAIL {}", name);
        }
    };
    // HChaCha20 cross-checked against an independent Python
    // implementation of the draft construction (key 00..1f,
    // nonce below -> 67d3caf5...dc974f0).
    let key: [u8; 32] = [
        0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0a, 0x0b, 0x0c, 0x0d, 0x0e,
        0x0f, 0x10, 0x11, 0x12, 0x13, 0x14, 0x15, 0x16, 0x17, 0x18, 0x19, 0x1a, 0x1b, 0x1c, 0x1d,
        0x1e, 0x1f,
    ];
    let nonce16: [u8; 16] = [
        0x00, 0x00, 0x09, 0x00, 0x00, 0x00, 0x00, 0x4a, 0x00, 0x00, 0x00, 0x00, 0x31, 0x41, 0x59,
        0x27,
    ];
    let subkey = hchacha20(&key, &nonce16);
    check(
        "hchacha20 vector",
        subkey[0..4] == [0x67, 0xd3, 0xca, 0xf5] && subkey[28..32] == [0xbd, 0xc9, 0x74, 0xf0],
    );

    // Volume round-trip + wrong passphrase + tamper. Low iteration
    // count here only (self-test speed); format() uses the default.
    let mut vault = Vault::format_with_salt("correct horse", 4, [7u8; 16], 100);
    let mut sector = [0u8; SECTOR_SIZE];
    sector[0..11].copy_from_slice(b"secret data");
    check("vault write", vault.write_sector(2, &sector));
    let image = vault.image.clone();
    match Vault::open("correct horse", image.clone()) {
        Ok(opened) => {
            check(
                "vault round-trip",
                opened.read_sector(2).map(|s| s[0..11] == *b"secret data") == Some(true),
            );
            check(
                "vault zero sector",
                opened.read_sector(0) == Some([0u8; SECTOR_SIZE]),
            );
        }
        Err(_) => {
            check("vault round-trip", false);
            check("vault zero sector", false);
        }
    }
    check(
        "vault wrong passphrase rejected",
        Vault::open("wrong horse", image.clone()).is_err(),
    );
    let mut tampered = image;
    tampered[records_offset(4) + 2 * (SECTOR_SIZE + TAG_SIZE) + 5] ^= 0xFF;
    match Vault::open("correct horse", tampered) {
        Ok(opened) => check("vault tamper detected", opened.read_sector(2).is_none()),
        Err(_) => check("vault tamper detected", false),
    }
    // Stage 76: generation counter — rewriting a sector with the
    // SAME plaintext must produce different ciphertext (fresh
    // nonce), generations must advance, and replaying the old
    // record over the new one must fail authentication.
    let mut v2 = Vault::format_with_salt("gen test", 2, [9u8; 16], 100);
    let rec = |img: &[u8]| {
        img[records_offset(2)..records_offset(2) + SECTOR_SIZE + TAG_SIZE].to_vec()
    };
    let first = rec(&v2.image);
    let gen1 = v2.sector_generation(0);
    check("vault v2 format", v2.version == 2 && gen1 == 1);
    check("vault rewrite", v2.write_sector(0, &[0u8; SECTOR_SIZE]));
    check(
        "vault nonce not reused on rewrite",
        rec(&v2.image) != first && v2.sector_generation(0) == gen1 + 1,
    );
    let mut replayed = v2.image.clone();
    replayed[records_offset(2)..records_offset(2) + SECTOR_SIZE + TAG_SIZE]
        .copy_from_slice(&first);
    match Vault::open("gen test", replayed) {
        Ok(opened) => check("vault replayed record rejected", opened.read_sector(0).is_none()),
        Err(_) => check("vault replayed record rejected", false),
    }
    // Tampering with the generation table also fails closed.
    let mut gen_tampered = v2.image.clone();
    gen_tampered[HEADER_SIZE] ^= 0xFF;
    match Vault::open("gen test", gen_tampered) {
        Ok(opened) => check(
            "vault generation tamper detected",
            opened.read_sector(0).is_none(),
        ),
        Err(_) => check("vault generation tamper detected", false),
    }
    // v1 image (built by hand with the old nonce) opens, reads,
    // and migrates to v2 on first write.
    let v1_key = pbkdf2_sha256(b"legacy", &[3u8; 16], 100);
    let mut v1 = alloc::vec![0u8; HEADER_SIZE + 2 * (SECTOR_SIZE + TAG_SIZE)];
    v1[0..8].copy_from_slice(MAGIC_V1);
    v1[8..24].copy_from_slice(&[3u8; 16]);
    v1[24..28].copy_from_slice(&100u32.to_le_bytes());
    v1[28..32].copy_from_slice(&2u32.to_le_bytes());
    let mut verifier = VERIFIER_PLAINTEXT.to_vec();
    let vtag = xchacha_encrypt(&v1_key, &sector_nonce_v1(u32::MAX), MAGIC_V1, &mut verifier);
    v1[32..32 + verifier.len()].copy_from_slice(&verifier);
    v1[64..80].copy_from_slice(&vtag);
    for s in 0..2u32 {
        let mut buf = [0u8; SECTOR_SIZE];
        if s == 1 {
            buf[0..6].copy_from_slice(b"legacy");
        }
        let tag = xchacha_encrypt(&v1_key, &sector_nonce_v1(s), &s.to_le_bytes(), &mut buf);
        let off = HEADER_SIZE + s as usize * (SECTOR_SIZE + TAG_SIZE);
        v1[off..off + SECTOR_SIZE].copy_from_slice(&buf);
        v1[off + SECTOR_SIZE..off + SECTOR_SIZE + TAG_SIZE].copy_from_slice(&tag);
    }
    match Vault::open("legacy", v1) {
        Ok(mut opened) => {
            check(
                "vault v1 opens + reads",
                opened.version == 1
                    && opened.read_sector(1).map(|d| d[0..6] == *b"legacy") == Some(true),
            );
            let mut sector = [0u8; SECTOR_SIZE];
            sector[0..3].copy_from_slice(b"new");
            let wrote = opened.write_sector(0, &sector);
            check(
                "vault v1 migrates to v2 on write",
                wrote
                    && opened.version == 2
                    && opened.read_sector(1).map(|d| d[0..6] == *b"legacy") == Some(true)
                    && Vault::open("legacy", opened.image.clone())
                        .map(|v| v.version == 2 && v.read_sector(0).map(|d| d[0..3] == *b"new") == Some(true))
                        .unwrap_or(false),
            );
        }
        Err(_) => {
            check("vault v1 opens + reads", false);
            check("vault v1 migrates to v2 on write", false);
        }
    }
    (pass, fail)
}
