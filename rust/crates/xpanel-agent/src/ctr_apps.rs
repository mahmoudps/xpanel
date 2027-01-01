//! Applications of containers from the signed index, as stacks of an account.
//!
//! The description gives the compose file and pins every image by digest; the environment of the
//! stack holds what belongs to this one: its version and images, where it is published, the
//! address people open, and secrets made at its installation.

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::json;
use xpanel_core::{ErrorCode, Result, XpanelError};

use crate::app_index::{self, About, ContainerApp, ContainerRelease, Kind, version_number};
use crate::ctr_compose::{StackRecord, parse_stack_env};
use crate::error::xpanel_err_detail;
use crate::executor::LinuxHostExecutor;

/// How long an updated application may take to answer; some rebuild their database first.
const ANSWER_SECS: u64 = 300;
const PAGE_BYTES: usize = 4 * 1024 * 1024;

fn refused(code: ErrorCode, message: &str, reason: &str) -> XpanelError {
    xpanel_err_detail(
        code,
        message,
        &[("stateChanged", json!(false)), ("reason", json!(reason))],
    )
}

/// The description of a container application of the index.
pub async fn find(id: &str) -> Result<(About, ContainerApp)> {
    let found = app_index::find(id).await?;
    match found.kind {
        Kind::Container(app) => Ok((found.about, app)),
        Kind::Site(_) => Err(refused(
            ErrorCode::Validation,
            "this application is installed in a site, not in containers",
            "application_kind",
        )),
    }
}

/// The environment of a stack at `release`. What `kept` already holds stays, but the version and
/// the images; a secret the description names is made once.
pub fn environment(
    app: &ContainerApp,
    release: &ContainerRelease,
    mut kept: BTreeMap<String, String>,
    mut secret: impl FnMut() -> Result<String>,
) -> Result<String> {
    kept.retain(|key, _| !key.starts_with("IMAGE"));
    kept.insert("VERSION".to_owned(), release.version.clone());
    kept.extend(release.images.clone());
    for key in &app.secrets {
        if !kept.contains_key(key) {
            kept.insert(key.clone(), secret()?);
        }
    }
    Ok(kept.iter().map(|(k, v)| format!("{k}={v}\n")).collect())
}

/// What the panel made up for an application, such as the first password of its administrator.
pub fn secrets(app: &ContainerApp, env: &str) -> Result<BTreeMap<String, String>> {
    let mut env = parse_stack_env(env)?;
    env.retain(|key, _| app.secrets.contains(key));
    Ok(env)
}

/// The version of a stack that came from the index: its images stand in its environment. A stack
/// whose compose file a person changed is that person's own and has no application any more.
pub fn version_of(stack: &StackRecord) -> Option<String> {
    stack.app.as_ref()?;
    let env = parse_stack_env(&stack.env).ok()?;
    env.keys()
        .any(|key| key.starts_with("IMAGE"))
        .then_some(())?;
    env.get("VERSION").cloned()
}

/// The newest release, when it is newer than `installed`.
pub fn newer<'a>(app: &'a ContainerApp, installed: &str) -> Option<&'a ContainerRelease> {
    (app.releases.first()).filter(|r| version_number(&r.version) > version_number(installed))
}

/// Asks the application of `user` for its page. The firewall lets only the account reach the port,
/// so the account asks. Whatever address the application sends on to, only it is asked, not another
/// program of the server.
fn question(user: &str, about: &About, port: u16) -> Vec<String> {
    let here = format!("::127.0.0.1:{port}");
    let url = format!("http://127.0.0.1:{port}{}", about.check.path);
    [
        "/usr/sbin/runuser",
        "-u",
        user,
        "--",
        crate::transfer_source::CURL,
        "-q",
        "--silent",
        "--fail",
        "--location",
        "--max-redirs",
        "5",
        "--proto",
        "=http",
        "--connect-to",
        &here,
        "--header",
        "X-Forwarded-Proto: https",
        "--max-time",
        "20",
        "--",
        &url,
    ]
    .map(str::to_owned)
    .into()
}

/// Waits until the application answers on this server as its description says.
pub async fn answers(user: &str, about: &About, port: u16) -> bool {
    let argv = question(user, about, port);
    let asker = LinuxHostExecutor::with_limits(25_000, PAGE_BYTES);
    let until = tokio::time::Instant::now() + Duration::from_secs(ANSWER_SECS);
    while tokio::time::Instant::now() < until {
        if let Ok(done) = asker.run_command(&argv).await
            && done.ok
            && done.stdout.contains(&about.check.contains)
        {
            return true;
        }
        tokio::time::sleep(Duration::from_secs(3)).await;
    }
    false
}

/// Refuses to update what did not come from the index, or is current.
pub fn update_of<'a>(app: &'a ContainerApp, stack: &StackRecord) -> Result<&'a ContainerRelease> {
    let installed = version_of(stack).ok_or_else(|| {
        refused(
            ErrorCode::Validation,
            "this stack is not an application of the index",
            "application_own_stack",
        )
    })?;
    newer(app, &installed).ok_or_else(|| {
        refused(
            ErrorCode::Conflict,
            "there is no newer version to update to",
            "application_current",
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app() -> ContainerApp {
        match app_index::tests::read_one(&app_index::tests::container_app()).kind {
            Kind::Container(app) => app,
            Kind::Site(_) => unreachable!("a container application"),
        }
    }

    fn stack(app: Option<&str>, env: String) -> StackRecord {
        StackRecord {
            name: "board".into(),
            yaml: String::new(),
            env,
            notes: String::new(),
            app: app.map(str::to_owned),
            enabled: true,
            updated_at: String::new(),
            restart: BTreeMap::new(),
            networks: Vec::new(),
            limits: Default::default(),
        }
    }

    #[test]
    fn the_account_asks_its_application_because_the_firewall_lets_no_other_user_reach_it() {
        let about = app_index::tests::read_one(&app_index::tests::container_app()).about;
        let asked = question("alice", &about, 20080);
        assert_eq!(asked[..4], ["/usr/sbin/runuser", "-u", "alice", "--"]);
        let page = format!("http://127.0.0.1:20080{}", about.check.path);
        assert_eq!(asked.last(), Some(&page));
    }

    #[test]
    fn an_update_changes_the_version_and_the_images_and_keeps_the_rest() {
        let app = app();
        let release = &app.releases[0];
        let kept = BTreeMap::from(
            [
                ("VERSION", "0.1.0"),
                ("IMAGE", "docker.io/old/image@sha256:0"),
                ("IMAGE_GONE", "docker.io/old/gone@sha256:0"),
                ("HOST_PORT", "20080"),
                ("MINE", "stays"),
            ]
            .map(|(k, v)| (k.to_owned(), v.to_owned())),
        );
        let mut made = 0;
        let mut secret = || {
            made += 1;
            Ok(format!("secret{made}"))
        };
        let first = environment(&app, release, kept, &mut secret).unwrap();
        let read = parse_stack_env(&first).unwrap();
        assert_eq!(read["VERSION"], release.version);
        assert_eq!(read["HOST_PORT"], "20080");
        assert_eq!(
            secrets(&app, &first).unwrap(),
            BTreeMap::from([("DB_PASSWORD".to_owned(), "secret1".to_owned())])
        );
        assert_eq!(read["MINE"], "stays");
        assert!(!read.contains_key("IMAGE_GONE"));
        for (key, image) in &release.images {
            assert_eq!(&read[key], image);
        }
        // A second update makes no secret again.
        let again = environment(&app, release, read.clone(), || {
            Err(refused(ErrorCode::Validation, "made again", "test"))
        });
        assert_eq!(parse_stack_env(&again.unwrap()).unwrap(), read);
    }

    #[test]
    fn only_a_stack_from_the_index_behind_its_newest_release_is_updated() {
        let app = app();
        let reason =
            |stack: &StackRecord| update_of(&app, stack).unwrap_err().detail["reason"].clone();
        let behind = stack(
            Some("board"),
            "VERSION=0.0.1\nIMAGE=docker.io/x/y@sha256:0\n".into(),
        );
        assert_eq!(update_of(&app, &behind).unwrap(), &app.releases[0]);
        let newest = format!("VERSION={}\nIMAGE=x\n", app.releases[0].version);
        assert_eq!(reason(&stack(Some("board"), newest)), "application_current");
        for own in [
            stack(None, "VERSION=0.0.1\nIMAGE=x\n".into()),
            stack(Some("board"), "VERSION=0.0.1\n".into()),
        ] {
            assert_eq!(reason(&own), "application_own_stack");
        }
    }
}
