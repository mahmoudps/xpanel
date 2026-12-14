use crate::errors::{fail_not_found, fail_validation};
use xpanel_core::Result;

pub fn clamp_limit(n: Option<usize>, def: usize, max: usize) -> Result<usize> {
    match n {
        None => Ok(def),
        Some(v) if v >= 1 => Ok(v.min(max)),
        Some(_) => Err(fail_validation("invalid page size")),
    }
}

pub fn must_exist<T>(opt: Option<T>, what: &str, id: &str) -> Result<T> {
    opt.ok_or_else(|| fail_not_found(what, id))
}

pub fn escape_like(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c == '\\' || c == '%' || c == '_' {
            out.push('\\');
        }
        out.push(c);
    }
    out
}
