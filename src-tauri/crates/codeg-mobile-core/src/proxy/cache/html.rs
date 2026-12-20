//! What a computer's `/mobile` document says about its build: the build id,
//! and the static files it loads (for pre-warming).
//!
//! The document is a static export (`next build` with `output: "export"`),
//! so it is the same bytes for as long as the computer runs one build. Its
//! scripts and styles are named by their content under `/_next/static/`.

use std::collections::HashSet;

use sha2::{Digest, Sha256};

pub(crate) const STATIC_PREFIX: &str = "/_next/static/";
/// More than a `/mobile` document references (75 files on 12-19). Also
/// what bounds the files a computer's current build keeps from eviction.
pub(super) const MAX_ASSETS: usize = 400;
const MAX_PATH_LEN: usize = 512;
const MAX_BUILD_ID_LEN: usize = 128;

/// Files Next writes into the build's own directory,
/// `/_next/static/<buildId>/`.
const BUILD_DIR_FILES: &[&str] = &[
    "_buildManifest.js",
    "_ssgManifest.js",
    "_clientMiddlewareManifest.js",
];

#[derive(Debug, Default, PartialEq, Eq)]
pub(super) struct PageScan {
    pub build_id: String,
    /// Paths of the static files the document references, in order.
    pub assets: Vec<String>,
}

/// Reads the build id and static files of a `/mobile` document.
///
/// The build id is the `/_next/static/<buildId>/` directory when the
/// document names it, else the id in the App Router's flight data
/// (`"b":"<buildId>"`, which is where Next 16 keeps it), else a hash of the
/// document: a static export's document changes with every build (its
/// files have new names), so the hash tells builds apart just as well.
pub(super) fn scan(html: &[u8]) -> PageScan {
    let text = String::from_utf8_lossy(html);
    let mut assets = Vec::new();
    let mut seen = HashSet::new();
    let mut build_dir = None;
    let mut rest: &str = &text;
    while let Some(at) = rest.find(STATIC_PREFIX) {
        let tail = &rest[at..];
        let len = tail.bytes().take_while(|b| is_path_byte(*b)).count();
        let path = &tail[..len];
        rest = &tail[STATIC_PREFIX.len()..];
        if build_dir.is_none() {
            build_dir = build_dir_id(path);
        }
        if assets.len() < MAX_ASSETS && is_asset_path(path) && seen.insert(path.to_string()) {
            assets.push(path.to_string());
        }
    }
    let build_id = build_dir
        .or_else(|| flight_build_id(&text))
        .unwrap_or_else(|| {
            let hash = format!("{:x}", Sha256::digest(html));
            format!("html-{}", &hash[..24])
        });
    PageScan { build_id, assets }
}

/// What a path in the document can be made of: it ends at a quote, a
/// backslash (an escaped quote in a script's string), `?`, `)` or space.
fn is_path_byte(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b"-._~/%@+".contains(&b)
}

/// A file under `/_next/static/` (not the bare directory a script builds
/// names from), without `..`.
pub(crate) fn is_asset_path(path: &str) -> bool {
    path.starts_with(STATIC_PREFIX)
        && path.len() <= MAX_PATH_LEN
        && path
            .rsplit('/')
            .next()
            .is_some_and(|name| name.contains('.') && !name.starts_with('.'))
        && !path.split('/').any(|segment| segment == "..")
}

fn is_build_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= MAX_BUILD_ID_LEN
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// `<buildId>` of `/_next/static/<buildId>/_buildManifest.js` and the like.
fn build_dir_id(path: &str) -> Option<String> {
    let rest = path.strip_prefix(STATIC_PREFIX)?;
    let (id, file) = rest.split_once('/')?;
    (BUILD_DIR_FILES.contains(&file) && is_build_id(id)).then(|| id.to_string())
}

/// The build id in the flight data, which sits in the document as a
/// script's string literal (quotes escaped) or as plain JSON.
fn flight_build_id(text: &str) -> Option<String> {
    for marker in [r#"\"b\":\""#, r#""b":""#] {
        if let Some(at) = text.find(marker) {
            let id: String = text[at + marker.len()..]
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .collect();
            if is_build_id(&id) {
                return Some(id);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As Next 16 writes `/mobile` (shortened from 12-19's `out/`).
    const NEXT_16: &str = concat!(
        r#"<!DOCTYPE html><html><head><link rel="stylesheet" href="/_next/static/chunks/06q8lm6y95ac4.css" data-precedence="next"/>"#,
        r#"<link rel="preload" as="script" fetchPriority="low" href="/_next/static/chunks/00-8lj03spul8.js"/>"#,
        r#"<script src="/_next/static/chunks/01algzl05ykfx.js" async=""></script>"#,
        r#"<style>@font-face{src:url(/_next/static/media/KaTeX_AMS-Regular.25ieegmnh38ts.woff2)}</style></head>"#,
        r#"<body><script>self.__next_f.push([1,"0:{\"P\":null,\"b\":\"IekX-ozz787yMXWSagxoW\"}\n26:\"/_next/static/chunks/2_ljlsq11.js\"\n"])</script>"#,
        r#"<script>var p="/_next/static/chunks/";</script>"#,
        r#"<script src="/_next/static/chunks/00-8lj03spul8.js?dpl=x"></script></body></html>"#,
    );

    #[test]
    fn reads_next_16s_build_id_and_files() {
        let scan = scan(NEXT_16.as_bytes());
        assert_eq!(scan.build_id, "IekX-ozz787yMXWSagxoW");
        assert_eq!(
            scan.assets,
            [
                "/_next/static/chunks/06q8lm6y95ac4.css",
                "/_next/static/chunks/00-8lj03spul8.js",
                "/_next/static/chunks/01algzl05ykfx.js",
                "/_next/static/media/KaTeX_AMS-Regular.25ieegmnh38ts.woff2",
                "/_next/static/chunks/2_ljlsq11.js",
            ]
        );
    }

    #[test]
    fn the_build_directory_wins_over_the_flight_data() {
        let html =
            r#"<script src="/_next/static/abc_DEF-1/_buildManifest.js"></script>{"b":"other"}"#;
        let scan = scan(html.as_bytes());
        assert_eq!(scan.build_id, "abc_DEF-1");
        assert_eq!(scan.assets, ["/_next/static/abc_DEF-1/_buildManifest.js"]);
        assert_eq!(super::scan(br#"{"b":"plain-json"}"#).build_id, "plain-json");
    }

    #[test]
    fn a_document_without_a_build_id_is_known_by_its_hash() {
        let one = scan(b"<script src=\"/_next/static/chunks/a.js\"></script>");
        let other = scan(b"<script src=\"/_next/static/chunks/b.js\"></script>");
        assert!(one.build_id.starts_with("html-"));
        assert_ne!(one.build_id, other.build_id);
        assert_eq!(
            one.build_id,
            scan(b"<script src=\"/_next/static/chunks/a.js\"></script>").build_id
        );
    }

    #[test]
    fn only_files_under_the_static_directory_are_assets() {
        assert!(is_asset_path("/_next/static/chunks/a.js"));
        assert!(!is_asset_path("/_next/static/chunks/"));
        assert!(!is_asset_path("/_next/static/../api/x.js"));
        assert!(!is_asset_path("/_next/data/x.json"));
        assert!(!is_asset_path("/_next/static/chunks/.hidden"));
    }
}
