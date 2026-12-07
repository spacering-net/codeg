//! Computer use as it crosses process boundaries: the wire types shared with
//! the companion and the frontend ([`types`]), the grant rules ([`agent`]),
//! the keys an agent may press ([`keys`]), codeg's table of shared windows
//! ([`targets`]) and the frames between codeg and its helper ([`protocol`]).
//! The helper's own logic and codeg's side of it are elsewhere.

pub mod agent;
pub mod keys;
pub mod protocol;
pub mod targets;
pub mod types;
