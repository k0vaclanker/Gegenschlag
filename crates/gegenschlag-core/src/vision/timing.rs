//! Pure capture-trigger debounce, burst and backoff state machines.
//!
//! These replace hardcoded polling/sleep heuristics from the old prototype:
//! they contain no clocks, timers, async or OS capture dependencies. Callers
//! feed monotonic millisecond timestamps and receive deterministic events.

use serde::{Deserialize, Serialize};

/// Tab/scoreboard hold detector configuration.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TabHoldConfig {
    /// Minimum continuous hold before the scoreboard overlay is considered
    /// open (old prototype used 500 ms).
    pub min_hold_ms: u64,
    /// Release debounce to avoid rapid release/press flicker re-triggering.
    pub release_debounce_ms: u64,
    /// Maximum accepted hold (longer holds are still active but flagged).
    pub max_hold_ms: u64,
    /// Minimum time between two scoreboard-open events (accidental double
    /// gesture). Set to 0 to allow immediate re-arm on release.
    pub cooldown_ms: u64,
}

impl Default for TabHoldConfig {
    fn default() -> Self {
        Self {
            min_hold_ms: 500,
            release_debounce_ms: 80,
            max_hold_ms: 30_000,
            cooldown_ms: 300,
        }
    }
}

/// Output of one [`TabHoldDetector::update`] step.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TabHoldOutput {
    /// True only on the transition that opens the scoreboard overlay.
    pub opened: bool,
    /// True on the transition that closes the scoreboard overlay.
    pub closed: bool,
    /// True while the overlay is considered open.
    pub active: bool,
    /// Hold duration in milliseconds when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_ms: Option<u64>,
    /// Whether the hold exceeded `max_hold_ms`.
    #[serde(default)]
    pub exceeded_max: bool,
    /// Non-fatal warnings (clock regression, release before threshold).
    #[serde(default)]
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
enum HoldPhase {
    #[default]
    Idle,
    Held {
        since_ms: u64,
        fired: bool,
    },
    Releasing {
        since_ms: u64,
    },
}

/// Debounced TAB-hold scoreboard detector (pure state machine).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TabHoldDetector {
    config: TabHoldConfig,
    phase: HoldPhase,
    last_tick_ms: u64,
    last_fired_ms: Option<u64>,
}

impl TabHoldDetector {
    /// Create with the built-in defaults.
    pub fn new() -> Self {
        Self::with_config(TabHoldConfig::default())
    }

    /// Create with explicit configuration.
    pub fn with_config(config: TabHoldConfig) -> Self {
        Self {
            config,
            phase: HoldPhase::Idle,
            last_tick_ms: 0,
            last_fired_ms: None,
        }
    }

    /// Current configuration.
    pub fn config(&self) -> &TabHoldConfig {
        &self.config
    }

    /// Whether the scoreboard is currently considered open.
    pub fn is_active(&self) -> bool {
        matches!(self.phase, HoldPhase::Held { fired: true, .. })
    }

    /// Advance the state machine with the current TAB key state.
    ///
    /// `now_ms` is a caller-supplied monotonic timestamp. Non-monotonic inputs
    /// are clamped to the previous timestamp with a one-time warning so a
    /// clock jump can neither fire nor extend a hold spuriously.
    pub fn update(&mut self, pressed: bool, now_ms: u64) -> TabHoldOutput {
        let mut warnings = Vec::new();
        let mut now = now_ms;
        if now_ms < self.last_tick_ms {
            warnings.push("non-monotonic timestamp clamped".to_string());
            now = self.last_tick_ms;
        }
        self.last_tick_ms = now;
        let mut out = TabHoldOutput::default();
        match self.phase.clone() {
            HoldPhase::Idle => {
                if pressed {
                    self.phase = HoldPhase::Held {
                        since_ms: now,
                        fired: false,
                    };
                }
            }
            HoldPhase::Held { since_ms, fired } => {
                let held = now.saturating_sub(since_ms);
                if pressed {
                    if !fired {
                        let cooldown_ok = self
                            .last_fired_ms
                            .map(|last| now.saturating_sub(last) >= self.config.cooldown_ms)
                            .unwrap_or(true);
                        if held >= self.config.min_hold_ms && cooldown_ok {
                            self.phase = HoldPhase::Held {
                                since_ms,
                                fired: true,
                            };
                            self.last_fired_ms = Some(now);
                            out.opened = true;
                            out.active = true;
                            out.held_ms = Some(held);
                        }
                    } else {
                        out.active = true;
                        out.held_ms = Some(held);
                    }
                    if held > self.config.max_hold_ms && !out.exceeded_max {
                        out.exceeded_max = true;
                    }
                } else {
                    self.phase = HoldPhase::Releasing { since_ms: now };
                    if fired {
                        self.phase = HoldPhase::Idle;
                        out.closed = true;
                    } else {
                        warnings.push(format!(
                            "tab released before {}ms hold threshold ({}ms)",
                            self.config.min_hold_ms, held
                        ));
                    }
                }
            }
            HoldPhase::Releasing { since_ms } => {
                if pressed {
                    // Re-press during release debounce: treat as continuation
                    // (still requires full min_hold from original press).
                    self.phase = HoldPhase::Held {
                        since_ms: since_ms.saturating_sub(self.config.release_debounce_ms),
                        fired: false,
                    };
                } else if now.saturating_sub(since_ms) >= self.config.release_debounce_ms {
                    self.phase = HoldPhase::Idle;
                }
            }
        }
        out.warnings = warnings;
        out
    }
}

impl Default for TabHoldDetector {
    fn default() -> Self {
        Self::new()
    }
}

/// Capture burst trigger kind.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum BurstTrigger {
    /// Periodic timed capture.
    Timed,
    /// GSI phase/round transition.
    Transition,
    /// Manual screenshot request.
    Manual,
    /// Scoreboard TAB-hold.
    ScoreboardHold,
}

/// Bounded burst capture scheduler configuration.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CaptureBurstConfig {
    /// Frames desired per triggered burst.
    pub burst_frames: u32,
    /// Spacing between burst frames.
    pub burst_interval_ms: u64,
    /// Minimum spacing between trigger starts (rate limiting).
    pub min_trigger_spacing_ms: u64,
}

impl Default for CaptureBurstConfig {
    fn default() -> Self {
        Self {
            burst_frames: 2,
            burst_interval_ms: 250,
            min_trigger_spacing_ms: 1000,
        }
    }
}

/// Pure bounded burst scheduler (no timers; drive with `trigger` and `tick`).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CaptureBurstScheduler {
    /// Configuration.
    pub config: CaptureBurstConfig,
    /// Remaining frames in the current burst.
    pub remaining: u32,
    /// Timestamp of the next due frame.
    pub next_due_ms: Option<u64>,
    /// Timestamp of the last accepted trigger.
    pub last_trigger_ms: Option<u64>,
    /// Trigger kind of the active burst.
    pub active_trigger: Option<BurstTrigger>,
    /// Number of triggers rejected by rate limiting.
    pub rate_limited: u64,
}

impl CaptureBurstScheduler {
    /// Create with explicit config.
    pub fn with_config(config: CaptureBurstConfig) -> Self {
        Self {
            config,
            ..Self::default()
        }
    }

    /// Request a burst at `now_ms`. Returns true when accepted.
    pub fn trigger(&mut self, kind: BurstTrigger, now_ms: u64) -> bool {
        if self.config.burst_frames == 0 {
            return false;
        }
        let spacing_ok = self
            .last_trigger_ms
            .map(|last| now_ms.saturating_sub(last) >= self.config.min_trigger_spacing_ms)
            .unwrap_or(true);
        if !spacing_ok {
            self.rate_limited = self.rate_limited.saturating_add(1);
            return false;
        }
        self.last_trigger_ms = Some(now_ms);
        self.active_trigger = Some(kind);
        self.remaining = self.config.burst_frames;
        self.next_due_ms = Some(now_ms);
        true
    }

    /// Tick at `now_ms`; returns how many frames are due now (0..=remaining).
    pub fn tick(&mut self, now_ms: u64) -> u32 {
        let mut due = 0;
        while self.remaining > 0 {
            match self.next_due_ms {
                Some(next) if now_ms >= next => {
                    due += 1;
                    self.remaining -= 1;
                    self.next_due_ms = Some(next.saturating_add(self.config.burst_interval_ms));
                }
                _ => break,
            }
        }
        if self.remaining == 0 {
            self.next_due_ms = None;
            self.active_trigger = None;
        }
        due
    }

    /// Whether a burst is still scheduled.
    pub fn is_active(&self) -> bool {
        self.remaining > 0
    }
}

/// Exponential capture-failure backoff (capped, deterministic).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CaptureBackoff {
    /// Consecutive failures.
    pub failures: u32,
    /// Initial delay.
    pub base_delay_ms: u64,
    /// Maximum delay.
    pub max_delay_ms: u64,
}

impl Default for CaptureBackoff {
    fn default() -> Self {
        Self {
            failures: 0,
            base_delay_ms: 100,
            max_delay_ms: 5_000,
        }
    }
}

impl CaptureBackoff {
    /// Record a failure and return the next delay.
    pub fn record_failure(&mut self) -> u64 {
        self.failures = self.failures.saturating_add(1);
        let shift = (self.failures - 1).min(16);
        let factor = 1u64.checked_shl(shift).unwrap_or(u64::MAX);
        self.base_delay_ms
            .saturating_mul(factor)
            .min(self.max_delay_ms)
    }

    /// Reset after success.
    pub fn record_success(&mut self) {
        self.failures = 0;
    }

    /// Delay for the current failure count without mutating.
    pub fn current_delay_ms(&self) -> u64 {
        if self.failures == 0 {
            0
        } else {
            let shift = (self.failures - 1).min(16);
            let factor = 1u64.checked_shl(shift).unwrap_or(u64::MAX);
            self.base_delay_ms
                .saturating_mul(factor)
                .min(self.max_delay_ms)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tab_hold_fires_once_after_threshold_and_rearms_on_release() {
        let mut d = TabHoldDetector::new();
        assert!(!d.update(true, 0).opened);
        let out = d.update(true, 499);
        assert!(!out.opened);
        let out = d.update(true, 500);
        assert!(out.opened && out.active);
        assert_eq!(out.held_ms, Some(500));
        let out = d.update(true, 900);
        assert!(!out.opened && out.active);
        let out = d.update(false, 950);
        assert!(out.closed && !out.active);
        // Cooldown (300ms from 500) has elapsed by 1000ms.
        assert!(!d.update(true, 1000).opened);
        assert!(d.update(true, 1500).opened);
    }

    #[test]
    fn short_tap_never_opens_and_cooldown_is_enforced() {
        let mut d = TabHoldDetector::with_config(TabHoldConfig {
            cooldown_ms: 1_000,
            ..TabHoldConfig::default()
        });
        d.update(true, 0);
        let out = d.update(false, 200);
        assert!(!out.opened && !out.active);
        assert!(out.warnings.iter().any(|w| w.contains("before")));
        // Fresh detector: fire, release, immediate re-press; threshold reaches
        // at 1020ms relative to original press but cooldown blocks until
        // 1500ms after the first fire.
        let mut d = TabHoldDetector::with_config(TabHoldConfig {
            cooldown_ms: 1_000,
            ..TabHoldConfig::default()
        });
        d.update(true, 0);
        assert!(d.update(true, 500).opened);
        let close = d.update(false, 510);
        assert!(close.closed);
        d.update(true, 520);
        let suppressed = d.update(true, 1020);
        assert!(!suppressed.opened, "cooldown should suppress second open");
        assert!(d.update(true, 1500).opened);
    }

    #[test]
    fn clock_regression_warns_and_does_not_fire() {
        let mut d = TabHoldDetector::new();
        d.update(true, 1000);
        let out = d.update(true, 900);
        assert!(!out.opened);
        assert!(out.warnings.iter().any(|w| w.contains("non-monotonic")));
        assert!(d.update(true, 1500).opened);
    }

    #[test]
    fn capture_burst_is_bounded_and_rate_limited() {
        let mut s = CaptureBurstScheduler::with_config(CaptureBurstConfig {
            burst_frames: 3,
            burst_interval_ms: 200,
            min_trigger_spacing_ms: 1000,
        });
        assert!(s.trigger(BurstTrigger::Transition, 0));
        assert!(!s.trigger(BurstTrigger::Manual, 100));
        assert_eq!(s.rate_limited, 1);
        assert_eq!(s.tick(0), 1);
        assert_eq!(s.tick(199), 0);
        assert_eq!(s.tick(200), 1);
        assert_eq!(s.tick(1000), 1);
        assert!(!s.is_active());
        assert!(s.trigger(BurstTrigger::ScoreboardHold, 1000));
    }

    #[test]
    fn backoff_is_exponential_and_capped() {
        let mut b = CaptureBackoff::default();
        assert_eq!(b.record_failure(), 100);
        assert_eq!(b.record_failure(), 200);
        assert_eq!(b.record_failure(), 400);
        for _ in 0..20 {
            b.record_failure();
        }
        assert_eq!(b.current_delay_ms(), 5_000);
        b.record_success();
        assert_eq!(b.failures, 0);
        assert_eq!(b.current_delay_ms(), 0);
    }
}
