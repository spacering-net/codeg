//! The built-in browser's wire types and grant rules: what an agent may read
//! of a page and on whose say-so ([`agent`]), the console, screenshot and
//! eval requests and answers, and the tab state the frontend renders
//! ([`types`]). Everything that touches a webview is the app's `browser`.

pub mod agent;
pub mod capture;
pub mod console;
pub mod eval;
pub mod types;
