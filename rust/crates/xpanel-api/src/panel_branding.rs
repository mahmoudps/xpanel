//! Branding image uploads: the logo (PNG or JPEG) and the favicon (PNG or ICO). The image is
//! checked by its own bytes, saved under its digest, and recorded in `panel/branding.json`, which
//! the public `/branding/{logo,favicon}` routes read.

use std::collections::BTreeMap;

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::Value;
use xpanel_core::{ErrorCode, Result, XpanelError};
use xpanel_state::{
    BrandingAsset, BrandingAssetKind, PanelBrandingFields, StateStore, now_iso_utc,
};

struct Limit {
    bytes: usize,
    min: u32,
    max: u32,
}

const LOGO: Limit = Limit {
    bytes: 512 * 1024,
    min: 16,
    max: 4096,
};
const FAVICON: Limit = Limit {
    bytes: 128 * 1024,
    min: 16,
    max: 512,
};

fn refused(kind: &str, message: String, code: &str) -> XpanelError {
    XpanelError::with_detail(
        ErrorCode::Validation,
        message,
        BTreeMap::from([(
            "fields".to_owned(),
            serde_json::json!([{ "field": kind, "code": code }]),
        )]),
    )
}

/// The content type and size an image's bytes declare.
fn sniff(b: &[u8]) -> Option<(&'static str, u32, u32)> {
    let be32 = |at: usize| u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]]);
    let be16 = |at: usize| u32::from(u16::from_be_bytes([b[at], b[at + 1]]));
    if b.len() >= 24
        && b[..8] == [0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]
        && &b[12..16] == b"IHDR"
    {
        return Some(("image/png", be32(16), be32(20)));
    }
    if b.len() > 3 && b[..3] == [0xff, 0xd8, 0xff] {
        let mut i = 2;
        while i + 9 < b.len() && b[i] == 0xff {
            let marker = b[i + 1];
            if (0xc0..=0xcf).contains(&marker) && ![0xc4, 0xc8, 0xcc].contains(&marker) {
                return Some(("image/jpeg", be16(i + 7), be16(i + 5)));
            }
            let size = be16(i + 2) as usize;
            if size < 2 {
                break;
            }
            i += 2 + size;
        }
        return None;
    }
    if b.len() >= 22 && b[..4] == [0, 0, 1, 0] && u16::from_le_bytes([b[4], b[5]]) >= 1 {
        let side = |v: u8| if v == 0 { 256 } else { u32::from(v) };
        return Some(("image/x-icon", side(b[6]), side(b[7])));
    }
    None
}

/// Checks an uploaded image against what `kind` accepts; answers its content type and size.
fn inspect(
    kind: BrandingAssetKind,
    bytes: &[u8],
    declared: &str,
) -> Result<(&'static str, u32, u32)> {
    let (name, limit, types): (&str, Limit, &[&str]) = match kind {
        BrandingAssetKind::Logo => ("logo", LOGO, &["image/png", "image/jpeg"]),
        BrandingAssetKind::Favicon => ("favicon", FAVICON, &["image/png", "image/x-icon"]),
    };
    if bytes.len() < 8 || bytes.len() > limit.bytes {
        return Err(refused(
            name,
            format!("the {name} must be at most {} KiB", limit.bytes / 1024),
            "size",
        ));
    }
    let found = sniff(bytes)
        .filter(|(ct, _, _)| types.contains(ct))
        .ok_or_else(|| {
            refused(
                name,
                format!(
                    "the {name} must be a {} image",
                    if name == "logo" {
                        "PNG or JPEG"
                    } else {
                        "PNG or ICO"
                    }
                ),
                "type",
            )
        })?;
    if declared != found.0 && !(found.0 == "image/x-icon" && declared == "image/vnd.microsoft.icon")
    {
        return Err(refused(
            name,
            "the declared type does not match the image".to_owned(),
            "type",
        ));
    }
    let (w, h) = (found.1, found.2);
    if [w, h].iter().any(|n| *n < limit.min || *n > limit.max) || (name == "favicon" && w != h) {
        return Err(refused(
            name,
            format!(
                "the {name} must be {} to {} pixels on each side{}",
                limit.min,
                limit.max,
                if name == "favicon" { " and square" } else { "" }
            ),
            "dimensions",
        ));
    }
    Ok(found)
}

pub(crate) fn extension(content_type: &str) -> &'static str {
    match content_type {
        "image/jpeg" => "jpg",
        "image/x-icon" => "ico",
        _ => "png",
    }
}

/// Checks an image and keeps it under its digest; the caller records it in the branding.
pub(crate) fn save_image(
    store: &StateStore,
    kind: BrandingAssetKind,
    bytes: &[u8],
    declared: &str,
) -> Result<BrandingAsset> {
    let (content_type, width, height) = inspect(kind, bytes, declared)?;
    let (sha256, _) = store.save_branding_asset(kind, extension(content_type), bytes)?;
    Ok(BrandingAsset {
        sha256,
        content_type: content_type.to_owned(),
        bytes: bytes.len() as u64,
        width,
        height,
        uploaded_at: now_iso_utc(),
    })
}

/// `PUT /api/server/panel/branding/{logo,favicon}`: `{asset, contentType, data (base64),
/// expectedRevision}`; answers the branding view.
pub(crate) fn asset_put(store: &StateStore, params: &Value) -> Result<Value> {
    let kind = match params.get("asset").and_then(Value::as_str) {
        Some("logo") => BrandingAssetKind::Logo,
        Some("favicon") => BrandingAssetKind::Favicon,
        _ => {
            return Err(XpanelError::new(
                ErrorCode::NotFound,
                "branding asset not found",
            ));
        }
    };
    let cur = store.get_panel_branding()?;
    if params.get("expectedRevision").and_then(Value::as_str) != Some(cur.revision.as_str()) {
        return Err(XpanelError::new(
            ErrorCode::Conflict,
            "branding changed; reload before saving",
        ));
    }
    let bytes = params
        .get("data")
        .and_then(Value::as_str)
        .and_then(|d| STANDARD.decode(d).ok())
        .ok_or_else(|| XpanelError::new(ErrorCode::Validation, "an image body is required"))?;
    let declared = params
        .get("contentType")
        .and_then(Value::as_str)
        .unwrap_or("");
    let asset = save_image(store, kind, &bytes, declared)?;
    let existing = cur.branding.unwrap_or_default();
    let (old, logo, favicon) = match kind {
        BrandingAssetKind::Logo => (
            existing.logo.clone(),
            Some(asset.clone()),
            existing.favicon.clone(),
        ),
        BrandingAssetKind::Favicon => (
            existing.favicon.clone(),
            existing.logo.clone(),
            Some(asset.clone()),
        ),
    };
    let fields = PanelBrandingFields {
        company_name: existing.company_name,
        product_name: existing.product_name,
        footer_text: existing.footer_text,
        hide_powered_by: existing.hide_powered_by,
        primary_color: existing.primary_color,
        accent_color: existing.accent_color,
        support_url: existing.support_url,
        support_email: existing.support_email,
        default_theme: existing.default_theme,
        default_density: existing.default_density,
    };
    let saved = store.save_panel_branding(&fields, logo, favicon)?;
    if let Some(old) = old.filter(|o| o.sha256 != asset.sha256) {
        let _ = store.remove_branding_asset(kind, &old.sha256, extension(&old.content_type));
    }
    Ok(serde_json::to_value(saved).unwrap_or(Value::Null))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn png(w: u32, h: u32) -> Vec<u8> {
        let mut b = vec![0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 13];
        b.extend_from_slice(b"IHDR");
        b.extend_from_slice(&w.to_be_bytes());
        b.extend_from_slice(&h.to_be_bytes());
        b.extend_from_slice(&[8, 6, 0, 0, 0]);
        b
    }

    #[test]
    fn images_are_checked_by_their_own_bytes() {
        assert_eq!(
            inspect(BrandingAssetKind::Logo, &png(200, 50), "image/png").unwrap(),
            ("image/png", 200, 50)
        );
        assert!(inspect(BrandingAssetKind::Logo, &png(200, 50), "image/jpeg").is_err());
        assert!(inspect(BrandingAssetKind::Favicon, &png(64, 32), "image/png").is_err());
        assert!(inspect(BrandingAssetKind::Logo, &png(8, 8), "image/png").is_err());
        assert!(inspect(BrandingAssetKind::Logo, b"<svg></svg>", "image/png").is_err());
    }
}
