//! Optional local OCR/vision runtime pipeline for Gegenschlag.
//!
//! Pure contracts live in `gegenschlag_core::vision::runtime`; this crate adds
//! local frame sources (OBS session manifests / fixture manifests), external
//! `ocr-probe` + `gegenschlag-vision` CLI subprocess adapters, frame selection
//! planning, confidence/dedup filtering and validated `ObservationBatch` /
//! `economy.observe` payload assembly. No OCR/MNN/image crates are linked and
//! no network is used. Default CI/build stays model-free: backends are only
//! invoked explicitly and fail clearly when local models/executables are absent.

pub mod backend;
pub mod config;
pub mod error;
pub mod identity;
pub mod manifest;
pub mod runner;

pub use backend::{
    load_layout_profile, status_value, verify_backend, verify_model_pins, CliExtractionBackend,
    CoreExtractionBackend, ExternalOcrProbeBackend, ModelPaths, VisionRuntimeStatus,
    VisionStatusChecks,
};
pub use config::{
    ModelTier, VisionConfigurePatch, VisionRuntimeConfig, VISION_BACKEND_EXTERNAL,
    VISION_CONFIG_FILE, VISION_CONFIG_FORMAT, VISION_PROVIDER_LOCAL,
};
pub use error::VisionRuntimeError;
pub use identity::load_roster;
pub use manifest::{
    load_fixture_frames, load_session_frames, write_fixture_manifest, CorrelationSource,
    FixtureFrameEntry, FixtureFrameManifest, FixtureGsiSession, LoadedFrame,
    FIXTURE_MANIFEST_FORMAT,
};
pub use runner::{
    analyze_fixture_with_external, analyze_session_with_external, plan_fixture_frames,
    plan_loaded_frames, plan_session_frames, run_loaded_frames, VisionBatchRecord,
    VisionFrameReport, VisionFrameTimings, VisionPlanFrame, VisionPlanReport, VisionRunOptions,
    VisionRunReport, VisionRunSummary, VisionSelectionSummary, VisionTargetReport,
    DEFAULT_VISION_SOURCE, VISION_RUNTIME_PLAN_KIND, VISION_RUNTIME_REPORT_KIND,
    VISION_RUNTIME_SCHEMA_VERSION,
};
