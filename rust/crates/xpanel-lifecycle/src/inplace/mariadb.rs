//! MariaDB's own package repository: the source of a series the system's packages do not offer, for
//! a data folder that only a server of its own series may take over.

use std::env::consts::ARCH;

use super::model::{Host, OsFacts};
use super::panels::{key_values, read_text};
use super::system::{Packager, run, write_public};
use crate::error::{LifecycleError, Result};

/// The key that signs both repositories, 177F 4010 FE56 CA33 3630 0305 F165 6F24 C74C D1D8.
const KEY: &str = include_str!("mariadb-signing-key.asc");
/// curl's status for an answer of 400 and above.
const NOT_THERE: i32 = 22;

/// Where the packages of `series` for this system lie, and the file that is there when they do.
struct Place {
    packages: String,
    index: String,
    codename: String,
}

fn place(host: &dyn Host, os: &OsFacts, series: &str) -> Result<Place> {
    let number = |v: &str| !v.is_empty() && v.bytes().all(|b| b.is_ascii_digit());
    let word = |v: &str| !v.is_empty() && v.bytes().all(|b| b.is_ascii_lowercase());
    let unknown = || {
        LifecycleError::prerequisite(
            "INPLACE_MARIADB_SERIES",
            format!("MariaDB {series} has no known package repository for this system"),
        )
    };
    if !(series.split_once('.')).is_some_and(|(a, b)| number(a) && number(b)) {
        return Err(unknown());
    }
    match Packager::of(&os.id)? {
        Packager::Dnf => {
            let major = os.version_id.split('.').next().unwrap_or_default();
            if !number(major) {
                return Err(unknown());
            }
            let below = format!("https://rpm.mariadb.org/{series}/rhel/{major}");
            Ok(Place {
                packages: format!("{below}/$basearch"),
                index: format!("{below}/{ARCH}/repodata/repomd.xml"),
                codename: String::new(),
            })
        }
        Packager::Apt => {
            let codename = key_values(&read_text(host, "/etc/os-release").unwrap_or_default())
                .into_iter()
                .find(|(k, _)| k == "VERSION_CODENAME")
                .map(|(_, v)| v)
                .filter(|v| word(v) && word(&os.id))
                .ok_or_else(unknown)?;
            let below = format!("https://deb.mariadb.org/{series}/{}", os.id);
            Ok(Place {
                index: format!("{below}/dists/{codename}/Release"),
                packages: below,
                codename,
            })
        }
    }
}

/// The code of the error when the repository does not answer.
pub const SILENT: &str = "INPLACE_MARIADB_REPOSITORY";

/// Whether the repository has `series` for this system now. One that does not answer is an error,
/// never a "no".
pub fn offers(host: &dyn Host, os: &OsFacts, series: &str) -> Result<bool> {
    let index = place(host, os, series)?.index;
    let argv = ["curl", "-fsSIL", "-o", "/dev/null", "-m", "30", &index];
    let out = run(host, &argv)?;
    match out.status {
        0 => Ok(true),
        NOT_THERE => Ok(false),
        status => Err(LifecycleError::prerequisite(
            SILENT,
            format!(
                "MariaDB's own package repository does not answer (curl ended with status {status}); try again"
            ),
        )),
    }
}

/// Adds the repository of `series` to the system's package sources, whose lists the installer reads
/// next: it goes on where another source is dead. The rollback's return of the settings takes it
/// away again.
pub fn add(host: &dyn Host, os: &OsFacts, series: &str) -> Result<()> {
    let place = place(host, os, series)?;
    match Packager::of(&os.id)? {
        Packager::Dnf => {
            let key = "/etc/pki/rpm-gpg/RPM-GPG-KEY-MariaDB";
            write_public(host, key, KEY)?;
            // Without `module_hotfixes` the system's own module stream hides these packages.
            let text = format!(
                "[mariadb]\nname = MariaDB {series}\nbaseurl = {}\ngpgkey = file://{key}\ngpgcheck = 1\nenabled = 1\nmodule_hotfixes = 1\n",
                place.packages
            );
            write_public(host, "/etc/yum.repos.d/mariadb.repo", &text)
        }
        Packager::Apt => {
            let key = "/etc/apt/keyrings/mariadb.asc";
            write_public(host, key, KEY)?;
            let text = format!(
                "Types: deb\nURIs: {}\nSuites: {}\nComponents: main\nSigned-By: {key}\n",
                place.packages, place.codename
            );
            write_public(host, "/etc/apt/sources.list.d/mariadb.sources", &text)
        }
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::inplace::model::Output;
    use crate::inplace::panels::fixture::Fixture;

    fn system(id: &str, version: &str) -> OsFacts {
        OsFacts {
            id: id.to_owned(),
            version_id: version.to_owned(),
            supported: true,
            container: None,
        }
    }

    #[test]
    fn a_series_is_asked_of_the_repository_and_silence_is_no_answer() {
        let mut fx = Fixture::new();
        fx.answer_with(&["curl"], |args, _| {
            let url = args.last().expect("an address");
            let status = match () {
                () if url.contains("/10.6/rhel/9/") => 0,
                () if url.contains("/10.6/rhel/10/") => NOT_THERE,
                () => 6,
            };
            Output {
                status,
                stdout: Vec::new(),
                stderr: Vec::new(),
            }
        });
        assert!(offers(&fx, &system("almalinux", "9.4"), "10.6").unwrap());
        assert!(!offers(&fx, &system("rocky", "10.0"), "10.6").unwrap());
        assert!(offers(&fx, &system("almalinux", "8.10"), "10.6").is_err());
        assert!(offers(&fx, &system("almalinux", "9.4"), "10.6/../x").is_err());
    }

    #[test]
    fn the_source_names_the_series_the_system_and_the_key_it_is_signed_with() {
        let fx = Fixture::new();
        fx.file("/etc/os-release", "ID=ubuntu\nVERSION_CODENAME=noble\n");
        add(&fx, &system("ubuntu", "24.04"), "11.4").unwrap();
        add(&fx, &system("almalinux", "9.4"), "11.4").unwrap();
        let read = |p: &str| std::fs::read_to_string(fx.path(Path::new(p))).expect("written");
        assert_eq!(
            read("/etc/apt/sources.list.d/mariadb.sources"),
            "Types: deb\nURIs: https://deb.mariadb.org/11.4/ubuntu\nSuites: noble\nComponents: main\nSigned-By: /etc/apt/keyrings/mariadb.asc\n"
        );
        assert!(
            read("/etc/yum.repos.d/mariadb.repo")
                .contains("baseurl = https://rpm.mariadb.org/11.4/rhel/9/$basearch\n")
        );
        assert_eq!(
            read("/etc/apt/keyrings/mariadb.asc"),
            read("/etc/pki/rpm-gpg/RPM-GPG-KEY-MariaDB")
        );
    }
}
