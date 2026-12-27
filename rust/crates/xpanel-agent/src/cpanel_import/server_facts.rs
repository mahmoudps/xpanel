//! Names what the source server said of the account and an import does not move: the review shows
//! it before the import starts.

use super::*;

/// Programs that serve the account as part of the old server: this one has its own of each.
const OF_THE_SERVER: &[&str] = &[
    "(sd-pam)",
    "-bash",
    "CROND",
    "apache2",
    "awk",
    "bash",
    "cagefsctl",
    "cpaneld",
    "cpanellogd",
    "cron",
    "crond",
    "curl",
    "gzip",
    "httpd",
    "litespeed",
    "lshttpd",
    "lveps",
    "nginx",
    "openlitespeed",
    "postdrop",
    "proftpd",
    "ps",
    "pure-ftpd",
    "rsync",
    "sh",
    "sleep",
    "sort",
    "sudo",
    "tar",
    "vsftpd",
    "wget",
];

/// The same, where the name goes on with a version or the part a program plays, such as `lsphp82`,
/// `imap-login` and `sshd-session`.
const FAMILIES: &[&str] = &[
    "cagefs",
    "cpsrvd",
    "dbus",
    "ea-php",
    "exim",
    "imap",
    "lmtp",
    "lsphp",
    "managesieve",
    "php",
    "pop3",
    "sftp",
    "sshd",
    "systemd",
];

/// `<file>: <schedule> <user> <command>` with the command's program alone.
fn task_of(line: &str) -> String {
    let (file, task) = line.split_once(": ").unwrap_or(("", line));
    let words: Vec<&str> = task.split_whitespace().collect();
    // The time and the user.
    let head = if task.starts_with('@') { 2 } else { 6 };
    let (when, command) = words.split_at(head.min(words.len()));
    format!(
        "{file}: {} {}",
        when.join(" "),
        program_of(&command.join(" "))
    )
}

/// `facts` is the answer the fetch kept, or null for an archive alone.
pub(super) fn note(read: &mut ReadResult, facts: &Value) {
    if facts["programs"].is_array()
        && let Some(rows) = read.plan["services"].as_array_mut()
        && let Some(row) = rows.iter_mut().find(|r| r["service"] == "programs")
    {
        row["held"] = json!(Held::Read.word());
    }
    let named = |key: &str, keep: &dyn Fn(&str) -> bool| {
        let all: Vec<&str> = facts[key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|x| keep(x))
            .collect();
        (!all.is_empty()).then(|| clip(&all.join(", "), 1000))
    };
    let of_a_family = |p: &str| {
        let rest = FAMILIES.iter().find_map(|f| p.strip_prefix(f));
        rest.is_some_and(|rest| !rest.starts_with(|c: char| c.is_ascii_alphabetic()))
    };
    let of_the_account = |p: &str| !OF_THE_SERVER.contains(&p) && !of_a_family(p);
    if let Some(names) = named("programs", &of_the_account) {
        read.note(
            "skipped",
            "programs-not-carried",
            format!("these programs run under the account on the old server and do not move; set up here the ones its sites need: {names}"),
        );
    }
    if let Some(files) = named("caches", &|_| true) {
        read.note(
            "skipped",
            "programs-not-carried",
            format!("the old server runs Redis or Memcached and these settings files use it; its data does not move, so set the same service up here before the sites open: {files}"),
        );
    }
    if let Some(names) = named("containers", &|_| true) {
        read.note(
            "skipped",
            "programs-not-carried",
            format!("these containers of the old server keep their data in the account's home; the files move and the containers do not, so make each one again under Containers: {names}"),
        );
    }
    if let Some(folders) = named("disks", &|_| true) {
        read.note(
            "skipped",
            "files-on-other-disk",
            format!("these folders of the account lie on a disk of their own and are not copied; copy each one after the import: {folders}"),
        );
    }
    // The words after a program can hold a secret.
    let tasks: Vec<Value> = facts["cron"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|l| Some(json!(task_of(l.as_str()?))))
        .collect();
    if !tasks.is_empty() {
        let tasks = tasks.iter().filter_map(Value::as_str).collect::<Vec<_>>();
        let tasks = clip(&tasks.join(", "), 1000);
        read.note(
            "skipped",
            "system-cron-not-carried",
            format!("the old server's administrator runs these tasks for the account from the system's own cron files; add the ones it needs under Cron Jobs: {tasks}"),
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_program_of_the_account_is_named_and_one_of_the_server_is_not() {
        let mut read = ReadResult {
            plan: json!({ "warnings": [] }),
            unmapped: Vec::new(),
            certificates: Vec::new(),
            dkim: BTreeMap::new(),
            user_ini: Vec::new(),
        };
        note(&mut read, &Value::Null);
        note(
            &mut read,
            &json!({ "programs": ["bash", "crond", "php-fpm", "php8.2", "lsphp82", "ea-php74", "exim4", "imap-login",
                "sshd", "sshd-session", "sftp-server", "cpsrvd (SSL) - w", "(sd-pam)"], "cron": [], "disks": [] }),
        );
        assert!(read.unmapped.is_empty());
        note(
            &mut read,
            &json!({ "programs": ["lsphp", "node", "redis-server", "shiny-server", "tarantool", "cronicle", "imapsync"], "cron": [], "disks": ["/home/bob/media"],
                "caches": ["public_html/wp-config.php"], "containers": ["bob-shop"] }),
        );
        let said = read.plan["warnings"].to_string();
        assert_eq!(read.unmapped.len(), 4);
        assert!(said.contains("public_html/wp-config.php") && said.contains("bob-shop"));
        assert!(
            said.contains("node, redis-server, shiny-server, tarantool, cronicle, imapsync")
                && said.contains("/home/bob/media")
        );
        assert!(!said.contains("lsphp"));
        note(
            &mut read,
            &json!({ "cron": ["/etc/cron.d/bob: 5 4 * * * bob KEY=word1 /bin/send --token word2 x", "/etc/crontab: @daily root sh /home/bob/job.sh"] }),
        );
        let said = read.plan["warnings"].to_string();
        assert!(said.contains("/etc/cron.d/bob: 5 4 * * * bob /bin/send …, /etc/crontab: @daily root sh /home/bob/job.sh"), "{said}");
    }
}
