//! pi driver: `scope` (task D15). The models Pi's `enabledModels` setting
//! keeps to (its scoped models), which the model option offers; and whether
//! its settings offer skills as commands ([`skill_commands`]).
//!
//! RPC `get_available_models` lists every model with a login, scoped or not,
//! so the driver reads the setting and resolves its patterns the way Pi does
//! (`resolveModelScopeFromModels`), as far as it can tell.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use codeg_history::parsers::pi::resolve_pi_agent_dir_from;
use codeg_protocol::agent::ResolvedLaunch;
use serde_json::Value;

use super::session::AGENT_DIR_VAR;
use super::trust::{self, SETTINGS_FILE};

/// The `enabledModels` patterns a Pi of `launch` in `workspace` runs with.
/// Missing, malformed or empty settings leave the model list whole.
///
/// So does a workspace that sets its own: a trusted project's
/// `.pi/settings.json` replaces the agent dir's list outright, and whether Pi
/// trusts the project is settled inside Pi at startup (`trust.json`, an
/// extension, `defaultProjectTrust`). Codeg can't tell which list that Pi
/// runs with, and the wrong one would hide models it offers. A project file
/// Pi loads nothing from (unreadable, or JSON other than an object) leaves
/// the agent dir's list in force, as in Pi; one Codeg can't parse counts as
/// setting its own, since Pi's parser may still read it.
pub fn enabled_models(launch: &ResolvedLaunch, workspace: &Path) -> Option<Vec<String>> {
    // Pi runs in the workspace, which a relative agent dir starts from.
    let agent_dir = workspace.join(agent_dir(launch)?);
    if let Ok(raw) = fs::read_to_string(workspace.join(".pi").join(SETTINGS_FILE)) {
        match parse(&raw) {
            Ok(Value::Object(project)) if project.contains_key("enabledModels") => return None,
            Ok(_) => {}
            Err(_) => return None,
        }
    }
    let raw = fs::read_to_string(agent_dir.join(SETTINGS_FILE)).ok()?;
    let patterns: Vec<String> = parse(&raw)
        .ok()?
        .get("enabledModels")?
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .map(str::trim)
        .filter(|pattern| !pattern.is_empty())
        .map(str::to_owned)
        .collect();
    (!patterns.is_empty()).then_some(patterns)
}

/// Whether Pi's skills are offered as `/skill:<name>`: `enableSkillCommands`,
/// the workspace's over the agent dir's; on unless one turns it off.
pub fn skill_commands(launch: &ResolvedLaunch, workspace: &Path) -> bool {
    let read = |dir: PathBuf| {
        let raw = fs::read_to_string(dir.join(SETTINGS_FILE)).ok()?;
        parse(&raw).ok()
    };
    let project = read(workspace.join(".pi"));
    let global = agent_dir(launch).and_then(|dir| read(workspace.join(dir)));
    let set = |pointer: &str| {
        [&project, &global]
            .into_iter()
            .flatten()
            .find_map(|settings| settings.pointer(pointer)?.as_bool())
    };
    set("/enableSkillCommands")
        .or_else(|| set("/skills/enableSkillCommands"))
        .unwrap_or(true)
}

/// The agent dir the process gets: its environment's, which an extension may
/// have set after the launch was resolved, else the launch's.
fn agent_dir(launch: &ResolvedLaunch) -> Option<PathBuf> {
    let set = launch.env_set.get(AGENT_DIR_VAR);
    match set.filter(|dir| !dir.is_empty()) {
        Some(dir) => {
            let home = trust::home_of(launch);
            Some(resolve_pi_agent_dir_from(Some(dir.into()), home.as_deref()))
        }
        None => trust::agent_dir(launch),
    }
}

/// `raw` as JSON, past a leading byte-order mark, which Pi strips.
fn parse(raw: &str) -> serde_json::Result<Value> {
    serde_json::from_str(raw.strip_prefix('\u{feff}').unwrap_or(raw))
}

const THINKING_LEVELS: &[&str] = &["off", "minimal", "low", "medium", "high", "xhigh", "max"];

fn without_thinking_level(pattern: &str) -> &str {
    let Some((model, level)) = pattern.rsplit_once(':') else {
        return pattern;
    };
    if model.is_empty() || !THINKING_LEVELS.contains(&level) {
        pattern
    } else {
        model
    }
}

fn glob_matches(value: &str, pattern: &str) -> bool {
    let value = value.chars().collect::<Vec<_>>();
    let pattern = pattern.chars().collect::<Vec<_>>();
    let mut value_index = 0;
    let mut pattern_index = 0;
    let mut star_index = None;
    let mut star_value_index = 0;
    while value_index < value.len() {
        if let Some(candidate) = pattern.get(pattern_index) {
            if *candidate == '*' {
                star_index = Some(pattern_index);
                star_value_index = value_index;
                pattern_index += 1;
            } else if *candidate == '?' || candidate.eq_ignore_ascii_case(&value[value_index]) {
                value_index += 1;
                pattern_index += 1;
            } else {
                let Some(star) = star_index else {
                    return false;
                };
                star_value_index += 1;
                value_index = star_value_index;
                pattern_index = star + 1;
            }
        } else {
            let Some(star) = star_index else {
                return false;
            };
            star_value_index += 1;
            value_index = star_value_index;
            pattern_index = star + 1;
        }
    }
    pattern[pattern_index..].iter().all(|ch| *ch == '*')
}

/// minimatch's verdict, with Pi's `nocase` and its own default `dot: false`,
/// for a glob [`glob_is_supported`] accepts on a path
/// [`ModelRow::glob_plain`] calls plain: segment by segment, so `*` and `?`
/// stop at `/`, and a segment that starts with `.` only matches a literal `.`.
fn minimatch(path: &str, glob: &str) -> bool {
    let path: Vec<&str> = path.split('/').collect();
    let glob: Vec<&str> = glob.split('/').collect();
    path.len() == glob.len()
        && path.iter().zip(&glob).all(|(segment, pattern)| {
            !(segment.starts_with('.') && pattern.starts_with(['*', '?']))
                && glob_matches(segment, pattern)
        })
}

/// Whether minimatch could match a supported glob on a path that is not plain
/// — never `false` where minimatch matches. `?` stands for any run (minimatch
/// counts UTF-16 units), `*` crosses `/`, and the path is lowercased (as
/// minimatch's own shortcuts do) with runs of `/` folded into one and a final
/// `/` optional, as minimatch reads a path; a `\` is tried both as itself and
/// as the separator it is on Windows.
fn minimatch_may_match(path: &str, glob: &str) -> bool {
    let glob = glob.replace('?', "*");
    let lower = path.to_lowercase();
    [false, true].into_iter().any(|backslash_separates| {
        let mut folded = String::with_capacity(lower.len());
        for ch in lower.chars() {
            let ch = if backslash_separates && ch == '\\' {
                '/'
            } else {
                ch
            };
            if !(ch == '/' && folded.ends_with('/')) {
                folded.push(ch);
            }
        }
        glob_matches(&folded, &glob)
            || glob_matches(folded.strip_suffix('/').unwrap_or(&folded), &glob)
    })
}

/// One of Pi's models, as its scope patterns name it. Provider, id and name
/// are lowercased once, because every comparison Pi makes on them is
/// case-insensitive.
pub struct ModelRow {
    /// `provider/id`.
    value: String,
    provider: String,
    id: String,
    name: String,
    /// Whether minimatch reads the value (and so the id) the way
    /// [`minimatch`] does: ASCII (beyond it minimatch counts `?` in UTF-16
    /// units and folds case its own way), with no `\` (a separator on
    /// Windows), no empty segment (minimatch folds repeated slashes and lets a
    /// final `/` go) and no `.` or `..` segment (which no glob matches).
    glob_plain: bool,
}

impl ModelRow {
    pub fn new(provider: &str, id: &str, name: &str) -> Self {
        let value = format!("{provider}/{id}");
        let glob_plain = value.is_ascii()
            && !value.contains('\\')
            && !value
                .split('/')
                .any(|segment| matches!(segment, "" | "." | ".."));
        Self {
            provider: provider.to_lowercase(),
            id: id.to_lowercase(),
            name: name.to_lowercase(),
            glob_plain,
            value,
        }
    }

    fn fuzzy_matches(&self, text: &str) -> bool {
        self.id.contains(text) || self.name.contains(text)
    }
}

/// How one `enabledModels` entry resolves against the advertised rows, as far
/// as Codeg can tell without running Pi's own resolver.
#[derive(Debug, PartialEq, Eq)]
enum ScopeEntry {
    /// Indexes of the rows Pi can pick for the entry: never fewer than pi
    /// picks, at times more — a `provider/id` also takes another provider's
    /// model listed under that whole text as its id — and never any when pi
    /// picks none.
    Rows(Vec<usize>),
    /// No row Pi could pick: Pi skips such an entry too (a retired id, a typo).
    Dead,
    /// Pi decides this entry by a rule Codeg does not mirror — a fuzzy id/name
    /// match, glob syntax beyond ASCII `*` and `?`, or a row minimatch reads
    /// its own way — so its rows are unknown here.
    Unknown,
}

/// The provider `lower` (a lowercased reference) names and what follows it
/// (Pi's `splitProviderPrefix`). A provider's id may hold a `/` itself, so it
/// is the longest one listed that fits, not all before the first `/`.
fn split_provider<'a>(lower: &'a str, rows: &'a [ModelRow]) -> Option<(&'a str, &'a str)> {
    rows.iter()
        .filter_map(|row| {
            let provider = row.provider.trim();
            let (gap, rest) = lower.strip_prefix(provider)?.split_once('/')?;
            let rest = rest.trim();
            let fits = !provider.is_empty() && gap.trim().is_empty() && !rest.is_empty();
            fits.then_some((row.provider.as_str(), rest))
        })
        .max_by_key(|(provider, _)| provider.len())
}

/// Pi's exact reading of a model reference: `provider/id` (or that provider's
/// own literal id, like OpenRouter's `openrouter/free`) plus every model whose
/// bare id is the whole text. `lower` is the reference lowercased.
///
/// Also answers whether Pi would instead settle the named provider with a
/// fuzzy pick: when the text names a provider that lists neither, Pi picks the
/// provider's closest id/name match before it looks at any other provider.
fn exact_rows(lower: &str, rows: &[ModelRow]) -> (Vec<usize>, bool) {
    let mut exact = Vec::new();
    let mut named_fuzzily = false;
    if let Some((provider, rest)) = split_provider(lower, rows) {
        let provider_rows = || {
            rows.iter()
                .enumerate()
                .filter(|(_, row)| row.provider == provider)
        };
        exact.extend(
            provider_rows()
                .filter(|(_, row)| row.id == rest)
                .map(|(i, _)| i),
        );
        if exact.is_empty() {
            exact.extend(
                provider_rows()
                    .filter(|(_, row)| row.id == lower)
                    .map(|(i, _)| i),
            );
        }
        named_fuzzily = exact.is_empty() && provider_rows().any(|(_, row)| row.fuzzy_matches(rest));
    }
    for (index, row) in rows.iter().enumerate() {
        if row.id == lower && !exact.contains(&index) {
            exact.push(index);
        }
    }
    (exact, named_fuzzily)
}

/// Whether `glob` stays inside what [`minimatch`] reads exactly as
/// minimatch does: ASCII, with `*` and `?` its only magic. Left out are
/// character classes, brace sets, extglobs, escapes, negation, comments, and
/// minimatch's path rules — `**` spanning zero or more segments, repeated
/// slashes folding into one, `..` undoing the segment before it, and a leading
/// drive letter (`c:`), whose segment Windows minimatch takes literally.
fn glob_is_supported(glob: &str) -> bool {
    let drive = matches!(glob.as_bytes(), [letter, b':', ..] if letter.is_ascii_alphabetic());
    !drive
        && glob.is_ascii()
        && !glob.contains(['[', ']', '{', '}', '(', ')', '\\'])
        && !glob.starts_with(['!', '#'])
        && !glob.contains("**")
        && !glob.contains("//")
        && !glob
            .split('/')
            .any(|segment| segment == "." || segment == "..")
}

/// Classify one `enabledModels` entry the way Pi 1.x resolves a scope pattern
/// (`resolveModelScopeFromModels` in Pi's `core/model-resolver.js`, checked
/// against 1.3.0): a pattern with `*`, `?` or `[` is a glob after an optional
/// thinking suffix, anything else a model reference. Two corners of older pi
/// are left out: 0.81 settled a bare id that several providers list with one
/// fuzzy pick (1.x keeps them all, as this does), and read a glob that spells
/// a model id (`model[1m]`) only as a glob.
fn scope_entry(pattern: &str, rows: &[ModelRow]) -> ScopeEntry {
    if pattern.contains(['*', '?', '[']) {
        let glob = without_thinking_level(pattern);
        // Pi first takes a glob that is literally a model id (`model[1m]`).
        let (exact, _) = exact_rows(&glob.trim().to_lowercase(), rows);
        if !exact.is_empty() {
            return ScopeEntry::Rows(exact);
        }
        if !glob_is_supported(glob) {
            return ScopeEntry::Unknown;
        }
        // Pi matches the glob against `provider/id` and against the bare id.
        let mut matched = Vec::new();
        for (index, row) in rows.iter().enumerate() {
            if row.glob_plain {
                if minimatch(&row.value, glob) || minimatch(&row.id, glob) {
                    matched.push(index);
                }
            } else if minimatch_may_match(&row.value, glob) || minimatch_may_match(&row.id, glob) {
                return ScopeEntry::Unknown;
            }
        }
        return if matched.is_empty() {
            ScopeEntry::Dead
        } else {
            ScopeEntry::Rows(matched)
        };
    }
    let text = pattern.trim();
    if text.is_empty() {
        return ScopeEntry::Dead;
    }
    scope_reference(&text.to_lowercase(), rows)
}

/// Pi's reference rule, in Pi's order: an exact model, else a fuzzy id/name
/// match, else the same text without its last `:suffix` (a thinking level, or
/// — scope parsing being lenient — anything after the colon).
fn scope_reference(lower: &str, rows: &[ModelRow]) -> ScopeEntry {
    let (exact, named_fuzzily) = exact_rows(lower, rows);
    if named_fuzzily || (exact.is_empty() && rows.iter().any(|row| row.fuzzy_matches(lower))) {
        return ScopeEntry::Unknown;
    }
    if !exact.is_empty() {
        return ScopeEntry::Rows(exact);
    }
    match lower.rsplit_once(':') {
        Some((base, _)) => scope_reference(base, rows),
        None => ScopeEntry::Dead,
    }
}

/// The models (`provider/id`) the scope `patterns` covers, or `None` when the
/// list must stay whole.
///
/// Mirroring Pi's resolver has to fail safe, because a row dropped here is a
/// model the user can't pick in Codeg at all. So the result never leaves out
/// a model Pi's scope holds, and never scopes a list Pi leaves unscoped (Pi
/// runs unscoped when no entry resolves): an entry whose rows Codeg can't
/// know keeps the whole list, an entry Pi would skip is skipped, and an empty
/// result keeps the whole list.
pub fn models_in(patterns: &[String], rows: &[ModelRow]) -> Option<HashSet<String>> {
    let mut scope = HashSet::new();
    for pattern in patterns {
        match scope_entry(pattern, rows) {
            ScopeEntry::Rows(found) => {
                scope.extend(found.into_iter().map(|index| rows[index].value.clone()));
            }
            ScopeEntry::Dead => {}
            ScopeEntry::Unknown => return None,
        }
    }
    (!scope.is_empty()).then_some(scope)
}

#[cfg(test)]
mod tests {
    use super::*;
    use codeg_protocol::agent::{AgentInstanceId, CredentialBinding};
    use codeg_protocol::models::agent::AgentType;
    use std::collections::BTreeMap;

    /// Models as `provider/id` and name.
    const ROWS: &[(&str, &str)] = &[
        ("openai/gpt-5", "GPT-5"),
        ("openai/gpt-4o", "GPT-4o"),
        ("anthropic/claude-opus", "Claude Opus"),
        ("openrouter/openai/gpt-5", "OpenAI: GPT-5"),
        ("openrouter/openrouter/free", "Free Router"),
        ("custom/model[1m]", "Model 1M"),
        ("custom/Äther-1", "Äther 1"),
    ];

    /// The sorted models `patterns` scope `rows` to; `None` keeps the list
    /// whole.
    fn scope_of(patterns: &[&str], rows: &[(&str, &str)]) -> Option<Vec<String>> {
        let patterns: Vec<String> = patterns.iter().map(|pattern| pattern.to_string()).collect();
        let rows: Vec<ModelRow> = rows
            .iter()
            .map(|(value, name)| {
                let (provider, id) = value.split_once('/').expect("a provider");
                ModelRow::new(provider, id, name)
            })
            .collect();
        models_in(&patterns, &rows).map(|scope| {
            let mut models: Vec<String> = scope.into_iter().collect();
            models.sort();
            models
        })
    }

    fn launch(agent_dir: &Path) -> ResolvedLaunch {
        ResolvedLaunch {
            instance: AgentInstanceId::default_for(AgentType::Pi),
            program: PathBuf::from("pi"),
            args: Vec::new(),
            env_set: BTreeMap::new(),
            env_remove: Vec::new(),
            home: BTreeMap::from([(AGENT_DIR_VAR.to_owned(), agent_dir.to_path_buf())]),
            credential_binding: CredentialBinding::new("pi:fixture"),
            provider_binding: None,
        }
    }

    fn openai() -> Option<Vec<String>> {
        Some(vec!["openai/*".to_owned()])
    }

    #[test]
    fn enabled_models_are_the_agent_dirs() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let settings = dir.path().join(SETTINGS_FILE);
        let launch = launch(dir.path());
        let workspace = dir.path().join("workspace");
        assert_eq!(enabled_models(&launch, &workspace), None);
        for (written, read) in [
            (r#"{"enabledModels":[]}"#, None),
            ("invalid json", None),
            ("\u{feff}{\"enabledModels\":[\"openai/*\"]}", openai()),
            (
                r#"{"enabledModels":["openai/*"," anthropic/claude-opus:high ",42,"  "]}"#,
                Some(vec![
                    "openai/*".to_owned(),
                    "anthropic/claude-opus:high".to_owned(),
                ]),
            ),
        ] {
            fs::write(&settings, written).unwrap();
            assert_eq!(enabled_models(&launch, &workspace), read, "{written}");
        }
        // One Codeg can't locate leaves the list whole.
        let nowhere = ResolvedLaunch {
            home: BTreeMap::new(),
            ..launch
        };
        assert_eq!(enabled_models(&nowhere, &workspace), None);
    }

    #[test]
    fn the_agent_dir_is_the_one_the_process_gets() {
        let dir = tempfile::tempdir().expect("a temp dir");
        fs::create_dir(dir.path().join("agent")).unwrap();
        let settings = dir.path().join("agent").join(SETTINGS_FILE);
        fs::write(settings, r#"{"enabledModels":["openai/*"]}"#).unwrap();
        // A relative one is the workspace's; one an extension set is not the
        // launch's own.
        let mut launch = launch(&dir.path().join("elsewhere"));
        launch
            .env_set
            .insert(AGENT_DIR_VAR.to_owned(), "agent".to_owned());
        assert_eq!(enabled_models(&launch, dir.path()), openai());
    }

    #[test]
    fn skills_are_commands_unless_the_settings_say_no() {
        let agent_dir = tempfile::tempdir().expect("an agent dir");
        let workspace = tempfile::tempdir().expect("a workspace");
        let launch = launch(agent_dir.path());
        assert!(skill_commands(&launch, workspace.path()));
        let global = agent_dir.path().join(SETTINGS_FILE);
        fs::write(&global, r#"{"skills":{"enableSkillCommands":false}}"#).unwrap();
        assert!(!skill_commands(&launch, workspace.path()));
        // The workspace's own goes first.
        let project = workspace.path().join(".pi");
        fs::create_dir(&project).unwrap();
        fs::write(
            project.join(SETTINGS_FILE),
            r#"{"enableSkillCommands":true}"#,
        )
        .unwrap();
        assert!(skill_commands(&launch, workspace.path()));
    }

    #[test]
    fn a_project_that_sets_its_own_leaves_the_list_whole() {
        let agent_dir = tempfile::tempdir().expect("an agent dir");
        let settings = agent_dir.path().join(SETTINGS_FILE);
        fs::write(settings, r#"{"enabledModels":["openai/*"]}"#).unwrap();
        let launch = launch(agent_dir.path());
        let workspace = tempfile::tempdir().expect("a workspace");
        let project = workspace.path().join(".pi");
        fs::create_dir(&project).unwrap();

        // A trusted project's list replaces the agent dir's, and an empty one
        // unscopes Pi, so whether Pi trusts the project decides; Codeg can't.
        // A file Codeg can't parse might be one of those for Pi's parser.
        for own in [
            r#"{"enabledModels":["anthropic/*"]}"#,
            r#"{"enabledModels":[]}"#,
            "\u{feff}{\"enabledModels\":[\"anthropic/*\"]}",
            "not json",
        ] {
            fs::write(project.join(SETTINGS_FILE), own).unwrap();
            assert_eq!(enabled_models(&launch, workspace.path()), None, "{own}");
        }
        // A project file without the key, or JSON Pi loads nothing from,
        // leaves the agent dir's list in force.
        for other in [r#"{"theme":"dark"}"#, "[]", "null"] {
            fs::write(project.join(SETTINGS_FILE), other).unwrap();
            assert_eq!(enabled_models(&launch, workspace.path()), openai(), "{other}");
        }
    }

    #[test]
    fn enabled_models_match_exact_ids_bare_ids_and_wildcards() {
        let rows = &ROWS[..3];
        let cases: [(&str, &[&str]); 6] = [
            // Scope parsing is lenient: an unknown suffix still names the model.
            ("anthropic/claude-opus:high", &["anthropic/claude-opus"]),
            ("anthropic/claude-opus:turbo", &["anthropic/claude-opus"]),
            ("gpt-5", &["openai/gpt-5"]),
            ("OPENAI/GPT-?", &["openai/gpt-5"]),
            ("*gpt-5*", &["openai/gpt-5"]),
            ("openai/*:high", &["openai/gpt-4o", "openai/gpt-5"]),
        ];
        for (pattern, models) in cases {
            let scope = scope_of(&[pattern], rows).expect(pattern);
            assert_eq!(scope, models, "{pattern}");
        }
        assert_eq!(scope_of(&["does-not-exist"], rows), None);
    }

    #[test]
    fn enabled_models_keep_the_whole_list_for_entries_pi_settles_fuzzily() {
        // Pi resolves each second entry by a fuzzy id/name match, which Codeg
        // does not mirror: scoping by the first alone would hide the model Pi
        // enables for the second, with no other way to pick it in Codeg.
        for fuzzy in ["opus", "anthropic/opus", "Claude Opus", "opus:high", "gpt"] {
            assert_eq!(scope_of(&["openai/gpt-4o", fuzzy], ROWS), None, "{fuzzy}");
        }
    }

    #[test]
    fn enabled_models_skip_entries_no_model_answers() {
        // A retired id or a typo is skipped by Pi as well, so the rest still scope.
        assert_eq!(
            scope_of(
                &[
                    "openai/gpt-4o",
                    "anthropic/claude-sonnet-9",
                    "retired-model:high"
                ],
                ROWS
            ),
            Some(vec!["openai/gpt-4o".to_owned()])
        );
    }

    #[test]
    fn enabled_models_keep_the_whole_list_for_glob_syntax_beyond_star_and_question_mark() {
        for glob in [
            "anthropic/claude-[a-z]*",
            "openai/{gpt-5,gpt-4o}*",
            "!openai/*",
            "openai/@(gpt-5)*",
            // minimatch's path rules: each of these matches `openai/gpt-5`.
            "openai/**/gpt-*",
            "openai//gpt-*",
            "x/../openai/gpt-*",
        ] {
            assert_eq!(scope_of(&["openai/gpt-4o", glob], ROWS), None, "{glob}");
        }
        // Except a glob that is literally a model id, which Pi takes as that model.
        assert_eq!(
            scope_of(&["model[1m]"], ROWS),
            Some(vec!["custom/model[1m]".to_owned()])
        );
    }

    #[test]
    fn enabled_models_read_a_provider_id_the_way_pi_does() {
        // `provider/id` names that provider's model; another provider listing
        // the whole text as its own id comes along (Pi keeps only the named one).
        assert_eq!(
            scope_of(&["openai/gpt-5"], ROWS),
            Some(vec![
                "openai/gpt-5".to_owned(),
                "openrouter/openai/gpt-5".to_owned(),
            ])
        );
        // A provider's own literal id beats a fuzzy pick inside that provider.
        assert_eq!(
            scope_of(&["openrouter/free"], ROWS),
            Some(vec!["openrouter/openrouter/free".to_owned()])
        );
    }

    #[test]
    fn enabled_models_name_a_provider_with_a_slash() {
        let rows = [
            ModelRow::new("openai", "gpt-4o", "GPT-4o"),
            ModelRow::new("local", "tiny", "Tiny"),
            ModelRow::new("Local/Custom", "model-1", "Model 1"),
            ModelRow::new("Local/Custom", "model-2", "Model 2"),
        ];
        let scope = |second: &str| {
            let patterns = ["openai/gpt-4o", second].map(str::to_owned);
            models_in(&patterns, &rows)
        };
        let both = HashSet::from(["openai/gpt-4o", "Local/Custom/model-1"].map(str::to_owned));
        assert_eq!(scope("local/custom/model-1"), Some(both.clone()));
        assert_eq!(scope("local/custom/model-1:high"), Some(both));
        // Pi picks this one by a fuzzy match inside the longer provider.
        assert_eq!(scope("local/custom/model"), None);
    }

    #[test]
    fn enabled_models_match_globs_segment_by_segment_like_minimatch() {
        // A glob tries `provider/id` and the bare id; `*` stops at `/`.
        assert_eq!(
            scope_of(&["openai/*"], ROWS),
            Some(vec![
                "openai/gpt-4o".to_owned(),
                "openai/gpt-5".to_owned(),
                "openrouter/openai/gpt-5".to_owned(),
            ])
        );
        assert_eq!(
            scope_of(&["OpenRouter/*"], ROWS),
            Some(vec!["openrouter/openrouter/free".to_owned()])
        );
        // A glob Pi matches to nothing must not scope the list Pi leaves
        // whole: `*` crossing `/` would have kept only OpenRouter's GPT-5.
        assert_eq!(
            scope_of(
                &["*gpt-5*"],
                &[
                    ("openrouter/openai/gpt-5", "OpenAI: GPT-5"),
                    ("anthropic/claude-opus", "Claude Opus"),
                ]
            ),
            None
        );
    }

    #[test]
    fn enabled_models_keep_the_whole_list_for_globs_past_ascii() {
        // minimatch folds case the JavaScript way (σ ~ ς) and counts `?` in
        // UTF-16 units (an emoji is two): neither is mirrored, so both keep
        // the whole list instead of hiding the second row.
        let rows = |second| [("openai/gpt-5", "GPT-5"), second];
        assert_eq!(
            scope_of(
                &["openai/gpt-5", "custom/σ*"],
                &rows(("custom/ς-model", "ς model"))
            ),
            None
        );
        assert_eq!(
            scope_of(
                &["openai/gpt-5", "custom/??"],
                &rows(("custom/😀", "a smile"))
            ),
            None
        );
        // minimatch lets a path's final `/` go: Pi keeps `custom/trail/` here.
        assert_eq!(
            scope_of(
                &["openai/gpt-5", "custom/*l"],
                &rows(("custom/trail/", "Trail"))
            ),
            None
        );
        // No glob matches a `.` segment, and Windows minimatch takes a leading
        // drive letter literally: Pi leaves both lists unscoped.
        assert_eq!(scope_of(&[".*"], &rows(("custom/.", "Dot"))), None);
        assert_eq!(scope_of(&["c:*"], &rows(("custom/c:x", "C"))), None);
        // A row past ASCII no glob could reach leaves the rest to scope.
        assert_eq!(
            scope_of(&["openai/*"], &rows(("custom/Äther-1", "Äther 1"))),
            Some(vec!["openai/gpt-5".to_owned()])
        );
    }
}
