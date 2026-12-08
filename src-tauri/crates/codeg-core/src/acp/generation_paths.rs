//! Where one-shot (text generation) sessions run, recognised in a session
//! list: split out of `acp::one_shot` for the crate layering (the import
//! service in `codeg-core` filters them out of a scan).

use crate::parsers::normalize_path_for_matching;

/// Where one-shot sessions run, recognised in a session list: a scan drops
/// every session whose working directory is the generation root or under it.
///
/// Both spellings of the root are matched, as configured and as the file
/// system resolves it, because an agent may record either (a data directory
/// under a symlink, macOS `/tmp` → `/private/tmp`).
pub struct GenerationPaths {
    roots: Vec<String>,
}

impl GenerationPaths {
    pub fn current() -> Self {
        let root = crate::paths::codeg_text_generation_root();
        let mut roots = vec![normalize_path_for_matching(&root.to_string_lossy())];
        if let Ok(real) = std::fs::canonicalize(&root) {
            let real = normalize_path_for_matching(&real.to_string_lossy());
            if !roots.contains(&real) {
                roots.push(real);
            }
        }
        Self { roots }
    }

    pub fn contains(&self, folder_path: &str) -> bool {
        let path = normalize_path_for_matching(folder_path);
        self.roots.iter().any(|root| {
            path == *root
                || path
                    .strip_prefix(root.as_str())
                    .is_some_and(|rest| rest.starts_with('/'))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generation_paths_match_the_root_and_below_only() {
        let paths = GenerationPaths {
            roots: vec!["/data/text-generation".to_string()],
        };
        assert!(paths.contains("/data/text-generation"));
        assert!(paths.contains("/data/text-generation/"));
        assert!(paths.contains("/data/text-generation/nested"));
        assert!(!paths.contains("/data/text-generation-other"));
        assert!(!paths.contains("/data"));
        assert!(!paths.contains("/repo"));
    }
}
