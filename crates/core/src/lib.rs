pub mod config;
pub mod connector;
pub mod engine;
pub mod model;
pub mod names;
pub mod outbox;
pub mod paths;
pub mod runtime;
pub mod secrets;
pub mod storage;
pub mod store;
pub mod text;

pub use config::{AccountConfig, AuthMethod, ConfigKind, Configuration, ServerConfig, Space};
pub use connector::{Connector, ConnectorState, Context, EngineEvent};
pub use engine::{AccountStatus, Engine};
pub use model::*;
pub use outbox::{Draft, MailEnvelope, OutboxError, OutboxItem, OutboxStatus};
pub use store::{Store, StoreError};

#[cfg(test)]
mod tests;
