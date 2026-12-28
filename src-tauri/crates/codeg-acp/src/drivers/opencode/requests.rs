//! opencode driver: `requests`. What OpenCode asks the user.
//!
//! - `permission.asked` is an approval of the tool call its `source` names.
//!   "Always" is offered only when there is something it would save, with the
//!   patterns as its description. A rejection with the user's note is for the
//!   agent to read, and it goes on; one without ends the execution.
//! - `form.created` with `metadata.kind = "question"` is a question. Any other
//!   form is a form, or a link to open (`external`). One of an MCP server
//!   belongs to no session ([`GLOBAL_SESSION`]), and to this connection: the
//!   server is its alone.
//! - A field whose `when` doesn't hold is neither shown nor answered. The
//!   contract has no such condition, so a form with them may take several
//!   requests in a row: the answer to one opens the next.
//! - A request that is answered elsewhere, or whose call is stopped, is
//!   withdrawn. No event says that a stopped call's permission is: the end of
//!   its session's execution does.
//!
//! A request's id is OpenCode's, `per_…` or `frm_…`: the same after a
//! reconnect, so the broker knows one it holds. The next part of a form, and a
//! form that is asked again because it didn't take the answer, have ids of their
//! own: the broker still holds the request whose answer is being delivered.
//!
//! [`GLOBAL_SESSION`]: super::types::GLOBAL_SESSION

use codeg_protocol::agent::{CancelCause, ItemId, RequestAnswer, RequestId, TurnId};

use super::client::{ApiError, ApiResult, OpenCodeApi};
use super::items::Out;
use super::types::{FormAnswer, FormInfo, LocationRef, PermissionReply, PermissionRequest};
use crate::driver::DriverError;

/// An answer on its way to OpenCode.
#[derive(Debug, Clone, PartialEq)]
pub enum Reply {
    Permission {
        /// The session that asked, which may be a sub-agent's.
        session: String,
        request: String,
        reply: PermissionReply,
        message: Option<String>,
    },
    Form {
        at: LocationRef,
        session: String,
        form: String,
        answer: FormAnswer,
    },
    CancelForm {
        at: LocationRef,
        session: String,
        form: String,
        message: Option<String>,
    },
}

impl Reply {
    pub async fn send(&self, api: &dyn OpenCodeApi) -> ApiResult<()> {
        match self {
            Self::Permission {
                session,
                request,
                reply,
                message,
            } => {
                api.reply_permission(session, request, *reply, message.as_deref())
                    .await
            }
            Self::Form {
                at,
                session,
                form,
                answer,
            } => api.reply_form(at, session, form, answer).await,
            Self::CancelForm {
                at,
                session,
                form,
                message,
            } => api.cancel_form(at, session, form, message.as_deref()).await,
        }
    }
}

/// Where in the conversation a request belongs.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct RequestCx {
    pub turn_id: Option<TurnId>,
    /// The tool call that asks.
    pub item_id: Option<ItemId>,
}

/// The requests that wait for an answer.
#[derive(Debug, Default)]
pub struct Requests {
    permissions: Vec<PermissionRequest>,
    forms: Vec<(LocationRef, FormInfo)>,
}

impl Requests {
    /// OpenCode asks for a permission: nothing for one that waits already.
    pub fn permission(&mut self, _asked: &PermissionRequest, _cx: &RequestCx) -> Vec<Out> {
        Vec::new()
    }

    /// OpenCode asks a question, or for a form, in the folder `at`.
    pub fn form(&mut self, _at: &LocationRef, _form: &FormInfo, _cx: &RequestCx) -> Vec<Out> {
        Vec::new()
    }

    /// OpenCode has its answer to `id`: withdrawn, when it isn't Codeg's.
    pub fn settled(&mut self, _id: &str) -> Vec<Out> {
        Vec::new()
    }

    /// The user's answer: the reply to send, or the next part of a form. An
    /// answer that doesn't fit leaves the request open.
    pub fn answer(
        &mut self,
        id: &RequestId,
        _answer: &RequestAnswer,
    ) -> Result<Vec<Out>, DriverError> {
        Err(DriverError::UnknownRequest(id.clone()))
    }

    /// The reply to `id` failed with `error`: asked again when it still waits.
    pub fn undelivered(&mut self, _id: &RequestId, _error: &ApiError) -> Vec<Out> {
        Vec::new()
    }

    /// None of them can be answered any more.
    pub fn withdraw_all(&mut self, _cause: CancelCause) -> Vec<Out> {
        self.permissions.clear();
        self.forms.clear();
        Vec::new()
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use serde_json::json;

    use super::*;
    use crate::drivers::opencode::scripted::ScriptedApi;

    #[tokio::test]
    async fn a_reply_goes_to_the_session_that_asked() {
        let api = ScriptedApi::new();
        let at = LocationRef::new("/project");
        let replies = [
            Reply::Permission {
                session: "ses_child".to_owned(),
                request: "per_1".to_owned(),
                reply: PermissionReply::Reject,
                message: Some("Use rg".to_owned()),
            },
            Reply::Form {
                at: at.clone(),
                session: "global".to_owned(),
                form: "frm_1".to_owned(),
                answer: FormAnswer(BTreeMap::from([("x".to_owned(), json!(true))])),
            },
            Reply::CancelForm {
                at,
                session: "ses_a".to_owned(),
                form: "frm_2".to_owned(),
                message: None,
            },
        ];
        for reply in &replies {
            reply.send(&api).await.unwrap();
        }

        assert_eq!(api.names(), ["reply_permission", "reply_form", "cancel_form"]);
        assert_eq!(
            api.calls_of("reply_permission"),
            [json!({
                "session": "ses_child", "request": "per_1", "reply": "reject",
                "message": "Use rg",
            })]
        );
        assert_eq!(
            api.calls_of("reply_form"),
            [json!({
                "at": { "directory": "/project" }, "session": "global", "form": "frm_1",
                "answer": { "x": true },
            })]
        );
    }
}
