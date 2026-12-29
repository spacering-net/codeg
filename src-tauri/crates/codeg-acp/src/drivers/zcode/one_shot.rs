//! zcode driver: `one_shot`. A text a model writes without a session.
//!
//! A session opened with [`OpenSession::one_shot`] is at ZCode only for the models
//! it offers: nothing is said in it, and so ZCode never saves it. The prompt goes to
//! [`ZCodeApi::generate_text`], which has no tools, asks nobody anything and keeps
//! nothing. Its answer is the turn's one message, and a stop
//! [cancels](ZCodeApi::cancel_generate_text) it.
//!
//! [`OpenSession::one_shot`]: crate::driver::OpenSession::one_shot

use super::transport::{ApiResult, ZCodeApi};
use super::types::{GenerateText, ModelSelection, TextMessage};
use crate::driver::OneShot;

/// What ZCode's app calls the texts it has written like this. ZCode asks for as
/// little thinking as the model can do with and for 5,000 tokens at most, of those
/// only: with any other name it refuses a call that doesn't say both itself.
const QUERY_SOURCE: &str = "git_commit_message";

/// What `model` answers to `prompt`. `operation_id` is what it is cancelled by.
pub async fn write(
    api: &dyn ZCodeApi,
    one_shot: &OneShot,
    prompt: &str,
    model: &ModelSelection,
    operation_id: &str,
) -> ApiResult<String> {
    let message = |role: &'static str, content: &str| TextMessage {
        role,
        content: content.to_owned(),
    };
    let ask = GenerateText {
        selection: model.clone(),
        messages: vec![
            message("system", &one_shot.system_prompt),
            message("user", prompt),
        ],
        query_source: QUERY_SOURCE.to_owned(),
        operation_id: operation_id.to_owned(),
    };
    api.generate_text(&ask).await
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use serde_json::json;

    use super::*;
    use crate::drivers::zcode::options::model_of;
    use crate::drivers::zcode::scripted::ScriptedServer;

    #[tokio::test]
    async fn the_model_is_told_what_to_write_and_of_what() {
        let server = Arc::new(ScriptedServer::new());
        let lease = server.lease();
        server.answer("generate_text", json!("A title"));
        let title = OneShot {
            system_prompt: "Write a title.".to_owned(),
            title: "Title".to_owned(),
        };
        let model = model_of("p\\m").unwrap();
        let text = write(lease.api.as_ref(), &title, "hello", &model, "op_1").await;
        assert_eq!(text.as_deref(), Ok("A title"));
        assert_eq!(
            server.calls_of("generate_text"),
            [json!({
                "selection": { "providerId": "p", "modelId": "m" },
                "messages": [
                    { "role": "system", "content": "Write a title." },
                    { "role": "user", "content": "hello" },
                ],
                "querySource": "git_commit_message",
                "operationId": "op_1",
            })]
        );
    }
}
