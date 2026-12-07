//! Extension processes and the protocol to them (extensions plan §4, §5).
//!
//! - [`process`], [`dev_watch`], [`coordinator`] (stream R1): finding Node,
//!   spawning and ending process trees, the log ring, development folder
//!   watching, and the lifecycle coordinator, which is the one
//!   `ExtensionLifecycle` and the source of the current activations.
//! - [`transport`], [`rpc`] (stream R2): NDJSON JSON-RPC over stdio, the
//!   handshake, the single FIFO writer with its "started writing" commits,
//!   cancellation, timeouts and backpressure; the `RuntimeHandle` of each
//!   process.
//!
//! The coordinator hands every process it spawns to the transport as a
//! `ProcessAttachment`; the transport hands host API calls from extensions to
//! the gateway as an `InboundDispatcher`.

pub mod coordinator;
pub mod dev_watch;
pub mod process;
pub mod rpc;
pub mod transport;

pub use coordinator::{ActivationBoard, Coordinator, CoordinatorDeps, RuntimeObserver};
pub use dev_watch::DevWatcher;
pub use process::{ExtensionLogs, LogSink, ProcessSupervisor};
pub use rpc::{RpcConnection, RpcLimits};
pub use transport::{Transport, TransportDeps};
