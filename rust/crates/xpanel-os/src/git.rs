//! Validators of account Git repository values, shared by the API and the agent.

/// A repository directory relative to the home: name segments that never start with `.` or `-`.
pub fn is_git_path(v: &str) -> bool {
    !v.is_empty()
        && v.len() <= 240
        && v.split('/').all(|part| {
            let b = part.as_bytes();
            !b.is_empty()
                && (b[0].is_ascii_alphanumeric() || b[0] == b'_')
                && b.iter()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
        })
}

/// A local branch name that git accepts and that can never read as an option or revision syntax.
pub fn is_git_branch(v: &str) -> bool {
    let b = v.as_bytes();
    !b.is_empty()
        && v.len() <= 120
        && b[0].is_ascii_alphanumeric()
        && b.iter()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'/' | b'-'))
        && !v.contains("..")
        && !v.contains("//")
        && !v.ends_with('/')
        && !v.ends_with('.')
        && !v
            .split('/')
            .any(|part| part.starts_with('.') || part.ends_with(".lock"))
        && v != "HEAD"
}

pub fn is_commit_hash(v: &str) -> bool {
    (v.len() == 40 || v.len() == 64) && v.bytes().all(|c| matches!(c, b'0'..=b'9' | b'a'..=b'f'))
}

/// The host of a public HTTPS repository URL without credentials, port, query or fragment;
/// `None` for anything else (ssh, file, ext, local names).
pub fn https_host(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://")?;
    let (host, path) = rest.split_once('/')?;
    let host_ok = !host.is_empty()
        && host.contains('.')
        && host
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'.' || c == b'-')
        && !host.bytes().all(|c| c.is_ascii_digit() || c == b'.')
        && !host.starts_with(['.', '-']);
    let lower = host.to_ascii_lowercase();
    let local = lower == "localhost"
        || [".localhost", ".local", ".internal"]
            .iter()
            .any(|s| lower.ends_with(s));
    let path_ok = !path.is_empty()
        && path
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'.' | b'/' | b'-'))
        && path.split('/').all(|p| p != "." && p != "..");
    (url.len() <= 512 && host_ok && !local && path_ok).then_some(lower)
}
