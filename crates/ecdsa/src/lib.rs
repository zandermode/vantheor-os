#![no_std]

//! ECDSA over NIST P-256 and P-384, verification only.
//!
//! This is the second half of "real server certificates": modern chains sign
//! with `ecdsa-with-SHA256` or `ecdsa-with-SHA384`, and TLS 1.3 binds such a
//! leaf with `ecdsa_secp256r1_sha256` or `ecdsa_secp384r1_sha384`. Without both
//! curves the client has to refuse a large share of the public web.
//!
//! Scope, stated as the boundary:
//!
//! * P-256 and P-384 only, with any digest the caller supplies (the digest is
//!   truncated to the curve's bit length, as FIPS 186-4 requires). P-521 is
//!   refused, not approximated;
//! * uncompressed public keys only (`0x04 || X || Y`). A compressed point is a
//!   refusal, not a decompression;
//! * DER-encoded signatures (`Ecdsa-Sig-Value`), as X.509 and TLS carry them. A
//!   raw pair of integers is not accepted;
//! * verification only, variable time. Every scalar here is public, so no
//!   constant-time claim is made. There is no signing path and no nonce.

#[cfg(test)]
extern crate std;

use vantheor_bignum::{Big, Montgomery};
use vantheor_integrity::{Sha256, Sha384};

/// Bytes in one P-256 coordinate.
pub const P256_COORDINATE_BYTES: usize = 32;
/// Bytes in one P-384 coordinate.
pub const P384_COORDINATE_BYTES: usize = 48;

/// One curve's public parameters, big-endian.
pub struct Params {
    pub field: &'static [u8],
    pub order: &'static [u8],
    pub generator_x: &'static [u8],
    pub generator_y: &'static [u8],
    pub coefficient_b: &'static [u8],
}

/// NIST P-256, also named `prime256v1` and `secp256r1`.
pub static P256: Params = Params {
    field: &[
        0xff, 0xff, 0xff, 0xff, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x00, 0x00, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        0xff, 0xff,
    ],
    order: &[
        0xff, 0xff, 0xff, 0xff, 0x00, 0x00, 0x00, 0x00, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        0xff, 0xbc, 0xe6, 0xfa, 0xad, 0xa7, 0x17, 0x9e, 0x84, 0xf3, 0xb9, 0xca, 0xc2, 0xfc, 0x63,
        0x25, 0x51,
    ],
    generator_x: &[
        0x6b, 0x17, 0xd1, 0xf2, 0xe1, 0x2c, 0x42, 0x47, 0xf8, 0xbc, 0xe6, 0xe5, 0x63, 0xa4, 0x40,
        0xf2, 0x77, 0x03, 0x7d, 0x81, 0x2d, 0xeb, 0x33, 0xa0, 0xf4, 0xa1, 0x39, 0x45, 0xd8, 0x98,
        0xc2, 0x96,
    ],
    generator_y: &[
        0x4f, 0xe3, 0x42, 0xe2, 0xfe, 0x1a, 0x7f, 0x9b, 0x8e, 0xe7, 0xeb, 0x4a, 0x7c, 0x0f, 0x9e,
        0x16, 0x2b, 0xce, 0x33, 0x57, 0x6b, 0x31, 0x5e, 0xce, 0xcb, 0xb6, 0x40, 0x68, 0x37, 0xbf,
        0x51, 0xf5,
    ],
    coefficient_b: &[
        0x5a, 0xc6, 0x35, 0xd8, 0xaa, 0x3a, 0x93, 0xe7, 0xb3, 0xeb, 0xbd, 0x55, 0x76, 0x98, 0x86,
        0xbc, 0x65, 0x1d, 0x06, 0xb0, 0xcc, 0x53, 0xb0, 0xf6, 0x3b, 0xce, 0x3c, 0x3e, 0x27, 0xd2,
        0x60, 0x4b,
    ],
};

/// NIST P-384, also named `secp384r1`.
pub static P384: Params = Params {
    field: &[
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        0xff, 0xfe, 0xff, 0xff, 0xff, 0xff, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xff,
        0xff, 0xff, 0xff,
    ],
    order: &[
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff,
        0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xc7, 0x63, 0x4d, 0x81, 0xf4, 0x37,
        0x2d, 0xdf, 0x58, 0x1a, 0x0d, 0xb2, 0x48, 0xb0, 0xa7, 0x7a, 0xec, 0xec, 0x19, 0x6a, 0xcc,
        0xc5, 0x29, 0x73,
    ],
    generator_x: &[
        0xaa, 0x87, 0xca, 0x22, 0xbe, 0x8b, 0x05, 0x37, 0x8e, 0xb1, 0xc7, 0x1e, 0xf3, 0x20, 0xad,
        0x74, 0x6e, 0x1d, 0x3b, 0x62, 0x8b, 0xa7, 0x9b, 0x98, 0x59, 0xf7, 0x41, 0xe0, 0x82, 0x54,
        0x2a, 0x38, 0x55, 0x02, 0xf2, 0x5d, 0xbf, 0x55, 0x29, 0x6c, 0x3a, 0x54, 0x5e, 0x38, 0x72,
        0x76, 0x0a, 0xb7,
    ],
    generator_y: &[
        0x36, 0x17, 0xde, 0x4a, 0x96, 0x26, 0x2c, 0x6f, 0x5d, 0x9e, 0x98, 0xbf, 0x92, 0x92, 0xdc,
        0x29, 0xf8, 0xf4, 0x1d, 0xbd, 0x28, 0x9a, 0x14, 0x7c, 0xe9, 0xda, 0x31, 0x13, 0xb5, 0xf0,
        0xb8, 0xc0, 0x0a, 0x60, 0xb1, 0xce, 0x1d, 0x7e, 0x81, 0x9d, 0x7a, 0x43, 0x1d, 0x7c, 0x90,
        0xea, 0x0e, 0x5f,
    ],
    coefficient_b: &[
        0xb3, 0x31, 0x2f, 0xa7, 0xe2, 0x3e, 0xe7, 0xe4, 0x98, 0x8e, 0x05, 0x6b, 0xe3, 0xf8, 0x2d,
        0x19, 0x18, 0x1d, 0x9c, 0x6e, 0xfe, 0x81, 0x41, 0x12, 0x03, 0x14, 0x08, 0x8f, 0x50, 0x13,
        0x87, 0x5a, 0xc6, 0x56, 0x39, 0x8d, 0x8a, 0x2e, 0xd1, 0x9d, 0x2a, 0x85, 0xc8, 0xed, 0xd3,
        0xec, 0x2a, 0xef,
    ],
};

/// A curve with the moduli the arithmetic needs.
struct Curve<const N: usize> {
    p: Big<N>,
    n: Big<N>,
    b: Big<N>,
    gx: Big<N>,
    gy: Big<N>,
    field: Montgomery<N>,
    order: Montgomery<N>,
}

impl<const N: usize> Curve<N> {
    fn new(params: &Params) -> Option<Self> {
        let p = Big::<N>::from_be_bytes(params.field)?;
        let n = Big::<N>::from_be_bytes(params.order)?;
        let b = Big::<N>::from_be_bytes(params.coefficient_b)?;
        let gx = Big::<N>::from_be_bytes(params.generator_x)?;
        let gy = Big::<N>::from_be_bytes(params.generator_y)?;
        Some(Self {
            field: Montgomery::new(p)?,
            order: Montgomery::new(n)?,
            p,
            n,
            b,
            gx,
            gy,
        })
    }

    fn add(&self, a: &Big<N>, b: &Big<N>) -> Big<N> {
        a.add_mod(b, &self.p)
    }

    fn sub(&self, a: &Big<N>, b: &Big<N>) -> Big<N> {
        a.sub_mod(b, &self.p)
    }

    fn mul(&self, a: &Big<N>, b: &Big<N>) -> Big<N> {
        self.field.mul_plain(a, b)
    }

    fn small(&self, value: u64) -> Big<N> {
        let mut bytes = [0u8; 64];
        bytes[56..].copy_from_slice(&value.to_be_bytes());
        Big::<N>::from_be_bytes(&bytes[64 - N * 8..]).unwrap_or_else(Big::<N>::zero)
    }
}

/// A point in Jacobian coordinates; `z == 0` is the point at infinity.
#[derive(Clone, Copy)]
struct Point<const N: usize> {
    x: Big<N>,
    y: Big<N>,
    z: Big<N>,
}

fn infinity<const N: usize>() -> Point<N> {
    Point {
        x: Big::zero(),
        y: Big::zero(),
        z: Big::zero(),
    }
}

fn affine<const N: usize>(x: Big<N>, y: Big<N>) -> Point<N> {
    Point {
        x,
        y,
        z: Big::one(),
    }
}

fn is_infinite<const N: usize>(point: &Point<N>) -> bool {
    point.z.is_zero()
}

/// Point doubling for `a = -3` (dbl-2001-b), valid on P-256 and P-384.
fn double<const N: usize>(curve: &Curve<N>, point: &Point<N>) -> Point<N> {
    if is_infinite(point) || point.y.is_zero() {
        return infinity();
    }
    let delta = curve.mul(&point.z, &point.z);
    let gamma = curve.mul(&point.y, &point.y);
    let beta = curve.mul(&point.x, &gamma);
    let alpha = curve.mul(
        &curve.mul(&curve.sub(&point.x, &delta), &curve.add(&point.x, &delta)),
        &curve.small(3),
    );
    let x = curve.sub(
        &curve.mul(&alpha, &alpha),
        &curve.mul(&curve.small(8), &beta),
    );
    let z = curve.sub(
        &curve.sub(
            &curve.mul(
                &curve.add(&point.y, &point.z),
                &curve.add(&point.y, &point.z),
            ),
            &gamma,
        ),
        &delta,
    );
    let four_beta = curve.mul(&curve.small(4), &beta);
    let eight_gamma_squared = curve.mul(&curve.small(8), &curve.mul(&gamma, &gamma));
    let y = curve.sub(
        &curve.mul(&alpha, &curve.sub(&four_beta, &x)),
        &eight_gamma_squared,
    );
    Point { x, y, z }
}

/// Addition of two Jacobian points.
fn add<const N: usize>(curve: &Curve<N>, left: &Point<N>, right: &Point<N>) -> Point<N> {
    if is_infinite(left) {
        return *right;
    }
    if is_infinite(right) {
        return *left;
    }
    let z1z1 = curve.mul(&left.z, &left.z);
    let z2z2 = curve.mul(&right.z, &right.z);
    let u1 = curve.mul(&left.x, &z2z2);
    let u2 = curve.mul(&right.x, &z1z1);
    let s1 = curve.mul(&curve.mul(&left.y, &right.z), &z2z2);
    let s2 = curve.mul(&curve.mul(&right.y, &left.z), &z1z1);
    let h = curve.sub(&u2, &u1);
    let r = curve.sub(&s2, &s1);
    if h.is_zero() {
        if r.is_zero() {
            return double(curve, left);
        }
        return infinity();
    }
    let hh = curve.mul(&h, &h);
    let hhh = curve.mul(&h, &hh);
    let v = curve.mul(&u1, &hh);
    let x = curve.sub(
        &curve.sub(&curve.mul(&r, &r), &hhh),
        &curve.mul(&curve.small(2), &v),
    );
    let y = curve.sub(&curve.mul(&r, &curve.sub(&v, &x)), &curve.mul(&s1, &hhh));
    let z = curve.mul(&curve.mul(&left.z, &right.z), &h);
    Point { x, y, z }
}

/// `scalar * point` by double-and-add. Variable time by design; the scalars are
/// public verification inputs.
fn multiply<const N: usize>(curve: &Curve<N>, point: &Point<N>, scalar: &Big<N>) -> Point<N> {
    let mut result = infinity();
    for index in (0..curve.order.modulus().bits()).rev() {
        result = double(curve, &result);
        if scalar.bit(index) {
            result = add(curve, &result, point);
        }
    }
    result
}

/// The affine x coordinate, or `None` for the point at infinity.
fn affine_x<const N: usize>(curve: &Curve<N>, point: &Point<N>) -> Option<Big<N>> {
    if is_infinite(point) {
        return None;
    }
    let inverse = curve.field.invert(&point.z)?;
    let inverse_squared = curve.mul(&inverse, &inverse);
    Some(curve.mul(&point.x, &inverse_squared))
}

/// Whether `(x, y)` lies on the curve and both coordinates are in range.
fn on_curve<const N: usize>(curve: &Curve<N>, x: &Big<N>, y: &Big<N>) -> bool {
    if *x >= curve.p || *y >= curve.p {
        return false;
    }
    let left = curve.mul(y, y);
    let right = curve.add(
        &curve.sub(
            &curve.mul(&curve.mul(x, x), x),
            &curve.mul(&curve.small(3), x),
        ),
        &curve.b,
    );
    left == right
}

/// Verifies a DER signature over a SHA-256 digest with a P-256 key.
pub fn verify_p256(public_key: &[u8], message: &[u8], signature: &[u8]) -> bool {
    verify_p256_digest(public_key, &sha256(message), signature)
}

/// Verifies a DER signature over a SHA-384 digest with a P-384 key.
pub fn verify_p384(public_key: &[u8], message: &[u8], signature: &[u8]) -> bool {
    verify_p384_digest(public_key, &sha384(message), signature)
}

/// Verifies a DER signature over a caller-supplied digest with a P-256 key.
/// `ecdsa-with-SHA384` on a P-256 key is legal and lands here.
pub fn verify_p256_digest(public_key: &[u8], digest: &[u8], signature: &[u8]) -> bool {
    let Some(curve) = Curve::<4>::new(&P256) else {
        return false;
    };
    verify_with_digest(&curve, public_key, digest, signature)
}

/// Verifies a DER signature over a caller-supplied digest with a P-384 key.
pub fn verify_p384_digest(public_key: &[u8], digest: &[u8], signature: &[u8]) -> bool {
    let Some(curve) = Curve::<6>::new(&P384) else {
        return false;
    };
    verify_with_digest(&curve, public_key, digest, signature)
}

fn verify_with_digest<const N: usize>(
    curve: &Curve<N>,
    public_key: &[u8],
    digest: &[u8],
    signature: &[u8],
) -> bool {
    let coordinate = N * 8;
    if public_key.len() != 1 + 2 * coordinate || public_key[0] != 0x04 {
        return false;
    }
    let Some(x) = Big::<N>::from_be_bytes(&public_key[1..1 + coordinate]) else {
        return false;
    };
    let Some(y) = Big::<N>::from_be_bytes(&public_key[1 + coordinate..]) else {
        return false;
    };
    if !on_curve(curve, &x, &y) {
        return false;
    }
    let Some((r, s)) = parse_signature(signature, coordinate) else {
        return false;
    };
    if r.is_zero() || s.is_zero() || r >= curve.n || s >= curve.n {
        return false;
    }
    // z is the leftmost `min(digest, curve)` bits of the digest.
    let take = digest.len().min(coordinate);
    let Some(z) = Big::<N>::from_be_bytes(&digest[..take]) else {
        return false;
    };
    let Some(w) = curve.order.invert(&s) else {
        return false;
    };
    let u1 = curve.order.mul_plain(&z.rem(&curve.n), &w);
    let u2 = curve.order.mul_plain(&r, &w);
    let combined = add(
        curve,
        &multiply(curve, &affine(curve.gx, curve.gy), &u1),
        &multiply(curve, &affine(x, y), &u2),
    );
    let Some(point_x) = affine_x(curve, &combined) else {
        return false;
    };
    point_x.rem(&curve.n) == r
}

fn sha256(message: &[u8]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(message);
    hasher.finish()
}

fn sha384(message: &[u8]) -> [u8; 48] {
    let mut hasher = Sha384::new();
    hasher.update(message);
    hasher.finish()
}

/// Reads `SEQUENCE { INTEGER r, INTEGER s }` and returns both scalars.
fn parse_signature<const N: usize>(signature: &[u8], coordinate: usize) -> Option<(Big<N>, Big<N>)> {
    if signature.len() < 8 || signature[0] != 0x30 {
        return None;
    }
    let (length, header) = der_length(signature)?;
    if signature.len() != header + length {
        return None;
    }
    let body = &signature[header..];
    let (r, rest) = der_integer(body, coordinate)?;
    let (s, rest) = der_integer(rest, coordinate)?;
    if !rest.is_empty() {
        return None;
    }
    Some((r, s))
}

fn der_integer<const N: usize>(input: &[u8], coordinate: usize) -> Option<(Big<N>, &[u8])> {
    if input.len() < 2 || input[0] != 0x02 {
        return None;
    }
    let (length, header) = der_length(input)?;
    let value = input.get(header..header + length)?;
    let rest = &input[header + length..];
    if value.is_empty() || value[0] & 0x80 != 0 {
        return None;
    }
    // Strip the leading zero DER adds to keep the integer positive.
    let mut start = 0;
    while start + 1 < value.len() && value[start] == 0 {
        start += 1;
    }
    if value.len() - start > coordinate {
        return None;
    }
    Some((Big::<N>::from_be_bytes(&value[start..])?, rest))
}

fn der_length(input: &[u8]) -> Option<(usize, usize)> {
    let byte = *input.get(1)?;
    if byte < 0x80 {
        return Some((byte as usize, 2));
    }
    let count = (byte & 0x7f) as usize;
    if count == 0 || count > 2 || input.len() < 2 + count {
        return None;
    }
    let mut length = 0usize;
    for byte in &input[2..2 + count] {
        length = (length << 8) | *byte as usize;
    }
    Some((length, 2 + count))
}

#[cfg(test)]
mod tests {
    use super::*;

    const MESSAGE: &[u8] = b"vantheor rsa pkcs1 sha256 test vector";

    const P256_X: [u8; 32] = [
        0x70, 0xbf, 0xcc, 0xff, 0xfb, 0xe4, 0xee, 0x75, 0x57, 0xfc, 0xc6, 0xd0, 0x50, 0x03, 0x4e,
        0x0b, 0x12, 0x98, 0x14, 0xa6, 0xb2, 0x1f, 0x47, 0x5a, 0x2c, 0xdc, 0x69, 0x13, 0x49, 0x4a,
        0xc5, 0x90,
    ];
    const P256_Y: [u8; 32] = [
        0xf2, 0x06, 0xca, 0xdf, 0xfc, 0x39, 0x96, 0xe6, 0xeb, 0xaf, 0xcd, 0x73, 0x2f, 0x8d, 0xa6,
        0xb4, 0x20, 0xab, 0xcd, 0xdd, 0xf0, 0x7b, 0xb8, 0x4c, 0x31, 0x32, 0xf2, 0x26, 0x69, 0x4f,
        0xfb, 0x80,
    ];
    const P256_SIGNATURE: [u8; 70] = [
        0x30, 0x44, 0x02, 0x20, 0x05, 0x46, 0x61, 0xca, 0x54, 0x5d, 0xf0, 0x94, 0x40, 0xcd, 0x0d,
        0xf2, 0x7f, 0x8c, 0x1c, 0xf8, 0xe8, 0x92, 0x5d, 0x21, 0x73, 0xe0, 0xe5, 0xdd, 0xd7, 0x26,
        0x7b, 0xb1, 0xf3, 0x57, 0xd1, 0x8a, 0x02, 0x20, 0x5d, 0xf8, 0x6e, 0x8c, 0x07, 0xbc, 0xca,
        0x8e, 0x46, 0x56, 0x3d, 0xd3, 0x97, 0x26, 0x2f, 0x5e, 0xa9, 0x88, 0xe5, 0xfc, 0x90, 0xdb,
        0xf9, 0x65, 0x76, 0x3f, 0x5e, 0x4c, 0x92, 0xbe, 0x36, 0xf6,
    ];

    const P384_X: [u8; 48] = [
        0xc1, 0xa0, 0x04, 0x96, 0xcf, 0x68, 0x42, 0xe2, 0x81, 0xf3, 0x0f, 0x35, 0x7f, 0x86, 0x38,
        0x0b, 0x3c, 0x1d, 0xed, 0x9d, 0x83, 0xbe, 0xc3, 0x68, 0xb1, 0x5b, 0x70, 0x51, 0xaf, 0x6d,
        0xa0, 0xdd, 0x5b, 0x27, 0x6a, 0x8f, 0xf0, 0xb2, 0xdc, 0x0e, 0xaa, 0xc1, 0x6e, 0x31, 0x24,
        0xdc, 0x1a, 0x91,
    ];
    const P384_Y: [u8; 48] = [
        0x8c, 0xb9, 0xa8, 0x9d, 0x17, 0x74, 0xcf, 0x9c, 0xb2, 0x97, 0xf7, 0xf3, 0x3d, 0x52, 0xa6,
        0x59, 0xe1, 0xcd, 0x14, 0x5a, 0xd1, 0x1c, 0x44, 0x33, 0xe2, 0xe4, 0x88, 0x90, 0xb0, 0x4c,
        0xd9, 0xa2, 0xe6, 0x58, 0xe5, 0xa0, 0xf8, 0xa1, 0x29, 0x90, 0xfe, 0x98, 0xe1, 0x09, 0x17,
        0xfb, 0xf7, 0xd4,
    ];
    const P384_MESSAGE: &[u8] = b"vantheor sha384 verification vector";
    const P384_SIGNATURE: [u8; 103] = [
        0x30, 0x65, 0x02, 0x31, 0x00, 0xe1, 0x39, 0x79, 0xf3, 0xc5, 0xef, 0x86, 0xe3, 0x21, 0xa1,
        0x68, 0x87, 0xc2, 0x89, 0xc2, 0x72, 0xc9, 0x5f, 0x7c, 0x7e, 0x71, 0x46, 0x2f, 0xd9, 0x78,
        0x19, 0x97, 0x8d, 0xfd, 0x6f, 0x78, 0xd7, 0x42, 0xe6, 0x8c, 0x84, 0x90, 0xe2, 0x6c, 0x1a,
        0x44, 0x6f, 0xa1, 0x42, 0xbc, 0x6b, 0xbc, 0x40, 0x02, 0x30, 0x54, 0x63, 0xde, 0xb0, 0x13,
        0xb8, 0xa7, 0xf2, 0x41, 0x08, 0x6f, 0x02, 0x3f, 0x79, 0x80, 0xc3, 0xb4, 0x9c, 0x92, 0x67,
        0x4c, 0xf1, 0xc9, 0x52, 0x31, 0xa5, 0x05, 0x1e, 0x28, 0xd0, 0x3d, 0x5f, 0x2e, 0xe9, 0xe5,
        0xaa, 0x7c, 0xfc, 0x3f, 0x9b, 0x1f, 0x87, 0xb3, 0x73, 0xcd, 0xdb, 0xc4, 0xee,
    ];

    fn p256_public() -> [u8; 65] {
        let mut key = [0u8; 65];
        key[0] = 0x04;
        key[1..33].copy_from_slice(&P256_X);
        key[33..].copy_from_slice(&P256_Y);
        key
    }

    fn p384_public() -> [u8; 97] {
        let mut key = [0u8; 97];
        key[0] = 0x04;
        key[1..49].copy_from_slice(&P384_X);
        key[49..].copy_from_slice(&P384_Y);
        key
    }

    #[test]
    fn accepts_the_signed_message_on_both_curves() {
        assert!(verify_p256(&p256_public(), MESSAGE, &P256_SIGNATURE));
        assert!(verify_p384(&p384_public(), P384_MESSAGE, &P384_SIGNATURE));
    }

    #[test]
    fn rejects_other_messages_and_tampering() {
        assert!(!verify_p256(&p256_public(), b"other message", &P256_SIGNATURE));
        assert!(!verify_p384(&p384_public(), MESSAGE, &P384_SIGNATURE));
        let mut signature = P256_SIGNATURE;
        signature[20] ^= 1;
        assert!(!verify_p256(&p256_public(), MESSAGE, &signature));
        let mut signature = P384_SIGNATURE;
        signature[40] ^= 1;
        assert!(!verify_p384(&p384_public(), P384_MESSAGE, &signature));
    }

    #[test]
    fn rejects_bad_keys() {
        let mut key = p256_public();
        key[64] ^= 1;
        assert!(!verify_p256(&key, MESSAGE, &P256_SIGNATURE));
        let mut compressed = [0u8; 33];
        compressed[0] = 0x02;
        compressed[1..].copy_from_slice(&P256_X);
        assert!(!verify_p256(&compressed, MESSAGE, &P256_SIGNATURE));
        assert!(!verify_p256(&[], MESSAGE, &P256_SIGNATURE));
        // A P-256 key is not a P-384 key.
        assert!(!verify_p384(&p256_public(), MESSAGE, &P384_SIGNATURE));
        assert!(!verify_p256(&p384_public(), MESSAGE, &P256_SIGNATURE));
    }

    #[test]
    fn rejects_malformed_signatures() {
        assert!(!verify_p256(&p256_public(), MESSAGE, &P256_SIGNATURE[..69]));
        assert!(!verify_p256(&p256_public(), MESSAGE, &[]));
        assert!(!verify_p256(&p256_public(), MESSAGE, &[0x30, 0x00]));
        let mut trailing = [0u8; 71];
        trailing[..70].copy_from_slice(&P256_SIGNATURE);
        assert!(!verify_p256(&p256_public(), MESSAGE, &trailing));
        // SEQUENCE { INTEGER 0, INTEGER 0 } is structurally valid DER.
        assert!(!verify_p256(
            &p256_public(),
            MESSAGE,
            &[0x30, 0x06, 0x02, 0x01, 0x00, 0x02, 0x01, 0x00]
        ));
    }

    #[test]
    fn digest_variants_are_explicit() {
        // Feeding the SHA-384 digest to the P-256 verifier is the legal
        // `ecdsa-with-SHA384` over a P-256 key, which is how several certificate
        // authorities sign intermediates.
        let digest = sha384(P384_MESSAGE);
        assert!(!verify_p256_digest(&p256_public(), &digest, &P384_SIGNATURE));
        // The matching digest verifies.
        assert!(verify_p256_digest(&p256_public(), &sha256(MESSAGE), &P256_SIGNATURE));
        assert!(verify_p384_digest(&p384_public(), &sha384(P384_MESSAGE), &P384_SIGNATURE));
        // A truncated digest cannot verify a full-length signature.
        assert!(!verify_p384_digest(&p384_public(), &sha256(MESSAGE), &P384_SIGNATURE));
    }
}
