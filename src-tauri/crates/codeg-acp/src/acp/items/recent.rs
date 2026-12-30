//! Finished work, by the agent's id for it.

use std::collections::{HashMap, HashSet, VecDeque};

/// How many entries a [`Recent`] keeps. Of anything older it knows only that it
/// was there.
pub(super) const KEPT: usize = 256;

/// The latest [`KEPT`] entries put in, by id.
pub(super) struct Recent<T> {
    by_id: HashMap<String, T>,
    /// Oldest first.
    order: VecDeque<String>,
    /// The ids of those let go for the cap.
    let_go: HashSet<String>,
}

impl<T> Recent<T> {
    pub fn new() -> Self {
        Self {
            by_id: HashMap::new(),
            order: VecDeque::new(),
            let_go: HashSet::new(),
        }
    }

    /// Whether an entry was let go for the cap: an id that is not here may
    /// have been.
    pub fn forgot(&self) -> bool {
        !self.let_go.is_empty()
    }

    /// Whether `id`'s entry was.
    pub fn let_go(&self, id: &str) -> bool {
        self.let_go.contains(id)
    }

    #[cfg(test)]
    pub fn len(&self) -> usize {
        self.by_id.len()
    }

    pub fn contains(&self, id: &str) -> bool {
        self.by_id.contains_key(id)
    }

    pub fn get(&self, id: &str) -> Option<&T> {
        self.by_id.get(id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut T> {
        self.by_id.get_mut(id)
    }

    /// Put `entry` in as the newest, in place of the id's earlier one.
    pub fn insert(&mut self, id: String, entry: T) {
        if self.by_id.insert(id.clone(), entry).is_some() {
            self.order.retain(|kept| *kept != id);
        }
        self.order.push_back(id);
        if self.order.len() > KEPT {
            if let Some(oldest) = self.order.pop_front() {
                self.by_id.remove(&oldest);
                self.let_go.insert(oldest);
            }
        }
    }

    pub fn remove(&mut self, id: &str) -> Option<T> {
        let entry = self.by_id.remove(id)?;
        self.order.retain(|kept| kept != id);
        Some(entry)
    }
}
