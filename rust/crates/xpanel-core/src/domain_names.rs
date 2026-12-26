//! Who holds each host name of a server, and whether another account may take a name beside it.
//! A name covers the names below it: its owner may hold their DNS zone and answer for them.

use std::collections::BTreeMap;

/// How a name meets one that is already held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NameClash {
    Same,
    /// One is the `www` name of the other, which every site answers for too.
    Www,
    Below,
    Above,
}

fn is_below(name: &str, parent: &str) -> bool {
    name.strip_suffix(parent)
        .is_some_and(|head| head.ends_with('.'))
}

/// How `name` meets `held`; `None` when neither covers the other.
pub fn name_clash(name: &str, held: &str) -> Option<NameClash> {
    if name == held {
        Some(NameClash::Same)
    } else if name.strip_prefix("www.") == Some(held) || held.strip_prefix("www.") == Some(name) {
        Some(NameClash::Www)
    } else if is_below(name, held) {
        Some(NameClash::Below)
    } else if is_below(held, name) {
        Some(NameClash::Above)
    } else {
        None
    }
}

/// A site that stands on, below or above a name of another holder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Overlap {
    pub name: String,
    pub account_id: String,
    pub held: String,
    /// The account that holds `held`; `None` for the server.
    pub holder: Option<String>,
}

/// The owner of each name: an account, or the server (`None`).
#[derive(Debug, Clone, Default)]
pub struct NameOwners(BTreeMap<String, Option<String>>);

impl NameOwners {
    /// Adds a name (a leading `*.` counts as the name itself). The first owner of a name keeps
    /// it, so sites are added before the server's names, and those before DNS zones: a name an
    /// account hosts is its site's, the server's own name included.
    pub fn add(&mut self, name: &str, owner: Option<&str>) {
        let name = name.trim().trim_end_matches('.').to_ascii_lowercase();
        let name = name.strip_prefix("*.").unwrap_or(&name);
        if !name.is_empty() {
            self.0
                .entry(name.to_owned())
                .or_insert_with(|| owner.map(str::to_owned));
        }
    }

    /// The nearest held name equal to `name` or above it, and its owner.
    fn nearest(&self, name: &str) -> Option<(&str, Option<&str>)> {
        let mut rest = name;
        loop {
            if let Some((held, owner)) = self.0.get_key_value(rest) {
                return Some((held, owner.as_deref()));
            }
            rest = rest.split_once('.')?.1;
        }
    }

    /// Whether `name` equals or sits below a name owned by anyone but `account_id`.
    pub fn taken_from(&self, name: &str, account_id: &str) -> bool {
        self.nearest(name)
            .is_some_and(|(_, owner)| owner != Some(account_id))
    }

    /// The names of other owners that `name` meets when `account_id` takes it, `None` being an
    /// account that is still to be made. Below a name of its own, an account may take any name
    /// that nobody else holds.
    pub fn clashes<'a>(
        &'a self,
        name: &'a str,
        account_id: Option<&'a str>,
    ) -> impl Iterator<Item = (NameClash, Option<&'a str>)> {
        let own = self
            .nearest(name)
            .is_some_and(|(_, owner)| owner.is_some() && owner == account_id);
        self.0.iter().filter_map(move |(held, owner)| {
            let owner = owner.as_deref();
            if owner.is_some() && owner == account_id {
                return None;
            }
            name_clash(name, held)
                .filter(|clash| *clash != NameClash::Below || !own)
                .map(|clash| (clash, owner))
        })
    }
}

/// The sites, as `(name, account, wildcard)`, that stand on or below a name of another holder.
/// Above a name of the server only a wildcard site counts, as only it answers for that name.
pub fn overlaps(sites: &[(&str, &str, bool)], server: &[String]) -> Vec<Overlap> {
    let mut owners = NameOwners::default();
    for (name, account, _) in sites {
        owners.add(name, Some(account));
    }
    let mut out = Vec::new();
    for (name, account, wildcard) in sites {
        let found = |held: &str, holder: Option<&str>| Overlap {
            name: (*name).to_owned(),
            account_id: (*account).to_owned(),
            held: held.to_owned(),
            holder: holder.map(str::to_owned),
        };
        let above = name.split_once('.').and_then(|(_, p)| owners.nearest(p));
        if let Some((held, Some(holder))) = above
            && holder != *account
        {
            out.push(found(held, Some(holder)));
        }
        out.extend(
            server
                .iter()
                .filter(|held| match name_clash(name, held) {
                    Some(NameClash::Above) => *wildcard,
                    clash => clash.is_some(),
                })
                .map(|held| found(held, None)),
        );
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_meets_itself_its_www_name_and_the_names_above_and_below() {
        for (name, held, clash) in [
            ("example.com", "example.com", Some(NameClash::Same)),
            ("www.example.com", "example.com", Some(NameClash::Www)),
            ("example.com", "www.example.com", Some(NameClash::Www)),
            ("a.example.com", "example.com", Some(NameClash::Below)),
            ("com", "example.com", Some(NameClash::Above)),
            ("notexample.com", "example.com", None),
            ("example.org", "example.com", None),
        ] {
            assert_eq!(name_clash(name, held), clash, "{name} {held}");
        }
    }

    #[test]
    fn the_nearest_owner_decides_a_name() {
        let mut owners = NameOwners::default();
        owners.add("site.com", Some("a"));
        owners.add("own.site.com", Some("b"));
        owners.add("*.Shop.Example.org", Some("b"));
        owners.add("panel.host.net", None);
        owners.add("site.com", None);
        for (name, account, taken) in [
            ("site.com", "a", false),
            ("site.com", "b", true),
            ("shop.site.com", "b", true),
            ("shop.site.com", "a", false),
            ("api.own.site.com", "b", false),
            ("api.own.site.com", "a", true),
            ("x.shop.example.org", "b", false),
            ("panel.host.net", "a", true),
            ("a.panel.host.net", "a", true),
            ("notsite.com", "b", false),
            ("host.net", "b", false),
        ] {
            assert_eq!(owners.taken_from(name, account), taken, "{name} {account}");
        }
        let meets = |name: &'static str, account: Option<&'static str>| {
            owners.clashes(name, account).next()
        };
        assert_eq!(
            meets("host.net", Some("b")),
            Some((NameClash::Above, None)),
            "above a name of the server"
        );
        assert_eq!(meets("api.own.site.com", Some("b")), None);
        assert_eq!(meets("blog.site.com", Some("a")), None);
        assert_eq!(meets("www.site.com", Some("a")), None);
        assert_eq!(
            meets("www.site.com", None),
            Some((NameClash::Www, Some("a")))
        );
        assert_eq!(meets("free.com", None), None);
    }

    #[test]
    fn sites_on_names_of_another_holder_are_listed_once() {
        let sites = [
            ("site.com", "a", false),
            ("blog.site.com", "b", false),
            ("x.blog.site.com", "b", false),
            ("host.net", "a", false),
            ("panel.host.org", "a", false),
            ("host.org", "b", true),
        ];
        let found = overlaps(&sites, &["s1.host.net".into(), "panel.host.org".into()]);
        let pairs: Vec<_> = found
            .iter()
            .map(|o| (o.name.as_str(), o.held.as_str(), o.holder.as_deref()))
            .collect();
        assert_eq!(
            pairs,
            [
                ("blog.site.com", "site.com", Some("a")),
                ("panel.host.org", "host.org", Some("b")),
                ("panel.host.org", "panel.host.org", None),
                ("host.org", "panel.host.org", None),
            ]
        );
    }
}
