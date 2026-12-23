//! What the person chose, checked before it becomes arguments of `scripts/install.sh`. No value
//! reaches a shell: the installer is run with an argument list, and the command shown to be copied
//! holds only values these checks let through.

use std::net::IpAddr;

use serde::{Deserialize, Serialize};
use serde_json::json;
use xpanel_lifecycle::tls::validate_management_tls_config;

const RELEASES: &str = "https://github.com/mahmoudps/xpanel/releases";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Choices {
    pub hostname: String,
    pub certificate: bool,
    pub addresses: Vec<String>,
    pub email: String,
    pub accept_terms: bool,
    pub php: String,
    pub mail: bool,
    pub dns: bool,
    pub dns_address: String,
    pub ftp: bool,
    pub mariadb: bool,
    pub modsecurity: bool,
}

/// What the server offers, which a choice may not go beyond.
#[derive(Debug, Clone, Default)]
pub struct Offer {
    pub addresses: Vec<IpAddr>,
    pub php: Vec<String>,
    pub modsecurity: bool,
}

/// The rule of `scripts/install.sh`: lowercase labels, two or more, the last one a word.
pub fn is_panel_name(name: &str) -> bool {
    let label = |l: &str| {
        (1..=63).contains(&l.len())
            && l.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
            && !l.starts_with('-')
            && !l.ends_with('-')
    };
    name.len() <= 248
        && name.contains('.')
        && name.split('.').all(label)
        && name
            .rsplit('.')
            .next()
            .is_some_and(|last| last.starts_with(|c: char| c.is_ascii_lowercase()))
}

impl Choices {
    /// The management options of the certificate step, all four together.
    pub fn certificate_arguments(&self) -> Result<Vec<String>, String> {
        validate_management_tls_config(&json!({
            "schemaVersion": 1,
            "hostname": self.hostname,
            "addresses": self.addresses,
            "acmeEmail": self.email,
            "acceptAcmeTerms": self.accept_terms,
        }))
        .map_err(|e| e.to_string())?;
        let mut args = vec![format!("--management-hostname={}", self.hostname)];
        args.extend(
            self.addresses
                .iter()
                .map(|a| format!("--management-address={a}")),
        );
        args.push(format!("--acme-email={}", self.email));
        args.push("--accept-acme-terms".to_owned());
        Ok(args)
    }

    /// The options of `scripts/install.sh` these choices stand for.
    pub fn arguments(&self, offer: &Offer) -> Result<Vec<String>, String> {
        let offered = |address: &str| {
            address
                .parse::<IpAddr>()
                .is_ok_and(|a| offer.addresses.contains(&a))
        };
        if !is_panel_name(&self.hostname) {
            return Err(format!("{} is not a name for the panel", self.hostname));
        }
        if !offer.php.contains(&self.php) {
            return Err(format!("PHP {} is not built for this system", self.php));
        }
        if self.modsecurity && !offer.modsecurity {
            return Err("ModSecurity is not packaged for this system".to_owned());
        }
        let mut args = vec![format!("--php={}", self.php)];
        if self.mail {
            args.push("--with-mail".to_owned());
        }
        if self.dns {
            if !offered(&self.dns_address) {
                return Err(format!(
                    "{} is not an address of this server",
                    self.dns_address
                ));
            }
            args.push("--with-dns".to_owned());
            args.push(format!("--dns-address={}", self.dns_address));
        }
        if self.ftp {
            args.push("--with-ftp".to_owned());
        }
        if self.mariadb {
            args.push("--with-mariadb".to_owned());
        }
        if self.modsecurity {
            args.push("--with-modsecurity".to_owned());
        }
        if self.certificate {
            if let Some(other) = self.addresses.iter().find(|a| !offered(a)) {
                return Err(format!("{other} is not an address of this server"));
            }
            args.extend(self.certificate_arguments()?);
        } else {
            args.push(format!("--management-hostname={}", self.hostname));
        }
        Ok(args)
    }
}

/// The one line that installs the same choices without the page.
pub fn one_line(release: &str, args: &[String]) -> String {
    format!(
        "curl --proto '=https' --tlsv1.2 -fsSL {RELEASES}/download/v{release}/xpanel-install.sh | sudo bash -s -- --version={release} {}",
        args.join(" ")
    )
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn offer() -> Offer {
        Offer {
            addresses: vec!["203.0.113.10".parse().unwrap()],
            php: vec!["8.3".to_owned(), "8.5".to_owned()],
            modsecurity: true,
        }
    }

    pub fn choices() -> Choices {
        Choices {
            hostname: "panel.example.com".to_owned(),
            certificate: true,
            addresses: vec!["203.0.113.10".to_owned()],
            email: "ops@example.com".to_owned(),
            accept_terms: true,
            php: "8.5".to_owned(),
            mail: true,
            dns: true,
            dns_address: "203.0.113.10".to_owned(),
            ftp: false,
            mariadb: true,
            modsecurity: false,
        }
    }

    #[test]
    fn choices_become_the_installers_options() {
        assert_eq!(
            choices().arguments(&offer()).unwrap(),
            [
                "--php=8.5",
                "--with-mail",
                "--with-dns",
                "--dns-address=203.0.113.10",
                "--with-mariadb",
                "--management-hostname=panel.example.com",
                "--management-address=203.0.113.10",
                "--acme-email=ops@example.com",
                "--accept-acme-terms"
            ]
        );
        let later = Choices {
            certificate: false,
            hostname: "panel.example.test".to_owned(),
            ..choices()
        };
        let args = later.arguments(&offer()).unwrap();
        assert_eq!(
            args.last().unwrap(),
            "--management-hostname=panel.example.test"
        );
        assert!(!args.iter().any(|a| a.contains("acme")));
    }

    #[test]
    fn nothing_a_shell_would_split_or_the_server_does_not_offer_gets_through() {
        for hostname in [
            "",
            "panel",
            "Panel.example.com",
            "panel.example.com;id",
            "$(id).example.com",
            "panel example.com",
            "192.0.2.1",
            "-a.example.com",
            "a..example.com",
        ] {
            let bad = Choices {
                hostname: hostname.to_owned(),
                certificate: false,
                ..choices()
            };
            assert!(bad.arguments(&offer()).is_err(), "{hostname}");
        }
        let changed: [fn(&mut Choices); 7] = [
            |c| c.php = "8.4".to_owned(),
            |c| c.dns_address = "198.51.100.1".to_owned(),
            |c| c.dns_address = "203.0.113.10 --dry-run".to_owned(),
            |c| c.addresses = vec!["198.51.100.1".to_owned()],
            |c| c.email = "ops@example.com --x".to_owned(),
            |c| c.accept_terms = false,
            |c| c.addresses.clear(),
        ];
        for change in changed {
            let mut bad = choices();
            change(&mut bad);
            assert!(bad.arguments(&offer()).is_err(), "{bad:?}");
        }
        let none = Offer {
            modsecurity: false,
            ..offer()
        };
        assert!(
            Choices {
                modsecurity: true,
                ..choices()
            }
            .arguments(&none)
            .is_err()
        );
    }
}
