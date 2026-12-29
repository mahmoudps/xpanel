//! A run that a restart of the server cuts goes on by itself. While the sites are down for a run or
//! its return, a unit of systemd lies ready that the next start of the server runs; it goes when
//! the command ends. So only a restart, or a killed command before one, finds it.

use std::fs;
use std::io::ErrorKind;
use std::os::unix::fs::symlink;
use std::path::Path;
use std::time::{Duration, Instant};

use super::journal::Journal;
use super::machine::restarted_in_install;
use super::model::{Host, RunState};
use super::snapshot;
use super::system::{own_program, run, say};
use crate::error::{LifecycleError, Result};

/// Not one of xPanel's own names: a return stops those.
pub const UNIT: &str = "/etc/systemd/system/server-conversion.service";
pub const WANTED: &str = "/etc/systemd/system/multi-user.target.wants/server-conversion.service";
/// How often the server restarted in this run.
const COUNT: &str = "/var/lib/xpanel-inplace/restarts";
/// A run that itself brings the server down must not do so for ever.
const TRIES: u32 = 3;
/// How long the run waits for the services of the starting server.
const START_WAIT: Duration = Duration::from_secs(300);

/// Lays the unit ready. The run does not depend on it.
pub fn keep(host: &dyn Host, id: &str) {
    let program = own_program()
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('%', "%%");
    // `env` lies where SELinux lets systemd start a program; the release can lie in /root.
    let text = format!(
        "# Written by the conversion of this server to xPanel, which removes it at its end.\n\
         [Unit]\n\
         Description=Goes on with the conversion of this server after a restart\n\
         Wants=network-online.target\n\
         After=network-online.target\n\n\
         [Service]\n\
         ExecStart=/usr/bin/env \"{program}\" inplace after-restart {id}\n"
    );
    let laid = fs::write(host.path(Path::new(UNIT)), text).and_then(|()| {
        match symlink(UNIT, host.path(Path::new(WANTED))) {
            Err(e) if e.kind() != ErrorKind::AlreadyExists => Err(e),
            _ => Ok(()),
        }
    });
    if let Err(e) = laid {
        say(host, &format!("{UNIT}: {e}"));
    }
}

/// Takes the unit away once the command has ended.
pub fn leave(host: &dyn Host) {
    for path in [WANTED, UNIT, COUNT] {
        match fs::remove_file(host.path(Path::new(path))) {
            Err(e) if e.kind() != ErrorKind::NotFound => say(host, &format!("{path}: {e}")),
            _ => {}
        }
    }
}

/// Waits until the server has started its services, which the checks ask: a database server that is
/// not ready yet looks like one without its tables. A service that hangs holds the run only so long.
pub fn services_up(host: &dyn Host) -> Result<()> {
    let began = Instant::now();
    loop {
        let said = run(host, &["systemctl", "is-system-running"])?.stdout;
        let starting = matches!(said.trim_ascii(), b"initializing" | b"starting");
        if !starting || began.elapsed() >= START_WAIT {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(200));
    }
}

/// Whether the run a restart cut goes back, and not on: it was on its way back, packages were
/// coming ([`restarted_in_install`]) or the disk is full, unless the operator decides about returns.
pub fn goes_back(host: &dyn Host, id: &str) -> Result<bool> {
    let count = host.path(Path::new(COUNT));
    let before: u32 = fs::read_to_string(&count)
        .ok()
        .and_then(|n| n.trim().parse().ok())
        .unwrap_or(0);
    if before >= TRIES {
        leave(host);
        return Err(LifecycleError::attention(
            "INPLACE_RESTARTS",
            format!(
                "the server restarted more than {TRIES} times in run {id}, so it waits: go on with apply --run-id {id} or roll it back"
            ),
        ));
    }
    let counted = || fs::write(&count, format!("{}\n", before + 1));
    let mut written = counted();
    let full = (written.as_ref()).is_err_and(|e| e.kind() == ErrorKind::StorageFull);
    if full {
        snapshot::give_reserve(host);
        written = counted();
    }
    written.map_err(LifecycleError::io_with("count the restarts of the run"))?;
    let journal = Journal::open(host)?;
    let run = journal.run(id)?;
    Ok(run.state == RunState::RollbackFailed
        || (!run.options.no_auto_rollback
            && (full || restarted_in_install(host, &journal.steps(id)?))))
}
