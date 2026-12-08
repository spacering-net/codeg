//! Some migrations keep frozen copies of app code they once called
//! (`codeg_db_schema::db::migration::frozen`): the schema crate cannot reach
//! the app. Until the live code is changed on purpose, the two must agree.

use codeg_db_schema::db::migration::frozen;

use crate::models::model_provider::legacy;
use crate::models::personal_agent_bots::BotAvatar;

fn json<T: serde::Serialize>(value: &T) -> String {
    serde_json::to_string(value).expect("serialize")
}

/// The face an assistant converted by `m20261125_000001_personal_agent`
/// gets is the one `BotAvatar::default_for` picks.
#[test]
fn the_frozen_default_face_is_the_live_one() {
    let uids = ["", "a", "0f3a9c", "codeg"]
        .into_iter()
        .map(str::to_string)
        .chain((0..2000u32).map(|i| format!("{i:x}")))
        .chain((0..200).map(|_| uuid::Uuid::new_v4().simple().to_string()));
    for uid in uids {
        assert_eq!(
            frozen::default_avatar_json(&uid).expect("frozen face"),
            json(&BotAvatar::default_for(&uid)),
            "{uid:?}"
        );
    }
}

/// `m20261130_000001_model_provider_protocols` reads a legacy provider row as
/// config sync still reads one from an old snapshot.
#[test]
fn the_frozen_legacy_provider_reading_is_the_live_one() {
    for (agent_type, list) in [
        ("claude_code", None),
        ("  gemini ", Some(r#"["codex"]"#)),
        ("", Some(r#"["codex","gemini"]"#)),
        ("", Some("[]")),
        ("", Some("not json")),
        ("", None),
        ("cline", None),
    ] {
        assert_eq!(
            frozen::legacy::agent_type(agent_type, list),
            legacy::agent_type(agent_type, list),
            "{agent_type:?} {list:?}"
        );
    }

    let agents = ["claude_code", "codex", "gemini", "cline", ""];
    for agent in agents {
        assert_eq!(
            frozen::legacy::protocol(agent),
            legacy::protocol(agent).map(|p| p.as_str()),
            "{agent:?}"
        );
        for url in [" https://gw/anthropic ", "https://gw/v1", "  ", ""] {
            assert_eq!(
                json(&frozen::legacy::endpoints(agent, url)),
                json(&legacy::endpoints(agent, url)),
                "{agent:?} {url:?}"
            );
        }
    }

    let models = [
        r#"{"main":"glm-5.2","haiku":"glm-5.2-air","opus":"glm-5.2","pickerModels":["kimi-k3"]}"#,
        r#"{"main":1,"reasoning":" r ","fable":"","customOption":"c","pickerModels":["a",2,"a"]}"#,
        r#"{"customs":[{"slug":"gw/opus","base":"gpt-5.4"}],"catalog":{"selected":["glm-5.2"]},"default":"gw/opus"}"#,
        r#"{"customs":[{"slug":"x"}],"catalog":{"selected":["b"," a ","b",""]},"default":"d"}"#,
        r#"{"customs":[{"slug":"s","base":"b","displayName":"S","contextWindow":200000,"overrides":{"k":1}}],"excludedOfficials":["o"]}"#,
        r#"{"customs":[{"slug":"s","base":"s","contextWindow":-1}],"catalog":"nope","default":"d"}"#,
        r#"{"customs":[{"slug":"s","base":"s","overrides":[]}],"default":"d"}"#,
        r#"{"excludedOfficials":5,"default":"d"}"#,
        r#"{"catalog":{"url":"https://x","format":"weird","selected":"no"},"default":" d "}"#,
        r#"{"models":[{"slug":" m1 ","base":"b"},{"slug":""},"x",{"slug":"m2"}],"default":"m1"}"#,
        r#"{"models":"no","default":"m1"}"#,
        r#"{"other":1}"#,
        r#""gpt-5.5""#,
        r#"" ""#,
        "gpt-5.5",
        " gemini-3-pro ",
        "not json",
        "[1,2]",
        "42",
        "null",
        "   ",
        "",
    ];
    for agent in agents {
        assert_eq!(
            json(&frozen::legacy::model_ids(agent, None)),
            json(&legacy::model_ids(agent, None)),
            "{agent:?}"
        );
        for model in models {
            assert_eq!(
                json(&frozen::legacy::model_ids(agent, Some(model))),
                json(&legacy::model_ids(agent, Some(model))),
                "{agent:?} {model:?}"
            );
        }
    }
}
