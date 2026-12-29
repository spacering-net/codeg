//! The optional rewrite of a dictated text by one of the user's agents:
//! punctuation, numbers, spoken corrections.
//!
//! The agent answers on a hidden throwaway session ([`crate::acp::one_shot`]),
//! which takes most of a second to open. So it is opened ([`prepare`]) when
//! the recording stops, while the words are still being recognized, and gets
//! them ([`run`]) once they are there.
//!
//! Neither the words nor the agent's answer is logged or put in an error: a
//! refusal, for one, tends to quote them.

mod prompt;

use std::collections::HashMap;
use std::future::Future;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use serde::{Deserialize, Serialize};
use tokio::sync::oneshot;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use crate::acp::manager::ConnectionManager;
use crate::acp::one_shot::{self, OneShotAgent, OneShotError, OneShotSession};
use crate::db::service::folder_service;
use crate::db::AppDatabase;
use crate::models::AssistantAgentConfig;
use crate::voice::{PolishSettings, VoiceError, VoiceErrorCode};

/// How long a prepared session waits for its text.
const KEEP: Duration = Duration::from_secs(120);

/// How long [`run`] still waits for the agent to start. It had the whole
/// recognition for that already.
const START_WAIT: Duration = Duration::from_secs(5);

/// How long the agent gets from being sent the text. With [`START_WAIT`], the
/// words are in the composer after 15 seconds at worst.
const ANSWER_WAIT: Duration = Duration::from_secs(10);

/// Sessions at once, each a process of its own. One more lets the longest
/// waiting one go: a page that was closed never says so.
const MAX_SESSIONS: usize = 4;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PolishPrepared {
    pub polish_id: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PolishRequest {
    pub polish_id: String,
    pub text: String,
    /// What stands in the composer before and after, up to 500 characters
    /// each.
    #[serde(default)]
    pub before: String,
    #[serde(default)]
    pub after: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Polished {
    pub text: String,
}

/// Start the agent the settings name, on a source the project folder allows
/// that the text was dictated in (`folder_path`, `None` outside of one).
/// Returns at once with the id to polish under; that the agent does not start
/// is told by [`run`].
/// `PolishNotConfigured` when polishing is off, has no agent, or the user has
/// not agreed to this one.
#[codeg_macros::boxed_async]
pub async fn prepare(
    db: &AppDatabase,
    manager: &ConnectionManager,
    data_dir: &Path,
    folder_path: Option<&str>,
) -> Result<PolishPrepared, VoiceError> {
    let settings = crate::voice::settings::load(&db.conn).await;
    let agent = agreed_agent(&settings.polish)?.clone();
    let folder_id = match folder_path {
        Some(path) => folder_service::live_folder_id_by_path(&db.conn, path)
            .await
            .map_err(|e| failed(e.to_string()))?,
        None => None,
    };
    let agent = OneShotAgent {
        agent: agent.pick(),
        folder_id,
        mode_id: agent.agent_options.mode_id,
        config_values: agent.agent_options.config_values,
    };
    let rules = Rules {
        terms: settings.terms.into_iter().map(|t| t.word).collect(),
        instructions: settings.polish.instructions,
    };
    let db = AppDatabase {
        conn: db.conn.clone(),
    };
    let manager = manager.clone_ref();
    let data_dir = data_dir.to_path_buf();
    let polish_id = sessions().start(rules, move |cancel| async move {
        one_shot::open(&manager, &db, &data_dir, agent, &cancel).await
    })?;
    Ok(PolishPrepared { polish_id })
}

/// Polish a text on the prepared session, which is spent then.
#[codeg_macros::boxed_async]
pub async fn run(request: PolishRequest) -> Result<Polished, VoiceError> {
    sessions().run(request).await
}

/// Stop a run, or let a prepared session go. An unknown id is nothing to do.
pub fn cancel(polish_id: &str) {
    sessions().end(polish_id);
}

/// The agent to polish with, when the user turned polishing on and agreed to
/// their words going through this very agent, on this source or by the rules.
fn agreed_agent(polish: &PolishSettings) -> Result<&AssistantAgentConfig, VoiceError> {
    let not_configured =
        |message: &str| VoiceError::new(VoiceErrorCode::PolishNotConfigured, message);
    if !polish.enabled {
        return Err(not_configured("polishing is turned off"));
    }
    let Some(agent) = &polish.agent else {
        return Err(not_configured("no agent is chosen for polishing"));
    };
    if polish.consented_agent.as_deref() != Some(agent.pick().to_string().as_str()) {
        return Err(not_configured(
            "the user has not agreed to this agent for polishing",
        ));
    }
    Ok(agent)
}

/// What the settings add to the request, as they were when it was prepared.
struct Rules {
    terms: Vec<String>,
    instructions: String,
}

type Opened = Result<OneShotSession, OneShotError>;

/// A prepared session that has not been given its text.
struct Waiting {
    opened: oneshot::Receiver<Opened>,
    rules: Rules,
}

/// One id. It ends when its entry is dropped: a session it still holds, one
/// that is still starting, and its run.
struct Entry {
    cancel: CancellationToken,
    since: Instant,
    /// `None` once [`Sessions::run`] has it.
    waiting: Option<Waiting>,
}

impl Drop for Entry {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

fn sessions() -> &'static Sessions {
    static SESSIONS: OnceLock<Sessions> = OnceLock::new();
    SESSIONS.get_or_init(Sessions::default)
}

#[derive(Clone, Default)]
struct Sessions(Arc<Mutex<HashMap<String, Entry>>>);

impl Sessions {
    fn entries(&self) -> MutexGuard<'_, HashMap<String, Entry>> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Have `open` start an agent in the background, for at most [`KEEP`].
    fn start<F>(
        &self,
        rules: Rules,
        open: impl FnOnce(CancellationToken) -> F,
    ) -> Result<String, VoiceError>
    where
        F: Future<Output = Opened> + Send + 'static,
    {
        let id = uuid::Uuid::new_v4().to_string();
        let cancel = CancellationToken::new();
        let (tx, opened) = oneshot::channel();
        {
            let mut entries = self.entries();
            if entries.len() >= MAX_SESSIONS {
                let oldest = entries
                    .iter()
                    .filter(|(_, entry)| entry.waiting.is_some())
                    .min_by_key(|(_, entry)| entry.since)
                    .map(|(id, _)| id.clone());
                let Some(oldest) = oldest else {
                    return Err(failed("too many texts are being polished"));
                };
                entries.remove(&oldest);
            }
            entries.insert(
                id.clone(),
                Entry {
                    cancel: cancel.clone(),
                    since: Instant::now(),
                    waiting: Some(Waiting { opened, rules }),
                },
            );
        }

        let opening = open(cancel.clone());
        let sessions = self.clone();
        let expiring = id.clone();
        tokio::spawn(async move {
            // Never dropped midway: it takes down what it started by itself
            // when `cancel` says so (see `one_shot::open`).
            let open = async move {
                let opened = opening.await;
                if let Err(e @ (OneShotError::Unavailable(_) | OneShotError::Failed(_))) = &opened {
                    tracing::warn!(target: "codeg_lib::voice_polish", "[voice] the polishing agent did not start: {e}");
                }
                // No one to take it any more: dropped, which ends it.
                let _ = tx.send(opened);
            };
            let expire = async move {
                tokio::select! {
                    _ = cancel.cancelled() => {}
                    _ = tokio::time::sleep(KEEP) => sessions.expire(&expiring),
                }
            };
            tokio::join!(open, expire);
        });
        Ok(id)
    }

    /// Let a session go that was never given a text.
    fn expire(&self, id: &str) {
        let mut entries = self.entries();
        if entries.get(id).is_some_and(|entry| entry.waiting.is_some()) {
            entries.remove(id);
        }
    }

    fn end(&self, id: &str) {
        self.entries().remove(id);
    }

    fn take(&self, id: &str) -> Option<(CancellationToken, Waiting)> {
        let mut entries = self.entries();
        let entry = entries.get_mut(id)?;
        Some((entry.cancel.clone(), entry.waiting.take()?))
    }

    async fn run(&self, request: PolishRequest) -> Result<Polished, VoiceError> {
        let PolishRequest {
            polish_id,
            text,
            before,
            after,
        } = request;
        let Some((cancel, waiting)) = self.take(&polish_id) else {
            return Err(failed("no agent is prepared under this id"));
        };
        let _end = EndOnDrop {
            sessions: self,
            id: &polish_id,
        };
        if text.trim().is_empty() {
            return Ok(Polished { text });
        }
        let Waiting { opened, rules } = waiting;
        let nonce = uuid::Uuid::new_v4().simple().to_string();
        let nonce = &nonce[..12];
        let prompt = prompt::build(&prompt::PromptInput {
            text: &text,
            before: &before,
            after: &after,
            terms: &rules.terms,
            instructions: &rules.instructions,
            nonce,
        });
        let answer = tokio::select! {
            biased;
            _ = cancel.cancelled() => return Err(cancelled()),
            answer = ask(opened, prompt, &cancel) => answer?,
        };
        let polished = prompt::clean(&answer, nonce);
        if polished.is_empty() {
            return Err(failed("the agent's answer had no text in it"));
        }
        if prompt::too_long(&text, &polished) {
            return Err(failed(
                "the agent's answer was far longer than what was said",
            ));
        }
        Ok(Polished { text: polished })
    }
}

/// Send `prompt` to the session as soon as it is open, and wait for the
/// answer. The session has ended when this returns or is dropped.
async fn ask(
    opened: oneshot::Receiver<Opened>,
    prompt: String,
    cancel: &CancellationToken,
) -> Result<String, VoiceError> {
    let session = match tokio::time::timeout(START_WAIT, opened).await {
        Ok(Ok(Ok(session))) => session,
        Ok(Ok(Err(OneShotError::Cancelled))) => return Err(cancelled()),
        Ok(Ok(Err(e))) => return Err(failed(e.to_string())),
        Ok(Err(_)) => return Err(failed("the agent did not start")),
        Err(_) => return Err(timed_out("the agent did not start in time")),
    };
    match tokio::time::timeout(ANSWER_WAIT, session.prompt(prompt, cancel)).await {
        // The end of what was said would be missing from it.
        Ok(Ok(answer)) if answer.cut_short => Err(failed("the agent's answer was cut short")),
        Ok(Ok(answer)) => Ok(answer.text),
        Ok(Err(OneShotError::Cancelled)) => Err(cancelled()),
        // Without its message, which may be the agent's own words (see the
        // module docs).
        Ok(Err(_)) => Err(failed("the agent gave no answer")),
        Err(_) => Err(timed_out("the agent did not answer in time")),
    }
}

/// Ends a run's id however the run ends, dropped by its caller included.
struct EndOnDrop<'a> {
    sessions: &'a Sessions,
    id: &'a str,
}

impl Drop for EndOnDrop<'_> {
    fn drop(&mut self) {
        self.sessions.end(self.id);
    }
}

fn failed(message: impl Into<String>) -> VoiceError {
    VoiceError::new(VoiceErrorCode::PolishFailed, message)
}

fn timed_out(message: &str) -> VoiceError {
    VoiceError::new(VoiceErrorCode::TimedOut, message)
}

fn cancelled() -> VoiceError {
    VoiceError::new(VoiceErrorCode::Cancelled, "polishing was stopped")
}

#[cfg(test)]
mod tests;
