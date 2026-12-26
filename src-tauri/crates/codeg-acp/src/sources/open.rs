//! How many sessions are open on each source, so that several opened at once
//! are spread over the sources that have as much left. Drafts count: they
//! hold a session before their first message.

use std::collections::HashMap;
use std::sync::{LazyLock, Mutex, MutexGuard, PoisonError};

use codeg_protocol::agent::AgentInstanceId;

static OPEN: LazyLock<Mutex<HashMap<AgentInstanceId, usize>>> = LazyLock::new(Mutex::default);

/// A session open on a source; a connection holds it as long as its session
/// runs there.
#[derive(Debug)]
pub struct OpenSession(AgentInstanceId);

impl OpenSession {
    pub fn on(id: &AgentInstanceId) -> Self {
        *lock().entry(id.clone()).or_default() += 1;
        Self(id.clone())
    }
}

impl OpenSession {
    /// Not counted while the result is held: a source is picked for this very
    /// session, and what it holds already says nothing against its own.
    pub fn set_aside(&self) -> SetAside<'_> {
        take_one_off(&self.0);
        SetAside(self)
    }
}

/// See [`OpenSession::set_aside`].
#[derive(Debug)]
pub struct SetAside<'a>(&'a OpenSession);

impl Drop for SetAside<'_> {
    fn drop(&mut self) {
        *lock().entry(self.0 .0.clone()).or_default() += 1;
    }
}

impl Drop for OpenSession {
    fn drop(&mut self) {
        take_one_off(&self.0);
    }
}

fn take_one_off(id: &AgentInstanceId) {
    let mut open = lock();
    if let Some(count) = open.get_mut(id) {
        *count -= 1;
        if *count == 0 {
            open.remove(id);
        }
    }
}

/// The sessions open on `id` now.
pub fn count(id: &AgentInstanceId) -> usize {
    lock().get(id).copied().unwrap_or_default()
}

fn lock() -> MutexGuard<'static, HashMap<AgentInstanceId, usize>> {
    OPEN.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sessions_count_while_they_are_open() {
        // An id of this test's own: the count is the process's.
        let id: AgentInstanceId = "codex@open-session-count".parse().unwrap();
        assert_eq!(count(&id), 0);
        let one = OpenSession::on(&id);
        let two = OpenSession::on(&id);
        assert_eq!(count(&id), 2);
        let aside = two.set_aside();
        assert_eq!(count(&id), 1);
        drop(aside);
        assert_eq!(count(&id), 2);
        drop(one);
        assert_eq!(count(&id), 1);
        drop(two);
        assert_eq!(count(&id), 0);
    }
}
