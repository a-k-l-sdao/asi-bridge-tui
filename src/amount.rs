//! Decimal amount parsing/formatting over integer base units.
//!
//! The bridge normalizes everything to a shared 8-decimal representation;
//! each chain stores base units in its own native decimals (EVM 18, ASI 8,
//! Cosmos 18, Cardano 8). We do all math on u128 — comfortably enough for
//! 18-decimal testnet amounts.

use anyhow::{anyhow, bail, Result};

/// Parse a human decimal string ("1.5") into base units at `decimals`.
pub fn parse_amount(input: &str, decimals: u32) -> Result<u128> {
    let s = input.trim();
    if s.is_empty() {
        bail!("empty amount");
    }
    let mut parts = s.splitn(2, '.');
    let int_part = parts.next().unwrap_or("");
    let frac_part = parts.next().unwrap_or("");
    if !int_part.chars().all(|c| c.is_ascii_digit())
        || !frac_part.chars().all(|c| c.is_ascii_digit())
    {
        bail!("invalid amount: {input}");
    }
    if frac_part.len() as u32 > decimals {
        bail!("too many decimal places (max {decimals})");
    }
    let int_val: u128 = if int_part.is_empty() {
        0
    } else {
        int_part.parse()?
    };
    let mut frac = frac_part.to_string();
    while (frac.len() as u32) < decimals {
        frac.push('0');
    }
    let frac_val: u128 = if frac.is_empty() { 0 } else { frac.parse()? };
    let scale = 10u128
        .checked_pow(decimals)
        .ok_or_else(|| anyhow!("decimals too large"))?;
    int_val
        .checked_mul(scale)
        .and_then(|v| v.checked_add(frac_val))
        .ok_or_else(|| anyhow!("amount overflow"))
}

/// Format base units at `decimals` into a human decimal string, trimming
/// trailing zeros (but keeping at least one fractional digit if non-integer).
pub fn format_amount(raw: u128, decimals: u32) -> String {
    if decimals == 0 {
        return raw.to_string();
    }
    let scale = 10u128.pow(decimals);
    let int = raw / scale;
    let frac = raw % scale;
    if frac == 0 {
        return int.to_string();
    }
    let frac_str = format!("{:0width$}", frac, width = decimals as usize);
    let trimmed = frac_str.trim_end_matches('0');
    format!("{int}.{trimmed}")
}

/// Rescale base units between decimal systems (rounds down when shrinking).
/// Returns `None` instead of silently saturating when expansion overflows.
pub fn rescale(raw: u128, from_decimals: u32, to_decimals: u32) -> Option<u128> {
    if from_decimals == to_decimals {
        Some(raw)
    } else if from_decimals > to_decimals {
        10u128
            .checked_pow(from_decimals - to_decimals)
            .map(|scale| raw / scale)
    } else {
        10u128
            .checked_pow(to_decimals - from_decimals)
            .and_then(|scale| raw.checked_mul(scale))
    }
}

/// Parse a raw base-unit value that may arrive as a JSON string or number.
pub fn raw_from_json(v: &serde_json::Value) -> Option<u128> {
    match v {
        serde_json::Value::String(s) => s.trim().parse().ok(),
        serde_json::Value::Number(n) => n.as_u64().map(u128::from),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_and_format() {
        assert_eq!(parse_amount("1.5", 8).unwrap(), 150_000_000);
        assert_eq!(parse_amount("0.00000001", 8).unwrap(), 1);
        assert_eq!(parse_amount("666", 8).unwrap(), 66_600_000_000);
        assert!(parse_amount("1.123456789", 8).is_err());
        assert_eq!(format_amount(150_000_000, 8), "1.5");
        assert_eq!(format_amount(66_600_000_000, 8), "666");
        assert_eq!(format_amount(1_000_000_000_000_000_000, 18), "1");
    }

    #[test]
    fn rescaling() {
        assert_eq!(rescale(1_000_000_000_000_000_000, 18, 8), Some(100_000_000));
        assert_eq!(rescale(100_000_000, 8, 18), Some(1_000_000_000_000_000_000));
        assert_eq!(rescale(u128::MAX, 8, 18), None);
    }

    #[test]
    fn json_raw_values_reject_floats_and_signed_numbers() {
        assert_eq!(raw_from_json(&serde_json::json!(42)), Some(42));
        assert_eq!(
            raw_from_json(&serde_json::json!(
                "340282366920938463463374607431768211455"
            )),
            Some(u128::MAX)
        );
        assert_eq!(raw_from_json(&serde_json::json!(1.5)), None);
        assert_eq!(raw_from_json(&serde_json::json!(-1)), None);
    }
}
