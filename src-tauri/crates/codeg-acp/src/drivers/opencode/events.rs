//! opencode driver: `events`. What reaches the session from its server, in one
//! order.
//!
//! `/api/event` is a live stream only: what happens while nobody reads it is
//! gone, and a reader that falls too far behind is cut off. OpenCode keeps no
//! event, only the messages they made. So the reader:
//!
//! - opens the stream before the first call about a session, and never waits
//!   for anything while it reads;
//! - reads on after a frame it can't read, or whose type is new;
//! - takes 45 s without a frame for a broken stream: OpenCode sends a heartbeat
//!   every 15 s;
//! - after a break subscribes again first, then reads how things
//!   [stand](Standing), with the messages of every session it follows that has
//!   gone on meanwhile ([`last_seq`] is past the last [`Durable::seq`] seen of
//!   it), and passes that on before what the new stream has sent by then.
//!
//! The session's actor gets all of it as [`Inbound`], through a channel
//! without a limit.
//!
//! [`last_seq`]: OpenCodeApi::last_seq
//! [`Durable::seq`]: super::types::Durable::seq

use super::client::{ApiResult, OpenCodeApi};
use super::server::ExitReport;
use super::types::{
    Event, FormInfo, InboxInfo, JobInfo, LocationRef, PermissionRequest, SessionMessage,
};

/// What the actor is told, in order.
#[derive(Debug)]
pub enum Inbound {
    Event(Box<Event>),
    /// The stream broke and is being opened again: until [`Self::CaughtUp`],
    /// events may be missing.
    Lost {
        /// For the log.
        reason: String,
    },
    /// The stream runs again. The missed events don't come any more: this is
    /// what they led to. The first ones after it may be in it already.
    CaughtUp(Box<Standing>),
    /// The process is gone: the last there is.
    Exited(ExitReport),
}

/// How things stand in the server, for what no event says again: read as a
/// session opens and after the stream broke.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Standing {
    /// The sessions it runs now. One that isn't among them is idle, though its
    /// execution's end was never seen.
    pub running: Vec<String>,
    /// What was sent to the session and isn't delivered yet.
    pub inbox: Vec<InboxInfo>,
    /// The requests that wait for an answer. One that Codeg shows and isn't
    /// here was answered elsewhere, or withdrawn.
    pub permissions: Vec<PermissionRequest>,
    pub forms: Vec<PlacedForm>,
    /// The background jobs of the session and its sub-agents that run, or
    /// ended without the agent having read it. `None` when the list couldn't be
    /// read, which says nothing of any job: only one that is missing from a
    /// list that was read is over.
    pub jobs: Option<Vec<JobInfo>>,
    /// After a break, by session: its messages from the one the last event seen
    /// was about, oldest first. They take the place of the events that were
    /// missed. A text that is still being written is empty in them: its `ended`
    /// event has all of it.
    pub messages: Vec<(String, Vec<SessionMessage>)>,
}

/// A form with the folder it waits in, which its answer needs.
#[derive(Debug, Clone, PartialEq)]
pub struct PlacedForm {
    pub at: LocationRef,
    pub form: FormInfo,
}

/// How things stand for `session`, without the messages. `places` are the
/// folders its requests may wait in: its own, and those its sub-agents work in.
pub async fn standing(
    api: &dyn OpenCodeApi,
    session: &str,
    places: &[LocationRef],
) -> ApiResult<Standing> {
    let mut standing = Standing {
        running: api.active_sessions().await?,
        inbox: api.inbox(session).await?,
        // Experimental: without it the driver knows of the jobs that events
        // tell of.
        jobs: api.jobs(session).await.ok(),
        ..Standing::default()
    };
    for at in places {
        standing.permissions.extend(api.permissions(at).await?);
        let forms = api.forms(at).await?;
        standing.forms.extend(forms.into_iter().map(|form| PlacedForm {
            at: at.clone(),
            form,
        }));
    }
    Ok(standing)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;
    use crate::drivers::opencode::client::ApiError;
    use crate::drivers::opencode::scripted::ScriptedApi;

    #[tokio::test]
    async fn how_things_stand_is_read_from_every_folder_and_without_the_jobs_if_need_be() {
        let api = ScriptedApi::new();
        api.answer("active_sessions", json!(["ses_a"]));
        let next = json!({
            "id": "msg_0006", "sessionID": "ses_a", "type": "user", "delivery": "steer",
            "payload": { "text": "next" },
        });
        api.answer("inbox", json!([next]));
        api.fail("jobs", ApiError::refused(404, ""));
        let asked = |id: &str| json!([{ "id": id, "sessionID": "ses_a", "action": "bash" }]);
        api.answer("permissions", asked("per_1"));
        api.answer("permissions", asked("per_2"));
        api.answer("forms", json!([]));
        api.answer(
            "forms",
            json!([{ "id": "frm_1", "sessionID": "global", "title": "Ask", "fields": [] }]),
        );

        let places = [LocationRef::new("/project"), LocationRef::new("/other")];
        let standing = standing(&api, "ses_a", &places).await.unwrap();

        assert_eq!(standing.running, ["ses_a"]);
        assert_eq!(standing.inbox[0].item.text(), Some("next"));
        assert_eq!(standing.jobs, None, "nothing is known of the jobs");
        let asked: Vec<&str> = standing.permissions.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(asked, ["per_1", "per_2"]);
        assert_eq!(standing.forms.len(), 1);
        assert_eq!(standing.forms[0].at, places[1]);
    }

    #[tokio::test]
    async fn no_jobs_is_something_else_than_no_list_of_them() {
        let api = ScriptedApi::new();
        assert_eq!(standing(&api, "ses_a", &[]).await.unwrap().jobs, Some(Vec::new()));

        let job = json!({
            "kind": "shell", "id": "sh_1", "sessionID": "ses_a", "status": "running",
            "time": { "started": 0 }, "shellID": "sh_1", "command": "sleep 60",
        });
        api.answer("jobs", json!([job]));
        let jobs = standing(&api, "ses_a", &[]).await.unwrap().jobs.unwrap();
        assert_eq!(jobs[0].id, "sh_1");
    }
}
