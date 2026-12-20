//! Thin wrapper around the system `libmpdec`, the library CPython's `decimal`
//! module is built on.
//!
//! The calc mode's results must match Python's `Decimal` to the last digit, so
//! this calls the same C functions with the same context (`prec=28`,
//! `emax=999999`, `emin=-999999`, no traps, round-half-even) instead of using
//! Rust decimal crates, which use different defaults and formatting rules.
//!
//! Values are behind a pointer; `Decimal` owns it and frees it on drop. Errors
//! are reported the way Python does: an operation that raises a decimal
//! `ArithmeticError` returns `None`, and the caller turns that into a calc error
//! result.

use std::cmp::Ordering;
use std::ffi::{c_char, c_int, c_void, CString};

use crate::library;

/// `MPD_Invalid_operation`
const INVALID_OPERATION: u32 = 0x0000_0100;
/// Status flags that make Python raise an `ArithmeticError` (or a subclass).
const ERROR_FLAGS: u32 = 0x0000_0002 // Conversion_syntax
    | 0x0000_0004 // Division_by_zero
    | 0x0000_0008 // Division_impossible
    | 0x0000_0010 // Division_undefined
    | 0x0000_0020 // Fpu_error
    | 0x0000_0080 // Invalid_context
    | INVALID_OPERATION
    | 0x0000_0200 // Malloc_error
    | 0x0000_0400 // Not_implemented
    | 0x0000_0800; // Overflow

/// `MPD_ROUND_HALF_EVEN`
const ROUND_HALF_EVEN: c_int = 5;

#[repr(C)]
struct MpDecimalContext {
    prec: i64,
    emax: i64,
    emin: i64,
    traps: u32,
    status: u32,
    newtrap: u32,
    round: c_int,
    clamp: c_int,
    allcr: c_int,
}

/// Opaque `mpd_t`; the layout is never read directly.
#[repr(C)]
struct MpDecimal {
    _private: [u8; 0],
}

type MpDecimalPtr = *mut MpDecimal;

#[allow(clippy::type_complexity)]
struct Mpdecimal {
    mpd_new: unsafe extern "C" fn(*mut MpDecimalContext) -> MpDecimalPtr,
    mpd_del: unsafe extern "C" fn(MpDecimalPtr),
    mpd_qset_string_exact: unsafe extern "C" fn(MpDecimalPtr, *const c_char, *mut u32),
    mpd_qset_string:
        unsafe extern "C" fn(MpDecimalPtr, *const c_char, *const MpDecimalContext, *mut u32),
    mpd_to_sci: unsafe extern "C" fn(*const MpDecimal, c_int) -> *mut c_char,
    mpd_adjexp: unsafe extern "C" fn(*const MpDecimal) -> i64,
    mpd_isnan: unsafe extern "C" fn(*const MpDecimal) -> c_int,
    mpd_isinfinite: unsafe extern "C" fn(*const MpDecimal) -> c_int,
    mpd_isnegative: unsafe extern "C" fn(*const MpDecimal) -> c_int,
    mpd_iszero: unsafe extern "C" fn(*const MpDecimal) -> c_int,
    mpd_qcmp: unsafe extern "C" fn(*const MpDecimal, *const MpDecimal, *mut u32) -> c_int,
    mpd_qadd: unsafe extern "C" fn(
        MpDecimalPtr,
        *const MpDecimal,
        *const MpDecimal,
        *const MpDecimalContext,
        *mut u32,
    ),
    mpd_qsub: unsafe extern "C" fn(
        MpDecimalPtr,
        *const MpDecimal,
        *const MpDecimal,
        *const MpDecimalContext,
        *mut u32,
    ),
    mpd_qmul: unsafe extern "C" fn(
        MpDecimalPtr,
        *const MpDecimal,
        *const MpDecimal,
        *const MpDecimalContext,
        *mut u32,
    ),
    mpd_qdiv: unsafe extern "C" fn(
        MpDecimalPtr,
        *const MpDecimal,
        *const MpDecimal,
        *const MpDecimalContext,
        *mut u32,
    ),
    mpd_qrem: unsafe extern "C" fn(
        MpDecimalPtr,
        *const MpDecimal,
        *const MpDecimal,
        *const MpDecimalContext,
        *mut u32,
    ),
    mpd_qpow: unsafe extern "C" fn(
        MpDecimalPtr,
        *const MpDecimal,
        *const MpDecimal,
        *const MpDecimalContext,
        *mut u32,
    ),
    mpd_qminus:
        unsafe extern "C" fn(MpDecimalPtr, *const MpDecimal, *const MpDecimalContext, *mut u32),
    mpd_qplus:
        unsafe extern "C" fn(MpDecimalPtr, *const MpDecimal, *const MpDecimalContext, *mut u32),
    mpd_qquantize: unsafe extern "C" fn(
        MpDecimalPtr,
        *const MpDecimal,
        *const MpDecimal,
        *const MpDecimalContext,
        *mut u32,
    ),
    mpd_qreduce:
        unsafe extern "C" fn(MpDecimalPtr, *const MpDecimal, *const MpDecimalContext, *mut u32),
    mpd_qsqrt:
        unsafe extern "C" fn(MpDecimalPtr, *const MpDecimal, *const MpDecimalContext, *mut u32),
    mpd_qexp:
        unsafe extern "C" fn(MpDecimalPtr, *const MpDecimal, *const MpDecimalContext, *mut u32),
    mpd_qln:
        unsafe extern "C" fn(MpDecimalPtr, *const MpDecimal, *const MpDecimalContext, *mut u32),
    mpd_qlog10:
        unsafe extern "C" fn(MpDecimalPtr, *const MpDecimal, *const MpDecimalContext, *mut u32),
    /// `mpd_free` is a function *pointer* variable, not a function.
    mpd_free: unsafe extern "C" fn(*mut c_void),
}

const LIBRARY: &str = "libmpdec.so.4";

fn mpdecimal() -> Option<&'static Mpdecimal> {
    use std::sync::OnceLock;
    static INSTANCE: OnceLock<Option<Mpdecimal>> = OnceLock::new();
    INSTANCE
        .get_or_init(|| {
            library::library(LIBRARY)?;
            macro_rules! resolve {
                ($name:literal, $type:ty) => {
                    match unsafe { library::symbol::<$type>(LIBRARY, $name) } {
                        Some(symbol) => symbol,
                        None => return None,
                    }
                };
            }
            // `mpd_free` is declared as `extern void (*mpd_free)(void *)`, so the
            // symbol is a *variable* holding the function pointer: libloading
            // hands out the variable's address, and the pointer must be read
            // from there (dereferencing the address itself would jump into the
            // data section).
            let free_slot =
                match unsafe { library::library(LIBRARY)?.get::<*mut c_void>(b"mpd_free\0") } {
                    Ok(slot) => unsafe { *(*slot as *const *mut c_void) },
                    Err(_) => return None,
                };
            if free_slot.is_null() {
                return None;
            }
            Some(Mpdecimal {
                mpd_new: resolve!(
                    "mpd_new",
                    unsafe extern "C" fn(*mut MpDecimalContext) -> MpDecimalPtr
                ),
                mpd_del: resolve!("mpd_del", unsafe extern "C" fn(MpDecimalPtr)),
                mpd_qset_string_exact: resolve!(
                    "mpd_qset_string_exact",
                    unsafe extern "C" fn(MpDecimalPtr, *const c_char, *mut u32)
                ),
                mpd_qset_string: resolve!(
                    "mpd_qset_string",
                    unsafe extern "C" fn(
                        MpDecimalPtr,
                        *const c_char,
                        *const MpDecimalContext,
                        *mut u32,
                    )
                ),
                mpd_to_sci: resolve!(
                    "mpd_to_sci",
                    unsafe extern "C" fn(*const MpDecimal, c_int) -> *mut c_char
                ),
                mpd_adjexp: resolve!("mpd_adjexp", unsafe extern "C" fn(*const MpDecimal) -> i64),
                mpd_isnan: resolve!("mpd_isnan", unsafe extern "C" fn(*const MpDecimal) -> c_int),
                mpd_isinfinite: resolve!(
                    "mpd_isinfinite",
                    unsafe extern "C" fn(*const MpDecimal) -> c_int
                ),
                mpd_isnegative: resolve!(
                    "mpd_isnegative",
                    unsafe extern "C" fn(*const MpDecimal) -> c_int
                ),
                mpd_iszero: resolve!(
                    "mpd_iszero",
                    unsafe extern "C" fn(*const MpDecimal) -> c_int
                ),
                mpd_qcmp: resolve!(
                    "mpd_qcmp",
                    unsafe extern "C" fn(*const MpDecimal, *const MpDecimal, *mut u32) -> c_int
                ),
                mpd_qadd: resolve!(
                    "mpd_qadd",
                    unsafe extern "C" fn(
                        MpDecimalPtr,
                        *const MpDecimal,
                        *const MpDecimal,
                        *const MpDecimalContext,
                        *mut u32,
                    )
                ),
                mpd_qsub: resolve!(
                    "mpd_qsub",
                    unsafe extern "C" fn(
                        MpDecimalPtr,
                        *const MpDecimal,
                        *const MpDecimal,
                        *const MpDecimalContext,
                        *mut u32,
                    )
                ),
                mpd_qmul: resolve!(
                    "mpd_qmul",
                    unsafe extern "C" fn(
                        MpDecimalPtr,
                        *const MpDecimal,
                        *const MpDecimal,
                        *const MpDecimalContext,
                        *mut u32,
                    )
                ),
                mpd_qdiv: resolve!(
                    "mpd_qdiv",
                    unsafe extern "C" fn(
                        MpDecimalPtr,
                        *const MpDecimal,
                        *const MpDecimal,
                        *const MpDecimalContext,
                        *mut u32,
                    )
                ),
                mpd_qrem: resolve!(
                    "mpd_qrem",
                    unsafe extern "C" fn(
                        MpDecimalPtr,
                        *const MpDecimal,
                        *const MpDecimal,
                        *const MpDecimalContext,
                        *mut u32,
                    )
                ),
                mpd_qpow: resolve!(
                    "mpd_qpow",
                    unsafe extern "C" fn(
                        MpDecimalPtr,
                        *const MpDecimal,
                        *const MpDecimal,
                        *const MpDecimalContext,
                        *mut u32,
                    )
                ),
                mpd_qminus: resolve!(
                    "mpd_qminus",
                    unsafe extern "C" fn(
                        MpDecimalPtr,
                        *const MpDecimal,
                        *const MpDecimalContext,
                        *mut u32,
                    )
                ),
                mpd_qplus: resolve!(
                    "mpd_qplus",
                    unsafe extern "C" fn(
                        MpDecimalPtr,
                        *const MpDecimal,
                        *const MpDecimalContext,
                        *mut u32,
                    )
                ),
                mpd_qquantize: resolve!(
                    "mpd_qquantize",
                    unsafe extern "C" fn(
                        MpDecimalPtr,
                        *const MpDecimal,
                        *const MpDecimal,
                        *const MpDecimalContext,
                        *mut u32,
                    )
                ),
                mpd_qreduce: resolve!(
                    "mpd_qreduce",
                    unsafe extern "C" fn(
                        MpDecimalPtr,
                        *const MpDecimal,
                        *const MpDecimalContext,
                        *mut u32,
                    )
                ),
                mpd_qsqrt: resolve!(
                    "mpd_qsqrt",
                    unsafe extern "C" fn(
                        MpDecimalPtr,
                        *const MpDecimal,
                        *const MpDecimalContext,
                        *mut u32,
                    )
                ),
                mpd_qexp: resolve!(
                    "mpd_qexp",
                    unsafe extern "C" fn(
                        MpDecimalPtr,
                        *const MpDecimal,
                        *const MpDecimalContext,
                        *mut u32,
                    )
                ),
                mpd_qln: resolve!(
                    "mpd_qln",
                    unsafe extern "C" fn(
                        MpDecimalPtr,
                        *const MpDecimal,
                        *const MpDecimalContext,
                        *mut u32,
                    )
                ),
                mpd_qlog10: resolve!(
                    "mpd_qlog10",
                    unsafe extern "C" fn(
                        MpDecimalPtr,
                        *const MpDecimal,
                        *const MpDecimalContext,
                        *mut u32,
                    )
                ),
                mpd_free: unsafe {
                    std::mem::transmute::<*mut c_void, unsafe extern "C" fn(*mut c_void)>(free_slot)
                },
            })
        })
        .as_ref()
}

/// Whether libmpdec is available at all. The calc mode degrades to "not enabled"
/// without it, like a Python build without `_decimal`.
pub fn is_available() -> bool {
    mpdecimal().is_some()
}

fn context() -> MpDecimalContext {
    MpDecimalContext {
        prec: 28,
        emax: 999_999,
        emin: -999_999,
        traps: 0,
        status: 0,
        newtrap: 0,
        round: ROUND_HALF_EVEN,
        clamp: 0,
        allcr: 1,
    }
}

/// An owned `mpd_t` value.
pub struct Decimal {
    ptr: MpDecimalPtr,
}

impl Drop for Decimal {
    fn drop(&mut self) {
        if let Some(lib) = mpdecimal() {
            unsafe { (lib.mpd_del)(self.ptr) };
        }
    }
}

impl std::fmt::Debug for Decimal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.to_sci(1))
    }
}

fn c_string(text: &str) -> Option<CString> {
    CString::new(text).ok()
}

impl Decimal {
    /// Build from a decimal string, keeping every digit (`Decimal(str)`).
    pub fn from_str_exact(text: &str) -> Option<Self> {
        let lib = mpdecimal()?;
        let c_text = c_string(text)?;
        let mut status: u32 = 0;
        let ptr = unsafe { (lib.mpd_new)(&mut context()) };
        if ptr.is_null() {
            return None;
        }
        unsafe { (lib.mpd_qset_string_exact)(ptr, c_text.as_ptr(), &mut status) };
        if status & ERROR_FLAGS != 0 {
            unsafe { (lib.mpd_del)(ptr) };
            return None;
        }
        Some(Self { ptr })
    }

    /// Build from a decimal string, rounding to context precision (`Decimal(str)`
    /// for values longer than 28 digits is impossible in practice, but this is
    /// also what the operations use).
    pub fn from_str(text: &str) -> Option<Self> {
        let lib = mpdecimal()?;
        let c_text = c_string(text)?;
        let ctx = context();
        let mut status: u32 = 0;
        let ptr = unsafe { (lib.mpd_new)(&mut context()) };
        if ptr.is_null() {
            return None;
        }
        unsafe { (lib.mpd_qset_string)(ptr, c_text.as_ptr(), &ctx, &mut status) };
        if status & ERROR_FLAGS != 0 {
            unsafe { (lib.mpd_del)(ptr) };
            return None;
        }
        Some(Self { ptr })
    }

    /// `Decimal(float)` — the exact binary expansion, not the shortest repr.
    pub fn from_f64(value: f64) -> Option<Self> {
        Self::from_str_exact(&decimal_string_from_f64(value)?)
    }

    /// `str(Decimal)`; `fmt = 1` for Python's `str`, `0` for `format(x, "n")`.
    pub fn to_sci(&self, fmt: c_int) -> String {
        let Some(lib) = mpdecimal() else {
            return "NaN".to_string();
        };
        let raw = unsafe { (lib.mpd_to_sci)(self.ptr, fmt) };
        if raw.is_null() {
            return "NaN".to_string();
        }
        let text = unsafe { std::ffi::CStr::from_ptr(raw) }
            .to_string_lossy()
            .into_owned();
        unsafe { (lib.mpd_free)(raw as *mut c_void) };
        text
    }

    /// `Decimal.adjusted()`; Python answers 0 for NaN and Infinity.
    pub fn adjusted(&self) -> i64 {
        if self.is_nan() || self.is_infinite() {
            return 0;
        }
        match mpdecimal() {
            Some(lib) => unsafe { (lib.mpd_adjexp)(self.ptr) },
            None => 0,
        }
    }

    pub fn is_nan(&self) -> bool {
        mpdecimal().is_some_and(|lib| unsafe { (lib.mpd_isnan)(self.ptr) != 0 })
    }

    pub fn is_infinite(&self) -> bool {
        mpdecimal().is_some_and(|lib| unsafe { (lib.mpd_isinfinite)(self.ptr) != 0 })
    }

    pub fn is_negative(&self) -> bool {
        mpdecimal().is_some_and(|lib| unsafe { (lib.mpd_isnegative)(self.ptr) != 0 })
    }

    pub fn is_zero(&self) -> bool {
        mpdecimal().is_some_and(|lib| unsafe { (lib.mpd_iszero)(self.ptr) != 0 })
    }

    /// Total ordering, or `None` when either side is NaN (`==` is false for NaN).
    pub fn cmp(&self, other: &Self) -> Option<Ordering> {
        let lib = mpdecimal()?;
        if self.is_nan() || other.is_nan() {
            return None;
        }
        let mut status: u32 = 0;
        let result = unsafe { (lib.mpd_qcmp)(self.ptr, other.ptr, &mut status) };
        if status & ERROR_FLAGS != 0 {
            return None;
        }
        Some(result.cmp(&0))
    }

    pub fn equals(&self, other: &Self) -> bool {
        self.cmp(other) == Some(Ordering::Equal)
    }

    fn unary(
        &self,
        op: unsafe extern "C" fn(MpDecimalPtr, *const MpDecimal, *const MpDecimalContext, *mut u32),
    ) -> Option<Self> {
        let lib = mpdecimal()?;
        let ctx = context();
        let mut status: u32 = 0;
        let ptr = unsafe { (lib.mpd_new)(&mut context()) };
        if ptr.is_null() {
            return None;
        }
        unsafe { op(ptr, self.ptr, &ctx, &mut status) };
        finish(ptr, status)
    }

    fn binary(
        &self,
        other: &Self,
        op: unsafe extern "C" fn(
            MpDecimalPtr,
            *const MpDecimal,
            *const MpDecimal,
            *const MpDecimalContext,
            *mut u32,
        ),
    ) -> Option<Self> {
        let lib = mpdecimal()?;
        let ctx = context();
        let mut status: u32 = 0;
        let ptr = unsafe { (lib.mpd_new)(&mut context()) };
        if ptr.is_null() {
            return None;
        }
        unsafe { op(ptr, self.ptr, other.ptr, &ctx, &mut status) };
        finish(ptr, status)
    }

    pub fn add(&self, other: &Self) -> Option<Self> {
        let lib = mpdecimal()?;
        self.binary(other, lib.mpd_qadd)
    }

    pub fn sub(&self, other: &Self) -> Option<Self> {
        let lib = mpdecimal()?;
        self.binary(other, lib.mpd_qsub)
    }

    pub fn mul(&self, other: &Self) -> Option<Self> {
        let lib = mpdecimal()?;
        self.binary(other, lib.mpd_qmul)
    }

    pub fn div(&self, other: &Self) -> Option<Self> {
        let lib = mpdecimal()?;
        self.binary(other, lib.mpd_qdiv)
    }

    pub fn rem(&self, other: &Self) -> Option<Self> {
        let lib = mpdecimal()?;
        self.binary(other, lib.mpd_qrem)
    }

    pub fn pow(&self, other: &Self) -> Option<Self> {
        let lib = mpdecimal()?;
        self.binary(other, lib.mpd_qpow)
    }

    pub fn neg(&self) -> Option<Self> {
        let lib = mpdecimal()?;
        self.unary(lib.mpd_qminus)
    }

    pub fn plus(&self) -> Option<Self> {
        let lib = mpdecimal()?;
        self.unary(lib.mpd_qplus)
    }

    pub fn sqrt(&self) -> Option<Self> {
        let lib = mpdecimal()?;
        self.unary(lib.mpd_qsqrt)
    }

    pub fn exp(&self) -> Option<Self> {
        let lib = mpdecimal()?;
        self.unary(lib.mpd_qexp)
    }

    pub fn ln(&self) -> Option<Self> {
        let lib = mpdecimal()?;
        self.unary(lib.mpd_qln)
    }

    pub fn log10(&self) -> Option<Self> {
        let lib = mpdecimal()?;
        self.unary(lib.mpd_qlog10)
    }

    /// `quantize(1e-15)`, or `None` for the `InvalidOperation` Python suppresses.
    pub fn quantize(&self, exponent: &Self) -> Option<Self> {
        let lib = mpdecimal()?;
        let ctx = context();
        let mut status: u32 = 0;
        let ptr = unsafe { (lib.mpd_new)(&mut context()) };
        if ptr.is_null() {
            return None;
        }
        unsafe { (lib.mpd_qquantize)(ptr, self.ptr, exponent.ptr, &ctx, &mut status) };
        if status & ERROR_FLAGS != 0 {
            unsafe { (lib.mpd_del)(ptr) };
            return None;
        }
        Some(Self { ptr })
    }

    /// `float(self)`: correctly rounded, like CPython's conversion.
    ///
    /// The scientific form carries the exact digits, and Rust's parser is
    /// correctly rounded (including subnormals and overflow to infinity), so
    /// round-tripping through it gives the same double CPython produces.
    pub fn to_f64(&self) -> Option<f64> {
        if self.is_nan() {
            return Some(f64::NAN);
        }
        if self.is_infinite() {
            return Some(if self.is_negative() {
                f64::NEG_INFINITY
            } else {
                f64::INFINITY
            });
        }
        let text = self.to_sci(1);
        text.parse::<f64>().ok()
    }

    /// `normalize()`, which also rounds to context precision.
    pub fn normalize(&self) -> Option<Self> {
        let lib = mpdecimal()?;
        self.unary(lib.mpd_qreduce)
    }

    /// `int(self)` as decimal digits, truncating toward zero. `None` for NaN and
    /// Infinity, which Python rejects with `ValueError`/`OverflowError`.
    pub fn int_string(&self) -> Option<String> {
        if self.is_nan() || self.is_infinite() {
            return None;
        }
        // Reconstructing from the scientific form keeps digits beyond the context
        // precision, which `mpd_qtrunc` would round away.
        let text = self.to_sci(1);
        let (negative, text) = match text.strip_prefix('-') {
            Some(rest) => (true, rest.to_string()),
            None => (false, text),
        };
        let (mantissa, exponent) = match text.split_once('E') {
            Some((mantissa, exponent)) => (mantissa.to_string(), exponent.parse::<i64>().ok()?),
            None => (text, 0),
        };
        let (integer_part, fraction_part) = match mantissa.split_once('.') {
            Some((integer, fraction)) => (integer.to_string(), fraction.to_string()),
            None => (mantissa, String::new()),
        };
        let mut digits: Vec<u8> = integer_part
            .bytes()
            .chain(fraction_part.bytes())
            .map(|byte| byte - b'0')
            .collect();
        let scale = exponent - fraction_part.len() as i64;
        if scale >= 0 {
            digits.extend(std::iter::repeat_n(0, scale as usize));
        } else {
            let drop = (-scale) as usize;
            if drop >= digits.len() {
                digits.clear();
            } else {
                digits.truncate(digits.len() - drop);
            }
        }
        let first = digits.iter().position(|digit| *digit != 0);
        let digits = match first {
            Some(index) => &digits[index..],
            None => return Some("0".to_string()),
        };
        let mut output = String::with_capacity(digits.len() + 1);
        if negative {
            output.push('-');
        }
        output.extend(digits.iter().map(|digit| (b'0' + digit) as char));
        Some(output)
    }
}

fn finish(ptr: MpDecimalPtr, status: u32) -> Option<Decimal> {
    let lib = mpdecimal()?;
    if status & ERROR_FLAGS != 0 {
        unsafe { (lib.mpd_del)(ptr) };
        return None;
    }
    Some(Decimal { ptr })
}

/// `Decimal(float)`: the exact value of the binary float as a decimal string.
///
/// A double is `m * 2^e`; for negative `e` that is `m * 5^-e * 10^e`, so the
/// digits are `m * 5^-e` with a decimal exponent. Both cases are built with a
/// small base-1e9 big integer.
fn decimal_string_from_f64(value: f64) -> Option<String> {
    if value.is_nan() {
        return Some("NaN".to_string());
    }
    if value.is_infinite() {
        return Some(if value.is_sign_negative() {
            "-Infinity".to_string()
        } else {
            "Infinity".to_string()
        });
    }
    let bits = value.to_bits();
    let negative = bits >> 63 == 1;
    let exponent_bits = ((bits >> 52) & 0x7ff) as i32;
    let mantissa = bits & ((1u64 << 52) - 1);
    let (mut mantissa, mut exponent) = if exponent_bits == 0 {
        (mantissa, -1074i32)
    } else {
        (mantissa | (1u64 << 52), exponent_bits - 1075)
    };
    if mantissa == 0 {
        return Some(if negative {
            "-0".to_string()
        } else {
            "0".to_string()
        });
    }
    // `Decimal(float)` carries the shortest exact expansion: trailing zeros are
    // not part of it, so fold the mantissa's factors of two back into the
    // exponent (`m * 2^e == (m/2) * 2^(e+1)`).
    while mantissa & 1 == 0 {
        mantissa >>= 1;
        exponent += 1;
    }
    let mut digits = BigDigits::from_u64(mantissa);
    let decimals;
    if exponent >= 0 {
        digits.multiply_pow2(exponent as u32);
        decimals = 0;
    } else {
        digits.multiply_pow5((-exponent) as u32);
        decimals = (-exponent) as u32;
    }
    let text = digits.to_string();
    let body = if decimals == 0 {
        text
    } else {
        format!("{text}E-{decimals}")
    };
    Some(if negative { format!("-{body}") } else { body })
}

/// Little-endian base-1e9 unsigned integer, enough for the powers of two and
/// five in a double's exact expansion.
struct BigDigits {
    limbs: Vec<u64>,
}

impl BigDigits {
    fn from_u64(value: u64) -> Self {
        let mut limbs = Vec::new();
        let mut value = value;
        while value > 0 {
            limbs.push(value % 1_000_000_000);
            value /= 1_000_000_000;
        }
        if limbs.is_empty() {
            limbs.push(0);
        }
        Self { limbs }
    }

    fn multiply_small(&mut self, factor: u64) {
        let mut carry = 0u64;
        for limb in &mut self.limbs {
            let product = *limb * factor + carry;
            *limb = product % 1_000_000_000;
            carry = product / 1_000_000_000;
        }
        while carry > 0 {
            self.limbs.push(carry % 1_000_000_000);
            carry /= 1_000_000_000;
        }
    }

    fn multiply_pow2(&mut self, exponent: u32) {
        for _ in 0..exponent {
            self.multiply_small(2);
        }
    }

    fn multiply_pow5(&mut self, exponent: u32) {
        for _ in 0..exponent {
            self.multiply_small(5);
        }
    }

    fn to_string(&self) -> String {
        let mut output = self.limbs.last().map(u64::to_string).unwrap_or_default();
        for limb in self.limbs.iter().rev().skip(1) {
            output.push_str(&format!("{limb:09}"));
        }
        output
    }
}

/// `Decimal("1e-15")`, the scale calc rounds its results to.
pub fn quantize_exponent() -> Option<Decimal> {
    Decimal::from_str_exact("1e-15")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exact_float_expansion_matches_python() {
        let value = Decimal::from_f64(3.141592653589793).unwrap();
        assert_eq!(
            value.to_sci(1),
            "3.141592653589793115997963468544185161590576171875"
        );
        let value = Decimal::from_f64(0.1).unwrap();
        assert_eq!(
            value.to_sci(1),
            "0.1000000000000000055511151231257827021181583404541015625"
        );
        let value = Decimal::from_f64(120.0).unwrap();
        assert_eq!(value.to_sci(1), "120");
        let value = Decimal::from_f64(-0.0).unwrap();
        assert_eq!(value.to_sci(1), "-0");
        let value = Decimal::from_f64(f64::INFINITY).unwrap();
        assert_eq!(value.to_sci(1), "Infinity");
        let value = Decimal::from_f64(f64::NAN).unwrap();
        assert_eq!(value.to_sci(1), "NaN");
    }

    #[test]
    fn context_arithmetic_matches_python_examples() {
        if !is_available() {
            return;
        }
        let eleven = Decimal::from_str_exact("110").unwrap();
        let three = Decimal::from_str_exact("3").unwrap();
        let result = eleven.div(&three).unwrap();
        assert_eq!(result.to_sci(0), "36.66666666666666666666666667");
        let rounded = result.quantize(&quantize_exponent().unwrap()).unwrap();
        assert_eq!(rounded.to_sci(1), "36.666666666666667");
        assert_eq!(rounded.to_sci(0), "36.666666666666667");

        let one_tenth = Decimal::from_str_exact("0.1").unwrap();
        let sum = one_tenth
            .add(&Decimal::from_str_exact("0.2").unwrap())
            .unwrap();
        assert_eq!(sum.to_sci(1), "0.3");

        let huge = Decimal::from_str_exact("1000000000000000000000000000000").unwrap();
        assert_eq!(
            huge.int_string().unwrap(),
            "1000000000000000000000000000000"
        );
        assert_eq!(Decimal::from_str_exact("1E-7").unwrap().to_sci(0), "1e-7");
        assert_eq!(Decimal::from_str_exact("1E-7").unwrap().to_sci(1), "1E-7");
        assert_eq!(
            Decimal::from_str_exact("0.00001").unwrap().to_sci(0),
            "0.00001"
        );
        assert_eq!(
            Decimal::from_str_exact("-0").unwrap().int_string().unwrap(),
            "0"
        );
    }

    #[test]
    fn invalid_operations_return_none() {
        if !is_available() {
            return;
        }
        let zero = Decimal::from_str_exact("0").unwrap();
        let one = Decimal::from_str_exact("1").unwrap();
        let minus_one = Decimal::from_str_exact("-1").unwrap();
        assert!(one.div(&zero).is_none());
        assert!(one.rem(&zero).is_none());
        assert!(zero.pow(&zero).is_none());
        assert!(minus_one.sqrt().is_none());
        assert!(minus_one.ln().is_none());
        assert!(Decimal::from_str_exact("1E+1000")
            .unwrap()
            .quantize(&quantize_exponent().unwrap())
            .is_none());
        assert!(Decimal::from_str_exact("Infinity")
            .unwrap()
            .int_string()
            .is_none());
        assert!(Decimal::from_str_exact("NaN")
            .unwrap()
            .int_string()
            .is_none());
    }

    #[test]
    fn quantize_succeeds_after_rounding() {
        if !is_available() {
            return;
        }
        let value = Decimal::from_str_exact("99.99999999999999999999999996").unwrap();
        let rounded = value.quantize(&quantize_exponent().unwrap()).unwrap();
        assert_eq!(rounded.to_sci(1), "100.000000000000000");
        assert_eq!(rounded.int_string().unwrap(), "100");
    }
}
