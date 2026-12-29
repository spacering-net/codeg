//! opencode driver: `one_shot`. A text a model writes without a session.
//!
//! A session opened with [`OpenSession::one_shot`] is none of OpenCode's: its
//! prompt goes to `generate_text`, which has no tools, asks nobody anything and
//! keeps nothing. Its answer is the turn's one message.
//!
//! OpenCode answers it for the folder of its global configuration, so the model
//! can't be one that only a project's configuration has. That folder's plugins
//! may still be loading, though those of the folder the model was chosen in are
//! there: until then it has no model, or not that one, and is asked again. It
//! can't be stopped: what is stopped is waiting for it.
//!
//! [`OpenSession::one_shot`]: crate::driver::OpenSession::one_shot

use std::time::Duration;

use tokio::time::Instant;

use super::client::{ApiError, ApiResult, ErrorTag, OpenCodeApi};
use super::types::ModelRef;
use super::PLUGINS_WAIT;
use crate::driver::OneShot;

/// How long a server isn't believed that it has no such model, which it offered a
/// moment ago, and the pause before it is asked again.
const STARTING: Duration = PLUGINS_WAIT;
const PAUSE: Duration = Duration::from_millis(200);

/// What `model`, or the default one, answers to `prompt`.
pub async fn write(
    api: &dyn OpenCodeApi,
    one_shot: &OneShot,
    prompt: &str,
    model: Option<&ModelRef>,
) -> ApiResult<String> {
    // The call takes one text: the system prompt goes ahead of the other.
    let text = format!("{}\n\n{prompt}", one_shot.system_prompt);
    let asked = Instant::now();
    loop {
        let answer = api.generate_text(&text, model).await;
        let has_none = matches!(
            answer.as_ref().err().and_then(ApiError::tag),
            Some(ErrorTag::ServiceUnavailable | ErrorTag::ModelNotFound)
        );
        if !has_none || asked.elapsed() >= STARTING {
            return answer;
        }
        tokio::time::sleep(PAUSE).await;
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::drivers::opencode::scripted::ScriptedApi;

    fn title() -> OneShot {
        OneShot {
            system_prompt: "Write a title.".to_owned(),
            title: "Title".to_owned(),
        }
    }

    #[tokio::test]
    async fn the_model_reads_the_system_prompt_first() {
        let api = ScriptedApi::new();
        api.answer("generate_text", json!("A title"));
        let model = ModelRef::parse("p/m");
        let text = write(&api, &title(), "hello", model.as_ref()).await;
        assert_eq!(text.as_deref(), Ok("A title"));
        assert_eq!(
            api.calls_of("generate_text"),
            [json!({
                "prompt": "Write a title.\n\nhello",
                "model": { "providerID": "p", "id": "m" },
            })]
        );
    }

    fn refusal(status: u16, tag: &str) -> ApiError {
        let body = json!({ "_tag": tag, "message": "No model" });
        ApiError::refused(status, &body.to_string())
    }

    #[tokio::test(start_paused = true)]
    async fn a_server_that_has_just_started_is_asked_again_for_its_models() {
        let api = ScriptedApi::new();
        api.fail("generate_text", refusal(503, "ServiceUnavailableError"));
        // Some 20 s, as a busy computer takes.
        for _ in 0..100 {
            api.fail("generate_text", refusal(404, "ModelNotFoundError"));
        }
        api.answer("generate_text", json!("A title"));
        let text = write(&api, &title(), "hello", None).await;
        assert_eq!(text.as_deref(), Ok("A title"));
        assert_eq!(api.names().len(), 102);
    }

    #[tokio::test(start_paused = true)]
    async fn a_model_that_stays_missing_is_believed_and_any_other_refusal_at_once() {
        let api = ScriptedApi::new();
        for _ in 0..1000 {
            api.fail("generate_text", refusal(404, "ModelNotFoundError"));
        }
        let begun = Instant::now();
        let missing = write(&api, &title(), "hello", None).await;
        assert_eq!(missing, Err(refusal(404, "ModelNotFoundError")));
        assert!(begun.elapsed() < STARTING * 2);

        let api = ScriptedApi::new();
        api.fail("generate_text", refusal(502, "ProviderRequestError"));
        let refused = write(&api, &title(), "hello", None).await;
        assert_eq!(refused, Err(refusal(502, "ProviderRequestError")));
        assert_eq!(api.names().len(), 1);
    }
}
