//! Floating-point helpers that `core` does not provide.
//!
//! `no_std` has no `libm`, so the engine carries the handful of elementary
//! functions its builtins need. Accuracy is aimed at script-visible results
//! (a few ulps for the trigonometric and exponential functions), and every
//! special case that JavaScript checks (`NaN`, `±Infinity`, negative zero)
//! is handled explicitly.

const LN2: f64 = core::f64::consts::LN_2;
const PI: f64 = core::f64::consts::PI;
const TWO_PI: f64 = 2.0 * core::f64::consts::PI;
const HALF_PI: f64 = core::f64::consts::FRAC_PI_2;
const QUARTER_PI: f64 = core::f64::consts::FRAC_PI_4;

pub fn abs(x: f64) -> f64 {
    f64::from_bits(x.to_bits() & 0x7fff_ffff_ffff_ffff)
}

pub fn trunc(x: f64) -> f64 {
    if x.is_nan() || x.is_infinite() || x == 0.0 {
        return x;
    }
    let bits = x.to_bits();
    let exponent = ((bits >> 52) & 0x7ff) as i32 - 1023;
    if exponent < 0 {
        return if x < 0.0 { -0.0 } else { 0.0 };
    }
    if exponent >= 52 {
        return x;
    }
    let mask = (1u64 << (52 - exponent)) - 1;
    f64::from_bits(bits & !mask)
}

pub fn floor(x: f64) -> f64 {
    if x.is_nan() || x.is_infinite() || x == 0.0 {
        return x;
    }
    let t = trunc(x);
    if t > x { t - 1.0 } else { t }
}

pub fn ceil(x: f64) -> f64 {
    if x.is_nan() || x.is_infinite() || x == 0.0 {
        return x;
    }
    let t = trunc(x);
    if t < x { t + 1.0 } else { t }
}

pub fn fract(x: f64) -> f64 {
    x - trunc(x)
}

pub fn rem_euclid(x: f64, y: f64) -> f64 {
    if y == 0.0 || x.is_nan() || y.is_nan() || x.is_infinite() {
        return f64::NAN;
    }
    let r = x % y;
    if r < 0.0 {
        r + abs(y)
    } else {
        r
    }
}

pub fn div_euclid(x: f64, y: f64) -> f64 {
    if y == 0.0 || x.is_nan() || y.is_nan() || x.is_infinite() {
        return f64::NAN;
    }
    let q = trunc(x / y);
    let r = x - q * y;
    if r < 0.0 {
        if y > 0.0 { q - 1.0 } else { q + 1.0 }
    } else {
        q
    }
}

pub fn clamp(x: f64, low: f64, high: f64) -> f64 {
    if x < low {
        low
    } else if x > high {
        high
    } else {
        x
    }
}

pub fn sqrt(x: f64) -> f64 {
    if x.is_nan() {
        return x;
    }
    if x < 0.0 {
        return f64::NAN;
    }
    if x == 0.0 || x.is_infinite() {
        return x;
    }
    // Initial estimate by halving the exponent, then Newton iterations.
    let bits = x.to_bits();
    let mut y = f64::from_bits((bits >> 1) + (1023u64 << 51));
    for _ in 0..8 {
        y = 0.5 * (y + x / y);
    }
    y
}

pub fn exp(x: f64) -> f64 {
    if x.is_nan() {
        return x;
    }
    if x > 709.782712893384 {
        return f64::INFINITY;
    }
    if x < -745.1332191019411 {
        return 0.0;
    }
    let k = floor(x / LN2 + 0.5);
    let r = x - k * LN2;
    let mut term = 1.0f64;
    let mut sum = 1.0f64;
    for n in 1..=20 {
        term *= r / n as f64;
        sum += term;
    }
    let scale = f64::from_bits(((k as i64 + 1023) as u64) << 52);
    sum * scale
}

pub fn ln(x: f64) -> f64 {
    if x.is_nan() || x < 0.0 {
        return f64::NAN;
    }
    if x == 0.0 {
        return f64::NEG_INFINITY;
    }
    if x.is_infinite() {
        return f64::INFINITY;
    }
    let bits = x.to_bits();
    let mut exponent = ((bits >> 52) & 0x7ff) as i64 - 1023;
    let mut mantissa = f64::from_bits((bits & 0x000f_ffff_ffff_ffff) | (1023u64 << 52));
    if mantissa > 1.4142135623730951 {
        mantissa *= 0.5;
        exponent += 1;
    }
    let y = (mantissa - 1.0) / (mantissa + 1.0);
    let y2 = y * y;
    let mut term = y;
    let mut sum = 0.0f64;
    for n in 0..16 {
        sum += term / (2 * n + 1) as f64;
        term *= y2;
    }
    2.0 * sum + exponent as f64 * LN2
}

pub fn log2(x: f64) -> f64 {
    ln(x) / LN2
}

pub fn log10(x: f64) -> f64 {
    ln(x) / core::f64::consts::LN_10
}

fn is_integer(x: f64) -> bool {
    x.is_finite() && trunc(x) == x
}

pub fn powf(base: f64, exponent: f64) -> f64 {
    if exponent == 0.0 {
        return 1.0;
    }
    if exponent == 1.0 {
        return base;
    }
    if base.is_nan() || exponent.is_nan() {
        return f64::NAN;
    }
    if base == 1.0 {
        return 1.0;
    }
    if is_integer(exponent) && abs(exponent) <= 4096.0 {
        let negative = exponent < 0.0;
        let mut count = abs(exponent) as u64;
        let mut result = 1.0f64;
        let mut factor = base;
        while count > 0 {
            if count & 1 == 1 {
                result *= factor;
            }
            factor *= factor;
            count >>= 1;
        }
        if negative { 1.0 / result } else { result }
    } else if base < 0.0 {
        f64::NAN
    } else if base == 0.0 {
        if exponent > 0.0 { 0.0 } else { f64::INFINITY }
    } else {
        exp(exponent * ln(base))
    }
}

fn reduce_angle(x: f64) -> f64 {
    let k = floor(x / TWO_PI + 0.5);
    x - k * TWO_PI
}

pub fn sin(x: f64) -> f64 {
    if !x.is_finite() {
        return f64::NAN;
    }
    let r = reduce_angle(x);
    let mut term = r;
    let mut sum = r;
    for n in 1..=12 {
        term *= -r * r / ((2 * n) as f64 * (2 * n + 1) as f64);
        sum += term;
    }
    sum
}

pub fn cos(x: f64) -> f64 {
    if !x.is_finite() {
        return f64::NAN;
    }
    let r = reduce_angle(x);
    let mut term = 1.0f64;
    let mut sum = 1.0f64;
    for n in 1..=12 {
        term *= -r * r / ((2 * n - 1) as f64 * (2 * n) as f64);
        sum += term;
    }
    sum
}

pub fn tan(x: f64) -> f64 {
    sin(x) / cos(x)
}

pub fn atan(x: f64) -> f64 {
    if x.is_nan() {
        return x;
    }
    if x.is_infinite() {
        return if x > 0.0 { HALF_PI } else { -HALF_PI };
    }
    let negative = x < 0.0;
    let a = abs(x);
    let result = if a > 1.0 {
        HALF_PI - atan(1.0 / a)
    } else if a > 0.41421356237309503 {
        QUARTER_PI + atan((a - 1.0) / (a + 1.0))
    } else {
        let z2 = a * a;
        let mut term = a;
        let mut sum = a;
        for n in 1..=18 {
            term *= -z2;
            sum += term / (2 * n + 1) as f64;
        }
        sum
    };
    if negative { -result } else { result }
}

pub fn asin(x: f64) -> f64 {
    if x.is_nan() || abs(x) > 1.0 {
        return f64::NAN;
    }
    if x == 1.0 {
        return HALF_PI;
    }
    if x == -1.0 {
        return -HALF_PI;
    }
    atan(x / sqrt(1.0 - x * x))
}

pub fn acos(x: f64) -> f64 {
    if x.is_nan() || abs(x) > 1.0 {
        return f64::NAN;
    }
    HALF_PI - asin(x)
}

pub fn atan2(y: f64, x: f64) -> f64 {
    if y.is_nan() || x.is_nan() {
        return f64::NAN;
    }
    if x > 0.0 {
        atan(y / x)
    } else if x < 0.0 {
        if y >= 0.0 {
            atan(y / x) + PI
        } else {
            atan(y / x) - PI
        }
    } else if y > 0.0 {
        HALF_PI
    } else if y < 0.0 {
        -HALF_PI
    } else {
        0.0
    }
}

pub fn cbrt(x: f64) -> f64 {
    if x.is_nan() || x == 0.0 || x.is_infinite() {
        return x;
    }
    let negative = x < 0.0;
    let a = abs(x);
    let mut y = exp(ln(a) / 3.0);
    for _ in 0..4 {
        y = (2.0 * y + a / (y * y)) / 3.0;
    }
    if negative { -y } else { y }
}

/// Trait mirroring the `std` float methods so the same call sites compile in
/// `no_std` builds.
pub trait F64Ext {
    fn abs(self) -> f64;
    fn trunc(self) -> f64;
    fn fract(self) -> f64;
    fn floor(self) -> f64;
    fn ceil(self) -> f64;
    fn sqrt(self) -> f64;
    fn cbrt(self) -> f64;
    fn sin(self) -> f64;
    fn cos(self) -> f64;
    fn tan(self) -> f64;
    fn asin(self) -> f64;
    fn acos(self) -> f64;
    fn atan(self) -> f64;
    fn atan2(self, other: f64) -> f64;
    fn ln(self) -> f64;
    fn log2(self) -> f64;
    fn log10(self) -> f64;
    fn exp(self) -> f64;
    fn powf(self, exponent: f64) -> f64;
    fn rem_euclid(self, other: f64) -> f64;
    fn div_euclid(self, other: f64) -> f64;
    fn clamp(self, low: f64, high: f64) -> f64;
}

impl F64Ext for f64 {
    fn abs(self) -> f64 {
        abs(self)
    }
    fn trunc(self) -> f64 {
        trunc(self)
    }
    fn fract(self) -> f64 {
        fract(self)
    }
    fn floor(self) -> f64 {
        floor(self)
    }
    fn ceil(self) -> f64 {
        ceil(self)
    }
    fn sqrt(self) -> f64 {
        sqrt(self)
    }
    fn cbrt(self) -> f64 {
        cbrt(self)
    }
    fn sin(self) -> f64 {
        sin(self)
    }
    fn cos(self) -> f64 {
        cos(self)
    }
    fn tan(self) -> f64 {
        tan(self)
    }
    fn asin(self) -> f64 {
        asin(self)
    }
    fn acos(self) -> f64 {
        acos(self)
    }
    fn atan(self) -> f64 {
        atan(self)
    }
    fn atan2(self, other: f64) -> f64 {
        atan2(self, other)
    }
    fn ln(self) -> f64 {
        ln(self)
    }
    fn log2(self) -> f64 {
        log2(self)
    }
    fn log10(self) -> f64 {
        log10(self)
    }
    fn exp(self) -> f64 {
        exp(self)
    }
    fn powf(self, exponent: f64) -> f64 {
        powf(self, exponent)
    }
    fn rem_euclid(self, other: f64) -> f64 {
        rem_euclid(self, other)
    }
    fn div_euclid(self, other: f64) -> f64 {
        div_euclid(self, other)
    }
    fn clamp(self, low: f64, high: f64) -> f64 {
        clamp(self, low, high)
    }
}
