#![no_std]

//! Fixed-capacity unsigned big integers and Montgomery modular exponentiation.
//!
//! This crate exists for one job: verifying RSA and ECDSA signatures on real
//! X.509 chains, where the operands are 256 to 4096 bits wide and the kernel
//! cannot allocate. Every value is a fixed array of `u64` limbs with an
//! explicit significant length, so a `Big<N>` lives in the caller's frame.
//!
//! What it provides:
//!
//! * comparison, modular addition/subtraction, a bitwise remainder (`rem`) that
//!   is slow but obviously correct, and [`Montgomery`] itself;
//! * Montgomery multiplication, exponentiation and — for prime moduli —
//!   inversion, none of which divide;
//! * no allocation and no constant-time claim. Verification only touches public
//!   data, so variable-time arithmetic is stated as the boundary rather than
//!   papered over.
//!
//! `MAX_LIMBS` is 64, so the largest supported operand is 4096 bits.

#[cfg(test)]
extern crate std;

/// Largest operand this crate holds, in 64-bit limbs (4096 bits).
pub const MAX_LIMBS: usize = 64;

/// An unsigned integer of up to `N` limbs, least-significant limb first.
///
/// Every limb at or above `len` is zero; constructors and operations maintain
/// that invariant, so equality is a plain comparison.
#[derive(Clone, Copy, Debug)]
pub struct Big<const N: usize> {
    limbs: [u64; N],
    len: usize,
}

impl<const N: usize> PartialEq for Big<N> {
    fn eq(&self, other: &Self) -> bool {
        self.len == other.len && self.limbs[..self.len] == other.limbs[..other.len]
    }
}

impl<const N: usize> Eq for Big<N> {}

impl<const N: usize> PartialOrd for Big<N> {
    fn partial_cmp(&self, other: &Self) -> Option<core::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl<const N: usize> Ord for Big<N> {
    fn cmp(&self, other: &Self) -> core::cmp::Ordering {
        if self.len != other.len {
            return self.len.cmp(&other.len);
        }
        for index in (0..self.len).rev() {
            if self.limbs[index] != other.limbs[index] {
                return self.limbs[index].cmp(&other.limbs[index]);
            }
        }
        core::cmp::Ordering::Equal
    }
}

impl<const N: usize> Big<N> {
    /// Zero.
    pub const fn zero() -> Self {
        Self {
            limbs: [0u64; N],
            len: 0,
        }
    }

    /// One.
    pub fn one() -> Self {
        let mut value = Self::zero();
        if N > 0 {
            value.limbs[0] = 1;
            value.len = 1;
        }
        value
    }

    /// Reads a big-endian byte string; `None` when it does not fit in `N` limbs.
    pub fn from_be_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() > N * 8 {
            return None;
        }
        let mut value = Self::zero();
        for (index, byte) in bytes.iter().rev().enumerate() {
            value.limbs[index / 8] |= (*byte as u64) << ((index % 8) * 8);
        }
        value.len = N;
        value.normalize();
        Some(value)
    }

    /// Writes the value right-aligned into `out`, zero-filling the rest.
    /// Returns false when the value does not fit.
    pub fn write_be(&self, out: &mut [u8]) -> bool {
        if self.bits() > out.len() * 8 {
            return false;
        }
        for (index, slot) in out.iter_mut().rev().enumerate() {
            let limb = index / 8;
            *slot = if limb < N {
                (self.limbs[limb] >> ((index % 8) * 8)) as u8
            } else {
                0
            };
        }
        true
    }

    /// Number of significant bits.
    pub fn bits(&self) -> usize {
        if self.len == 0 {
            0
        } else {
            self.len * 64 - self.limbs[self.len - 1].leading_zeros() as usize
        }
    }

    /// Number of significant bytes.
    pub fn byte_len(&self) -> usize {
        self.bits().div_ceil(8)
    }

    /// Whether the value is zero.
    pub fn is_zero(&self) -> bool {
        self.len == 0
    }

    /// Bit `index`, counted from the least significant bit.
    pub fn bit(&self, index: usize) -> bool {
        let limb = index / 64;
        if limb >= self.len {
            return false;
        }
        (self.limbs[limb] >> (index % 64)) & 1 == 1
    }

    /// Number of significant limbs.
    pub fn limb_len(&self) -> usize {
        self.len
    }

    fn normalize(&mut self) {
        while self.len > 0 && self.limbs[self.len - 1] == 0 {
            self.len -= 1;
        }
    }

    fn sub_one(&mut self) {
        let mut index = 0;
        while index < self.len {
            if self.limbs[index] != 0 {
                self.limbs[index] -= 1;
                break;
            }
            self.limbs[index] = u64::MAX;
            index += 1;
        }
        self.normalize();
    }

    /// `self + other`, with the carry-out flag.
    fn add_raw(&self, other: &Self) -> (Self, bool) {
        let mut out = Self::zero();
        let mut carry = 0u64;
        for index in 0..N {
            let (sum, first) = self.limbs[index].overflowing_add(other.limbs[index]);
            let (sum, second) = sum.overflowing_add(carry);
            out.limbs[index] = sum;
            carry = first as u64 + second as u64;
        }
        out.len = N;
        out.normalize();
        (out, carry != 0)
    }

    /// `self - other`, with the borrow-out flag.
    fn sub_raw(&self, other: &Self) -> (Self, bool) {
        let mut out = Self::zero();
        let mut borrow = 0u64;
        for index in 0..N {
            let (diff, first) = self.limbs[index].overflowing_sub(other.limbs[index]);
            let (diff, second) = diff.overflowing_sub(borrow);
            out.limbs[index] = diff;
            borrow = first as u64 + second as u64;
        }
        out.len = N;
        out.normalize();
        (out, borrow != 0)
    }

    /// `(self + other) mod modulus`, for both operands below `modulus`.
    pub fn add_mod(&self, other: &Self, modulus: &Self) -> Self {
        let (sum, carry) = self.add_raw(other);
        if carry || sum >= *modulus {
            // With a carry the mathematical sum is `2^(64N) + sum`; since both
            // operands are below the modulus the wrapping subtraction lands in
            // `[0, modulus)`.
            return sum.sub_raw(modulus).0;
        }
        sum
    }

    /// `(self - other) mod modulus`, for both operands below `modulus`.
    pub fn sub_mod(&self, other: &Self, modulus: &Self) -> Self {
        let (diff, borrow) = self.sub_raw(other);
        if borrow {
            return diff.add_raw(modulus).0;
        }
        diff
    }

    /// `self mod modulus` by binary long division. Slow on purpose: it is the
    /// reference the Montgomery path is tested against, and the only routine
    /// that needs to divide at all.
    pub fn rem(&self, modulus: &Self) -> Self {
        assert!(!modulus.is_zero(), "remainder by zero");
        let mut remainder = Self::zero();
        for index in (0..self.bits()).rev() {
            let (mut doubled, mut overflow) = remainder.add_raw(&remainder);
            if self.bit(index) {
                let (sum, carry) = doubled.add_raw(&Self::one());
                doubled = sum;
                overflow |= carry;
            }
            if overflow || doubled >= *modulus {
                doubled = doubled.sub_raw(modulus).0;
            }
            remainder = doubled;
        }
        remainder
    }
}

/// A modulus with the constants Montgomery multiplication needs.
///
/// The modulus must be odd and greater than one. `limb_len` is its significant
/// length, so a wider capacity costs nothing when the key is smaller.
pub struct Montgomery<const N: usize> {
    modulus: Big<N>,
    neg_inverse: u64,
    square: Big<N>,
    limbs: usize,
    width: usize,
}

impl<const N: usize> Montgomery<N> {
    /// Prepares `modulus` for Montgomery arithmetic. `None` for even moduli,
    /// for zero and for one, none of which have an invertible `2^64`.
    pub fn new(modulus: Big<N>) -> Option<Self> {
        if modulus.is_zero() || modulus.limbs[0] & 1 == 0 || modulus == Big::<N>::one() {
            return None;
        }
        let limbs = modulus.limb_len();
        let mut context = Self {
            modulus,
            neg_inverse: inverse_u64(modulus.limbs[0]).wrapping_neg(),
            square: Big::zero(),
            limbs,
            width: limbs * 64,
        };

        // R mod n, by doubling one across the modulus width.
        let mut r = Big::<N>::one();
        for _ in 0..context.width {
            r = r.add_mod(&r, &context.modulus);
        }
        // R^2 mod n, by doubling that once more per bit.
        let mut square = r;
        for _ in 0..context.width {
            square = square.add_mod(&square, &context.modulus);
        }
        context.square = square;
        Some(context)
    }

    /// The modulus.
    pub fn modulus(&self) -> &Big<N> {
        &self.modulus
    }

    /// Montgomery multiplication: `a * b * R^-1 mod n`, for `a, b < n`.
    pub fn mul(&self, a: &Big<N>, b: &Big<N>) -> Big<N> {
        let limbs = self.limbs;
        let mut t = [0u64; MAX_LIMBS + 2];
        for i in 0..limbs {
            let ai = a.limbs[i] as u128;
            let mut carry = 0u128;
            for j in 0..limbs {
                let sum = t[j] as u128 + ai * (b.limbs[j] as u128) + carry;
                t[j] = sum as u64;
                carry = sum >> 64;
            }
            let sum = t[limbs] as u128 + carry;
            t[limbs] = sum as u64;
            t[limbs + 1] = (sum >> 64) as u64;

            let factor = t[0].wrapping_mul(self.neg_inverse) as u128;
            let mut carry = 0u128;
            for j in 0..limbs {
                let sum = t[j] as u128 + factor * (self.modulus.limbs[j] as u128) + carry;
                t[j] = sum as u64;
                carry = sum >> 64;
            }
            let sum = t[limbs] as u128 + carry;
            t[limbs] = sum as u64;
            t[limbs + 1] += (sum >> 64) as u64;

            for j in 0..(limbs + 1) {
                t[j] = t[j + 1];
            }
            t[limbs + 1] = 0;
        }

        let mut out = Big::<N>::zero();
        out.limbs[..limbs].copy_from_slice(&t[..limbs]);
        out.len = limbs;
        out.normalize();
        if t[limbs] != 0 || out >= self.modulus {
            out = out.sub_raw(&self.modulus).0;
        }
        out
    }

    /// `base^exponent mod n`.
    pub fn pow(&self, base: &Big<N>, exponent: &Big<N>) -> Big<N> {
        let base = self.mul(base, &self.square);
        let mut accumulator = self.mul(&Big::<N>::one(), &self.square);
        for index in (0..exponent.bits()).rev() {
            accumulator = self.mul(&accumulator, &accumulator);
            if exponent.bit(index) {
                accumulator = self.mul(&accumulator, &base);
            }
        }
        self.mul(&accumulator, &Big::<N>::one())
    }

    /// `base^exponent mod n` for an exponent supplied as big-endian bytes.
    pub fn pow_bytes(&self, base: &Big<N>, exponent: &[u8]) -> Option<Big<N>> {
        Some(self.pow(base, &Big::<N>::from_be_bytes(exponent)?))
    }

    /// The modular inverse by Fermat's little theorem. Only valid for a prime
    /// modulus; the product is checked before the value is returned, so a
    /// composite modulus yields `None` instead of a wrong inverse.
    pub fn invert(&self, value: &Big<N>) -> Option<Big<N>> {
        if value.is_zero() {
            return None;
        }
        let mut exponent = self.modulus;
        exponent.sub_one();
        exponent.sub_one();
        let inverse = self.pow(value, &exponent);
        if self.mul_plain(value, &inverse) == Big::<N>::one() {
            Some(inverse)
        } else {
            None
        }
    }

    /// `a * b mod n`, without the Montgomery factor.
    pub fn mul_plain(&self, a: &Big<N>, b: &Big<N>) -> Big<N> {
        self.mul(&self.mul(a, b), &self.square)
    }
}

/// The inverse of an odd `value` modulo 2^64, by Newton iteration.
fn inverse_u64(value: u64) -> u64 {
    let mut inverse = value;
    for _ in 0..6 {
        inverse = inverse.wrapping_mul(2u64.wrapping_sub(value.wrapping_mul(inverse)));
    }
    inverse
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::vec::Vec;

    /// Deterministic byte generator, so a failure is reproducible.
    fn pseudo_random(seed: u64, len: usize) -> Vec<u8> {
        let mut state = seed | 1;
        let mut bytes = Vec::with_capacity(len);
        for _ in 0..len {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            bytes.push((state >> 24) as u8);
        }
        bytes
    }

    fn big(bytes: &[u8]) -> Big<64> {
        Big::from_be_bytes(bytes).expect("fits")
    }

    fn to_bytes(value: &Big<64>, len: usize) -> Vec<u8> {
        let mut bytes = std::vec![0u8; len];
        assert!(value.write_be(&mut bytes));
        bytes
    }

    fn padded(value: &[u8], len: usize) -> Vec<u8> {
        let mut out = std::vec![0u8; len];
        out[len - value.len()..].copy_from_slice(value);
        out
    }

    /// Byte-wise long division that shares no code with the crate.
    fn byte_remainder(value: &[u8], modulus: &[u8]) -> Vec<u8> {
        let mut remainder: Vec<u8> = Vec::new();
        for byte in value {
            remainder.push(*byte);
            trim(&mut remainder);
            while compare(&remainder, modulus) != core::cmp::Ordering::Less {
                subtract(&mut remainder, modulus);
                trim(&mut remainder);
            }
        }
        remainder
    }

    fn trim(value: &mut Vec<u8>) {
        while value.first() == Some(&0) {
            value.remove(0);
        }
    }

    fn compare(a: &[u8], b: &[u8]) -> core::cmp::Ordering {
        if a.len() != b.len() {
            return a.len().cmp(&b.len());
        }
        a.cmp(b)
    }

    fn subtract(value: &mut Vec<u8>, modulus: &[u8]) {
        let offset = value.len() - modulus.len();
        let mut borrow = 0i32;
        for index in (0..modulus.len()).rev() {
            let difference = value[offset + index] as i32 - modulus[index] as i32 - borrow;
            if difference < 0 {
                value[offset + index] = (difference + 256) as u8;
                borrow = 1;
            } else {
                value[offset + index] = difference as u8;
                borrow = 0;
            }
        }
        for index in (0..offset).rev() {
            let difference = value[index] as i32 - borrow;
            if difference < 0 {
                value[index] = (difference + 256) as u8;
                borrow = 1;
            } else {
                value[index] = difference as u8;
                borrow = 0;
            }
        }
    }

    /// Schoolbook product on bytes.
    fn product(a: &[u8], b: &[u8]) -> Vec<u8> {
        let mut out = std::vec![0u8; a.len() + b.len()];
        for i in (0..a.len()).rev() {
            let mut carry = 0u32;
            for j in (0..b.len()).rev() {
                let index = i + j + 1;
                let sum = out[index] as u32 + (a[i] as u32) * (b[j] as u32) + carry;
                out[index] = sum as u8;
                carry = sum >> 8;
            }
            let mut index = i;
            while carry != 0 {
                let sum = out[index] as u32 + carry;
                out[index] = sum as u8;
                carry = sum >> 8;
                if index == 0 {
                    break;
                }
                index -= 1;
            }
        }
        out
    }

    /// `a * b mod m`, using the crate's remainder over a product that fits.
    fn mul_mod(a: &[u8], b: &[u8], modulus: &Big<64>, width: usize) -> Vec<u8> {
        let value = Big::<64>::from_be_bytes(&product(a, b)).expect("product fits 4096 bits");
        to_bytes(&value.rem(modulus), width)
    }

    #[test]
    fn bytes_round_trip() {
        let value = big(&[0x01, 0x02, 0x03]);
        assert_eq!(to_bytes(&value, 8), std::vec![0, 0, 0, 0, 0, 1, 2, 3]);
        assert_eq!(value.bits(), 17);
        assert_eq!(value.byte_len(), 3);
        let mut narrow = [0u8; 2];
        assert!(!value.write_be(&mut narrow));
        assert_eq!(Big::<64>::zero().bits(), 0);
        assert_eq!(Big::<64>::zero().byte_len(), 0);
        assert_eq!(Big::<64>::one().bits(), 1);
        assert_eq!(Big::<64>::one().limb_len(), 1);
        assert!(Big::<64>::zero().is_zero());
    }

    #[test]
    fn ordering_and_modular_arithmetic() {
        let modulus = big(&[0x7f; 32]);
        let a = big(&[0x40; 32]);
        let b = big(&[0x3f; 32]);
        assert!(a > b);
        // a + b lands exactly on the modulus, which must wrap to zero.
        assert!(a.add_mod(&b, &modulus).is_zero());
        // b - a borrows once: the modulus minus the byte-wise difference.
        assert_eq!(b.sub_mod(&a, &modulus), big(&[0x7e; 32]));
        assert!(Big::<64>::one().bit(0));
        assert!(!Big::<64>::one().bit(1));
    }

    #[test]
    fn remainder_matches_byte_division() {
        // 2^48 + 5 = 256 * (2^40 + 1) - 251, so the remainder is 2^40 - 250.
        let modulus = big(&[0x01, 0x00, 0x00, 0x00, 0x00, 0x01]);
        let value = big(&[0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x05]);
        assert_eq!(value.rem(&modulus), big(&[0xff, 0xff, 0xff, 0xff, 0x06]));

        for seed in [31u64, 37, 41] {
            let bytes = pseudo_random(seed, 16);
            let modulus_bytes = pseudo_random(seed + 1, 9);
            let modulus = big(&modulus_bytes);
            let expected = byte_remainder(&bytes, &modulus_bytes);
            assert_eq!(to_bytes(&big(&bytes).rem(&modulus), 9), padded(&expected, 9));
        }
    }

    #[test]
    fn montgomery_matches_reference() {
        for (seed, len) in [(1u64, 16usize), (7, 32), (13, 32)] {
            let mut modulus_bytes = pseudo_random(seed, len);
            modulus_bytes[0] |= 0x80;
            modulus_bytes[len - 1] |= 1;
            let modulus = big(&modulus_bytes);
            let a = byte_remainder(&pseudo_random(seed + 1, len), &modulus_bytes);
            let b = byte_remainder(&pseudo_random(seed + 2, len), &modulus_bytes);
            let context = Montgomery::<64>::new(modulus).expect("odd modulus");
            let got = context.mul_plain(&big(&padded(&a, len)), &big(&padded(&b, len)));
            let expected = mul_mod(&padded(&a, len), &padded(&b, len), &modulus, len);
            assert_eq!(to_bytes(&got, len), expected, "seed={seed} len={len}");
        }
    }

    #[test]
    fn pow_matches_reference() {
        let mut modulus_bytes = pseudo_random(3, 32);
        modulus_bytes[0] |= 0x80;
        modulus_bytes[31] |= 1;
        let modulus = big(&modulus_bytes);
        let context = Montgomery::<64>::new(modulus).expect("odd");
        let base_bytes = byte_remainder(&pseudo_random(5, 32), &modulus_bytes);
        let base = big(&padded(&base_bytes, 32));
        let exponent = big(&pseudo_random(9, 8));

        let fast = context.pow(&base, &exponent);
        let mut expected = padded(&[1], 32);
        let base32 = padded(&base_bytes, 32);
        for index in (0..exponent.bits()).rev() {
            expected = mul_mod(&expected, &expected, &modulus, 32);
            if exponent.bit(index) {
                expected = mul_mod(&expected, &base32, &modulus, 32);
            }
        }
        assert_eq!(to_bytes(&fast, 32), expected);

        // 65537, the exponent every RSA key in the wild uses: 2^16 + 1.
        let f4 = context.pow_bytes(&base, &[0x01, 0x00, 0x01]).expect("fits");
        let mut accumulated = base;
        for _ in 0..16 {
            accumulated = context.mul_plain(&accumulated, &accumulated);
        }
        accumulated = context.mul_plain(&accumulated, &base);
        assert_eq!(f4, accumulated);
    }

    #[test]
    fn wide_modulus_identity() {
        // A 4096-bit modulus exercises every limb of the CIOS loop.
        let mut bytes = [0xa5u8; 512];
        bytes[0] |= 0x80;
        bytes[511] |= 1;
        let modulus = Big::<64>::from_be_bytes(&bytes).expect("fits");
        let context = Montgomery::<64>::new(modulus).expect("odd");
        let value = Big::<64>::from_be_bytes(&padded(&pseudo_random(51, 200), 512)).expect("fits");
        assert_eq!(context.pow(&value, &Big::<64>::one()), value);
        assert_eq!(
            context.pow(&value, &Big::<64>::zero()),
            Big::<64>::one().rem(&modulus)
        );
    }

    #[test]
    fn inverse_round_trips() {
        // The P-256 field prime.
        let p256 = big(&[
            0xff, 0xff, 0xff, 0xff, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
            0xff, 0xff, 0xff, 0xff,
        ]);
        let context = Montgomery::<64>::new(p256).expect("prime");
        let value = big(&pseudo_random(21, 32)).rem(&p256);
        let inverse = context.invert(&value).expect("invertible");
        assert_eq!(context.mul_plain(&value, &inverse), Big::<64>::one());
        assert!(context.invert(&Big::<64>::zero()).is_none());
        assert!(Montgomery::<64>::new(big(&[0x04])).is_none());
        assert!(Montgomery::<64>::new(Big::<64>::zero()).is_none());
    }
}
