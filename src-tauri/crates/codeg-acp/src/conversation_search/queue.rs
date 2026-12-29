//! What is to be read next.

use std::collections::{HashMap, VecDeque};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Lane {
    Fresh,
    Backlog,
}

/// The conversations to read, each once. Those a turn just ended in go ahead
/// of all that are only due.
#[derive(Debug, Default)]
pub(super) struct Queue {
    fresh: VecDeque<i32>,
    backlog: VecDeque<i32>,
    /// Being read now, and where each came from.
    reading: HashMap<i32, Lane>,
}

impl Queue {
    /// A turn ended in it. One that is being read is read again after that.
    pub(super) fn add_fresh(&mut self, conversation_id: i32) {
        self.backlog.retain(|id| *id != conversation_id);
        if !self.fresh.contains(&conversation_id) {
            self.fresh.push_back(conversation_id);
        }
    }

    /// `due` is all there is to catch up on, in this order.
    pub(super) fn set_backlog(&mut self, due: Vec<i32>) {
        self.backlog = due
            .into_iter()
            .filter(|id| !self.fresh.contains(id) && !self.reading.contains_key(id))
            .collect();
    }

    /// The next to read; it is being read from here on. One a turn runs in is
    /// left out: the end of the turn brings it back.
    pub(super) fn next(&mut self, turn_runs_in: impl Fn(i32) -> bool) -> Option<i32> {
        self.fresh.retain(|id| !turn_runs_in(*id));
        self.backlog.retain(|id| !turn_runs_in(*id));
        let free = self
            .fresh
            .iter()
            .position(|id| !self.reading.contains_key(id));
        let (id, lane) = match free {
            Some(place) => (self.fresh.remove(place)?, Lane::Fresh),
            None => (self.backlog.pop_front()?, Lane::Backlog),
        };
        self.reading.insert(id, lane);
        Some(id)
    }

    /// It isn't being read any more. Whether it was one to catch up on.
    pub(super) fn done(&mut self, conversation_id: i32) -> bool {
        self.reading.remove(&conversation_id) == Some(Lane::Backlog)
    }

    /// Whatever was being read isn't any more.
    pub(super) fn forget_reading(&mut self) {
        self.reading.clear();
    }

    /// How many are being read.
    pub(super) fn reading(&self) -> usize {
        self.reading.len()
    }

    pub(super) fn is_empty(&self) -> bool {
        self.fresh.is_empty() && self.backlog.is_empty()
    }

    /// Something is left to catch up on, or being read of it.
    pub(super) fn is_catching_up(&self) -> bool {
        !self.backlog.is_empty() || self.reading.values().any(|lane| *lane == Lane::Backlog)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn no_turn(_: i32) -> bool {
        false
    }

    /// Reads all there is, one at a time.
    fn drain(queue: &mut Queue) -> Vec<i32> {
        std::iter::from_fn(|| {
            let id = queue.next(no_turn)?;
            queue.done(id);
            Some(id)
        })
        .collect()
    }

    #[test]
    fn a_turn_that_ended_goes_ahead_of_the_backlog() {
        let mut queue = Queue::default();
        queue.set_backlog(vec![9, 8, 7]);
        assert_eq!(queue.next(no_turn), Some(9));
        queue.add_fresh(3);
        queue.add_fresh(7);
        assert_eq!(drain(&mut queue), [3, 7, 8]);
    }

    #[test]
    fn a_conversation_is_in_the_queue_once() {
        let mut queue = Queue::default();
        queue.add_fresh(1);
        queue.add_fresh(2);
        queue.add_fresh(1);
        queue.set_backlog(vec![2, 5, 1]);
        // What is due is looked up anew each time.
        queue.set_backlog(vec![5, 2, 4, 1]);
        assert_eq!(drain(&mut queue), [1, 2, 5, 4]);
        assert!(queue.is_empty());
    }

    #[test]
    fn a_conversation_is_not_read_twice_at_once() {
        let mut queue = Queue::default();
        queue.set_backlog(vec![1, 2]);
        assert_eq!(queue.next(no_turn), Some(1));
        // Due still, being read.
        queue.set_backlog(vec![1, 2]);
        // And a turn ended in it meanwhile: again, once this read is done.
        queue.add_fresh(1);
        assert_eq!(queue.next(no_turn), Some(2));
        assert_eq!(queue.next(no_turn), None);
        assert_eq!(queue.reading(), 2);
        assert!(queue.done(1));
        assert_eq!(queue.next(no_turn), Some(1));
        assert!(!queue.done(1));
    }

    #[test]
    fn one_a_turn_runs_in_waits_for_its_end() {
        let mut queue = Queue::default();
        queue.add_fresh(1);
        queue.set_backlog(vec![2, 3]);
        assert_eq!(queue.next(|id| id != 3), Some(3));
        assert!(queue.is_empty());
        queue.add_fresh(1);
        assert_eq!(queue.next(no_turn), Some(1));
    }

    #[test]
    fn catching_up_ends_with_the_last_read_of_the_backlog() {
        let mut queue = Queue::default();
        queue.add_fresh(1);
        assert!(!queue.is_catching_up());
        queue.set_backlog(vec![2]);
        assert_eq!(queue.next(no_turn), Some(1));
        assert_eq!(queue.next(no_turn), Some(2));
        assert!(queue.is_catching_up());
        assert!(queue.done(2));
        assert!(!queue.is_catching_up());
    }
}
