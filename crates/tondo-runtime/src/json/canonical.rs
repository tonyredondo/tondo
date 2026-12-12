//! The numbers of the JSON Canonicalization Scheme (RFC 8785, 3.2.2.3).

use std::fmt::Write as _;

// JCS uses ECMAScript's shortest round-tripping decimal, including
// ties to even. zmij supplies its digits. Move only the decimal point
// to use fixed notation for 1e-6 <= |x| < 1e21 (RFC 8785, Appendix B).
fn ecma_number(value: f64) -> String {
    debug_assert!(value.is_finite());
    if value == 0.0 {
        return "0".into();
    }
    let mut buffer = zmij::Buffer::new();
    let shortest = buffer.format_finite(value.abs());
    let (mantissa, exponent) = shortest.split_once('e').map_or((shortest, 0), |(m, e)| (m, e.parse::<i32>().unwrap()));
    let point = mantissa.find('.').unwrap_or(mantissa.len());
    let plain = mantissa.replace('.', "");
    let digits = plain.trim_start_matches('0');
    let position = exponent + point as i32 - (plain.len() - digits.len()) as i32;
    let digits = digits.trim_end_matches('0');
    let mut out = String::with_capacity(26);
    if value < 0.0 {
        out.push('-');
    }
    if !(-5..=21).contains(&position) {
        out.push_str(&digits[..1]);
        if digits.len() > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        write!(out, "e{:+}", position - 1).unwrap();
    } else if position <= 0 {
        out.push_str("0.");
        out.extend(std::iter::repeat_n('0', (-position) as usize));
        out.push_str(digits);
    } else {
        let point = position as usize;
        if point >= digits.len() {
            out.push_str(digits);
            out.extend(std::iter::repeat_n('0', point - digits.len()));
        } else {
            out.push_str(&digits[..point]);
            out.push('.');
            out.push_str(&digits[point..]);
        }
    }
    out
}

const INEXACT: &str = "canonical JSON would change this number. Write it as text to keep its value";
const NONFINITE: &str = "canonical JSON needs a finite number. Check it before encoding or write it as text";

pub(super) fn float(value: f64) -> Result<String, &'static str> {
    if !value.is_finite() {
        return Err(NONFINITE);
    }
    Ok(ecma_number(value))
}

pub(super) fn integer(value: i64) -> Result<String, &'static str> {
    // All Ints are in the fixed-notation range. Even an exact conversion
    // to binary64 can print a different integer, as it does for 2^60.
    let written = ecma_number(value as f64);
    if written.parse::<i64>() != Ok(value) {
        return Err(INEXACT);
    }
    Ok(written)
}

// Sign, significant digits (possibly with a point) and power of ten.
// The input has already passed the JSON grammar. Never expand a power:
// the exponent on the written side is small, so saturation on the input
// side can only mean a mismatch, except for zero.
fn decimal(text: &str) -> (bool, &str, i64) {
    let unsigned = text.strip_prefix('-').unwrap_or(text);
    let (mantissa, exponent) = unsigned.split_once(['e', 'E']).unwrap_or((unsigned, "0"));
    let digits = mantissa.trim_matches(['0', '.']);
    if digits.is_empty() {
        return (false, "", 0);
    }
    let power = exponent.parse::<i64>().unwrap_or_else(|_| if exponent.starts_with('-') { i64::MIN } else { i64::MAX });
    let places = mantissa.split_once('.').map_or(0, |(_, fraction)| fraction.len() as i64);
    let zeros = mantissa.bytes().rev().take_while(|&b| b == b'0' || b == b'.').filter(|&b| b == b'0').count() as i64;
    (text.starts_with('-'), digits, power.saturating_add(zeros - places))
}

pub(super) fn number(text: &str) -> Result<String, &'static str> {
    let written = float(text.parse::<f64>().map_err(|_| NONFINITE)?)?;
    let (negative, digits, exponent) = decimal(text);
    let (sign, other, power) = decimal(&written);
    let significant = |b: &u8| *b != b'.';
    if negative != sign
        || exponent != power
        || !digits.bytes().filter(significant).eq(other.bytes().filter(significant))
    {
        return Err(INEXACT);
    }
    Ok(written)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appendix_b_of_rfc_8785() {
        for (bits, expected) in [
            (0x0000_0000_0000_0000, Some("0")),
            (0x8000_0000_0000_0000, Some("0")),
            (0x0000_0000_0000_0001, Some("5e-324")),
            (0x8000_0000_0000_0001, Some("-5e-324")),
            (0x7fef_ffff_ffff_ffff, Some("1.7976931348623157e+308")),
            (0xffef_ffff_ffff_ffff, Some("-1.7976931348623157e+308")),
            (0x4340_0000_0000_0000, Some("9007199254740992")),
            (0xc340_0000_0000_0000, Some("-9007199254740992")),
            (0x4430_0000_0000_0000, Some("295147905179352830000")),
            (0x7fff_ffff_ffff_ffff, None),
            (0x7ff0_0000_0000_0000, None),
            (0x44b5_2d02_c7e1_4af5, Some("9.999999999999997e+22")),
            (0x44b5_2d02_c7e1_4af6, Some("1e+23")),
            (0x44b5_2d02_c7e1_4af7, Some("1.0000000000000001e+23")),
            (0x444b_1ae4_d6e2_ef4e, Some("999999999999999700000")),
            (0x444b_1ae4_d6e2_ef4f, Some("999999999999999900000")),
            (0x444b_1ae4_d6e2_ef50, Some("1e+21")),
            (0x3eb0_c6f7_a0b5_ed8c, Some("9.999999999999997e-7")),
            (0x3eb0_c6f7_a0b5_ed8d, Some("0.000001")),
            (0x41b3_de43_5555_5553, Some("333333333.3333332")),
            (0x41b3_de43_5555_5554, Some("333333333.33333325")),
            (0x41b3_de43_5555_5555, Some("333333333.3333333")),
            (0x41b3_de43_5555_5556, Some("333333333.3333334")),
            (0x41b3_de43_5555_5557, Some("333333333.33333343")),
            (0xbecb_f647_612f_3696, Some("-0.0000033333333333333333")),
            (0x4314_3ff3_c1cb_0959, Some("1424953923781206.2")),
        ] {
            let value = f64::from_bits(bits);
            let result = float(value);
            assert_eq!(result.as_deref().ok(), expected, "{bits:016x}");
        }
    }
}
