//! Best-effort clean-game/HLAE preflight guard.
//!
//! This guard only inspects process names, command lines and loaded module
//! names. It never opens game memory, never injects/hooks, and it is NOT a
//! VAC/anti-cheat guarantee. Renamed/custom HLae hooks or hidden processes can
//! be missed; the honest contract is: refuse when known HLAE names are visible.

use serde::{Deserialize, Serialize};
use std::time::{SystemTime, UNIX_EPOCH};

/// One process snapshot entry used by the guard (modules optional).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct ProcessInfo {
    /// Process id.
    pub pid: u32,
    /// Executable/process name.
    pub name: String,
    /// Optional command line.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cmdline: Option<String>,
    /// Optional loaded module names (DLL/so basenames).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modules: Vec<String>,
}

/// A detected HLAE-related process/module/cmdline entry.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct DetectedHlae {
    /// Match category (`process`/`cmdline`/`module`).
    pub kind: String,
    /// Process id.
    pub pid: u32,
    /// Process name.
    pub process_name: String,
    /// Matched detail (process name, cmdline excerpt or module name).
    pub detail: String,
}

/// Result of a best-effort clean-game preflight.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct GuardReport {
    /// True when no known HLAE marker was detected (NOT an anti-cheat guarantee).
    pub clean_game: bool,
    /// True when any HLAE marker was detected.
    pub hlae_detected: bool,
    /// Whether start would refuse when not clean.
    pub require_clean_game: bool,
    /// Epoch ms when the check ran.
    pub checked_at_ms: u64,
    /// Scan method/platform label (e.g. `linux-proc`, `windows-toolhelp`).
    pub method: String,
    /// Detected markers.
    pub detected: Vec<DetectedHlae>,
    /// Nonfatal scan warnings.
    pub warnings: Vec<String>,
    /// Explicit limitations/no-guarantee notes.
    pub limitations: Vec<String>,
    /// Best-effort flag (always true).
    pub best_effort: bool,
}

/// Current epoch milliseconds.
pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn static_limitations() -> Vec<String> {
    vec![
        "best-effort process/module/cmdline name match only; renamed or custom HLAE hooks may be missed".to_string(),
        "no game memory, anti-cheat or VAC integrity verification is performed".to_string(),
        "Windows module enumeration can be limited by OS permissions/architecture".to_string(),
        "Linux/Wine detection is heuristic; HLAE is a Windows tool and is not used by this sidecar".to_string(),
    ]
}

fn is_hlae_process_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("hlae")
}

fn is_hlae_module_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    lower.contains("afxhooksource") || lower.contains("hlae")
}

fn cmdline_looks_like_hlae(process_name: &str, cmdline: &str) -> bool {
    // Only inspect command lines of HLAE/Wine-looking processes: scanning every
    // shell/editor cdline for the "hlae" substring causes false positives when a
    // legitimate process merely mentions HLAE in a script/argument.
    let proc_lower = process_name.to_ascii_lowercase();
    if !(proc_lower.contains("hlae") || proc_lower.contains("wine")) {
        return false;
    }
    let lower = cmdline.to_ascii_lowercase();
    lower.contains("hlae.exe")
        || lower.contains("\\hlae")
        || lower.contains("/hlae")
        || lower.contains("afxhooksource")
}

/// Pure evaluation over a process snapshot (unit-testable).
pub fn evaluate_guard(
    require_clean_game: bool,
    processes: &[ProcessInfo],
    method: &str,
    warnings: Vec<String>,
) -> GuardReport {
    let mut detected = Vec::new();
    for process in processes {
        if is_hlae_process_name(&process.name) {
            detected.push(DetectedHlae {
                kind: "process".to_string(),
                pid: process.pid,
                process_name: process.name.clone(),
                detail: process.name.clone(),
            });
        }
        if let Some(cmdline) = &process.cmdline {
            if cmdline_looks_like_hlae(&process.name, cmdline) {
                detected.push(DetectedHlae {
                    kind: "cmdline".to_string(),
                    pid: process.pid,
                    process_name: process.name.clone(),
                    detail: cmdline.chars().take(200).collect(),
                });
            }
        }
        for module in &process.modules {
            if is_hlae_module_name(module) {
                detected.push(DetectedHlae {
                    kind: "module".to_string(),
                    pid: process.pid,
                    process_name: process.name.clone(),
                    detail: module.clone(),
                });
            }
        }
    }
    let hlae_detected = !detected.is_empty();
    GuardReport {
        clean_game: !hlae_detected,
        hlae_detected,
        require_clean_game,
        checked_at_ms: now_ms(),
        method: method.to_string(),
        detected,
        warnings,
        limitations: static_limitations(),
        best_effort: true,
    }
}

/// Raw scan output before evaluation.
struct ScanOutput {
    processes: Vec<ProcessInfo>,
    method: String,
    warnings: Vec<String>,
}

/// Run a clean-game preflight scan on the host.
pub fn run_guard(require_clean_game: bool) -> GuardReport {
    let scan = scan_host_processes();
    evaluate_guard(
        require_clean_game,
        &scan.processes,
        &scan.method,
        scan.warnings,
    )
}

#[cfg(all(unix, not(target_os = "macos")))]
fn scan_host_processes() -> ScanOutput {
    let mut processes = Vec::new();
    let mut warnings = Vec::new();
    let mut unreadable = 0usize;
    let mut module_scan_limited = false;
    let Ok(entries) = std::fs::read_dir("/proc") else {
        warnings.push("could not read /proc; process scan unavailable".to_string());
        return ScanOutput {
            processes,
            method: "linux-proc".to_string(),
            warnings,
        };
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name_str) = name.to_str() else {
            continue;
        };
        let Ok(pid) = name_str.parse::<u32>() else {
            continue;
        };
        let proc_dir = entry.path();
        let comm = std::fs::read_to_string(proc_dir.join("comm"))
            .map(|s| s.trim().to_string())
            .unwrap_or_default();
        let cmdline_bytes = match std::fs::read(proc_dir.join("cmdline")) {
            Ok(bytes) => bytes,
            Err(_) => {
                unreadable += 1;
                Vec::new()
            }
        };
        let cmdline = if cmdline_bytes.is_empty() {
            None
        } else {
            let joined = cmdline_bytes
                .split(|b| *b == 0)
                .filter(|part| !part.is_empty())
                .map(|part| String::from_utf8_lossy(part).to_string())
                .collect::<Vec<_>>()
                .join(" ");
            Some(joined)
        };
        let lower_name = comm.to_ascii_lowercase();
        let mut modules = Vec::new();
        // Only read maps for game/HLAE/Wine-looking processes to keep the scan cheap.
        if lower_name.contains("cs2")
            || lower_name.contains("counter")
            || lower_name.contains("hlae")
            || lower_name.contains("wine")
            || lower_name.contains("proton")
        {
            match std::fs::read_to_string(proc_dir.join("maps")) {
                Ok(maps) => {
                    for line in maps.lines() {
                        let Some(path) = line.split_whitespace().last() else {
                            continue;
                        };
                        if path.contains('/') {
                            if let Some(base) = path.rsplit('/').next() {
                                if is_hlae_module_name(base) {
                                    modules.push(base.to_string());
                                }
                            }
                        }
                    }
                }
                Err(_) => {
                    module_scan_limited = true;
                }
            }
        }
        if comm.is_empty() && cmdline.is_none() {
            continue;
        }
        processes.push(ProcessInfo {
            pid,
            name: comm,
            cmdline,
            modules,
        });
    }
    if unreadable > 0 {
        warnings.push(format!(
            "could not read cmdline for {unreadable} /proc process entries"
        ));
    }
    if module_scan_limited {
        warnings.push(
            "could not read /proc/<pid>/maps for some game/HLAE-looking processes".to_string(),
        );
    }
    ScanOutput {
        processes,
        method: "linux-proc".to_string(),
        warnings,
    }
}

#[cfg(windows)]
fn scan_host_processes() -> ScanOutput {
    use std::ffi::OsString;
    use std::os::windows::ffi::OsStringExt;
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, Module32FirstW, Module32NextW, Process32FirstW, Process32NextW,
        MODULEENTRY32W, PROCESSENTRY32W, TH32CS_SNAPMODULE, TH32CS_SNAPMODULE32,
        TH32CS_SNAPPROCESS,
    };

    fn wide_to_string(buf: &[u16]) -> String {
        let len = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
        OsString::from_wide(&buf[..len])
            .to_string_lossy()
            .to_string()
    }

    let mut processes = Vec::new();
    let mut warnings = Vec::new();
    let mut module_limited = 0usize;
    let snapshot = match unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) } {
        Ok(handle) => handle,
        Err(err) => {
            warnings.push(format!(
                "CreateToolhelp32Snapshot process scan failed: {err}"
            ));
            return ScanOutput {
                processes,
                method: "windows-toolhelp".to_string(),
                warnings,
            };
        }
    };
    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };
    let mut has_entry = unsafe { Process32FirstW(snapshot, &mut entry) }.is_ok();
    while has_entry {
        let name = wide_to_string(&entry.szExeFile);
        let pid = entry.th32ProcessID;
        let lower = name.to_ascii_lowercase();
        let mut modules = Vec::new();
        // Inspect modules for CS2/HLAE-looking processes (best effort; access can be denied).
        if lower.contains("cs2")
            || lower.contains("counter")
            || lower.contains("hlae")
            || lower.contains("wine")
        {
            match unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPMODULE | TH32CS_SNAPMODULE32, pid) }
            {
                Ok(mod_snapshot) => {
                    let mut mod_entry = MODULEENTRY32W {
                        dwSize: std::mem::size_of::<MODULEENTRY32W>() as u32,
                        ..Default::default()
                    };
                    if unsafe { Module32FirstW(mod_snapshot, &mut mod_entry) }.is_ok() {
                        loop {
                            let module_name = wide_to_string(&mod_entry.szModule);
                            if is_hlae_module_name(&module_name) {
                                modules.push(module_name);
                            }
                            if unsafe { Module32NextW(mod_snapshot, &mut mod_entry) }.is_err() {
                                break;
                            }
                        }
                    }
                    let _ = unsafe { CloseHandle(mod_snapshot) };
                }
                Err(_) => {
                    module_limited += 1;
                }
            }
        }
        processes.push(ProcessInfo {
            pid,
            name,
            cmdline: None,
            modules,
        });
        has_entry = unsafe { Process32NextW(snapshot, &mut entry) }.is_ok();
    }
    let _ = unsafe { CloseHandle(snapshot) };
    if module_limited > 0 {
        warnings.push(format!(
            "could not inspect modules for {module_limited} cs2/hlae-looking process(es) (OS permissions)"
        ));
    }
    ScanOutput {
        processes,
        method: "windows-toolhelp".to_string(),
        warnings,
    }
}

#[cfg(not(any(windows, all(unix, not(target_os = "macos")))))]
fn scan_host_processes() -> ScanOutput {
    ScanOutput {
        processes: Vec::new(),
        method: "unsupported".to_string(),
        warnings: vec!["process scan is not implemented on this platform".to_string()],
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_hlae_process_cmdline_and_module_names() {
        let processes = vec![ProcessInfo {
            pid: 42,
            name: "HLAE.exe".to_string(),
            cmdline: Some("C:\\Tools\\HLAE.exe -customLoader".to_string()),
            modules: vec!["AfxHookSource2.dll".to_string(), "kernel32.dll".to_string()],
        }];
        let report = evaluate_guard(true, &processes, "test", Vec::new());
        assert!(!report.clean_game);
        assert!(report.hlae_detected);
        assert!(report.require_clean_game);
        assert!(report.best_effort);
        assert!(report.detected.iter().any(|d| d.kind == "process"));
        assert!(report.detected.iter().any(|d| d.kind == "cmdline"));
        assert!(report.detected.iter().any(|d| d.kind == "module"));
        assert!(!report.limitations.is_empty());
        assert!(report.checked_at_ms > 0);
    }

    #[test]
    fn ignores_unrelated_shell_cmdline_that_mentions_hlae_text() {
        let processes = vec![ProcessInfo {
            pid: 7,
            name: "bash".to_string(),
            cmdline: Some("bash -c grep -i hlae.exe notes.txt".to_string()),
            modules: vec![],
        }];
        let report = evaluate_guard(true, &processes, "test", Vec::new());
        assert!(report.clean_game);
        let wine = vec![ProcessInfo {
            pid: 8,
            name: "wine64-preloader".to_string(),
            cmdline: Some("wine64-preloader Z:/tools/HLAE.exe".to_string()),
            modules: vec![],
        }];
        let report = evaluate_guard(true, &wine, "test", Vec::new());
        assert!(report.hlae_detected);
        assert!(report.detected.iter().any(|d| d.kind == "cmdline"));
    }

    #[test]
    fn detects_injected_module_in_other_process() {
        let processes = vec![ProcessInfo {
            pid: 100,
            name: "cs2.exe".to_string(),
            cmdline: Some("cs2.exe -steam".to_string()),
            modules: vec!["AfxHookSource.dll".to_string()],
        }];
        let report = evaluate_guard(true, &processes, "test", Vec::new());
        assert!(report.hlae_detected);
        assert!(report.detected.iter().any(|d| d.kind == "module"));
    }

    #[test]
    fn clean_snapshot_passes_even_when_guard_optional() {
        let processes = vec![
            ProcessInfo {
                pid: 1,
                name: "obs64.exe".to_string(),
                cmdline: Some("obs64.exe --portable".to_string()),
                modules: vec!["obs-websocket.dll".to_string()],
            },
            ProcessInfo {
                pid: 2,
                name: "cs2.exe".to_string(),
                cmdline: Some("cs2.exe -novid".to_string()),
                modules: vec!["engine2.dll".to_string()],
            },
        ];
        let required = evaluate_guard(true, &processes, "test", Vec::new());
        assert!(required.clean_game);
        assert!(!required.hlae_detected);
        assert!(required.require_clean_game);
        let optional = evaluate_guard(false, &processes, "test", Vec::new());
        assert!(optional.clean_game);
        assert!(!optional.require_clean_game);
    }

    #[test]
    fn host_scan_returns_report_with_limitations() {
        let report = run_guard(true);
        assert!(report.best_effort);
        assert!(!report.method.is_empty());
        assert!(!report.limitations.is_empty());
        assert_eq!(report.clean_game, !report.hlae_detected);
    }
}
