//! Moves that change several state files at once, each published as one journaled file set:
//! an account's site addresses (with the zones, domain and mail overrides that name them), the
//! IP migration wizard, and the conversion of an addon domain into its own account.
//!
//! Address assignment follows one rule set (`resolve_account_ip_assignment`): the pool entry must
//! be one the account owner may use, a dedicated address needs a plan that allows it and nobody
//! else using it, and reserved or held addresses are never handed to a new holder.

use std::collections::{BTreeMap, BTreeSet};
use std::net::IpAddr;

use serde::Serialize;
use serde_json::{Value, json};
use xpanel_core::{
    AccountStatus, DomainKind, ErrorCode, Id, Limit, Result, ShellAccess, XpanelError,
};

use crate::MutationOptions;
use crate::atomic::now_iso_utc;
use crate::paths::Scope;
use crate::store::{StateStore, new_id};
use crate::types::{
    DnsRecordType, DnsZoneState, Domain, HomeMove, IpOwnerKind, IpReleasingHold, IpRole,
    MailIpConfig, Plan, ServerIpEntry, StoredAccount, StoredCertificate, StoredReseller,
    StoredServiceUser,
};
use crate::validate::{
    ParsedIp, assert_domain_in_plan, assert_service_user_in_plan, default_doc_root, effective_plan,
    format_ip, parse_cidr_str, validate_account_file, validate_certificate_file,
    validate_dns_zone_file, validate_domain_file, validate_home, validate_ip_pool,
    validate_mail_ip_config, validate_service_user_file, validate_stored_reseller,
    validate_username,
};

/// One state file of a file set: its path under the state root, its JSON and its mode.
pub type FileWrite = (String, Value, u32);

pub(crate) fn refused(
    code: ErrorCode,
    message: impl Into<String>,
    reason: Option<&str>,
) -> XpanelError {
    let mut err = XpanelError::new(code, message);
    err.detail.insert("stateChanged".to_owned(), json!(false));
    if let Some(reason) = reason {
        err.detail.insert("reason".to_owned(), json!(reason));
    }
    err
}

pub(crate) fn to_json<T: Serialize>(value: &T) -> Result<Value> {
    serde_json::to_value(value).map_err(|e| XpanelError::new(ErrorCode::Validation, e.to_string()))
}

/// The canonical text of an address and its family.
pub fn canonical_ip(raw: &str) -> Result<(String, u8)> {
    let ip: IpAddr = raw.trim().parse().map_err(|_| {
        refused(
            ErrorCode::Validation,
            format!(
                "invalid IP address: {}",
                raw.chars().take(64).collect::<String>()
            ),
            None,
        )
    })?;
    Ok((ip.to_string(), if ip.is_ipv4() { 4 } else { 6 }))
}

fn is(raw: Option<&str>, address: &str) -> bool {
    raw.and_then(|r| canonical_ip(r).ok())
        .is_some_and(|(a, _)| a == address)
}

/// RFC 1918, shared address space (RFC 6598) and IPv6 unique local addresses.
pub fn is_private_address(address: &str) -> bool {
    match address.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => {
            let [a, b, ..] = v4.octets();
            a == 10
                || (a == 172 && (16..=31).contains(&b))
                || (a == 192 && b == 168)
                || (a == 100 && (64..=127).contains(&b))
        }
        Ok(IpAddr::V6(v6)) => v6.segments()[0] & 0xfe00 == 0xfc00,
        Err(_) => false,
    }
}

fn hosting_address(address: &str) -> Result<()> {
    let unusable = match address.parse::<IpAddr>() {
        Ok(IpAddr::V4(v4)) => {
            let [a, b, ..] = v4.octets();
            a == 0 || a == 127 || (a == 169 && b == 254) || a >= 224
        }
        Ok(IpAddr::V6(v6)) => {
            v6.is_unspecified()
                || v6.is_loopback()
                || v6.segments()[0] & 0xffc0 == 0xfe80
                || v6.segments()[0] & 0xff00 == 0xff00
        }
        Err(_) => true,
    };
    if unusable {
        return Err(refused(
            ErrorCode::Validation,
            "IP address cannot be assigned for hosting",
            None,
        ));
    }
    Ok(())
}

fn account_addresses(account: &StoredAccount) -> Vec<&str> {
    let mut out = vec![account.ipv4.as_str()];
    out.extend(account.ipv6.as_deref());
    out.extend(account.extra_ips.iter().flatten().map(String::as_str));
    out
}

/// Release holds an applied generation makes safe to clear, as `(entry id, since)`: the account
/// that left the address is gone or terminating, or no longer uses it and has every address it
/// uses now bound on the host (`bound` holds canonical addresses).
pub fn releasable_holds(
    pool: &[ServerIpEntry],
    accounts: &[StoredAccount],
    bound: &BTreeSet<String>,
) -> Vec<(String, String)> {
    pool.iter()
        .filter_map(|entry| {
            let hold = entry.releasing.as_ref()?;
            if let Some(account) = accounts
                .iter()
                .find(|a| a.id == hold.account_id && a.status != AccountStatus::Terminating)
            {
                let uses: Vec<String> = account_addresses(account)
                    .into_iter()
                    .filter_map(|raw| canonical_ip(raw).ok().map(|(a, _)| a))
                    .collect();
                if uses.contains(&entry.address) || uses.iter().any(|a| !bound.contains(a)) {
                    return None;
                }
            }
            Some((entry.id.clone(), hold.since.clone()))
        })
        .collect()
}

/// What an address assignment is checked against.
pub struct IpContext<'a> {
    /// Absent for a new-account preview; reads never allocate an account ID.
    pub account_id: Option<&'a str>,
    pub owner_id: Option<&'a str>,
    pub plan_dedicated_ip: bool,
    pub reseller: Option<&'a StoredReseller>,
    pub pool: &'a [ServerIpEntry],
    pub accounts: &'a [StoredAccount],
    pub domains: &'a [Domain],
    pub mail: Option<&'a MailIpConfig>,
}

/// `shared`, or `dedicated` with an optional pool entry ID.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum IpAssignment {
    Shared,
    Dedicated(Option<Id>),
}

#[derive(Debug, Clone, Default)]
pub struct IpRequest {
    pub assignment: Option<IpAssignment>,
    pub ipv4: Option<String>,
    /// `Some(None)` removes the IPv6 address; `None` leaves it out of the request.
    pub ipv6: Option<Option<String>>,
    pub extra_ips: Option<Vec<String>>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedIps {
    pub ipv4: String,
    pub ipv6: Option<Option<String>>,
    pub extra_ips: Option<Vec<String>>,
}

impl IpContext<'_> {
    fn references(&self, address: &str) -> bool {
        let other = |id: &str| Some(id) != self.account_id;
        if self.accounts.iter().any(|a| {
            other(&a.id)
                && account_addresses(a)
                    .into_iter()
                    .any(|r| is(Some(r), address))
        }) {
            return true;
        }
        if self.domains.iter().any(|d| {
            other(&d.account_id)
                && (is(d.ipv4.as_deref(), address) || is(d.ipv6.as_deref(), address))
        }) {
            return true;
        }
        let Some(mail) = self.mail else {
            return false;
        };
        is(mail.default_ipv4.as_deref(), address)
            || is(mail.default_ipv6.as_deref(), address)
            || mail.domain_overrides.iter().any(|o| {
                !self.domains.iter().any(|d| {
                    Some(d.account_id.as_str()) == self.account_id && d.name == o.domain_name
                }) && (is(o.ipv4.as_deref(), address) || is(o.ipv6.as_deref(), address))
            })
    }

    fn can_use(&self, entry: &ServerIpEntry) -> bool {
        if entry.role == IpRole::Mail {
            return false;
        }
        match entry.owner_kind {
            IpOwnerKind::Account => entry.owner_id.as_deref() == self.account_id,
            IpOwnerKind::Reseller => entry.owner_id.as_deref() == self.owner_id,
            IpOwnerKind::Root => {
                self.owner_id.is_none()
                    || (entry.role == IpRole::Shared && entry.is_primary)
                    || self.reseller.is_some_and(|r| {
                        r.delegated_ips
                            .iter()
                            .any(|raw| is(Some(raw), &entry.address))
                    })
            }
        }
    }

    /// The account already holds the address, so a hold or reservation added later never strands it.
    fn held_by_target(&self, address: &str) -> bool {
        self.account_id.is_some_and(|id| {
            self.accounts.iter().any(|a| {
                a.id == id
                    && account_addresses(a)
                        .into_iter()
                        .any(|r| is(Some(r), address))
            })
        })
    }

    /// Reserved entries are never offered; a release hold keeps the address for the account that left it.
    fn offered(&self, entry: &ServerIpEntry) -> bool {
        entry.reserved != Some(true)
            && entry
                .releasing
                .as_ref()
                .is_none_or(|h| Some(h.account_id.as_str()) == self.account_id)
    }

    fn assigned(&self, raw: &str, version: Option<u8>) -> Result<String> {
        let (address, family) = canonical_ip(raw)?;
        if version.is_some_and(|v| v != family) {
            return Err(refused(
                ErrorCode::Validation,
                "address family does not match requested assignment",
                None,
            ));
        }
        hosting_address(&address)?;
        let entry = self
            .pool
            .iter()
            .find(|e| e.address == address)
            .filter(|e| self.can_use(e))
            .ok_or_else(|| {
                refused(
                    ErrorCode::Forbidden,
                    "IP is not in the account owner's assignable server pool",
                    None,
                )
            })?;
        if !self.held_by_target(&address) {
            if entry.reserved == Some(true) {
                return Err(refused(
                    ErrorCode::Forbidden,
                    "IP is reserved",
                    Some("ip_reserved"),
                ));
            }
            // Behind 1:1 NAT a private address without its public mapping would publish an unreachable address.
            if entry.public_address.is_none()
                && is_private_address(&address)
                && self.pool.iter().any(|e| e.public_address.is_some())
            {
                return Err(refused(
                    ErrorCode::PreconditionFailed,
                    "the public NAT address of this private address is unknown",
                    Some("nat_mapping_unknown"),
                ));
            }
            if !self.offered(entry) {
                return Err(refused(
                    ErrorCode::Conflict,
                    "IP is held until its previous site has left it",
                    Some("ip_releasing"),
                ));
            }
        }
        if entry.role == IpRole::Dedicated {
            if !self.plan_dedicated_ip {
                return Err(refused(
                    ErrorCode::Forbidden,
                    "the hosting plan does not permit a dedicated IP",
                    None,
                ));
            }
            if self.references(&address) {
                return Err(refused(
                    ErrorCode::Conflict,
                    "dedicated IP is already reserved",
                    None,
                ));
            }
        }
        Ok(address)
    }

    /// The reseller's main shared IPv4 when it has one, otherwise the server default.
    fn default_shared_ipv4(&self) -> Option<&ServerIpEntry> {
        match self.reseller.and_then(|r| r.shared_ip.as_deref()) {
            Some(shared) => self.pool.iter().find(|e| {
                is(Some(shared), &e.address) && e.version == 4 && e.role == IpRole::Shared
            }),
            None => self.pool.iter().find(|e| {
                e.version == 4
                    && e.is_primary
                    && e.role == IpRole::Shared
                    && e.owner_kind == IpOwnerKind::Root
            }),
        }
    }

    /// Entries offered to this owner and unused by accounts, domains or mail.
    pub fn unallocated_dedicated(&self) -> impl Iterator<Item = &ServerIpEntry> {
        self.pool.iter().filter(|e| {
            self.plan_dedicated_ip
                && e.role == IpRole::Dedicated
                && self.can_use(e)
                && self.offered(e)
                && !self.references(&e.address)
        })
    }

    fn assert_reseller(&self) -> Result<()> {
        if self.owner_id.is_some() && self.reseller.map(|r| r.id.as_str()) != self.owner_id {
            return Err(refused(
                ErrorCode::Forbidden,
                "account reseller context is unavailable",
                None,
            ));
        }
        Ok(())
    }
}

/// The addresses an account gets for `request`. Run on state read under the same revision the
/// result is saved at; the saved account is the only reservation record.
pub fn resolve_account_ip_assignment(request: &IpRequest, ctx: &IpContext) -> Result<ResolvedIps> {
    ctx.assert_reseller()?;
    if request.assignment.is_some() && request.ipv4.is_some() {
        return Err(refused(
            ErrorCode::Validation,
            "IP assignment mode cannot be combined with a literal IPv4",
            None,
        ));
    }
    let ipv4 = match (&request.ipv4, &request.assignment) {
        (Some(literal), _) => ctx.assigned(literal, Some(4))?,
        (None, Some(IpAssignment::Dedicated(pool_id))) => {
            if !ctx.plan_dedicated_ip {
                return Err(refused(
                    ErrorCode::Forbidden,
                    "the hosting plan does not permit a dedicated IP",
                    None,
                ));
            }
            let entry = match pool_id {
                Some(id) => ctx
                    .pool
                    .iter()
                    .find(|e| &e.id == id)
                    .filter(|e| e.version == 4 && e.role == IpRole::Dedicated && ctx.can_use(e))
                    .ok_or_else(|| {
                        refused(
                            ErrorCode::Forbidden,
                            "dedicated IP selection is unavailable to this owner",
                            None,
                        )
                    })?,
                None => ctx
                    .unallocated_dedicated()
                    .find(|e| e.version == 4)
                    .ok_or_else(|| {
                        refused(
                            ErrorCode::PreconditionFailed,
                            "no unallocated dedicated IPv4 is available",
                            Some("dedicated_ipv4_unavailable"),
                        )
                    })?,
            };
            ctx.assigned(&entry.address, Some(4))?
        }
        (None, _) => {
            let entry = ctx.default_shared_ipv4().ok_or_else(|| {
                refused(
                    ErrorCode::PreconditionFailed,
                    "no default shared IPv4 is configured",
                    Some("shared_ipv4_unavailable"),
                )
            })?;
            ctx.assigned(&entry.address, Some(4))?
        }
    };
    let ipv6 = match &request.ipv6 {
        None => None,
        Some(None) => Some(None),
        Some(Some(raw)) => Some(Some(ctx.assigned(raw, Some(6))?)),
    };
    let extra_ips = match &request.extra_ips {
        None => None,
        Some(list) => {
            if list.len() > 64 {
                return Err(refused(
                    ErrorCode::Validation,
                    "extraIps must have at most 64 addresses",
                    None,
                ));
            }
            Some(
                list.iter()
                    .map(|raw| ctx.assigned(raw, None))
                    .collect::<Result<Vec<_>>>()?,
            )
        }
    };
    let mut values = vec![ipv4.as_str()];
    values.extend(ipv6.iter().flatten().map(String::as_str));
    values.extend(extra_ips.iter().flatten().map(String::as_str));
    if values.iter().collect::<BTreeSet<_>>().len() != values.len() {
        return Err(refused(
            ErrorCode::Validation,
            "an account address cannot be repeated",
            None,
        ));
    }
    Ok(ResolvedIps {
        ipv4,
        ipv6,
        extra_ips,
    })
}

/// One account's site address change of a batch.
#[derive(Debug, Clone)]
pub struct IpChange {
    pub account_id: Id,
    pub ipv4: Option<String>,
    pub ipv6: Option<Option<String>>,
}

#[derive(Debug, Clone)]
pub struct IpChangeResult {
    pub account: StoredAccount,
    /// Addresses the account left that stay held until the host has moved off them.
    pub held: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct IpMove {
    pub from: String,
    pub to: String,
}

/// A zone's file: in its account's folder, or the server scope when no account owns it.
fn zone_rel(accounts: &[StoredAccount], zone: &DnsZoneState) -> Result<String> {
    let Some(id) = zone.account_id.as_deref() else {
        return Ok(crate::paths::zone(Scope::Server, &zone.name));
    };
    let owner = accounts
        .iter()
        .find(|a| a.id == id)
        .ok_or_else(|| refused(ErrorCode::NotFound, "zone owner not found", None))?;
    Ok(crate::paths::zone(
        Scope::Account(&owner.username),
        &zone.name,
    ))
}

/// The saved facts an address change is planned against; a batch updates it as it goes.
struct IpState {
    plans: Vec<Plan>,
    accounts: Vec<StoredAccount>,
    domains: Vec<Domain>,
    mail: Option<MailIpConfig>,
    resellers: Vec<StoredReseller>,
    zones: Vec<DnsZoneState>,
    pool: Vec<ServerIpEntry>,
}

/// A record with the addresses it names put through `moved`: those of an A or AAAA record and of
/// a sender policy (SPF).
pub fn record_moved(
    record: &crate::types::DnsRecord,
    moved: impl Fn(&str) -> String,
) -> crate::types::DnsRecord {
    let content = match record.r#type {
        DnsRecordType::A | DnsRecordType::Aaaa => moved(&record.content),
        DnsRecordType::Txt => sender_policy_moved(&record.content, moved),
        _ => record.content.clone(),
    };
    crate::types::DnsRecord {
        content,
        ..record.clone()
    }
}

/// A sender policy (SPF) with each address it names put through `moved`; any other text as it is.
pub fn sender_policy_moved(content: &str, moved: impl Fn(&str) -> String) -> String {
    if !content.trim_start_matches('"').starts_with("v=spf1 ") {
        return content.to_owned();
    }
    content
        .split(' ')
        .map(|term| {
            let bare = term.trim_end_matches('"');
            for tag in ["ip4:", "ip6:"] {
                if let Some((qualifier, ip)) = bare.split_once(tag) {
                    return format!("{qualifier}{tag}{}{}", moved(ip), &term[bare.len()..]);
                }
            }
            term.to_owned()
        })
        .collect::<Vec<_>>()
        .join(" ")
}

impl IpState {
    fn plan_of(&self, account: &StoredAccount) -> Result<Plan> {
        let plan = self
            .plans
            .iter()
            .find(|p| p.id == account.plan_id)
            .ok_or_else(|| refused(ErrorCode::NotFound, "referenced plan not found", None))?;
        Ok(effective_plan(plan, account))
    }

    fn reseller_of(&self, account: &StoredAccount) -> Option<&StoredReseller> {
        let owner = account.owner_id.as_deref()?;
        self.resellers.iter().find(|r| r.id == owner)
    }

    fn check(&self, account: &StoredAccount, request: &IpRequest) -> Result<ResolvedIps> {
        let plan = self.plan_of(account)?;
        resolve_account_ip_assignment(
            request,
            &IpContext {
                account_id: Some(&account.id),
                owner_id: account.owner_id.as_deref(),
                plan_dedicated_ip: plan.dedicated_ip,
                reseller: self.reseller_of(account),
                pool: &self.pool,
                accounts: &self.accounts,
                domains: &self.domains,
                mail: self.mail.as_ref(),
            },
        )
    }

    /// Zone, domain and mail rewrites of one address map; only changed files are returned.
    /// `scope` limits the rewrite to one account's zones, domains and mail overrides; without it
    /// every zone, domain and the server-wide mail defaults move too.
    fn remap(
        &mut self,
        map: &BTreeMap<String, Option<String>>,
        scope: Option<&StoredAccount>,
        add_aaaa: Option<(&str, &str)>,
        files: &mut BTreeMap<String, (Value, u32)>,
    ) -> Result<()> {
        let swap = |raw: &str| -> Option<String> {
            match canonical_ip(raw) {
                Ok((a, _)) => match map.get(&a) {
                    Some(next) => next.clone(),
                    None => Some(raw.to_owned()),
                },
                Err(_) => Some(raw.to_owned()),
            }
        };
        let scoped =
            |account_id: Option<&str>| scope.is_none_or(|a| account_id == Some(a.id.as_str()));
        for zone in self
            .zones
            .iter_mut()
            .filter(|z| scoped(z.account_id.as_deref()))
        {
            let mut records = Vec::with_capacity(zone.records.len());
            for record in &zone.records {
                if record.r#type == DnsRecordType::Txt && scope.is_none() {
                    // One account's move leaves the server's sending address where it is.
                    records.push(record_moved(record, |ip| {
                        swap(ip).unwrap_or_else(|| ip.to_owned())
                    }));
                } else if !matches!(record.r#type, DnsRecordType::A | DnsRecordType::Aaaa) {
                    records.push(record.clone());
                } else if let Some(content) = swap(&record.content) {
                    records.push(crate::types::DnsRecord {
                        content,
                        ..record.clone()
                    });
                }
            }
            if let Some((ipv4, ipv6)) = add_aaaa {
                let names: Vec<_> = records
                    .iter()
                    .filter(|r| r.r#type == DnsRecordType::A && r.content == ipv4)
                    .filter(|a| {
                        !records
                            .iter()
                            .any(|r| r.r#type == DnsRecordType::Aaaa && r.name == a.name)
                    })
                    .cloned()
                    .collect();
                for a in names {
                    records.push(crate::types::DnsRecord {
                        id: new_id(),
                        r#type: DnsRecordType::Aaaa,
                        content: ipv6.to_owned(),
                        ..a
                    });
                }
            }
            if records != zone.records {
                zone.records = records;
                // A secondary name server takes the new records only with a newer serial.
                zone.serial = zone.serial.saturating_add(1);
                *zone = validate_dns_zone_file(zone)?;
                files.insert(zone_rel(&self.accounts, zone)?, (to_json(&*zone)?, 0o600));
            }
        }
        let owners: BTreeMap<Id, StoredAccount> = self
            .accounts
            .iter()
            .map(|a| (a.id.clone(), a.clone()))
            .collect();
        for domain in self
            .domains
            .iter_mut()
            .filter(|d| scoped(Some(&d.account_id)))
        {
            let ipv4 = domain.ipv4.as_deref().and_then(swap);
            let ipv6 = domain.ipv6.as_deref().and_then(swap);
            if ipv4 == domain.ipv4 && ipv6 == domain.ipv6 {
                continue;
            }
            let account = owners
                .get(&domain.account_id)
                .ok_or_else(|| refused(ErrorCode::NotFound, "domain owner not found", None))?;
            domain.ipv4 = ipv4;
            domain.ipv6 = ipv6;
            *domain = validate_domain_file(domain, account)?;
            files.insert(
                crate::paths::account_domain(&account.username, &domain.name),
                (to_json(&*domain)?, 0o600),
            );
        }
        if let Some(mail) = &self.mail {
            let own: Option<BTreeSet<&str>> = scope.map(|a| {
                self.domains
                    .iter()
                    .filter(|d| d.account_id == a.id)
                    .map(|d| d.name.as_str())
                    .collect()
            });
            let mut next = mail.clone();
            next.domain_overrides = mail
                .domain_overrides
                .iter()
                .filter_map(|o| {
                    if own
                        .as_ref()
                        .is_some_and(|own| !own.contains(o.domain_name.as_str()))
                    {
                        return Some(o.clone());
                    }
                    let mut o = o.clone();
                    o.ipv4 = o.ipv4.as_deref().and_then(swap);
                    o.ipv6 = o.ipv6.as_deref().and_then(swap);
                    (o.ipv4.is_some() || o.ipv6.is_some() || o.helo_hostname.is_some()).then_some(o)
                })
                .collect();
            if scope.is_none() {
                next.default_ipv4 = mail.default_ipv4.as_deref().and_then(swap);
                next.default_ipv6 = mail.default_ipv6.as_deref().and_then(swap);
            }
            if &next != mail {
                let next = validate_mail_ip_config(&next)?;
                files.insert(
                    crate::paths::server_record(crate::paths::ServerRecord::MailIps),
                    (to_json(&next)?, 0o600),
                );
                self.mail = Some(next);
            }
        }
        Ok(())
    }

    /// Plans one account's move and updates the state in place, so a batch sees its own earlier moves.
    fn plan_change(
        &mut self,
        account: &StoredAccount,
        ipv4: Option<&str>,
        ipv6: Option<Option<&str>>,
        files: &mut BTreeMap<String, (Value, u32)>,
    ) -> Result<IpChangeResult> {
        let request = IpRequest {
            ipv4: Some(ipv4.unwrap_or(&account.ipv4).to_owned()),
            ipv6: match ipv6 {
                Some(v) => Some(v.map(str::to_owned)),
                None => account.ipv6.clone().map(Some),
            },
            extra_ips: account.extra_ips.clone(),
            assignment: None,
        };
        let next = self.check(account, &request)?;
        let old_v6 = account.ipv6.clone();
        let new_v6 = next.ipv6.clone().unwrap_or_else(|| old_v6.clone());
        let mut map = BTreeMap::new();
        if next.ipv4 != account.ipv4 {
            map.insert(canonical_ip(&account.ipv4)?.0, Some(next.ipv4.clone()));
        }
        if let Some(old) = &old_v6
            && Some(old) != new_v6.as_ref()
        {
            map.insert(canonical_ip(old)?.0, new_v6.clone());
        }
        if map.is_empty() && (old_v6.is_some() || new_v6.is_none()) {
            return Ok(IpChangeResult {
                account: account.clone(),
                held: Vec::new(),
            });
        }
        let next_account = validate_account_file(&StoredAccount {
            ipv4: next.ipv4.clone(),
            ipv6: new_v6.clone(),
            ..account.clone()
        })?;
        let add_aaaa = match (&old_v6, &new_v6) {
            (None, Some(v6)) => Some((next_account.ipv4.as_str(), v6.as_str())),
            _ => None,
        };
        self.remap(&map, Some(account), add_aaaa, files)?;
        let before: BTreeSet<&str> = account_addresses(account).into_iter().collect();
        let after: BTreeSet<&str> = account_addresses(&next_account).into_iter().collect();
        let since = now_iso_utc();
        let mut held = Vec::new();
        let mut pool = self.pool.clone();
        for entry in &mut pool {
            let (was, is_now) = (
                before.contains(entry.address.as_str()),
                after.contains(entry.address.as_str()),
            );
            if was && !is_now && entry.role != IpRole::Shared {
                held.push(entry.address.clone());
                entry.releasing = Some(IpReleasingHold {
                    account_id: account.id.clone(),
                    since: since.clone(),
                });
            } else if is_now
                && entry
                    .releasing
                    .as_ref()
                    .is_some_and(|h| h.account_id == account.id)
            {
                entry.releasing = None;
            }
        }
        self.pool = validate_ip_pool(&pool)?;
        files.insert(
            crate::paths::account_file(&next_account.username),
            (to_json(&next_account)?, 0o600),
        );
        files.insert(
            crate::paths::server_record(crate::paths::ServerRecord::IpPool),
            (to_json(&self.pool)?, 0o600),
        );
        for a in &mut self.accounts {
            if a.id == next_account.id {
                *a = next_account.clone();
            }
        }
        Ok(IpChangeResult {
            account: next_account,
            held,
        })
    }
}

/// The first address of an IPv6 range no pool entry or account uses, after its subnet-router address.
/// shortcut: looks at 65536 addresses, enough for one server's accounts; more needs an index.
fn next_range_address(cidr: &str, used: &BTreeSet<String>) -> Option<String> {
    let range = parse_cidr_str(cidr).filter(|c| c.version == 6)?;
    let last = u128::MAX.checked_shr(u32::from(range.prefix)).unwrap_or(0);
    (1..=last.min(65_536))
        .map(|offset| {
            format_ip(ParsedIp {
                version: 6,
                value: range.value + offset,
            })
        })
        .find(|address| !used.contains(address))
}

fn file_list(files: BTreeMap<String, (Value, u32)>) -> Vec<FileWrite> {
    files
        .into_iter()
        .map(|(rel, (v, mode))| (rel, v, mode))
        .collect()
}

/// The source of a conversion: the reviewed addon domain, the new account's name and plan.
#[derive(Debug, Clone)]
pub struct AddonConversion {
    pub source_account_id: Id,
    pub domain_id: Id,
    pub username: String,
    pub plan_id: Id,
    pub contact_email: String,
    pub shell: ShellAccess,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConvertedAddon {
    pub account: StoredAccount,
    pub domains: Vec<String>,
    pub service_users: Vec<String>,
    pub zones: Vec<String>,
    pub certificates: Vec<String>,
}

/// The addon domain and every subdomain or alias that hangs off it by `parentId`.
pub fn addon_subtree<'a>(domains: &'a [Domain], addon: &'a Domain) -> Vec<&'a Domain> {
    let mut moved = vec![addon];
    let mut i = 0;
    while i < moved.len() {
        let parent = moved[i].id.clone();
        for d in domains {
            if d.parent_id.as_deref() == Some(parent.as_str())
                && !moved.iter().any(|m| m.id == d.id)
            {
                moved.push(d);
            }
        }
        i += 1;
    }
    moved
}

impl StateStore {
    /// Publishes several state files as one journaled change: every write and removal lands, or
    /// the journal restores each preimage. `created_dirs` are new directories the change makes.
    pub fn apply_file_set(
        &self,
        op: &str,
        writes: &[FileWrite],
        removes: &[String],
        created_dirs: &[String],
        opts: &MutationOptions,
    ) -> Result<()> {
        let mut created: Vec<String> = created_dirs.to_vec();
        let mut backups: Vec<&str> = Vec::new();
        for rel in writes.iter().map(|(rel, _, _)| rel).chain(removes) {
            if self.path_for(rel)?.exists() {
                backups.push(rel);
            } else if !created
                .iter()
                .any(|dir| rel.starts_with(&format!("{dir}/")))
            {
                created.push(rel.clone());
            }
        }
        self.run_locked_mutation_value(op, opts, |lease| {
            lease.record_intent(op, created, &backups)?;
            let result = writes
                .iter()
                .try_for_each(|(rel, v, mode)| {
                    self.path_for(rel)
                        .and_then(|p| lease.write_state_json(&p, v, *mode))
                })
                .and_then(|()| {
                    removes.iter().try_for_each(|rel| {
                        self.path_for(rel)
                            .and_then(|p| lease.remove_state_path(&p))
                            .map(|_| ())
                    })
                });
            if let Err(err) = result {
                let _ = lease.rollback_intent();
                return Err(err);
            }
            Ok(())
        })?;
        Ok(())
    }

    /// The current revision is the CAS base when the caller set none: the change is planned on
    /// state read outside the writer lock, so it must land on that same revision.
    pub(crate) fn pinned(&self, opts: &MutationOptions) -> Result<MutationOptions> {
        Ok(MutationOptions {
            expected_revision: match opts.expected_revision {
                Some(rev) => Some(rev),
                None => Some(self.authority()?.revision),
            },
            ..opts.clone()
        })
    }

    fn read_ip_state(&self) -> Result<IpState> {
        Ok(IpState {
            plans: self.list_plans(None)?,
            accounts: self.list_stored_accounts(None)?,
            domains: self.list_domains(None)?,
            mail: self.get_mail_ip_config()?,
            resellers: self.list_stored_resellers()?,
            zones: self.list_zones(None)?,
            pool: self.get_ip_pool()?,
        })
    }

    /// The addresses a new account of `owner_id` on `plan_id` gets for `request`.
    pub fn resolve_new_account_ips(
        &self,
        owner_id: Option<&str>,
        plan_id: &str,
        request: &IpRequest,
    ) -> Result<ResolvedIps> {
        let st = self.read_ip_state()?;
        let plan = st
            .plans
            .iter()
            .find(|p| p.id == plan_id)
            .ok_or_else(|| refused(ErrorCode::NotFound, "referenced plan not found", None))?;
        resolve_account_ip_assignment(
            request,
            &IpContext {
                account_id: None,
                owner_id,
                plan_dedicated_ip: plan.dedicated_ip,
                reseller: owner_id.and_then(|o| st.resellers.iter().find(|r| r.id == o)),
                pool: &st.pool,
                accounts: &st.accounts,
                domains: &st.domains,
                mail: st.mail.as_ref(),
            },
        )
    }

    /// Advisory desired-state view of what a new account on `plan_id` could be given; creation
    /// repeats the selection on the state it saves.
    pub fn account_ip_allocation(&self, plan_id: &str, owner_id: Option<&str>) -> Result<Value> {
        let st = self.read_ip_state()?;
        let plan = st
            .plans
            .iter()
            .find(|p| p.id == plan_id)
            .ok_or_else(|| refused(ErrorCode::NotFound, "referenced plan not found", None))?;
        let ctx = IpContext {
            account_id: None,
            owner_id,
            plan_dedicated_ip: plan.dedicated_ip,
            reseller: owner_id.and_then(|o| st.resellers.iter().find(|r| r.id == o)),
            pool: &st.pool,
            accounts: &st.accounts,
            domains: &st.domains,
            mail: st.mail.as_ref(),
        };
        ctx.assert_reseller()?;
        let unallocated: Vec<Value> = ctx
            .unallocated_dedicated()
            .map(|e| json!({ "poolId": e.id, "address": e.address, "version": e.version }))
            .collect();
        Ok(json!({
            "scope": "desired-state",
            "hostBinding": "unverified",
            "defaultSharedIpv4": ctx
                .default_shared_ipv4()
                .map(|e| json!({ "poolId": e.id, "address": e.address })),
            "dedicated": {
                "entitled": plan.dedicated_ip,
                "count": unallocated.len(),
                "unallocated": unallocated,
            },
        }))
    }

    /// Change a Site's IP Address, for one account or many: every listed account moves in one
    /// journaled change with its A/AAAA records, domain overrides and mail overrides. A dedicated
    /// address an account leaves is held for it. Any refusal refuses the whole batch and names the
    /// account it stopped at.
    pub fn change_account_ips(
        &self,
        changes: &[IpChange],
        opts: &MutationOptions,
    ) -> Result<Vec<IpChangeResult>> {
        if changes.is_empty() || changes.len() > 256 {
            return Err(refused(
                ErrorCode::Validation,
                "list 1 to 256 account IP changes",
                None,
            ));
        }
        let ids: BTreeSet<&str> = changes.iter().map(|c| c.account_id.as_str()).collect();
        if ids.len() != changes.len() {
            return Err(refused(
                ErrorCode::Validation,
                "an account appears once per batch",
                None,
            ));
        }
        let opts = self.pinned(opts)?;
        let mut st = self.read_ip_state()?;
        let mut files = BTreeMap::new();
        let mut results = Vec::with_capacity(changes.len());
        for change in changes {
            let account = st
                .accounts
                .iter()
                .find(|a| a.id == change.account_id)
                .cloned()
                .ok_or_else(|| refused(ErrorCode::NotFound, "account not found", None))?;
            let planned = st
                .plan_change(
                    &account,
                    change.ipv4.as_deref(),
                    change.ipv6.as_ref().map(Option::as_deref),
                    &mut files,
                )
                .map_err(|mut err| {
                    err.detail.insert("accountId".to_owned(), json!(account.id));
                    err.detail
                        .insert("username".to_owned(), json!(account.username));
                    err.detail.insert("stateChanged".to_owned(), json!(false));
                    err
                })?;
            results.push(planned);
        }
        if !files.is_empty() {
            self.apply_file_set("change-account-ips", &file_list(files), &[], &[], &opts)?;
        }
        Ok(results)
    }

    /// Stops an account, whose mail then waits, for the time its home directory moves to `to`.
    pub fn begin_home_move(&self, id: &str, to: &str) -> Result<StoredAccount> {
        self.begin_move(id, to, None, "Moving to another home directory")
    }

    /// The stop of [`Self::begin_home_move`]; `username` is the name the account takes with the
    /// home, when it takes one.
    pub(crate) fn begin_move(
        &self,
        id: &str,
        to: &str,
        username: Option<&str>,
        reason: &str,
    ) -> Result<StoredAccount> {
        let opts = self.pinned(&MutationOptions::default())?;
        let mut account = self
            .get_account_by_id(id)?
            .ok_or_else(|| refused(ErrorCode::NotFound, "account not found", None))?;
        if account.status == AccountStatus::Terminating
            || account.home_move.is_some()
            || account.trash.is_some()
        {
            return Err(refused(
                ErrorCode::Conflict,
                "another account operation is in progress",
                Some("account_busy"),
            ));
        }
        account.home_move = Some(HomeMove {
            to: to.to_owned(),
            username: username.map(str::to_owned),
            resume_status: account.status,
            resume_reason: account.suspend_reason.clone(),
            resume_suspended_at: account.suspended_at.clone(),
        });
        account.status = AccountStatus::Suspended;
        account
            .suspend_reason
            .get_or_insert_with(|| reason.to_owned());
        account.suspended_at.get_or_insert_with(now_iso_utc);
        let account = validate_account_file(&account)?;
        let file = (
            crate::paths::account_file(&account.username),
            to_json(&account)?,
            0o600,
        );
        self.apply_file_set("begin-home-move", &[file], &[], &[], &opts)?;
        Ok(account)
    }

    /// Ends a home move: the account returns to the state it was in, and when its files arrived it
    /// and its document roots take the new home.
    pub fn end_home_move(&self, id: &str, arrived: bool) -> Result<StoredAccount> {
        let opts = self.pinned(&MutationOptions::default())?;
        let mut account = self
            .get_account_by_id(id)?
            .ok_or_else(|| refused(ErrorCode::NotFound, "account not found", None))?;
        let Some(home_move) = account.home_move.take() else {
            return Ok(account);
        };
        let from = format!("{}/", account.home);
        account.status = home_move.resume_status;
        account.suspend_reason = home_move.resume_reason;
        account.suspended_at = home_move.resume_suspended_at;
        account.held_username = home_move.username;
        let mut files = BTreeMap::new();
        if arrived {
            account.home = home_move.to;
            for mut domain in self.list_domains(Some(id))? {
                let mut moved = false;
                for root in
                    std::iter::once(&mut domain.doc_root).chain(domain.wildcard_doc_root.as_mut())
                {
                    if let Some(rest) = root.strip_prefix(&from) {
                        *root = format!("{}/{rest}", account.home);
                        moved = true;
                    }
                }
                if moved {
                    let rel = crate::paths::account_domain(&account.username, &domain.name);
                    files.insert(rel, (to_json(&domain)?, 0o600));
                }
            }
        }
        let account = validate_account_file(&account)?;
        let rel = crate::paths::account_file(&account.username);
        files.insert(rel, (to_json(&account)?, 0o600));
        self.apply_file_set("end-home-move", &file_list(files), &[], &[], &opts)?;
        Ok(account)
    }

    /// Gives the earlier user name of an account free, once the change of it stands or is back.
    pub fn release_username(&self, id: &str) -> Result<()> {
        let opts = self.pinned(&MutationOptions::default())?;
        let Some(mut account) = self.get_account_by_id(id)? else {
            return Ok(());
        };
        if account.held_username.take().is_none() {
            return Ok(());
        }
        let file = (
            crate::paths::account_file(&account.username),
            to_json(&account)?,
            0o600,
        );
        self.apply_file_set("release-username", &[file], &[], &[], &opts)?;
        Ok(())
    }

    /// Gives an account the next free address of an IPv6 range its owner may use: the address joins
    /// the pool on the default interface and takes AAAA records beside the account's A records.
    pub fn assign_account_ipv6_from_range(
        &self,
        account_id: &str,
        range_id: &str,
        opts: &MutationOptions,
    ) -> Result<(IpChangeResult, ServerIpEntry)> {
        let opts = self.pinned(opts)?;
        let mut st = self.read_ip_state()?;
        let account = st
            .accounts
            .iter()
            .find(|a| a.id == account_id)
            .cloned()
            .ok_or_else(|| refused(ErrorCode::NotFound, "account not found", None))?;
        let range = self
            .get_ipv6_ranges()?
            .into_iter()
            .find(|r| r.id == range_id)
            .ok_or_else(|| refused(ErrorCode::NotFound, "IPv6 range not found", None))?;
        let allowed = match range.owner_kind {
            IpOwnerKind::Root => true,
            IpOwnerKind::Reseller => range.owner_id == account.owner_id,
            IpOwnerKind::Account => range.owner_id.as_deref() == Some(account.id.as_str()),
        };
        if !allowed {
            return Err(refused(
                ErrorCode::Forbidden,
                "the IPv6 range belongs to another owner",
                None,
            ));
        }
        let default_for = |version| {
            st.pool
                .iter()
                .find(|e| e.is_primary && e.version == version)
        };
        let interface_name = default_for(6)
            .or_else(|| default_for(4))
            .map(|e| e.interface_name.clone())
            .ok_or_else(|| {
                refused(
                    ErrorCode::PreconditionFailed,
                    "no default address names the interface for the IPv6 range",
                    Some("ip_interface_unknown"),
                )
            })?;
        let mut used: BTreeSet<String> = st.pool.iter().map(|e| e.address.clone()).collect();
        for address in st.accounts.iter().flat_map(account_addresses) {
            used.insert(canonical_ip(address)?.0);
        }
        let address = next_range_address(&range.cidr, &used).ok_or_else(|| {
            refused(
                ErrorCode::PreconditionFailed,
                "the IPv6 range has no free address",
                Some("ipv6_range_full"),
            )
        })?;
        let entry = ServerIpEntry {
            id: new_id(),
            address: address.clone(),
            version: 6,
            prefix_length: 128,
            interface_name,
            role: IpRole::Dedicated,
            owner_kind: IpOwnerKind::Account,
            owner_id: Some(account.id.clone()),
            ptr_hostname: None,
            is_primary: false,
            notes: format!("IPv6 range {}", range.cidr),
            reserved: None,
            public_address: None,
            releasing: None,
        };
        st.pool.push(entry.clone());
        let mut files = BTreeMap::new();
        let result = st.plan_change(&account, None, Some(Some(&address)), &mut files)?;
        self.apply_file_set("assign-account-ipv6", &file_list(files), &[], &[], &opts)?;
        Ok((result, entry))
    }

    /// IP Migration Wizard: every reference to each old address (accounts, domain and mail
    /// overrides, all zones' A/AAAA records, reseller delegations and shared IPs) moves to its new
    /// address, which takes over the old entry's role, owner and default flag. An old dedicated
    /// address an account used is held until the host has moved off it. An old address that only
    /// zones still name, as after a zone was put back from an archive, gives up those records alone.
    pub fn migrate_ips(
        &self,
        mappings: &[(String, String)],
        opts: &MutationOptions,
    ) -> Result<(Vec<IpMove>, Vec<String>)> {
        if mappings.is_empty() || mappings.len() > 256 {
            return Err(refused(
                ErrorCode::Validation,
                "an IP migration lists 1 to 256 address pairs",
                None,
            ));
        }
        let opts = self.pinned(opts)?;
        let mut st = self.read_ip_state()?;
        let mut pairs: Vec<(ServerIpEntry, ServerIpEntry)> = Vec::with_capacity(mappings.len());
        for (from, to) in mappings {
            let (from, fv) = canonical_ip(from)?;
            let (to, tv) = canonical_ip(to)?;
            if fv != tv || from == to {
                return Err(refused(
                    ErrorCode::Validation,
                    "each pair moves an address to a different address of the same family",
                    None,
                ));
            }
            let find = |address: &str| {
                st.pool
                    .iter()
                    .find(|e| e.address == address)
                    .cloned()
                    .ok_or_else(|| {
                        refused(
                            ErrorCode::NotFound,
                            format!("IP {address} is not in the pool"),
                            None,
                        )
                    })
            };
            let (source, target) = (find(&from)?, find(&to)?);
            if target.reserved == Some(true) || target.releasing.is_some() {
                return Err(refused(
                    ErrorCode::Conflict,
                    format!("IP {to} is reserved or held"),
                    Some("ip_unavailable"),
                ));
            }
            pairs.push((source, target));
        }
        let sources: BTreeSet<&str> = pairs.iter().map(|(s, _)| s.address.as_str()).collect();
        let targets: BTreeSet<&str> = pairs.iter().map(|(_, t)| t.address.as_str()).collect();
        if sources.len() != pairs.len()
            || targets.len() != pairs.len()
            || targets.iter().any(|t| sources.contains(t))
        {
            return Err(refused(
                ErrorCode::Validation,
                "each address appears once and a new address is not also moved",
                None,
            ));
        }
        let in_use = |address: &str| {
            st.accounts.iter().any(|a| {
                account_addresses(a)
                    .into_iter()
                    .any(|r| is(Some(r), address))
            }) || st
                .domains
                .iter()
                .any(|d| is(d.ipv4.as_deref(), address) || is(d.ipv6.as_deref(), address))
                || st
                    .resellers
                    .iter()
                    .any(|r| r.delegated_ips.iter().any(|ip| is(Some(ip), address)))
                || st.mail.as_ref().is_some_and(|m| {
                    is(m.default_ipv4.as_deref(), address)
                        || is(m.default_ipv6.as_deref(), address)
                        || m.domain_overrides.iter().any(|o| {
                            is(o.ipv4.as_deref(), address) || is(o.ipv6.as_deref(), address)
                        })
                })
        };
        let mut records_only = BTreeSet::new();
        for (source, target) in &pairs {
            let address = target.address.as_str();
            if !in_use(address) {
                continue;
            }
            if source.is_primary || in_use(&source.address) {
                return Err(refused(
                    ErrorCode::Conflict,
                    format!("IP {address} is already in use"),
                    Some("ip_in_use"),
                ));
            }
            records_only.insert(source.id.clone());
        }
        let map: BTreeMap<String, Option<String>> = pairs
            .iter()
            .map(|(s, t)| (s.address.clone(), Some(t.address.clone())))
            .collect();
        let swap = |raw: &str| -> String {
            canonical_ip(raw)
                .ok()
                .and_then(|(a, _)| map.get(&a).cloned().flatten())
                .unwrap_or_else(|| raw.to_owned())
        };
        let since = now_iso_utc();
        let mut held = Vec::new();
        let mut pool = st.pool.clone();
        for entry in &mut pool {
            let pair = pairs
                .iter()
                .find(|(s, t)| s.id == entry.id || t.id == entry.id);
            if pair.is_some_and(|(s, _)| records_only.contains(&s.id)) {
                continue;
            }
            if let Some((source, _)) = pairs.iter().find(|(_, t)| t.id == entry.id) {
                entry.role = source.role;
                entry.owner_kind = source.owner_kind;
                entry.owner_id = source.owner_id.clone();
                entry.is_primary = source.is_primary;
            } else if pairs.iter().any(|(s, _)| s.id == entry.id) {
                let user = (entry.role == IpRole::Dedicated)
                    .then(|| {
                        st.accounts.iter().find(|a| {
                            account_addresses(a)
                                .into_iter()
                                .any(|r| is(Some(r), &entry.address))
                        })
                    })
                    .flatten();
                entry.owner_kind = IpOwnerKind::Root;
                entry.owner_id = None;
                entry.is_primary = false;
                if let Some(user) = user {
                    held.push(entry.address.clone());
                    entry.releasing = Some(IpReleasingHold {
                        account_id: user.id.clone(),
                        since: since.clone(),
                    });
                }
            }
        }
        let mut files = BTreeMap::new();
        for account in &mut st.accounts {
            let next = StoredAccount {
                ipv4: swap(&account.ipv4),
                ipv6: account.ipv6.as_deref().map(swap),
                extra_ips: account
                    .extra_ips
                    .as_ref()
                    .map(|l| l.iter().map(|ip| swap(ip)).collect()),
                ..account.clone()
            };
            if next != *account {
                *account = validate_account_file(&next)?;
                files.insert(
                    crate::paths::account_file(&account.username),
                    (to_json(&*account)?, 0o600),
                );
            }
        }
        st.remap(&map, None, None, &mut files)?;
        for reseller in &mut st.resellers {
            let next = StoredReseller {
                delegated_ips: reseller.delegated_ips.iter().map(|ip| swap(ip)).collect(),
                shared_ip: reseller.shared_ip.as_deref().map(swap),
                ..reseller.clone()
            };
            if next != *reseller {
                *reseller = validate_stored_reseller(&next)?;
                files.insert(
                    crate::paths::reseller_file(&reseller.username),
                    (to_json(&*reseller)?, 0o600),
                );
            }
        }
        st.pool = validate_ip_pool(&pool)?;
        files.insert(
            crate::paths::server_record(crate::paths::ServerRecord::IpPool),
            (to_json(&st.pool)?, 0o600),
        );
        // The moved references must satisfy the policy a new assignment would.
        for account in &st.accounts {
            st.check(
                account,
                &IpRequest {
                    ipv4: Some(account.ipv4.clone()),
                    ipv6: account.ipv6.clone().map(Some),
                    extra_ips: account.extra_ips.clone(),
                    assignment: None,
                },
            )?;
        }
        self.apply_file_set("migrate-ips", &file_list(files), &[], &[], &opts)?;
        let moved = pairs
            .into_iter()
            .map(|(s, t)| IpMove {
                from: s.address,
                to: t.address,
            })
            .collect();
        Ok((moved, held))
    }

    /// Converts an addon domain into its own account in one journaled change. The new account
    /// takes the addon as its primary domain, with its subdomains and aliases (document roots
    /// moved under the new home), their mail users, DNS zones and certificates; it keeps the
    /// source account's addresses. `opts.expected_revision` is the reviewed revision.
    pub fn convert_addon_domain(
        &self,
        input: &AddonConversion,
        opts: &MutationOptions,
    ) -> Result<ConvertedAddon> {
        let username = validate_username(&input.username)?;
        let home = validate_home(&format!("/home/{username}"), Some(&username))?;
        let source = self
            .get_account_by_id(&input.source_account_id)?
            .ok_or_else(|| refused(ErrorCode::NotFound, "account not found", None))?;
        if source.status != AccountStatus::Active {
            return Err(refused(
                ErrorCode::PreconditionFailed,
                "the source account must be active",
                None,
            ));
        }
        let plan = self
            .get_plan(&input.plan_id)?
            .ok_or_else(|| refused(ErrorCode::NotFound, "referenced plan not found", None))?;
        if plan.owner_id.is_some() {
            return Err(refused(
                ErrorCode::Forbidden,
                "a reseller's plan cannot be given to a root-owned account",
                None,
            ));
        }
        let st = self.read_ip_state()?;
        if st.accounts.iter().any(|a| a.username == username)
            || st
                .resellers
                .iter()
                .any(|r| r.username.eq_ignore_ascii_case(&username))
        {
            return Err(refused(
                ErrorCode::Conflict,
                format!("username \"{username}\" is already taken"),
                None,
            ));
        }
        let addon = st
            .domains
            .iter()
            .find(|d| {
                d.id == input.domain_id && d.kind == DomainKind::Addon && d.account_id == source.id
            })
            .ok_or_else(|| refused(ErrorCode::NotFound, "addon domain not found", None))?;
        let moved = addon_subtree(&st.domains, addon);
        let moved_ids: BTreeSet<&str> = moved.iter().map(|d| d.id.as_str()).collect();
        let names: BTreeSet<&str> = moved.iter().map(|d| d.name.as_str()).collect();
        let doc_root = default_doc_root(&home, &username, DomainKind::Primary, &addon.name)?;
        let users: Vec<StoredServiceUser> = self
            .list_stored_service_users(Some(&source.id))?
            .into_iter()
            .filter(|u| moved_ids.contains(u.domain_id.as_str()))
            .collect();
        if users.iter().any(|u| u.services.ftp || u.services.webdisk) {
            return Err(refused(
                ErrorCode::PreconditionFailed,
                "move or remove the FTP and WebDisk users of this domain first",
                None,
            ));
        }
        let cert_ids: BTreeSet<&str> = moved
            .iter()
            .filter_map(|d| d.certificate_id.as_deref())
            .collect();
        if st.domains.iter().any(|d| {
            !moved_ids.contains(d.id.as_str())
                && d.certificate_id
                    .as_deref()
                    .is_some_and(|c| cert_ids.contains(c))
        }) {
            return Err(refused(
                ErrorCode::PreconditionFailed,
                "a certificate of this domain also serves a domain that stays",
                None,
            ));
        }
        if self
            .list_domain_custom_configs(Some(&source.id))?
            .iter()
            .any(|c| moved_ids.contains(c.domain_id.as_str()))
        {
            return Err(refused(
                ErrorCode::PreconditionFailed,
                "remove the custom web server configuration of this domain first",
                None,
            ));
        }
        let over = |cap: Limit, count: usize| matches!(cap, Limit::Bounded(c) if count as u64 > c);
        for (kind, cap, what) in [
            (DomainKind::Subdomain, plan.caps.subdomains, "subdomains"),
            (DomainKind::Alias, plan.caps.alias_domains, "aliasDomains"),
        ] {
            let count = moved.iter().filter(|d| d.kind == kind).count();
            if over(cap, count) {
                return Err(refused(
                    ErrorCode::LimitExceeded,
                    format!("the plan's {what} limit is lower than the {count} the domain brings"),
                    None,
                ));
            }
        }
        let mailboxes = users.iter().filter(|u| u.services.email).count();
        if over(plan.caps.mailboxes, mailboxes) {
            return Err(refused(
                ErrorCode::LimitExceeded,
                format!("the plan's mailbox limit is lower than the {mailboxes} the domain brings"),
                None,
            ));
        }
        let account_id = new_id();
        let ips = resolve_account_ip_assignment(
            &IpRequest {
                ipv4: Some(source.ipv4.clone()),
                ipv6: source.ipv6.clone().map(Some),
                ..IpRequest::default()
            },
            &IpContext {
                account_id: Some(&account_id),
                owner_id: None,
                plan_dedicated_ip: plan.dedicated_ip,
                reseller: None,
                pool: &st.pool,
                accounts: &st.accounts,
                domains: &st.domains,
                mail: st.mail.as_ref(),
            },
        )?;
        let (uid, uid_state) = Self::allocate_uid_in_state(self.get_uid_allocator()?, &username)?;
        let account = validate_account_file(&StoredAccount {
            id: account_id.clone(),
            username: username.clone(),
            uid,
            gid: uid,
            home,
            primary_domain: addon.name.clone(),
            plan_id: plan.id.clone(),
            owner_id: None,
            status: AccountStatus::Active,
            suspend_reason: None,
            suspended_at: None,
            contact_email: input.contact_email.clone(),
            ipv4: ips.ipv4,
            ipv6: ips.ipv6.flatten(),
            extra_ips: None,
            database_remote_access: None,
            shell: input.shell,
            created_at: now_iso_utc(),
            bandwidth_limited_month: None,
            limits: None,
            bandwidth_relief_date: None,
            logs: None,
            trash: None,
            suspend_locked: None,
            home_move: None,
            held_username: None,
        })?;
        let mut next_domains = Vec::with_capacity(moved.len());
        let rebased = |root: &str| {
            if root == addon.doc_root {
                return Ok(doc_root.clone());
            }
            match root.strip_prefix(&format!("{}/", addon.doc_root)) {
                Some(rest) => Ok(format!("{doc_root}/{rest}")),
                None => Err(refused(
                    ErrorCode::PreconditionFailed,
                    "a subdomain of the addon has its document root outside the addon document root",
                    None,
                )),
            }
        };
        for d in &moved {
            let primary = d.id == addon.id;
            let next = validate_domain_file(
                &Domain {
                    account_id: account_id.clone(),
                    kind: if primary { DomainKind::Primary } else { d.kind },
                    parent_id: if primary { None } else { d.parent_id.clone() },
                    doc_root: rebased(&d.doc_root)?,
                    wildcard_doc_root: d.wildcard_doc_root.as_deref().map(rebased).transpose()?,
                    ..(*d).clone()
                },
                &account,
            )?;
            assert_domain_in_plan(None, &next, &plan)?;
            next_domains.push(next);
        }
        let by_id: BTreeMap<Id, Domain> = next_domains
            .iter()
            .map(|d| (d.id.clone(), d.clone()))
            .collect();
        let next_users = users
            .iter()
            .map(|u| {
                let next = validate_service_user_file(
                    &StoredServiceUser {
                        account_id: account_id.clone(),
                        ..u.clone()
                    },
                    &account,
                    &by_id,
                )?;
                assert_service_user_in_plan(&next, &plan)?;
                Ok(next)
            })
            .collect::<Result<Vec<_>>>()?;
        let zones: Vec<DnsZoneState> = st
            .zones
            .iter()
            .filter(|z| names.contains(z.name.as_str()))
            .map(|z| {
                validate_dns_zone_file(&DnsZoneState {
                    account_id: Some(account_id.clone()),
                    ..z.clone()
                })
            })
            .collect::<Result<_>>()?;
        let certificates: Vec<StoredCertificate> = self
            .list_certificates(None)?
            .into_iter()
            .filter(|c| cert_ids.contains(c.id.as_str()))
            .map(|c| {
                validate_certificate_file(&StoredCertificate {
                    account_id: Some(account_id.clone()),
                    ..c
                })
            })
            .collect::<Result<_>>()?;
        let (src, dst) = (&source.username, &username);
        let mut removes: Vec<String> = moved
            .iter()
            .map(|d| crate::paths::account_domain(src, &d.name))
            .collect();
        removes.extend(users.iter().map(|u| crate::paths::account_user(src, &u.id)));
        let mut writes: Vec<FileWrite> = vec![(
            crate::paths::UID_ALLOCATOR_FILE.to_owned(),
            to_json(&uid_state)?,
            0o600,
        )];
        for d in &next_domains {
            writes.push((
                crate::paths::account_domain(dst, &d.name),
                to_json(d)?,
                0o600,
            ));
        }
        for u in &next_users {
            writes.push((crate::paths::account_user(dst, &u.id), to_json(u)?, 0o640));
        }
        for z in &zones {
            removes.push(self.zone_file(&z.name)?);
            writes.push((
                crate::paths::zone(Scope::Account(dst), &z.name),
                to_json(z)?,
                0o600,
            ));
        }
        for c in &certificates {
            removes.push(self.certificate_file(&c.id)?);
            writes.push((
                crate::paths::certificate(Scope::Account(dst), &c.id),
                to_json(c)?,
                0o600,
            ));
        }
        writes.push((crate::paths::account_file(dst), to_json(&account)?, 0o600));
        self.apply_file_set(
            "convert-addon-domain",
            &writes,
            &removes,
            &[crate::paths::account_dir(dst)],
            opts,
        )?;
        Ok(ConvertedAddon {
            account,
            domains: next_domains.into_iter().map(|d| d.name).collect(),
            service_users: next_users.into_iter().map(|u| u.login).collect(),
            zones: zones.into_iter().map(|z| z.name).collect(),
            certificates: certificates.into_iter().map(|c| c.id).collect(),
        })
    }

    /// Undoes `convert_addon_domain` while the new account still holds exactly the converted
    /// domains and gained nothing else: the original domain records return to the source
    /// account and the new account's files are removed. Its UID stays used.
    pub fn revert_addon_conversion(
        &self,
        account_id: &str,
        source_account_id: &str,
        originals: &[Domain],
        opts: &MutationOptions,
    ) -> Result<Vec<String>> {
        let target = self
            .get_account_by_id(account_id)?
            .ok_or_else(|| refused(ErrorCode::NotFound, "account not found", None))?;
        let source = self
            .get_account_by_id(source_account_id)?
            .ok_or_else(|| refused(ErrorCode::NotFound, "account not found", None))?;
        let current = self.list_domains(Some(&target.id))?;
        let ids: BTreeSet<&str> = originals.iter().map(|d| d.id.as_str()).collect();
        if current.len() != ids.len() || current.iter().any(|d| !ids.contains(d.id.as_str())) {
            return Err(refused(
                ErrorCode::Conflict,
                "the converted account changed; it cannot be reverted automatically",
                None,
            ));
        }
        let (src, dst) = (&source.username, &target.username);
        if self.path_for(&crate::paths::account_cron(dst))?.exists()
            || !self.list_databases(Some(&target.id))?.is_empty()
        {
            return Err(refused(
                ErrorCode::Conflict,
                "the converted account has new resources; it cannot be reverted automatically",
                None,
            ));
        }
        let restored = originals
            .iter()
            .map(|d| {
                validate_domain_file(
                    &Domain {
                        account_id: source.id.clone(),
                        ..d.clone()
                    },
                    &source,
                )
            })
            .collect::<Result<Vec<_>>>()?;
        let by_id: BTreeMap<Id, Domain> = self
            .list_domains(Some(&source.id))?
            .into_iter()
            .chain(restored.iter().cloned())
            .map(|d| (d.id.clone(), d))
            .collect();
        let users = self.list_stored_service_users(Some(&target.id))?;
        let names: BTreeSet<&str> = restored.iter().map(|d| d.name.as_str()).collect();
        let mut removes: Vec<String> = Vec::new();
        let mut writes: Vec<FileWrite> = Vec::new();
        for d in &restored {
            writes.push((
                crate::paths::account_domain(src, &d.name),
                to_json(d)?,
                0o600,
            ));
        }
        for u in &users {
            let u = validate_service_user_file(
                &StoredServiceUser {
                    account_id: source.id.clone(),
                    ..u.clone()
                },
                &source,
                &by_id,
            )?;
            writes.push((crate::paths::account_user(src, &u.id), to_json(&u)?, 0o640));
        }
        for z in self.list_zones(Some(&target.id))? {
            if names.contains(z.name.as_str()) {
                let z = validate_dns_zone_file(&DnsZoneState {
                    account_id: Some(source.id.clone()),
                    ..z
                })?;
                removes.push(crate::paths::zone(Scope::Account(dst), &z.name));
                writes.push((
                    crate::paths::zone(Scope::Account(src), &z.name),
                    to_json(&z)?,
                    0o600,
                ));
            }
        }
        for c in self.list_certificates(Some(&target.id))? {
            let c = validate_certificate_file(&StoredCertificate {
                account_id: Some(source.id.clone()),
                ..c
            })?;
            removes.push(crate::paths::certificate(Scope::Account(dst), &c.id));
            writes.push((
                crate::paths::certificate(Scope::Account(src), &c.id),
                to_json(&c)?,
                0o600,
            ));
        }
        removes.extend(
            current
                .iter()
                .map(|d| crate::paths::account_domain(dst, &d.name)),
        );
        removes.extend(users.iter().map(|u| crate::paths::account_user(dst, &u.id)));
        removes.push(crate::paths::account_file(dst));
        self.apply_file_set("revert-addon-conversion", &writes, &removes, &[], opts)?;
        Ok(restored.into_iter().map(|d| d.name).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_sender_policy_names_the_new_address_and_other_text_stays() {
        let moved = |content: &str| {
            sender_policy_moved(content, |ip| match ip {
                "203.0.113.9" => "192.0.2.1".to_owned(),
                "2001:db8::9" => "2001:db8::1".to_owned(),
                other => other.to_owned(),
            })
        };
        assert_eq!(
            moved("v=spf1 +a +ip4:203.0.113.9 ip4:203.0.113.90 ip6:2001:db8::9 ~all"),
            "v=spf1 +a +ip4:192.0.2.1 ip4:203.0.113.90 ip6:2001:db8::1 ~all"
        );
        assert_eq!(
            moved("\"v=spf1 ip4:203.0.113.9\""),
            "\"v=spf1 ip4:192.0.2.1\""
        );
        assert_eq!(moved("note ip4:203.0.113.9"), "note ip4:203.0.113.9");
    }

    #[test]
    fn addresses_are_canonical_and_classified() {
        assert_eq!(canonical_ip(" 2001:DB8:0:0::1 ").unwrap().0, "2001:db8::1");
        assert!(canonical_ip("203.0.113.300").is_err());
        assert!(is_private_address("10.1.2.3") && is_private_address("fd00::1"));
        assert!(!is_private_address("203.0.113.10"));
        assert!(hosting_address("127.0.0.1").is_err() && hosting_address("fe80::1").is_err());
        assert!(hosting_address("203.0.113.10").is_ok());
    }

    #[test]
    fn the_next_range_address_skips_the_router_and_used_addresses() {
        let used = BTreeSet::from(["2001:db8:0:1::1".to_owned()]);
        assert_eq!(
            next_range_address("2001:db8:0:1::/64", &used).as_deref(),
            Some("2001:db8:0:1::2")
        );
        let full = BTreeSet::from(["2001:db8::1".to_owned()]);
        assert_eq!(next_range_address("2001:db8::/127", &full), None);
        assert_eq!(next_range_address("2001:db8::/128", &BTreeSet::new()), None);
    }
}
