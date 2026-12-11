//! Ed25519 signatures and SHA-512 written from scratch for VANTHEOR.
//!
//! The crate is dependency free and `no_std` outside tests so the same code
//! runs in the host build script, which signs the release manifest, and in the
//! `no_std` kernel, which verifies it before any compatibility program runs.
//!
//! The implementation follows RFC 8032: Ed25519 over Curve25519 with the
//! twisted Edwards curve `-x^2 + y^2 = 1 + d*x^2*y^2`, 5x51-bit field limbs,
//! extended point coordinates, and little-endian scalars. The host tests pin
//! the SHA-512 NIST vectors plus the RFC 8032 test vectors 1-3.

#![cfg_attr(not(test), no_std)]

pub const SEED_BYTES: usize = 32;
pub const PUBLIC_KEY_BYTES: usize = 32;
pub const SIGNATURE_BYTES: usize = 64;

/// Field element: five 51-bit limbs, little endian.
type Fe = [u64; 5];

const LIMB_BITS: u32 = 51;
const LIMB_MASK: u64 = (1 << LIMB_BITS) - 1;
const U128_MASK: u128 = (1u128 << LIMB_BITS) - 1;

fn fe_zero() -> Fe {
    [0; 5]
}

fn fe_one() -> Fe {
    [1, 0, 0, 0, 0]
}

fn fe_from_u64(value: u64) -> Fe {
    [value, 0, 0, 0, 0]
}

fn fe_add(f: &Fe, g: &Fe) -> Fe {
    let mut h = [0u64; 5];
    for index in 0..5 {
        h[index] = f[index] + g[index];
    }
    h
}

/// Subtracts without modular reduction by adding a multiple of the modulus.
fn fe_sub(f: &Fe, g: &Fe) -> Fe {
    // 2*p in limb form keeps every limb non-negative for inputs below 2^53.
    const TWO_P: [u64; 5] = [
        0x000f_ffff_ffff_ffda,
        0x000f_ffff_ffff_fffe,
        0x000f_ffff_ffff_fffe,
        0x000f_ffff_ffff_fffe,
        0x000f_ffff_ffff_fffe,
    ];
    let mut h = [0u64; 5];
    for index in 0..5 {
        h[index] = f[index] + TWO_P[index] - g[index];
    }
    h
}

fn fe_neg(f: &Fe) -> Fe {
    fe_sub(&fe_zero(), f)
}

fn fe_mul(f: &Fe, g: &Fe) -> Fe {
    let f0 = f[0] as u128;
    let f1 = f[1] as u128;
    let f2 = f[2] as u128;
    let f3 = f[3] as u128;
    let f4 = f[4] as u128;
    let g0 = g[0] as u128;
    let g1 = g[1] as u128;
    let g2 = g[2] as u128;
    let g3 = g[3] as u128;
    let g4 = g[4] as u128;
    let g1_19 = g1 * 19;
    let g2_19 = g2 * 19;
    let g3_19 = g3 * 19;
    let g4_19 = g4 * 19;

    let mut h0 = f0 * g0 + f1 * g4_19 + f2 * g3_19 + f3 * g2_19 + f4 * g1_19;
    let mut h1 = f0 * g1 + f1 * g0 + f2 * g4_19 + f3 * g3_19 + f4 * g2_19;
    let mut h2 = f0 * g2 + f1 * g1 + f2 * g0 + f3 * g4_19 + f4 * g3_19;
    let mut h3 = f0 * g3 + f1 * g2 + f2 * g1 + f3 * g0 + f4 * g4_19;
    let mut h4 = f0 * g4 + f1 * g3 + f2 * g2 + f3 * g1 + f4 * g0;

    let mut carry = h0 >> LIMB_BITS;
    h0 &= U128_MASK;
    h1 += carry;
    carry = h1 >> LIMB_BITS;
    h1 &= U128_MASK;
    h2 += carry;
    carry = h2 >> LIMB_BITS;
    h2 &= U128_MASK;
    h3 += carry;
    carry = h3 >> LIMB_BITS;
    h3 &= U128_MASK;
    h4 += carry;
    carry = h4 >> LIMB_BITS;
    h4 &= U128_MASK;
    h0 += carry * 19;
    carry = h0 >> LIMB_BITS;
    h0 &= U128_MASK;
    h1 += carry;

    [h0 as u64, h1 as u64, h2 as u64, h3 as u64, h4 as u64]
}

fn fe_sq(f: &Fe) -> Fe {
    fe_mul(f, f)
}

fn fe_pow(base: &Fe, exponent: &[u64; 4]) -> Fe {
    let mut result = fe_one();
    for bit in (0..256).rev() {
        result = fe_sq(&result);
        if (exponent[bit >> 6] >> (bit & 63)) & 1 != 0 {
            result = fe_mul(&result, base);
        }
    }
    result
}

/// Raises to `p - 2`, producing the multiplicative inverse.
fn fe_invert(f: &Fe) -> Fe {
    const P_MINUS_2: [u64; 4] = [
        0xffff_ffff_ffff_ffeb,
        0xffff_ffff_ffff_ffff,
        0xffff_ffff_ffff_ffff,
        0x7fff_ffff_ffff_ffff,
    ];
    fe_pow(f, &P_MINUS_2)
}

/// Raises to `(p - 5) / 8` as required by the square-root step.
fn fe_pow22523(f: &Fe) -> Fe {
    const P58: [u64; 4] = [
        0xffff_ffff_ffff_fffd,
        0xffff_ffff_ffff_ffff,
        0xffff_ffff_ffff_ffff,
        0x0fff_ffff_ffff_ffff,
    ];
    fe_pow(f, &P58)
}

/// Square root of -1 modulo p.
fn fe_sqrt_m1() -> Fe {
    const P14: [u64; 4] = [
        0xffff_ffff_ffff_fffb,
        0xffff_ffff_ffff_ffff,
        0xffff_ffff_ffff_ffff,
        0x1fff_ffff_ffff_ffff,
    ];
    fe_pow(&fe_from_u64(2), &P14)
}

fn fe_from_bytes(bytes: &[u8; 32]) -> Fe {
    let load = |offset: usize| -> u64 {
        u64::from_le_bytes(bytes[offset..offset + 8].try_into().expect("8-byte load"))
    };
    [
        load(0) & LIMB_MASK,
        (load(6) >> 3) & LIMB_MASK,
        (load(12) >> 6) & LIMB_MASK,
        (load(19) >> 1) & LIMB_MASK,
        (load(24) >> 12) & LIMB_MASK,
    ]
}

fn fe_to_bytes(f: &Fe) -> [u8; 32] {
    let mut t = *f;
    let mut carry = t[0] >> LIMB_BITS;
    t[1] += carry;
    t[0] &= LIMB_MASK;
    carry = t[1] >> LIMB_BITS;
    t[2] += carry;
    t[1] &= LIMB_MASK;
    carry = t[2] >> LIMB_BITS;
    t[3] += carry;
    t[2] &= LIMB_MASK;
    carry = t[3] >> LIMB_BITS;
    t[4] += carry;
    t[3] &= LIMB_MASK;
    carry = t[4] >> LIMB_BITS;
    t[4] &= LIMB_MASK;
    t[0] += carry * 19;
    carry = t[0] >> LIMB_BITS;
    t[0] &= LIMB_MASK;
    t[1] += carry;

    let mut q = (t[0] + 19) >> LIMB_BITS;
    q = (t[1] + q) >> LIMB_BITS;
    q = (t[2] + q) >> LIMB_BITS;
    q = (t[3] + q) >> LIMB_BITS;
    q = (t[4] + q) >> LIMB_BITS;
    t[0] += 19 * q;
    carry = t[0] >> LIMB_BITS;
    t[0] &= LIMB_MASK;
    t[1] += carry;
    carry = t[1] >> LIMB_BITS;
    t[1] &= LIMB_MASK;
    t[2] += carry;
    carry = t[2] >> LIMB_BITS;
    t[2] &= LIMB_MASK;
    t[3] += carry;
    carry = t[3] >> LIMB_BITS;
    t[3] &= LIMB_MASK;
    t[4] += carry;
    t[4] &= LIMB_MASK;

    let word0 = t[0] | (t[1] << 51);
    let word1 = (t[1] >> 13) | (t[2] << 38);
    let word2 = (t[2] >> 26) | (t[3] << 25);
    let word3 = (t[3] >> 39) | (t[4] << 12);
    let mut out = [0u8; 32];
    out[0..8].copy_from_slice(&word0.to_le_bytes());
    out[8..16].copy_from_slice(&word1.to_le_bytes());
    out[16..24].copy_from_slice(&word2.to_le_bytes());
    out[24..32].copy_from_slice(&word3.to_le_bytes());
    out
}

fn fe_is_negative(f: &Fe) -> bool {
    fe_to_bytes(f)[0] & 1 == 1
}

fn fe_is_zero(f: &Fe) -> bool {
    fe_to_bytes(f).iter().all(|byte| *byte == 0)
}

fn fe_eq(f: &Fe, g: &Fe) -> bool {
    fe_to_bytes(f) == fe_to_bytes(g)
}

/// Twisted Edwards curve constant `d = -121665 / 121666`.
fn edwards_d() -> Fe {
    let numerator = fe_from_u64(121665);
    let denominator = fe_from_u64(121666);
    fe_mul(&fe_neg(&numerator), &fe_invert(&denominator))
}

/// `2*d`, used by the extended-coordinate addition formula.
fn edwards_d2() -> Fe {
    let d = edwards_d();
    fe_add(&d, &d)
}

#[derive(Clone, Copy)]
struct Point {
    x: Fe,
    y: Fe,
    z: Fe,
    t: Fe,
}

fn identity() -> Point {
    Point {
        x: fe_zero(),
        y: fe_one(),
        z: fe_one(),
        t: fe_zero(),
    }
}

/// Complete addition for `a = -1` twisted Edwards curves in extended
/// coordinates (Hisil-Wong-Carter-Dawson, "add-2008-hwcd").
fn point_add(p: &Point, q: &Point, d2: &Fe) -> Point {
    let a = fe_mul(&fe_sub(&p.y, &p.x), &fe_sub(&q.y, &q.x));
    let b = fe_mul(&fe_add(&p.y, &p.x), &fe_add(&q.y, &q.x));
    let c = fe_mul(&fe_mul(&p.t, &q.t), d2);
    let d = fe_mul(&fe_add(&p.z, &p.z), &q.z);
    let e = fe_sub(&b, &a);
    let f = fe_sub(&d, &c);
    let g = fe_add(&d, &c);
    let h = fe_add(&b, &a);
    Point {
        x: fe_mul(&e, &f),
        y: fe_mul(&g, &h),
        t: fe_mul(&e, &h),
        z: fe_mul(&f, &g),
    }
}

/// Point doubling for `a = -1` (`dbl-2008-hwcd`).
fn point_double(p: &Point) -> Point {
    let a = fe_sq(&p.x);
    let b = fe_sq(&p.y);
    let z2 = fe_sq(&p.z);
    let c = fe_add(&z2, &z2);
    let d = fe_neg(&a);
    let x_plus_y = fe_add(&p.x, &p.y);
    let e = fe_sub(&fe_sub(&fe_sq(&x_plus_y), &a), &b);
    let g = fe_add(&d, &b);
    let f = fe_sub(&g, &c);
    let h = fe_sub(&d, &b);
    Point {
        x: fe_mul(&e, &f),
        y: fe_mul(&g, &h),
        t: fe_mul(&e, &h),
        z: fe_mul(&f, &g),
    }
}

fn point_cmov(a: &Point, b: &Point, choose_b: u64) -> Point {
    let mask = 0u64.wrapping_sub(choose_b);
    let select = |left: &Fe, right: &Fe| -> Fe {
        let mut out = [0u64; 5];
        for index in 0..5 {
            out[index] = (left[index] & !mask) | (right[index] & mask);
        }
        out
    };
    Point {
        x: select(&a.x, &b.x),
        y: select(&a.y, &b.y),
        z: select(&a.z, &b.z),
        t: select(&a.t, &b.t),
    }
}

fn point_mul(scalar: &[u8; 32], base: &Point, d2: &Fe) -> Point {
    let mut result = identity();
    for bit in (0..256).rev() {
        result = point_double(&result);
        let sum = point_add(&result, base, d2);
        let value = ((scalar[bit >> 3] >> (bit & 7)) & 1) as u64;
        result = point_cmov(&result, &sum, value);
    }
    result
}

fn point_encode(point: &Point) -> [u8; 32] {
    let z_inverse = fe_invert(&point.z);
    let x = fe_mul(&point.x, &z_inverse);
    let y = fe_mul(&point.y, &z_inverse);
    let mut bytes = fe_to_bytes(&y);
    if fe_is_negative(&x) {
        bytes[31] |= 0x80;
    }
    bytes
}

/// Canonical encoding of the Ed25519 base point (y = 4/5).
const BASE_POINT_BYTES: [u8; 32] = [
    0x58, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66,
    0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66, 0x66,
];

fn base_point() -> Point {
    point_decode(&BASE_POINT_BYTES).expect("canonical base point")
}

fn point_decode(bytes: &[u8; 32]) -> Option<Point> {
    let mut y_bytes = *bytes;
    let sign = y_bytes[31] >> 7;
    y_bytes[31] &= 0x7f;
    let y = fe_from_bytes(&y_bytes);
    // Reject non-canonical encodings where y >= p.
    if fe_to_bytes(&y) != y_bytes {
        return None;
    }

    let d = edwards_d();
    let y2 = fe_sq(&y);
    let u = fe_sub(&y2, &fe_one());
    let v = fe_add(&fe_mul(&d, &y2), &fe_one());
    let v3 = fe_mul(&fe_sq(&v), &v);
    let v7 = fe_mul(&fe_sq(&v3), &v);
    let mut x = fe_mul(&fe_mul(&u, &v3), &fe_pow22523(&fe_mul(&u, &v7)));
    if !fe_eq(&fe_mul(&v, &fe_sq(&x)), &u) {
        x = fe_mul(&x, &fe_sqrt_m1());
        if !fe_eq(&fe_mul(&v, &fe_sq(&x)), &u) {
            return None;
        }
    }
    if fe_is_zero(&x) && sign == 1 {
        return None;
    }
    if fe_is_negative(&x) != (sign == 1) {
        x = fe_neg(&x);
    }
    let t = fe_mul(&x, &y);
    Some(Point {
        x,
        y,
        z: fe_one(),
        t,
    })
}

/// Group order `L = 2^252 + 27742317777372353535851937790883648493`.
const L: [u8; 32] = [
    0xed, 0xd3, 0xf5, 0x5c, 0x1a, 0x63, 0x12, 0x58, 0xd6, 0x9c, 0xf7, 0xa2, 0xde, 0xf9, 0xde, 0x14,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x10,
];

fn sc_is_canonical(scalar: &[u8; 32]) -> bool {
    for index in (0..32).rev() {
        if scalar[index] != L[index] {
            return scalar[index] < L[index];
        }
    }
    false
}

fn sc_ge_l(value: &[u8; 32]) -> bool {
    for index in (0..32).rev() {
        if value[index] != L[index] {
            return value[index] > L[index];
        }
    }
    true
}

fn sc_sub_l(value: &mut [u8; 32]) {
    let mut borrow = 0i16;
    for index in 0..32 {
        let mut difference = value[index] as i16 - L[index] as i16 - borrow;
        if difference < 0 {
            difference += 256;
            borrow = 1;
        } else {
            borrow = 0;
        }
        value[index] = difference as u8;
    }
}

/// Reduces a 512-bit little-endian integer modulo `L` by binary long division.
fn sc_reduce(wide: &[u8; 64]) -> [u8; 32] {
    let mut remainder = [0u8; 32];
    for bit in (0..512).rev() {
        let incoming = (wide[bit >> 3] >> (bit & 7)) & 1;
        let mut carry = incoming;
        for byte in remainder.iter_mut() {
            let next = *byte >> 7;
            *byte = (*byte << 1) | carry;
            carry = next;
        }
        if sc_ge_l(&remainder) {
            sc_sub_l(&mut remainder);
        }
    }
    remainder
}

fn sc_muladd(a: &[u8; 32], b: &[u8; 32], c: &[u8; 32]) -> [u8; 32] {
    let mut product = [0u32; 16];
    for left in 0..8 {
        let a_limb = u32::from_le_bytes(a[left * 4..left * 4 + 4].try_into().expect("u32"));
        let mut carry = 0u64;
        for right in 0..8 {
            let b_limb = u32::from_le_bytes(b[right * 4..right * 4 + 4].try_into().expect("u32"));
            let current = product[left + right] as u64 + a_limb as u64 * b_limb as u64 + carry;
            product[left + right] = current as u32;
            carry = current >> 32;
        }
        product[left + 8] = carry as u32;
    }

    let mut carry = 0u64;
    for index in 0..16 {
        let addend = if index < 8 {
            u32::from_le_bytes(c[index * 4..index * 4 + 4].try_into().expect("u32")) as u64
        } else {
            0
        };
        let current = product[index] as u64 + addend + carry;
        product[index] = current as u32;
        carry = current >> 32;
    }

    let mut wide = [0u8; 64];
    for index in 0..16 {
        wide[index * 4..index * 4 + 4].copy_from_slice(&product[index].to_le_bytes());
    }
    sc_reduce(&wide)
}

/// Clamps the first half of the expanded seed into the secret scalar.
fn clamp(expanded: &[u8; 64]) -> [u8; 32] {
    let mut scalar = [0u8; 32];
    scalar.copy_from_slice(&expanded[..32]);
    scalar[0] &= 248;
    scalar[31] &= 127;
    scalar[31] |= 64;
    scalar
}

/// Derives the 32-byte public key for a 32-byte RFC 8032 seed.
pub fn public_key(seed: &[u8; SEED_BYTES]) -> [u8; PUBLIC_KEY_BYTES] {
    let expanded = sha512(seed);
    let scalar = clamp(&expanded);
    let base = base_point();
    let d2 = edwards_d2();
    point_encode(&point_mul(&scalar, &base, &d2))
}

/// Produces the 64-byte RFC 8032 signature `R || S`.
pub fn sign(seed: &[u8; SEED_BYTES], message: &[u8]) -> [u8; SIGNATURE_BYTES] {
    let expanded = sha512(seed);
    let scalar = clamp(&expanded);
    let base = base_point();
    let d2 = edwards_d2();
    let public = point_encode(&point_mul(&scalar, &base, &d2));

    let mut nonce_hash = Sha512::new();
    nonce_hash.update(&expanded[32..]);
    nonce_hash.update(message);
    let nonce = sc_reduce(&nonce_hash.finish());
    let r = point_encode(&point_mul(&nonce, &base, &d2));

    let mut challenge_hash = Sha512::new();
    challenge_hash.update(&r);
    challenge_hash.update(&public);
    challenge_hash.update(message);
    let challenge = sc_reduce(&challenge_hash.finish());
    let s = sc_muladd(&challenge, &scalar, &nonce);

    let mut signature = [0u8; SIGNATURE_BYTES];
    signature[..32].copy_from_slice(&r);
    signature[32..].copy_from_slice(&s);
    signature
}

/// Verifies an RFC 8032 signature over `message` for `public_key`.
pub fn verify(
    public_key: &[u8; PUBLIC_KEY_BYTES],
    message: &[u8],
    signature: &[u8; SIGNATURE_BYTES],
) -> bool {
    let mut r_bytes = [0u8; 32];
    r_bytes.copy_from_slice(&signature[..32]);
    let mut s_bytes = [0u8; 32];
    s_bytes.copy_from_slice(&signature[32..]);
    if !sc_is_canonical(&s_bytes) {
        return false;
    }
    let Some(public_point) = point_decode(public_key) else {
        return false;
    };
    let Some(r_point) = point_decode(&r_bytes) else {
        return false;
    };

    let mut challenge_hash = Sha512::new();
    challenge_hash.update(&r_bytes);
    challenge_hash.update(public_key);
    challenge_hash.update(message);
    let challenge = sc_reduce(&challenge_hash.finish());

    let base = base_point();
    let d2 = edwards_d2();
    let left = point_encode(&point_mul(&s_bytes, &base, &d2));
    let challenge_point = point_mul(&challenge, &public_point, &d2);
    let right = point_encode(&point_add(&r_point, &challenge_point, &d2));
    left == right
}

const SHA512_ROUNDS: [u64; 80] = [
    0x428a2f98d728ae22,
    0x7137449123ef65cd,
    0xb5c0fbcfec4d3b2f,
    0xe9b5dba58189dbbc,
    0x3956c25bf348b538,
    0x59f111f1b605d019,
    0x923f82a4af194f9b,
    0xab1c5ed5da6d8118,
    0xd807aa98a3030242,
    0x12835b0145706fbe,
    0x243185be4ee4b28c,
    0x550c7dc3d5ffb4e2,
    0x72be5d74f27b896f,
    0x80deb1fe3b1696b1,
    0x9bdc06a725c71235,
    0xc19bf174cf692694,
    0xe49b69c19ef14ad2,
    0xefbe4786384f25e3,
    0x0fc19dc68b8cd5b5,
    0x240ca1cc77ac9c65,
    0x2de92c6f592b0275,
    0x4a7484aa6ea6e483,
    0x5cb0a9dcbd41fbd4,
    0x76f988da831153b5,
    0x983e5152ee66dfab,
    0xa831c66d2db43210,
    0xb00327c898fb213f,
    0xbf597fc7beef0ee4,
    0xc6e00bf33da88fc2,
    0xd5a79147930aa725,
    0x06ca6351e003826f,
    0x142929670a0e6e70,
    0x27b70a8546d22ffc,
    0x2e1b21385c26c926,
    0x4d2c6dfc5ac42aed,
    0x53380d139d95b3df,
    0x650a73548baf63de,
    0x766a0abb3c77b2a8,
    0x81c2c92e47edaee6,
    0x92722c851482353b,
    0xa2bfe8a14cf10364,
    0xa81a664bbc423001,
    0xc24b8b70d0f89791,
    0xc76c51a30654be30,
    0xd192e819d6ef5218,
    0xd69906245565a910,
    0xf40e35855771202a,
    0x106aa07032bbd1b8,
    0x19a4c116b8d2d0c8,
    0x1e376c085141ab53,
    0x2748774cdf8eeb99,
    0x34b0bcb5e19b48a8,
    0x391c0cb3c5c95a63,
    0x4ed8aa4ae3418acb,
    0x5b9cca4f7763e373,
    0x682e6ff3d6b2b8a3,
    0x748f82ee5defb2fc,
    0x78a5636f43172f60,
    0x84c87814a1f0ab72,
    0x8cc702081a6439ec,
    0x90befffa23631e28,
    0xa4506cebde82bde9,
    0xbef9a3f7b2c67915,
    0xc67178f2e372532b,
    0xca273eceea26619c,
    0xd186b8c721c0c207,
    0xeada7dd6cde0eb1e,
    0xf57d4f7fee6ed178,
    0x06f067aa72176fba,
    0x0a637dc5a2c898a6,
    0x113f9804bef90dae,
    0x1b710b35131c471b,
    0x28db77f523047d84,
    0x32caab7b40c72493,
    0x3c9ebe0a15c9bebc,
    0x431d67c49c100d4c,
    0x4cc5d4becb3e42b6,
    0x597f299cfc657e2a,
    0x5fcb6fab3ad6faec,
    0x6c44198c4a475817,
];

/// Streaming SHA-512 following FIPS 180-4.
pub struct Sha512 {
    state: [u64; 8],
    buffer: [u8; 128],
    buffer_len: usize,
    total_len: u64,
}

impl Sha512 {
    pub const fn new() -> Self {
        Self {
            state: [
                0x6a09e667f3bcc908,
                0xbb67ae8584caa73b,
                0x3c6ef372fe94f82b,
                0xa54ff53a5f1d36f1,
                0x510e527fade682d1,
                0x9b05688c2b3e6c1f,
                0x1f83d9abfb41bd6b,
                0x5be0cd19137e2179,
            ],
            buffer: [0; 128],
            buffer_len: 0,
            total_len: 0,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buffer_len > 0 {
            let room = 128 - self.buffer_len;
            let take = room.min(data.len());
            self.buffer[self.buffer_len..self.buffer_len + take].copy_from_slice(&data[..take]);
            self.buffer_len += take;
            data = &data[take..];
            if self.buffer_len == 128 {
                self.compress();
                self.buffer_len = 0;
            }
        }
        while data.len() >= 128 {
            self.buffer.copy_from_slice(&data[..128]);
            self.compress();
            data = &data[128..];
        }
        if !data.is_empty() {
            self.buffer[..data.len()].copy_from_slice(data);
            self.buffer_len = data.len();
        }
    }

    pub fn finish(mut self) -> [u8; 64] {
        let bit_len = self.total_len.wrapping_mul(8);
        self.buffer[self.buffer_len] = 0x80;
        self.buffer_len += 1;
        if self.buffer_len > 112 {
            for byte in &mut self.buffer[self.buffer_len..] {
                *byte = 0;
            }
            self.compress();
            self.buffer_len = 0;
        }
        for byte in &mut self.buffer[self.buffer_len..112] {
            *byte = 0;
        }
        self.buffer[112..120].copy_from_slice(&(self.total_len >> 61).to_be_bytes());
        self.buffer[120..128].copy_from_slice(&bit_len.to_be_bytes());
        self.compress();

        let mut digest = [0u8; 64];
        for (index, word) in self.state.iter().enumerate() {
            digest[index * 8..index * 8 + 8].copy_from_slice(&word.to_be_bytes());
        }
        digest
    }

    fn compress(&mut self) {
        let mut schedule = [0u64; 80];
        for (index, chunk) in self.buffer.chunks_exact(8).enumerate() {
            schedule[index] = u64::from_be_bytes(chunk.try_into().expect("8-byte word"));
        }
        for index in 16..80 {
            let s0 = schedule[index - 15].rotate_right(1)
                ^ schedule[index - 15].rotate_right(8)
                ^ (schedule[index - 15] >> 7);
            let s1 = schedule[index - 2].rotate_right(19)
                ^ schedule[index - 2].rotate_right(61)
                ^ (schedule[index - 2] >> 6);
            schedule[index] = schedule[index - 16]
                .wrapping_add(s0)
                .wrapping_add(schedule[index - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = self.state;
        for index in 0..80 {
            let s1 = e.rotate_right(14) ^ e.rotate_right(18) ^ e.rotate_right(41);
            let choice = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(choice)
                .wrapping_add(SHA512_ROUNDS[index])
                .wrapping_add(schedule[index]);
            let s0 = a.rotate_right(28) ^ a.rotate_right(34) ^ a.rotate_right(39);
            let majority = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(majority);
            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        self.state[0] = self.state[0].wrapping_add(a);
        self.state[1] = self.state[1].wrapping_add(b);
        self.state[2] = self.state[2].wrapping_add(c);
        self.state[3] = self.state[3].wrapping_add(d);
        self.state[4] = self.state[4].wrapping_add(e);
        self.state[5] = self.state[5].wrapping_add(f);
        self.state[6] = self.state[6].wrapping_add(g);
        self.state[7] = self.state[7].wrapping_add(h);
    }
}

impl Default for Sha512 {
    fn default() -> Self {
        Self::new()
    }
}

/// One-shot SHA-512.
pub fn sha512(bytes: &[u8]) -> [u8; 64] {
    let mut hasher = Sha512::new();
    hasher.update(bytes);
    hasher.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(text: &str) -> Vec<u8> {
        assert!(text.len() % 2 == 0);
        (0..text.len())
            .step_by(2)
            .map(|index| u8::from_str_radix(&text[index..index + 2], 16).expect("hex"))
            .collect()
    }

    fn to_hex(bytes: &[u8]) -> String {
        let mut text = String::new();
        for byte in bytes {
            text.push_str(&format!("{byte:02x}"));
        }
        text
    }

    fn array32(bytes: &[u8]) -> [u8; 32] {
        bytes.try_into().expect("32 bytes")
    }

    fn array64(bytes: &[u8]) -> [u8; 64] {
        bytes.try_into().expect("64 bytes")
    }

    #[test]
    fn sha512_matches_nist_vectors() {
        assert_eq!(
            to_hex(&sha512(b"")),
            "cf83e1357eefb8bdf1542850d66d8007d620e4050b5715dc83f4a921d36ce9ce\
             47d0d13c5d85f2b0ff8318d2877eec2f63b931bd47417a81a538327af927da3e"
        );
        assert_eq!(
            to_hex(&sha512(b"abc")),
            "ddaf35a193617abacc417349ae20413112e6fa4e89a97ea20a9eeee64b55d39a\
             2192992a274fc1a836ba3c23a3feebbd454d4423643ce80e2a9ac94fa54ca49f"
        );
    }

    #[test]
    fn sha512_streaming_matches_one_shot() {
        let data: Vec<u8> = (0..1000).map(|index| (index * 7) as u8).collect();
        let one_shot = sha512(&data);
        let mut hasher = Sha512::new();
        for chunk in data.chunks(37) {
            hasher.update(chunk);
        }
        assert_eq!(hasher.finish(), one_shot);
    }

    #[test]
    fn rfc8032_test_vector_1() {
        let seed = array32(&hex(
            "9d61b19deffd5a60ba844af492ec2cc44449c5697b326919703bac031cae7f60",
        ));
        let expected_public = array32(&hex(
            "d75a980182b10ab7d54bfed3c964073a0ee172f3daa62325af021a68f707511a",
        ));
        let expected_signature = array64(&hex(
            "e5564300c360ac729086e2cc806e828a84877f1eb8e5d974d873e06522490155\
             5fb8821590a33bacc61e39701cf9b46bd25bf5f0595bbe24655141438e7a100b",
        ));
        let public = public_key(&seed);
        assert_eq!(public, expected_public);
        let signature = sign(&seed, b"");
        assert_eq!(signature, expected_signature);
        assert!(verify(&public, b"", &signature));
    }

    #[test]
    fn rfc8032_test_vector_2() {
        let seed = array32(&hex(
            "4ccd089b28ff96da9db6c346ec114e0f5b8a319f35aba624da8cf6ed4fb8a6fb",
        ));
        let expected_public = array32(&hex(
            "3d4017c3e843895a92b70aa74d1b7ebc9c982ccf2ec4968cc0cd55f12af4660c",
        ));
        let expected_signature = array64(&hex(
            "92a009a9f0d4cab8720e820b5f642540a2b27b5416503f8fb3762223ebdb69da\
             085ac1e43e15996e458f3613d0f11d8c387b2eaeb4302aeeb00d291612bb0c00",
        ));
        let public = public_key(&seed);
        assert_eq!(public, expected_public);
        let signature = sign(&seed, &hex("72"));
        assert_eq!(signature, expected_signature);
        assert!(verify(&public, &hex("72"), &signature));
    }

    #[test]
    fn rfc8032_test_vector_3() {
        let seed = array32(&hex(
            "c5aa8df43f9f837bedb7442f31dcb7b166d38535076f094b85ce3a2e0b4458f7",
        ));
        let expected_public = array32(&hex(
            "fc51cd8e6218a1a38da47ed00230f0580816ed13ba3303ac5deb911548908025",
        ));
        let expected_signature = array64(&hex(
            "6291d657deec24024827e69c3abe01a30ce548a284743a445e3680d7db5ac3ac\
             18ff9b538d16f290ae67f760984dc6594a7c15e9716ed28dc027beceea1ec40a",
        ));
        let public = public_key(&seed);
        assert_eq!(public, expected_public);
        let signature = sign(&seed, &hex("af82"));
        assert_eq!(signature, expected_signature);
        assert!(verify(&public, &hex("af82"), &signature));
    }

    #[test]
    fn verify_rejects_tampering_and_non_canonical_scalars() {
        let seed = [7u8; 32];
        let public = public_key(&seed);
        let signature = sign(&seed, b"vantheor release manifest");
        assert!(verify(&public, b"vantheor release manifest", &signature));
        assert!(!verify(&public, b"vantheor release manifesT", &signature));

        let mut tampered = signature;
        tampered[0] ^= 1;
        assert!(!verify(&public, b"vantheor release manifest", &tampered));

        let mut bad_scalar = signature;
        bad_scalar[32..].copy_from_slice(&L);
        assert!(!verify(&public, b"vantheor release manifest", &bad_scalar));
    }

    #[test]
    fn scalar_reduction_matches_reference_values() {
        let mut wide = [0u8; 64];
        wide[0] = 1;
        assert_eq!(sc_reduce(&wide), {
            let mut one = [0u8; 32];
            one[0] = 1;
            one
        });

        wide[..32].copy_from_slice(&L);
        assert_eq!(sc_reduce(&wide), [0u8; 32]);

        let mut all_ones = [0xffu8; 64];
        let reduced = sc_reduce(&all_ones);
        assert!(sc_is_canonical(&reduced));
        all_ones[..32].copy_from_slice(&L);
        all_ones[32..].fill(0);
    }
}
