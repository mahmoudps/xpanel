//! Mail, FTP and Web Disk passwords: the hash this server stores for one, and the hashes of
//! another panel it keeps on import. SHA-512-crypt is the one scheme every supported Dovecot and
//! Pure-FTPd reads (EL 9's Dovecot is built without libsodium, so not ARGON2ID); both also read
//! bcrypt, which HestiaCP and CyberPanel store, and yescrypt through the system's crypt(3)
//! (libxcrypt), which a current Debian or Ubuntu gives its system users.

use rand::RngExt;
use sha2::{Digest, Sha512};

const CRYPT_B64: &[u8; 64] = b"./0123456789ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz";

fn crypt_b64_24(b2: u8, b1: u8, b0: u8, n: usize, out: &mut String) {
    let mut w: u32 = (u32::from(b2) << 16) | (u32::from(b1) << 8) | u32::from(b0);
    for _ in 0..n {
        out.push(CRYPT_B64[(w & 0x3f) as usize] as char);
        w >>= 6;
    }
}

pub fn sha512_crypt(password: &str, salt: &str, rounds: usize) -> String {
    let rounds_clamped = rounds.clamp(1000, 999_999_999);
    let clean_salt = &salt.as_bytes()[..salt.len().min(16)];
    let key = password.as_bytes();

    let mut alt_ctx = Sha512::new();
    alt_ctx.update(key);
    alt_ctx.update(clean_salt);
    alt_ctx.update(key);
    let mut alt_result = alt_ctx.finalize();

    let mut ctx = Sha512::new();
    ctx.update(key);
    ctx.update(clean_salt);
    let mut cnt = key.len();
    while cnt > 64 {
        ctx.update(&alt_result[..]);
        cnt -= 64;
    }
    ctx.update(&alt_result[..cnt]);

    let mut key_len = key.len();
    while key_len > 0 {
        if (key_len & 1) != 0 {
            ctx.update(&alt_result[..]);
        } else {
            ctx.update(key);
        }
        key_len >>= 1;
    }
    let mut result = ctx.finalize();

    let mut dp_ctx = Sha512::new();
    for _ in 0..key.len() {
        dp_ctx.update(key);
    }
    let dp_result = dp_ctx.finalize();
    let mut p_bytes = Vec::with_capacity(key.len());
    while p_bytes.len() < key.len() {
        let take = (key.len() - p_bytes.len()).min(64);
        p_bytes.extend_from_slice(&dp_result[..take]);
    }

    let mut ds_ctx = Sha512::new();
    for _ in 0..(16 + usize::from(result[0])) {
        ds_ctx.update(clean_salt);
    }
    let ds_result = ds_ctx.finalize();
    let mut s_bytes = Vec::with_capacity(clean_salt.len());
    while s_bytes.len() < clean_salt.len() {
        let take = (clean_salt.len() - s_bytes.len()).min(64);
        s_bytes.extend_from_slice(&ds_result[..take]);
    }

    for r in 0..rounds_clamped {
        let mut c = Sha512::new();
        if (r & 1) != 0 {
            c.update(&p_bytes);
        } else {
            c.update(&result[..]);
        }
        if r % 3 != 0 {
            c.update(&s_bytes);
        }
        if r % 7 != 0 {
            c.update(&p_bytes);
        }
        if (r & 1) != 0 {
            c.update(&result[..]);
        } else {
            c.update(&p_bytes);
        }
        alt_result = c.finalize();
        result = alt_result;
    }

    let mut out = if rounds_clamped == 5000 {
        format!("$6${}$", std::str::from_utf8(clean_salt).unwrap_or(""))
    } else {
        format!(
            "$6$rounds={rounds_clamped}${}$",
            std::str::from_utf8(clean_salt).unwrap_or("")
        )
    };
    let perm: &[(usize, usize, usize, usize)] = &[
        (0, 21, 42, 4),
        (22, 43, 1, 4),
        (44, 2, 23, 4),
        (3, 24, 45, 4),
        (25, 46, 4, 4),
        (47, 5, 26, 4),
        (6, 27, 48, 4),
        (28, 49, 7, 4),
        (50, 8, 29, 4),
        (9, 30, 51, 4),
        (31, 52, 10, 4),
        (53, 11, 32, 4),
        (12, 33, 54, 4),
        (34, 55, 13, 4),
        (56, 14, 35, 4),
        (15, 36, 57, 4),
        (37, 58, 16, 4),
        (59, 17, 38, 4),
        (18, 39, 60, 4),
        (40, 61, 19, 4),
        (62, 20, 41, 4),
    ];
    for &(a, b, c, n) in perm {
        crypt_b64_24(result[a], result[b], result[c], n, &mut out);
    }
    crypt_b64_24(0, 0, result[63], 2, &mut out);
    out
}

/// Directory Privacy and phpMyAdmin access passwords are stored as SHA-512-crypt, which Apache
/// and nginx check through crypt(3).
pub fn sha512_crypt_hash(password: &str) -> String {
    let mut raw = [0u8; 16];
    rand::rng().fill(&mut raw);
    let salt: String = raw
        .iter()
        .map(|b| CRYPT_B64[(b & 63) as usize] as char)
        .collect();
    sha512_crypt(password, &salt, 5000)
}

/// The hash of a mail, FTP or Web Disk password, as Dovecot names it.
pub fn hash(password: &str) -> String {
    format!("{{SHA512-CRYPT}}{}", sha512_crypt_hash(password))
}

fn crypt64(text: &str) -> bool {
    text.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'/')
}

/// The rounds and salt of a `$6$` hash this server checks within a sign-in.
pub fn sha512_crypt_parts(hash: &str) -> Option<(usize, &str)> {
    let rest = hash.strip_prefix("$6$")?;
    let (rounds, rest) = match rest.strip_prefix("rounds=") {
        Some(r) => {
            let (rounds, rest) = r.split_once('$')?;
            let digits = !rounds.is_empty() && rounds.bytes().all(|b| b.is_ascii_digit());
            (rounds.parse().ok().filter(|_| digits)?, rest)
        }
        None => (5000, rest),
    };
    let (salt, body) = rest.split_once('$')?;
    let shaped =
        (1..=16).contains(&salt.len()) && body.len() == 86 && crypt64(salt) && crypt64(body);
    (shaped && (1000..=100_000).contains(&rounds)).then_some((rounds, salt))
}

/// The highest bcrypt cost a sign-in checks without stalling.
const BCRYPT_MAX_COST: u32 = 13;

/// The cost of a `$2a$`, `$2b$` or `$2y$` hash this server checks within a sign-in.
pub fn bcrypt_cost(hash: &str) -> Option<u32> {
    let rest = ["$2a$", "$2b$", "$2y$"]
        .iter()
        .find_map(|p| hash.strip_prefix(p))?;
    let (cost, body) = rest.split_once('$')?;
    let cost = (cost.len() == 2 && cost.bytes().all(|b| b.is_ascii_digit()))
        .then(|| cost.parse::<u32>().ok())
        .flatten()?;
    ((4..=BCRYPT_MAX_COST).contains(&cost) && body.len() == 53 && crypt64(body)).then_some(cost)
}

/// The most memory a yescrypt check takes within a sign-in: as much as this server's own argon2id.
const YESCRYPT_MAX_BYTES: u64 = 64 << 20;

/// The parameters of a `$y$` hash this server checks within a sign-in: yescrypt's own mode with
/// one lane and no added time, using at most [`YESCRYPT_MAX_BYTES`] (`128 * N * r` bytes).
fn yescrypt_params(hash: &str) -> Option<yescrypt::Params> {
    let mut fields = hash.strip_prefix("$y$")?.split('$');
    let (params, salt, body) = (fields.next()?, fields.next()?, fields.next()?);
    let shaped = fields.next().is_none()
        && (1..=64).contains(&salt.len())
        && body.len() == 43
        && crypt64(params)
        && crypt64(salt)
        && crypt64(body);
    let parsed: yescrypt::Params = params.parse().ok().filter(|_| shaped)?;
    let plain = yescrypt::Params::new(yescrypt::Mode::default(), parsed.n(), parsed.r(), 1).ok()?;
    let bytes = 128u64
        .checked_mul(parsed.n())?
        .checked_mul(u64::from(parsed.r()))?;
    (parsed == plain && bytes <= YESCRYPT_MAX_BYTES).then_some(parsed)
}

/// Whether `password` matches a `$y$` hash within the bounds a sign-in checks. It takes tens of
/// milliseconds by design, so an async caller runs it on a blocking thread.
pub fn yescrypt_matches(password: &str, hash: &str) -> bool {
    use yescrypt::PasswordVerifier as _;
    yescrypt_params(hash).is_some_and(|params| {
        yescrypt::Yescrypt::from(params)
            .verify_password(password.as_bytes(), hash)
            .is_ok()
    })
}

/// A password hash another panel stored, in the form this server keeps it: `{SHA512-CRYPT}$6$…`,
/// `{BLF-CRYPT}$2y$…` or `{CRYPT}$y$…`. The source may name the scheme before the hash; `{CRYPT}`
/// is crypt(3), whose hash names its own scheme. None for a scheme or a cost this server does not
/// check.
pub fn kept(field: &str) -> Option<String> {
    let field = field.trim();
    let (scheme, hash) = match field.strip_prefix('{') {
        Some(rest) => {
            let (scheme, hash) = rest.split_once('}')?;
            (Some(scheme.to_ascii_uppercase()), hash)
        }
        None => (None, field),
    };
    let named = |own: &str| scheme.as_deref().is_none_or(|s| s == own || s == "CRYPT");
    if named("SHA512-CRYPT") && sha512_crypt_parts(hash).is_some() {
        return Some(format!("{{SHA512-CRYPT}}{hash}"));
    }
    if named("BLF-CRYPT") && bcrypt_cost(hash).is_some() {
        return Some(format!("{{BLF-CRYPT}}{hash}"));
    }
    // Dovecot has no yescrypt scheme of its own: `{CRYPT}` hands the hash to crypt(3).
    (named("CRYPT") && yescrypt_params(hash).is_some()).then(|| format!("{{CRYPT}}{hash}"))
}

/// Whether `hash` is in the form [`kept`] gives: an import stores only such a hash.
pub fn movable(hash: &str) -> bool {
    kept(hash).as_deref() == Some(hash)
}

/// The scheme a crypt(3) hash names, for the review of a password that is not kept.
pub fn scheme_name(hash: &str) -> &'static str {
    let hash = hash.trim();
    let hash = hash.split_once('}').map_or(hash, |(_, h)| h);
    match hash.split('$').nth(1) {
        Some("y" | "gy") => "yescrypt",
        Some("7") => "scrypt",
        Some("6") => "SHA-512-crypt",
        Some("5") => "SHA-256-crypt",
        Some("1" | "apr1") => "MD5-crypt",
        Some("2a" | "2b" | "2y") => "bcrypt",
        Some(s) if s.starts_with("argon2") => "Argon2",
        _ => "unknown scheme",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_new_hash_is_sha512_crypt_in_the_kept_form() {
        let h = hash("Mail-pass-1");
        assert!(h.starts_with("{SHA512-CRYPT}$6$"), "{h}");
        assert!(movable(&h));
        let bare = h.strip_prefix("{SHA512-CRYPT}").unwrap();
        let (rounds, salt) = sha512_crypt_parts(bare).unwrap();
        assert_eq!((rounds, salt.len()), (5000, 16));
        assert_eq!(sha512_crypt("Mail-pass-1", salt, rounds), bare);
        // The SHA-512-crypt specification's own vector.
        assert_eq!(
            sha512_crypt("Hello world!", "saltstring", 5000),
            "$6$saltstring$svn8UoSVapNtMuq1ukKS4tPQd8iKwSMHWjl/O817G3uBnIFNjnQJuesI68u4OTLiBFdcbYEdFCoEOfaS35inz1"
        );
    }

    #[test]
    fn another_panels_hash_is_kept_only_in_a_scheme_and_cost_checked_here() {
        let sha = format!("$6$salt${}", "a".repeat(86));
        let blf = format!("$2y$05${}", "b".repeat(53));
        let blf12 = blf.replace("$2y$05$", "$2b$12$");
        let kept_sha = Some(format!("{{SHA512-CRYPT}}{sha}"));
        let kept_blf = Some(format!("{{BLF-CRYPT}}{blf}"));
        for (field, kept_as) in [
            (sha.clone(), kept_sha.clone()),
            (format!("{{SHA512-CRYPT}}{sha}"), kept_sha.clone()),
            (format!("{{crypt}}{sha}"), kept_sha),
            (format!(" {blf}\n"), kept_blf.clone()),
            (format!("{{BLF-CRYPT}}{blf}"), kept_blf),
            (
                format!("{{CRYPT}}{blf12}"),
                Some(format!("{{BLF-CRYPT}}{blf12}")),
            ),
            // A scheme name that is not the hash's own, a cost that would stall a sign-in, more
            // rounds than a sign-in checks, and schemes this server does not check.
            (format!("{{SHA512-CRYPT}}{blf}"), None),
            (format!("{{BLF-CRYPT}}{sha}"), None),
            (blf.replace("$2y$05$", "$2y$14$"), None),
            (sha.replace("$6$", "$6$rounds=200000$"), None),
            ("$2y$05$short".to_owned(), None),
            (
                format!("$y$j9T$abcdefgh${}", "c".repeat(43)),
                Some(format!("{{CRYPT}}$y$j9T$abcdefgh${}", "c".repeat(43))),
            ),
            ("{MD5-CRYPT}$1$salt$hash".to_owned(), None),
            ("{PLAIN}secret".to_owned(), None),
            (String::new(), None),
        ] {
            assert_eq!(kept(&field), kept_as, "{field}");
        }
        assert!(sha512_crypt_parts(&sha.replace("$6$", "$6$rounds=1000$")).is_some());
        assert!(!movable(&sha));
        assert_eq!(scheme_name("$y$j9T$x$y"), "yescrypt");
        assert_eq!(scheme_name("{CRYPT}$2b$12$x"), "bcrypt");
        assert_eq!(scheme_name("!!"), "unknown scheme");
    }

    #[test]
    fn a_yescrypt_hash_is_kept_and_checked_within_a_sign_in_bound() {
        // `crypt("Mail-pass-1", "$y$j9T$F5Jx5fExrKuPp53xLKQ..1$")` of libxcrypt 4.4, the form a
        // current Debian or Ubuntu stores (N = 4096, r = 32, 16 MiB).
        let hash = "$y$j9T$F5Jx5fExrKuPp53xLKQ..1$7DWmJtjfBG58zn9OC2M9B8fPcd4sY5rStvrU4gwfvgB";
        let crypt = format!("{{CRYPT}}{hash}");
        assert_eq!(kept(hash).as_deref(), Some(crypt.as_str()));
        assert_eq!(
            kept(&format!("{{crypt}}{hash}")).as_deref(),
            Some(crypt.as_str())
        );
        assert_eq!(kept(&format!("{{SHA512-CRYPT}}{hash}")), None);
        assert!(movable(&crypt));
        assert!(!movable(hash));
        assert!(yescrypt_matches("Mail-pass-1", hash));
        assert!(!yescrypt_matches("Mail-pass-2", hash));

        // Parameters a sign-in does not spend: more than 64 MiB, a second lane, added time.
        let with = |params: yescrypt::Params| hash.replacen("j9T", &params.to_string(), 1);
        let mode = yescrypt::Mode::default();
        let largest = yescrypt::Params::new(mode, 1 << 14, 32, 1).unwrap();
        assert!(yescrypt_params(&with(largest)).is_some());
        for hostile in [
            yescrypt::Params::new(mode, 1 << 15, 32, 1).unwrap(),
            yescrypt::Params::new(mode, 1 << 18, 32, 1).unwrap(),
            yescrypt::Params::new(mode, 4096, 32, 2).unwrap(),
            yescrypt::Params::new_with_all_params(mode, 4096, 32, 1, 1, 0).unwrap(),
            yescrypt::Params::new(yescrypt::Mode::Classic, 4096, 32, 1).unwrap(),
        ] {
            let field = with(hostile);
            assert_eq!(kept(&field), None, "{field}");
            assert!(!yescrypt_matches("Mail-pass-1", &field), "{field}");
        }
        assert_eq!(kept(&hash.replacen("$7DW", "$7D", 1)), None);
        assert_eq!(kept(&format!("{hash}$extra")), None);
    }
}
