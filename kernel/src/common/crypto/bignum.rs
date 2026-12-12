//! Minimal big unsigned integers for RSA verification.
//!
//! Little-endian `u32` limbs, heap-allocated. Only the operations RSA
//! verification needs: compare, subtract, multiply, divide/remainder,
//! and modular exponentiation. Verification exponents are small
//! (65537), so square-and-multiply with a simple binary long division
//! is fast enough — a 2048-bit verify is ~33 multiply+reduce steps,
//! well under a tenth of a second. No constant-time claims: these
//! numbers are public (moduli, signatures), not secrets.

use alloc::vec::Vec;

/// Big unsigned integer, little-endian u32 limbs, no leading zero limbs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BigUint {
    limbs: Vec<u32>,
}

impl BigUint {
    pub fn zero() -> Self {
        Self { limbs: Vec::new() }
    }

    pub fn one() -> Self {
        Self { limbs: alloc::vec![1] }
    }

    pub fn from_u32(v: u32) -> Self {
        if v == 0 {
            Self::zero()
        } else {
            Self { limbs: alloc::vec![v] }
        }
    }

    /// Big-endian bytes (leading zero bytes tolerated).
    pub fn from_be_bytes(bytes: &[u8]) -> Self {
        let mut limbs = Vec::new();
        let mut i = bytes.len();
        while i > 0 {
            let start = i.saturating_sub(4);
            let mut limb: u32 = 0;
            for &b in &bytes[start..i] {
                limb = (limb << 8) | b as u32;
            }
            limbs.push(limb);
            i = start;
        }
        let mut v = Self { limbs };
        v.normalize();
        v
    }

    /// Big-endian bytes, exactly `len` bytes (left-padded with zeros).
    pub fn to_be_bytes(&self, len: usize) -> Vec<u8> {
        let mut out = alloc::vec![0u8; len];
        for (i, &limb) in self.limbs.iter().enumerate() {
            for b in 0..4 {
                let pos = len as isize - 1 - (i * 4 + b) as isize;
                if pos < 0 {
                    break;
                }
                out[pos as usize] = (limb >> (8 * b)) as u8;
            }
        }
        out
    }

    pub fn is_zero(&self) -> bool {
        self.limbs.is_empty()
    }

    /// Number of significant bits (0 for zero).
    pub fn bit_len(&self) -> usize {
        match self.limbs.last() {
            None => 0,
            Some(&top) => (self.limbs.len() - 1) * 32 + (32 - top.leading_zeros() as usize),
        }
    }

    pub fn bit(&self, i: usize) -> bool {
        let limb = self.limbs.get(i / 32).copied().unwrap_or(0);
        (limb >> (i % 32)) & 1 != 0
    }

    fn normalize(&mut self) {
        while self.limbs.last() == Some(&0) {
            self.limbs.pop();
        }
    }

    pub fn cmp_abs(&self, other: &Self) -> core::cmp::Ordering {
        if self.limbs.len() != other.limbs.len() {
            return self.limbs.len().cmp(&other.limbs.len());
        }
        for i in (0..self.limbs.len()).rev() {
            if self.limbs[i] != other.limbs[i] {
                return self.limbs[i].cmp(&other.limbs[i]);
            }
        }
        core::cmp::Ordering::Equal
    }

    pub fn add(&self, other: &Self) -> Self {
        let n = self.limbs.len().max(other.limbs.len());
        let mut out = Vec::with_capacity(n + 1);
        let mut carry: u64 = 0;
        for i in 0..n {
            let a = self.limbs.get(i).copied().unwrap_or(0) as u64;
            let b = other.limbs.get(i).copied().unwrap_or(0) as u64;
            let cur = a + b + carry;
            out.push(cur as u32);
            carry = cur >> 32;
        }
        if carry != 0 { out.push(carry as u32); }
        let mut v = Self { limbs: out };
        v.normalize();
        v
    }

    /// self - other; caller guarantees self >= other.
    pub fn sub(&self, other: &Self) -> Self {
        let mut v = self.clone();
        v.sub_assign(other);
        v
    }

    /// self * other (schoolbook, u64 intermediates — cannot overflow).
    pub fn mul(&self, other: &Self) -> Self {
        if self.is_zero() || other.is_zero() {
            return Self::zero();
        }
        let mut out = alloc::vec![0u32; self.limbs.len() + other.limbs.len()];
        for (i, &a) in self.limbs.iter().enumerate() {
            let mut carry: u64 = 0;
            for (j, &b) in other.limbs.iter().enumerate() {
                let cur = out[i + j] as u64 + a as u64 * b as u64 + carry;
                out[i + j] = cur as u32;
                carry = cur >> 32;
            }
            let mut k = i + other.limbs.len();
            while carry != 0 {
                let cur = out[k] as u64 + carry;
                out[k] = cur as u32;
                carry = cur >> 32;
                k += 1;
            }
        }
        let mut v = Self { limbs: out };
        v.normalize();
        v
    }

    /// self <<= 1, in place.
    fn shl_one_in_place(&mut self) {
        let mut carry = 0u32;
        for limb in self.limbs.iter_mut() {
            let next = *limb >> 31;
            *limb = (*limb << 1) | carry;
            carry = next;
        }
        if carry != 0 {
            self.limbs.push(carry);
        }
    }

    /// self += 1, in place.
    fn inc_in_place(&mut self) {
        let mut carry: u64 = 1;
        for limb in self.limbs.iter_mut() {
            let s = *limb as u64 + carry;
            *limb = s as u32;
            carry = s >> 32;
            if carry == 0 {
                break;
            }
        }
        if carry != 0 {
            self.limbs.push(carry as u32);
        }
    }

    /// Set bit i (growing the limbs if needed).
    fn set_bit(&mut self, i: usize) {
        let idx = i / 32;
        if self.limbs.len() <= idx {
            self.limbs.resize(idx + 1, 0);
        }
        self.limbs[idx] |= 1 << (i % 32);
    }

    /// self -= other, in place; caller must guarantee self >= other.
    fn sub_assign(&mut self, other: &Self) {
        debug_assert!(self.cmp_abs(other) != core::cmp::Ordering::Less);
        let mut borrow: i64 = 0;
        for i in 0..self.limbs.len() {
            let b = other.limbs.get(i).copied().unwrap_or(0) as i64;
            let d = self.limbs[i] as i64 - b - borrow;
            if d < 0 {
                self.limbs[i] = (d + (1i64 << 32)) as u32;
                borrow = 1;
            } else {
                self.limbs[i] = d as u32;
                borrow = 0;
            }
        }
        self.normalize();
    }

    /// (quotient, remainder) by binary long division. Panics on /0.
    /// Allocation-light: the loop works in place on `rem`/`quo`
    /// (the naive version allocated several Vecs per bit, which made
    /// a 2048-bit RSA verify take minutes on the kernel heap).
    pub fn divmod(&self, divisor: &Self) -> (Self, Self) {
        assert!(!divisor.is_zero(), "bignum division by zero");
        if self.cmp_abs(divisor) == core::cmp::Ordering::Less {
            return (Self::zero(), self.clone());
        }
        let mut rem = Self::zero();
        let mut quo = Self::zero();
        let nbits = self.bit_len();
        for i in (0..nbits).rev() {
            rem.shl_one_in_place();
            if self.bit(i) {
                rem.inc_in_place();
            }
            if rem.cmp_abs(divisor) != core::cmp::Ordering::Less {
                rem.sub_assign(divisor);
                quo.set_bit(i);
            }
        }
        (quo, rem)
    }

    pub fn rem(&self, divisor: &Self) -> Self {
        self.divmod(divisor).1
    }

    /// self^exp mod modulus (square-and-multiply over the bits of exp).
    pub fn modpow(&self, exp: &Self, modulus: &Self) -> Self {
        assert!(!modulus.is_zero(), "modpow with zero modulus");
        if modulus.cmp_abs(&Self::one()) == core::cmp::Ordering::Equal {
            return Self::zero();
        }
        let mut result = Self::one();
        let base = self.rem(modulus);
        for i in (0..exp.bit_len()).rev() {
            result = result.mul(&result).rem(modulus);
            if exp.bit(i) {
                result = result.mul(&base).rem(modulus);
            }
        }
        result
    }
}
