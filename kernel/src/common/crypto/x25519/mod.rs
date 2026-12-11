//! X25519 Elliptic Curve Diffie-Hellman (RFC 7748).
//!
//! Field elements are plain 256-bit little-endian integers (`[u64; 4]`),
//! always kept reduced mod p = 2^255 - 19. All arithmetic goes through
//! `u128` intermediates, so no intermediate can overflow.
//!
//! The previous implementation used a 10x25-bit limb radix in which
//! `fe_sub` produced limbs near 2^32 (wrapping subtraction) and `fe_mul`
//! then overflowed its `u64` accumulator squaring them — `fe_add` could
//! overflow `u32` the same way. Any real TLS handshake hit it and
//! panicked the kernel (TK2-01/TK2-02); the `test` command's X25519
//! entry was a stub that unconditionally reported Passed, so nothing
//! caught it. This rewrite replaces the field arithmetic wholesale and
//! is validated against RFC 7748 vectors (see the host harness that
//! produced it) instead of patching one overflow site.

/// Field element: value mod p = 2^255 - 19, little-endian words.
type Fe = [u64; 4];

/// p = 2^255 - 19
const P: Fe = [
    0xffffffffffffffed,
    0xffffffffffffffff,
    0xffffffffffffffff,
    0x7fffffffffffffff,
];

/// X25519 private key
pub type PrivateKey = [u8; 32];

/// X25519 public key
pub type PublicKey = [u8; 32];

/// X25519 shared secret
pub type SharedSecret = [u8; 32];

/// Base point (x = 9)
const BASE_POINT: [u8; 32] = [
    0x09, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
];

/// Curve constant a24 = (486662 - 2) / 4 = 121665
const A24: Fe = [121665, 0, 0, 0];

/// Word-wise addition; returns (sum, carry-out).
fn add_words(a: &Fe, b: &Fe) -> (Fe, bool) {
    let mut r = [0u64; 4];
    let mut carry: u64 = 0;
    for i in 0..4 {
        let s = a[i] as u128 + b[i] as u128 + carry as u128;
        r[i] = s as u64;
        carry = (s >> 64) as u64;
    }
    (r, carry != 0)
}

/// Word-wise subtraction; returns (difference, borrow-out).
fn sub_words(a: &Fe, b: &Fe) -> (Fe, bool) {
    let mut r = [0u64; 4];
    let mut borrow: u64 = 0;
    for i in 0..4 {
        let (v1, b1) = a[i].overflowing_sub(b[i]);
        let (v2, b2) = v1.overflowing_sub(borrow);
        r[i] = v2;
        borrow = (b1 as u64) | (b2 as u64);
    }
    (r, borrow != 0)
}

/// True if `a >= p` (both sides already < 2^256, so a plain compare works).
fn is_ge_p(a: &Fe) -> bool {
    for i in (0..4).rev() {
        if a[i] != P[i] {
            return a[i] > P[i];
        }
    }
    true
}

/// Reduce a value known to be < 2p to the range [0, p).
fn cond_sub_p(a: &Fe) -> Fe {
    if is_ge_p(a) {
        sub_words(a, &P).0
    } else {
        *a
    }
}

/// Add two field elements mod p. Inputs are < p, so the sum is < 2p and
/// a single conditional subtraction suffices; the sum cannot carry out
/// of 256 bits.
fn fe_add(a: &Fe, b: &Fe) -> Fe {
    let (s, carry) = add_words(a, b);
    debug_assert!(!carry, "fe_add inputs must already be reduced");
    cond_sub_p(&s)
}

/// Subtract two field elements mod p. The difference lies in (-p, p),
/// so adding p once when it borrows lands back in [0, p).
fn fe_sub(a: &Fe, b: &Fe) -> Fe {
    let (d, borrow) = sub_words(a, b);
    if borrow {
        add_words(&d, &P).0
    } else {
        d
    }
}

/// Reduce a 512-bit product mod p = 2^255 - 19, using 2^255 == 19 (mod p).
/// Split at bit 255: r = lo + 19*hi; hi is < 2^257, so r is < 2^262 and
/// one more split leaves < 2^255 + 19*128, which needs at most a single
/// conditional subtraction of p.
fn fe_reduce_512(p8: &[u64; 8]) -> Fe {
    let lo = [p8[0], p8[1], p8[2], p8[3] & 0x7fffffffffffffff];
    // hi = p8 >> 255 (at most 257 bits, in 5 words). Bit 255 is word 3
    // bit 31, so each following word contributes its low 63 bits shifted
    // by 1, plus the carried top bit of the previous word.
    let hi = [
        (p8[3] >> 63) & 1 | (p8[4] << 1),
        (p8[4] >> 63) | (p8[5] << 1),
        (p8[5] >> 63) | (p8[6] << 1),
        (p8[6] >> 63) | (p8[7] << 1),
        p8[7] >> 63,
    ];
    // t = 19 * hi.
    let mut t = [0u64; 5];
    let mut carry: u64 = 0;
    for i in 0..5 {
        let v = hi[i] as u128 * 19 + carry as u128;
        t[i] = v as u64;
        carry = (v >> 64) as u64;
    }
    debug_assert_eq!(carry, 0, "19 * hi must fit in 5 words");
    // r = lo + t.
    let mut r = [0u64; 5];
    let mut c: u64 = 0;
    for i in 0..4 {
        let s = lo[i] as u128 + t[i] as u128 + c as u128;
        r[i] = s as u64;
        c = (s >> 64) as u64;
    }
    r[4] = t[4].wrapping_add(c);
    // Second split: r < 2^262, so r >> 255 is < 2^7.
    let lo2 = [r[0], r[1], r[2], r[3] & 0x7fffffffffffffff];
    let hi2 = (r[3] >> 63) & 1 | (r[4] << 1);
    debug_assert!(hi2 < 128, "second-split high part must be < 2^7");
    let mut r2 = [0u64; 4];
    let s0 = lo2[0] as u128 + 19u128 * hi2 as u128;
    r2[0] = s0 as u64;
    let mut c2 = (s0 >> 64) as u64;
    for i in 1..4 {
        let s = lo2[i] as u128 + c2 as u128;
        r2[i] = s as u64;
        c2 = (s >> 64) as u64;
    }
    debug_assert_eq!(c2, 0, "second split must not carry out");
    cond_sub_p(&r2)
}

/// Multiply two field elements mod p. Schoolbook product into 8 words
/// with `u128` accumulation (each step adds one < 2^64 product to a
/// < 2^64 word plus a < 2^64 carry — far below 2^128), then reduce.
fn fe_mul(a: &Fe, b: &Fe) -> Fe {
    let mut p8 = [0u64; 8];
    for i in 0..4 {
        let mut carry: u64 = 0;
        for j in 0..4 {
            let t = a[i] as u128 * b[j] as u128 + p8[i + j] as u128 + carry as u128;
            p8[i + j] = t as u64;
            carry = (t >> 64) as u64;
        }
        let mut k = i + 4;
        let mut c = carry;
        while c != 0 {
            let t = p8[k] as u128 + c as u128;
            p8[k] = t as u64;
            c = (t >> 64) as u64;
            k += 1;
        }
    }
    fe_reduce_512(&p8)
}

/// Square a field element
fn fe_sq(a: &Fe) -> Fe {
    fe_mul(a, a)
}

/// Compute multiplicative inverse: a^(p-2) = a^(2^255 - 21).
///
/// Uses 2^255 - 21 = 32 * (2^250 - 1) + 11, building b_k = a^(2^k - 1)
/// by repeated doubling (b_{m+n} = b_m^(2^n) * b_n) up to b_250, then
/// one final squaring-by-32 and a multiply by a^11. Each step is
/// checked symbolically; the previous chain in this file did not land
/// on 2^255 - 21 at all (its last steps multiplied by the wrong
/// intermediate), which is why X25519 results were wrong even once
/// the field arithmetic itself was fixed.
fn fe_inv(a: &Fe) -> Fe {
    // b2 = a^3, b3 = a^7.
    let mut b2 = fe_sq(a);
    b2 = fe_mul(&b2, a);
    let mut b3 = fe_sq(&b2);
    b3 = fe_mul(&b3, a);
    // b5 = b3^(2^2) * b2 = a^31.
    let mut b5 = fe_sq(&b3);
    b5 = fe_sq(&b5);
    b5 = fe_mul(&b5, &b2);
    // b10 = b5^(2^5) * b5 = a^1023.
    let mut b10 = b5;
    for _ in 0..5 {
        b10 = fe_sq(&b10);
    }
    b10 = fe_mul(&b10, &b5);
    // b20 = b10^(2^10) * b10 = a^(2^20 - 1).
    let mut b20 = b10;
    for _ in 0..10 {
        b20 = fe_sq(&b20);
    }
    b20 = fe_mul(&b20, &b10);
    // b40 = b20^(2^20) * b20 = a^(2^40 - 1).
    let mut b40 = b20;
    for _ in 0..20 {
        b40 = fe_sq(&b40);
    }
    b40 = fe_mul(&b40, &b20);
    // b50 = b40^(2^10) * b10 = a^(2^50 - 1).
    let mut b50 = b40;
    for _ in 0..10 {
        b50 = fe_sq(&b50);
    }
    b50 = fe_mul(&b50, &b10);
    // b100 = b50^(2^50) * b50 = a^(2^100 - 1).
    let mut b100 = b50;
    for _ in 0..50 {
        b100 = fe_sq(&b100);
    }
    b100 = fe_mul(&b100, &b50);
    // b200 = b100^(2^100) * b100 = a^(2^200 - 1).
    let mut b200 = b100;
    for _ in 0..100 {
        b200 = fe_sq(&b200);
    }
    b200 = fe_mul(&b200, &b100);
    // b250 = b200^(2^50) * b50 = a^(2^250 - 1).
    let mut b250 = b200;
    for _ in 0..50 {
        b250 = fe_sq(&b250);
    }
    b250 = fe_mul(&b250, &b50);
    // b11 = a^8 * a^3 = a^11.
    let a8 = fe_sq(&fe_sq(&fe_sq(a)));
    let b11 = fe_mul(&a8, &b2);
    // a^(2^255 - 21) = b250^32 * b11.
    let mut result = b250;
    for _ in 0..5 {
        result = fe_sq(&result);
    }
    fe_mul(&result, &b11)
}

/// Convert bytes to field element (RFC 7748: bit 255 of the
/// u-coordinate is cleared, then reduce mod p).
fn fe_from_bytes(s: &[u8; 32]) -> Fe {
    let mut w = [0u64; 4];
    for i in 0..4 {
        w[i] = u64::from_le_bytes(s[i * 8..i * 8 + 8].try_into().unwrap());
    }
    w[3] &= 0x7fffffffffffffff;
    cond_sub_p(&w)
}

/// Convert field element to bytes (fully reduced, all 32 bytes).
fn fe_to_bytes(a: &Fe) -> [u8; 32] {
    let v = cond_sub_p(a);
    let mut result = [0u8; 32];
    for i in 0..4 {
        result[i * 8..i * 8 + 8].copy_from_slice(&v[i].to_le_bytes());
    }
    result
}

/// Montgomery ladder for X25519
fn x25519_ladder(scalar: &[u8; 32], point: &[u8; 32]) -> [u8; 32] {
    let mut x1 = fe_from_bytes(point);
    let mut x2 = [0u64; 4];
    x2[0] = 1; // 1
    let mut z2 = [0u64; 4];
    let mut x3 = x1;
    let mut z3 = [0u64; 4];
    z3[0] = 1; // 1

    let mut swap = 0u8;

    for pos in (0..=254).rev() {
        let bit = (scalar[pos / 8] >> (pos % 8)) & 1;
        swap ^= bit;

        // Conditional swap
        if swap == 1 {
            core::mem::swap(&mut x2, &mut x3);
            core::mem::swap(&mut z2, &mut z3);
        }
        swap = bit;

        // Montgomery ladder step
        let a = fe_add(&x2, &z2);
        let aa = fe_sq(&a);
        let b = fe_sub(&x2, &z2);
        let bb = fe_sq(&b);
        let e = fe_sub(&aa, &bb);
        let c = fe_add(&x3, &z3);
        let d = fe_sub(&x3, &z3);
        let da = fe_mul(&d, &a);
        let cb = fe_mul(&c, &b);

        x3 = fe_add(&da, &cb);
        x3 = fe_sq(&x3);
        z3 = fe_sub(&da, &cb);
        z3 = fe_sq(&z3);
        z3 = fe_mul(&z3, &x1);

        x2 = fe_mul(&aa, &bb);
        let e_a24 = fe_mul(&e, &A24);
        let aa_plus = fe_add(&aa, &e_a24);
        z2 = fe_mul(&e, &aa_plus);
    }

    // Conditional swap
    if swap == 1 {
        core::mem::swap(&mut x2, &mut x3);
        core::mem::swap(&mut z2, &mut z3);
    }

    // Recover x
    let z2_inv = fe_inv(&z2);
    let x = fe_mul(&x2, &z2_inv);

    fe_to_bytes(&x)
}

/// Clamp a private key (as per RFC 7748)
fn clamp_private_key(key: &mut [u8; 32]) {
    key[0] &= 248;
    key[31] &= 127;
    key[31] |= 64;
}

/// Generate public key from private key
pub fn public_key_from_private(private_key: &mut PrivateKey) -> PublicKey {
    clamp_private_key(private_key);
    x25519_ladder(private_key, &BASE_POINT)
}

/// Generate a key pair from the hardware RNG. The previous version
/// used a fixed deterministic "private key" (i*7+13) — every
/// handshake reused the same X25519 secret, which is not a key
/// exchange at all.
pub fn generate_keypair() -> (PrivateKey, PublicKey) {
    let mut private_key = [0u8; 32];
    crate::crypto::rng::fill_bytes(&mut private_key);

    let public_key = public_key_from_private(&mut private_key);
    (private_key, public_key)
}

/// Compute shared secret
pub fn shared_secret(private_key: &PrivateKey, public_key: &PublicKey) -> SharedSecret {
    let mut clamped = *private_key;
    clamp_private_key(&mut clamped);
    x25519_ladder(&clamped, public_key)
}

/// Initialize X25519 module
pub fn init() {
    crate::println!("[x25519] X25519 initialized");
}
