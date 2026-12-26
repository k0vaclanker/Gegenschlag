//! Per-session capture frame storage (`<sessionDir>/capture/`), atomic
//! manifest/file writes and lightweight image-dimension parsing.

use crate::error::{CaptureError, CaptureResult};
use base64::Engine as _;
use gegenschlag_core::capture::{
    CaptureTrigger, FrameManifest, FrameRecord, FrameRoi, GsiCorrelation,
};
use std::fs::OpenOptions;
use std::io::Write;
use std::path::{Component, Path, PathBuf};

/// Atomically write bytes to `path` via a same-directory temp file + rename.
pub fn atomic_write(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent)?;
    let file_name = path
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| std::io::Error::new(std::io::ErrorKind::InvalidInput, "invalid path"))?;
    let mut nonce = [0u8; 4];
    let _ = getrandom::fill(&mut nonce);
    let tmp_path = parent.join(format!(
        ".{file_name}.tmp-{}-{}",
        std::process::id(),
        hex::encode(nonce)
    ));
    let write_result = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&tmp_path)?;
        file.write_all(bytes)?;
        file.flush()?;
        drop(file);
        std::fs::rename(&tmp_path, path)
    })();
    if write_result.is_err() {
        let _ = std::fs::remove_file(&tmp_path);
    }
    write_result
}

/// Validate a session id for safe path use (`[A-Za-z0-9_-]`, bounded).
pub fn is_safe_session_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// Decoded/validated screenshot bytes ready to persist as a frame.
#[derive(Clone, Debug)]
pub struct PendingFrame {
    /// Capture timestamp (epoch ms midpoint).
    pub captured_at_ms: u64,
    /// Epoch ms before screenshot request.
    pub requested_at_ms: u64,
    /// Epoch ms after screenshot response.
    pub response_at_ms: u64,
    /// Request/response latency in ms.
    pub request_latency_ms: u64,
    /// Trigger.
    pub trigger: CaptureTrigger,
    /// OBS source name.
    pub source_name: String,
    /// OBS display-capture source kind.
    pub source_kind: String,
    /// Display/monitor index.
    pub display_index: u32,
    /// Image width parsed from bytes.
    pub width: u32,
    /// Image height parsed from bytes.
    pub height: u32,
    /// Image format.
    pub format: String,
    /// Compression quality hint.
    pub quality: Option<i32>,
    /// Encoded image bytes.
    pub bytes: Vec<u8>,
    /// GSI correlation.
    pub correlation: GsiCorrelation,
}

/// Result of storing a frame, including retention evictions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredFrame {
    /// Persisted frame record.
    pub record: FrameRecord,
    /// Evicted frame ids (oldest first).
    pub evicted_frame_ids: Vec<u64>,
    /// True when a corrupt manifest was quarantined before storing.
    pub manifest_recovered: bool,
}

/// Filesystem store rooted at `<dataDir>/sessions/<sessionId>/capture`.
#[derive(Clone, Debug)]
pub struct CaptureStore {
    data_dir: PathBuf,
}

impl CaptureStore {
    /// Create a store rooted at the engine data directory.
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
        }
    }

    fn checked_session_dir(&self, session_id: &str) -> CaptureResult<PathBuf> {
        if !is_safe_session_id(session_id) {
            return Err(CaptureError::Store(format!(
                "invalid session id for capture store: {session_id}"
            )));
        }
        Ok(self.data_dir.join("sessions").join(session_id))
    }

    /// Session directory (validated id).
    pub fn session_dir(&self, session_id: &str) -> CaptureResult<PathBuf> {
        self.checked_session_dir(session_id)
    }

    /// Capture subdirectory for a session.
    pub fn capture_dir(&self, session_id: &str) -> CaptureResult<PathBuf> {
        Ok(self.checked_session_dir(session_id)?.join("capture"))
    }

    /// Manifest path for a session.
    pub fn manifest_path(&self, session_id: &str) -> CaptureResult<PathBuf> {
        Ok(self.capture_dir(session_id)?.join("manifest.json"))
    }

    /// Read a session manifest if present.
    pub fn load_manifest(&self, session_id: &str) -> CaptureResult<Option<FrameManifest>> {
        let path = self.manifest_path(session_id)?;
        if !path.is_file() {
            return Ok(None);
        }
        let bytes = std::fs::read(&path)
            .map_err(|e| CaptureError::Store(format!("read {}: {e}", path.display())))?;
        let manifest: FrameManifest = serde_json::from_slice(&bytes)
            .map_err(|e| CaptureError::Store(format!("corrupt capture manifest: {e}")))?;
        if manifest.session_id != session_id {
            return Err(CaptureError::Store(format!(
                "manifest session id mismatch: expected {session_id}, found {}",
                manifest.session_id
            )));
        }
        Ok(Some(manifest))
    }

    fn load_or_recover_manifest(&self, session_id: &str) -> CaptureResult<(FrameManifest, bool)> {
        match self.load_manifest(session_id) {
            Ok(Some(manifest)) => Ok((manifest, false)),
            Ok(None) => Ok((FrameManifest::new(session_id), false)),
            Err(_) => {
                let path = self.manifest_path(session_id)?;
                if path.is_file() {
                    let quarantine = path.with_file_name(format!(
                        "manifest.json.invalid.{}",
                        crate::guard::now_ms()
                    ));
                    let _ = std::fs::rename(&path, quarantine);
                }
                Ok((FrameManifest::new(session_id), true))
            }
        }
    }

    /// List retained frame records for a session (missing manifest = empty).
    pub fn list_frames(&self, session_id: &str) -> CaptureResult<Vec<FrameRecord>> {
        Ok(self
            .load_manifest(session_id)?
            .map(|m| m.frames)
            .unwrap_or_default())
    }

    /// Store one frame: atomic image write, manifest update, then retention
    /// eviction (oldest first) and best-effort file cleanup.
    pub fn store_frame(
        &self,
        session_id: &str,
        max_frames: usize,
        pending: PendingFrame,
    ) -> CaptureResult<StoredFrame> {
        if max_frames == 0 {
            return Err(CaptureError::Store("max_frames must be > 0".to_string()));
        }
        let session_dir = self.checked_session_dir(session_id)?;
        let format = pending.format.trim().to_ascii_lowercase();
        let ext = match format.as_str() {
            "png" => "png",
            "jpg" | "jpeg" => "jpg",
            "bmp" => "bmp",
            other => {
                return Err(CaptureError::InvalidConfig(format!(
                    "unsupported frame format: {other}"
                )))
            }
        };
        let (mut manifest, recovered) = self.load_or_recover_manifest(session_id)?;
        let next_id = manifest
            .frames
            .iter()
            .map(|f| f.frame_id)
            .max()
            .unwrap_or(0)
            + 1;
        let rel_path = format!("capture/frames/frame-{next_id:08}.{ext}");
        let abs_path = session_dir.join(&rel_path);
        if let Some(parent) = abs_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|e| CaptureError::Store(format!("create frames dir: {e}")))?;
        }
        let bytes_len = pending.bytes.len() as u64;
        atomic_write(&abs_path, &pending.bytes)
            .map_err(|e| CaptureError::Store(format!("write frame file: {e}")))?;
        let record = FrameRecord {
            frame_id: next_id,
            session_id: session_id.to_string(),
            captured_at_ms: pending.captured_at_ms,
            requested_at_ms: pending.requested_at_ms,
            response_at_ms: pending.response_at_ms,
            request_latency_ms: pending.request_latency_ms,
            trigger: pending.trigger,
            source_name: pending.source_name,
            source_kind: pending.source_kind,
            display_index: pending.display_index,
            roi: FrameRoi {
                x: 0,
                y: 0,
                width: pending.width,
                height: pending.height,
            },
            width: pending.width,
            height: pending.height,
            format,
            quality: pending.quality,
            file_path: rel_path,
            bytes: bytes_len,
            correlation: pending.correlation,
        };
        manifest.frames.push(record.clone());
        let mut evicted_records = Vec::new();
        if manifest.frames.len() > max_frames {
            let excess = manifest.frames.len() - max_frames;
            evicted_records.extend(manifest.frames.drain(0..excess));
        }
        let manifest_bytes = serde_json::to_vec_pretty(&manifest)
            .map_err(|e| CaptureError::Store(format!("serialize manifest: {e}")))?;
        if let Err(err) = atomic_write(&self.manifest_path(session_id)?, &manifest_bytes) {
            let _ = std::fs::remove_file(&abs_path);
            return Err(CaptureError::Store(format!("write manifest: {err}")));
        }
        let mut evicted_frame_ids = Vec::new();
        for evicted in evicted_records {
            evicted_frame_ids.push(evicted.frame_id);
            if let Ok(safe_path) = self.resolve_frame_path(session_id, &evicted.file_path) {
                let _ = std::fs::remove_file(safe_path);
            }
        }
        Ok(StoredFrame {
            record,
            evicted_frame_ids,
            manifest_recovered: recovered,
        })
    }

    fn resolve_frame_path(&self, session_id: &str, relative: &str) -> CaptureResult<PathBuf> {
        let rel = Path::new(relative);
        if rel.is_absolute() {
            return Err(CaptureError::FrameFile(
                "absolute frame paths are not allowed".to_string(),
            ));
        }
        for component in rel.components() {
            match component {
                Component::Normal(_) => {}
                _ => {
                    return Err(CaptureError::FrameFile(format!(
                        "unsafe frame path: {relative}"
                    )))
                }
            }
        }
        let session_dir = self.checked_session_dir(session_id)?;
        let capture_dir = session_dir.join("capture");
        let full = session_dir.join(rel);
        if !full.starts_with(&capture_dir) {
            return Err(CaptureError::FrameFile(format!(
                "frame path escapes capture dir: {relative}"
            )));
        }
        Ok(full)
    }

    /// Resolve one frame's validated absolute file path (safe relative path within capture dir).
    pub fn frame_file_path(
        &self,
        session_id: &str,
        record: &FrameRecord,
    ) -> CaptureResult<PathBuf> {
        self.resolve_frame_path(session_id, &record.file_path)
    }

    /// Look up one frame record.
    pub fn get_frame(&self, session_id: &str, frame_id: u64) -> CaptureResult<FrameRecord> {
        let manifest = self
            .load_manifest(session_id)?
            .ok_or_else(|| CaptureError::FrameNotFound(frame_id.to_string()))?;
        manifest
            .frames
            .into_iter()
            .find(|f| f.frame_id == frame_id)
            .ok_or_else(|| CaptureError::FrameNotFound(frame_id.to_string()))
    }

    /// Read frame file bytes for a record.
    pub fn read_frame_bytes(
        &self,
        session_id: &str,
        record: &FrameRecord,
    ) -> CaptureResult<Vec<u8>> {
        let path = self.resolve_frame_path(session_id, &record.file_path)?;
        std::fs::read(&path)
            .map_err(|e| CaptureError::FrameFile(format!("read {}: {e}", path.display())))
    }

    /// Read one frame record plus image bytes.
    pub fn get_frame_with_bytes(
        &self,
        session_id: &str,
        frame_id: u64,
    ) -> CaptureResult<(FrameRecord, Vec<u8>)> {
        let record = self.get_frame(session_id, frame_id)?;
        let bytes = self.read_frame_bytes(session_id, &record)?;
        Ok((record, bytes))
    }

    /// MIME type for a frame format.
    pub fn mime_for_format(format: &str) -> &'static str {
        match format.trim().to_ascii_lowercase().as_str() {
            "png" => "image/png",
            "jpg" | "jpeg" => "image/jpeg",
            "bmp" => "image/bmp",
            _ => "application/octet-stream",
        }
    }
}

/// Encode frame bytes as a data URI (`data:image/<mime>;base64,...`).
pub fn encode_data_uri(format: &str, bytes: &[u8]) -> String {
    let mime = CaptureStore::mime_for_format(format);
    let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
    format!("data:{mime};base64,{encoded}")
}

/// Parse image width/height from PNG, JPEG or BMP headers (no decoding).
pub fn image_dimensions(format: &str, bytes: &[u8]) -> Option<(u32, u32)> {
    match format.trim().to_ascii_lowercase().as_str() {
        "png" => png_dimensions(bytes),
        "jpg" | "jpeg" => jpeg_dimensions(bytes),
        "bmp" => bmp_dimensions(bytes),
        _ => None,
    }
}

fn png_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 24 || &bytes[..8] != b"\x89PNG\r\n\x1a\n" || &bytes[12..16] != b"IHDR" {
        return None;
    }
    let width = u32::from_be_bytes(bytes[16..20].try_into().ok()?);
    let height = u32::from_be_bytes(bytes[20..24].try_into().ok()?);
    if width == 0 || height == 0 {
        return None;
    }
    Some((width, height))
}

fn jpeg_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 4 || bytes[0] != 0xFF || bytes[1] != 0xD8 {
        return None;
    }
    let mut i = 2usize;
    while i < bytes.len() {
        if bytes[i] != 0xFF {
            i += 1;
            continue;
        }
        while i < bytes.len() && bytes[i] == 0xFF {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let marker = bytes[i];
        i += 1;
        if marker == 0xD8 || marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            continue;
        }
        if marker == 0xD9 || marker == 0xDA {
            break;
        }
        if i + 2 > bytes.len() {
            break;
        }
        let seg_len = u16::from_be_bytes([bytes[i], bytes[i + 1]]) as usize;
        if seg_len < 2 {
            break;
        }
        let is_sof = matches!(
            marker,
            0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF
        );
        if is_sof {
            if i + 7 > bytes.len() {
                return None;
            }
            let height = u16::from_be_bytes([bytes[i + 3], bytes[i + 4]]) as u32;
            let width = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32;
            if width == 0 || height == 0 {
                return None;
            }
            return Some((width, height));
        }
        let next = i.checked_add(seg_len)?;
        if next > bytes.len() {
            break;
        }
        i = next;
    }
    None
}

fn bmp_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 26 || &bytes[..2] != b"BM" {
        return None;
    }
    let width = i32::from_le_bytes(bytes[18..22].try_into().ok()?);
    let height = i32::from_le_bytes(bytes[22..26].try_into().ok()?);
    if width <= 0 || height == 0 {
        return None;
    }
    Some((width as u32, height.unsigned_abs()))
}

#[cfg(test)]
pub(crate) const TINY_PNG_B64: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAIAAACQd1PeAAAACXBIWXMAAAABAAAAAQBPJcTWAAAADElEQVR4nGNkYPgPAAEHAQElawuqAAAAAElFTkSuQmCC";
#[cfg(test)]
pub(crate) const TINY_JPG_B64: &str = "/9j/4AAQSkZJRgABAgAAAQABAAD//gAQTGF2YzYyLjExLjEwMAD/2wBDAAgEBAQEBAUFBQUFBQYGBgYGBgYGBgYGBgYHBwcICAgHBwcGBgcHCAgICAkJCQgICAgJCQoKCgwMCwsODg4RERT/xABMAAEBAAAAAAAAAAAAAAAAAAAABwEBAQAAAAAAAAAAAAAAAAAABQcQAQAAAAAAAAAAAAAAAAAAAAARAQAAAAAAAAAAAAAAAAAAAAD/wAARCAABAAEDASIAAhEAAxEA/9oADAMBAAIRAxEAPwCOAL+Kf//Z";

#[cfg(test)]
mod tests {
    use super::*;
    use gegenschlag_core::capture::{correlate_frame, FRAME_MANIFEST_FORMAT};

    fn pending(format: &str, bytes: Vec<u8>) -> PendingFrame {
        let (width, height) = image_dimensions(format, &bytes).unwrap();
        PendingFrame {
            captured_at_ms: 1100,
            requested_at_ms: 1090,
            response_at_ms: 1110,
            request_latency_ms: 20,
            trigger: CaptureTrigger::Timed,
            source_name: "GegenschlagDisplay".to_string(),
            source_kind: "xshm_input".to_string(),
            display_index: 0,
            width,
            height,
            format: format.to_string(),
            quality: Some(80),
            bytes,
            correlation: correlate_frame("s1", 1100, &[], 250),
        }
    }

    #[test]
    fn parses_png_jpeg_and_bmp_dimensions() {
        let png = base64::engine::general_purpose::STANDARD
            .decode(TINY_PNG_B64)
            .unwrap();
        assert_eq!(image_dimensions("png", &png), Some((1, 1)));
        let jpg = base64::engine::general_purpose::STANDARD
            .decode(TINY_JPG_B64)
            .unwrap();
        assert_eq!(image_dimensions("jpg", &jpg), Some((1, 1)));
        assert_eq!(image_dimensions("jpeg", &jpg), Some((1, 1)));
        // Minimal BMP header with 320x180 dimensions.
        let mut bmp = vec![0u8; 54];
        bmp[0] = b'B';
        bmp[1] = b'M';
        bmp[18..22].copy_from_slice(&320i32.to_le_bytes());
        bmp[22..26].copy_from_slice(&(-180i32).to_le_bytes());
        assert_eq!(image_dimensions("bmp", &bmp), Some((320, 180)));
        assert_eq!(image_dimensions("png", &jpg), None);
        assert_eq!(image_dimensions("jpg", &[]), None);
    }

    #[test]
    fn stores_frames_manifest_and_prunes_oldest() {
        let tmp = tempfile::tempdir().unwrap();
        let store = CaptureStore::new(tmp.path());
        let sid = "20261225T101500000Z-ab12cd";
        let png = base64::engine::general_purpose::STANDARD
            .decode(TINY_PNG_B64)
            .unwrap();
        let first = store
            .store_frame(sid, 2, pending("png", png.clone()))
            .unwrap();
        assert_eq!(first.record.frame_id, 1);
        assert_eq!(first.record.file_path, "capture/frames/frame-00000001.png");
        assert_eq!(first.record.width, 1);
        assert_eq!(first.record.height, 1);
        assert!(tmp
            .path()
            .join("sessions")
            .join(sid)
            .join(&first.record.file_path)
            .is_file());
        assert!(!first.manifest_recovered);

        let second = store
            .store_frame(sid, 2, pending("png", png.clone()))
            .unwrap();
        assert_eq!(second.record.frame_id, 2);
        let third = store
            .store_frame(sid, 2, pending("png", png.clone()))
            .unwrap();
        assert_eq!(third.record.frame_id, 3);
        assert_eq!(third.evicted_frame_ids, vec![1]);
        assert!(!tmp
            .path()
            .join("sessions")
            .join(sid)
            .join("capture/frames/frame-00000001.png")
            .exists());
        let frames = store.list_frames(sid).unwrap();
        assert_eq!(
            frames.iter().map(|f| f.frame_id).collect::<Vec<_>>(),
            vec![2, 3]
        );
        let (record, bytes) = store.get_frame_with_bytes(sid, 2).unwrap();
        assert_eq!(record.frame_id, 2);
        assert_eq!(bytes, png);
        assert!(matches!(
            store.get_frame(sid, 99),
            Err(CaptureError::FrameNotFound(_))
        ));
        assert_eq!(store.list_frames("missing").unwrap(), Vec::new());
    }

    #[test]
    fn quarantines_corrupt_manifest_and_rejects_unsafe_paths() {
        let tmp = tempfile::tempdir().unwrap();
        let store = CaptureStore::new(tmp.path());
        let sid = "s-corrupt";
        let dir = tmp.path().join("sessions").join(sid).join("capture");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("manifest.json"), "{not-json").unwrap();
        assert!(matches!(
            store.list_frames(sid),
            Err(CaptureError::Store(_))
        ));
        let png = base64::engine::general_purpose::STANDARD
            .decode(TINY_PNG_B64)
            .unwrap();
        let stored = store.store_frame(sid, 5, pending("png", png)).unwrap();
        assert!(stored.manifest_recovered);
        assert_eq!(stored.record.frame_id, 1);
        let invalid_files = std::fs::read_dir(&dir)
            .unwrap()
            .flatten()
            .filter(|e| {
                e.file_name()
                    .to_string_lossy()
                    .starts_with("manifest.json.invalid.")
            })
            .count();
        assert_eq!(invalid_files, 1);

        // Missing manifest -> FRAME_NOT_FOUND.
        assert!(matches!(
            store.get_frame("other-session", 1),
            Err(CaptureError::FrameNotFound(_))
        ));
        // Unsafe session ids and paths rejected.
        assert!(store.list_frames("../escape").is_err());
        let record = FrameRecord {
            file_path: "../evil.png".to_string(),
            ..stored.record.clone()
        };
        assert!(store.read_frame_bytes(sid, &record).is_err());
    }

    #[test]
    fn mime_and_extension_normalization() {
        assert_eq!(CaptureStore::mime_for_format("jpeg"), "image/jpeg");
        assert_eq!(CaptureStore::mime_for_format("png"), "image/png");
        assert_eq!(CaptureStore::mime_for_format("bmp"), "image/bmp");
        let tmp = tempfile::tempdir().unwrap();
        let store = CaptureStore::new(tmp.path());
        let jpg = base64::engine::general_purpose::STANDARD
            .decode(TINY_JPG_B64)
            .unwrap();
        let stored = store.store_frame("s-jpg", 3, pending("jpeg", jpg)).unwrap();
        assert!(stored.record.file_path.ends_with(".jpg"));
        assert_eq!(stored.record.format, "jpeg");
        assert_eq!(FRAME_MANIFEST_FORMAT, 0);
    }
}
