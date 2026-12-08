//! The models every Codeg program shares: which agent backs a conversation
//! ([`agent`]), and the few values of the app's other models that cross the
//! codeg-mcp companion socket. The app's `models` module re-exports each at
//! its own path.

pub mod agent;
pub mod assistant;
pub mod automation;
pub mod personal_agent_bots;

pub use agent::AgentType;
pub use assistant::AssistantRunSnapshot;
pub use automation::AutomationAction;
