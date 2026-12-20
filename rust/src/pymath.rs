//! Python's `math` module, for the functions the calc mode exposes.
//!
//! The calc mode feeds `Decimal` values into `math.*` and wraps the float
//! result in `Decimal`, so byte-identical results matter. Three things differ
//! from calling libm directly:
//!
//! * The error rules are CPython's (`math_1` / `math_1a`), not the raw `errno`
//!   values: a NaN result for a non-NaN input is a domain error, an infinite
//!   result for a finite input is an overflow error, and `ERANGE` is ignored
//!   when the result is smaller than 1.5 in absolute value.
//! * `math.gamma` and `math.lgamma` are CPython's own Lanczos implementations,
//!   which are not bit-identical to glibc's `tgamma`/`lgamma`.
//! * libm is called through `dlsym` so `errno` reflects the real function, the
//!   same way CPython sees it.

use std::ffi::c_int;

use crate::library;

const LIBM: &str = "libm.so.6";
/// `EDOM`
const EDOM: c_int = 33;
/// `ERANGE`
const ERANGE: c_int = 34;

/// The two exceptions the calc mode catches: `ValueError` and `OverflowError`
/// (`ArithmeticError`). Both end up as the "Invalid expression" result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MathError {
    Domain,
    Overflow,
}

type UnaryFn = unsafe extern "C" fn(f64) -> f64;
type BinaryFn = unsafe extern "C" fn(f64, f64) -> f64;

struct Libm {
    sin: UnaryFn,
    cos: UnaryFn,
    tan: UnaryFn,
    asin: UnaryFn,
    acos: UnaryFn,
    atan: UnaryFn,
    sinh: UnaryFn,
    cosh: UnaryFn,
    tanh: UnaryFn,
    asinh: UnaryFn,
    acosh: UnaryFn,
    atanh: UnaryFn,
    erf: UnaryFn,
    erfc: UnaryFn,
    exp: UnaryFn,
    log: UnaryFn,
    pow: BinaryFn,
}

fn libm() -> Option<&'static Libm> {
    use std::sync::OnceLock;
    static INSTANCE: OnceLock<Option<Libm>> = OnceLock::new();
    INSTANCE
        .get_or_init(|| {
            library::library(LIBM)?;
            macro_rules! resolve {
                ($name:literal, $type:ty) => {
                    match unsafe { library::symbol::<$type>(LIBM, $name) } {
                        Some(symbol) => symbol,
                        None => return None,
                    }
                };
            }
            Some(Libm {
                sin: resolve!("sin", UnaryFn),
                cos: resolve!("cos", UnaryFn),
                tan: resolve!("tan", UnaryFn),
                asin: resolve!("asin", UnaryFn),
                acos: resolve!("acos", UnaryFn),
                atan: resolve!("atan", UnaryFn),
                sinh: resolve!("sinh", UnaryFn),
                cosh: resolve!("cosh", UnaryFn),
                tanh: resolve!("tanh", UnaryFn),
                asinh: resolve!("asinh", UnaryFn),
                acosh: resolve!("acosh", UnaryFn),
                atanh: resolve!("atanh", UnaryFn),
                erf: resolve!("erf", UnaryFn),
                erfc: resolve!("erfc", UnaryFn),
                exp: resolve!("exp", UnaryFn),
                log: resolve!("log", UnaryFn),
                pow: resolve!("pow", BinaryFn),
            })
        })
        .as_ref()
}

fn errno() -> *mut c_int {
    unsafe { libc::__errno_location() }
}

/// Run `call` with `errno` cleared, the way `math_1` and `math_1a` do.
fn clear_errno() {
    unsafe { *errno() = 0 };
}

fn current_errno() -> c_int {
    unsafe { *errno() }
}

/// `is_error`: `EDOM` is a domain error, `ERANGE` is ignored for tiny results
/// (underflow) and becomes an overflow error otherwise.
fn errno_error(result: f64) -> Option<MathError> {
    match current_errno() {
        EDOM => Some(MathError::Domain),
        ERANGE => {
            if result.abs() < 1.5 {
                None
            } else {
                Some(MathError::Overflow)
            }
        }
        _ => Some(MathError::Domain),
    }
}

/// CPython's `math_1`: pre-checks NaN and infinite results, then falls back to
/// `errno`.
fn math_1(x: f64, can_overflow: bool, func: UnaryFn) -> Result<f64, MathError> {
    clear_errno();
    let result = unsafe { func(x) };
    if result.is_nan() && !x.is_nan() {
        return Err(MathError::Domain);
    }
    if result.is_infinite() && x.is_finite() {
        return Err(if can_overflow {
            MathError::Overflow
        } else {
            MathError::Domain
        });
    }
    if result.is_finite() && current_errno() != 0 {
        if let Some(error) = errno_error(result) {
            return Err(error);
        }
    }
    Ok(result)
}

/// The outcome of one of CPython's in-module implementations, which set the
/// error flag themselves instead of relying on `errno`.
struct Flagged {
    result: f64,
    error: Option<c_int>,
}

fn math_1a(outcome: Flagged) -> Result<f64, MathError> {
    match outcome.error {
        None => Ok(outcome.result),
        Some(EDOM) => Err(MathError::Domain),
        Some(ERANGE) => {
            if outcome.result.abs() < 1.5 {
                Ok(outcome.result)
            } else {
                Err(MathError::Overflow)
            }
        }
        Some(_) => Err(MathError::Domain),
    }
}

/// `math.<name>(x)`; `None` for names the calc mode does not expose.
pub fn call(name: &str, x: f64) -> Option<Result<f64, MathError>> {
    let lib = libm()?;
    let outcome = match name {
        // Functions that reject non-finite input. Their libm result is NaN for
        // infinities, which `math_1` reports as a domain error.
        "sin" => math_1(x, false, lib.sin),
        "cos" => math_1(x, false, lib.cos),
        "tan" => math_1(x, false, lib.tan),
        "asin" => math_1(x, false, lib.asin),
        "acos" => math_1(x, false, lib.acos),
        "atan" => math_1(x, false, lib.atan),
        "acosh" => math_1(x, false, lib.acosh),
        "atanh" => math_1(x, false, lib.atanh),
        "sinh" => math_1(x, true, lib.sinh),
        "cosh" => math_1(x, true, lib.cosh),
        "tanh" => math_1(x, false, lib.tanh),
        "asinh" => math_1(x, false, lib.asinh),
        // `FUNC1A`: no result pre-checks, only `errno`.
        "erf" => {
            clear_errno();
            math_1a(Flagged {
                result: unsafe { (lib.erf)(x) },
                error: (current_errno() != 0).then(current_errno),
            })
        }
        "erfc" => {
            clear_errno();
            math_1a(Flagged {
                result: unsafe { (lib.erfc)(x) },
                error: (current_errno() != 0).then(current_errno),
            })
        }
        "gamma" => math_1a(tgamma(lib, x)),
        "lgamma" => math_1a(lgamma(lib, x)),
        _ => return None,
    };
    Some(outcome)
}

/// `m_sinpi`: `sin(pi*x)`, accurate for arguments near integers.
fn sinpi(lib: &Libm, x: f64) -> f64 {
    let y = x.abs() % 2.0;
    let n = (2.0 * y).round() as i32;
    let result = match n {
        0 => unsafe { (lib.sin)(PI * y) },
        1 => unsafe { (lib.cos)(PI * (y - 0.5)) },
        2 => unsafe { (lib.sin)(PI * (1.0 - y)) },
        3 => -unsafe { (lib.cos)(PI * (y - 1.5)) },
        _ => unsafe { (lib.sin)(PI * (y - 2.0)) },
    };
    1.0f64.copysign(x) * result
}

const PI: f64 = std::f64::consts::PI;
/// CPython's `logpi`.
const LOGPI: f64 = 1.144729885849400174143427351353058711647;

const LANCZOS_N: usize = 13;
const LANCZOS_G: f64 = 6.024680040776729583740234375;
const LANCZOS_G_MINUS_HALF: f64 = 5.524680040776729583740234375;

const LANCZOS_NUM_COEFFS: [f64; LANCZOS_N] = [
    23531376880.410759688572007674451636754734846804940,
    42919803642.649098768957899047001988850926355848959,
    35711959237.355668049440185451547166705960488635843,
    17921034426.03720969991975575445893111267140326539,
    6039542586.35202800506429164430729792106993884207,
    1439720407.3117216736632230727949123939715485786772,
    248874557.862054156511460386413229423216321251278,
    31426415.58540019438061423162831820536287468498764,
    2876370.628935372441225409051620849613599114537877,
    186056.265395223495040294989716045699282207842363,
    8071.6720023658162106380029022722506138218516325,
    210.824277751579345872509733920713362711669695803,
    2.50662827463100027016490817713383733862643107934,
];

const LANCZOS_DEN_COEFFS: [f64; LANCZOS_N] = [
    0.0,
    39916800.0,
    120543840.0,
    150917976.0,
    105258076.0,
    45995730.0,
    13339535.0,
    2637558.0,
    357423.0,
    32670.0,
    1925.0,
    66.0,
    1.0,
];

/// Gamma for the small positive integers 1..=23.
const GAMMA_INTEGRAL: [f64; 23] = [
    1.0,
    1.0,
    2.0,
    6.0,
    24.0,
    120.0,
    720.0,
    5040.0,
    40320.0,
    362880.0,
    3628800.0,
    39916800.0,
    479001600.0,
    6227020800.0,
    87178291200.0,
    1307674368000.0,
    20922789888000.0,
    355687428096000.0,
    6402373705728000.0,
    121645100408832000.0,
    2432902008176640000.0,
    51090942171709440000.0,
    1124000727777607680000.0,
];

fn lanczos_sum(x: f64) -> f64 {
    let mut num = 0.0;
    let mut den = 0.0;
    if x < 5.0 {
        let mut index = LANCZOS_N;
        while index > 0 {
            index -= 1;
            num = num * x + LANCZOS_NUM_COEFFS[index];
            den = den * x + LANCZOS_DEN_COEFFS[index];
        }
    } else {
        for index in 0..LANCZOS_N {
            num = num / x + LANCZOS_NUM_COEFFS[index];
            den = den / x + LANCZOS_DEN_COEFFS[index];
        }
    }
    num / den
}

/// CPython's `m_tgamma`.
fn tgamma(lib: &Libm, x: f64) -> Flagged {
    let domain = Flagged {
        result: f64::NAN,
        error: Some(EDOM),
    };
    if !x.is_finite() {
        if x.is_nan() || x > 0.0 {
            return Flagged {
                result: x,
                error: None,
            };
        }
        return domain;
    }
    if x == 0.0 {
        return Flagged {
            result: f64::INFINITY.copysign(x),
            error: Some(EDOM),
        };
    }
    if x == x.floor() {
        if x < 0.0 {
            return domain;
        }
        if x <= GAMMA_INTEGRAL.len() as f64 {
            return Flagged {
                result: GAMMA_INTEGRAL[x as usize - 1],
                error: None,
            };
        }
    }
    let absx = x.abs();
    if absx < 1e-20 {
        return Flagged {
            result: 1.0 / x,
            error: Some(ERANGE),
        };
    }
    if absx > 200.0 {
        return if x < 0.0 {
            Flagged {
                result: 0.0 / sinpi(lib, x),
                error: None,
            }
        } else {
            Flagged {
                result: f64::INFINITY,
                error: Some(ERANGE),
            }
        };
    }
    let y = absx + LANCZOS_G_MINUS_HALF;
    let z = if absx > LANCZOS_G_MINUS_HALF {
        let q = y - absx;
        q - LANCZOS_G_MINUS_HALF
    } else {
        let q = y - LANCZOS_G_MINUS_HALF;
        q - absx
    };
    let z = z * LANCZOS_G / y;
    let exp_y = unsafe { (lib.exp)(y) };
    let r = if x < 0.0 {
        let mut r = -PI / sinpi(lib, absx) / absx * exp_y / lanczos_sum(absx);
        r -= z * r;
        if absx < 140.0 {
            r /= unsafe { (lib.pow)(y, absx - 0.5) };
        } else {
            let sqrtpow = unsafe { (lib.pow)(y, absx / 2.0 - 0.25) };
            r /= sqrtpow;
            r /= sqrtpow;
        }
        r
    } else {
        let mut r = lanczos_sum(absx) / exp_y;
        r += z * r;
        if absx < 140.0 {
            r *= unsafe { (lib.pow)(y, absx - 0.5) };
        } else {
            let sqrtpow = unsafe { (lib.pow)(y, absx / 2.0 - 0.25) };
            r *= sqrtpow;
            r *= sqrtpow;
        }
        r
    };
    Flagged {
        result: r,
        error: r.is_infinite().then_some(ERANGE),
    }
}

/// CPython's `m_lgamma`: natural log of the absolute value of gamma.
fn lgamma(lib: &Libm, x: f64) -> Flagged {
    if !x.is_finite() {
        return if x.is_nan() {
            Flagged {
                result: x,
                error: None,
            }
        } else {
            Flagged {
                result: f64::INFINITY,
                error: None,
            }
        };
    }
    if x == x.floor() && x <= 2.0 {
        return if x <= 0.0 {
            Flagged {
                result: f64::INFINITY,
                error: Some(EDOM),
            }
        } else {
            Flagged {
                result: 0.0,
                error: None,
            }
        };
    }
    let absx = x.abs();
    if absx < 1e-20 {
        return Flagged {
            result: -unsafe { (lib.log)(absx) },
            error: None,
        };
    }
    let mut r = unsafe { (lib.log)(lanczos_sum(absx)) } - LANCZOS_G;
    r += (absx - 0.5) * (unsafe { (lib.log)(absx + LANCZOS_G - 0.5) } - 1.0);
    if x < 0.0 {
        r = LOGPI - unsafe { (lib.log)(sinpi(lib, absx).abs()) } - unsafe { (lib.log)(absx) } - r;
    }
    Flagged {
        result: r,
        error: r.is_infinite().then_some(ERANGE),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call_ok(name: &str, x: f64) -> f64 {
        call(name, x).unwrap().unwrap()
    }

    fn bits(value: f64) -> u64 {
        value.to_bits()
    }

    #[test]
    fn matches_cpython_on_libm_functions() {
        // Values covering the domain boundaries and the `errno` paths.
        let samples = [
            0.0, -0.0, 0.5, 1.0, 2.0, 3.5, -0.5, -1.5, 10.0, 100.0, 0.1, 1e-16, 1e-17, 171.5,
            171.62, -170.5, 709.78, 0.9999999, -0.9999999, 26.5, 27.0, 30.0,
        ];
        let cases: &[(&str, f64, Option<MathError>)] = &[
            ("sin", 0.5, None),
            ("cos", 3.5, None),
            ("tan", -1.5, None),
            ("atan", 709.78, None),
            ("tanh", 100.0, None),
            ("asinh", -170.5, None),
            ("erf", 0.5, None),
            ("erfc", 26.5, None),
            ("erfc", 27.0, None),
            ("erfc", 30.0, None),
            ("asin", 0.5, None),
            ("acos", -0.5, None),
            ("atanh", 0.5, None),
            ("sinh", 0.0, None),
            ("cosh", 0.5, None),
            ("acosh", 2.0, None),
            ("asin", 2.0, Some(MathError::Domain)),
            ("acos", -2.0, Some(MathError::Domain)),
            ("acosh", 0.5, Some(MathError::Domain)),
            ("atanh", 1.0, Some(MathError::Domain)),
            ("atanh", -1.0, Some(MathError::Domain)),
            ("atanh", 2.0, Some(MathError::Domain)),
            ("sinh", 1e300, Some(MathError::Overflow)),
            ("cosh", 1e300, Some(MathError::Overflow)),
            ("sin", f64::INFINITY, Some(MathError::Domain)),
            ("cos", f64::INFINITY, Some(MathError::Domain)),
            ("erf", f64::INFINITY, None),
            ("erfc", f64::INFINITY, None),
        ];
        for (name, x, expected) in cases {
            let outcome = call(name, *x).unwrap();
            assert_eq!(
                outcome.as_ref().err().copied(),
                *expected,
                "{name}({x}) should be {expected:?}, got {outcome:?}"
            );
        }
        // Spot-check exact bits against values produced by CPython.
        assert_eq!(bits(call_ok("tanh", 100.0)), bits(1.0));
        assert_eq!(bits(call_ok("erf", 0.5)), bits(0.5204998778130465));
        assert_eq!(bits(call_ok("erfc", 26.5)), bits(2.2109076642637343e-307));
        assert_eq!(bits(call_ok("asin", 0.5)), bits(0.5235987755982989));
        let _ = samples;
    }

    #[test]
    fn gamma_matches_cpython() {
        let cases: &[(f64, Option<f64>, Option<MathError>)] = &[
            (0.5, Some(1.7724538509055159), None),
            (3.5, Some(3.323350970447842), None),
            (-1.5, Some(2.3632718012073544), None),
            (0.1, Some(9.513507698668732), None),
            (6.0, Some(120.0), None),
            (171.5, Some(9.483367566824801e307), None),
            (171.62, Some(1.7576826789978123e308), None),
            (-170.5, Some(-3.312739521538607e-308), None),
            (1e-16, Some(9999999999999998.0), None),
            (-1.0, None, Some(MathError::Domain)),
            (0.0, None, Some(MathError::Domain)),
            (-0.0, None, Some(MathError::Domain)),
            (171.9, None, Some(MathError::Overflow)),
            (1e300, None, Some(MathError::Overflow)),
            (f64::NEG_INFINITY, None, Some(MathError::Domain)),
        ];
        for (x, value, error) in cases {
            let outcome = call("gamma", *x).unwrap();
            match (value, error) {
                (Some(expected), _) => {
                    let actual = outcome.unwrap_or_else(|error| panic!("gamma({x}): {error:?}"));
                    assert_eq!(bits(actual), bits(*expected), "gamma({x})");
                }
                (None, Some(expected)) => {
                    assert_eq!(outcome.err(), Some(*expected), "gamma({x})");
                }
                _ => unreachable!(),
            }
        }
        // Infinities and NaN pass through.
        assert_eq!(bits(call_ok("gamma", f64::INFINITY)), bits(f64::INFINITY));
        assert!(call_ok("gamma", f64::NAN).is_nan());
    }

    #[test]
    fn lgamma_matches_cpython() {
        let cases: &[(f64, Option<f64>, Option<MathError>)] = &[
            (0.5, Some(0.5723649429247004), None),
            (3.5, Some(1.2009736023470738), None),
            (-0.5, Some(1.265512123484645), None),
            (-1.5, Some(0.8600470153764812), None),
            (1e-16, Some(36.84136148790473), None),
            (10.0, Some(12.801827480081467), None),
            (0.1, Some(2.2527126517342055), None),
            (0.9999999, Some(5.772157496419794e-08), None),
            (-0.9999999, Some(16.11809569376312), None),
            (171.62, Some(709.7602049239978), None),
            (1.0, Some(0.0), None),
            (2.0, Some(0.0), None),
            (-1.0, None, Some(MathError::Domain)),
            (0.0, None, Some(MathError::Domain)),
            (1e308, None, Some(MathError::Overflow)),
        ];
        for (x, value, error) in cases {
            let outcome = call("lgamma", *x).unwrap();
            match (value, error) {
                (Some(expected), _) => {
                    let actual = outcome.unwrap_or_else(|error| panic!("lgamma({x}): {error:?}"));
                    assert_eq!(bits(actual), bits(*expected), "lgamma({x})");
                }
                (None, Some(expected)) => {
                    assert_eq!(outcome.err(), Some(*expected), "lgamma({x})");
                }
                _ => unreachable!(),
            }
        }
        assert_eq!(bits(call_ok("lgamma", f64::INFINITY)), bits(f64::INFINITY));
        assert_eq!(
            bits(call_ok("lgamma", f64::NEG_INFINITY)),
            bits(f64::INFINITY)
        );
        assert!(call_ok("lgamma", f64::NAN).is_nan());
    }

    #[test]
    fn unknown_function_is_none() {
        assert!(call("sqrt", 2.0).is_none());
        assert!(call("hypot", 2.0).is_none());
    }
}
