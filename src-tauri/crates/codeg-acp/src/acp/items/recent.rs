//! Finished work, by the agent's id for it.

use std::collections::{HashMap, VecDeque};

/// How many entries a [`Recent`] keeps. What comes in late about anything
/// older is not recognised any more.
pub(super) const KEPT: usize = 256;

/// The latest [`KEPT`] entries put in, by id.
pub(super) struct Recent<T> {
    by_id: HashMap<String, T>,
    /// Oldest first.
    order: VecDeque<String>,
    forgot: bool,
}

impl<T> Recent<T> {
    pub fn new() -> Self {
        Self {
            by_id: HashMap::new(),
            order: VecDeque::new(),
            forgot: false,
        }
    }

    /// Whether an entry was let go for the cap: an id that is not here may
    /// have been.
    pub fn forgot(&self) -> bool {
        self.forgot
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
                self.forgot = true;
            }
        }
    }

    pub fn remove(&mut self, id: &str) -> Option<T> {
        let entry = self.by_id.remove(id)?;
        self.order.retain(|kept| kept != id);
        Some(entry)
    }
}
