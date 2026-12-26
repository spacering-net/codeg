//! Reading and saving [`VoiceSettings`].

use std::collections::HashMap;

use sea_orm::DatabaseConnection;

use super::types::{
    PolishSettings, VoiceError, VoiceErrorCode, VoiceSettings, VoiceTerm, MAX_TERMS,
    MAX_TERM_CHARS, MAX_TERM_HEARD,
};
use crate::db::service::{agent_instance_service, app_metadata_service};

/// `app_metadata` key.
pub const SETTINGS_KEY: &str = "voice_input";

/// The longest a model may be told to wait idle, short of keeping it: a day.
const MAX_IDLE_MINUTES: u32 = 24 * 60;
const MAX_CLOUD_MODEL_CHARS: usize = 200;
const MAX_INSTRUCTIONS_CHARS: usize = 2000;

/// The saved settings, else the defaults. Unreadable ones are logged and
/// taken for none.
#[codeg_macros::boxed_async]
pub async fn load(conn: &DatabaseConnection) -> VoiceSettings {
    let raw = match app_metadata_service::get_value(conn, SETTINGS_KEY).await {
        Ok(Some(raw)) => raw,
        Ok(None) => return VoiceSettings::default(),
        Err(e) => {
            tracing::warn!(target: "codeg_lib::voice::settings", "[voice] settings could not be read: {e}");
            return VoiceSettings::default();
        }
    };
    match serde_json::from_str(&raw) {
        Ok(settings) => tidy(settings),
        Err(e) => {
            tracing::warn!(target: "codeg_lib::voice::settings", "[voice] saved settings are damaged, using the defaults: {e}");
            VoiceSettings::default()
        }
    }
}

/// Tidy `settings` (trimmed, bounded, no duplicates) and save them.
#[codeg_macros::boxed_async]
pub async fn save(
    conn: &DatabaseConnection,
    settings: VoiceSettings,
) -> Result<VoiceSettings, VoiceError> {
    let mut settings = tidy(settings);
    if let Some(agent) = settings.polish.agent.as_mut() {
        agent_instance_service::let_go_if_removed(conn, &mut agent.agent_instance)
            .await
            .map_err(not_saved)?;
    }
    let raw = serde_json::to_string(&settings).map_err(not_saved)?;
    app_metadata_service::upsert_value(conn, SETTINGS_KEY, &raw)
        .await
        .map_err(not_saved)?;
    Ok(settings)
}

fn not_saved(e: impl std::fmt::Display) -> VoiceError {
    VoiceError::new(
        VoiceErrorCode::Internal,
        format!("The voice settings could not be saved: {e}"),
    )
}

fn tidy(mut settings: VoiceSettings) -> VoiceSettings {
    settings.local.model_id = settings
        .local
        .model_id
        .map(|id| id.trim().to_string())
        .filter(|id| !id.is_empty());
    settings.local.idle_minutes = settings.local.idle_minutes.min(MAX_IDLE_MINUTES);
    settings.cloud.model = tidy_text(&settings.cloud.model, MAX_CLOUD_MODEL_CHARS);
    settings.language = settings.language.as_deref().and_then(language_code);
    settings.terms = tidy_terms(settings.terms);
    settings.polish = tidy_polish(settings.polish);
    settings
}

/// `raw` as the engines name a language: lowercase ISO 639, `en` or `yue`. A
/// locale (`zh-CN`) is taken for its language; anything else is `None`.
pub(super) fn language_code(raw: &str) -> Option<String> {
    let language = raw.trim().split(['-', '_']).next()?.to_lowercase();
    let known =
        matches!(language.len(), 2 | 3) && language.chars().all(|c| c.is_ascii_lowercase());
    known.then_some(language)
}

/// `raw` on one line without needless spaces, at most `max` characters.
pub(super) fn tidy_text(raw: &str, max: usize) -> String {
    let line = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    let cut: String = line.chars().take(max).collect();
    cut.trim_end().to_string()
}

/// One entry per word, whatever its case: two spellings of one word cannot
/// both be the right one. The first spelling stays, with what either has been
/// heard as.
fn tidy_terms(terms: Vec<VoiceTerm>) -> Vec<VoiceTerm> {
    let mut kept: Vec<VoiceTerm> = Vec::new();
    let mut places: HashMap<String, usize> = HashMap::new();
    for term in terms {
        let word = tidy_text(&term.word, MAX_TERM_CHARS);
        if word.is_empty() {
            continue;
        }
        let key = word.to_lowercase();
        let place = match places.get(&key) {
            Some(&place) => place,
            None if kept.len() == MAX_TERMS => continue,
            None => {
                places.insert(key, kept.len());
                kept.push(VoiceTerm {
                    word,
                    heard: Vec::new(),
                });
                kept.len() - 1
            }
        };
        let known = &mut kept[place].heard;
        for heard in &term.heard {
            let heard = tidy_text(heard, MAX_TERM_CHARS);
            let repeated = known
                .iter()
                .any(|k| k.to_lowercase() == heard.to_lowercase());
            if !heard.is_empty() && !repeated && known.len() < MAX_TERM_HEARD {
                known.push(heard);
            }
        }
    }
    kept
}

/// Polishing is on only with an agent the user agreed to: words must not go
/// through one they were not asked about.
fn tidy_polish(mut polish: PolishSettings) -> PolishSettings {
    let instructions = polish.instructions.trim();
    polish.instructions = instructions.chars().take(MAX_INSTRUCTIONS_CHARS).collect();
    let agreed = polish.agent.as_ref().is_some_and(|agent| {
        polish.consented_agent.as_deref() == Some(agent.pick().to_string().as_str())
    });
    polish.enabled = polish.enabled && agreed;
    polish
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::test_helpers::fresh_in_memory_db;
    use crate::voice::types::VoiceEngineKind;

    fn term(word: &str, heard: &[&str]) -> VoiceTerm {
        VoiceTerm {
            word: word.into(),
            heard: heard.iter().map(|h| h.to_string()).collect(),
        }
    }

    fn polish(agent: &str, consented: Option<&str>) -> PolishSettings {
        serde_json::from_value(serde_json::json!({
            "enabled": true,
            "agent": { "agent_type": agent, "label_snapshot": { "agent": "An agent" } },
            "consentedAgent": consented,
        }))
        .unwrap()
    }

    #[tokio::test]
    async fn what_was_saved_reads_back_tidied() {
        let db = fresh_in_memory_db().await;
        assert_eq!(load(&db.conn).await, VoiceSettings::default());

        let mut settings = VoiceSettings {
            engine: Some(VoiceEngineKind::Local),
            language: Some("zh-CN".into()),
            ..VoiceSettings::default()
        };
        settings.local.model_id = Some("  ".into());
        settings.local.idle_minutes = u32::MAX;
        settings.cloud.model = " whisper-1\n".into();
        settings.polish.instructions = format!("  {}", "é".repeat(MAX_INSTRUCTIONS_CHARS + 1));
        let saved = save(&db.conn, settings).await.unwrap();
        assert_eq!(saved.language.as_deref(), Some("zh"));
        assert_eq!(saved.local.model_id, None);
        assert_eq!(saved.local.idle_minutes, MAX_IDLE_MINUTES);
        assert_eq!(saved.cloud.model, "whisper-1");
        assert_eq!(
            saved.polish.instructions.chars().count(),
            MAX_INSTRUCTIONS_CHARS
        );
        assert_eq!(load(&db.conn).await, saved);
    }

    #[tokio::test]
    async fn damaged_settings_read_as_the_defaults() {
        let db = fresh_in_memory_db().await;
        for damaged in ["", "not json", r#"{"engine":"abacus"}"#] {
            app_metadata_service::upsert_value(&db.conn, SETTINGS_KEY, damaged)
                .await
                .unwrap();
            assert_eq!(load(&db.conn).await, VoiceSettings::default());
        }
    }

    #[test]
    fn the_defaults_are_tidy() {
        assert_eq!(tidy(VoiceSettings::default()), VoiceSettings::default());
    }

    #[test]
    fn languages_are_codes() {
        for (raw, code) in [
            (" EN ", Some("en")),
            ("zh-TW", Some("zh")),
            ("pt_BR", Some("pt")),
            ("yue", Some("yue")),
            ("fil", Some("fil")),
            ("auto", None),
            ("", None),
            ("中文", None),
        ] {
            assert_eq!(language_code(raw).as_deref(), code, "{raw:?}");
        }
    }

    #[test]
    fn terms_are_trimmed_merged_and_bounded() {
        let tidied = tidy_terms(vec![
            term("  work\n tree ", &[" word  tree ", "", "Word Tree"]),
            term(" ", &["nothing"]),
            term("Work Tree", &["walk tree"]),
        ]);
        assert_eq!(tidied, [term("work tree", &["word tree", "walk tree"])]);

        let long = "长".repeat(MAX_TERM_CHARS + 5);
        let heard: Vec<String> = (0..MAX_TERM_HEARD + 3).map(|i| format!("h{i}")).collect();
        let mut many = vec![VoiceTerm { word: long, heard }];
        many.extend((0..MAX_TERMS + 5).map(|i| term(&format!("w{i}"), &[])));
        let tidied = tidy_terms(many);
        assert_eq!(tidied.len(), MAX_TERMS);
        assert_eq!(tidied[0].word.chars().count(), MAX_TERM_CHARS);
        assert_eq!(tidied[0].heard.len(), MAX_TERM_HEARD);
    }

    #[test]
    fn polishing_needs_the_agent_that_was_agreed_to() {
        assert!(tidy_polish(polish("codex", Some("codex"))).enabled);
        for consented in [None, Some("claude_code")] {
            let tidied = tidy_polish(polish("codex", consented));
            assert!(!tidied.enabled);
            // Going back to an agent agreed to before asks for nothing.
            assert_eq!(tidied.consented_agent.as_deref(), consented);
        }
        assert!(!tidy_polish(polish("no_such_agent", Some("no_such_agent"))).enabled);
    }

    #[test]
    fn a_yes_is_for_one_source_of_the_agent_or_by_the_rules() {
        let on_source = |source: &str, consented: &str| {
            let mut settings = polish("codex", Some(consented));
            let agent = settings.agent.as_mut().expect("an agent");
            agent.agent_instance = Some(source.parse().expect("a source"));
            tidy_polish(settings).enabled
        };
        assert!(on_source("codex@work", "codex@work"));
        assert!(on_source("codex", "codex@own"));
        for (source, consented) in [
            ("codex@work", "codex"),
            ("codex@work", "codex@own"),
            ("codex", "codex"),
        ] {
            assert!(!on_source(source, consented), "{source} {consented}");
        }
        assert!(!tidy_polish(polish("codex", Some("codex@work"))).enabled);
    }
}
