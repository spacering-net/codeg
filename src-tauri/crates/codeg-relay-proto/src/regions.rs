//! SpaceRing relay regions: the configuration SpaceRing publishes at
//! `GET /api/client/v1/relay/regions`, which Codeg also ships built in, and
//! the rules every copy must pass before anyone uses it.
//!
//! The Host picks one node of its selected region and sends its SpaceRing
//! relay token to it, so the rules decide where a token may go: every node
//! and every `shellDomain` must sit under the relay suffix
//! (`.relay.codeg.app`), every regional API origin under the API suffix
//! (`.spacering.net`, SpaceRing's own site), and nothing in the configuration
//! may name a page domain (`<hostId>.<shellDomain>`) as a node. The two
//! suffixes are kept apart so the pages relays serve are never same-site
//! with SpaceRing. One failing rule rejects the whole configuration; the
//! caller keeps the one it had.

use std::collections::{BTreeMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::consts::{HOST_ID_LEN, SRN_API_HOST_SUFFIX, SRN_RELAY_HOST_SUFFIX};

/// Largest configuration document accepted.
pub const REGIONS_MAX_BYTES: usize = 65_536;
/// Most regions in one configuration.
pub const REGIONS_MAX: usize = 16;
/// Most nodes in one region.
pub const REGION_NODES_MAX: usize = 32;
/// Most nodes in the whole configuration, so a device's last-resort lookup
/// of `/__relay/regions` can try every node.
pub const NODES_MAX: usize = 64;

/// The only configuration format version.
const REGIONS_VERSION: u32 = 1;
/// Longest region or node id (`[a-z][a-z0-9-]{0,15}`).
const ID_MAX_LEN: usize = 16;
const WEIGHT_MIN: u32 = 1;
const WEIGHT_MAX: u32 = 100;
/// SpaceRing's main site, which serves the relay API for every region.
const MAIN_API: &str = "https://spacering.net";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegionsConfig {
    pub v: u32,
    /// Grows with every change; the copy with the higher `rev` wins.
    pub rev: u64,
    pub regions: Vec<Region>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Region {
    pub id: String,
    /// English name.
    pub name: String,
    /// Names by Codeg locale code (`zh-CN` …); `name` when a locale is
    /// missing.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub names: BTreeMap<String, String>,
    /// Origin the Host reaches the SpaceRing relay API through for this
    /// region (`relay/hosts`, `relay/token`, `relay/regions`).
    pub api: String,
    /// Region entry host; each Host's page origin is
    /// `https://<hostId>.<shellDomain>`.
    pub shell_domain: String,
    pub nodes: Vec<RegionNode>,
    /// The region is going away: not offered for selection, Hosts using it
    /// are asked to switch.
    #[serde(default, skip_serializing_if = "is_false")]
    pub retired: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RegionNode {
    pub id: String,
    /// Relay origin (`https://<host>`).
    pub url: String,
    /// Share of Hosts the node gets within its region, 1–100.
    #[serde(default = "default_weight", skip_serializing_if = "is_default_weight")]
    pub weight: u32,
}

impl RegionsConfig {
    pub fn region(&self, id: &str) -> Option<&Region> {
        self.regions.iter().find(|region| region.id == id)
    }

    /// The parent domain P shared by every `shellDomain`
    /// (`relay.codeg.app`). The same for every region of a validated
    /// configuration.
    pub fn parent_domain(&self) -> Option<String> {
        let region = self.regions.first()?;
        parent_of(&region.shell_domain).map(str::to_owned)
    }
}

/// Which hosts a configuration may name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegionRules {
    /// Every node host and `shellDomain` ends with this. With a leading dot
    /// it names subdomains only; without one it must match the whole host or
    /// whole trailing labels (the same reading as the Host's token rule).
    pub relay_suffix: String,
    /// Every regional `api` host other than [`RegionRules::main_api`] ends
    /// with this, read like `relay_suffix`.
    pub api_suffix: String,
    /// The main SpaceRing API origin, always an acceptable `api`.
    pub main_api: String,
    /// Debug builds pointing at local relays: node urls and `api` may also be
    /// `http://` or `https://` on `127.0.0.1`, `localhost` or `[::1]`, with
    /// any port. Such entries skip the suffix and parent-domain rules, which
    /// is safe only because a loopback address never leaves this machine.
    /// `shellDomain` rules are unchanged.
    pub allow_loopback_http: bool,
}

impl RegionRules {
    pub fn production() -> Self {
        RegionRules {
            relay_suffix: SRN_RELAY_HOST_SUFFIX.to_owned(),
            api_suffix: SRN_API_HOST_SUFFIX.to_owned(),
            main_api: MAIN_API.to_owned(),
            allow_loopback_http: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("invalid relay regions: {0}")]
pub struct RegionsError(pub String);

fn fail<T>(message: impl Into<String>) -> Result<T, RegionsError> {
    Err(RegionsError(message.into()))
}

/// Size limit, JSON decoding and [`validate_regions`].
pub fn parse_regions(json: &[u8], rules: &RegionRules) -> Result<RegionsConfig, RegionsError> {
    if json.len() > REGIONS_MAX_BYTES {
        return fail(format!(
            "document of {} bytes exceeds {REGIONS_MAX_BYTES}",
            json.len()
        ));
    }
    let config: RegionsConfig =
        serde_json::from_slice(json).map_err(|err| RegionsError(err.to_string()))?;
    validate_regions(&config, rules)?;
    Ok(config)
}

/// Checks every rule of the format; the first failure is returned.
pub fn validate_regions(config: &RegionsConfig, rules: &RegionRules) -> Result<(), RegionsError> {
    if config.v != REGIONS_VERSION {
        return fail(format!("unsupported version {}", config.v));
    }
    if config.rev == 0 {
        return fail("rev must be at least 1");
    }
    if config.regions.is_empty() || config.regions.len() > REGIONS_MAX {
        return fail(format!(
            "{} regions (1–{REGIONS_MAX} allowed)",
            config.regions.len()
        ));
    }
    let total: usize = config.regions.iter().map(|region| region.nodes.len()).sum();
    if total > NODES_MAX {
        return fail(format!("{total} nodes in total (at most {NODES_MAX})"));
    }

    let mut ids = HashSet::new();
    let mut urls = HashSet::new();
    let mut shell_domains = HashSet::new();
    let mut parent: Option<&str> = None;
    // Hosts of the nodes that are subject to the domain rules (loopback
    // nodes of a debug configuration are not).
    let mut node_hosts = Vec::new();

    for region in &config.regions {
        let r = &region.id;
        check_id(r)?;
        if !ids.insert(r.as_str()) {
            return fail(format!("duplicate id {r:?}"));
        }
        if region.nodes.is_empty() || region.nodes.len() > REGION_NODES_MAX {
            return fail(format!(
                "region {r}: {} nodes (1–{REGION_NODES_MAX} allowed)",
                region.nodes.len()
            ));
        }
        if region.api != rules.main_api {
            check_origin(&region.api, &rules.api_suffix, rules.allow_loopback_http)
                .map_err(|why| RegionsError(format!("region {r}: api: {why}")))?;
        }

        let domain = region.shell_domain.as_str();
        if !is_hostname(domain) || !has_suffix(domain, &rules.relay_suffix) {
            return fail(format!(
                "region {r}: shellDomain {domain:?} must be a lowercase host name ending with {:?}",
                rules.relay_suffix
            ));
        }
        if !shell_domains.insert(domain) {
            return fail(format!("region {r}: duplicate shellDomain {domain:?}"));
        }
        let Some(this_parent) = parent_of(domain) else {
            return fail(format!("region {r}: shellDomain {domain:?} has one label"));
        };
        match parent {
            None => parent = Some(this_parent),
            Some(p) if p == this_parent => {}
            Some(p) => {
                return fail(format!(
                    "region {r}: shellDomain {domain:?} is not under {p:?} like the others"
                ))
            }
        }

        for node in &region.nodes {
            let n = &node.id;
            check_id(n)?;
            if !ids.insert(n.as_str()) {
                return fail(format!("duplicate id {n:?}"));
            }
            if !(WEIGHT_MIN..=WEIGHT_MAX).contains(&node.weight) {
                return fail(format!(
                    "node {n}: weight {} ({WEIGHT_MIN}–{WEIGHT_MAX} allowed)",
                    node.weight
                ));
            }
            let origin = check_origin(&node.url, &rules.relay_suffix, rules.allow_loopback_http)
                .map_err(|why| RegionsError(format!("node {n}: url: {why}")))?;
            if !urls.insert(node.url.as_str()) {
                return fail(format!("node {n}: duplicate url {:?}", node.url));
            }
            if !origin.loopback {
                node_hosts.push((n.as_str(), origin.host));
            }
        }
    }

    // Checked once every shellDomain is known: a node must never be a page
    // origin or the entry of any region, and must sit under the same parent
    // the Shell derives node hosts from.
    let parent = parent.unwrap_or_default();
    for (n, host) in node_hosts {
        for domain in &shell_domains {
            if host == *domain || is_subdomain(host, domain) {
                return fail(format!(
                    "node {n}: host {host:?} is under shellDomain {domain:?}"
                ));
            }
        }
        if !is_subdomain(host, parent) {
            return fail(format!("node {n}: host {host:?} is not under {parent:?}"));
        }
    }
    Ok(())
}

/// `[a-z][a-z0-9-]{0,15}`, and not shaped like a `hostId` (26 lowercase
/// base32 characters) so a node or region label is never read as one.
fn check_id(id: &str) -> Result<(), RegionsError> {
    let bytes = id.as_bytes();
    let well_formed = !bytes.is_empty()
        && bytes.len() <= ID_MAX_LEN
        && bytes[0].is_ascii_lowercase()
        && bytes
            .iter()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || *b == b'-');
    if !well_formed || looks_like_host_id(id) {
        return fail(format!("bad id {id:?}"));
    }
    Ok(())
}

/// Shape only (length and alphabet): unlike [`crate::is_valid_host_id`] the
/// trailing bits do not matter, an id merely resembling one is refused.
fn looks_like_host_id(text: &str) -> bool {
    text.len() == HOST_ID_LEN
        && text
            .bytes()
            .all(|b| b.is_ascii_lowercase() || (b'2'..=b'7').contains(&b))
}

struct CheckedOrigin<'a> {
    host: &'a str,
    loopback: bool,
}

/// A node url or a regional `api`: `https://<host>` exactly (lowercase, no
/// port, path, trailing slash, query or user info) with the host under
/// `suffix`, or, when `allow_loopback` is set, a loopback origin.
fn check_origin<'a>(
    url: &'a str,
    suffix: &str,
    allow_loopback: bool,
) -> Result<CheckedOrigin<'a>, String> {
    let Some((scheme, authority)) = url.split_once("://") else {
        return Err(format!("{url:?} is not an origin"));
    };
    if authority.is_empty()
        || authority
            .bytes()
            .any(|b| matches!(b, b'/' | b'?' | b'#' | b'@' | b'\\') || !b.is_ascii_graphic())
    {
        return Err(format!(
            "{url:?} must be a bare origin (no path, query or user info)"
        ));
    }
    let (host, port) = split_authority(authority);

    if allow_loopback && matches!(host, "127.0.0.1" | "localhost" | "[::1]") {
        if !matches!(scheme, "https" | "http") {
            return Err(format!("{url:?} must use https or http"));
        }
        if let Some(port) = port {
            if !is_canonical_port(port) {
                return Err(format!("{url:?} has an invalid port"));
            }
            // Written out, the default port makes a second spelling of the
            // same origin.
            let default = if scheme == "https" { "443" } else { "80" };
            if port == default {
                return Err(format!("{url:?} must not spell out the default port"));
            }
        }
        return Ok(CheckedOrigin {
            host,
            loopback: true,
        });
    }

    if scheme != "https" {
        return Err(format!("{url:?} must use https"));
    }
    if port.is_some() {
        return Err(format!("{url:?} must not carry a port"));
    }
    if !is_hostname(host) || !has_suffix(host, suffix) {
        return Err(format!("{url:?} must name a lowercase host ending with {suffix:?}"));
    }
    Ok(CheckedOrigin {
        host,
        loopback: false,
    })
}

/// `(host, port)`; an IPv6 literal keeps its brackets.
fn split_authority(authority: &str) -> (&str, Option<&str>) {
    if authority.starts_with('[') {
        return match authority.find(']') {
            Some(end) => {
                let (host, tail) = authority.split_at(end + 1);
                match tail.strip_prefix(':') {
                    Some(port) => (host, Some(port)),
                    // Anything else after `]` makes the host unrecognizable.
                    None if tail.is_empty() => (host, None),
                    None => (authority, None),
                }
            }
            None => (authority, None),
        };
    }
    match authority.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (authority, None),
    }
}

fn is_canonical_port(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 5
        && !text.starts_with('0')
        && text.bytes().all(|b| b.is_ascii_digit())
        && text.parse::<u16>().is_ok_and(|port| port != 0)
}

/// A lowercase DNS host name: dot-separated labels of 1–63 `[a-z0-9-]`
/// characters not starting or ending with `-`, at most 253 characters, a
/// last label that is not all digits (that would be an IPv4 address), and
/// spelled as a URL parser writes it (an `xn--` label must be valid
/// punycode).
fn is_hostname(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    let labels_ok = host.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
    });
    let last = host.rsplit('.').next().unwrap_or_default();
    labels_ok
        && !last.bytes().all(|b| b.is_ascii_digit())
        && idna::domain_to_ascii(host).is_ok_and(|ascii| ascii == host)
}

/// The suffix rule: with a leading dot, a strict subdomain; without one, the
/// host itself or a subdomain of it.
fn has_suffix(host: &str, suffix: &str) -> bool {
    if suffix.is_empty() {
        return false;
    }
    if suffix.starts_with('.') {
        host.len() > suffix.len() && host.ends_with(suffix)
    } else {
        host == suffix || is_subdomain(host, suffix)
    }
}

/// `host` ends with `.<domain>`.
fn is_subdomain(host: &str, domain: &str) -> bool {
    !domain.is_empty()
        && host
            .strip_suffix(domain)
            .is_some_and(|rest| rest.len() > 1 && rest.ends_with('.'))
}

/// The host name without its first label.
fn parent_of(domain: &str) -> Option<&str> {
    domain
        .split_once('.')
        .map(|(_, parent)| parent)
        .filter(|parent| !parent.is_empty())
}

fn default_weight() -> u32 {
    1
}

fn is_default_weight(weight: &u32) -> bool {
    *weight == default_weight()
}

fn is_false(value: &bool) -> bool {
    !*value
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    /// The example of the format description.
    fn example() -> Value {
        json!({
            "v": 1,
            "rev": 7,
            "regions": [
                {
                    "id": "cn",
                    "name": "Mainland China",
                    "names": {"zh-CN": "中国大陆", "zh-TW": "中國大陸"},
                    "api": "https://cn.spacering.net",
                    "shellDomain": "cn.relay.codeg.app",
                    "nodes": [
                        {"id": "cn-1", "url": "https://cn-1.relay.codeg.app"},
                        {"id": "cn-2", "url": "https://cn-2.relay.codeg.app", "weight": 2}
                    ]
                },
                {
                    "id": "jp",
                    "name": "Japan",
                    "names": {"zh-CN": "日本"},
                    "api": "https://spacering.net",
                    "shellDomain": "jp.relay.codeg.app",
                    "nodes": [{"id": "jp-1", "url": "https://jp-1.relay.codeg.app"}]
                }
            ]
        })
    }

    fn config() -> RegionsConfig {
        serde_json::from_value(example()).unwrap()
    }

    fn prod() -> RegionRules {
        RegionRules::production()
    }

    fn debug_rules() -> RegionRules {
        RegionRules {
            allow_loopback_http: true,
            ..RegionRules::production()
        }
    }

    fn node(id: &str, url: &str) -> RegionNode {
        RegionNode {
            id: id.into(),
            url: url.into(),
            weight: 1,
        }
    }

    /// Applies `edit` to the example and expects the result to be rejected
    /// with a message containing `needle`.
    #[track_caller]
    fn rejects(needle: &str, edit: impl FnOnce(&mut RegionsConfig)) {
        rejects_with(&prod(), needle, edit);
    }

    #[track_caller]
    fn rejects_with(rules: &RegionRules, needle: &str, edit: impl FnOnce(&mut RegionsConfig)) {
        let mut config = config();
        edit(&mut config);
        let err = validate_regions(&config, rules).expect_err("should be rejected");
        assert!(err.0.contains(needle), "{err} does not mention {needle:?}");
    }

    #[track_caller]
    fn accepts_with(rules: &RegionRules, edit: impl FnOnce(&mut RegionsConfig)) {
        let mut config = config();
        edit(&mut config);
        validate_regions(&config, rules).unwrap();
    }

    #[test]
    fn example_parses_and_round_trips() {
        let text = serde_json::to_vec(&example()).unwrap();
        let config = parse_regions(&text, &prod()).unwrap();
        assert_eq!(config.rev, 7);
        let cn = config.region("cn").unwrap();
        assert_eq!(cn.shell_domain, "cn.relay.codeg.app");
        assert_eq!(cn.names["zh-TW"], "中國大陸");
        assert_eq!(cn.nodes[0].weight, 1, "weight defaults to 1");
        assert_eq!(cn.nodes[1].weight, 2);
        assert!(!cn.retired);
        assert!(config.region("kr").is_none());
        assert_eq!(
            config.parent_domain().as_deref(),
            Some("relay.codeg.app")
        );

        // Serializes back to the same document (defaults omitted).
        assert_eq!(serde_json::to_value(&config).unwrap(), example());
        // Every field survives a round trip, including non-defaults.
        let mut changed = config.clone();
        changed.regions[1].retired = true;
        changed.regions[1].names.clear();
        let value = serde_json::to_value(&changed).unwrap();
        assert_eq!(value["regions"][1]["retired"], true);
        assert!(value["regions"][1].get("names").is_none());
        assert_eq!(
            serde_json::from_value::<RegionsConfig>(value).unwrap(),
            changed
        );
    }

    #[test]
    fn unknown_fields_are_ignored() {
        let mut value = example();
        value["future"] = json!(1);
        value["regions"][0]["nodes"][0]["future"] = json!("x");
        let text = serde_json::to_vec(&value).unwrap();
        assert_eq!(parse_regions(&text, &prod()).unwrap(), config());
    }

    #[test]
    fn document_size_and_json() {
        let mut value = example();
        value["padding"] = json!("x".repeat(REGIONS_MAX_BYTES));
        let text = serde_json::to_vec(&value).unwrap();
        let err = parse_regions(&text, &prod()).unwrap_err();
        assert!(err.0.contains("exceeds"), "{err}");
        assert!(parse_regions(b"{", &prod()).is_err());
        assert!(parse_regions(b"[]", &prod()).is_err());
        // A missing required field.
        let mut value = example();
        value["regions"][0].as_object_mut().unwrap().remove("api");
        assert!(parse_regions(&serde_json::to_vec(&value).unwrap(), &prod()).is_err());
    }

    #[test]
    fn version_must_be_1() {
        rejects("version", |c| c.v = 2);
        rejects("version", |c| c.v = 0);
    }

    #[test]
    fn rev_must_be_positive() {
        rejects("rev", |c| c.rev = 0);
    }

    #[test]
    fn region_count() {
        rejects("regions", |c| c.regions.clear());
        rejects("regions", |c| {
            let template = c.regions[1].clone();
            c.regions = (0..=REGIONS_MAX)
                .map(|i| {
                    let mut region = template.clone();
                    region.id = format!("r{i}");
                    region.shell_domain = format!("r{i}.relay.codeg.app");
                    region.nodes = vec![node(
                        &format!("r{i}-1"),
                        &format!("https://r{i}-1.relay.codeg.app"),
                    )];
                    region
                })
                .collect();
        });
    }

    #[test]
    fn nodes_per_region() {
        rejects("nodes", |c| c.regions[1].nodes.clear());
        rejects("nodes", |c| {
            c.regions[1].nodes = (0..=REGION_NODES_MAX)
                .map(|i| {
                    node(
                        &format!("jp-{i}"),
                        &format!("https://jp-{i}.relay.codeg.app"),
                    )
                })
                .collect();
        });
    }

    #[test]
    fn nodes_in_total() {
        // Three regions of 22 nodes: each within the per-region limit, 66 in
        // total.
        let build = |per_region: usize| {
            move |c: &mut RegionsConfig| {
                let template = c.regions[1].clone();
                c.regions = ["a", "b", "c"]
                    .iter()
                    .map(|r| {
                        let mut region = template.clone();
                        region.id = (*r).to_owned();
                        region.shell_domain = format!("{r}.relay.codeg.app");
                        region.nodes = (0..per_region)
                            .map(|i| {
                                node(
                                    &format!("{r}-{i}"),
                                    &format!("https://{r}-{i}.relay.codeg.app"),
                                )
                            })
                            .collect();
                        region
                    })
                    .collect();
            }
        };
        rejects("in total", build(22));
        accepts_with(&prod(), build(21));
    }

    #[test]
    fn id_syntax() {
        for bad in [
            "",
            "Cn",
            "1cn",
            "-cn",
            "c_n",
            "c.n",
            "cn ",
            "abcdefghijklmnopq",
        ] {
            rejects("bad id", |c| c.regions[0].id = bad.into());
            rejects("bad id", |c| c.regions[0].nodes[0].id = bad.into());
        }
        // Up to 16 characters, digits and hyphens after the first letter.
        accepts_with(&prod(), |c| c.regions[0].id = "abcdefghijklmnop".into());
        accepts_with(&prod(), |c| c.regions[0].nodes[0].id = "a-9".into());
    }

    #[test]
    fn id_must_not_look_like_a_host_id() {
        assert!(looks_like_host_id("fvyrmqvxe2yeialcpsu7xlbs6u"));
        assert!(!looks_like_host_id("fvyrmqvxe2yeialcpsu7xlbs6"));
        assert!(!looks_like_host_id("fvyrmqvxe2yeialcpsu7xlbs61"));
        rejects("bad id", |c| {
            c.regions[0].id = "fvyrmqvxe2yeialcpsu7xlbs6u".into()
        });
        rejects("bad id", |c| {
            c.regions[0].nodes[0].id = "fvyrmqvxe2yeialcpsu7xlbs6u".into()
        });
    }

    #[test]
    fn ids_unique_across_regions_and_nodes() {
        rejects("duplicate id", |c| c.regions[1].id = "cn".into());
        rejects("duplicate id", |c| c.regions[1].nodes[0].id = "cn-1".into());
        rejects("duplicate id", |c| c.regions[0].nodes[1].id = "cn-1".into());
        // A node may not share a region's id either.
        rejects("duplicate id", |c| c.regions[1].nodes[0].id = "cn".into());
        rejects("duplicate id", |c| c.regions[1].id = "cn-2".into());
    }

    #[test]
    fn node_url_is_a_bare_https_origin_under_the_suffix() {
        for bad in [
            "http://cn-1.relay.codeg.app",
            "wss://cn-1.relay.codeg.app",
            "https://cn-1.relay.codeg.app:443",
            "https://cn-1.relay.codeg.app:8443",
            "https://cn-1.relay.codeg.app/",
            "https://cn-1.relay.codeg.app/v1",
            "https://cn-1.relay.codeg.app?a=1",
            "https://cn-1.relay.codeg.app#x",
            "https://user@cn-1.relay.codeg.app",
            "https://CN-1.relay.codeg.app",
            "https://cn-1.relay.codeg.app.",
            "https://cn_1.relay.codeg.app",
            "https://cn-1.relay.codeg.application",
            "https://cn-1.relay.example.com",
            // The relay parent itself and hosts outside it: the API suffix
            // and SpaceRing's own site never name a node.
            "https://relay.codeg.app",
            "https://evilrelay.codeg.app",
            "https://cn-1.codeg.app",
            "https://cn-1.spacering.net",
            "https://spacering.net",
            "https://evilspacering.net",
            // Not valid punycode: a URL parser refuses or rewrites it.
            "https://xn--a.relay.codeg.app",
            "https://xn--.relay.codeg.app",
            "https://127.0.0.1",
            "https://[::1]",
            "cn-1.relay.codeg.app",
            "https://",
        ] {
            rejects("url", |c| c.regions[0].nodes[0].url = bad.into());
        }
    }

    #[test]
    fn node_urls_unique() {
        rejects("duplicate url", |c| {
            c.regions[0].nodes[1].url = "https://cn-1.relay.codeg.app".into()
        });
        rejects("duplicate url", |c| {
            c.regions[1].nodes[0].url = "https://cn-1.relay.codeg.app".into()
        });
    }

    #[test]
    fn api_is_main_or_under_the_api_suffix() {
        accepts_with(&prod(), |c| {
            c.regions[0].api = "https://spacering.net".into()
        });
        accepts_with(&prod(), |c| {
            c.regions[0].api = "https://api-cn.spacering.net".into()
        });
        for bad in [
            "https://spacering.net/",
            "http://spacering.net",
            "http://cn.spacering.net",
            "https://cn.spacering.net:8443",
            "https://cn.spacering.net/api",
            "https://evil.example",
            "https://spacering.net.evil.example",
            // The relay suffix is not an API suffix.
            "https://cn.relay.codeg.app",
            "https://api.codeg.app",
            "",
        ] {
            rejects("api", |c| c.regions[0].api = bad.into());
        }
        // The main API follows the rules' value, not a fixed string.
        let rules = RegionRules {
            main_api: "https://main.example".into(),
            ..prod()
        };
        accepts_with(&rules, |c| c.regions[1].api = "https://main.example".into());
        rejects_with(&rules, "api", |_| {});
    }

    #[test]
    fn shell_domain_is_a_lowercase_host_under_the_suffix() {
        for bad in [
            "CN.relay.codeg.app",
            "cn.relay.example.com",
            "relay.codeg.app",
            "cn.codeg.app",
            "spacering.net",
            // The API suffix is not a relay suffix.
            "cn.spacering.net",
            "cn..relay.codeg.app",
            "https://cn.relay.codeg.app",
            "cn.relay.codeg.app:443",
            "-cn.relay.codeg.app",
            "",
        ] {
            rejects("shellDomain", |c| c.regions[0].shell_domain = bad.into());
        }
    }

    #[test]
    fn shell_domains_unique() {
        rejects("duplicate shellDomain", |c| {
            c.regions[1].shell_domain = "cn.relay.codeg.app".into()
        });
    }

    #[test]
    fn node_is_never_a_shell_domain_or_under_one() {
        // A node named like another region's entry.
        rejects("under shellDomain", |c| {
            c.regions[1].nodes[0].url = "https://cn.relay.codeg.app".into()
        });
        // A node under a region entry, where page origins live.
        rejects("under shellDomain", |c| {
            c.regions[1].nodes[0].url = "https://jp-1.jp.relay.codeg.app".into()
        });
    }

    #[test]
    fn shell_domains_share_one_parent() {
        rejects("like the others", |c| {
            c.regions[1].shell_domain = "jp.edge.relay.codeg.app".into()
        });
        // Every node sits under that parent too: with every entry one level
        // deeper, nodes directly under the relay suffix are outside it.
        let deeper = |c: &mut RegionsConfig| {
            c.regions[0].shell_domain = "cn.edge.relay.codeg.app".into();
            c.regions[1].shell_domain = "jp.edge.relay.codeg.app".into();
        };
        rejects("is not under", deeper);
        accepts_with(&prod(), |c| {
            deeper(c);
            for region in &mut c.regions {
                for node in &mut region.nodes {
                    node.url = format!("https://{}.edge.relay.codeg.app", node.id);
                }
            }
        });
        // A deeper node is still under the parent.
        accepts_with(&prod(), |c| {
            c.regions[1].nodes[0].url = "https://a.jp-1.relay.codeg.app".into()
        });
    }

    #[test]
    fn weight_range() {
        rejects("weight", |c| c.regions[0].nodes[0].weight = 0);
        rejects("weight", |c| c.regions[0].nodes[0].weight = 101);
        accepts_with(&prod(), |c| c.regions[0].nodes[0].weight = 100);
    }

    #[test]
    fn loopback_only_when_allowed() {
        let loopback = [
            "http://127.0.0.1:7600",
            "http://localhost:7600",
            "http://[::1]:7600",
            "http://localhost",
            "https://localhost:8443",
        ];
        for url in loopback {
            accepts_with(&debug_rules(), |c| c.regions[1].nodes[0].url = url.into());
            accepts_with(&debug_rules(), |c| c.regions[1].api = url.into());
            rejects("url", |c| c.regions[1].nodes[0].url = url.into());
            rejects("api", |c| c.regions[1].api = url.into());
        }
        // Loopback means these three spellings only, with a valid port.
        for bad in [
            "http://127.0.0.2:7600",
            "http://192.168.1.20:7600",
            "http://localhost.example:7600",
            "http://cn-9.relay.codeg.app",
            "http://localhost:0",
            "http://localhost:07600",
            "http://localhost:65536",
            "http://localhost:7600/",
            // The default port spelled out: a second spelling of an origin.
            "http://localhost:80",
            "https://localhost:443",
            "http://[::1]x",
            "ws://localhost:7600",
        ] {
            rejects_with(&debug_rules(), "url", |c| {
                c.regions[1].nodes[0].url = bad.into()
            });
        }
        // The other rules still hold in a debug configuration.
        rejects_with(&debug_rules(), "shellDomain", |c| {
            c.regions[1].shell_domain = "localhost".into()
        });
        rejects_with(&debug_rules(), "url", |c| {
            c.regions[1].nodes[0].url = "https://jp-1.edge.spacering.net".into()
        });
        rejects_with(&debug_rules(), "is not under", |c| {
            c.regions[0].shell_domain = "cn.edge.relay.codeg.app".into();
            c.regions[1].shell_domain = "jp.edge.relay.codeg.app".into();
        });
    }

    #[test]
    fn relay_and_api_suffixes_apply_to_their_own_fields() {
        let rules = RegionRules {
            relay_suffix: ".relay.example".into(),
            api_suffix: ".api.example".into(),
            main_api: "https://api.example".into(),
            allow_loopback_http: false,
        };
        let swap = |c: &mut RegionsConfig| {
            c.regions[0].api = "https://cn.api.example".into();
            c.regions[1].api = "https://api.example".into();
            for region in &mut c.regions {
                region.shell_domain = format!("{}.relay.example", region.id);
                for node in &mut region.nodes {
                    node.url = format!("https://{}.relay.example", node.id);
                }
            }
        };
        accepts_with(&rules, swap);
        rejects_with(&rules, "api", |c| {
            swap(c);
            c.regions[0].api = "https://cn.relay.example".into();
        });
        rejects_with(&rules, "url", |c| {
            swap(c);
            c.regions[0].nodes[0].url = "https://cn-1.api.example".into();
        });
        rejects_with(&rules, "shellDomain", |c| {
            swap(c);
            c.regions[0].shell_domain = "cn.api.example".into();
        });
    }

    #[test]
    fn suffix_without_a_leading_dot() {
        // A debug suffix such as `localhost` matches whole labels.
        let rules = RegionRules {
            relay_suffix: "localhost".into(),
            api_suffix: "localhost".into(),
            main_api: "http://localhost:8787".into(),
            allow_loopback_http: true,
        };
        let config = RegionsConfig {
            v: 1,
            rev: 1,
            regions: vec![Region {
                id: "dev".into(),
                name: "Dev".into(),
                names: BTreeMap::new(),
                api: "http://localhost:8787".into(),
                shell_domain: "dev.relay.localhost".into(),
                nodes: vec![
                    node("dev-1", "http://127.0.0.1:7600"),
                    node("dev-2", "https://dev-2.relay.localhost"),
                ],
                retired: false,
            }],
        };
        validate_regions(&config, &rules).unwrap();
        assert_eq!(config.parent_domain().as_deref(), Some("relay.localhost"));
        let mut bad = config.clone();
        bad.regions[0].nodes[1].url = "https://dev-2.relay.notlocalhost".into();
        assert!(validate_regions(&bad, &rules).is_err());

        assert!(has_suffix("localhost", "localhost"));
        assert!(has_suffix("a.localhost", "localhost"));
        assert!(!has_suffix("alocalhost", "localhost"));
        assert!(!has_suffix("spacering.net", ".spacering.net"));
        assert!(has_suffix("a.spacering.net", ".spacering.net"));
        assert!(!has_suffix("a.spacering.net", ""));
    }

    #[test]
    fn errors_render() {
        let err = validate_regions(
            &RegionsConfig {
                v: 1,
                rev: 0,
                regions: vec![],
            },
            &prod(),
        )
        .unwrap_err();
        assert_eq!(
            err.to_string(),
            "invalid relay regions: rev must be at least 1"
        );
    }

    #[test]
    fn parent_domain_of_an_empty_config() {
        let empty = RegionsConfig {
            v: 1,
            rev: 1,
            regions: vec![],
        };
        assert_eq!(empty.parent_domain(), None);
        assert_eq!(parent_of("localhost"), None);
        assert_eq!(parent_of("a.b.c"), Some("b.c"));
    }
}

// ─── The Host's node order ─────────────────────────────────────────────

/// 2^64, exactly representable as an f64.
const HRW_TWO_POW_64: f64 = 18_446_744_073_709_551_616.0;

/// The order a Host tries the nodes of one region in (§13.2): weighted
/// rendezvous hashing over its hostId, highest score first. A Device that
/// learns the Host's region elsewhere (a SpaceRing account's computer list)
/// dials the nodes in this order, so its first attempt goes to the node the
/// Host most likely sits on.
///
/// ```text
/// x     = u64be(SHA-256("codeg-relay/hrw\n" + hostId + "\n" + nodeId)[0..8])
/// u     = (x + 0.5) / 2^64
/// score = weight / -ln(u)
/// ```
///
/// With equal weights `x` is compared directly (integers: the same order on
/// every platform, whatever its `ln`); equal scores go to the smaller node
/// id. This must stay identical to the Host's own ranking
/// (`src/relay/runtime/srn_nodes.rs`, `node_order`): the tests below pin
/// the vectors both are checked against.
pub fn hrw_node_order<'a>(host_id: &str, nodes: &'a [RegionNode]) -> Vec<&'a RegionNode> {
    let equal_weights = nodes
        .windows(2)
        .all(|pair| pair[0].weight == pair[1].weight);
    let mut ranked: Vec<(&'a RegionNode, u64, f64)> = nodes
        .iter()
        .map(|node| {
            let x = hrw_x(host_id, &node.id);
            let score = if equal_weights {
                0.0
            } else {
                hrw_score(x, node.weight)
            };
            (node, x, score)
        })
        .collect();
    ranked.sort_by(|a, b| {
        let by_rank = if equal_weights {
            b.1.cmp(&a.1)
        } else {
            b.2.total_cmp(&a.2)
        };
        by_rank.then_with(|| a.0.id.cmp(&b.0.id))
    });
    ranked.into_iter().map(|(node, _, _)| node).collect()
}

/// The rendezvous hash of one (host, node) pair.
fn hrw_x(host_id: &str, node_id: &str) -> u64 {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(crate::consts::HRW_CONTEXT.as_bytes());
    hasher.update(host_id.as_bytes());
    hasher.update(b"\n");
    hasher.update(node_id.as_bytes());
    let digest = hasher.finalize();
    let mut first = [0u8; 8];
    first.copy_from_slice(&digest[..8]);
    u64::from_be_bytes(first)
}

/// `weight / -ln(u)`; `-ln(u)` is an Exp(1) draw, so a node wins with a
/// probability proportional to its weight.
fn hrw_score(x: u64, weight: u32) -> f64 {
    let u = (x as f64 + 0.5) / HRW_TWO_POW_64;
    // For x close to 2^64 the sum rounds up to 2^64 and `u` becomes exactly
    // 1: clamped so the score stays finite and positive.
    let d = (-u.ln()).max(f64::MIN_POSITIVE);
    f64::from(weight) / d
}

#[cfg(test)]
mod hrw_tests {
    use super::*;

    fn node(id: &str, weight: u32) -> RegionNode {
        RegionNode {
            id: id.to_string(),
            url: format!("https://{id}.relay.codeg.app"),
            weight,
        }
    }

    fn ids(order: &[&RegionNode]) -> Vec<String> {
        order.iter().map(|node| node.id.clone()).collect()
    }

    // The same vectors the Host's `srn_nodes.rs` pins
    // (`hash_is_sha256_prefix_big_endian`, `fixed_vectors`): both sides
    // must order a region alike.

    #[test]
    fn hash_is_sha256_prefix_big_endian() {
        // SHA-256("codeg-relay/hrw\nhost-a\nn1") starts with 654af8f00170c0dc.
        assert_eq!(hrw_x("host-a", "n1"), 0x654a_f8f0_0170_c0dc);
        assert_eq!(hrw_x("host-a", "n2"), 0x7217_d7a8_1a52_20de);
        assert_eq!(hrw_x("host-a", "n3"), 0xc748_ae22_3a1d_6d57);
    }

    #[test]
    fn fixed_vectors_match_the_host() {
        // Equal weights: highest x first.
        let equal = vec![node("n1", 1), node("n2", 1), node("n3", 1)];
        assert_eq!(ids(&hrw_node_order("host-a", &equal)), ["n3", "n2", "n1"]);

        // u ≈ 0.396 / 0.446 / 0.778 → -ln(u) ≈ 0.927 / 0.808 / 0.251.
        let heavy_n1 = vec![node("n1", 10), node("n2", 1), node("n3", 1)];
        assert_eq!(
            ids(&hrw_node_order("host-a", &heavy_n1)),
            ["n1", "n3", "n2"]
        );
        let heavy_n2 = vec![node("n1", 1), node("n2", 4), node("n3", 1)];
        assert_eq!(
            ids(&hrw_node_order("host-a", &heavy_n2)),
            ["n2", "n3", "n1"]
        );
    }

    #[test]
    fn the_order_ignores_the_input_order() {
        let list: Vec<RegionNode> = (0..8u32)
            .map(|i| node(&format!("n{i}"), 1 + i % 3))
            .collect();
        let mut reversed = list.clone();
        reversed.reverse();
        for host in ["host-a", "host-b", "abcdefghijklmnopqrstuvwxyz"] {
            assert_eq!(
                ids(&hrw_node_order(host, &list)),
                ids(&hrw_node_order(host, &reversed))
            );
        }
    }

    #[test]
    fn equal_weights_of_any_size_order_by_x() {
        for weight in [1, 7, 100] {
            let list = vec![node("n1", weight), node("n2", weight), node("n3", weight)];
            assert_eq!(ids(&hrw_node_order("host-a", &list)), ["n3", "n2", "n1"]);
        }
    }

    #[test]
    fn the_score_stays_finite_at_the_top_of_the_range() {
        let top = hrw_score(u64::MAX, 1);
        assert!(top.is_finite() && top > 0.0);
        assert!(hrw_score(0, 1) < hrw_score(u64::MAX / 2, 1));
    }

    #[test]
    fn empty_and_single_node_orders() {
        assert!(hrw_node_order("host-a", &[]).is_empty());
        let one = vec![node("only", 5)];
        assert_eq!(ids(&hrw_node_order("host-a", &one)), ["only"]);
    }
}
