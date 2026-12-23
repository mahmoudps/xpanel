//! `xpanel-setup`: installs xPanel from a page in the owner's browser. `xpanel-install.sh` starts it
//! from a release it verified; the terminal then shows an address and a one-time code. The page
//! measures the server, suggests every value, reviews the choices, can try the install without
//! changes, and shows it as it happens. It runs `scripts/install.sh`, the same installer as the
//! command line, and ends once the panel is open.

mod app;
mod choices;
mod front;
mod job;
mod pairing;
mod progress;
mod survey;
mod tls;

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::sync::Arc;
use std::time::Duration;

use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::service::TowerToHyperService;
use tokio::net::{TcpListener, TcpStream};
use tokio::signal::unix::{SignalKind, signal};
use tokio::sync::Semaphore;
use tokio_rustls::TlsAcceptor;

use crate::app::{App, Release, router};
use crate::front::{FOLDER, Status};

const USAGE: &str =
    "usage: xpanel-setup [serve] --release=X.Y.Z --source=DIR [--port=N] -- INSTALLER_INPUTS";
/// Free beside the panel's own ports, so the page and the panel it installs never meet.
const PORT: u16 = 2085;
const CONNECTIONS: usize = 128;
const IDLE: Duration = Duration::from_secs(60 * 60);
const IDLE_INSTALLED: Duration = Duration::from_secs(15 * 60);

struct Options {
    release: Release,
    port: u16,
}

fn parse(args: &[String]) -> Result<Options, String> {
    let split = args.iter().position(|a| a == "--").unwrap_or(args.len());
    let (own, inputs) = args.split_at(split);
    let (mut version, mut source, mut port) = (None, None, PORT);
    for arg in own {
        if let Some(value) = arg.strip_prefix("--release=") {
            version = Some(value.to_owned());
        } else if let Some(value) = arg.strip_prefix("--source=") {
            source = Some(PathBuf::from(value));
        } else if let Some(value) = arg.strip_prefix("--port=") {
            port = value
                .parse()
                .ok()
                .filter(|p| *p >= 1024)
                .ok_or("--port is a number from 1024 to 65535")?;
        } else {
            return Err(USAGE.to_owned());
        }
    }
    let source = source.ok_or(USAGE)?;
    if !source.join("scripts/install.sh").is_file()
        || !source.join("apps/ui/dist/setup.html").is_file()
    {
        return Err(format!("{} holds no release", source.display()));
    }
    Ok(Options {
        release: Release {
            version: version.ok_or(USAGE)?,
            source,
            inputs: inputs.iter().skip(1).cloned().collect(),
            password: PathBuf::from("/root/xpanel-root-password"),
        },
        port,
    })
}

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let serving = args.first().is_some_and(|a| a == "serve");
    let own = if serving { &args[1..] } else { &args[..] };
    let done = match parse(own) {
        Err(error) => Err(error),
        Ok(_) if !nix::unistd::geteuid().is_root() => Err("Run xpanel-setup as root.".to_owned()),
        Ok(options) if serving => serve(options).await,
        Ok(_) => front::follow(own).await,
    };
    match done {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("ERROR: {error}");
            ExitCode::FAILURE
        }
    }
}

async fn serve(options: Options) -> Result<(), String> {
    let port = options.port;
    let addresses: Vec<String> = survey::page_addresses()
        .iter()
        .map(ToString::to_string)
        .collect();
    let identity = tls::identity(Path::new(FOLDER), &addresses)?;
    let listener = listen(port)
        .await
        .map_err(|e| format!("port {port}: {e}"))?;
    let firewall = Firewall::open(port);
    let release = options.release.version.clone();
    let app = App::new(options.release);
    let acceptor = TlsAcceptor::from(identity.config);
    let routes = router(Arc::clone(&app));
    let slots = Arc::new(Semaphore::new(CONNECTIONS));
    let mut stop = signal(SignalKind::terminate()).map_err(|e| e.to_string())?;
    let mut beat = tokio::time::interval(Duration::from_millis(500));
    let mut shown: Option<Status> = None;
    loop {
        tokio::select! {
            _ = stop.recv() => break,
            _ = beat.tick() => {
                let status = Status {
                    release: release.clone(),
                    addresses: addresses.clone(),
                    port,
                    fingerprint: identity.fingerprint.clone(),
                    glance: app.glance(),
                };
                if app.quiet() > if status.glance.installed { IDLE_INSTALLED } else { IDLE } {
                    break;
                }
                if shown.as_ref() != Some(&status) {
                    status.write();
                    shown = Some(status);
                }
            }
            accepted = listener.accept() => {
                let Ok((stream, _)) = accepted else { continue };
                let Ok(slot) = Arc::clone(&slots).try_acquire_owned() else { continue };
                let (acceptor, routes) = (acceptor.clone(), routes.clone());
                tokio::spawn(async move {
                    answer(stream, acceptor, routes).await;
                    drop(slot);
                });
            }
        }
    }
    drop(firewall);
    Ok(())
}

async fn listen(port: u16) -> std::io::Result<TcpListener> {
    match TcpListener::bind(SocketAddr::from(([0u16; 8], port))).await {
        // A kernel without IPv6 has no `[::]` to listen on.
        Err(e) if e.kind() != std::io::ErrorKind::AddrInUse => {
            TcpListener::bind(SocketAddr::from(([0u8; 4], port))).await
        }
        other => other,
    }
}

async fn answer(stream: TcpStream, acceptor: TlsAcceptor, routes: axum::Router) {
    let _ = stream.set_nodelay(true);
    let Ok(Ok(secured)) =
        tokio::time::timeout(Duration::from_secs(10), acceptor.accept(stream)).await
    else {
        return;
    };
    let mut http = hyper::server::conn::http1::Builder::new();
    http.timer(TokioTimer::new())
        .header_read_timeout(Duration::from_secs(15));
    let _ = http
        .serve_connection(TokioIo::new(secured), TowerToHyperService::new(routes))
        .await;
}

/// The page's port in the server's own firewall, open while the page is and never saved.
struct Firewall {
    close: Option<Vec<String>>,
}

impl Firewall {
    fn open(port: u16) -> Self {
        let run = |argv: &[String]| {
            Command::new(&argv[0])
                .args(&argv[1..])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        };
        let words = |text: &str| text.split(' ').map(str::to_owned).collect::<Vec<_>>();
        let close = if run(&words("firewall-cmd --state")).is_some() {
            // Without --permanent the rule ends with the page, or with the firewall's next reload.
            run(&words(&format!("firewall-cmd --add-port={port}/tcp")))
                .map(|_| words(&format!("firewall-cmd --remove-port={port}/tcp")))
        } else if run(&words("ufw status")).is_some_and(|s| s.starts_with("Status: active")) {
            run(&words(&format!("ufw allow {port}/tcp")))
                .map(|_| words(&format!("ufw delete allow {port}/tcp")))
        } else {
            None
        };
        Self { close }
    }
}

impl Drop for Firewall {
    fn drop(&mut self) {
        if let Some(argv) = &self.close {
            let _ = Command::new(&argv[0]).args(&argv[1..]).output();
        }
    }
}
