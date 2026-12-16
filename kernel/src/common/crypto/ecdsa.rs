//! ECDSA verification for NIST P-256 / P-384 / P-521 (Stage 69).
//!
//! Needed for the full Mozilla root store: 39/113 roots are EC
//! (35 P-384), and EC intermediates/leaves/CertificateVerify occur
//! independently of the root. Jacobian coordinates over the
//! existing BigUint; modular inverse via Fermat (modpow p-2).
//! Verification only, public inputs, no constant-time claims.

use super::bignum::BigUint;
use core::cmp::Ordering;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Curve {
    P256,
    P384,
    P521,
}

impl Curve {
    pub fn coord_len(self) -> usize {
        match self {
            Curve::P256 => 32,
            Curve::P384 => 48,
            Curve::P521 => 66,
        }
    }
    fn params(self) -> (BigUint, BigUint, BigUint, BigUint, BigUint) {
        // (p, a, b, gx, gy); a = p-3 for all three curves.
        let (p, b, gx, gy): (&str, &str, &str, &str) = match self {
            Curve::P256 => (
                "ffffffff00000001000000000000000000000000ffffffffffffffffffffffff",
                "5ac635d8aa3a93e7b3ebbd55769886bc651d06b0cc53b0f63bce3c3e27d2604b",
                "6b17d1f2e12c4247f8bce6e563a440f277037d812deb33a0f4a13945d898c296",
                "4fe342e2fe1a7f9b8ee7eb4a7c0f9e162bce33576b315ececbb6406837bf51f5",
            ),
            Curve::P384 => (
                "fffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffeffffffff0000000000000000ffffffff",
                "b3312fa7e23ee7e4988e056be3f82d19181d9c6efe8141120314088f5013875ac656398d8a2ed19d2a85c8edd3ec2aef",
                "aa87ca22be8b05378eb1c71ef320ad746e1d3b628ba79b9859f741e082542a385502f25dbf55296c3a545e3872760ab7",
                "3617de4a96262c6f5d9e98bf9292dc29f8f41dbd289a147ce9da3113b5f0b8c00a60b1ce1d7e819d7a431d7c90ea0e5f",
            ),
            Curve::P521 => (
                "01ffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffff",
                "0051953eb9618e1c9a1f929a21a0b68540eea2da725b99b315f3b8b489918ef109e156193951ec7e937b1652c0bd3bb1bf073573df883d2c34f1ef451fd46b503f00",
                "00c6858e06b70404e9cd9e3ecb662395b4429c648139053fb521f828af606b4d3dbaa14b5e77efe75928fe1dc127a2ffa8de3348b3c1856a429bf97e7e31c2e5bd66",
                "011839296a789a3bc0045c8a5fb42c7d1bd998f54449579b446817afbd17273e662c97ee72995ef42640c550b9013fad0761353c7086a272c24088be94769fd16650",
            ),
        };
        let p = BigUint::from_be_bytes(&hex(p));
        let a = p.sub(&BigUint::from_u32(3));
        (
            p,
            a,
            BigUint::from_be_bytes(&hex(b)),
            BigUint::from_be_bytes(&hex(gx)),
            BigUint::from_be_bytes(&hex(gy)),
        )
    }
    fn order(self) -> BigUint {
        let n = match self {
            Curve::P256 => "ffffffff00000000ffffffffffffffffbce6faada7179e84f3b9cac2fc632551",
            Curve::P384 => "ffffffffffffffffffffffffffffffffffffffffffffffffc7634d81f4372ddf581a0db248b0a77aecec196accc52973",
            Curve::P521 => "01fffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffffa51868783bf2f966b7fcc0148f709a5d03bb5c9b8899c47aebb6fb71e91386409",
        };
        BigUint::from_be_bytes(&hex(n))
    }
}

fn hex(s: &str) -> alloc::vec::Vec<u8> {
    let b = s.as_bytes();
    let mut out = alloc::vec::Vec::with_capacity(b.len() / 2);
    let mut i = 0;
    while i + 1 < b.len() {
        let hi = (b[i] as char).to_digit(16).unwrap() as u8;
        let lo = (b[i + 1] as char).to_digit(16).unwrap() as u8;
        out.push((hi << 4) | lo);
        i += 2;
    }
    out
}

struct Fp {
    p: BigUint,
}
impl Fp {
    fn add(&self, a: &BigUint, b: &BigUint) -> BigUint {
        let s = a.add(b);
        if s.cmp_abs(&self.p) != Ordering::Less {
            s.sub(&self.p)
        } else {
            s
        }
    }
    fn sub(&self, a: &BigUint, b: &BigUint) -> BigUint {
        if a.cmp_abs(b) != Ordering::Less {
            a.sub(b)
        } else {
            a.add(&self.p).sub(b)
        }
    }
    fn mul(&self, a: &BigUint, b: &BigUint) -> BigUint {
        a.mul(b).rem(&self.p)
    }
    fn inv(&self, a: &BigUint) -> BigUint {
        a.modpow(&self.p.sub(&BigUint::from_u32(2)), &self.p)
    }
}

/// Jacobian point (X, Y, Z); Z=0 is infinity.
#[derive(Clone)]
struct Pt {
    x: BigUint,
    y: BigUint,
    z: BigUint,
}

fn pt_double(fp: &Fp, a: &BigUint, pt: &Pt) -> Pt {
    if pt.z.is_zero() || pt.y.is_zero() {
        return Pt { x: BigUint::one(), y: BigUint::one(), z: BigUint::zero() };
    }
    let yy = fp.mul(&pt.y, &pt.y);
    let s = fp.mul(&BigUint::from_u32(4), &fp.mul(&pt.x, &yy));
    let zz = fp.mul(&pt.z, &pt.z);
    let m = fp.add(
        &fp.mul(&BigUint::from_u32(3), &fp.mul(&pt.x, &pt.x)),
        &fp.mul(a, &fp.mul(&zz, &zz)),
    );
    let x = fp.sub(&fp.mul(&m, &m), &fp.mul(&BigUint::from_u32(2), &s));
    let y = fp.sub(
        &fp.mul(&m, &fp.sub(&s, &x)),
        &fp.mul(&BigUint::from_u32(8), &fp.mul(&yy, &yy)),
    );
    let z = fp.mul(&BigUint::from_u32(2), &fp.mul(&pt.y, &pt.z));
    Pt { x, y, z }
}

fn pt_add(fp: &Fp, a: &BigUint, p1: &Pt, p2: &Pt) -> Pt {
    if p1.z.is_zero() {
        return p2.clone();
    }
    if p2.z.is_zero() {
        return p1.clone();
    }
    let z1z1 = fp.mul(&p1.z, &p1.z);
    let z2z2 = fp.mul(&p2.z, &p2.z);
    let u1 = fp.mul(&p1.x, &z2z2);
    let u2 = fp.mul(&p2.x, &z1z1);
    let s1 = fp.mul(&p1.y, &fp.mul(&p2.z, &z2z2));
    let s2 = fp.mul(&p2.y, &fp.mul(&p1.z, &z1z1));
    if u1.cmp_abs(&u2) == Ordering::Equal {
        if s1.cmp_abs(&s2) != Ordering::Equal {
            return Pt { x: BigUint::one(), y: BigUint::one(), z: BigUint::zero() };
        }
        return pt_double(fp, a, p1);
    }
    let h = fp.sub(&u2, &u1);
    let r = fp.sub(&s2, &s1);
    let hh = fp.mul(&h, &h);
    let hhh = fp.mul(&h, &hh);
    let x = fp.sub(
        &fp.sub(&fp.mul(&r, &r), &hhh),
        &fp.mul(&BigUint::from_u32(2), &fp.mul(&u1, &hh)),
    );
    let y = fp.sub(&fp.mul(&r, &fp.sub(&fp.mul(&u1, &hh), &x)), &fp.mul(&s1, &hhh));
    let z = fp.mul(&h, &fp.mul(&p1.z, &p2.z));
    Pt { x, y, z }
}

fn scalar_mul(fp: &Fp, a: &BigUint, k: &BigUint, pt: &Pt) -> Pt {
    let mut result = Pt { x: BigUint::one(), y: BigUint::one(), z: BigUint::zero() };
    for i in (0..k.bit_len()).rev() {
        result = pt_double(fp, a, &result);
        if k.bit(i) {
            result = pt_add(fp, a, &result, pt);
        }
    }
    result
}

/// Verify ECDSA signature (r, s) over `digest` with public point
/// (qx, qy) given as big-endian coordinates.
pub fn verify(
    curve: Curve,
    qx: &[u8],
    qy: &[u8],
    digest: &[u8],
    r_bytes: &[u8],
    s_bytes: &[u8],
) -> bool {
    let (p, a, b, gx, gy) = curve.params();
    let n = curve.order();
    let fp = Fp { p: p.clone() };
    let qx = BigUint::from_be_bytes(qx);
    let qy = BigUint::from_be_bytes(qy);
    // Q on curve: y^2 == x^3 + a x + b (mod p), coordinates < p.
    if qx.cmp_abs(&p) != Ordering::Less || qy.cmp_abs(&p) != Ordering::Less {
        return false;
    }
    let lhs = fp.mul(&qy, &qy);
    let rhs = fp.add(
        &fp.add(&fp.mul(&fp.mul(&qx, &qx), &qx), &fp.mul(&a, &qx)),
        &b,
    );
    if lhs.cmp_abs(&rhs) != Ordering::Equal {
        return false;
    }
    let r = BigUint::from_be_bytes(r_bytes);
    let s = BigUint::from_be_bytes(s_bytes);
    if r.is_zero() || s.is_zero()
        || r.cmp_abs(&n) != Ordering::Less
        || s.cmp_abs(&n) != Ordering::Less
    {
        return false;
    }
    // e = leftmost bits of digest, truncated to order length.
    let mut e = BigUint::from_be_bytes(digest);
    let excess = digest.len() * 8 - n.bit_len();
    if excess > 0 && digest.len() * 8 > n.bit_len() {
        // shift right by excess bits via division by 2^excess
        let mut d = BigUint::one();
        for _ in 0..excess {
            d = d.add(&d);
        }
        e = e.divmod(&d).0;
    }
    let w = s.modpow(&n.sub(&BigUint::from_u32(2)), &n);
    let u1 = e.mul(&w).rem(&n);
    let u2 = r.mul(&w).rem(&n);
    let g = Pt { x: gx, y: gy, z: BigUint::one() };
    let q = Pt { x: qx, y: qy, z: BigUint::one() };
    let pt = pt_add(
        &fp,
        &a,
        &scalar_mul(&fp, &a, &u1, &g),
        &scalar_mul(&fp, &a, &u2, &q),
    );
    if pt.z.is_zero() {
        return false;
    }
    let zinv = fp.inv(&pt.z);
    let x_aff = fp.mul(&pt.x, &fp.mul(&zinv, &zinv));
    x_aff.rem(&n).cmp_abs(&r) == Ordering::Equal
}

// ============================ P-256 signing ============================
//
// Added for the VNC VeNCrypt TLS server, which needs a server
// certificate and CertificateVerify signatures. Key generation is
// a random scalar; signing uses RFC 6979 deterministic k (so a
// certificate regenerated from a stored private key is byte-for-
// byte identical, keeping its fingerprint stable). NOT constant
// time: scalar_mul branches on secret bits, like the rest of this
// module. That is a stated limitation for a LAN appliance, not a
// claim of side-channel resistance.

/// Affine public point for a P-256 private scalar, as big-endian
/// (x, y). None if the scalar is 0 or >= the group order.
pub fn public_from_private_p256(private_key: &[u8; 32]) -> Option<([u8; 32], [u8; 32])> {
    let (p, a, _b, gx, gy) = Curve::P256.params();
    let n = Curve::P256.order();
    let d = BigUint::from_be_bytes(private_key);
    if d.is_zero() || d.cmp_abs(&n) != Ordering::Less {
        return None;
    }
    let fp = Fp { p };
    let g = Pt { x: gx, y: gy, z: BigUint::one() };
    let q = scalar_mul(&fp, &a, &d, &g);
    if q.z.is_zero() {
        return None;
    }
    let zinv = fp.inv(&q.z);
    let zinv2 = fp.mul(&zinv, &zinv);
    let zinv3 = fp.mul(&zinv2, &zinv);
    let x = fp.mul(&q.x, &zinv2);
    let y = fp.mul(&q.y, &zinv3);
    let mut qx = [0u8; 32];
    let mut qy = [0u8; 32];
    qx.copy_from_slice(&x.to_be_bytes(32));
    qy.copy_from_slice(&y.to_be_bytes(32));
    Some((qx, qy))
}

/// Generate a fresh P-256 keypair: (private scalar, qx, qy).
pub fn generate_keypair_p256() -> ([u8; 32], [u8; 32], [u8; 32]) {
    loop {
        let mut private_key = [0u8; 32];
        super::rng::fill_bytes(&mut private_key);
        if let Some((qx, qy)) = public_from_private_p256(&private_key) {
            return (private_key, qx, qy);
        }
        // Scalar 0 or >= n: probability ~2^-32, just retry.
    }
}

/// Sign a SHA-256 digest with a P-256 private scalar, RFC 6979
/// deterministic k, low-s normalised. Returns (r, s) big-endian.
pub fn sign_p256(private_key: &[u8; 32], digest: &[u8; 32]) -> Option<([u8; 32], [u8; 32])> {
    let (p, a, _b, gx, gy) = Curve::P256.params();
    let n = Curve::P256.order();
    let d = BigUint::from_be_bytes(private_key);
    if d.is_zero() || d.cmp_abs(&n) != Ordering::Less {
        return None;
    }
    // bits2octets(digest): the digest as an integer mod n.
    let mut z = BigUint::from_be_bytes(digest);
    if z.cmp_abs(&n) != Ordering::Less {
        z = z.sub(&n);
    }

    // RFC 6979 §3.2 HMAC_DRBG with H = SHA-256.
    let mut bx = alloc::vec::Vec::with_capacity(64);
    bx.extend_from_slice(private_key);
    bx.extend_from_slice(&z.to_be_bytes(32));
    let mut v = [0x01u8; 32];
    let mut k = [0x00u8; 32];
    let hmac = |key: &[u8], parts: &[&[u8]]| -> [u8; 32] {
        let mut data = alloc::vec::Vec::new();
        for part in parts {
            data.extend_from_slice(part);
        }
        super::sha256::hmac(key, &data)
    };
    k = hmac(&k, &[&v, &[0x00], &bx]);
    v = hmac(&k, &[&v]);
    k = hmac(&k, &[&v, &[0x01], &bx]);
    v = hmac(&k, &[&v]);

    let fp = Fp { p };
    let g = Pt { x: gx, y: gy, z: BigUint::one() };
    loop {
        v = hmac(&k, &[&v]);
        let candidate = BigUint::from_be_bytes(&v);
        if !candidate.is_zero() && candidate.cmp_abs(&n) == Ordering::Less {
            let point = scalar_mul(&fp, &a, &candidate, &g);
            if !point.z.is_zero() {
                let zinv = fp.inv(&point.z);
                let x_aff = fp.mul(&point.x, &fp.mul(&zinv, &zinv));
                let r = x_aff.rem(&n);
                if !r.is_zero() {
                    // s = k^-1 (z + r*d) mod n
                    let kinv = candidate.modpow(&n.sub(&BigUint::from_u32(2)), &n);
                    let s = kinv.mul(&z.add(&r.mul(&d).rem(&n)).rem(&n)).rem(&n);
                    if !s.is_zero() {
                        // Low-s: s = min(s, n - s).
                        let half_n = n.divmod(&BigUint::from_u32(2)).0;
                        let s = if s.cmp_abs(&half_n) == Ordering::Greater {
                            n.sub(&s)
                        } else {
                            s
                        };
                        let mut r_bytes = [0u8; 32];
                        let mut s_bytes = [0u8; 32];
                        r_bytes.copy_from_slice(&r.to_be_bytes(32));
                        s_bytes.copy_from_slice(&s.to_be_bytes(32));
                        return Some((r_bytes, s_bytes));
                    }
                }
            }
        }
        k = hmac(&k, &[&v, &[0x00]]);
        v = hmac(&k, &[&v]);
    }
}
