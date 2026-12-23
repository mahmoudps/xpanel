//! The terminal's side: starts the setup service, shows where to open the page and follows it. The
//! service is its own unit, so a closed terminal ends neither the page nor an install.

use std::io::{IsTerminal, Write};
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use serde::{Deserialize, Serialize};

use crate::app::Glance;

pub const UNIT: &str = "xpanel-setup";
pub const FOLDER: &str = "/run/xpanel-setup";
const STATUS: &str = "/run/xpanel-setup/status.json";

/// What the service writes for the terminal; only root can read it, for it holds the code.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    pub release: String,
    pub addresses: Vec<String>,
    pub port: u16,
    pub fingerprint: String,
    pub glance: Glance,
}

impl Status {
    pub fn write(&self) {
        let next = format!("{STATUS}.next");
        if let Ok(text) = serde_json::to_vec(self)
            && std::fs::write(&next, text).is_ok()
        {
            let _ = std::fs::rename(&next, STATUS);
        }
    }

    fn read() -> Option<Self> {
        serde_json::from_slice(&std::fs::read(STATUS).ok()?).ok()
    }

    fn address(&self) -> String {
        let host = self.addresses.first().map_or("127.0.0.1", String::as_str);
        let host = if host.contains(':') {
            format!("[{host}]")
        } else {
            host.to_owned()
        };
        format!("https://{host}:{}/#code={}", self.port, self.glance.code)
    }
}

fn active() -> bool {
    Command::new("systemctl")
        .args(["is-active", "--quiet", UNIT])
        .status()
        .is_ok_and(|s| s.success())
}

/// Starts the service with the same arguments, unless it runs already.
fn begin(args: &[String]) -> Result<(), String> {
    if active() {
        return Ok(());
    }
    let program = std::env::current_exe().map_err(|e| e.to_string())?;
    let out = Command::new("systemd-run")
        .args(["--quiet", "--collect", "--unit", UNIT])
        .args([
            "--property=Description=xPanel setup page",
            "--property=RuntimeDirectory=xpanel-setup",
        ])
        .args([
            "--property=RuntimeDirectoryMode=0700",
            "--property=KillMode=mixed",
        ])
        // SELinux lets systemd start no program from below /root, where the release lies, but a shell may.
        .args(["/bin/bash", "-c", "exec \"$0\" \"$@\""])
        .arg(program)
        .arg("serve")
        .args(args)
        .output()
        .map_err(|e| format!("systemd-run: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_owned())
    }
}

struct Paint(bool);

impl Paint {
    fn of(&self, code: &str, text: &str) -> String {
        if self.0 {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_owned()
        }
    }
}

fn welcome(status: &Status, paint: &Paint) -> String {
    let title = paint.of("1;44;97", "  xPanel  ");
    let address = paint.of("1;4;94", &status.address());
    let label = |text: &str| paint.of("2", text);
    let host = status.addresses.first().map_or("SERVER", String::as_str);
    let port = status.port;
    format!(
        "\n  {title} {release}\n\n  {open}\n\n    {address}\n\n  {code_label}         {code}\n  {print_label}  {print}\n\n  {note}\n  {closed}\n    ssh -L {port}:127.0.0.1:{port} root@{host}\n    https://127.0.0.1:{port}/#code={code}\n",
        release = label(&format!("setup {}", status.release)),
        open = paint.of("1", "Open this address in your browser:"),
        code_label = label("Code"),
        code = paint.of("1", &status.glance.code),
        print_label = label("Certificate"),
        print = status.fingerprint,
        note = label(
            "The browser warns once: this server has no public certificate yet. Compare the line above, then continue."
        ),
        closed = label(&format!(
            "No answer? Open port {port} in your provider's firewall, or go through SSH from your computer:"
        )),
    )
}

/// Shows the page's address, then each change, until the service ends.
pub async fn follow(args: &[String]) -> Result<(), String> {
    begin(args)?;
    let mut waited = 0;
    let mut status = loop {
        if let Some(status) = Status::read() {
            break status;
        }
        waited += 1;
        if waited > 60 || (waited > 4 && !active()) {
            return Err(format!(
                "The setup page did not start. See: journalctl -u {UNIT}"
            ));
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    let live = std::io::stdout().is_terminal();
    let paint = Paint(
        live && std::env::var_os("NO_COLOR").is_none()
            && std::env::var("TERM").is_ok_and(|t| t != "dumb"),
    );
    let mut out = std::io::stdout();
    let _ = writeln!(out, "{}", welcome(&status, &paint));
    let _ = writeln!(out, "  {}", said(&status.glance));
    let mut shown = status.glance.code.clone();
    let interrupted = tokio::signal::ctrl_c();
    tokio::pin!(interrupted);
    loop {
        tokio::select! {
            _ = &mut interrupted => {
                let _ = writeln!(out);
                if status.glance.running {
                    let _ = writeln!(out, "  The install goes on without this terminal. Run the same command to see it again.");
                } else {
                    let _ = Command::new("systemctl").args(["stop", UNIT]).status();
                    let _ = writeln!(out, "  The setup page is closed.{}", if status.glance.installed { "" } else { " Nothing was installed." });
                }
                return Ok(());
            }
            () = tokio::time::sleep(Duration::from_millis(700)) => {}
        }
        match Status::read() {
            Some(next) => {
                if said(&next.glance) != said(&status.glance) {
                    let _ = writeln!(out, "  {}", said(&next.glance));
                }
                if next.glance.opened && next.glance.code != shown {
                    shown.clone_from(&next.glance.code);
                    let _ = writeln!(
                        out,
                        "  For another browser or device, use the code {}",
                        paint.of("1", &next.glance.code)
                    );
                }
                status = next;
            }
            None if !Path::new(FOLDER).exists() || !active() => {
                let _ = writeln!(out, "  The setup page is closed.");
                if status.glance.installed {
                    let _ = writeln!(out, "  {}", said(&status.glance));
                }
                return Ok(());
            }
            None => {}
        }
    }
}

fn said(glance: &Glance) -> String {
    match glance {
        Glance {
            running: true,
            percent,
            ..
        } => format!("Installing: {} %", percent / 10 * 10),
        Glance {
            installed: true,
            error: None,
            panel: Some(name),
            ..
        } => format!(
            "xPanel is installed: https://whm.{name}:2087/login, user root, first password in /root/xpanel-root-password."
        ),
        Glance {
            installed: true, ..
        } => "xPanel is installed; its certificate is still missing. Go on in the browser."
            .to_owned(),
        Glance {
            error: Some(why), ..
        } => format!("The install stopped: {why}"),
        Glance { opened: true, .. } => "The page is open in the browser.".to_owned(),
        _ => "Waiting for the browser. Press Ctrl+C to close the page.".to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status() -> Status {
        Status {
            release: "0.1.260".to_owned(),
            addresses: vec!["203.0.113.10".to_owned()],
            port: 2085,
            fingerprint: "AB:CD".to_owned(),
            glance: Glance {
                code: "7K4M-92QX".to_owned(),
                opened: false,
                running: false,
                installed: false,
                panel: None,
                percent: 0,
                error: None,
            },
        }
    }

    #[test]
    fn the_terminal_shows_the_address_the_code_and_the_way_round_a_firewall() {
        let text = welcome(&status(), &Paint(false));
        for part in [
            "https://203.0.113.10:2085/#code=7K4M-92QX",
            "AB:CD",
            "ssh -L 2085:127.0.0.1:2085 root@203.0.113.10",
        ] {
            assert!(text.contains(part), "{part}");
        }
        assert!(!text.contains('\x1b'));
        assert!(welcome(&status(), &Paint(true)).contains("\x1b[1;44;97m"));
        let six = Status {
            addresses: vec!["2001:db8::10".to_owned()],
            ..status()
        };
        assert!(six.address().starts_with("https://[2001:db8::10]:2085/"));
    }

    #[test]
    fn each_state_has_its_own_words() {
        let mut glance = status().glance;
        assert!(said(&glance).starts_with("Waiting"));
        glance.opened = true;
        assert!(said(&glance).contains("open in the browser"));
        glance.running = true;
        glance.percent = 47;
        assert_eq!(said(&glance), "Installing: 40 %");
        glance.running = false;
        glance.error = Some("no route".to_owned());
        assert_eq!(said(&glance), "The install stopped: no route");
        glance.installed = true;
        glance.panel = Some("panel.example.com".to_owned());
        assert!(said(&glance).contains("certificate is still missing"));
        glance.error = None;
        assert!(said(&glance).contains("https://whm.panel.example.com:2087/login, user root"));
    }
}
