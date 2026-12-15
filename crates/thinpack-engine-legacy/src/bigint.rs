use deno_core::v8::{BigInt, Local, PinScope};

const DECIMAL_BASE: u128 = 1_000_000_000;

/// Converts a V8 `BigInt` primitive to its canonical base-10 string.
pub(crate) fn bigint_to_decimal(value: Local<'_, BigInt>) -> String {
    let word_count = value.word_count();
    let mut words = vec![1_u64; word_count];
    let (negative, words) = value.to_words_array(&mut words);
    if words.iter().all(|word| *word == 0) {
        return "0".to_owned();
    }

    // Little-endian base-1e9 limbs.
    let mut limbs: Vec<u64> = Vec::new();
    for &word in words.iter().rev() {
        let mut carry = u128::from(word);
        for limb in &mut limbs {
            let next = u128::from(*limb) * (u128::from(u64::MAX) + 1) + carry;
            *limb = u64::try_from(next % DECIMAL_BASE).expect("limb fits in u64");
            carry = next / DECIMAL_BASE;
        }
        while carry > 0 {
            let limb = u64::try_from(carry % DECIMAL_BASE).expect("limb fits in u64");
            limbs.push(limb);
            carry /= DECIMAL_BASE;
        }
    }

    let mut text = String::new();
    if negative {
        text.push('-');
    }
    let mut iter = limbs.iter().rev();
    if let Some(first) = iter.next() {
        text.push_str(&first.to_string());
        for limb in iter {
            use std::fmt::Write as _;
            let _ = write!(text, "{limb:09}");
        }
    }
    text
}

/// Parses a canonical base-10 `BigInt` string into little-endian 64-bit words.
pub(crate) fn decimal_to_words(text: &str) -> Option<(bool, Vec<u64>)> {
    let (negative, digits) = text
        .strip_prefix('-')
        .map_or((false, text), |digits| (true, digits));
    if digits.is_empty() {
        return None;
    }
    let mut words: Vec<u64> = Vec::new();
    for byte in digits.bytes() {
        if !byte.is_ascii_digit() {
            return None;
        }
        let digit = byte - b'0';
        let mut carry = u128::from(digit);
        for word in &mut words {
            let next = u128::from(*word) * 10 + carry;
            *word = u64::try_from(next & u128::from(u64::MAX)).expect("low word fits");
            carry = next >> 64;
        }
        if carry != 0 {
            words.push(u64::try_from(carry).expect("carry fits in u64"));
        }
    }
    if words.is_empty() {
        words.push(0);
    }
    Some((negative && words.iter().any(|word| *word != 0), words))
}

/// Creates a V8 `BigInt` primitive from a decimal string.
pub(crate) fn bigint_from_decimal<'s>(
    scope: &PinScope<'s, '_, ()>,
    text: &str,
) -> Option<Local<'s, BigInt>> {
    let (negative, words) = decimal_to_words(text)?;
    BigInt::new_from_words(scope, negative, &words)
}
