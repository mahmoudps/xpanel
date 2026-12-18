//! The visitor country database: DB-IP "IP to Country Lite" in MaxMind DB format (CC BY 4.0,
//! monthly; `docs/decisions/2026-11-07-web-statistics.md`). This module reads it: the metadata
//! check a download must pass before it replaces the installed copy, the country of one address,
//! and every network of a set of countries for the Postfix country table. The agent downloads it.

use std::collections::{BTreeSet, HashMap};
use std::net::IpAddr;

use serde_json::{Map, Value, json};
use xpanel_core::{ErrorCode, Result, XpanelError};

pub const GEOIP_SOURCE: &str = "DB-IP IP to Country Lite";
pub const GEOIP_ATTRIBUTION_URL: &str = "https://db-ip.com";
/// Root-owned and traversable (0755): AWStats reads the database as each account.
pub const GEOIP_DIR: &str = "/var/lib/xpanel-stats/geoip";
pub const GEOIP_DATABASE: &str = "/var/lib/xpanel-stats/geoip/dbip-country-lite.mmdb";
/// `{ source, url, month, sha256, installedAt }`, written after the database it describes.
pub const GEOIP_SOURCE_FILE: &str = "/var/lib/xpanel-stats/geoip/source.json";
pub const GEOIP_MAX_DOWNLOAD_BYTES: u64 = 16 * 1024 * 1024;
pub const GEOIP_MAX_DATABASE_BYTES: u64 = 48 * 1024 * 1024;
// shortcut: cidr_table(5) loads the whole table into every smtpd and scans it in order; a filter
// past this size is refused, move it to proxymap if operators need more.
pub const COUNTRY_MAX_NETWORKS: usize = 200_000;

const METADATA_MARKER: &[u8] = b"\xab\xcd\xefMaxMind.com";

pub fn geoip_url(month: &str) -> String {
    format!("https://download.db-ip.com/free/dbip-country-lite-{month}.mmdb.gz")
}

fn damaged(message: &str) -> XpanelError {
    XpanelError::with_detail(
        ErrorCode::PreconditionFailed,
        message,
        [("reason".to_owned(), json!("geoip_unavailable"))].into(),
    )
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeoipMetadata {
    pub database_type: String,
    pub ip_version: u64,
    pub record_size: u64,
    pub node_count: u64,
    pub build_epoch: u64,
}

/// The installed database as `source.json` describes it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GeoipStatus {
    pub month: String,
    pub sha256: String,
    pub installed_at: String,
}

/// Reads `source.json`; `None` when it is missing or not one this agent wrote.
pub fn parse_status(raw: &Value) -> Option<GeoipStatus> {
    let month = raw["month"].as_str().filter(|m| is_month(m))?;
    let sha256 = raw["sha256"]
        .as_str()
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))?;
    let installed_at = raw["installedAt"].as_str().filter(|s| s.len() <= 40)?;
    Some(GeoipStatus {
        month: month.to_owned(),
        sha256: sha256.to_owned(),
        installed_at: installed_at.to_owned(),
    })
}

/// The installed database's status on this host, read from [`GEOIP_SOURCE_FILE`] (0644).
pub fn installed_status() -> Option<GeoipStatus> {
    let text = std::fs::read(GEOIP_SOURCE_FILE).ok()?;
    let raw: Value = serde_json::from_slice(&text).ok()?;
    std::path::Path::new(GEOIP_DATABASE)
        .is_file()
        .then(|| parse_status(&raw))
        .flatten()
}

pub fn is_month(m: &str) -> bool {
    let b = m.as_bytes();
    b.len() == 7
        && b[4] == b'-'
        && b[..4].iter().all(u8::is_ascii_digit)
        && matches!(
            &m[5..],
            "01" | "02" | "03" | "04" | "05" | "06" | "07" | "08" | "09" | "10" | "11" | "12"
        )
}

fn be(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0, |n, b| (n << 8) | u64::from(*b))
}

/// MaxMind DB data-section decoder. Metadata uses no pointers, so `data` is `None` there and a
/// pointer is refused. Every read is bounds-checked, so a damaged file fails instead of panicking.
fn decode(buf: &[u8], mut at: usize, data: Option<usize>, depth: u8) -> Option<(Value, usize)> {
    if depth > 8 {
        return None;
    }
    let take = |from: usize, n: usize| buf.get(from..from.checked_add(n)?);
    let control = *buf.get(at)?;
    at += 1;
    let mut kind = control >> 5;
    if kind == 1 {
        let base = data?;
        let n = usize::from((control >> 3) & 3) + 1;
        let low = u64::from(control & 7);
        let v = be(take(at, n)?);
        let offset = match n {
            1 => (low << 8) + v,
            2 => 2048 + (low << 16) + v,
            3 => 526_336 + (low << 24) + v,
            _ => v,
        };
        let target = base.checked_add(usize::try_from(offset).ok()?)?;
        return Some((decode(buf, target, data, depth + 1)?.0, at + n));
    }
    if kind == 0 {
        kind = 7u8.checked_add(*buf.get(at)?)?;
        at += 1;
    }
    let mut size = usize::from(control & 0x1f);
    if size == 29 {
        size = 29 + usize::from(*buf.get(at)?);
        at += 1;
    } else if size == 30 {
        size = 285 + usize::try_from(be(take(at, 2)?)).ok()?;
        at += 2;
    } else if size == 31 {
        size = 65_821 + usize::try_from(be(take(at, 3)?)).ok()?;
        at += 3;
    }
    match kind {
        2 => Some((
            Value::String(String::from_utf8_lossy(take(at, size)?).into_owned()),
            at + size,
        )),
        3 => {
            let b: [u8; 8] = take(at, 8)?.try_into().ok()?;
            Some((json!(f64::from_be_bytes(b)), at + 8))
        }
        // bytes and 128-bit integers are never read by this module
        4 | 10 => Some((Value::Null, at.checked_add(size)?)),
        5 | 6 | 9 if size <= 8 => Some((json!(be(take(at, size)?)), at + size)),
        8 => {
            let raw = take(at, size.min(4))?;
            let v = raw.iter().fold(0i64, |n, b| (n << 8) | i64::from(*b));
            let signed = if size == 4 {
                i64::from(v as u32 as i32)
            } else {
                v
            };
            Some((json!(signed), at + size))
        }
        14 => Some((Value::Bool(size != 0), at)),
        15 => {
            let b: [u8; 4] = take(at, 4)?.try_into().ok()?;
            Some((json!(f32::from_be_bytes(b)), at + 4))
        }
        7 => {
            let mut map = Map::new();
            for _ in 0..size {
                let (k, a) = decode(buf, at, data, depth + 1)?;
                let (v, b) = decode(buf, a, data, depth + 1)?;
                map.insert(k.as_str()?.to_owned(), v);
                at = b;
            }
            Some((Value::Object(map), at))
        }
        11 => {
            let mut list = Vec::with_capacity(size.min(64));
            for _ in 0..size {
                let (v, a) = decode(buf, at, data, depth + 1)?;
                list.push(v);
                at = a;
            }
            Some((Value::Array(list), at))
        }
        _ => None,
    }
}

/// Checks a database is a complete MaxMind DB country database.
pub fn read_metadata(db: &[u8]) -> Result<GeoipMetadata> {
    let marker = db
        .windows(METADATA_MARKER.len())
        .rposition(|w| w == METADATA_MARKER)
        .filter(|m| db.len() - m <= 128 * 1024)
        .ok_or_else(|| damaged("the country database has no metadata marker"))?;
    let (raw, _) = decode(db, marker + METADATA_MARKER.len(), None, 0)
        .ok_or_else(|| damaged("the country database metadata is damaged"))?;
    let num = |k: &str| raw[k].as_u64();
    let database_type = raw["database_type"].as_str().unwrap_or_default().to_owned();
    let (Some(ip_version), Some(record_size), Some(node_count), Some(build_epoch)) = (
        num("ip_version"),
        num("record_size"),
        num("node_count"),
        num("build_epoch"),
    ) else {
        return Err(damaged("the database is not a country database"));
    };
    if !database_type.to_ascii_lowercase().contains("country")
        || !matches!(ip_version, 4 | 6)
        || !matches!(record_size, 24 | 28 | 32)
        || !(1..1 << 32).contains(&node_count)
        || build_epoch < 1
    {
        return Err(damaged("the database is not a country database"));
    }
    // Search tree, then a 16-byte zero separator, then the data section before the metadata.
    if node_count * record_size / 4 + 16 > marker as u64 {
        return Err(damaged("the country database search tree is truncated"));
    }
    Ok(GeoipMetadata {
        database_type,
        ip_version,
        record_size,
        node_count,
        build_epoch,
    })
}

/// A parsed database: the tree walker shared by [`Reader::country`] and [`Reader::networks`].
pub struct Reader<'a> {
    db: &'a [u8],
    pub meta: GeoipMetadata,
}

impl<'a> Reader<'a> {
    pub fn new(db: &'a [u8]) -> Result<Self> {
        Ok(Self {
            meta: read_metadata(db)?,
            db,
        })
    }

    fn record(&self, node: u64, right: bool) -> u64 {
        let size = self.meta.record_size;
        // read_metadata proved the tree fits in the file
        let base = (node * size / 4) as usize;
        let at = |from: usize, n: usize| be(&self.db[from..from + n]);
        match size {
            24 => at(base + if right { 3 } else { 0 }, 3),
            32 => at(base + if right { 4 } else { 0 }, 4),
            // 28 bits: the middle byte carries the high nibble of each record.
            _ => {
                let middle = u64::from(self.db[base + 3]);
                let high = if right { middle & 15 } else { middle >> 4 };
                (high << 24) + at(base + if right { 4 } else { 0 }, 3)
            }
        }
    }

    fn data_start(&self) -> usize {
        (self.meta.node_count * self.meta.record_size / 4 + 16) as usize
    }

    /// The ISO code of the data record a tree value points at.
    fn country_of_record(&self, value: u64) -> Option<String> {
        let data = self.data_start();
        let at = data.checked_add(usize::try_from(value - self.meta.node_count - 16).ok()?)?;
        let (v, _) = decode(self.db, at, Some(data), 0)?;
        v["country"]["iso_code"]
            .as_str()
            .filter(|c| c.len() == 2 && c.bytes().all(|b| b.is_ascii_uppercase()))
            .map(str::to_owned)
    }

    /// The country of one address; `None` when the database has no entry for it.
    pub fn country(&self, ip: IpAddr) -> Option<String> {
        let bytes: Vec<u8> = match ip {
            IpAddr::V4(v4) => v4.octets().to_vec(),
            IpAddr::V6(v6) => v6.octets().to_vec(),
        };
        let nodes = self.meta.node_count;
        if self.meta.ip_version == 4 && bytes.len() == 16 {
            return None;
        }
        let mut node = 0;
        // An IPv4 address sits under 96 zero bits of an IPv6 tree.
        if self.meta.ip_version == 6 && bytes.len() == 4 {
            for _ in 0..96 {
                if node >= nodes {
                    break;
                }
                node = self.record(node, false);
            }
        }
        for bit in 0..bytes.len() * 8 {
            if node >= nodes {
                break;
            }
            node = self.record(node, (bytes[bit >> 3] >> (7 - (bit & 7))) & 1 == 1);
        }
        (node > nodes)
            .then(|| self.country_of_record(node))
            .flatten()
    }

    /// Every network of the `blocked` countries, walking the search tree once and resolving each
    /// data record once. Aliases of the IPv4 subtree (`::ffff:0:0/96`, `2002::/16`) lead to the
    /// same node and are skipped; IPv4 networks of an IPv6 tree are written as IPv4.
    pub fn networks(&self, blocked: &BTreeSet<String>) -> Result<Vec<String>> {
        let v6 = self.meta.ip_version == 6;
        let nodes = self.meta.node_count;
        let mut ipv4_root = u64::MAX;
        if v6 {
            ipv4_root = 0;
            for _ in 0..96 {
                if ipv4_root >= nodes {
                    break;
                }
                ipv4_root = self.record(ipv4_root, false);
            }
        }
        let mut walk = Walk {
            reader: self,
            blocked,
            bits: [0u8; 16],
            width: if v6 { 128 } else { 32 },
            ipv4_root,
            countries: HashMap::new(),
            out: Vec::new(),
            visits: 0,
        };
        walk.visit(0, 0)?;
        Ok(walk.out)
    }
}

struct Walk<'r, 'a> {
    reader: &'r Reader<'a>,
    blocked: &'r BTreeSet<String>,
    bits: [u8; 16],
    width: usize,
    ipv4_root: u64,
    countries: HashMap<u64, Option<String>>,
    out: Vec<String>,
    /// A tree visits each node once; a damaged one sharing nodes could take exponential time.
    visits: u64,
}

impl Walk<'_, '_> {
    fn cidr(&self, prefix: usize) -> String {
        let b = &self.bits;
        if self.width == 32 {
            return format!("{}.{}.{}.{}/{prefix}", b[0], b[1], b[2], b[3]);
        }
        if prefix >= 96 && b[..12].iter().all(|x| *x == 0) {
            return format!("{}.{}.{}.{}/{}", b[12], b[13], b[14], b[15], prefix - 96);
        }
        let words: Vec<String> = (0..8)
            .map(|i| format!("{:x}", u16::from_be_bytes([b[i * 2], b[i * 2 + 1]])))
            .collect();
        format!("[{}]/{prefix}", words.join(":"))
    }

    fn visit(&mut self, node: u64, depth: usize) -> Result<()> {
        self.visits += 1;
        if depth >= self.width || self.visits > self.reader.meta.node_count.saturating_mul(2) {
            return Err(damaged(
                "the country database is damaged, so nothing was changed",
            ));
        }
        let nodes = self.reader.meta.node_count;
        let (index, bit) = (depth >> 3, 128u8 >> (depth & 7));
        for right in [false, true] {
            if right {
                self.bits[index] |= bit;
            }
            let next = self.reader.record(node, right);
            if next > nodes {
                let reader = self.reader;
                let country = self
                    .countries
                    .entry(next)
                    .or_insert_with(|| reader.country_of_record(next));
                if country.as_ref().is_some_and(|c| self.blocked.contains(c)) {
                    self.out.push(self.cidr(depth + 1));
                    if self.out.len() > COUNTRY_MAX_NETWORKS {
                        return Err(XpanelError::with_detail(
                            ErrorCode::PreconditionFailed,
                            "the chosen countries hold more networks than a Postfix table can carry on this server, so nothing was changed",
                            [("reason".to_owned(), json!("country_filter_too_large"))].into(),
                        ));
                    }
                }
            } else if next < nodes && (next != self.ipv4_root || depth + 1 == 96) {
                self.visit(next, depth + 1)?;
            }
            if right {
                self.bits[index] &= !bit;
            }
        }
        Ok(())
    }
}

/// Small country databases for tests.
#[cfg(any(test, feature = "test-support"))]
pub mod fixtures {
    use super::METADATA_MARKER;

    fn s(v: &str) -> Vec<u8> {
        let mut out = vec![0x40 | v.len() as u8];
        out.extend_from_slice(v.as_bytes());
        out
    }

    fn uint(kind: u8, v: u64, size: usize) -> Vec<u8> {
        let mut out = vec![(kind << 5) | size as u8];
        out.extend_from_slice(&v.to_be_bytes()[8 - size..]);
        out
    }

    pub(super) fn metadata(kind: &str, version: u64, record_size: u64, nodes: u64) -> Vec<u8> {
        let mut out = METADATA_MARKER.to_vec();
        out.push(0xe0 | 5);
        for (k, v) in [
            ("database_type", s(kind)),
            ("ip_version", uint(5, version, 1)),
            ("record_size", uint(5, record_size, 1)),
            ("node_count", uint(6, nodes, 4)),
            (
                "build_epoch",
                [vec![4, 2], 1_790_000_000u32.to_be_bytes().to_vec()].concat(),
            ),
        ] {
            out.extend(s(k));
            out.extend(v);
        }
        out
    }

    fn node(record_size: u64, left: u64, right: u64) -> Vec<u8> {
        match record_size {
            24 => [&left.to_be_bytes()[5..], &right.to_be_bytes()[5..]].concat(),
            32 => [&left.to_be_bytes()[4..], &right.to_be_bytes()[4..]].concat(),
            _ => {
                let mut out = left.to_be_bytes()[5..].to_vec();
                out.push((((left >> 24) as u8) << 4) | (right >> 24) as u8);
                out.extend_from_slice(&right.to_be_bytes()[5..]);
                out
            }
        }
    }

    pub(super) fn country_record(code: &str) -> Vec<u8> {
        [vec![0xe1], s("country"), vec![0xe1], s("iso_code"), s(code)].concat()
    }

    /// A database from tree records and data records (each record's offset is its position in
    /// the concatenated data section).
    pub fn database(
        version: u64,
        record_size: u64,
        records: &[(u64, u64)],
        data: &[u8],
    ) -> Vec<u8> {
        let mut db: Vec<u8> = records
            .iter()
            .flat_map(|(l, r)| node(record_size, *l, *r))
            .collect();
        db.extend([0u8; 16]);
        db.extend_from_slice(data);
        db.extend(metadata(
            "DBIP-Country-Lite",
            version,
            record_size,
            records.len() as u64,
        ));
        db
    }

    /// An IPv4 tree: 0.0.0.0/1 empty, 128.0.0.0/2 AA, 192.0.0.0/2 BB.
    pub fn ipv4_database() -> Vec<u8> {
        let aa = country_record("AA");
        let data = [aa.clone(), country_record("BB")].concat();
        let n = 2;
        database(4, 24, &[(n, 1), (n + 16, n + 16 + aa.len() as u64)], &data)
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::*;
    use super::*;

    #[test]
    fn metadata_is_checked_before_a_database_is_used() {
        let meta = read_metadata(&ipv4_database()).unwrap();
        assert_eq!(
            (meta.ip_version, meta.record_size, meta.node_count),
            (4, 24, 2)
        );
        let mut truncated = vec![0u8; 16];
        truncated.extend(metadata("DBIP-Country-Lite", 6, 24, 1000));
        assert!(
            read_metadata(&truncated)
                .unwrap_err()
                .message
                .contains("truncated")
        );
        let mut asn = vec![0u8; 100];
        asn.extend(metadata("DBIP-ASN-Lite", 6, 24, 10));
        assert!(read_metadata(&asn).unwrap_err().message.contains("country"));
        assert!(
            read_metadata(&[0u8; 4096])
                .unwrap_err()
                .message
                .contains("marker")
        );
    }

    #[test]
    fn lookups_walk_every_record_size_and_follow_pointers() {
        for size in [24, 28, 32] {
            // nodes 0..95 walk the zero prefix to node 96; node 0's right branch is IPv6 8000::/1
            let n = 98;
            let de = country_record("DE");
            let pointer_at = de.len() as u64;
            let data = [de, vec![0x20, 0]].concat();
            let mut records: Vec<(u64, u64)> = (0..96)
                .map(|i| (i + 1, if i == 0 { n + 16 + pointer_at } else { n }))
                .collect();
            records.push((n + 16, n));
            records.push((n, n));
            let db = database(6, size, &records, &data);
            let r = Reader::new(&db).unwrap();
            assert_eq!(r.country("1.2.3.4".parse().unwrap()).as_deref(), Some("DE"));
            assert_eq!(r.country("129.0.0.1".parse().unwrap()), None);
            assert_eq!(r.country("8000::1".parse().unwrap()).as_deref(), Some("DE"));
            assert_eq!(r.country("::ffff:1.2.3.4".parse().unwrap()), None);
        }
    }

    #[test]
    fn networks_list_only_blocked_countries_and_write_ipv4_inside_ipv6_as_ipv4() {
        let db = ipv4_database();
        let r = Reader::new(&db).unwrap();
        let set = |c: &[&str]| c.iter().map(|s| (*s).to_owned()).collect::<BTreeSet<_>>();
        assert_eq!(r.networks(&set(&["AA"])).unwrap(), ["128.0.0.0/2"]);
        assert_eq!(
            r.networks(&set(&["AA", "BB"])).unwrap(),
            ["128.0.0.0/2", "192.0.0.0/2"]
        );
        assert!(r.networks(&set(&["CC"])).unwrap().is_empty());

        // node 96 holds 0.0.0.0/1 (BB) and 128.0.0.0/1 (AA); node 97 aliases it, then c000::/2 (CC)
        let n = 98;
        let (aa, bb, cc) = (
            country_record("AA"),
            country_record("BB"),
            country_record("CC"),
        );
        let (a, b, c) = (0, aa.len() as u64, (aa.len() + bb.len()) as u64);
        let data = [aa, bb, cc].concat();
        let mut records: Vec<(u64, u64)> = (0..96)
            .map(|i| (i + 1, if i == 0 { 97 } else { n }))
            .collect();
        records.push((n + 16 + b, n + 16 + a));
        records.push((96, n + 16 + c));
        let db = database(6, 24, &records, &data);
        let r = Reader::new(&db).unwrap();
        assert_eq!(
            r.networks(&set(&["AA", "CC"])).unwrap(),
            ["128.0.0.0/1", "[c000:0:0:0:0:0:0:0]/2"]
        );
    }

    #[test]
    fn a_tree_sharing_its_nodes_is_refused_before_the_walk_explodes() {
        // Both branches of each node lead to the next one: 2^24 paths through 24 nodes.
        let n = 24;
        let mut records: Vec<(u64, u64)> = (1..n).map(|i| (i, i)).collect();
        records.push((n, n));
        let db = database(4, 24, &records, &country_record("AA"));
        let r = Reader::new(&db).unwrap();
        let err = r.networks(&BTreeSet::from(["AA".to_owned()])).unwrap_err();
        assert!(err.message.contains("damaged"), "{err:?}");
    }

    #[test]
    fn a_looping_tree_is_refused_as_damaged() {
        let db = database(4, 24, &[(0, 0), (0, 0)], &country_record("AA"));
        let r = Reader::new(&db).unwrap();
        let err = r.networks(&BTreeSet::from(["AA".to_owned()])).unwrap_err();
        assert!(err.message.contains("damaged"), "{err:?}");
    }
}
