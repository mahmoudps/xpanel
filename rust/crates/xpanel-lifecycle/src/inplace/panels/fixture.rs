//! A stand-in server for the tests: a fixture tree as its root and scripted answers for its
//! programs, matched by the program's file name and the first arguments. Every call is recorded.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

use crate::inplace::model::{Account, Host, Output};
use crate::test_dir::TestDir;

/// An account below `/home` that holds nothing yet.
pub(crate) fn account(user: &str) -> Account {
    Account {
        user: user.to_owned(),
        shared_login: None,
        xpanel_user: None,
        home: Path::new("/home").join(user),
        home_base: None,
        home_place: None,
        package: None,
        owner: None,
        suspended: false,
        shell: "none".to_owned(),
        limits: Vec::new(),
        features: Vec::new(),
        domains: Vec::new(),
        mailboxes: Vec::new(),
        forwarders: Vec::new(),
        databases: Vec::new(),
        database_users: Vec::new(),
        zones: Vec::new(),
        certificates: Vec::new(),
        cron_jobs: Vec::new(),
        php_extensions: Default::default(),
        ftp_users: Vec::new(),
        backups: Vec::new(),
        logs: Vec::new(),
        applications: Vec::new(),
        password: None,
        disk_bytes: 0,
    }
}

type Answer = Box<dyn Fn(&[String], Option<&[u8]>) -> Output>;

pub(crate) struct Fixture {
    dir: TestDir,
    answers: Vec<(Vec<String>, Answer)>,
    pub calls: RefCell<Vec<Vec<String>>>,
}

impl Fixture {
    pub(crate) fn new() -> Self {
        Self {
            dir: TestDir::new("xpanel-inplace"),
            answers: Vec::new(),
            calls: RefCell::new(Vec::new()),
        }
    }

    /// Writes a file of the fixture tree at its server path, making its folders.
    pub(crate) fn file(&self, path: &str, text: &str) -> &Self {
        let p = self.path(Path::new(path));
        std::fs::create_dir_all(p.parent().expect("a file has a folder")).expect("make folders");
        std::fs::write(p, text).expect("write a fixture file");
        self
    }

    pub(crate) fn dir(&self, path: &str) -> &Self {
        std::fs::create_dir_all(self.path(Path::new(path))).expect("make a folder");
        self
    }

    /// Answers calls whose program name and first arguments are `prefix` with `stdout`.
    pub(crate) fn answer(&mut self, prefix: &[&str], stdout: &str) -> &mut Self {
        let out = stdout.to_owned();
        self.answer_with(prefix, move |_, _| Output {
            status: 0,
            stdout: out.clone().into_bytes(),
            stderr: Vec::new(),
        })
    }

    pub(crate) fn answer_with(
        &mut self,
        prefix: &[&str],
        f: impl Fn(&[String], Option<&[u8]>) -> Output + 'static,
    ) -> &mut Self {
        self.answers.push((
            prefix.iter().map(|s| (*s).to_owned()).collect(),
            Box::new(f),
        ));
        self
    }

    /// Answers calls that begin with `prefix` with `out`, before every answer given so far.
    pub(crate) fn first(&mut self, prefix: &[&str], out: Output) {
        self.answer_with(prefix, move |_, _| out.clone());
        self.answers.rotate_right(1);
    }

    pub(crate) fn calls(&self) -> Vec<Vec<String>> {
        self.calls.borrow().clone()
    }

    pub(crate) fn root_path(&self) -> PathBuf {
        self.dir.to_path_buf()
    }
}

impl Host for Fixture {
    fn root(&self) -> &Path {
        &self.dir
    }

    fn run(&self, argv: &[&str], input: Option<&[u8]>) -> std::io::Result<Output> {
        let mut call: Vec<String> = argv.iter().map(|s| (*s).to_owned()).collect();
        if let Some(first) = call.first_mut() {
            *first = first.rsplit('/').next().unwrap_or(first).to_owned();
        }
        self.calls.borrow_mut().push(call.clone());
        let found = self
            .answers
            .iter()
            .find(|(prefix, _)| call.len() >= prefix.len() && call[..prefix.len()] == prefix[..]);
        match found {
            Some((_, f)) => Ok(f(&call, input)),
            None => Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("{} is not on this server", call[0]),
            )),
        }
    }
}

/// Every program the read-only phases may run, and the only arguments each may take.
pub(crate) fn assert_reads(calls: &[Vec<String>]) {
    for call in calls {
        let args: Vec<&str> = call.iter().map(String::as_str).collect();
        let read = match args.as_slice() {
            ["ss", "-ltnp"] | ["php", "-v"] | ["hostname", "-I"] => true,
            ["systemctl", "is-active" | "is-enabled", ..] => true,
            ["nginx", "-T"] | ["httpd" | "apache2ctl", "-t", "-D", "DUMP_INCLUDES"] => true,
            ["ip", "-j", "address", "show"] | ["systemctl", "list-units", ..] => true,
            ["dnf", "-q", "--disableexcludes=all", "repoquery", ..] => true,
            ["directadmin", "version"] => true,
            ["env", _, "apt-cache", "-o", _, "policy", _] => true,
            ["curl", "-fsSIL", "-o", "/dev/null", ..] => true,
            ["openssl", "s_client" | "x509", ..] => true,
            ["df", "-P", "-i", ..] | ["lsattr", "-d" | "-R", "--", ..] => true,
            ["df", "-P", "-B1", ..] | ["du", "-s", "-b", "-c", "--", ..] => true,
            ["dpkg-query", "-W", _] | ["rpm", "-qa", "--qf", _] => true,
            ["rpm", "-qf", "--qf", _, _] | ["rpm", "-q", "--qf", ..] => true,
            ["rpm", "-e", "--test", ..] => true,
            ["xpanel-agent", "inplace-read", ..] => true,
            ["mariadb" | "mysql" | "plesk", ..] => sql_reads(&args),
            _ => false,
        };
        assert!(read, "a read-only phase ran {args:?}");
    }
}

fn sql_reads(args: &[&str]) -> bool {
    let Some(i) = args.iter().position(|a| *a == "-e") else {
        return false;
    };
    let statement = args
        .get(i + 1)
        .map(|s| s.trim_start().to_ascii_uppercase())
        .unwrap_or_default();
    statement.starts_with("SELECT ") || statement.starts_with("SHOW ")
}
