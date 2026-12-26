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
}

fn default_true_calibration() -> bool {
    true
}

fn default_initial_pre_sigma() -> f64 {
    8000.0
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
    }
    if inputs[0].pre_reset.is_none()
        && inputs[0].pre_buy_prior.is_none()
        && config.initial_pre_mean.is_none()
    {
        return Err(SmoothingError::InvalidInput(
            "first round needs preReset, preBuyPrior or config.initialPreMean".to_string(),
        ));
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
        };
        if let Some(calibration) = calibration {
            calibration.apply_round(&mut round);
        }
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
pub fn smooth_team_rounds(
    inputs: &[SmoothingRoundInput],
    config: &TeamSmoothingConfig,
) -> Result<Vec<SmoothedTeamRound>, SmoothingError> {
    validate(inputs, config)?;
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
}
