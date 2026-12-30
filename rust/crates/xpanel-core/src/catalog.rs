//! Embedded catalog manifest and loader (`207` canonical pages,
//! `602` catalog tools / `533` qualification-eligible tools, disposition lookup, and visibility rules).

use crate::authz::ResellerAcl;
use crate::{ErrorCode, Result, XpanelError};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::sync::{LazyLock, OnceLock};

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

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum ToolStatus {
    Researched,
    Implemented,
    Integrated,
    Verified,
    OutOfScope,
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

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawManifest {
    groups: Vec<CatalogGroup>,
    tools: Vec<ToolDefinition>,
    spec_acceptance: BTreeMap<String, String>,
    navigation: Vec<NavSurface>,
    unimplemented_tool_reasons: BTreeMap<String, String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CatalogCounts {
    pub surfaces: usize,
    pub sections: usize,
    pub canonical_pages: usize,
    pub groups: usize,
    pub total_tools: usize,
    pub in_scope_tools: usize,
    pub out_of_scope_tools: usize,
    pub unimplemented_tools: usize,
    pub qualified_eligible_tools: usize,
}

#[derive(Debug, Clone)]
pub struct Catalog {
    groups: Vec<CatalogGroup>,
    tools: Vec<ToolDefinition>,
    spec_acceptance: BTreeMap<String, String>,
    navigation: Vec<NavSurface>,
    unimplemented_tool_reasons: BTreeMap<String, String>,
    // Lookup indices
    page_by_route: BTreeMap<String, (usize, usize, usize)>,
    tool_by_id: BTreeMap<String, usize>,
    group_by_id: BTreeMap<String, usize>,
}

/// A capability checked by the account API or host. The editor reads the same file and takes
/// each feature's label from the UI catalog. Pages name primary entry points, not every optional
/// action on a page.
#[derive(Debug, Deserialize)]
pub struct AccountFeature {
    pub key: String,
    #[serde(default)]
    pub pages: Vec<String>,
    #[serde(default)]
    pub cpanel: Vec<String>,
}

pub static ACCOUNT_FEATURES: LazyLock<Vec<AccountFeature>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("account_features.json"))
        .expect("embedded account features must be valid")
});

pub fn is_account_feature(key: &str) -> bool {
    ACCOUNT_FEATURES.iter().any(|feature| feature.key == key)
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

        Ok(Self {
            groups: manifest.groups,
            tools: manifest.tools,
            spec_acceptance: manifest.spec_acceptance,
            navigation: manifest.navigation,
            unimplemented_tool_reasons: manifest.unimplemented_tool_reasons,
            page_by_route,
            tool_by_id,
            group_by_id,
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

    /// Every page of xPanel with its section.
    pub fn xpanel_pages(&self) -> impl Iterator<Item = (&str, &str)> {
        self.navigation
            .iter()
            .filter(|surface| surface.surface == NavSurfaceId::Xpanel)
            .flat_map(|surface| &surface.sections)
            .flat_map(|section| {
                let id = section.id.as_str();
                section.pages.iter().map(move |page| (id, page.id.as_str()))
            })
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
            groups: self.groups.len(),
            total_tools: self.tools.len(),
            in_scope_tools,
            out_of_scope_tools,
            unimplemented_tools,
            qualified_eligible_tools: in_scope_tools.saturating_sub(unimplemented_tools),
        }
    }

    pub fn page_by_route(&self, route: &str) -> Option<&NavPage> {
        let &(s_idx, sec_idx, p_idx) = self.page_by_route.get(route)?;
        Some(&self.navigation[s_idx].sections[sec_idx].pages[p_idx])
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
}
