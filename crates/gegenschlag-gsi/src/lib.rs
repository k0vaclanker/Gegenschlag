//! Gegenschlag GSI crate: adapted `cs2-gsi` listener/model/cfg/discovery
//! with auth validation, bounded raw payload tap and minimal live cfg.

#![warn(missing_docs)]
#![warn(rust_2018_idioms)]

pub mod cfg;
pub mod error;
pub mod listener;
pub mod model;
pub mod security;
pub mod steam;

pub use crate::cfg::GsiCfg;
pub use crate::error::{Error, Result};
pub use crate::listener::{
    now_ms, raw_payload_channel, GameStateListener, ListenerConfig, ListenerStatsSnapshot,
    RawGsiPayload, DEFAULT_QUEUE_CAPACITY, MAX_BODY_BYTES,
};
pub use crate::model::{strip_utf8_bom, strip_utf8_bom_str, GameState};
