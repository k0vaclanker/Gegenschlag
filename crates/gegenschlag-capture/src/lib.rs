//! Clean OBS Studio display-capture subsystem for Gegenschlag.
//!
//! Boundaries:
//! - `config`: persisted `<dataDir>/capture.json` + isolated managed OBS
//!   launch plan/config files (OBS invoked externally, GPL-2.0, no linking).
//! - `guard`: best-effort clean-game/HLAE preflight (process/module names only;
//!   never game memory/injection/hooks; not an anti-cheat guarantee).
//! - `ws`: minimal RFC 6455 local WebSocket client + obs-websocket v5 handshake
//!   and SHA-256 challenge authentication.
//! - `obs`: `CaptureProvider` seam and `ObsCaptureProvider` (display capture
//!   source provisioning + `GetSourceScreenshot` captures).
//! - `store`: per-session atomic frame files/manifests + retention + image
//!   dimension parsing.
//! - `mock`: in-process mock obs-websocket v5 server for tests/dev.
//!
//! No game injection, no HLAE integration, no memory access, no hidden network
//! calls; OBS WebSocket is expected on loopback only.

#![warn(missing_docs)]
#![warn(rust_2018_idioms)]

pub mod config;
pub mod error;
pub mod guard;
pub mod mock;
pub mod obs;
pub mod store;
pub mod ws;

pub use config::{
    build_host_launch_plan, build_launch_plan_for, default_display_capture_kind,
    is_display_capture_kind, CaptureConfig, LaunchMode, ObsLaunchPlan, ObsTarget,
    DISPLAY_CAPTURE_KINDS, EXPECTED_OBS_VERSION, EXPECTED_OBS_WEBSOCKET_VERSION,
};
pub use error::{CaptureError, CaptureResult};
pub use guard::{run_guard, GuardReport};
pub use obs::{
    BoxFuture, CaptureProvider, CapturedImage, ObsCaptureProvider, ProvisionRequest,
    ProvisionedObs, ScreenshotRequest,
};
pub use store::{encode_data_uri, CaptureStore, PendingFrame, StoredFrame};
pub use ws::{obs_auth_string, ObsHello, ObsWsClient};
