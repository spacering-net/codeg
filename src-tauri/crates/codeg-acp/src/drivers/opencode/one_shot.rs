//! opencode driver: `one_shot`. A text a model writes without a session.
//!
//! A session opened with [`OpenSession::one_shot`] is none of OpenCode's: its
//! prompt goes to `generate_text`, which has no tools, asks nobody anything and
//! keeps nothing. Its answer is the turn's one message.
//!
//! OpenCode answers it for the folder of its global configuration, so the model
//! can't be one that only a project's configuration has. A server that has just
//! started may say that it has no model, or not that one, though it has: both
//! are asked again for a few seconds before they are believed. It can't be
//! stopped: what is stopped is waiting for it.
//!
//! [`OpenSession::one_shot`]: crate::driver::OpenSession::one_shot

use super::client::{ApiResult, OpenCodeApi};
use super::types::ModelRef;
use crate::driver::OneShot;

/// What `model`, or the default one, answers to `prompt`.
pub async fn write(
    api: &dyn OpenCodeApi,
    one_shot: &OneShot,
    prompt: &str,
    model: Option<&ModelRef>,
) -> ApiResult<String> {
    // The call takes one text: the system prompt goes ahead of the other.
    let text = format!("{}\n\n{prompt}", one_shot.system_prompt);
    api.generate_text(&text, model).await
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::drivers::opencode::scripted::ScriptedApi;

    #[tokio::test]
    async fn the_model_reads_the_system_prompt_first() {
        let api = ScriptedApi::new();
        api.answer("generate_text", json!("A title"));
        let one_shot = OneShot {
            system_prompt: "Write a title.".to_owned(),
            title: "Title".to_owned(),
        };
        let model = ModelRef::parse("p/m");
        let text = write(&api, &one_shot, "hello", model.as_ref()).await;
        assert_eq!(text.as_deref(), Ok("A title"));
        assert_eq!(
            api.calls_of("generate_text"),
            [json!({
                "prompt": "Write a title.\n\nhello",
                "model": { "providerID": "p", "id": "m" },
            })]
        );
    }
}
