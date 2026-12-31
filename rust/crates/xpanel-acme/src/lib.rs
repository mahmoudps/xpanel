//! The one ACME client of xPanel. The agent uses it for the certificates of sites, `xpanel-ctl` for
//! that of the panel; each keeps its own account in its own folder, so a run over many sites that
//! reaches a limit of its account does not hold up the panel.
//!
//! The certificate and its key are the caller's to store: this crate returns the chain and never
//! touches one that is served.

mod account;
mod http_client;
mod keys;
mod proofs;

use std::net::IpAddr;
use std::path::PathBuf;
use std::time::Duration;

use instant_acme::{AuthorizationStatus, Identifier, NewOrder, OrderStatus, Problem, RetryPolicy};

pub use instant_acme::ChallengeType;
pub use keys::new_key;
pub use proofs::{Proof, Proofs, WebRoot};

/// The authority whose name every working resolver finds.
pub const AUTHORITY_HOST: &str = "acme-v02.api.letsencrypt.org";
/// The profile of a certificate for an address, which the authority issues for about six days.
pub const SHORT_LIVED: &str = "shortlived";
/// The directory of another authority, set in the unit of a server for trials.
const DIRECTORY_ENV: &str = "XPANEL_ACME_DIRECTORY";
/// One order: the request, the proofs, the checks of the authority and its answer.
pub const ORDER_LIMIT: Duration = Duration::from_secs(300);

/// Why an order brought no certificate.
#[derive(Debug, PartialEq, Eq)]
pub enum Error {
    /// What the authority, or the way to it, answered.
    Authority(String),
    /// The authority did not finish in time.
    Timeout,
    /// What this server could not do for the order.
    Host(String),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Authority(said) | Self::Host(said) => f.write_str(said),
            Self::Timeout => f.write_str("the certificate authority did not finish in 5 minutes"),
        }
    }
}

impl From<instant_acme::Error> for Error {
    fn from(e: instant_acme::Error) -> Self {
        match e {
            instant_acme::Error::Api(problem) => Self::Authority(words(&problem)),
            instant_acme::Error::Timeout(_) => Self::Timeout,
            other => Self::Authority(other.to_string()),
        }
    }
}

/// The authority's own words, with those for each name.
fn words(problem: &Problem) -> String {
    let own = problem.detail.as_deref().or(problem.r#type.as_deref());
    let each = problem.subproblems.iter().filter_map(|p| {
        let name = p.identifier.as_ref()?.authorized(false).to_string();
        Some(format!("{name}: {}", p.detail.as_deref()?))
    });
    own.map(str::to_owned)
        .into_iter()
        .chain(each)
        .collect::<Vec<_>>()
        .join("; ")
}

/// One certificate to order.
pub struct Request<'a> {
    /// Domain names, a wildcard as `*.example.com`, or IP addresses.
    pub names: &'a [String],
    /// The key the certificate is for, as PKCS #8 PEM; it never leaves this server.
    pub key_pem: &'a str,
    pub profile: Option<&'a str>,
}

/// An account at the authority, kept in `store`.
pub struct Engine {
    store: PathBuf,
    /// Certbot's configuration folder of releases up to 0.1.284, whose account is taken over.
    certbot: PathBuf,
    directory: String,
}

impl Engine {
    pub fn new(store: impl Into<PathBuf>, certbot: impl Into<PathBuf>) -> Self {
        let directory = std::env::var(DIRECTORY_ENV)
            .unwrap_or_else(|_| format!("https://{AUTHORITY_HOST}/directory"));
        Self {
            store: store.into(),
            certbot: certbot.into(),
            directory,
        }
    }

    /// Orders one certificate and returns its chain as PEM. What `proofs` placed is removed again
    /// however the order ends.
    pub async fn order(
        &self,
        request: &Request<'_>,
        proofs: &mut impl Proofs,
    ) -> Result<String, Error> {
        let done = tokio::time::timeout(ORDER_LIMIT, self.place_order(request, proofs)).await;
        proofs.remove().await;
        done.unwrap_or(Err(Error::Timeout))
    }

    async fn place_order(
        &self,
        request: &Request<'_>,
        proofs: &mut impl Proofs,
    ) -> Result<String, Error> {
        let csr = keys::signing_request(request.names, request.key_pem)?;
        let names: Vec<Identifier> = request
            .names
            .iter()
            .map(|name| match name.parse::<IpAddr>() {
                Ok(address) => Identifier::Ip(address),
                Err(_) => Identifier::Dns(name.clone()),
            })
            .collect();
        let mut wanted = NewOrder::new(&names);
        if let Some(profile) = request.profile {
            wanted = wanted.profile(profile);
        }
        let mut order = match self.account().await?.new_order(&wanted).await {
            Err(e) if account::unknown(&e) => {
                self.forget_account()?;
                self.account().await?.new_order(&wanted).await?
            }
            placed => placed?,
        };

        let kind = proofs.kind();
        let mut due = Vec::new();
        let mut authorizations = order.authorizations();
        while let Some(authorization) = authorizations.next().await {
            let mut authorization = authorization?;
            if authorization.status == AuthorizationStatus::Valid {
                continue;
            }
            let name = authorization.identifier().to_string();
            let Some(challenge) = authorization.challenge(kind.clone()) else {
                return Err(Error::Authority(format!(
                    "{name}: the certificate authority offers no {} check",
                    label(&kind)
                )));
            };
            let answer = challenge.key_authorization();
            due.push(Proof {
                name,
                token: challenge.token.clone(),
                answer: answer.as_str().to_owned(),
                dns_value: answer.dns_value(),
            });
        }
        if !due.is_empty() {
            proofs.place(&due).await.map_err(Error::Host)?;
            let mut authorizations = order.authorizations();
            while let Some(authorization) = authorizations.next().await {
                let mut authorization = authorization?;
                if authorization.status == AuthorizationStatus::Pending
                    && let Some(mut challenge) = authorization.challenge(kind.clone())
                {
                    challenge.set_ready().await?;
                }
            }
        }

        let waits = RetryPolicy::new()
            .initial_delay(Duration::from_secs(1))
            .backoff(1.5)
            .timeout(ORDER_LIMIT);
        if order.poll_ready(&waits).await? == OrderStatus::Invalid {
            return Err(Error::Authority(refusals(&mut order).await?));
        }
        order.finalize_csr(&csr).await?;
        Ok(order.poll_certificate(&waits).await?)
    }
}

/// Why the authority did not accept the names of an order, one after the other.
async fn refusals(order: &mut instant_acme::Order) -> Result<String, Error> {
    let mut said = Vec::new();
    let mut authorizations = order.authorizations();
    while let Some(authorization) = authorizations.next().await {
        let mut authorization = authorization?;
        let name = authorization.identifier().to_string();
        let state = authorization.refresh().await?;
        let errors = state.challenges.iter().filter_map(|c| c.error.as_ref());
        said.extend(errors.map(|problem| format!("{name}: {}", words(problem))));
    }
    if said.is_empty() {
        said.push("the certificate authority refused the order and gave no reason".to_owned());
    }
    Ok(said.join("; "))
}

fn label(kind: &ChallengeType) -> &'static str {
    match kind {
        ChallengeType::Dns01 => "DNS-01",
        _ => "HTTP-01",
    }
}
