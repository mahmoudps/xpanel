//! Pure deterministic display formatters shared across backend views and responses.
//!
//! All numeric outputs enforce Western ASCII digits (`0-9`) regardless of locale.

const EASTERN_ARABIC_ZERO: u32 = 0x0660;
const EXTENDED_ARABIC_ZERO: u32 = 0x06f0;

/// Converts Eastern Arabic (`U+0660..=U+0669`) and Extended Arabic-Indic (`U+06F0..=U+06F9`)
/// numerals to ASCII (`0-9`), plus Arabic decimal/thousands separators.
pub fn normalize_ascii_digits(input: &str) -> String {
    if input.is_empty() {
        return String::new();
    }
    let mut out = String::with_capacity(input.len());
    for ch in input.chars() {
        let code = ch as u32;
        if (EASTERN_ARABIC_ZERO..=EASTERN_ARABIC_ZERO + 9).contains(&code) {
            out.push(char::from(b'0' + (code - EASTERN_ARABIC_ZERO) as u8));
        } else if (EXTENDED_ARABIC_ZERO..=EXTENDED_ARABIC_ZERO + 9).contains(&code) {
            out.push(char::from(b'0' + (code - EXTENDED_ARABIC_ZERO) as u8));
        } else if code == 0x066b {
            out.push('.');
        } else if code == 0x066c {
            out.push(',');
        } else {
            out.push(ch);
        }
    }
    out
}
