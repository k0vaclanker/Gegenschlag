//! Frame sources for the local vision runtime: persisted OBS session capture
//! manifests and committed/portable fixture frame manifests.

use crate::error::VisionRuntimeError;
use gegenschlag_capture::store::{is_safe_session_id, CaptureStore};
use gegenschlag_core::capture::{
    correlate_frame, CaptureTrigger, FrameRecord, GsiCorrelation, GsiFrameSample,
    DEFAULT_SKEW_TOLERANCE_MS,
};
use gegenschlag_core::vision::runtime::{VisionFrameCandidate, VisionRoiTarget};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

/// Fixture manifest format tag (no compatibility promise).
pub const FIXTURE_MANIFEST_FORMAT: u32 = 0;

/// Correlation metadata provenance label.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CorrelationSource {
    /// FrameRecord correlation persisted by OBS capture.
    CaptureManifest,
    /// Explicit correlation object in a fixture manifest.
    FixtureManifest,
    /// Recomputed with `correlate_frame` from fixture GSI samples.
    FixtureGsiSamples,
    /// No capture/GSI correlation metadata available.
    Unavailable,
}

impl CorrelationSource {
    /// Stable report label.
    pub fn as_str(&self) -> &'static str {
        match self {
            CorrelationSource::CaptureManifest => "capture_manifest",
            CorrelationSource::FixtureManifest => "fixture_manifest",
            CorrelationSource::FixtureGsiSamples => "fixture_gsi_samples",
            CorrelationSource::Unavailable => "unavailable",
        }
    }
}

/// One loaded frame candidate with its local image path and correlation source.
#[derive(Clone, Debug)]
pub struct LoadedFrame {
    /// Pure frame metadata (safe to serialize into reports).
    pub candidate: VisionFrameCandidate,
    /// Local image file reference (never serialized into protocol reports).
    pub image_path: PathBuf,
    /// Where the correlation metadata came from.
    pub correlation_source: CorrelationSource,
}

/// Fixture GSI timestamp samples for a synthetic/captured session.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct FixtureGsiSession {
    /// Accepted payload timestamp samples.
    pub samples: Vec<GsiFrameSample>,
    /// Skew tolerance for correlation (`within_tolerance`).
    #[serde(default = "default_skew_tolerance_ms")]
    pub skew_tolerance_ms: u64,
}

fn default_skew_tolerance_ms() -> u64 {
    DEFAULT_SKEW_TOLERANCE_MS
}

/// One frame entry in a portable fixture manifest.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FixtureFrameEntry {
    /// Stable unique key.
    pub key: String,
    /// Image path relative to the manifest directory / `imageBase`.
    pub image: String,
    /// Frame width in pixels.
    pub width: u32,
    /// Frame height in pixels.
    pub height: u32,
    /// Optional ROI hint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<VisionRoiTarget>,
    /// Optional session id (links to `gsiSessions` when present).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    /// Optional frame id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub frame_id: Option<u64>,
    /// Capture timestamp (epoch ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub captured_at_ms: Option<u64>,
    /// Optional observation timestamp override.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_at_ms: Option<u64>,
    /// Optional capture trigger.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub trigger: Option<CaptureTrigger>,
    /// Optional capture source kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_kind: Option<String>,
    /// Optional display index.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display_index: Option<u32>,
    /// Explicit correlation metadata.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub correlation: Option<GsiCorrelation>,
    /// Optional per-frame skew tolerance override for GSI sample recomputation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skew_tolerance_ms: Option<u64>,
}

/// Portable fixture frame manifest (`format: 0`).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct FixtureFrameManifest {
    /// Format tag.
    #[serde(default)]
    pub format: u32,
    /// Description for readers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Base directory for relative image paths (relative to manifest dir).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_base: Option<String>,
    /// GSI sample sets keyed by session id.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub gsi_sessions: BTreeMap<String, FixtureGsiSession>,
    /// Frame entries.
    pub frames: Vec<FixtureFrameEntry>,
}

fn capture_store_error(message: &str) -> VisionRuntimeError {
    VisionRuntimeError::Io(message.to_string())
}

/// Load captured OBS frames for a stored session (or optional subset of frame ids).
pub fn load_session_frames(
    data_dir: &Path,
    session_id: &str,
    frame_ids: Option<&[u64]>,
) -> Result<Vec<LoadedFrame>, VisionRuntimeError> {
    if !is_safe_session_id(session_id) {
        return Err(VisionRuntimeError::InvalidRequest(
            "invalid session id".to_string(),
        ));
    }
    let store = CaptureStore::new(data_dir);
    let session_dir = store
        .session_dir(session_id)
        .map_err(|_| VisionRuntimeError::InvalidRequest("invalid session id".to_string()))?;
    if !session_dir.join("meta.json").is_file()
        && !store
            .manifest_path(session_id)
            .map(|p| p.is_file())
            .unwrap_or(false)
    {
        return Err(VisionRuntimeError::SessionNotFound(format!(
            "session {session_id} does not exist"
        )));
    }
    let records = store
        .list_frames(session_id)
        .map_err(|_| capture_store_error("capture manifest is unavailable or corrupt"))?;
    let requested: Option<BTreeSet<u64>> = frame_ids.map(|ids| ids.iter().copied().collect());
    if let (Some(ids), Some(_)) = (frame_ids, requested.as_ref()) {
        for id in ids {
            if !records.iter().any(|r| r.frame_id == *id) {
                return Err(VisionRuntimeError::FrameNotFound(format!(
                    "frame {id} is not present in session {session_id}"
                )));
            }
        }
    }
    let mut loaded = Vec::new();
    for record in records {
        if let Some(filter) = &requested {
            if !filter.contains(&record.frame_id) {
                continue;
            }
        }
        let path = store
            .frame_file_path(session_id, &record)
            .map_err(|_| capture_store_error("capture frame path is invalid"))?;
        load_record(record, path, &mut loaded)?;
    }
    Ok(loaded)
}

fn load_record(
    record: FrameRecord,
    image_path: PathBuf,
    loaded: &mut Vec<LoadedFrame>,
) -> Result<(), VisionRuntimeError> {
    if !image_path.is_file() {
        return Err(VisionRuntimeError::FrameNotFound(format!(
            "frame {} file is unavailable",
            record.frame_id
        )));
    }
    let candidate = VisionFrameCandidate::from_frame_record(&record);
    loaded.push(LoadedFrame {
        candidate,
        image_path,
        correlation_source: CorrelationSource::CaptureManifest,
    });
    Ok(())
}

/// Load frames from a portable fixture manifest JSON file.
pub fn load_fixture_frames(manifest_path: &Path) -> Result<Vec<LoadedFrame>, VisionRuntimeError> {
    let text = fs::read_to_string(manifest_path).map_err(|_| {
        VisionRuntimeError::InvalidRequest("fixture manifest could not be read".to_string())
    })?;
    let manifest: FixtureFrameManifest = serde_json::from_str(&text).map_err(|err| {
        VisionRuntimeError::InvalidRequest(format!("invalid fixture manifest JSON: {err}"))
    })?;
    if manifest.format != FIXTURE_MANIFEST_FORMAT {
        return Err(VisionRuntimeError::InvalidRequest(format!(
            "unsupported fixture manifest format: {}",
            manifest.format
        )));
    }
    let manifest_dir = manifest_path.parent().unwrap_or_else(|| Path::new("."));
    let base = match manifest.image_base.as_deref() {
        Some(rel) if !rel.trim().is_empty() => manifest_dir.join(rel),
        _ => manifest_dir.to_path_buf(),
    };
    let mut keys = BTreeSet::new();
    for entry in &manifest.frames {
        if entry.key.trim().is_empty() {
            return Err(VisionRuntimeError::InvalidRequest(
                "fixture frame key must not be empty".to_string(),
            ));
        }
        if !keys.insert(entry.key.clone()) {
            return Err(VisionRuntimeError::InvalidRequest(format!(
                "duplicate fixture frame key: {}",
                entry.key
            )));
        }
        if entry.width == 0 || entry.height == 0 {
            return Err(VisionRuntimeError::InvalidRequest(format!(
                "fixture frame {} has zero dimensions",
                entry.key
            )));
        }
        if entry.image.trim().is_empty() {
            return Err(VisionRuntimeError::InvalidRequest(format!(
                "fixture frame {} is missing an image path",
                entry.key
            )));
        }
        if Path::new(&entry.image).is_absolute() {
            return Err(VisionRuntimeError::InvalidRequest(format!(
                "fixture frame {} image path must be relative",
                entry.key
            )));
        }
    }
    let mut loaded = Vec::with_capacity(manifest.frames.len());
    for entry in manifest.frames {
        let image_path = base.join(Path::new(&entry.image));
        if !image_path.is_file() {
            return Err(VisionRuntimeError::BackendUnavailable(format!(
                "fixture image for frame {} is unavailable",
                entry.key
            )));
        }
        let (correlation, session_id, correlation_source) = if let Some(correlation) =
            entry.correlation.clone()
        {
            let session = entry
                .session_id
                .clone()
                .or_else(|| correlation.session_id.clone());
            (
                Some(correlation),
                session,
                CorrelationSource::FixtureManifest,
            )
        } else if let Some(session) = &entry.session_id {
            if let Some(samples) = manifest.gsi_sessions.get(session) {
                let captured = entry.captured_at_ms.ok_or_else(|| {
                    VisionRuntimeError::InvalidRequest(format!(
                        "fixture frame {} needs capturedAtMs to correlate GSI samples",
                        entry.key
                    ))
                })?;
                let tolerance = entry.skew_tolerance_ms.unwrap_or(samples.skew_tolerance_ms);
                let correlation = correlate_frame(session, captured, &samples.samples, tolerance);
                (
                    Some(correlation),
                    Some(session.clone()),
                    CorrelationSource::FixtureGsiSamples,
                )
            } else {
                (None, Some(session.clone()), CorrelationSource::Unavailable)
            }
        } else {
            (None, None, CorrelationSource::Unavailable)
        };
        let candidate = VisionFrameCandidate {
            key: entry.key,
            frame_id: entry.frame_id,
            session_id,
            captured_at_ms: entry.captured_at_ms,
            observed_at_ms: entry.observed_at_ms.or(entry.captured_at_ms),
            width: entry.width,
            height: entry.height,
            kind_hint: entry.kind,
            trigger: entry.trigger,
            source_kind: entry.source_kind,
            display_index: entry.display_index,
            correlation,
        };
        loaded.push(LoadedFrame {
            candidate,
            image_path,
            correlation_source,
        });
    }
    Ok(loaded)
}

/// Write a fixture manifest (helper for tests/tooling; deterministic pretty JSON).
pub fn write_fixture_manifest(
    path: &Path,
    manifest: &FixtureFrameManifest,
) -> Result<(), VisionRuntimeError> {
    let bytes = serde_json::to_vec_pretty(manifest)
        .map_err(|err| VisionRuntimeError::InvalidOutput(err.to_string()))?;
    gegenschlag_capture::store::atomic_write(path, &bytes)
        .map_err(|err| VisionRuntimeError::Io(err.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn repo_root() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../..")
    }

    #[test]
    fn fixture_manifest_loads_and_recomputes_correlation() {
        let path = repo_root().join("fixtures/vision/runtime/fixture_manifest.json");
        let loaded = load_fixture_frames(&path).unwrap();
        assert_eq!(loaded.len(), 10);
        let s1 = loaded.iter().find(|f| f.candidate.key == "s1_05").unwrap();
        assert_eq!(s1.candidate.frame_id, Some(5));
        assert_eq!(
            s1.candidate.session_id.as_deref(),
            Some("20261225T173558957Z-4a419d")
        );
        assert_eq!(s1.correlation_source, CorrelationSource::FixtureGsiSamples);
        let corr = s1.candidate.correlation.as_ref().unwrap();
        assert_eq!(corr.payload_seq, Some(1));
        assert_eq!(corr.payload_received_at_ms, Some(1798220158957));
        assert_eq!(corr.delta_ms, Some(6235));
        assert_eq!(
            corr.match_quality,
            gegenschlag_core::capture::CorrelationQuality::OutsideTolerance
        );
        assert_eq!(corr.round, Some(5));

        let scoreboard = loaded
            .iter()
            .find(|f| f.candidate.key == "scoreboard_5-3_team_magnojezzz_dust2")
            .unwrap();
        assert!(scoreboard.candidate.correlation.is_none());
        assert_eq!(
            scoreboard.correlation_source,
            CorrelationSource::Unavailable
        );
        assert_eq!(
            scoreboard.candidate.kind_hint,
            Some(VisionRoiTarget::Scoreboard)
        );
        assert!(scoreboard.image_path.is_file());
    }

    #[test]
    fn fixture_manifest_rejects_duplicate_keys_and_missing_images() {
        let tmp = tempfile::tempdir().unwrap();
        let manifest = FixtureFrameManifest {
            format: FIXTURE_MANIFEST_FORMAT,
            description: None,
            image_base: None,
            gsi_sessions: BTreeMap::new(),
            frames: vec![
                FixtureFrameEntry {
                    key: "a".into(),
                    image: "missing.jpg".into(),
                    width: 10,
                    height: 10,
                    kind: None,
                    session_id: None,
                    frame_id: None,
                    captured_at_ms: None,
                    observed_at_ms: None,
                    trigger: None,
                    source_kind: None,
                    display_index: None,
                    correlation: None,
                    skew_tolerance_ms: None,
                },
                FixtureFrameEntry {
                    key: "a".into(),
                    image: "missing.jpg".into(),
                    width: 10,
                    height: 10,
                    kind: None,
                    session_id: None,
                    frame_id: None,
                    captured_at_ms: None,
                    observed_at_ms: None,
                    trigger: None,
                    source_kind: None,
                    display_index: None,
                    correlation: None,
                    skew_tolerance_ms: None,
                },
            ],
        };
        let path = tmp.path().join("manifest.json");
        write_fixture_manifest(&path, &manifest).unwrap();
        assert!(matches!(
            load_fixture_frames(&path),
            Err(VisionRuntimeError::InvalidRequest(_))
        ));
        let mut single = manifest;
        single.frames.truncate(1);
        write_fixture_manifest(&path, &single).unwrap();
        assert!(matches!(
            load_fixture_frames(&path),
            Err(VisionRuntimeError::BackendUnavailable(_))
        ));
    }
}
