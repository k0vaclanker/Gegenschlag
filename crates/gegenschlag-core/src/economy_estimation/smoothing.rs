//! Post-match (non-causal) team-economy smoothing over saved rounds.
//!
//! The causal particle filter estimates each round from evidence up to that
//! round. After a match/session is complete, sparse noisy scoreboard snapshots
//! and exact round income rules can be used to refine earlier rounds between
//! snapshots. This module implements a deterministic, versioned dynamic
//! programming / MAP grid smoother for **team-level** cash trajectories:
//!
//! - State `s_r` is the team's end-of-round cash (sum of 5 players).
//! - Hidden freeze-time spend is `pre_r + income_r - post_r` with
//!   `pre_r = s_{r-1}` (or a half/OT reset start), `post_r = s_r - income_r`.
//! - Transition prior `P(spend_r | pre_r)` is a truncated Gaussian over
//!   `spend/pre` ratio supplied per round by the caller (e.g. causal estimator
//!   or calibrated static/behavior prior).
//! - Observations are optional noisy team post-buy snapshots with Gaussian
//!   noise.
//! - Half/OT resets split the sequence into independent segments (they break
//!   temporal coupling); future observations within a segment influence
//!   earlier rounds via forward-backward smoothing.
//!
//! Outputs are explicitly marked `post_match: true`/non-causal and carry
//! interval bounds and assumptions. The smoother is a separate API from
//! causal live estimation and does not mutate live state. Per-player $16k
//! caps are approximated by a team-level $80k cap and exact per-player
//! kill-award attribution is replaced by caller-supplied team income.

use serde::{Deserialize, Serialize};

/// Smoothing method label.
pub const SMOOTHING_METHOD: &str = "team_grid_map_smoother_v1";
/// Smoothing version label.
pub const SMOOTHING_VERSION: &str = "economy-postmatch-smoothing-2025.12.1";
/// Default nominal interval coverage (10th-90th posterior quantiles).
pub const SMOOTHING_INTERVAL_NOMINAL_COVERAGE: f64 = 0.8;

/// Player-aware particle smoothing method label.
pub const PLAYER_SMOOTHING_METHOD: &str = "player_particle_smoother_v1";
/// Player-aware particle smoothing version label.
pub const PLAYER_SMOOTHING_VERSION: &str = "economy-postmatch-player-smoothing-2025.12.1";
/// Factored independent-player grid smoothing method label (used when
/// per-player observations are supplied).
pub const PLAYER_FACTORED_SMOOTHING_METHOD: &str = "player_factored_grid_smoother_v1";
/// Factored independent-player grid smoothing version label.
pub const PLAYER_FACTORED_SMOOTHING_VERSION: &str = "economy-postmatch-player-factored-2025.12.1";
/// Default forward particle count for player-aware smoothing.
pub const DEFAULT_PLAYER_PARTICLES: usize = 256;
/// Default backward trajectory count for player-aware smoothing.
pub const DEFAULT_PLAYER_TRAJECTORIES: usize = 256;
/// Default per-player money cap (matches CS2 `$16,000`).
pub const DEFAULT_PLAYER_CASH_CAP: f64 = 16_000.0;
/// Default deterministic seed for the player-aware smoother.
pub const DEFAULT_PLAYER_SEED: u64 = 0x4745_4745_4E53;

/// One player's per-round smoothing input (optional player-aware path).
///
/// When every round supplies a non-empty `players` list, [`smooth_team_rounds`]
/// dispatches to the deterministic player-aware particle smoother, which
/// enforces exact per-player `$16,000` caps, per-player income/attribution and
/// per-player observations/priors while coupling players through team-level
/// snapshots and priors.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct PlayerSmoothingRoundInput {
    /// Optional stable player/SteamID key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub player_id: Option<String>,
    /// Optional display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Expected deterministic player round income before the money cap.
    pub income: f64,
    /// Optional uncertainty (std dev) on player income.
    #[serde(default)]
    pub income_sigma: f64,
    /// Exact per-player pre-buy cash when this round resets the economy
    /// (half/OT start, e.g. `800`/`12500`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_reset: Option<f64>,
    /// Optional noisy observed player post-buy cash snapshot at freeze end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_post_buy: Option<f64>,
    /// Standard deviation (dollars) of the player post-buy observation.
    #[serde(default)]
    pub observation_sigma: f64,
    /// Prior mean spend ratio `spend/pre` in `0..=1` for this player.
    pub spend_ratio_mean: f64,
    /// Prior std dev of the player spend ratio (`> 0`).
    pub spend_ratio_sigma: f64,
    /// Optional absolute player spend std-dev floor (dollars).
    #[serde(default)]
    pub spend_sigma_floor: f64,
    /// Optional causal prior on player pre-buy cash for this round.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_buy_prior: Option<f64>,
    /// Standard deviation of `pre_buy_prior` (`> 0` when supplied).
    #[serde(default)]
    pub pre_buy_prior_sigma: f64,
    /// Optional causal prior on player post-buy cash (pseudo-observation).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post_buy_prior: Option<f64>,
    /// Standard deviation of `post_buy_prior` (`> 0` when supplied).
    #[serde(default)]
    pub post_buy_prior_sigma: f64,
}

/// One round's smoothing input for a team (non-causal post-match path).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SmoothingRoundInput {
    /// Round number.
    pub round: u32,
    /// Expected deterministic team round income between post-buy and next
    /// pre-buy (sum over five players; excludes freeze-time spend).
    pub team_income: f64,
    /// Optional uncertainty (std dev) on `team_income`.
    #[serde(default)]
    pub income_sigma: f64,
    /// Half/OT start exact team pre-buy total when this round resets the
    /// economy (`$800*5` regulation / `$12,500*5` overtime). Breaks temporal
    /// coupling from previous rounds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_reset: Option<f64>,
    /// Optional noisy observed team post-buy cash snapshot at freeze end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub observed_post_buy: Option<f64>,
    /// Standard deviation (dollars) of the post-buy observation.
    #[serde(default)]
    pub observation_sigma: f64,
    /// Prior mean spend ratio `spend/pre` in `0..=1`.
    pub spend_ratio_mean: f64,
    /// Prior std dev of the spend ratio (`> 0`).
    pub spend_ratio_sigma: f64,
    /// Optional absolute spend std-dev floor (dollars).
    #[serde(default)]
    pub spend_sigma_floor: f64,
    /// Optional causal prior on team pre-buy cash for this round (e.g. from
    /// the causal particle filter). Non-causal post-match callers may feed
    /// causal estimates as priors; outputs stay marked `post_match`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pre_buy_prior: Option<f64>,
    /// Standard deviation (dollars) of `pre_buy_prior` (`> 0` when supplied).
    #[serde(default)]
    pub pre_buy_prior_sigma: f64,
    /// Optional causal prior on team post-buy cash (pseudo-observation).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post_buy_prior: Option<f64>,
    /// Standard deviation (dollars) of `post_buy_prior` (`> 0` when supplied).
    #[serde(default)]
    pub post_buy_prior_sigma: f64,
    /// Optional per-player inputs for this round. When supplied on every round
    /// the smoother uses the player-aware particle path with exact per-player
    /// caps/income/attribution; otherwise the team grid DP is used.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub players: Vec<PlayerSmoothingRoundInput>,
}

/// Smoother configuration (deterministic grid).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct TeamSmoothingConfig {
    /// Grid resolution in dollars (default 250).
    pub grid_step: f64,
    /// Maximum team cash state (default `$16,000 * 5 = $80,000`).
    pub max_cash: f64,
    /// Lower posterior quantile (default 0.1).
    pub interval_low_quantile: f64,
    /// Upper posterior quantile (default 0.9).
    pub interval_high_quantile: f64,
    /// Optional initial pre-buy prior mean when the sequence does not start at
    /// a half/OT reset.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub initial_pre_mean: Option<f64>,
    /// Standard deviation of the optional initial pre-buy prior (dollars).
    #[serde(default = "default_initial_pre_sigma")]
    pub initial_pre_sigma: f64,
    /// Apply the versioned smoothing interval conformal calibration fixture
    /// to emitted bands (default true).
    #[serde(default = "default_true_calibration")]
    pub use_interval_calibration: bool,
    /// Optional smoothing interval calibration override (None uses the
    /// embedded committed fixture when `use_interval_calibration` is true).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interval_calibration: Option<super::smoothing_calibration::SmoothingIntervalCalibration>,
    /// Forward particle count for the player-aware smoother (16..=4096).
    #[serde(default = "default_player_particles")]
    pub player_particles: usize,
    /// Backward trajectory count for the player-aware smoother (16..=4096).
    #[serde(default = "default_player_trajectories")]
    pub player_trajectories: usize,
    /// Exact per-player money cap (default `$16,000`).
    #[serde(default = "default_player_cash_cap")]
    pub player_cash_cap: f64,
    /// Deterministic RNG seed for the player-aware smoother.
    #[serde(default = "default_player_seed")]
    pub player_seed: u64,
}

fn default_true_calibration() -> bool {
    true
}

fn default_initial_pre_sigma() -> f64 {
    8000.0
}

fn default_player_particles() -> usize {
    DEFAULT_PLAYER_PARTICLES
}

fn default_player_trajectories() -> usize {
    DEFAULT_PLAYER_TRAJECTORIES
}

fn default_player_cash_cap() -> f64 {
    DEFAULT_PLAYER_CASH_CAP
}

fn default_player_seed() -> u64 {
    DEFAULT_PLAYER_SEED
}

impl Default for TeamSmoothingConfig {
    fn default() -> Self {
        Self {
            grid_step: 250.0,
            max_cash: 80_000.0,
            interval_low_quantile: 0.1,
            interval_high_quantile: 0.9,
            initial_pre_mean: None,
            initial_pre_sigma: default_initial_pre_sigma(),
            use_interval_calibration: true,
            interval_calibration: None,
            player_particles: DEFAULT_PLAYER_PARTICLES,
            player_trajectories: DEFAULT_PLAYER_TRAJECTORIES,
            player_cash_cap: DEFAULT_PLAYER_CASH_CAP,
            player_seed: DEFAULT_PLAYER_SEED,
        }
    }
}

/// Smoothed point + interval band in dollars.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SmoothingBand {
    /// Posterior mean/point estimate.
    pub point: f64,
    /// Lower interval bound.
    pub low: f64,
    /// Upper interval bound.
    pub high: f64,
}

impl SmoothingBand {
    fn from_weighted(mut samples: Vec<(f64, f64)>, low_q: f64, high_q: f64) -> Self {
        samples.retain(|(value, weight)| value.is_finite() && weight.is_finite() && *weight > 0.0);
        if samples.is_empty() {
            return Self::default();
        }
        let total: f64 = samples.iter().map(|(_, w)| *w).sum();
        if total <= 0.0 || !total.is_finite() {
            return Self::default();
        }
        let point = samples.iter().map(|(v, w)| v * w).sum::<f64>() / total;
        samples.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
        let quantile = |q: f64| -> f64 {
            let target = q.clamp(0.0, 1.0) * total;
            let mut acc = 0.0;
            for (value, weight) in &samples {
                acc += weight;
                if acc >= target {
                    return *value;
                }
            }
            samples.last().map(|(v, _)| *v).unwrap_or(point)
        };
        let low = quantile(low_q).min(point);
        let high = quantile(high_q).max(point);
        Self { point, low, high }
    }
}

fn clamp_band_to_max(band: &mut SmoothingBand, max_value: f64) {
    if !max_value.is_finite() || max_value <= 0.0 {
        return;
    }
    if !band.point.is_finite() || !band.low.is_finite() || !band.high.is_finite() {
        return;
    }
    band.point = band.point.clamp(0.0, max_value);
    band.low = band.low.clamp(0.0, band.point.min(max_value));
    band.high = band.high.clamp(band.point.min(max_value), max_value);
}

fn apply_player_mode_calibration(
    calibration: &super::smoothing_calibration::SmoothingIntervalCalibration,
    round: &mut SmoothedTeamRound,
) {
    let evidence = round.evidence_class.clone();
    let state_prior = round.state_prior;
    let mut changed = false;
    changed |= calibration.apply_band(
        &evidence,
        state_prior,
        super::smoothing_calibration::TARGET_PLAYER_TEAM_PRE,
        &mut round.pre_buy_money,
    );
    changed |= calibration.apply_band(
        &evidence,
        state_prior,
        super::smoothing_calibration::TARGET_PLAYER_TEAM_POST,
        &mut round.post_buy_money,
    );
    changed |= calibration.apply_band(
        &evidence,
        state_prior,
        super::smoothing_calibration::TARGET_PLAYER_TEAM_SPENT,
        &mut round.spent,
    );
    changed |= calibration.apply_band(
        &evidence,
        state_prior,
        super::smoothing_calibration::TARGET_PLAYER_TEAM_END_CASH,
        &mut round.end_cash,
    );
    for player in &mut round.players {
        changed |= calibration.apply_band(
            &evidence,
            state_prior,
            super::smoothing_calibration::TARGET_PLAYER_PRE,
            &mut player.pre_buy_money,
        );
        changed |= calibration.apply_band(
            &evidence,
            state_prior,
            super::smoothing_calibration::TARGET_PLAYER_POST,
            &mut player.post_buy_money,
        );
        changed |= calibration.apply_band(
            &evidence,
            state_prior,
            super::smoothing_calibration::TARGET_PLAYER_SPENT,
            &mut player.spent,
        );
        changed |= calibration.apply_band(
            &evidence,
            state_prior,
            super::smoothing_calibration::TARGET_PLAYER_END_CASH,
            &mut player.end_cash,
        );
    }
    if changed {
        round.interval_nominal_coverage = calibration.target_coverage;
        let note = format!(
            "smoothing interval calibrated by {} evidence {} state_prior {} (targets player/team aggregates)",
            calibration.version, evidence, state_prior
        );
        if !round.assumptions.iter().any(|a| a == &note) {
            round.assumptions.push(note);
        }
    }
}

fn clamp_team_and_player_bands(round: &mut SmoothedTeamRound, team_max: f64, player_max: f64) {
    clamp_band_to_max(&mut round.pre_buy_money, team_max);
    clamp_band_to_max(&mut round.post_buy_money, team_max);
    clamp_band_to_max(&mut round.spent, team_max);
    clamp_band_to_max(&mut round.end_cash, team_max);
    for player in &mut round.players {
        clamp_band_to_max(&mut player.pre_buy_money, player_max);
        clamp_band_to_max(&mut player.post_buy_money, player_max);
        clamp_band_to_max(&mut player.spent, player_max);
        clamp_band_to_max(&mut player.end_cash, player_max);
    }
}

/// One smoothed team round result (post-match/non-causal).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SmoothedTeamRound {
    /// Round number.
    pub round: u32,
    /// Team pre-buy cash (before freeze purchases).
    pub pre_buy_money: SmoothingBand,
    /// Team post-buy cash (after freeze purchases).
    pub post_buy_money: SmoothingBand,
    /// Team freeze-time spend.
    pub spent: SmoothingBand,
    /// Team end-of-round cash (before next round reset).
    pub end_cash: SmoothingBand,
    /// Observed team income used in the recurrence.
    pub team_income: f64,
    /// True when a direct post-buy snapshot was supplied for this round.
    pub has_observation: bool,
    /// Always true for this post-match smoother; separates from causal live
    /// estimates.
    pub post_match: bool,
    /// Causal/live estimate flag (always false).
    pub causal: bool,
    /// Method label.
    pub method: String,
    /// Version label.
    pub version: String,
    /// Nominal interval coverage.
    pub interval_nominal_coverage: f64,
    /// Observable evidence class for this round (`prior_only`, `observed`, or
    /// `interpolated` within its half/OT segment).
    #[serde(default)]
    pub evidence_class: String,
    /// Whether a causal pre/post state prior was supplied for this round.
    #[serde(default)]
    pub state_prior: bool,
    /// Assumptions.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub assumptions: Vec<String>,
    /// Per-player smoothed bands (only for the player-aware smoother).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub players: Vec<SmoothedPlayerRound>,
    /// True when exact per-player caps/income/attribution were enforced.
    #[serde(default)]
    pub exact_player_caps: bool,
}

/// One player's smoothed round bands (player-aware post-match smoother).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct SmoothedPlayerRound {
    /// Optional stable player/SteamID key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub player_id: Option<String>,
    /// Optional display name.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// Player pre-buy cash band.
    pub pre_buy_money: SmoothingBand,
    /// Player post-buy cash band.
    pub post_buy_money: SmoothingBand,
    /// Player freeze-time spend band.
    pub spent: SmoothingBand,
    /// Player end-of-round cash band after income and exact `$16k` cap.
    pub end_cash: SmoothingBand,
    /// Expected player round income used in the recurrence.
    pub income: f64,
    /// True when this entry is a synthesized unknown roster slot (no
    /// observed player id/name; anonymous prior/income/cap placeholder).
    #[serde(default)]
    pub unknown_slot: bool,
    /// True when a direct per-player post-buy snapshot was supplied.
    #[serde(default)]
    pub has_observation: bool,
}

/// Smoother error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SmoothingError {
    /// Invalid input/config.
    InvalidInput(String),
}

impl std::fmt::Display for SmoothingError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::InvalidInput(message) => write!(f, "{message}"),
        }
    }
}

impl std::error::Error for SmoothingError {}

fn validate(
    inputs: &[SmoothingRoundInput],
    config: &TeamSmoothingConfig,
) -> Result<(), SmoothingError> {
    if inputs.is_empty() {
        return Err(SmoothingError::InvalidInput(
            "smoothing inputs must not be empty".to_string(),
        ));
    }
    if !config.grid_step.is_finite() || config.grid_step <= 0.0 {
        return Err(SmoothingError::InvalidInput(
            "gridStep must be finite and > 0".to_string(),
        ));
    }
    if !config.max_cash.is_finite() || config.max_cash < config.grid_step {
        return Err(SmoothingError::InvalidInput(
            "maxCash must be finite and >= gridStep".to_string(),
        ));
    }
    if !config.interval_low_quantile.is_finite()
        || !config.interval_high_quantile.is_finite()
        || !(0.0..=1.0).contains(&config.interval_low_quantile)
        || !(0.0..=1.0).contains(&config.interval_high_quantile)
        || config.interval_low_quantile >= config.interval_high_quantile
    {
        return Err(SmoothingError::InvalidInput(
            "interval quantiles must be finite with 0 <= low < high <= 1".to_string(),
        ));
    }
    if let Some(mean) = config.initial_pre_mean {
        if !mean.is_finite() || mean < 0.0 {
            return Err(SmoothingError::InvalidInput(
                "initialPreMean must be finite and >= 0".to_string(),
            ));
        }
    }
    if !config.initial_pre_sigma.is_finite() || config.initial_pre_sigma <= 0.0 {
        return Err(SmoothingError::InvalidInput(
            "initialPreSigma must be finite and > 0".to_string(),
        ));
    }
    if config.player_particles < 16 || config.player_particles > 4096 {
        return Err(SmoothingError::InvalidInput(
            "playerParticles must be in 16..=4096".to_string(),
        ));
    }
    if config.player_trajectories < 16 || config.player_trajectories > 4096 {
        return Err(SmoothingError::InvalidInput(
            "playerTrajectories must be in 16..=4096".to_string(),
        ));
    }
    if !config.player_cash_cap.is_finite() || config.player_cash_cap <= 0.0 {
        return Err(SmoothingError::InvalidInput(
            "playerCashCap must be finite and > 0".to_string(),
        ));
    }
    let player_mode = inputs.iter().any(|input| !input.players.is_empty());
    let mut first_player_keys: Vec<Option<String>> = Vec::new();
    let mut prev_round = None;
    for (idx, input) in inputs.iter().enumerate() {
        if let Some(prev) = prev_round {
            if input.round <= prev {
                return Err(SmoothingError::InvalidInput(format!(
                    "rounds must be strictly increasing (input {idx} round {} after {prev})",
                    input.round
                )));
            }
        }
        prev_round = Some(input.round);
        if !input.team_income.is_finite() {
            return Err(SmoothingError::InvalidInput(format!(
                "round {} teamIncome must be finite",
                input.round
            )));
        }
        if !input.income_sigma.is_finite() || input.income_sigma < 0.0 {
            return Err(SmoothingError::InvalidInput(format!(
                "round {} incomeSigma must be finite and >= 0",
                input.round
            )));
        }
        if let Some(prior) = input.pre_buy_prior {
            if !prior.is_finite() || prior < 0.0 {
                return Err(SmoothingError::InvalidInput(format!(
                    "round {} preBuyPrior must be finite and >= 0",
                    input.round
                )));
            }
            if !input.pre_buy_prior_sigma.is_finite() || input.pre_buy_prior_sigma <= 0.0 {
                return Err(SmoothingError::InvalidInput(format!(
                    "round {} preBuyPriorSigma must be finite and > 0 when preBuyPrior is set",
                    input.round
                )));
            }
        }
        if let Some(prior) = input.post_buy_prior {
            if !prior.is_finite() || prior < 0.0 {
                return Err(SmoothingError::InvalidInput(format!(
                    "round {} postBuyPrior must be finite and >= 0",
                    input.round
                )));
            }
            if !input.post_buy_prior_sigma.is_finite() || input.post_buy_prior_sigma <= 0.0 {
                return Err(SmoothingError::InvalidInput(format!(
                    "round {} postBuyPriorSigma must be finite and > 0 when postBuyPrior is set",
                    input.round
                )));
            }
        }
        if let Some(reset) = input.pre_reset {
            if !reset.is_finite() || reset < 0.0 || reset > config.max_cash {
                return Err(SmoothingError::InvalidInput(format!(
                    "round {} preReset must be in 0..=maxCash",
                    input.round
                )));
            }
        }
        if let Some(obs) = input.observed_post_buy {
            if !obs.is_finite() || obs < 0.0 {
                return Err(SmoothingError::InvalidInput(format!(
                    "round {} observedPostBuy must be finite and >= 0",
                    input.round
                )));
            }
            if !input.observation_sigma.is_finite() || input.observation_sigma <= 0.0 {
                return Err(SmoothingError::InvalidInput(format!(
                    "round {} observationSigma must be finite and > 0 when an observation is supplied",
                    input.round
                )));
            }
        }
        if !input.spend_ratio_mean.is_finite() || !(0.0..=1.0).contains(&input.spend_ratio_mean) {
            return Err(SmoothingError::InvalidInput(format!(
                "round {} spendRatioMean must be in 0..=1",
                input.round
            )));
        }
        if !input.spend_ratio_sigma.is_finite() || input.spend_ratio_sigma <= 0.0 {
            return Err(SmoothingError::InvalidInput(format!(
                "round {} spendRatioSigma must be finite and > 0",
                input.round
            )));
        }
        if !input.spend_sigma_floor.is_finite() || input.spend_sigma_floor < 0.0 {
            return Err(SmoothingError::InvalidInput(format!(
                "round {} spendSigmaFloor must be finite and >= 0",
                input.round
            )));
        }
        if player_mode {
            if input.players.is_empty() {
                return Err(SmoothingError::InvalidInput(format!(
                    "round {}: player-aware smoothing requires per-player inputs on every round",
                    input.round
                )));
            }
            if input.players.len() > 5 {
                return Err(SmoothingError::InvalidInput(format!(
                    "round {}: at most 5 players are supported (got {})",
                    input.round,
                    input.players.len()
                )));
            }
            if idx == 0 {
                first_player_keys = input
                    .players
                    .iter()
                    .map(|player| {
                        player
                            .player_id
                            .clone()
                            .or_else(|| player.name.clone())
                            .filter(|key| !key.is_empty())
                    })
                    .collect();
            } else if input.players.len() != first_player_keys.len() {
                return Err(SmoothingError::InvalidInput(format!(
                    "round {}: player count {} differs from first round {}",
                    input.round,
                    input.players.len(),
                    first_player_keys.len()
                )));
            }
            for (p_idx, player) in input.players.iter().enumerate() {
                let context = format!("round {} player {}", input.round, p_idx);
                if !player.income.is_finite() {
                    return Err(SmoothingError::InvalidInput(format!(
                        "{context} income must be finite"
                    )));
                }
                if !player.income_sigma.is_finite() || player.income_sigma < 0.0 {
                    return Err(SmoothingError::InvalidInput(format!(
                        "{context} incomeSigma must be finite and >= 0"
                    )));
                }
                if let Some(key) = player
                    .player_id
                    .clone()
                    .or_else(|| player.name.clone())
                    .filter(|key| !key.is_empty())
                {
                    if let Some(Some(previous)) = first_player_keys.get(p_idx) {
                        if previous != &key {
                            return Err(SmoothingError::InvalidInput(format!(
                                "{context} identity '{key}' differs from earlier '{previous}' (player order must be consistent)"
                            )));
                        }
                    }
                }
                if let Some(reset) = player.pre_reset {
                    if !reset.is_finite()
                        || reset < 0.0
                        || reset > config.player_cash_cap.max(config.max_cash)
                    {
                        return Err(SmoothingError::InvalidInput(format!(
                            "{context} preReset must be finite and in 0..=max(playerCashCap,maxCash)"
                        )));
                    }
                }
                if let Some(obs) = player.observed_post_buy {
                    if !obs.is_finite() || obs < 0.0 {
                        return Err(SmoothingError::InvalidInput(format!(
                            "{context} observedPostBuy must be finite and >= 0"
                        )));
                    }
                    if !player.observation_sigma.is_finite() || player.observation_sigma <= 0.0 {
                        return Err(SmoothingError::InvalidInput(format!(
                            "{context} observationSigma must be finite and > 0 when supplied"
                        )));
                    }
                }
                if !player.spend_ratio_mean.is_finite()
                    || !(0.0..=1.0).contains(&player.spend_ratio_mean)
                {
                    return Err(SmoothingError::InvalidInput(format!(
                        "{context} spendRatioMean must be in 0..=1"
                    )));
                }
                if !player.spend_ratio_sigma.is_finite() || player.spend_ratio_sigma <= 0.0 {
                    return Err(SmoothingError::InvalidInput(format!(
                        "{context} spendRatioSigma must be finite and > 0"
                    )));
                }
                if !player.spend_sigma_floor.is_finite() || player.spend_sigma_floor < 0.0 {
                    return Err(SmoothingError::InvalidInput(format!(
                        "{context} spendSigmaFloor must be finite and >= 0"
                    )));
                }
                if let Some(prior) = player.pre_buy_prior {
                    if !prior.is_finite() || prior < 0.0 {
                        return Err(SmoothingError::InvalidInput(format!(
                            "{context} preBuyPrior must be finite and >= 0"
                        )));
                    }
                    if !player.pre_buy_prior_sigma.is_finite() || player.pre_buy_prior_sigma <= 0.0
                    {
                        return Err(SmoothingError::InvalidInput(format!(
                            "{context} preBuyPriorSigma must be finite and > 0 when supplied"
                        )));
                    }
                }
                if let Some(prior) = player.post_buy_prior {
                    if !prior.is_finite() || prior < 0.0 {
                        return Err(SmoothingError::InvalidInput(format!(
                            "{context} postBuyPrior must be finite and >= 0"
                        )));
                    }
                    if !player.post_buy_prior_sigma.is_finite()
                        || player.post_buy_prior_sigma <= 0.0
                    {
                        return Err(SmoothingError::InvalidInput(format!(
                            "{context} postBuyPriorSigma must be finite and > 0 when supplied"
                        )));
                    }
                }
            }
        }
    }
    if !player_mode
        && inputs[0].pre_reset.is_none()
        && inputs[0].pre_buy_prior.is_none()
        && config.initial_pre_mean.is_none()
    {
        return Err(SmoothingError::InvalidInput(
            "first round needs preReset, preBuyPrior or config.initialPreMean".to_string(),
        ));
    }
    if player_mode
        && inputs[0].pre_reset.is_none()
        && inputs[0].pre_buy_prior.is_none()
        && config.initial_pre_mean.is_none()
    {
        for (idx, player) in inputs[0].players.iter().enumerate() {
            if player.pre_reset.is_none() && player.pre_buy_prior.is_none() {
                return Err(SmoothingError::InvalidInput(format!(
                    "first round player {idx} needs preReset or preBuyPrior (or team preReset/preBuyPrior/config.initialPreMean)"
                )));
            }
        }
    }
    Ok(())
}

fn logsumexp(values: &[f64]) -> f64 {
    let mut max = f64::NEG_INFINITY;
    for value in values {
        if *value > max {
            max = *value;
        }
    }
    if !max.is_finite() {
        return f64::NEG_INFINITY;
    }
    let sum: f64 = values.iter().map(|v| (v - max).exp()).sum();
    max + sum.ln()
}

struct Grid {
    step: f64,
    values: Vec<f64>,
    n: usize,
}

impl Grid {
    fn new(config: &TeamSmoothingConfig) -> Self {
        let n = (config.max_cash / config.grid_step).floor() as usize + 1;
        let values = (0..n).map(|idx| idx as f64 * config.grid_step).collect();
        Self {
            step: config.grid_step,
            values,
            n,
        }
    }
}

fn log_transition(input: &SmoothingRoundInput, pre: f64, end_cash: f64) -> f64 {
    let spend = pre + input.team_income - end_cash;
    if spend < -1e-6 || spend > pre + 1e-6 || end_cash < -1e-6 {
        return f64::NEG_INFINITY;
    }
    let spend = spend.clamp(0.0, pre.max(0.0));
    let mean_spend = input.spend_ratio_mean.clamp(0.0, 1.0) * pre.max(0.0);
    let sigma_spend = (input.spend_ratio_sigma * pre.max(0.0))
        .max(input.spend_sigma_floor)
        .max(1.0);
    let sigma = (sigma_spend * sigma_spend + input.income_sigma * input.income_sigma).sqrt();
    let sigma = sigma.max(1.0);
    // Include the Gaussian normalizer (-ln sigma); omitting it biases high-pre
    // states upward because wider spend priors have lower density.
    -sigma.ln() - 0.5 * ((spend - mean_spend) / sigma).powi(2)
}

fn log_pre_prior(input: &SmoothingRoundInput, pre: f64) -> f64 {
    if input.pre_reset.is_some() {
        return 0.0;
    }
    match input.pre_buy_prior {
        Some(prior) => {
            let sigma = input.pre_buy_prior_sigma.max(1.0);
            -0.5 * ((pre - prior) / sigma).powi(2)
        }
        None => 0.0,
    }
}

fn emission_log(input: &SmoothingRoundInput, end_cash: f64) -> f64 {
    let post = end_cash - input.team_income;
    if post < -1e-6 {
        return f64::NEG_INFINITY;
    }
    let mut log = 0.0;
    if let Some(obs) = input.observed_post_buy {
        let sigma = input.observation_sigma.max(1.0);
        log += -0.5 * ((post - obs) / sigma).powi(2);
    }
    if let Some(prior) = input.post_buy_prior {
        let sigma = input.post_buy_prior_sigma.max(1.0);
        log += -0.5 * ((post - prior) / sigma).powi(2);
    }
    log
}

fn normalize_log_weights(log_weights: &mut [f64]) -> Vec<f64> {
    let max = log_weights
        .iter()
        .copied()
        .filter(|v| v.is_finite())
        .fold(f64::NEG_INFINITY, f64::max);
    if !max.is_finite() {
        return vec![0.0; log_weights.len()];
    }
    let mut weights: Vec<f64> = log_weights
        .iter()
        .map(|v| if v.is_finite() { (*v - max).exp() } else { 0.0 })
        .collect();
    let sum: f64 = weights.iter().sum();
    if sum > 0.0 && sum.is_finite() {
        for weight in &mut weights {
            *weight /= sum;
        }
    }
    weights
}

#[allow(clippy::type_complexity)]
fn smooth_segment(
    inputs: &[SmoothingRoundInput],
    config: &TeamSmoothingConfig,
    grid: &Grid,
    allow_initial_prior: bool,
    calibration: Option<&super::smoothing_calibration::SmoothingIntervalCalibration>,
) -> Result<Vec<SmoothedTeamRound>, SmoothingError> {
    let m = inputs.len();
    let g = grid.n;
    let low_q = config.interval_low_quantile;
    let high_q = config.interval_high_quantile;
    let segment_observed_count = inputs
        .iter()
        .filter(|input| input.observed_post_buy.is_some())
        .count();

    // Initial virtual pre distribution for a non-reset first round.
    let initial_pre_weights: Option<Vec<f64>> = if inputs[0].pre_reset.is_none() {
        if !allow_initial_prior {
            return Err(SmoothingError::InvalidInput(
                "segment must start with preReset".to_string(),
            ));
        }
        let (mean, sigma) = match inputs[0].pre_buy_prior {
            Some(prior) => (prior, inputs[0].pre_buy_prior_sigma.max(1.0)),
            None => {
                let mean = config.initial_pre_mean.ok_or_else(|| {
                    SmoothingError::InvalidInput("initialPreMean is required".to_string())
                })?;
                (mean, config.initial_pre_sigma.max(1.0))
            }
        };
        let mut log_prior: Vec<f64> = grid
            .values
            .iter()
            .map(|value| -0.5 * ((value - mean) / sigma).powi(2))
            .collect();
        Some(normalize_log_weights(&mut log_prior))
    } else {
        None
    };

    // Forward messages (normalized log/linear hybrid: store log alpha).
    let mut alpha: Vec<Vec<f64>> = vec![Vec::new(); m];
    for r in 0..m {
        let mut log_next = vec![f64::NEG_INFINITY; g];
        if r == 0 {
            if let Some(pre_reset) = inputs[0].pre_reset {
                for y in 0..g {
                    let end_cash = grid.values[y];
                    let emission = emission_log(&inputs[0], end_cash);
                    if !emission.is_finite() {
                        continue;
                    }
                    log_next[y] = log_transition(&inputs[0], pre_reset, end_cash) + emission;
                }
            } else {
                let prior = initial_pre_weights
                    .as_ref()
                    .expect("initial prior present for non-reset start");
                for y in 0..g {
                    let end_cash = grid.values[y];
                    let emission = emission_log(&inputs[0], end_cash);
                    if !emission.is_finite() {
                        continue;
                    }
                    let mut terms = Vec::with_capacity(g);
                    for x in 0..g {
                        if prior[x] <= 0.0 {
                            continue;
                        }
                        let trans = log_transition(&inputs[0], grid.values[x], end_cash);
                        if trans.is_finite() {
                            terms.push(prior[x].ln() + trans);
                        }
                    }
                    if !terms.is_empty() {
                        log_next[y] = logsumexp(&terms) + emission;
                    }
                }
            }
        } else {
            let prev = &alpha[r - 1];
            for y in 0..g {
                let end_cash = grid.values[y];
                let emission = emission_log(&inputs[r], end_cash);
                if !emission.is_finite() {
                    continue;
                }
                let mut terms = Vec::with_capacity(g);
                for x in 0..g {
                    if !prev[x].is_finite() {
                        continue;
                    }
                    let trans = log_transition(&inputs[r], grid.values[x], end_cash);
                    if trans.is_finite() {
                        terms.push(prev[x] + trans + log_pre_prior(&inputs[r], grid.values[x]));
                    }
                }
                if !terms.is_empty() {
                    log_next[y] = logsumexp(&terms) + emission;
                }
            }
        }
        let weights = normalize_log_weights(&mut log_next);
        alpha[r] = weights
            .iter()
            .map(|w| if *w > 0.0 { w.ln() } else { f64::NEG_INFINITY })
            .collect();
    }

    // Backward messages: beta[r][x] = future likelihood after state x at r.
    let mut beta: Vec<Vec<f64>> = vec![vec![0.0; g]; m];
    for r in (0..m.saturating_sub(1)).rev() {
        let next_input = &inputs[r + 1];
        let next_emission: Vec<f64> = grid
            .values
            .iter()
            .map(|end_cash| emission_log(next_input, *end_cash))
            .collect();
        let mut log_beta = vec![f64::NEG_INFINITY; g];
        for x in 0..g {
            let pre = grid.values[x];
            let mut terms = Vec::with_capacity(g);
            for y in 0..g {
                if !next_emission[y].is_finite() || !beta[r + 1][y].is_finite() {
                    continue;
                }
                let trans = log_transition(next_input, pre, grid.values[y]);
                if trans.is_finite() {
                    terms.push(
                        trans + next_emission[y] + beta[r + 1][y] + log_pre_prior(next_input, pre),
                    );
                }
            }
            if !terms.is_empty() {
                log_beta[x] = logsumexp(&terms);
            }
        }
        let weights = normalize_log_weights(&mut log_beta);
        beta[r] = weights
            .iter()
            .map(|w| if *w > 0.0 { w.ln() } else { f64::NEG_INFINITY })
            .collect();
    }

    // Marginals and output.
    let mut results = Vec::with_capacity(m);
    let mut prev_gamma: Option<Vec<f64>> = None;
    let mut prev_pre_weights: Option<Vec<f64>> = initial_pre_weights.clone();
    for r in 0..m {
        let mut log_gamma = vec![f64::NEG_INFINITY; g];
        for y in 0..g {
            if alpha[r][y].is_finite() && beta[r][y].is_finite() {
                log_gamma[y] = alpha[r][y] + beta[r][y];
            }
        }
        let gamma = normalize_log_weights(&mut log_gamma);

        // End/post distributions from gamma.
        let end_samples: Vec<(f64, f64)> = grid
            .values
            .iter()
            .zip(gamma.iter())
            .filter(|(_, w)| **w > 0.0)
            .map(|(value, weight)| (*value, *weight))
            .collect();
        let end_cash = SmoothingBand::from_weighted(end_samples, low_q, high_q);
        let post_samples: Vec<(f64, f64)> = grid
            .values
            .iter()
            .zip(gamma.iter())
            .filter(|(_, w)| **w > 0.0)
            .map(|(value, weight)| ((*value - inputs[r].team_income).max(0.0), *weight))
            .collect();
        let post_buy_money = SmoothingBand::from_weighted(post_samples, low_q, high_q);

        // Pre distribution: reset exact; non-reset previous end state smoothed
        // (or virtual initial pre posterior for first non-reset round).
        let (pre_samples, pre_weights_for_pair): (Vec<(f64, f64)>, Option<Vec<f64>>) =
            if let Some(pre_reset) = inputs[r].pre_reset {
                (vec![(pre_reset, 1.0)], None)
            } else if r == 0 {
                let prior = initial_pre_weights
                    .as_ref()
                    .expect("initial prior present for non-reset start");
                // Posterior over virtual pre x given round-0 & future likelihood.
                let mut log_pre = vec![f64::NEG_INFINITY; g];
                for x in 0..g {
                    if prior[x] <= 0.0 {
                        continue;
                    }
                    let mut terms = Vec::with_capacity(g);
                    for y in 0..g {
                        if !beta[0][y].is_finite() {
                            continue;
                        }
                        let emission = emission_log(&inputs[0], grid.values[y]);
                        if !emission.is_finite() {
                            continue;
                        }
                        let trans = log_transition(&inputs[0], grid.values[x], grid.values[y]);
                        if trans.is_finite() {
                            terms.push(trans + emission + beta[0][y]);
                        }
                    }
                    if !terms.is_empty() {
                        log_pre[x] = prior[x].ln() + logsumexp(&terms);
                    }
                }
                let weights = normalize_log_weights(&mut log_pre);
                let samples: Vec<(f64, f64)> = grid
                    .values
                    .iter()
                    .zip(weights.iter())
                    .filter(|(_, w)| **w > 0.0)
                    .map(|(value, weight)| (*value, *weight))
                    .collect();
                (samples, Some(weights))
            } else {
                let prev = prev_gamma
                    .as_ref()
                    .expect("previous gamma available for non-reset round");
                let samples: Vec<(f64, f64)> = grid
                    .values
                    .iter()
                    .zip(prev.iter())
                    .filter(|(_, w)| **w > 0.0)
                    .map(|(value, weight)| (*value, *weight))
                    .collect();
                (samples, None)
            };
        let pre_buy_money = SmoothingBand::from_weighted(pre_samples, low_q, high_q);

        // Spend distribution from pairwise transition marginals.
        let mut spend_hist: std::collections::BTreeMap<i64, f64> =
            std::collections::BTreeMap::new();
        if let Some(pre_reset) = inputs[r].pre_reset {
            for y in 0..g {
                if gamma[y] <= 0.0 {
                    continue;
                }
                let spend = (pre_reset + inputs[r].team_income - grid.values[y])
                    .clamp(0.0, pre_reset.max(0.0));
                let bin = (spend / grid.step).round() as i64;
                *spend_hist.entry(bin).or_insert(0.0) += gamma[y];
            }
        } else if r == 0 {
            let prior = initial_pre_weights
                .as_ref()
                .expect("initial prior present for non-reset start");
            for x in 0..g {
                if prior[x] <= 0.0 {
                    continue;
                }
                let pre = grid.values[x];
                for y in 0..g {
                    if !beta[0][y].is_finite() {
                        continue;
                    }
                    let emission = emission_log(&inputs[0], grid.values[y]);
                    if !emission.is_finite() {
                        continue;
                    }
                    let trans = log_transition(&inputs[0], pre, grid.values[y]);
                    if !trans.is_finite() {
                        continue;
                    }
                    let log_w = prior[x].ln() + trans + emission + beta[0][y];
                    let deposit = pre + inputs[0].team_income - grid.values[y];
                    let bin = (deposit.clamp(0.0, pre.max(0.0)) / grid.step).round() as i64;
                    // Avoid exp overflow by subtracting max? beta is normalized
                    // so values are bounded; exp(log_w) can underflow safely.
                    *spend_hist.entry(bin).or_insert(0.0) += log_w.exp();
                }
            }
        } else {
            let prev_alpha = &alpha[r - 1];
            for x in 0..g {
                if !prev_alpha[x].is_finite() {
                    continue;
                }
                let pre = grid.values[x];
                for y in 0..g {
                    if !beta[r][y].is_finite() {
                        continue;
                    }
                    let emission = emission_log(&inputs[r], grid.values[y]);
                    if !emission.is_finite() {
                        continue;
                    }
                    let trans = log_transition(&inputs[r], pre, grid.values[y]);
                    if !trans.is_finite() {
                        continue;
                    }
                    let log_w = prev_alpha[x]
                        + trans
                        + emission
                        + beta[r][y]
                        + log_pre_prior(&inputs[r], pre);
                    let deposit = pre + inputs[r].team_income - grid.values[y];
                    let bin = (deposit.clamp(0.0, pre.max(0.0)) / grid.step).round() as i64;
                    *spend_hist.entry(bin).or_insert(0.0) += log_w.exp();
                }
            }
        }
        let _ = pre_weights_for_pair;
        let spend_samples: Vec<(f64, f64)> = spend_hist
            .into_iter()
            .map(|(bin, weight)| (bin as f64 * grid.step, weight))
            .collect();
        let spent = SmoothingBand::from_weighted(spend_samples, low_q, high_q);

        let mut assumptions = vec![
            "post-match non-causal smoothing uses the completed round sequence and future observations in the same half/OT segment".to_string(),
            format!(
                "team-level {:.0}-dollar grid with team cap ${:.0}; per-player $16k cap approximated; team income supplied from observed rules/evidence",
                grid.step, config.max_cash
            ),
        ];
        if inputs[r].observed_post_buy.is_some() {
            assumptions.push(format!(
                "observed post-buy snapshot fused with sigma ${:.0}",
                inputs[r].observation_sigma
            ));
        } else {
            assumptions.push("no direct post-buy snapshot for this round; trajectory inferred between/prior to snapshots".to_string());
        }
        let has_observation = inputs[r].observed_post_buy.is_some();
        let evidence_class = if segment_observed_count == 0 {
            super::smoothing_calibration::SMOOTHING_EVIDENCE_PRIOR_ONLY
        } else if has_observation {
            super::smoothing_calibration::SMOOTHING_EVIDENCE_OBSERVED
        } else {
            super::smoothing_calibration::SMOOTHING_EVIDENCE_INTERPOLATED
        }
        .to_string();
        let state_prior = inputs[r].pre_buy_prior.is_some() || inputs[r].post_buy_prior.is_some();
        let mut round = SmoothedTeamRound {
            round: inputs[r].round,
            pre_buy_money,
            post_buy_money,
            spent,
            end_cash,
            team_income: inputs[r].team_income,
            has_observation,
            post_match: true,
            causal: false,
            method: SMOOTHING_METHOD.to_string(),
            version: SMOOTHING_VERSION.to_string(),
            interval_nominal_coverage: high_q - low_q,
            evidence_class,
            state_prior,
            assumptions,
            players: Vec::new(),
            exact_player_caps: false,
        };
        if let Some(calibration) = calibration {
            calibration.apply_round(&mut round);
        }
        clamp_team_and_player_bands(&mut round, config.max_cash, config.player_cash_cap);
        results.push(round);
        prev_gamma = Some(gamma);
        let _ = &mut prev_pre_weights;
    }
    Ok(results)
}

/// Run deterministic post-match team smoothing over a round sequence.
///
/// Sequence may contain several half/OT segments (marked by
/// [`SmoothingRoundInput::pre_reset`]); each segment is smoothed independently
/// so observations after a reset do not leak into the previous half.
///
/// When every round supplies a non-empty `players` list, this dispatches to
/// [`smooth_player_rounds`] (exact per-player caps/income/observations); else
/// it runs the team-level grid smoother.
pub fn smooth_team_rounds(
    inputs: &[SmoothingRoundInput],
    config: &TeamSmoothingConfig,
) -> Result<Vec<SmoothedTeamRound>, SmoothingError> {
    validate(inputs, config)?;
    let player_mode = inputs.iter().any(|input| !input.players.is_empty());
    if player_mode {
        return smooth_player_rounds_impl(inputs, config);
    }
    let grid = Grid::new(config);
    let calibration = super::smoothing_calibration::resolve_smoothing_calibration(config);
    let mut results = Vec::with_capacity(inputs.len());
    let mut start = 0usize;
    while start < inputs.len() {
        let mut end = start + 1;
        while end < inputs.len() && inputs[end].pre_reset.is_none() {
            end += 1;
        }
        let segment = smooth_segment(
            &inputs[start..end],
            config,
            &grid,
            start == 0,
            calibration.as_ref(),
        )?;
        results.extend(segment);
        start = end;
    }
    Ok(results)
}

/// Run deterministic player-aware post-match smoothing over a round sequence.
///
/// Every round must supply per-player inputs (see
/// [`PlayerSmoothingRoundInput`]); the smoother uses a deterministic seeded
/// particle filter plus FFBSi backward simulation with exact per-player
/// `$16k` caps, per-player income/attribution and per-player/team snapshots.
/// Outputs remain explicitly `post_match: true, causal: false`.
pub fn smooth_player_rounds(
    inputs: &[SmoothingRoundInput],
    config: &TeamSmoothingConfig,
) -> Result<Vec<SmoothedTeamRound>, SmoothingError> {
    validate(inputs, config)?;
    if inputs.iter().any(|input| input.players.is_empty()) {
        return Err(SmoothingError::InvalidInput(
            "player-aware smoothing requires per-player inputs on every round".to_string(),
        ));
    }
    smooth_player_rounds_impl(inputs, config)
}

#[derive(Clone, Debug, PartialEq)]
struct PlayerParticle {
    pre: Vec<f64>,
    post: Vec<f64>,
    spent: Vec<f64>,
    end: Vec<f64>,
}

#[derive(Clone, Debug, PartialEq)]
struct StoredPlayerRound {
    particles: Vec<PlayerParticle>,
    weights: Vec<f64>,
    parent_indices: Vec<usize>,
}

fn player_segment_reset(input: &SmoothingRoundInput) -> bool {
    input.pre_reset.is_some()
        || (!input.players.is_empty()
            && input
                .players
                .iter()
                .all(|player| player.pre_reset.is_some()))
}

fn effective_player_reset(input: &SmoothingRoundInput, player_index: usize) -> Option<f64> {
    let player = input.players.get(player_index)?;
    if let Some(reset) = player.pre_reset {
        return Some(reset.max(0.0));
    }
    let count = input.players.len().max(1) as f64;
    input.pre_reset.map(|reset| (reset / count).max(0.0))
}

fn gaussian_log_density(value: f64, mean: f64, sigma: f64) -> f64 {
    let sigma = sigma.max(1e-6);
    let z = (value - mean) / sigma;
    -0.5 * z * z - sigma.ln() - 0.5 * (std::f64::consts::TAU).ln()
}

fn sample_truncated_normal(
    rng: &mut crate::enemy_economy::behavior::Rng,
    mean: f64,
    sigma: f64,
    low: f64,
    high: f64,
) -> f64 {
    if high <= low || !sigma.is_finite() || sigma <= 0.0 {
        return mean.clamp(low, high);
    }
    for _ in 0..16 {
        let value = mean + rng.normal() * sigma;
        if value >= low && value <= high {
            return value;
        }
    }
    mean.clamp(low, high)
}

fn draw_player_particle(
    rng: &mut crate::enemy_economy::behavior::Rng,
    input: &SmoothingRoundInput,
    pre: Vec<f64>,
    cap: f64,
) -> PlayerParticle {
    let count = input.players.len();
    let pre_clean: Vec<f64> = pre.iter().map(|value| value.max(0.0)).collect();
    let team_pre: f64 = pre_clean.iter().sum();
    // Shared team-level spend factor (team prior) plus per-player allocation
    // noise: this preserves the calibrated team-total spend distribution while
    // still allowing individual players to buy/save differently.
    let team_spend = if team_pre > 1e-9 {
        let mean_spend = input.spend_ratio_mean.clamp(0.0, 1.0) * team_pre;
        let sigma_spend = (input.spend_ratio_sigma * team_pre)
            .max(input.spend_sigma_floor)
            .max(1.0);
        sample_truncated_normal(rng, mean_spend, sigma_spend, 0.0, team_pre)
    } else {
        0.0
    };
    let mut raw_weights = Vec::with_capacity(count);
    for (index, player) in input.players.iter().enumerate() {
        let pre_value = pre_clean[index];
        let mean = player.spend_ratio_mean.clamp(0.0, 1.0) * pre_value;
        let sigma = (player.spend_ratio_sigma * pre_value)
            .max(player.spend_sigma_floor)
            .max(1.0);
        raw_weights.push((mean + rng.normal() * sigma).max(0.0));
    }
    // Bounded proportional allocation of `team_spend` to player caps `pre`.
    let mut spends = vec![0.0f64; count];
    let mut remaining = team_spend.clamp(0.0, team_pre);
    let mut active: Vec<usize> = (0..count).collect();
    while remaining > 1e-9 && !active.is_empty() {
        let total_weight: f64 = active
            .iter()
            .map(|&index| {
                let weight = raw_weights[index];
                if weight > 0.0 {
                    weight
                } else {
                    pre_clean[index].max(1e-9)
                }
            })
            .sum();
        if total_weight <= 0.0 || !total_weight.is_finite() {
            let share = remaining / active.len() as f64;
            for &index in &active {
                spends[index] = share.min(pre_clean[index]);
            }
            break;
        }
        let mut frozen = Vec::new();
        for &index in &active {
            let weight = if raw_weights[index] > 0.0 {
                raw_weights[index]
            } else {
                pre_clean[index].max(1e-9)
            };
            let share = remaining * weight / total_weight;
            if share >= pre_clean[index] - 1e-9 {
                frozen.push(index);
            }
        }
        if frozen.is_empty() {
            for &index in &active {
                let weight = if raw_weights[index] > 0.0 {
                    raw_weights[index]
                } else {
                    pre_clean[index].max(1e-9)
                };
                spends[index] = (remaining * weight / total_weight).clamp(0.0, pre_clean[index]);
            }
            break;
        }
        for index in &frozen {
            spends[*index] = pre_clean[*index];
            remaining = (remaining - pre_clean[*index]).max(0.0);
        }
        active.retain(|index| !frozen.contains(index));
    }
    let mut post = Vec::with_capacity(count);
    let mut spent = Vec::with_capacity(count);
    let mut end = Vec::with_capacity(count);
    for (index, player) in input.players.iter().enumerate() {
        let pre_value = pre_clean[index];
        let spend = spends[index].clamp(0.0, pre_value);
        let post_value = (pre_value - spend).max(0.0);
        let income = player.income
            + if player.income_sigma > 0.0 {
                rng.normal() * player.income_sigma
            } else {
                0.0
            };
        let end_value = (post_value + income).clamp(0.0, cap);
        post.push(post_value);
        spent.push(spend);
        end.push(end_value);
    }
    PlayerParticle {
        pre: pre_clean,
        post,
        spent,
        end,
    }
}

fn emission_log_player_round(
    input: &SmoothingRoundInput,
    particle: &PlayerParticle,
    is_first_round: bool,
) -> f64 {
    let mut log = 0.0;
    let mut sum_pre = 0.0;
    let mut sum_post = 0.0;
    for (index, player) in input.players.iter().enumerate() {
        let pre = particle.pre.get(index).copied().unwrap_or(0.0);
        let post = particle.post.get(index).copied().unwrap_or(0.0);
        sum_pre += pre;
        sum_post += post;
        let reset = effective_player_reset(input, index).is_some();
        if !reset && !is_first_round {
            if let Some(prior) = player.pre_buy_prior {
                log += gaussian_log_density(pre, prior, player.pre_buy_prior_sigma.max(1.0));
            }
        }
        if let Some(obs) = player.observed_post_buy {
            log += gaussian_log_density(post, obs, player.observation_sigma.max(1.0));
        }
        if let Some(prior) = player.post_buy_prior {
            log += gaussian_log_density(post, prior, player.post_buy_prior_sigma.max(1.0));
        }
    }
    if let Some(obs) = input.observed_post_buy {
        log += gaussian_log_density(sum_post, obs, input.observation_sigma.max(1.0));
    }
    if let Some(prior) = input.post_buy_prior {
        log += gaussian_log_density(sum_post, prior, input.post_buy_prior_sigma.max(1.0));
    }
    if !is_first_round && input.pre_reset.is_none() {
        if let Some(prior) = input.pre_buy_prior {
            log += gaussian_log_density(sum_pre, prior, input.pre_buy_prior_sigma.max(1.0));
        }
    }
    log
}

fn systematic_resample(
    weights: &[f64],
    rng: &mut crate::enemy_economy::behavior::Rng,
) -> Vec<usize> {
    let n = weights.len();
    if n == 0 {
        return Vec::new();
    }
    let total: f64 = weights.iter().filter(|w| w.is_finite() && **w > 0.0).sum();
    if total <= 0.0 || !total.is_finite() {
        return (0..n).collect();
    }
    let step = total / n as f64;
    let mut out = Vec::with_capacity(n);
    let mut cumulative = weights.first().copied().unwrap_or(0.0).max(0.0);
    let mut index = 0usize;
    let offset = rng.next_f64() * step;
    for k in 0..n {
        let target = offset + k as f64 * step;
        while index + 1 < n && cumulative < target {
            index += 1;
            cumulative += weights[index].max(0.0);
        }
        out.push(index);
    }
    out
}

#[allow(clippy::type_complexity)]
fn smooth_player_segment(
    inputs: &[SmoothingRoundInput],
    config: &TeamSmoothingConfig,
    calibration: Option<&super::smoothing_calibration::SmoothingIntervalCalibration>,
) -> Result<Vec<SmoothedTeamRound>, SmoothingError> {
    let n = config.player_particles;
    let trajectories = config.player_trajectories;
    let player_count = inputs[0].players.len();
    let cap = config.player_cash_cap;
    let low_q = config.interval_low_quantile;
    let high_q = config.interval_high_quantile;
    let segment_seed =
        crate::enemy_economy::behavior::mix_seed(config.player_seed, inputs[0].round as u64);
    let segment_has_observation = inputs.iter().any(|input| {
        input.observed_post_buy.is_some()
            || input
                .players
                .iter()
                .any(|player| player.observed_post_buy.is_some())
    });
    let mut stored: Vec<StoredPlayerRound> = Vec::with_capacity(inputs.len());

    // Forward sequential particle filter over joint 5-player cash states.
    // Resamples only when ESS drops below N/2 and stores parent indices for
    // ancestral smoothing (avoids approximate backward transition kernels).
    for (round_index, input) in inputs.iter().enumerate() {
        let mut particles = Vec::with_capacity(n);
        let mut parent_indices: Vec<usize> = (0..n).collect();
        let mut resampled = false;
        if round_index == 0 {
            for particle_index in 0..n {
                let mut rng = crate::enemy_economy::behavior::Rng::new(
                    crate::enemy_economy::behavior::mix_seed(
                        segment_seed,
                        0x1000_0000u64 ^ particle_index as u64,
                    ),
                );
                let mut pre = Vec::with_capacity(player_count);
                for player_index in 0..player_count {
                    let player = &input.players[player_index];
                    let value = if let Some(reset) = effective_player_reset(input, player_index) {
                        reset
                    } else {
                        let (mean, sigma) = if let Some(prior) = player.pre_buy_prior {
                            (prior, player.pre_buy_prior_sigma)
                        } else if let Some(prior) = input.pre_buy_prior {
                            (
                                prior / player_count as f64,
                                input.pre_buy_prior_sigma / (player_count as f64).sqrt(),
                            )
                        } else {
                            (
                                config.initial_pre_mean.unwrap_or(0.0) / player_count as f64,
                                config.initial_pre_sigma / (player_count as f64).sqrt(),
                            )
                        };
                        sample_truncated_normal(&mut rng, mean, sigma.max(1.0), 0.0, cap)
                    };
                    pre.push(value);
                }
                particles.push(draw_player_particle(&mut rng, input, pre, cap));
            }
        } else {
            let previous = &stored[round_index - 1];
            let mut ess = 0.0;
            for weight in &previous.weights {
                ess += weight * weight;
            }
            ess = if ess > 1e-12 { 1.0 / ess } else { 0.0 };
            if ess < n as f64 * 0.5 {
                let mut resample_rng = crate::enemy_economy::behavior::Rng::new(
                    crate::enemy_economy::behavior::mix_seed(
                        segment_seed,
                        0x2000_0000u64 ^ round_index as u64,
                    ),
                );
                parent_indices = systematic_resample(&previous.weights, &mut resample_rng);
                resampled = true;
            }
            for (particle_index, &parent_index) in parent_indices.iter().enumerate() {
                let parent = &previous.particles[parent_index];
                let mut rng = crate::enemy_economy::behavior::Rng::new(
                    crate::enemy_economy::behavior::mix_seed(
                        segment_seed,
                        ((round_index as u64) << 32) ^ particle_index as u64,
                    ),
                );
                let pre: Vec<f64> = (0..player_count)
                    .map(|player_index| {
                        effective_player_reset(input, player_index)
                            .unwrap_or_else(|| parent.end[player_index])
                    })
                    .collect();
                particles.push(draw_player_particle(&mut rng, input, pre, cap));
            }
        }
        let mut log_weights: Vec<f64> = particles
            .iter()
            .map(|particle| {
                let emission = emission_log_player_round(input, particle, round_index == 0);
                if round_index > 0 && !resampled {
                    let previous_weight = stored[round_index - 1].weights[parent_indices[0]];
                    let _ = previous_weight;
                    emission
                } else {
                    emission
                }
            })
            .collect();
        if round_index > 0 && !resampled {
            for particle_index in 0..n {
                let previous_weight =
                    stored[round_index - 1].weights[parent_indices[particle_index]];
                if previous_weight > 0.0 && log_weights[particle_index].is_finite() {
                    log_weights[particle_index] += previous_weight.ln();
                } else {
                    log_weights[particle_index] = f64::NEG_INFINITY;
                }
            }
        }
        let mut weights = normalize_log_weights(&mut log_weights);
        let sum: f64 = weights.iter().sum();
        if sum <= 0.0 || !sum.is_finite() {
            weights = vec![1.0 / n as f64; n];
        }
        stored.push(StoredPlayerRound {
            particles,
            weights,
            parent_indices,
        });
    }

    // Ancestral smoothing: sample trajectories from the final filtering
    // weights and trace stored parent indices backward through time.
    let rounds = inputs.len();
    let mut selected: Vec<Vec<usize>> = vec![vec![0usize; trajectories]; rounds];
    for trajectory in 0..trajectories {
        let mut rng =
            crate::enemy_economy::behavior::Rng::new(crate::enemy_economy::behavior::mix_seed(
                segment_seed,
                crate::enemy_economy::behavior::hash_seed(&format!(
                    "player_ancestry_final|{trajectory}"
                )),
            ));
        let mut index = rng.weighted_index(&stored[rounds - 1].weights);
        selected[rounds - 1][trajectory] = index;
        for round_index in (0..rounds.saturating_sub(1)).rev() {
            index = stored[round_index + 1].parent_indices[index];
            selected[round_index][trajectory] = index;
        }
    }

    let mut results = Vec::with_capacity(rounds);
    for round_index in 0..rounds {
        let input = &inputs[round_index];
        let round_has_observation = input.observed_post_buy.is_some()
            || input
                .players
                .iter()
                .any(|player| player.observed_post_buy.is_some());
        let state_prior = input.pre_buy_prior.is_some()
            || input.post_buy_prior.is_some()
            || input
                .players
                .iter()
                .any(|player| player.pre_buy_prior.is_some() || player.post_buy_prior.is_some());
        let evidence_class = if !segment_has_observation {
            super::smoothing_calibration::SMOOTHING_EVIDENCE_PRIOR_ONLY
        } else if round_has_observation {
            super::smoothing_calibration::SMOOTHING_EVIDENCE_OBSERVED
        } else {
            super::smoothing_calibration::SMOOTHING_EVIDENCE_INTERPOLATED
        }
        .to_string();
        let mut player_pre: Vec<Vec<f64>> = vec![Vec::with_capacity(trajectories); player_count];
        let mut player_post: Vec<Vec<f64>> = vec![Vec::with_capacity(trajectories); player_count];
        let mut player_spent: Vec<Vec<f64>> = vec![Vec::with_capacity(trajectories); player_count];
        let mut player_end: Vec<Vec<f64>> = vec![Vec::with_capacity(trajectories); player_count];
        let mut team_pre = Vec::with_capacity(trajectories);
        let mut team_post = Vec::with_capacity(trajectories);
        let mut team_spent = Vec::with_capacity(trajectories);
        let mut team_end = Vec::with_capacity(trajectories);
        for (trajectory, &particle_index) in selected[round_index].iter().enumerate() {
            let _ = trajectory;
            let particle = &stored[round_index].particles[particle_index];
            let mut sums = [0.0f64; 4];
            for player_index in 0..player_count {
                let pre = particle.pre[player_index];
                let post = particle.post[player_index];
                let spent = particle.spent[player_index];
                let end = particle.end[player_index];
                player_pre[player_index].push(pre);
                player_post[player_index].push(post);
                player_spent[player_index].push(spent);
                player_end[player_index].push(end);
                sums[0] += pre;
                sums[1] += post;
                sums[2] += spent;
                sums[3] += end;
            }
            team_pre.push(sums[0]);
            team_post.push(sums[1]);
            team_spent.push(sums[2]);
            team_end.push(sums[3]);
        }
        let band = |values: &[f64]| -> SmoothingBand {
            SmoothingBand::from_weighted(
                values.iter().map(|value| (*value, 1.0)).collect(),
                low_q,
                high_q,
            )
        };
        let players: Vec<SmoothedPlayerRound> = (0..player_count)
            .map(|player_index| {
                let player = &input.players[player_index];
                SmoothedPlayerRound {
                    player_id: player.player_id.clone(),
                    name: player.name.clone(),
                    pre_buy_money: band(&player_pre[player_index]),
                    post_buy_money: band(&player_post[player_index]),
                    spent: band(&player_spent[player_index]),
                    end_cash: band(&player_end[player_index]),
                    income: player.income,
                    has_observation: player.observed_post_buy.is_some(),
                    unknown_slot: player.player_id.is_none() && player.name.is_none(),
                }
            })
            .collect();
        let team_income: f64 = input.players.iter().map(|player| player.income).sum();
        let mut assumptions = vec![
            "post-match non-causal smoothing uses the completed round sequence and future observations in the same half/OT segment".to_string(),
            format!(
                "player-aware particle smoother: {} forward particles, {} backward trajectories, deterministic seed {}, exact per-player ${:.0} cap and player income/attribution",
                n, trajectories, config.player_seed, cap
            ),
        ];
        if round_has_observation {
            assumptions.push(
                "observed per-player/team post-buy snapshots fused with supplied observation sigma"
                    .to_string(),
            );
        } else if segment_has_observation {
            assumptions.push(
                "no direct snapshot this round; trajectory inferred between/prior to snapshots in segment"
                    .to_string(),
            );
        } else {
            assumptions.push(
                "no direct post-buy snapshot in segment; trajectory inferred from player/team priors"
                    .to_string(),
            );
        }
        let mut round = SmoothedTeamRound {
            round: input.round,
            pre_buy_money: band(&team_pre),
            post_buy_money: band(&team_post),
            spent: band(&team_spent),
            end_cash: band(&team_end),
            team_income,
            has_observation: round_has_observation,
            post_match: true,
            causal: false,
            method: PLAYER_SMOOTHING_METHOD.to_string(),
            version: PLAYER_SMOOTHING_VERSION.to_string(),
            interval_nominal_coverage: high_q - low_q,
            evidence_class,
            state_prior,
            assumptions,
            players,
            exact_player_caps: true,
        };
        if let Some(calibration) = calibration {
            apply_player_mode_calibration(calibration, &mut round);
        }
        clamp_team_and_player_bands(&mut round, config.max_cash, config.player_cash_cap);
        results.push(round);
    }
    Ok(results)
}

fn smooth_player_rounds_impl(
    inputs: &[SmoothingRoundInput],
    config: &TeamSmoothingConfig,
) -> Result<Vec<SmoothedTeamRound>, SmoothingError> {
    let has_player_observations = inputs.iter().any(|input| {
        input
            .players
            .iter()
            .any(|player| player.observed_post_buy.is_some())
    });
    if has_player_observations {
        return smooth_player_factored(inputs, config);
    }
    let calibration = super::smoothing_calibration::resolve_smoothing_calibration(config);
    let mut results = Vec::with_capacity(inputs.len());
    let mut start = 0usize;
    while start < inputs.len() {
        let mut end = start + 1;
        while end < inputs.len() && !player_segment_reset(&inputs[end]) {
            end += 1;
        }
        let segment = smooth_player_segment(&inputs[start..end], config, calibration.as_ref())?;
        results.extend(segment);
        start = end;
    }
    Ok(results)
}

fn combine_independent_bands(bands: &[&SmoothingBand]) -> SmoothingBand {
    let point: f64 = bands.iter().map(|band| band.point).sum();
    let lower_var: f64 = bands
        .iter()
        .map(|band| (band.point - band.low).max(0.0).powi(2))
        .sum();
    let upper_var: f64 = bands
        .iter()
        .map(|band| (band.high - band.point).max(0.0).powi(2))
        .sum();
    let low = (point - lower_var.sqrt()).max(0.0).min(point);
    let high = (point + upper_var.sqrt()).max(point);
    SmoothingBand { point, low, high }
}

fn smooth_player_factored(
    inputs: &[SmoothingRoundInput],
    config: &TeamSmoothingConfig,
) -> Result<Vec<SmoothedTeamRound>, SmoothingError> {
    let player_count = inputs[0].players.len();
    let calibration = super::smoothing_calibration::resolve_smoothing_calibration(config);
    let projected_config = TeamSmoothingConfig {
        grid_step: config.grid_step,
        max_cash: config.player_cash_cap,
        interval_low_quantile: config.interval_low_quantile,
        interval_high_quantile: config.interval_high_quantile,
        initial_pre_mean: config
            .initial_pre_mean
            .map(|mean| mean / player_count as f64),
        initial_pre_sigma: config.initial_pre_sigma / (player_count as f64).sqrt(),
        use_interval_calibration: false,
        interval_calibration: None,
        ..config.clone()
    };
    let mut per_player_rows: Vec<Vec<SmoothedTeamRound>> = Vec::with_capacity(player_count);
    for player_index in 0..player_count {
        let mut projected = Vec::with_capacity(inputs.len());
        for input in inputs {
            let player = &input.players[player_index];
            let pre_reset = effective_player_reset(input, player_index);
            projected.push(SmoothingRoundInput {
                round: input.round,
                team_income: player.income,
                income_sigma: player.income_sigma,
                pre_reset,
                observed_post_buy: player.observed_post_buy,
                observation_sigma: player.observation_sigma,
                spend_ratio_mean: player.spend_ratio_mean,
                spend_ratio_sigma: player.spend_ratio_sigma,
                spend_sigma_floor: player.spend_sigma_floor,
                pre_buy_prior: player
                    .pre_buy_prior
                    .or_else(|| input.pre_buy_prior.map(|prior| prior / player_count as f64)),
                pre_buy_prior_sigma: if player.pre_buy_prior.is_some() {
                    player.pre_buy_prior_sigma
                } else if input.pre_buy_prior.is_some() {
                    input.pre_buy_prior_sigma / (player_count as f64).sqrt()
                } else {
                    0.0
                },
                post_buy_prior: player.post_buy_prior.or_else(|| {
                    input
                        .post_buy_prior
                        .map(|prior| prior / player_count as f64)
                }),
                post_buy_prior_sigma: if player.post_buy_prior.is_some() {
                    player.post_buy_prior_sigma
                } else if input.post_buy_prior.is_some() {
                    input.post_buy_prior_sigma / (player_count as f64).sqrt()
                } else {
                    0.0
                },
                players: Vec::new(),
            });
        }
        let rows = smooth_team_rounds(&projected, &projected_config)?;
        per_player_rows.push(rows);
    }
    let segment_has_observation = inputs.iter().any(|input| {
        input
            .players
            .iter()
            .any(|player| player.observed_post_buy.is_some())
    });
    let mut results = Vec::with_capacity(inputs.len());
    for (round_index, input) in inputs.iter().enumerate() {
        let round_has_observation = input
            .players
            .iter()
            .any(|player| player.observed_post_buy.is_some());
        let state_prior = input.pre_buy_prior.is_some()
            || input.post_buy_prior.is_some()
            || input
                .players
                .iter()
                .any(|player| player.pre_buy_prior.is_some() || player.post_buy_prior.is_some());
        let evidence_class = if !segment_has_observation {
            super::smoothing_calibration::SMOOTHING_EVIDENCE_PRIOR_ONLY
        } else if round_has_observation {
            super::smoothing_calibration::SMOOTHING_EVIDENCE_OBSERVED
        } else {
            super::smoothing_calibration::SMOOTHING_EVIDENCE_INTERPOLATED
        }
        .to_string();
        let mut players = Vec::with_capacity(player_count);
        for player_index in 0..player_count {
            let row = per_player_rows[player_index]
                .get(round_index)
                .ok_or_else(|| {
                    SmoothingError::InvalidInput(
                        "factored player smoother missing projected round".to_string(),
                    )
                })?;
            let player = &input.players[player_index];
            players.push(SmoothedPlayerRound {
                player_id: player.player_id.clone(),
                name: player.name.clone(),
                pre_buy_money: row.pre_buy_money.clone(),
                post_buy_money: row.post_buy_money.clone(),
                spent: row.spent.clone(),
                end_cash: row.end_cash.clone(),
                income: player.income,
                has_observation: player.observed_post_buy.is_some(),
                unknown_slot: player.player_id.is_none() && player.name.is_none(),
            });
        }
        let pre_bands: Vec<&SmoothingBand> =
            players.iter().map(|player| &player.pre_buy_money).collect();
        let post_bands: Vec<&SmoothingBand> = players
            .iter()
            .map(|player| &player.post_buy_money)
            .collect();
        let spent_bands: Vec<&SmoothingBand> = players.iter().map(|player| &player.spent).collect();
        let end_bands: Vec<&SmoothingBand> =
            players.iter().map(|player| &player.end_cash).collect();
        let mut round = SmoothedTeamRound {
            round: input.round,
            pre_buy_money: combine_independent_bands(&pre_bands),
            post_buy_money: combine_independent_bands(&post_bands),
            spent: combine_independent_bands(&spent_bands),
            end_cash: combine_independent_bands(&end_bands),
            team_income: input.players.iter().map(|player| player.income).sum(),
            has_observation: round_has_observation,
            post_match: true,
            causal: false,
            method: PLAYER_FACTORED_SMOOTHING_METHOD.to_string(),
            version: PLAYER_FACTORED_SMOOTHING_VERSION.to_string(),
            interval_nominal_coverage: config.interval_high_quantile
                - config.interval_low_quantile,
            evidence_class,
            state_prior,
            assumptions: vec![
                "post-match non-causal smoothing uses the completed round sequence and future observations in the same half/OT segment".to_string(),
                format!(
                    "factored independent per-player grid DP ({} players, exact per-player ${:.0} cap, per-player income/attribution/observations/priors); team bands aggregated by quadrature/independence approximation, no joint team-total particle coupling",
                    player_count, config.player_cash_cap
                ),
            ],
            players,
            exact_player_caps: true,
        };
        if let Some(calibration) = calibration.as_ref() {
            apply_player_mode_calibration(calibration, &mut round);
        }
        clamp_team_and_player_bands(&mut round, config.max_cash, config.player_cash_cap);
        results.push(round);
    }
    Ok(results)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn synthetic_inputs(obs: &[(usize, Option<f64>)]) -> Vec<SmoothingRoundInput> {
        let mut inputs = Vec::new();
        let mut true_post: f64 = 1000.0;
        for round in 1..=6u32 {
            let pre: f64 = if round == 1 { 4000.0 } else { true_post };
            let spend: f64 = (pre * 0.65).min(pre);
            let post = pre - spend;
            let income = 2800.0;
            let obs_value = obs
                .iter()
                .find(|(r, _)| *r == round as usize)
                .and_then(|(_, v)| *v);
            inputs.push(SmoothingRoundInput {
                round,
                team_income: income,
                income_sigma: 0.0,
                pre_reset: if round == 1 { Some(4000.0) } else { None },
                observed_post_buy: obs_value,
                observation_sigma: if obs_value.is_some() { 500.0 } else { 0.0 },
                spend_ratio_mean: 0.6,
                spend_ratio_sigma: 0.2,
                spend_sigma_floor: 150.0,
                pre_buy_prior: None,
                pre_buy_prior_sigma: 0.0,
                post_buy_prior: None,
                post_buy_prior_sigma: 0.0,
                players: Vec::new(),
            });
            true_post = post + income;
        }
        inputs
    }

    #[test]
    fn smoothing_is_deterministic_half_reset_exact_and_future_aware() {
        // Observation at round 4 only; post-match smoothing should influence
        // earlier rounds (non-causal) while still marking post_match.
        let inputs = synthetic_inputs(&[(4, Some(6500.0))]);
        let config = TeamSmoothingConfig {
            grid_step: 100.0,
            ..Default::default()
        };
        let first = smooth_team_rounds(&inputs, &config).unwrap();
        let second = smooth_team_rounds(&inputs, &config).unwrap();
        assert_eq!(first, second);
        assert_eq!(first.len(), 6);
        assert!(first.iter().all(|r| r.post_match && !r.causal));
        // Half-start reset pre-buy is exact at round 1.
        assert!((first[0].pre_buy_money.point - 4000.0).abs() < 1e-6);
        assert!((first[0].pre_buy_money.low - 4000.0).abs() < 1e-6);
        assert!((first[0].pre_buy_money.high - 4000.0).abs() < 1e-6);
        for round in &first {
            assert!(round.pre_buy_money.low <= round.pre_buy_money.point + 1e-6);
            assert!(round.pre_buy_money.point <= round.pre_buy_money.high + 1e-6);
            assert!(round.post_buy_money.low >= -1e-6);
            assert!(round.spent.low >= -1e-6);
            assert!(
                (round.end_cash.point - (round.post_buy_money.point + round.team_income)).abs()
                    < 5.0
            );
        }
        // Round 4 observation pulls its post-buy estimate toward the observed
        // 6500 (true model post would have been ~3500 + 2800 = 6300 at start).
        let observed_round = &first[3];
        assert!((observed_round.post_buy_money.point - 6500.0).abs() < 1500.0);

        // Compare with prior-only (no observations): observation should change
        // round 4 and earlier/later smoothed estimates.
        let no_obs = synthetic_inputs(&[]);
        let prior = smooth_team_rounds(&no_obs, &config).unwrap();
        let changed = first
            .iter()
            .zip(prior.iter())
            .any(|(a, b)| (a.post_buy_money.point - b.post_buy_money.point).abs() > 1.0);
        assert!(changed, "posterior should depend on observations");
    }

    #[test]
    fn reset_segments_are_independent() {
        let config = TeamSmoothingConfig {
            grid_step: 250.0,
            ..Default::default()
        };
        let mut inputs = synthetic_inputs(&[]);
        // Round 4 starts a new half but we compare results with/without an
        // observation in segment 2; segment 1 must be identical.
        let mut with_obs = inputs.clone();
        for input in &mut with_obs {
            if input.round == 4 {
                input.pre_reset = Some(4000.0);
                input.team_income = 3000.0;
            }
            if input.round == 5 {
                input.observed_post_buy = Some(7000.0);
                input.observation_sigma = 300.0;
            }
        }
        for input in &mut inputs {
            if input.round == 4 {
                input.pre_reset = Some(4000.0);
                input.team_income = 3000.0;
            }
        }
        let base = smooth_team_rounds(&inputs, &config).unwrap();
        let observed = smooth_team_rounds(&with_obs, &config).unwrap();
        for idx in 0..3 {
            assert_eq!(base[idx].pre_buy_money, observed[idx].pre_buy_money);
            assert_eq!(base[idx].post_buy_money, observed[idx].post_buy_money);
            assert_eq!(base[idx].spent, observed[idx].spent);
        }
        assert!((observed[3].pre_buy_money.point - 4000.0).abs() < 1e-6);
        assert!((observed[3].pre_buy_money.low - 4000.0).abs() < 1e-6);
    }

    #[test]
    fn validation_rejects_invalid_sequences_and_configs() {
        let config = TeamSmoothingConfig::default();
        assert!(smooth_team_rounds(&[], &config).is_err());
        let mut bad = synthetic_inputs(&[]);
        bad[0].pre_reset = None;
        assert!(smooth_team_rounds(&bad, &config).is_err());
        let mut unsorted = synthetic_inputs(&[]);
        unsorted.swap(1, 2);
        assert!(smooth_team_rounds(&unsorted, &config).is_err());
        let mut bad_obs = synthetic_inputs(&[]);
        bad_obs[2].observed_post_buy = Some(1000.0);
        bad_obs[2].observation_sigma = 0.0;
        assert!(smooth_team_rounds(&bad_obs, &config).is_err());
        let bad_config = TeamSmoothingConfig {
            grid_step: 0.0,
            ..Default::default()
        };
        assert!(smooth_team_rounds(&synthetic_inputs(&[]), &bad_config).is_err());
    }

    #[test]
    fn causal_pre_and_post_priors_influence_smoothing_and_validation() {
        let mut inputs = synthetic_inputs(&[]);
        // Feed a strong causal pre/post prior on a non-reset round without
        // observations; smoothed trajectory should move toward it.
        let base = smooth_team_rounds(
            &inputs,
            &TeamSmoothingConfig {
                grid_step: 100.0,
                use_interval_calibration: false,
                ..Default::default()
            },
        )
        .unwrap();
        inputs[2].pre_buy_prior = Some(9000.0);
        inputs[2].pre_buy_prior_sigma = 500.0;
        inputs[2].post_buy_prior = Some(7500.0);
        inputs[2].post_buy_prior_sigma = 500.0;
        let with_prior = smooth_team_rounds(
            &inputs,
            &TeamSmoothingConfig {
                grid_step: 100.0,
                use_interval_calibration: false,
                ..Default::default()
            },
        )
        .unwrap();
        assert!(with_prior[2].pre_buy_money.point > base[2].pre_buy_money.point + 500.0);
        assert!(with_prior[2].post_buy_money.point > base[2].post_buy_money.point + 500.0);
        assert!(with_prior[2].state_prior);
        assert!(!base[2].state_prior);
        // Invalid prior sigma rejected.
        let mut bad = inputs.clone();
        bad[2].pre_buy_prior_sigma = 0.0;
        assert!(smooth_team_rounds(&bad, &TeamSmoothingConfig::default()).is_err());
    }

    #[test]
    fn smoothing_calibration_changes_intervals_preserves_points_and_exact_resets() {
        let inputs = synthetic_inputs(&[(3, Some(3200.0)), (5, Some(2100.0))]);
        let raw = smooth_team_rounds(
            &inputs,
            &TeamSmoothingConfig {
                grid_step: 100.0,
                use_interval_calibration: false,
                ..Default::default()
            },
        )
        .unwrap();
        let calibrated = smooth_team_rounds(
            &inputs,
            &TeamSmoothingConfig {
                grid_step: 100.0,
                use_interval_calibration: true,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(raw.len(), calibrated.len());
        for (raw_row, cal_row) in raw.iter().zip(calibrated.iter()) {
            assert!((raw_row.pre_buy_money.point - cal_row.pre_buy_money.point).abs() < 1.0);
            assert!((raw_row.post_buy_money.point - cal_row.post_buy_money.point).abs() < 1.0);
            assert!((raw_row.spent.point - cal_row.spent.point).abs() < 1.0);
        }
        // Half-start reset pre-buy stays exact.
        assert!((calibrated[0].pre_buy_money.low - 4000.0).abs() < 1e-6);
        assert!((calibrated[0].pre_buy_money.high - 4000.0).abs() < 1e-6);
        assert!(calibrated[1].evidence_class == "interpolated");
        assert!(calibrated[2].evidence_class == "observed");
        assert!(calibrated.iter().any(|row| row
            .assumptions
            .iter()
            .any(|a| a.contains("smoothing interval calibrated"))));
    }

    fn player_inputs(
        team_obs: &[(usize, f64)],
        player_obs: &[(usize, usize, f64)],
    ) -> Vec<SmoothingRoundInput> {
        player_inputs_with_incomes(
            team_obs,
            player_obs,
            [15000.0, 15000.0, 15000.0, 15000.0, 15000.0],
        )
    }

    fn player_inputs_with_incomes(
        team_obs: &[(usize, f64)],
        player_obs: &[(usize, usize, f64)],
        incomes: [f64; 5],
    ) -> Vec<SmoothingRoundInput> {
        let mut inputs = Vec::new();
        let mut prev_end = [800.0f64; 5];
        for round in 1..=6u32 {
            let mut players = Vec::new();
            for p in 0..5usize {
                let pre = if round == 1 { 800.0 } else { prev_end[p] };
                let spend = pre * 0.6;
                let post = pre - spend;
                let end = (post + incomes[p]).min(16000.0);
                let player_obs_value = player_obs
                    .iter()
                    .find(|(r, idx, _)| *r == round as usize && *idx == p)
                    .map(|(_, _, v)| *v);
                players.push(PlayerSmoothingRoundInput {
                    player_id: Some(format!("p{p}")),
                    name: Some(format!("Player {p}")),
                    income: incomes[p],
                    income_sigma: 0.0,
                    pre_reset: if round == 1 { Some(800.0) } else { None },
                    observed_post_buy: player_obs_value,
                    observation_sigma: if player_obs_value.is_some() {
                        300.0
                    } else {
                        0.0
                    },
                    spend_ratio_mean: 0.6,
                    spend_ratio_sigma: 0.12,
                    spend_sigma_floor: 100.0,
                    pre_buy_prior: None,
                    pre_buy_prior_sigma: 0.0,
                    post_buy_prior: None,
                    post_buy_prior_sigma: 0.0,
                });
                prev_end[p] = end;
            }
            let team_obs_value = team_obs
                .iter()
                .find(|(r, _)| *r == round as usize)
                .map(|(_, v)| *v);
            inputs.push(SmoothingRoundInput {
                round,
                team_income: incomes.iter().sum(),
                income_sigma: 0.0,
                pre_reset: if round == 1 { Some(4000.0) } else { None },
                observed_post_buy: team_obs_value,
                observation_sigma: if team_obs_value.is_some() { 400.0 } else { 0.0 },
                spend_ratio_mean: 0.6,
                spend_ratio_sigma: 0.12,
                spend_sigma_floor: 100.0,
                pre_buy_prior: None,
                pre_buy_prior_sigma: 0.0,
                post_buy_prior: None,
                post_buy_prior_sigma: 0.0,
                players,
            });
        }
        inputs
    }

    #[test]
    fn player_smoothing_is_deterministic_enforces_caps_and_exact_resets() {
        let inputs = player_inputs(&[(4, 12000.0)], &[]);
        let config = TeamSmoothingConfig {
            use_interval_calibration: false,
            player_particles: 96,
            player_trajectories: 96,
            ..Default::default()
        };
        let first = smooth_team_rounds(&inputs, &config).unwrap();
        let second = smooth_team_rounds(&inputs, &config).unwrap();
        assert_eq!(first, second);
        assert_eq!(first.len(), 6);
        for round in &first {
            assert_eq!(round.method, PLAYER_SMOOTHING_METHOD);
            assert_eq!(round.version, PLAYER_SMOOTHING_VERSION);
            assert!(round.post_match && !round.causal && round.exact_player_caps);
            assert_eq!(round.players.len(), 5);
            assert!(round.end_cash.high <= 5.0 * DEFAULT_PLAYER_CASH_CAP + 1e-6);
            for player in &round.players {
                assert!(player.pre_buy_money.low >= -1e-6);
                assert!(player.post_buy_money.point <= player.pre_buy_money.point + 1e-6);
                assert!(player.spent.low >= -1e-6);
                assert!(player.end_cash.high <= DEFAULT_PLAYER_CASH_CAP + 1e-6);
            }
        }
        // Half-start reset exact for every player and team total.
        for player in &first[0].players {
            assert!((player.pre_buy_money.point - 800.0).abs() < 1e-6);
            assert!((player.pre_buy_money.low - 800.0).abs() < 1e-6);
            assert!((player.pre_buy_money.high - 800.0).abs() < 1e-6);
        }
        assert!((first[0].pre_buy_money.point - 4000.0).abs() < 1e-6);
        // With high incomes some player states must hit the exact 16k cap.
        assert!(first
            .iter()
            .flat_map(|round| round.players.iter())
            .any(|player| (player.end_cash.high - DEFAULT_PLAYER_CASH_CAP).abs() < 1e-6));
    }

    #[test]
    fn player_smoothing_uses_team_and_player_observations_and_priors() {
        let base_inputs = player_inputs(&[], &[]);
        let observed_inputs = player_inputs(&[(4, 12000.0)], &[(2, 0, 1500.0)]);
        let config = TeamSmoothingConfig {
            use_interval_calibration: false,
            player_particles: 128,
            player_trajectories: 128,
            ..Default::default()
        };
        let base = smooth_player_rounds(&base_inputs, &config).unwrap();
        let observed = smooth_player_rounds(&observed_inputs, &config).unwrap();
        let changed = base
            .iter()
            .zip(observed.iter())
            .any(|(a, b)| (a.post_buy_money.point - b.post_buy_money.point).abs() > 1.0);
        assert!(
            changed,
            "team/player observations must affect the posterior"
        );
        assert_eq!(observed[1].evidence_class, "observed");
        assert_eq!(observed[2].evidence_class, "interpolated");
        assert_eq!(observed[1].method, PLAYER_FACTORED_SMOOTHING_METHOD);
        assert_eq!(base[1].method, PLAYER_SMOOTHING_METHOD);
        // Per-player prior is respected on a round without snapshot (use
        // uncapped incomes so pre-buy cash is not pinned at the $16k cap).
        let prior_source =
            player_inputs_with_incomes(&[], &[], [3500.0, 3300.0, 3100.0, 2900.0, 2700.0]);
        let prior_base = smooth_player_rounds(&prior_source, &config).unwrap();
        let mut prior_inputs = prior_source.clone();
        let base_pre = prior_base[2].players[1].pre_buy_money.point;
        let base_post = prior_base[2].players[1].post_buy_money.point;
        prior_inputs[2].players[1].pre_buy_prior = Some((base_pre - 1500.0).max(0.0));
        prior_inputs[2].players[1].pre_buy_prior_sigma = 300.0;
        prior_inputs[2].players[1].post_buy_prior = Some((base_post - 1000.0).max(0.0));
        prior_inputs[2].players[1].post_buy_prior_sigma = 300.0;
        let with_prior = smooth_player_rounds(&prior_inputs, &config).unwrap();
        assert!(
            with_prior[2].players[1].pre_buy_money.point
                < prior_base[2].players[1].pre_buy_money.point - 500.0
        );
        assert!(
            with_prior[2].players[1].post_buy_money.point
                < prior_base[2].players[1].post_buy_money.point - 500.0
        );
        assert!(with_prior[2].state_prior);
    }

    #[test]
    fn player_smoothing_validation_rejects_bad_inputs() {
        let base = player_inputs(&[], &[]);
        let config = TeamSmoothingConfig {
            player_particles: 32,
            player_trajectories: 32,
            ..Default::default()
        };
        let mut missing = base.clone();
        missing[2].players.clear();
        assert!(smooth_player_rounds(&missing, &config).is_err());
        let mut bad_income = base.clone();
        bad_income[1].players[0].income = f64::NAN;
        assert!(smooth_player_rounds(&bad_income, &config).is_err());
        let mut bad_identity = base.clone();
        bad_identity[2].players[0].player_id = Some("different".to_string());
        bad_identity[2].players[0].name = None;
        assert!(smooth_player_rounds(&bad_identity, &config).is_err());
        let mut bad_count = base.clone();
        bad_count[2].players.pop();
        assert!(smooth_player_rounds(&bad_count, &config).is_err());
        let bad_config = TeamSmoothingConfig {
            player_particles: 4,
            ..Default::default()
        };
        assert!(smooth_player_rounds(&base, &bad_config).is_err());
    }
}
