/// Minimal argv helpers; no parser dependency is needed.
pub fn flag(args: &[String], name: &str) -> bool {
    args.iter().any(|arg| arg == name)
}

pub fn opt(args: &[String], name: &str, def: Option<&str>) -> Option<String> {
    args.iter()
        .position(|arg| arg == name)
        .and_then(|i| args.get(i + 1))
        .filter(|value| !value.is_empty())
        .cloned()
        .or_else(|| def.map(str::to_owned))
}

/// Error text is part of the CLI's user-facing contract; keep it stable.
pub fn int_opt(args: &[String], name: &str, def: i64) -> anyhow::Result<i64> {
    integer_opt(args, name, def, 1)
}

pub fn nonnegative_int_opt(args: &[String], name: &str, def: i64) -> anyhow::Result<i64> {
    integer_opt(args, name, def, 0)
}

fn integer_opt(args: &[String], name: &str, def: i64, min: i64) -> anyhow::Result<i64> {
    let Some(raw) = opt(args, name, None) else {
        return Ok(def);
    };
    let trimmed = raw.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}');
    let radix = if trimmed.starts_with("0x") || trimmed.starts_with("0X") {
        Some(16)
    } else if trimmed.starts_with("0o") || trimmed.starts_with("0O") {
        Some(8)
    } else if trimmed.starts_with("0b") || trimmed.starts_with("0B") {
        Some(2)
    } else {
        None
    };
    let n = if let Some(radix) = radix {
        u64::from_str_radix(&trimmed[2..], radix)
            .map(|n| n as f64)
            .ok()
    } else {
        trimmed.parse::<f64>().ok()
    };
    if let Some(n) = n.filter(|n| {
        n.is_finite() && n.fract() == 0.0 && *n >= min as f64 && *n < 9223372036854775808.0
    }) {
        return Ok(n as i64);
    }
    let adjective = if min == 0 { "non-negative" } else { "positive" };
    anyhow::bail!("{name} must be a {adjective} integer (got '{raw}').")
}

#[cfg(test)]
mod tests {
    use super::*;
    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }
    #[test]
    fn options_and_defaults() {
        assert!(flag(&args(&["--safe"]), "--safe"));
        assert_eq!(
            opt(&args(&["--session", "x"]), "--session", None).as_deref(),
            Some("x")
        );
        assert_eq!(
            opt(&args(&["--session"]), "--session", Some("def")).as_deref(),
            Some("def")
        );
        assert_eq!(
            opt(&args(&["--session", ""]), "--session", Some("def")).as_deref(),
            Some("def")
        );
        assert_eq!(int_opt(&[], "--max-workers", 3).unwrap(), 3);
        assert_eq!(
            int_opt(&args(&["--max-workers", "2"]), "--max-workers", 3).unwrap(),
            2
        );
        assert!(int_opt(&args(&["--max-workers", "two"]), "--max-workers", 3).is_err());
    }
    #[test]
    fn int_opt_rejects_zero() {
        assert_eq!(
            int_opt(&args(&["--max-workers", "0"]), "--max-workers", 3)
                .unwrap_err()
                .to_string(),
            "--max-workers must be a positive integer (got '0')."
        );
    }
    #[test]
    fn javascript_number_syntax() {
        for raw in ["2.0", "2e0", " 2 ", "0x2", "0b10", "0o2", "+2"] {
            assert_eq!(int_opt(&args(&["-n", raw]), "-n", 1).unwrap(), 2, "{raw}");
        }
        for raw in ["-1", "1.5", "Infinity", "NaN", " ", "2x", "-0x2"] {
            assert!(int_opt(&args(&["-n", raw]), "-n", 1).is_err(), "{raw}");
        }
    }
}
