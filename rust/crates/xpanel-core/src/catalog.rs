//! Embedded catalog manifest and loader (`201` canonical pages, `18` registered aliases,
//! `600` catalog tools / `516` qualification-eligible tools, disposition lookup, and visibility rules).

use crate::authz::{Reseller, ResellerAcl};
use crate::{ErrorCode, Principal, Result, XpanelError};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::sync::OnceLock;
use time::OffsetDateTime;
use time::format_description::well_known::Rfc3339;

const EMBEDDED_CATALOG_MANIFEST_JSON: &str = include_str!("catalog_manifest.json");

pub const fn embedded_manifest_json() -> &'static str {
    EMBEDDED_CATALOG_MANIFEST_JSON
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Surface {
    Xpanel,
    Xwhm,
    Xmail,
    Aapanel,
}

impl Surface {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Xpanel => "xpanel",
            Self::Xwhm => "xwhm",
            Self::Xmail => "xmail",
            Self::Aapanel => "aapanel",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum NavSurfaceId {
    Xpanel,
    Xwhm,
    Xmail,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum DeliveryStage {
    Implemented,
    Integrated,
    Verified,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ToolStatus {
    Researched,
    Implemented,
    Integrated,
    Verified,
    OutOfScope,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EvidenceEnvironment {
    Unit,
    Http,
    Browser,
    Linux,
    External,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EvidenceResult {
    Passed,
    Failed,
    Blocked,
    #[serde(rename = "not_run")]
    NotRun,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ExecutorKind {
    Real,
    Fake,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PageTemplate {
    Custom,
    List,
    Settings,
    Wizard,
    Log,
    Matrix,
    Dashboard,
    Editor,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CatalogPageDisposition {
    Live,
    HostGated,
    Unavailable,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogGroup {
    pub id: String,
    pub surface: Surface,
    pub name: String,
    pub order: u32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolDefinition {
    pub id: String,
    pub surface: Surface,
    pub group_id: String,
    pub name: String,
    pub summary: String,
    pub feature_key: Option<String>,
    pub reseller_acl: Option<ResellerAcl>,
    pub root_only: bool,
    pub entity: String,
    pub status: ToolStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub out_of_scope_reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapabilityEvidence {
    pub tool_id: String,
    pub stage: DeliveryStage,
    pub acceptance: String,
    pub result: EvidenceResult,
    pub source_fingerprint: String,
    pub artifact_sha256: Option<String>,
    pub environment: EvidenceEnvironment,
    pub profile: String,
    pub executor: ExecutorKind,
    pub run_artifact: String,
    pub run_artifact_sha256: String,
    pub observed_at: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProfileExclusion {
    pub profiles: Vec<String>,
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct VerificationTarget {
    pub source_fingerprint: String,
    pub artifact_sha256: Option<String>,
    pub supported_profiles: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CapabilityDelivery {
    pub status: ToolStatus,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub admission: Option<String>,
    pub evidence: Vec<CapabilityEvidence>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CatalogTool {
    pub id: String,
    pub surface: Surface,
    pub group_id: String,
    pub name: String,
    pub summary: String,
    pub feature_key: Option<String>,
    pub reseller_acl: Option<ResellerAcl>,
    pub root_only: bool,
    pub entity: String,
    pub status: ToolStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub out_of_scope_reason: Option<String>,
    pub delivery: CapabilityDelivery,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NavPage {
    pub id: String,
    pub name: String,
    pub route: String,
    pub template: PageTemplate,
    pub artboard: Option<String>,
    pub primary_action: Option<String>,
    pub roles: Vec<String>,
    pub tools: Vec<String>,
    pub keywords: Vec<String>,
    pub summary: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NavSection {
    pub id: String,
    pub name: String,
    pub icon: String,
    pub pages: Vec<NavPage>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NavSurface {
    pub surface: NavSurfaceId,
    pub sections: Vec<NavSection>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DocumentAlias {
    pub route: String,
    pub parent_route: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawManifest {
    groups: Vec<CatalogGroup>,
    tools: Vec<ToolDefinition>,
    spec_acceptance: BTreeMap<String, String>,
    navigation: Vec<NavSurface>,
    aliases: Vec<DocumentAlias>,
    page_dispositions: BTreeMap<String, CatalogPageDisposition>,
    workspace_core_tools: BTreeMap<String, String>,
    profile_exclusions: BTreeMap<String, ProfileExclusion>,
    unimplemented_tool_reasons: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CatalogCounts {
    pub surfaces: usize,
    pub sections: usize,
    pub canonical_pages: usize,
    pub aliases: usize,
    pub groups: usize,
    pub total_tools: usize,
    pub in_scope_tools: usize,
    pub out_of_scope_tools: usize,
    pub unimplemented_tools: usize,
    pub qualified_eligible_tools: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolDisposition {
    pub tool_id: String,
    pub delivery: CapabilityDelivery,
    pub unimplemented_reason: Option<String>,
    pub profile_exclusion: Option<ProfileExclusion>,
}

#[derive(Debug, Clone)]
pub struct Catalog {
    groups: Vec<CatalogGroup>,
    tools: Vec<ToolDefinition>,
    spec_acceptance: BTreeMap<String, String>,
    navigation: Vec<NavSurface>,
    aliases: Vec<DocumentAlias>,
    page_dispositions: BTreeMap<String, CatalogPageDisposition>,
    workspace_core_tools: BTreeMap<String, String>,
    profile_exclusions: BTreeMap<String, ProfileExclusion>,
    unimplemented_tool_reasons: BTreeMap<String, String>,
    // Lookup indices
    alias_to_parent: BTreeMap<String, String>,
    page_by_route: BTreeMap<String, (usize, usize, usize)>,
    tool_by_id: BTreeMap<String, usize>,
    group_by_id: BTreeMap<String, usize>,
    feature_label_to_tools: BTreeMap<String, Vec<String>>,
}

fn is_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

fn valid_target(target: &VerificationTarget) -> bool {
    if !is_sha256_hex(&target.source_fingerprint) {
        return false;
    }
    if let Some(sha) = &target.artifact_sha256
        && !is_sha256_hex(sha)
    {
        return false;
    }
    if target.supported_profiles.is_empty() {
        return false;
    }
    let mut uniq = BTreeSet::new();
    for p in &target.supported_profiles {
        if p.is_empty() || p.trim() != p || !uniq.insert(p.as_str()) {
            return false;
        }
    }
    true
}

fn saved_feature_key_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| {
        Regex::new(r"^(?:[a-z0-9][a-z0-9._-]{0,63}|plugin:[A-Za-z0-9_-]{1,57})$")
            .expect("valid saved feature key re")
    })
}

impl Catalog {
    pub fn embedded() -> &'static Self {
        static EMBEDDED: OnceLock<Catalog> = OnceLock::new();
        EMBEDDED.get_or_init(|| {
            Self::from_json(EMBEDDED_CATALOG_MANIFEST_JSON)
                .expect("embedded catalog_manifest.json must be valid")
        })
    }

    pub fn from_json(raw: &str) -> Result<Self> {
        let manifest: RawManifest = serde_json::from_str(raw).map_err(|err| {
            XpanelError::new(
                ErrorCode::Validation,
                format!("invalid catalog manifest JSON: {err}"),
            )
        })?;

        let alias_to_parent: BTreeMap<String, String> = manifest
            .aliases
            .iter()
            .map(|a| (a.route.clone(), a.parent_route.clone()))
            .collect();

        let mut page_by_route = BTreeMap::new();
        for (s_idx, surface) in manifest.navigation.iter().enumerate() {
            for (sec_idx, section) in surface.sections.iter().enumerate() {
                for (p_idx, page) in section.pages.iter().enumerate() {
                    page_by_route.insert(page.route.clone(), (s_idx, sec_idx, p_idx));
                }
            }
        }

        let tool_by_id: BTreeMap<String, usize> = manifest
            .tools
            .iter()
            .enumerate()
            .map(|(i, t)| (t.id.clone(), i))
            .collect();

        let group_by_id: BTreeMap<String, usize> = manifest
            .groups
            .iter()
            .enumerate()
            .map(|(i, g)| (g.id.clone(), i))
            .collect();

        let fk_re = saved_feature_key_re();
        let mut feature_label_to_tools: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for tool in &manifest.tools {
            if let Some(fk) = &tool.feature_key
                && !fk_re.is_match(fk)
            {
                feature_label_to_tools
                    .entry(fk.clone())
                    .or_default()
                    .push(tool.id.clone());
            }
        }

        Ok(Self {
            groups: manifest.groups,
            tools: manifest.tools,
            spec_acceptance: manifest.spec_acceptance,
            navigation: manifest.navigation,
            aliases: manifest.aliases,
            page_dispositions: manifest.page_dispositions,
            workspace_core_tools: manifest.workspace_core_tools,
            profile_exclusions: manifest.profile_exclusions,
            unimplemented_tool_reasons: manifest.unimplemented_tool_reasons,
            alias_to_parent,
            page_by_route,
            tool_by_id,
            group_by_id,
            feature_label_to_tools,
        })
    }

    pub fn groups(&self) -> &[CatalogGroup] {
        &self.groups
    }

    pub fn tools(&self) -> &[ToolDefinition] {
        &self.tools
    }

    pub fn navigation(&self) -> &[NavSurface] {
        &self.navigation
    }

    pub fn aliases(&self) -> &[DocumentAlias] {
        &self.aliases
    }

    pub fn counts(&self) -> CatalogCounts {
        let sections: usize = self.navigation.iter().map(|s| s.sections.len()).sum();
        let canonical_pages: usize = self
            .navigation
            .iter()
            .flat_map(|s| s.sections.iter())
            .map(|sec| sec.pages.len())
            .sum();
        let out_of_scope_tools = self
            .tools
            .iter()
            .filter(|t| t.status == ToolStatus::OutOfScope)
            .count();
        let in_scope_tools = self.tools.len() - out_of_scope_tools;
        let unimplemented_tools = self
            .tools
            .iter()
            .filter(|t| {
                t.status != ToolStatus::OutOfScope
                    && self.unimplemented_tool_reasons.contains_key(&t.id)
            })
            .count();
        CatalogCounts {
            surfaces: self.navigation.len(),
            sections,
            canonical_pages,
            aliases: self.aliases.len(),
            groups: self.groups.len(),
            total_tools: self.tools.len(),
            in_scope_tools,
            out_of_scope_tools,
            unimplemented_tools,
            qualified_eligible_tools: in_scope_tools.saturating_sub(unimplemented_tools),
        }
    }

    pub fn canonical_navigation_route<'a>(&'a self, route: &'a str) -> &'a str {
        self.alias_to_parent
            .get(route)
            .map(String::as_str)
            .unwrap_or(route)
    }

    pub fn page_by_route(&self, route: &str) -> Option<&NavPage> {
        let canonical = self.canonical_navigation_route(route);
        let &(s_idx, sec_idx, p_idx) = self.page_by_route.get(canonical)?;
        Some(&self.navigation[s_idx].sections[sec_idx].pages[p_idx])
    }

    pub fn page_disposition(&self, route: &str) -> Option<CatalogPageDisposition> {
        let canonical = self.canonical_navigation_route(route);
        self.page_dispositions.get(canonical).copied()
    }

    pub fn tool_by_id(&self, id: &str) -> Option<&ToolDefinition> {
        self.tool_by_id.get(id).map(|&idx| &self.tools[idx])
    }

    pub fn group_by_id(&self, id: &str) -> Option<&CatalogGroup> {
        self.group_by_id.get(id).map(|&idx| &self.groups[idx])
    }

    pub fn spec_acceptance(&self, id: &str) -> Option<&str> {
        self.spec_acceptance.get(id).map(String::as_str)
    }

    pub fn unimplemented_tool_reason(&self, id: &str) -> Option<&str> {
        self.unimplemented_tool_reasons.get(id).map(String::as_str)
    }

    pub fn profile_exclusion(&self, id: &str) -> Option<&ProfileExclusion> {
        self.profile_exclusions.get(id)
    }

    pub fn workspace_core_tool(&self, route: &str) -> Option<&str> {
        self.workspace_core_tools.get(route).map(String::as_str)
    }

    pub fn required_profiles<'a>(
        &self,
        tool_id: &str,
        target: &'a VerificationTarget,
    ) -> Vec<&'a str> {
        let Some(exclusion) = self.profile_exclusions.get(tool_id) else {
            return target
                .supported_profiles
                .iter()
                .map(String::as_str)
                .collect();
        };
        let mut uniq = BTreeSet::new();
        let valid = !exclusion.reason.trim().is_empty()
            && !exclusion.profiles.is_empty()
            && exclusion
                .profiles
                .iter()
                .all(|p| uniq.insert(p.as_str()) && target.supported_profiles.contains(p));
        if !valid {
            return Vec::new();
        }
        target
            .supported_profiles
            .iter()
            .filter(|p| !exclusion.profiles.contains(p))
            .map(String::as_str)
            .collect()
    }

    pub fn assess_delivery(
        &self,
        tool: &ToolDefinition,
        acceptance: &str,
        observations: &[CapabilityEvidence],
        target: Option<&VerificationTarget>,
    ) -> CapabilityDelivery {
        if tool.status == ToolStatus::OutOfScope {
            return CapabilityDelivery {
                status: ToolStatus::OutOfScope,
                reason: tool
                    .out_of_scope_reason
                    .clone()
                    .unwrap_or_else(|| "Outside the product scope.".to_string()),
                admission: None,
                evidence: Vec::new(),
            };
        }
        let Some(target) = target else {
            return CapabilityDelivery {
                status: ToolStatus::Researched,
                reason: self
                    .unimplemented_tool_reasons
                    .get(&tool.id)
                    .cloned()
                    .unwrap_or_else(|| {
                        "No source and release target with supported acceptance evidence."
                            .to_string()
                    }),
                admission: None,
                evidence: Vec::new(),
            };
        };
        if !valid_target(target) || acceptance.trim().is_empty() {
            return CapabilityDelivery {
                status: ToolStatus::Researched,
                reason: self
                    .unimplemented_tool_reasons
                    .get(&tool.id)
                    .cloned()
                    .unwrap_or_else(|| {
                        "No source and release target with supported acceptance evidence."
                            .to_string()
                    }),
                admission: None,
                evidence: Vec::new(),
            };
        }

        let profiles = self.required_profiles(&tool.id, target);
        if profiles.is_empty() {
            return CapabilityDelivery {
                status: ToolStatus::Researched,
                reason: "The reviewed profile exclusion for this capability is invalid."
                    .to_string(),
                admission: None,
                evidence: Vec::new(),
            };
        }

        let mut latest: BTreeMap<
            (DeliveryStage, EvidenceEnvironment, String),
            (i128, CapabilityEvidence),
        > = BTreeMap::new();

        for proof in observations {
            if proof.tool_id != tool.id || proof.acceptance != acceptance {
                continue;
            }
            if proof.source_fingerprint != target.source_fingerprint {
                continue;
            }
            if !profiles.contains(&proof.profile.as_str()) {
                continue;
            }
            if proof.run_artifact.trim().is_empty() || !is_sha256_hex(&proof.run_artifact_sha256) {
                continue;
            }
            let Ok(dt) = OffsetDateTime::parse(&proof.observed_at, &Rfc3339) else {
                continue;
            };
            if proof.environment != EvidenceEnvironment::Unit
                && proof.executor != ExecutorKind::Real
            {
                continue;
            }
            if proof.stage != DeliveryStage::Implemented {
                let Some(target_art) = &target.artifact_sha256 else {
                    continue;
                };
                if !is_sha256_hex(target_art)
                    || proof.artifact_sha256.as_deref() != Some(target_art.as_str())
                {
                    continue;
                }
            }
            let ts = dt.unix_timestamp_nanos();
            let key = (proof.stage, proof.environment, proof.profile.clone());
            match latest.get(&key) {
                None => {
                    latest.insert(key, (ts, proof.clone()));
                }
                Some((prev_ts, _)) => {
                    if ts > *prev_ts || (ts == *prev_ts && proof.result != EvidenceResult::Passed) {
                        latest.insert(key, (ts, proof.clone()));
                    }
                }
            }
        }

        let evidence: Vec<CapabilityEvidence> =
            latest.into_values().map(|(_, proof)| proof).collect();

        let stages = [
            (DeliveryStage::Implemented, &[EvidenceEnvironment::Unit][..]),
            (
                DeliveryStage::Integrated,
                &[EvidenceEnvironment::Http, EvidenceEnvironment::Browser][..],
            ),
            (
                DeliveryStage::Verified,
                &[
                    EvidenceEnvironment::Linux,
                    EvidenceEnvironment::Browser,
                    EvidenceEnvironment::External,
                ][..],
            ),
        ];

        let mut status = ToolStatus::Researched;
        for (stage, req_envs) in stages {
            let results: Vec<&CapabilityEvidence> =
                evidence.iter().filter(|e| e.stage == stage).collect();
            if results.iter().any(|e| e.result != EvidenceResult::Passed) {
                break;
            }
            let all_profiles_complete = profiles.iter().all(|profile| {
                req_envs.iter().all(|req_env| {
                    results
                        .iter()
                        .any(|r| r.profile == *profile && r.environment == *req_env)
                })
            });
            if !all_profiles_complete {
                break;
            }
            status = match stage {
                DeliveryStage::Implemented => ToolStatus::Implemented,
                DeliveryStage::Integrated => ToolStatus::Integrated,
                DeliveryStage::Verified => ToolStatus::Verified,
            };
        }

        let reason = if status == ToolStatus::Verified {
            "Acceptance observed on the target artifact in supported browser, Linux and external environments."
                .to_string()
        } else if status == ToolStatus::Researched
            && evidence.is_empty()
            && let Some(msg) = self.unimplemented_tool_reasons.get(&tool.id)
        {
            msg.clone()
        } else {
            let stage_label = match status {
                ToolStatus::Researched => "researched",
                ToolStatus::Implemented => "implemented",
                ToolStatus::Integrated => "integrated",
                ToolStatus::Verified => "verified",
                ToolStatus::OutOfScope => "out-of-scope",
            };
            format!("Acceptance evidence is incomplete for the tier after {stage_label}.")
        };

        CapabilityDelivery {
            status,
            reason,
            admission: None,
            evidence,
        }
    }

    pub fn tool_disposition(
        &self,
        tool_id: &str,
        observations: &[CapabilityEvidence],
        target: Option<&VerificationTarget>,
    ) -> Option<ToolDisposition> {
        let tool = self.tool_by_id(tool_id)?;
        let acceptance = self.spec_acceptance(tool_id).unwrap_or("");
        let delivery = self.assess_delivery(tool, acceptance, observations, target);
        Some(ToolDisposition {
            tool_id: tool.id.clone(),
            delivery,
            unimplemented_reason: self.unimplemented_tool_reasons.get(tool_id).cloned(),
            profile_exclusion: self.profile_exclusions.get(tool_id).cloned(),
        })
    }

    pub fn build_delivery_catalog(
        &self,
        observations: &[CapabilityEvidence],
        target: Option<&VerificationTarget>,
    ) -> Vec<CatalogTool> {
        self.tools
            .iter()
            .map(|tool| {
                let acceptance = self.spec_acceptance(&tool.id).unwrap_or("");
                let delivery = self.assess_delivery(tool, acceptance, observations, target);
                CatalogTool {
                    id: tool.id.clone(),
                    surface: tool.surface,
                    group_id: tool.group_id.clone(),
                    name: tool.name.clone(),
                    summary: tool.summary.clone(),
                    feature_key: tool.feature_key.clone(),
                    reseller_acl: tool.reseller_acl,
                    root_only: tool.root_only,
                    entity: tool.entity.clone(),
                    status: delivery.status,
                    out_of_scope_reason: tool.out_of_scope_reason.clone(),
                    delivery,
                }
            })
            .collect()
    }

    /// Translates cPanel label feature keys to saved tool IDs (`packages/catalog/src/feature-keys.ts`).
    pub fn saved_feature_keys(&self, keys: &[String]) -> Vec<String> {
        let mut out = BTreeSet::new();
        for key in keys {
            if let Some(ids) = self.feature_label_to_tools.get(key) {
                for id in ids {
                    out.insert(id.clone());
                }
            } else {
                out.insert(key.clone());
            }
        }
        out.into_iter().collect()
    }

    pub fn shown_feature_keys(&self, saved: &[String]) -> Vec<String> {
        let saved_set: BTreeSet<&str> = saved.iter().map(String::as_str).collect();
        let mut labels = Vec::new();
        let mut covered = BTreeSet::new();
        for (label, ids) in &self.feature_label_to_tools {
            if ids.iter().all(|id| saved_set.contains(id.as_str())) {
                labels.push(label.clone());
                for id in ids {
                    covered.insert(id.as_str());
                }
            }
        }
        let mut out: Vec<String> = saved
            .iter()
            .filter(|k| !covered.contains(k.as_str()))
            .cloned()
            .collect();
        out.extend(labels);
        out
    }

    pub fn allows_page_role(page: &NavPage, ctx: &VisibilityContext<'_>) -> bool {
        match ctx.principal {
            Principal::User { .. } => page.roles.iter().any(|r| r == "owner"),
            Principal::Root { .. } => page
                .roles
                .iter()
                .any(|r| r == "root" || r == "reseller" || r.starts_with("reseller:")),
            Principal::Reseller { .. } => page.roles.iter().any(|r| {
                if r == "reseller" {
                    return true;
                }
                if let Some(acl_name) = r.strip_prefix("reseller:")
                    && let Some(acl) = ResellerAcl::parse(acl_name)
                {
                    return ctx.reseller.is_some_and(|res| res.acl.contains(&acl));
                }
                false
            }),
        }
    }

    pub fn can_open_registered_route(&self, route: &str, ctx: &VisibilityContext<'_>) -> bool {
        self.page_by_route(route)
            .is_some_and(|page| Self::allows_page_role(page, ctx))
    }

    pub fn visible_registered_navigation(&self, ctx: &VisibilityContext<'_>) -> Vec<NavSurface> {
        self.navigation
            .iter()
            .filter_map(|surface| {
                let sections: Vec<NavSection> = surface
                    .sections
                    .iter()
                    .filter_map(|section| {
                        let pages: Vec<NavPage> = section
                            .pages
                            .iter()
                            .filter(|p| Self::allows_page_role(p, ctx))
                            .cloned()
                            .collect();
                        if pages.is_empty() {
                            None
                        } else {
                            Some(NavSection {
                                id: section.id.clone(),
                                name: section.name.clone(),
                                icon: section.icon.clone(),
                                pages,
                            })
                        }
                    })
                    .collect();
                if sections.is_empty() {
                    None
                } else {
                    Some(NavSurface {
                        surface: surface.surface,
                        sections,
                    })
                }
            })
            .collect()
    }

    pub fn visible_navigation(
        &self,
        ctx: &VisibilityContext<'_>,
        qualified_tools: &[CatalogTool],
    ) -> Vec<NavSurface> {
        let allowed: BTreeSet<&str> = visible_tools(qualified_tools, ctx)
            .into_iter()
            .map(|t| t.id.as_str())
            .collect();
        let account_resolved = matches!(
            ctx.principal,
            Principal::User { account_id, .. } if !account_id.trim().is_empty()
        );
        if allowed.is_empty() && !account_resolved {
            return Vec::new();
        }

        let page_ready = |page: &NavPage| -> bool {
            if !Self::allows_page_role(page, ctx) {
                return false;
            }
            if page.route == "/home" && account_resolved {
                return true;
            }
            if page.tools.is_empty() {
                return false;
            }
            if page.route == "/whm/email/routing"
                && !matches!(ctx.principal, Principal::Root { .. })
            {
                return false;
            }
            if page.tools.iter().all(|id| allowed.contains(id.as_str())) {
                return true;
            }
            if page.route == "/whm" && allowed.contains("server-information") {
                return true;
            }
            if page.route == "/whm/audit" && allowed.contains("audit-log") {
                return true;
            }
            if page.route == "/whm/plans/features" {
                return allowed.contains("feature-list-crud");
            }
            if matches!(
                page.route.as_str(),
                "/whm/server/setup" | "/whm/services/web" | "/whm/security/ssh"
            ) {
                return allowed.contains("server-settings-edit");
            }
            if page.route == "/software/php" {
                return allowed.contains("domain-php-settings");
            }
            if page.route == "/domains/zone-editor" {
                return allowed.contains("dns-zone-records");
            }
            if page.route == "/domains" {
                return allowed.contains("domains") && allowed.contains("create-domain");
            }
            self.workspace_core_tool(&page.route)
                .is_some_and(|core| allowed.contains(core))
        };

        self.navigation
            .iter()
            .filter_map(|surface| {
                let sections: Vec<NavSection> = surface
                    .sections
                    .iter()
                    .filter_map(|section| {
                        let pages: Vec<NavPage> = section
                            .pages
                            .iter()
                            .filter(|p| page_ready(p))
                            .cloned()
                            .collect();
                        if pages.is_empty() {
                            None
                        } else {
                            Some(NavSection {
                                id: section.id.clone(),
                                name: section.name.clone(),
                                icon: section.icon.clone(),
                                pages,
                            })
                        }
                    })
                    .collect();
                if sections.is_empty() {
                    None
                } else {
                    Some(NavSurface {
                        surface: surface.surface,
                        sections,
                    })
                }
            })
            .collect()
    }
}

// ---- Tool Visibility (`packages/catalog/src/visibility.ts`) ---------------------------------

pub struct VisibilityContext<'a> {
    pub principal: &'a Principal,
    pub disabled_features: Option<&'a BTreeSet<String>>,
    pub reseller: Option<&'a Reseller>,
    pub allowed_tool_ids: Option<&'a BTreeSet<String>>,
}

const USER_SURFACES: [Surface; 2] = [Surface::Xpanel, Surface::Xmail];
const ADMIN_SURFACES: [Surface; 2] = [Surface::Xwhm, Surface::Aapanel];

pub const fn surfaces_for(principal: &Principal) -> &'static [Surface] {
    match principal {
        Principal::User { .. } => &USER_SURFACES,
        Principal::Root { .. } | Principal::Reseller { .. } => &ADMIN_SURFACES,
    }
}

pub fn is_tool_authorized(tool: &CatalogTool, ctx: &VisibilityContext<'_>) -> bool {
    if !surfaces_for(ctx.principal).contains(&tool.surface) {
        return false;
    }
    match ctx.principal {
        Principal::Root { .. } => true,
        Principal::Reseller { .. } => {
            if tool.root_only {
                return false;
            }
            match tool.reseller_acl {
                None => true,
                Some(acl) => ctx.reseller.is_some_and(|r| r.acl.contains(&acl)),
            }
        }
        Principal::User { .. } => {
            if tool.id == "domain-htaccess"
                && ctx
                    .disabled_features
                    .is_some_and(|df| df.contains(&tool.id))
            {
                return false;
            }
            if let Some(allowed_ids) = ctx.allowed_tool_ids
                && !allowed_ids.contains(&tool.id)
            {
                return false;
            }
            match &tool.feature_key {
                None => true,
                Some(fk) => ctx
                    .disabled_features
                    .is_some_and(|df| !df.contains(fk) && !df.contains(&tool.id)),
            }
        }
    }
}

pub fn is_visible(tool: &CatalogTool, ctx: &VisibilityContext<'_>) -> bool {
    tool.status == ToolStatus::Verified
        && tool.delivery.status == ToolStatus::Verified
        && is_tool_authorized(tool, ctx)
}

pub fn visible_tools<'a>(
    tools: &'a [CatalogTool],
    ctx: &VisibilityContext<'_>,
) -> Vec<&'a CatalogTool> {
    tools.iter().filter(|t| is_visible(t, ctx)).collect()
}
