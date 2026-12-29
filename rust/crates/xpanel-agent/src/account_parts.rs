//! The parts of one account's configuration that do not render. Every generation holds the files
//! of all accounts, so a saved value one renderer refuses would otherwise either stop the changes
//! of everyone else or leave that account without its sites. Instead the part keeps its files of
//! the last generation, and the failure is recorded beside the units that did not start
//! (`account_units`), where the health pages of the account and of the server show it. A part
//! every account shares has no such fallback: its failure refuses the change.

use std::collections::BTreeSet;

use xpanel_core::{Account, AccountStatus, Result, XpanelError};

use crate::account_units::UnitFailure;
use crate::reconciler::{GenerationManifest, OwnedFileEntry, RenderedConfigFile};

#[derive(Debug, Clone, PartialEq)]
pub struct PartFailure {
    username: String,
    /// The file or folder that names the part.
    path: String,
    /// What the paths of the files that stay as they are start with.
    keeps: Vec<String>,
    message: String,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct PartFailures(Vec<PartFailure>);

impl PartFailures {
    /// The rendered part, or `None` once its failure is noted. `files` are the paths of the part,
    /// or what they start with; the first one names it. An account that is not active keeps none
    /// of them: what still serves it may be what its suspension closes.
    pub fn rendered<T>(
        &mut self,
        account: &Account,
        files: Vec<String>,
        part: Result<T>,
    ) -> Option<T> {
        let active = account.status == AccountStatus::Active;
        self.rendered_or_kept(account, files, active, part)
    }

    /// [`Self::rendered`] for a part a suspended account goes on with, as its DNS zones.
    pub fn rendered_or_kept<T>(
        &mut self,
        account: &Account,
        files: Vec<String>,
        keep: bool,
        part: Result<T>,
    ) -> Option<T> {
        part.map_err(|e| self.note(account, files, keep, e)).ok()
    }

    fn note(&mut self, account: &Account, files: Vec<String>, keep: bool, err: XpanelError) {
        let path = files.first().cloned().unwrap_or_default();
        tracing::warn!(account = account.username, path, error = %err.message, "a part of one account's configuration does not render; its last files stay");
        self.0.push(PartFailure {
            username: account.username.clone(),
            path,
            keeps: if keep { files } else { Vec::new() },
            message: err.message,
        });
    }

    /// The files of the last generation that the failed parts keep.
    pub fn kept<'a>(
        &self,
        rendered: &[RenderedConfigFile],
        last: Option<&'a GenerationManifest>,
    ) -> Vec<&'a OwnedFileEntry> {
        if self.0.is_empty() {
            return Vec::new();
        }
        let rendered: BTreeSet<&str> = rendered.iter().map(|f| f.path.as_str()).collect();
        last.iter()
            .flat_map(|m| &m.files)
            .filter(|f| !rendered.contains(f.path.as_str()))
            .filter(|f| {
                let mut keeps = self.0.iter().flat_map(|p| &p.keeps);
                keeps.any(|k| f.path.starts_with(k.as_str()))
            })
            .collect()
    }

    /// Why a change of the accounts `changing` is refused, with the account's name: a part of it
    /// does not render. One that failed before for another reason is let go on, as the change ended that reason
    /// and two wrong values are put right one at a time.
    pub fn refusal(
        &self,
        changing: &BTreeSet<&str>,
        recorded: &[UnitFailure],
    ) -> Option<(&str, &str)> {
        self.0
            .iter()
            .filter(|p| changing.contains(p.username.as_str()) && !p.keeps.is_empty())
            .find(|p| {
                !recorded
                    .iter()
                    .any(|r| r.settings && r.unit == p.path && *r != p.as_unit_failure())
            })
            .map(|p| (p.username.as_str(), p.message.as_str()))
    }

    pub fn into_list(self) -> impl Iterator<Item = UnitFailure> {
        self.0.into_iter().map(|p| p.as_unit_failure())
    }
}

impl PartFailure {
    fn as_unit_failure(&self) -> UnitFailure {
        UnitFailure::of_settings(&self.path, &self.username, &self.message)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ports::StateSnapshot;
    use crate::reconciler::{CompiledGeneration, compile_desired_generation_for_root};
    use serde_json::{Value, json};
    use xpanel_os::account_config;

    fn compile(state: &Value) -> Result<CompiledGeneration> {
        let snapshot: StateSnapshot = serde_json::from_value(state.clone()).unwrap();
        let os = xpanel_os::SupportedOs {
            family: xpanel_core::OsFamily::Debian,
            id: xpanel_os::SupportedOsId::Ubuntu,
            version_id: "24.04".to_owned(),
            major: 24,
            codename: "noble".to_owned(),
        };
        compile_desired_generation_for_root(&snapshot, &os, None, None)
    }

    /// Two accounts with one PHP site, one database and one scheduled task each.
    fn state(engine: &str) -> Value {
        let mut state = json!({
            "server": { "settings": {
                "hostname": "srv.example.test", "engine": engine, "apacheMpm": "itk",
            } },
            "accounts": [], "domains": [], "databases": [], "cronJobs": [], "zones": [],
        });
        for (n, name) in ["alice", "bob"].into_iter().enumerate() {
            let id = format!("a-{name}");
            let site = format!("{name}.example.test");
            let mut add = |list: &str, record: Value| {
                state[list].as_array_mut().unwrap().push(record);
            };
            add(
                "accounts",
                json!({
                    "id": id, "username": name, "uid": 1001 + n, "gid": 1001 + n,
                    "home": format!("/home/{name}"), "primaryDomain": site, "planId": "p1",
                    "status": "active", "contactEmail": format!("{name}@example.test"),
                    "ipv4": "192.0.2.10", "shell": "none", "createdAt": "2026-01-01T00:00:00Z",
                }),
            );
            add(
                "domains",
                json!({
                    "id": format!("d-{name}"), "accountId": id, "name": site, "kind": "primary",
                    "docRoot": format!("/home/{name}/public_html"), "siteType": "php",
                }),
            );
            add(
                "zones",
                json!({
                    "id": format!("z-{name}"), "accountId": id, "name": site, "serial": 2026010101,
                    "records": [{ "name": "@", "type": "A", "content": "192.0.2.10", "ttl": 300 }],
                }),
            );
        }
        state
    }

    fn manifest(files: &[RenderedConfigFile]) -> GenerationManifest {
        let files: Vec<Value> = files
            .iter()
            .map(|f| {
                json!({
                    "path": f.path, "sha256": "", "mode": f.mode, "owner": f.owner,
                    "group": f.group, "sizeBytes": f.content.len(), "logicalOwner": "server",
                    "service": "test", "dependentUnits": [],
                })
            })
            .collect();
        serde_json::from_value(json!({
            "schemaVersion": 1, "generationId": 1, "stateChecksum": "", "filesChecksum": "",
            "createdAt": "", "actor": "root", "files": files, "managedUnits": [],
            "testResults": [],
        }))
        .unwrap()
    }

    fn paths_of(user: &str, generation: &CompiledGeneration) -> Vec<String> {
        let paths = generation.files.iter().map(|f| f.path.clone());
        paths.filter(|p| p.contains(user)).collect()
    }

    /// A value the rules of a site refuse, as a state saved before the rule may hold it.
    fn refused_site() -> Value {
        json!({ "denyRules": [{ "name": "block php", "directory": "/u", "extensions": ["php"] }] })
    }

    #[test]
    fn a_site_that_does_not_render_keeps_its_last_files_and_stops_nobody_else() {
        for engine in ["apache", "openlitespeed"] {
            let mut state = state(engine);
            let last = compile(&state).unwrap();
            assert!(last.part_failures.0.is_empty(), "{:?}", last.part_failures);
            state["domains"][1]["site"] = refused_site();
            let now = compile(&state).unwrap();

            assert_eq!(
                paths_of("alice", &now),
                paths_of("alice", &last),
                "{engine}"
            );
            let site = account_config::nginx_site("bob");
            let failed: Vec<_> = now.part_failures.clone().into_list().collect();
            assert_eq!(failed.len(), 1, "{engine}: {failed:?}");
            assert_eq!(
                (failed[0].username.as_str(), &failed[0].unit),
                ("bob", &site)
            );
            let why = &failed[0].message;
            assert!(
                why.contains("bob.example.test") && why.contains("block php"),
                "{why}"
            );

            let before = manifest(&last.files);
            let kept = now.part_failures.kept(&now.files, Some(&before));
            let kept: Vec<&str> = kept.iter().map(|f| f.path.as_str()).collect();
            assert_eq!(kept, [site.as_str()], "{engine}");
        }
    }

    #[test]
    fn a_change_is_refused_for_its_own_account_and_goes_on_for_the_others() {
        let mut state = state("apache");
        state["domains"][1]["site"] = refused_site();
        let failures = compile(&state).unwrap().part_failures;
        let recorded: Vec<UnitFailure> = failures.clone().into_list().collect();
        assert!(failures.refusal(&BTreeSet::from(["bob"]), &[]).is_some());
        assert!(
            failures
                .refusal(&BTreeSet::from(["bob"]), &recorded)
                .is_some()
        );
        assert_eq!(failures.refusal(&BTreeSet::from(["alice"]), &[]), None);
        assert_eq!(failures.refusal(&BTreeSet::new(), &[]), None);

        // The change ended the reason that is recorded: the next wrong value is put right next.
        let mut other = recorded;
        other[0].message = "the site bob.example.test: another value".to_owned();
        assert_eq!(failures.refusal(&BTreeSet::from(["bob"]), &other), None);
    }

    #[test]
    fn a_suspended_account_keeps_no_file_that_may_still_serve_it() {
        let mut state = state("apache");
        let last = manifest(&compile(&state).unwrap().files);
        state["domains"][1]["site"] = refused_site();
        state["domains"][1]["redirect"] = json!({ "to": "ftp://example.org", "code": 301 });
        state["accounts"][1]["status"] = json!("suspended");
        let now = compile(&state).unwrap();
        assert_eq!(
            now.part_failures.kept(&now.files, Some(&last)),
            Vec::<&_>::new()
        );
        assert_eq!(
            now.part_failures.refusal(&BTreeSet::from(["bob"]), &[]),
            None
        );
    }

    #[test]
    fn a_zone_that_does_not_render_is_its_accounts_and_a_zone_of_the_server_refuses() {
        let mut state = state("apache");
        let wrong =
            json!([{ "name": "@", "type": "TXT", "content": "x".repeat(70_000), "ttl": 300 }]);
        state["zones"][1]["records"] = wrong.clone();
        let now = compile(&state).unwrap();
        let failed: Vec<_> = now.part_failures.into_list().collect();
        assert!(
            failed[0].unit.ends_with("/bob.example.test.zone"),
            "{failed:?}"
        );
        assert_eq!(failed.len(), 1);

        state["zones"][1]["records"] = json!([]);
        state["zones"].as_array_mut().unwrap().push(json!({
            "id": "z-server", "name": "srv.example.test", "serial": 1, "records": wrong,
        }));
        assert!(compile(&state).is_err());
    }
}
