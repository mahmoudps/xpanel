//! Reading the newest entries of a journal window.
//!
//! A `journalctl` call that limits a `--since` window with `--lines` also passes `--reverse`.
//! Without it, journalctl steps back that many entries through the whole retained journal before
//! it applies `--since`: six minutes of mail cost 870 ms of CPU on a 684 MB journal, and 10 ms
//! read in reverse, for the same lines.

/// The lines of a reverse read in the order they were logged.
pub fn oldest_first(newest_first: &str) -> String {
    let mut lines: Vec<&str> = newest_first.lines().collect();
    lines.reverse();
    lines.join("\n")
}

#[cfg(test)]
mod tests {
    use super::oldest_first;

    #[test]
    fn a_reverse_read_comes_back_in_journal_order() {
        assert_eq!(oldest_first("c\nb\na\n"), "a\nb\nc");
        assert_eq!(oldest_first(""), "");
    }
}
