//! Pure, SteamID-first identity resolution for visible player names.
//!
//! OCR and scoreboard text are noisy evidence: this module normalizes names
//! conservatively, scores candidates against a roster seeded from GSI
//! SteamIDs/names or manual input, and rejects ties/ambiguities instead of
//! guessing. No fixed player slots, IO, OCR or model dependencies.
//!
//! Resolution precedence is deterministic:
//! exact canonical/alias match, then OCR-confusable/fuzzy match only when a
//! single candidate clearly wins and any supplied side hint is compatible.

use serde::{Deserialize, Serialize};

/// Maximum aliases kept per profile (bounded memory).
pub const MAX_ALIASES_PER_PROFILE: usize = 12;
/// Maximum candidate details returned for an ambiguous resolution.
pub const MAX_CANDIDATES: usize = 4;

/// Side hint attached to an identity profile or observed text.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "UPPERCASE")]
pub enum IdentitySide {
    /// Counter-Terrorist side.
    CT,
    /// Terrorist side.
    T,
}

/// Where an identity profile or alias came from.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "kebab-case")]
pub enum IdentitySource {
    /// Direct GSI provider/allplayers SteamID anchor.
    Gsi,
    /// Explicit manual roster input.
    Manual,
    /// Accepted previous vision/OCR observation.
    Vision,
    /// Unknown/untrusted source.
    #[default]
    Unknown,
}

/// A roster player identity anchored by a stable key (SteamID when known).
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct PlayerProfile {
    /// Stable identity key (SteamID64 when known, otherwise a local key).
    pub key: String,
    /// Optional SteamID64 anchor.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steam_id: Option<String>,
    /// Canonical display name (as observed/entered).
    pub canonical_name: String,
    /// Known aliases (OCR-confirmed variants, truncated names, team tags).
    #[serde(default)]
    pub aliases: Vec<String>,
    /// Last known side (optional; used only as a soft/hard hint).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side_hint: Option<IdentitySide>,
    /// Provenance of this profile.
    #[serde(default)]
    pub source: IdentitySource,
}

impl PlayerProfile {
    /// Create a profile with an explicit stable key.
    pub fn new(key: impl Into<String>, canonical_name: impl Into<String>) -> Self {
        Self {
            key: key.into(),
            steam_id: None,
            canonical_name: canonical_name.into(),
            aliases: Vec::new(),
            side_hint: None,
            source: IdentitySource::Unknown,
        }
    }

    /// Create a GSI-anchored profile keyed by SteamID64.
    pub fn gsi(steam_id: impl Into<String>, name: impl Into<String>) -> Self {
        let steam_id = steam_id.into();
        Self {
            key: steam_id.clone(),
            steam_id: Some(steam_id),
            canonical_name: name.into(),
            aliases: Vec::new(),
            side_hint: None,
            source: IdentitySource::Gsi,
        }
    }

    /// Attach a side hint.
    pub fn with_side(mut self, side: IdentitySide) -> Self {
        self.side_hint = Some(side);
        self
    }

    /// Add/replace an alias (bounded, duplicate-free, deterministic).
    pub fn add_alias(&mut self, alias: &str) {
        let alias = alias.trim();
        if alias.is_empty() || alias.len() > 96 {
            return;
        }
        if normalize_name(alias) == normalize_name(&self.canonical_name) {
            return;
        }
        if self
            .aliases
            .iter()
            .any(|existing| normalize_name(existing) == normalize_name(alias))
        {
            return;
        }
        if self.aliases.len() >= MAX_ALIASES_PER_PROFILE {
            self.aliases.remove(0);
        }
        self.aliases.push(alias.to_string());
    }
}

/// Confidence tier of an identity match.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[serde(rename_all = "lowercase")]
pub enum MatchTier {
    /// No acceptable match.
    None,
    /// Fuzzy/rescue candidate only; not accepted automatically.
    Fuzzy,
    /// OCR-confusable variant accepted with lower confidence.
    Confusable,
    /// Exact canonical/alias match.
    Exact,
}

/// Final status of resolving observed text.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, PartialEq, Eq, Hash)]
#[serde(rename_all = "lowercase")]
pub enum ResolutionStatus {
    /// Single unambiguous match above threshold.
    Resolved,
    /// Multiple plausible candidates or tie; caller must not guess.
    Ambiguous,
    /// No plausible candidate.
    Unknown,
}

/// A scored identity candidate.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IdentityCandidate {
    /// Profile key.
    pub key: String,
    /// Optional SteamID64.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steam_id: Option<String>,
    /// Canonical display name.
    pub canonical_name: String,
    /// Match confidence 0..=1.
    pub confidence: f32,
    /// Match tier.
    pub tier: MatchTier,
    /// Normalized weighted edit cost against the best matching alias/name.
    pub weighted_cost: f32,
}

/// Result of resolving one observed text.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IdentityResolution {
    /// Input text (trimmed).
    pub text: String,
    /// Resolution status.
    pub status: ResolutionStatus,
    /// Resolved profile key (only when status is `Resolved`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Resolved SteamID64 (only when known and resolved).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steam_id: Option<String>,
    /// Resolved canonical display name (only when resolved).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canonical_name: Option<String>,
    /// Confidence of the resolved/leading candidate (0..=1).
    pub confidence: f32,
    /// Winning tier (or `None`).
    pub tier: MatchTier,
    /// Leading candidates (bounded).
    #[serde(default)]
    pub candidates: Vec<IdentityCandidate>,
    /// Human-readable reason/warning (e.g. tie, side conflict).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl IdentityResolution {
    /// Whether the text resolved unambiguously.
    pub fn is_resolved(&self) -> bool {
        self.status == ResolutionStatus::Resolved && self.key.is_some()
    }
}

/// Conservative resolver configuration.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IdentityConfig {
    /// Minimum confidence for automatic resolution.
    pub min_confidence: f32,
    /// Minimum score margin between best and second candidate.
    pub ambiguity_margin: f32,
    /// Maximum normalized weighted edit cost accepted as confusable/fuzzy.
    pub max_weighted_cost: f32,
    /// Whether a known side mismatch disqualifies a candidate.
    pub enforce_side_hint: bool,
    /// Minimum name length for fuzzy matching (shorter names risk collisions).
    pub min_fuzzy_len: usize,
}

impl Default for IdentityConfig {
    fn default() -> Self {
        Self {
            min_confidence: 0.62,
            ambiguity_margin: 0.06,
            max_weighted_cost: 2.5,
            enforce_side_hint: true,
            min_fuzzy_len: 3,
        }
    }
}

/// Pure identity resolver over a bounded roster.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct IdentityResolver {
    /// Configured players.
    pub profiles: Vec<PlayerProfile>,
    /// Scoring/gating configuration.
    pub config: IdentityConfig,
}

impl IdentityResolver {
    /// Create an empty resolver with default config.
    pub fn new() -> Self {
        Self::default()
    }

    /// Create a resolver with explicit config.
    pub fn with_config(config: IdentityConfig) -> Self {
        Self {
            profiles: Vec::new(),
            config,
        }
    }

    /// Add a profile, or merge aliases/side if the key already exists.
    pub fn add_profile(&mut self, profile: PlayerProfile) {
        if let Some(existing) = self.profiles.iter_mut().find(|p| p.key == profile.key) {
            let profile_canonical = profile.canonical_name.clone();
            if existing.canonical_name.trim().is_empty() {
                existing.canonical_name = profile_canonical.clone();
            }
            if existing.steam_id.is_none() {
                existing.steam_id = profile.steam_id;
            }
            if profile.side_hint.is_some() {
                existing.side_hint = profile.side_hint;
            }
            for alias in profile.aliases {
                existing.add_alias(&alias);
            }
            existing.add_alias(&profile_canonical);
            return;
        }
        let mut profile = profile;
        let canonical = profile.canonical_name.clone();
        profile.add_alias(&canonical);
        self.profiles.push(profile);
    }

    /// Seed a profile from GSI (`provider.steamid`/allplayers entry).
    pub fn add_gsi_profile(&mut self, steam_id: &str, name: &str, side: Option<IdentitySide>) {
        let mut profile = PlayerProfile::gsi(steam_id, name);
        profile.side_hint = side;
        self.add_profile(profile);
    }

    /// Learn an accepted OCR alias for an existing key after external review.
    pub fn learn_alias(&mut self, key: &str, alias: &str) -> bool {
        if let Some(profile) = self.profiles.iter_mut().find(|p| p.key == key) {
            profile.add_alias(alias);
            true
        } else {
            false
        }
    }

    /// Update a profile's last-known side.
    pub fn set_side(&mut self, key: &str, side: Option<IdentitySide>) -> bool {
        if let Some(profile) = self.profiles.iter_mut().find(|p| p.key == key) {
            profile.side_hint = side;
            true
        } else {
            false
        }
    }

    /// Resolve observed OCR/scoreboard text with an optional side hint.
    pub fn resolve(&self, text: &str, side_hint: Option<IdentitySide>) -> IdentityResolution {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return unresolved(text, ResolutionStatus::Unknown, "empty text");
        }
        // Assisted-kill text ("A + B") must be split by the caller; never
        // treat it as a single player name.
        if trimmed.contains('+') {
            return unresolved(
                trimmed,
                ResolutionStatus::Unknown,
                "assisted-kill text must be split into separate names",
            );
        }
        let normalized_query = normalize_name(trimmed);
        if normalized_query.is_empty() {
            return unresolved(
                trimmed,
                ResolutionStatus::Unknown,
                "no comparable characters",
            );
        }
        let mut candidates = Vec::new();
        for profile in &self.profiles {
            if let Some(candidate) =
                score_profile(profile, trimmed, &normalized_query, side_hint, &self.config)
            {
                candidates.push(candidate);
            }
        }
        candidates.sort_by(|a, b| {
            b.confidence
                .total_cmp(&a.confidence)
                .then_with(|| b.tier.cmp(&a.tier))
                .then_with(|| a.key.cmp(&b.key))
        });
        candidates.truncate(MAX_CANDIDATES);
        let Some(best) = candidates.first().cloned() else {
            return unresolved(trimmed, ResolutionStatus::Unknown, "no roster candidate");
        };
        let second_score = candidates.get(1).map(|c| c.confidence).unwrap_or(0.0);
        let needs_margin = candidates.len() > 1 && second_score > 0.0;
        let ambiguous = needs_margin
            && (best.confidence - second_score) < self.config.ambiguity_margin
            && (best.tier != MatchTier::Exact
                || candidates.get(1).map(|c| c.tier) == Some(MatchTier::Exact));
        if ambiguous
            || best.confidence < self.config.min_confidence
            || best.tier == MatchTier::Fuzzy
        {
            let status = ResolutionStatus::Ambiguous;
            let reason = if best.tier == MatchTier::Fuzzy {
                "fuzzy candidate requires review"
            } else {
                "multiple plausible identities"
            };
            return IdentityResolution {
                text: trimmed.to_string(),
                status,
                key: None,
                steam_id: None,
                canonical_name: None,
                confidence: best.confidence,
                tier: best.tier,
                candidates,
                reason: Some(reason.to_string()),
            };
        }
        IdentityResolution {
            text: trimmed.to_string(),
            status: ResolutionStatus::Resolved,
            key: Some(best.key.clone()),
            steam_id: best.steam_id.clone(),
            canonical_name: Some(best.canonical_name.clone()),
            confidence: best.confidence,
            tier: best.tier,
            candidates,
            reason: None,
        }
    }

    /// Find ordered non-overlapping roster mentions inside merged OCR text
    /// (e.g. a killfeed row where the weapon icon is not recognized and names
    /// run together). Conservative: requires a fuzzy cost well below name
    /// length and resolves overlaps by lowest cost/longest span.
    pub fn find_mentions(&self, text: &str) -> Vec<NameMention> {
        if self.profiles.is_empty() || text.trim().is_empty() {
            return Vec::new();
        }
        let (normalized, map) = normalize_name_with_map(text);
        let q: Vec<char> = normalized.chars().collect();
        if q.len() < 4 {
            return Vec::new();
        }
        let raw_chars: Vec<char> = text.trim().chars().collect();
        struct Candidate {
            profile_idx: usize,
            start: usize,
            end: usize,
            cost: f32,
        }
        let mut candidates: Vec<Candidate> = Vec::new();
        for (profile_idx, profile) in self.profiles.iter().enumerate() {
            let mut names: Vec<String> = Vec::new();
            let mut push_name = |raw: &str| {
                let n: String = normalize_name(raw).chars().collect();
                if n.chars().count() >= 4 && !names.contains(&n) {
                    names.push(n);
                }
            };
            push_name(&profile.canonical_name);
            for alias in &profile.aliases {
                push_name(alias);
            }
            if let Some(core) = strip_clan_tag(&profile.canonical_name) {
                push_name(core);
            }
            for name in names {
                let pat: Vec<char> = name.chars().collect();
                let m = pat.len();
                if m > q.len() + 1 {
                    continue;
                }
                let max_cost = (m as f32 * 0.28).clamp(0.75, 1.6);
                let min_len = m.saturating_sub(1).max(3);
                let max_len = (m + 1).min(q.len());
                let mut best: Option<(f32, usize, usize)> = None;
                for win_len in min_len..=max_len {
                    if win_len > q.len() {
                        continue;
                    }
                    // Use pat vs window; allow length +/-1 to absorb OCR
                    // insertions/deletions.
                    let pat_str: String = pat.iter().collect();
                    for start in 0..=(q.len() - win_len) {
                        let window: String = q[start..start + win_len].iter().collect();
                        let cost = weighted_edit_cost(&pat_str, &window);
                        if cost > max_cost {
                            continue;
                        }
                        let better = match best {
                            None => true,
                            Some((bc, bs, be)) => {
                                cost < bc - 1e-4
                                    || ((cost - bc).abs() <= 1e-4
                                        && (start + win_len - start) > (be - bs))
                                    || ((cost - bc).abs() <= 1e-4
                                        && win_len == be - bs
                                        && start < bs)
                            }
                        };
                        if better {
                            best = Some((cost, start, start + win_len));
                        }
                    }
                }
                if let Some((cost, start, end)) = best {
                    candidates.push(Candidate {
                        profile_idx,
                        start,
                        end,
                        cost,
                    });
                }
            }
        }
        // Prefer low cost then earlier position then longer spans.
        candidates.sort_by(|a, b| {
            a.cost
                .total_cmp(&b.cost)
                .then_with(|| a.start.cmp(&b.start))
                .then_with(|| (b.end - b.start).cmp(&(a.end - a.start)))
                .then_with(|| a.profile_idx.cmp(&b.profile_idx))
        });
        // Precompute raw spans for boundary/adjacency checks (supports fully
        // glued OCR such as `alpha bravo` -> `alphabravo`).
        let raw_len = raw_chars.len();
        let spans: Vec<(usize, usize)> = candidates
            .iter()
            .map(|c| {
                let rs = map.get(c.start).copied().unwrap_or(raw_len).min(raw_len);
                let li = c.end.saturating_sub(1).min(map.len().saturating_sub(1));
                let re = map
                    .get(li)
                    .copied()
                    .unwrap_or(0)
                    .saturating_add(1)
                    .min(raw_len);
                (rs, re)
            })
            .collect();
        let profiles: Vec<usize> = candidates.iter().map(|c| c.profile_idx).collect();
        let mut selected: Vec<Candidate> = Vec::new();
        let mut used_profiles = std::collections::BTreeSet::new();
        for (idx, cand) in candidates.into_iter().enumerate() {
            if used_profiles.contains(&cand.profile_idx) {
                continue;
            }
            if selected
                .iter()
                .any(|s| cand.start < s.end && s.start < cand.end)
            {
                continue;
            }
            // Reject matches that start in the middle of an alphanumeric raw
            // run unless another candidate mention ends exactly there (glued
            // OCR) (avoids matching `Ex3rcice` inside `[MBAPPEE]`).
            let (raw_start, raw_end) = spans[idx];
            if raw_start > 0 && raw_chars[raw_start - 1].is_alphanumeric() {
                let adjacent = spans.iter().enumerate().any(|(j, (_, oe))| {
                    j != idx && *oe == raw_start && profiles[j] != cand.profile_idx
                }) || selected.iter().any(|s| {
                    let li = s.end.saturating_sub(1).min(map.len() - 1);
                    map[li] + 1 == raw_start
                });
                // A mid-word start is acceptable for a noise-prefixed single
                // token (`KEx3rcice` -> `Ex3rcice`) or glued mentions, but
                // not when the span crosses separators (e.g. matching inside
                // `[MBAPPEE]`).
                let crosses_separator = raw_chars[raw_start..raw_end.min(raw_chars.len())]
                    .iter()
                    .any(|c| c.is_whitespace() || matches!(c, '[' | ']' | '+' | '|'));
                if !adjacent && crosses_separator {
                    continue;
                }
            }
            used_profiles.insert(cand.profile_idx);
            selected.push(cand);
        }
        selected.sort_by_key(|c| c.start);
        let mut mentions = Vec::new();
        for cand in selected {
            if cand.start >= map.len() {
                continue;
            }
            let raw_start = map[cand.start];
            let last_idx = cand.end.saturating_sub(1).min(map.len() - 1);
            let raw_end_excl = (map[last_idx] + 1).min(raw_len);
            let (mut rs, mut re) = (raw_start.min(raw_len), raw_end_excl);
            // Include a leading bracketed clan tag if it is immediately before
            // the matched name (e.g. `[TAG] Name` or malformed `[TAG Name`).
            let mut probe = rs;
            while probe > 0 && raw_chars[probe - 1].is_whitespace() {
                probe -= 1;
            }
            if probe > 0 && (raw_chars[probe - 1] == '[' || raw_chars[probe - 1] == ']') {
                // Find the matching opening bracket within a bounded tag.
                let mut tag_start = if raw_chars[probe - 1] == '[' {
                    Some(probe - 1)
                } else {
                    None
                };
                if tag_start.is_none() {
                    let mut j = probe - 1;
                    let mut steps = 0;
                    while j > 0 && steps < 24 {
                        j -= 1;
                        steps += 1;
                        if raw_chars[j] == '[' {
                            tag_start = Some(j);
                            break;
                        }
                        if raw_chars[j] == ']' || raw_chars[j] == '[' {
                            break;
                        }
                    }
                }
                if let Some(ts) = tag_start {
                    rs = ts;
                }
            }
            // Include trailing display-name punctuation (hyphens/dots/symbols)
            // but never separators or the next bracket.
            while re < raw_len {
                let c = raw_chars[re];
                if c == '+' || c == '|' || c == '[' || c == ']' || c.is_whitespace() {
                    break;
                }
                if c.is_alphanumeric() {
                    break;
                }
                re += 1;
            }
            let raw_text: String = raw_chars[rs..re.min(raw_len)]
                .iter()
                .collect::<String>()
                .trim()
                .trim_matches(['+', '|'])
                .trim()
                .to_string();
            if raw_text.is_empty() {
                continue;
            }
            let profile = &self.profiles[cand.profile_idx];
            let confidence = (1.0 - cand.cost / 2.0).clamp(0.0, 1.0);
            mentions.push(NameMention {
                profile_key: profile.key.clone(),
                steam_id: profile.steam_id.clone(),
                canonical_name: profile.canonical_name.clone(),
                raw_text,
                cost: cand.cost,
                confidence,
            });
        }
        mentions
    }

    /// Resolve a display name that may contain a clan tag (`[TAG] Name`).
    pub fn resolve_with_tag_fallback(
        &self,
        text: &str,
        side_hint: Option<IdentitySide>,
    ) -> IdentityResolution {
        let first = self.resolve(text, side_hint);
        if first.is_resolved() {
            return first;
        }
        if let Some(core) = strip_clan_tag(text) {
            let second = self.resolve(core, side_hint);
            if second.is_resolved() {
                return second;
            }
        }
        first
    }
}

fn unresolved(text: &str, status: ResolutionStatus, reason: &str) -> IdentityResolution {
    IdentityResolution {
        text: text.trim().to_string(),
        status,
        key: None,
        steam_id: None,
        canonical_name: None,
        confidence: 0.0,
        tier: MatchTier::None,
        candidates: Vec::new(),
        reason: Some(reason.to_string()),
    }
}

fn score_profile(
    profile: &PlayerProfile,
    raw_query: &str,
    normalized_query: &str,
    side_hint: Option<IdentitySide>,
    config: &IdentityConfig,
) -> Option<IdentityCandidate> {
    if config.enforce_side_hint {
        if let (Some(observed), Some(profile_side)) = (side_hint, profile.side_hint) {
            if observed != profile_side {
                return None;
            }
        }
    }
    let mut variants: Vec<String> = Vec::new();
    variants.push(profile.canonical_name.clone());
    variants.extend(profile.aliases.iter().cloned());
    if let Some(core) = strip_clan_tag(&profile.canonical_name) {
        variants.push(core.to_string());
    }
    for alias in &profile.aliases {
        if let Some(core) = strip_clan_tag(alias) {
            variants.push(core.to_string());
        }
    }
    let query_variants = {
        let mut v = vec![(raw_query.to_string(), normalized_query.to_string())];
        if let Some(core) = strip_clan_tag(raw_query) {
            let norm = normalize_name(core);
            v.push((core.to_string(), norm));
        }
        v
    };

    let mut best: Option<(f32, MatchTier, f32)> = None;
    for variant in &variants {
        let variant_norm = normalize_name(variant);
        if variant_norm.is_empty() {
            continue;
        }
        for (q_raw, q_norm) in &query_variants {
            if q_norm.is_empty() {
                continue;
            }
            if *q_norm == variant_norm {
                return Some(IdentityCandidate {
                    key: profile.key.clone(),
                    steam_id: profile.steam_id.clone(),
                    canonical_name: profile.canonical_name.clone(),
                    confidence: 1.0,
                    tier: MatchTier::Exact,
                    weighted_cost: 0.0,
                });
            }
            let q_core = strip_clan_tag(q_raw).unwrap_or(q_norm.as_str());
            let v_core = strip_clan_tag(variant).unwrap_or(&variant_norm);
            let q_core_norm = normalize_name(q_core);
            let v_core_norm = normalize_name(v_core);
            if q_core_norm == v_core_norm && q_core_norm.len() >= config.min_fuzzy_len {
                // Same base name with different clan tag is only a matching-tier
                // confusable candidate; full-name exact match would have won above.
                let confidence = 0.9;
                update_best(&mut best, confidence, MatchTier::Confusable, 0.0);
                continue;
            }
            if q_norm.len() < config.min_fuzzy_len || variant_norm.len() < config.min_fuzzy_len {
                continue;
            }
            let cost = weighted_edit_cost(q_norm, &variant_norm);
            let denom = q_norm.chars().count().max(variant_norm.chars().count()) as f32;
            let normalized_cost = cost / denom.max(1.0);
            if cost <= 0.0 {
                continue;
            }
            if cost <= config.max_weighted_cost && normalized_cost <= 0.34 {
                let confidence = if cost <= 1.25 {
                    (0.92 - cost * 0.06).clamp(0.0, 0.92)
                } else if normalized_cost <= 0.16 {
                    (0.84 - (cost - 1.25) * 0.07).clamp(0.0, 0.84)
                } else {
                    (0.72 - (cost - 1.25) * 0.05).clamp(0.0, 0.72)
                };
                let tier = if normalized_cost <= 0.2 && cost <= 1.5 {
                    MatchTier::Confusable
                } else {
                    MatchTier::Fuzzy
                };
                update_best(&mut best, confidence, tier, cost);
            }
            // Prefix/truncation: observed token is a prefix of a longer name
            // (UI truncation) with at least 4 characters.
            if q_norm.len() >= 4 && variant_norm.starts_with(q_norm) {
                let extra = variant_norm.chars().count() - q_norm.chars().count();
                if extra <= 4 {
                    let confidence = (0.86 - extra as f32 * 0.04).clamp(0.0, 0.86);
                    update_best(&mut best, confidence, MatchTier::Confusable, extra as f32);
                }
            }
            // Observed name is longer than roster name (OCR appended noise):
            // only when the roster name is a strong prefix and lengths are close.
            if variant_norm.len() >= 4
                && q_norm.starts_with(&variant_norm)
                && q_norm.chars().count() - variant_norm.chars().count() <= 2
            {
                let confidence = 0.78;
                update_best(&mut best, confidence, MatchTier::Confusable, 1.0);
            }
        }
    }
    best.map(|(confidence, tier, cost)| IdentityCandidate {
        key: profile.key.clone(),
        steam_id: profile.steam_id.clone(),
        canonical_name: profile.canonical_name.clone(),
        confidence,
        tier,
        weighted_cost: cost,
    })
}

fn update_best(
    best: &mut Option<(f32, MatchTier, f32)>,
    confidence: f32,
    tier: MatchTier,
    cost: f32,
) {
    match best {
        Some((current_conf, current_tier, current_cost)) => {
            if confidence > *current_conf
                || (confidence == *current_conf && tier > *current_tier)
                || (confidence == *current_conf && tier == *current_tier && cost < *current_cost)
            {
                *best = Some((confidence, tier, cost));
            }
        }
        None => *best = Some((confidence, tier, cost)),
    }
}

/// Normalize a display name for comparison: lowercase, map Cyrillic and
/// common Unicode homoglyphs to ASCII lookalikes, drop punctuation/spacing.
pub fn normalize_name(raw: &str) -> String {
    normalize_name_with_map(raw).0
}

/// Normalize a name while keeping a map from each normalized character to its
/// source character index (used to slice raw OCR spans for mentions).
fn normalize_name_with_map(raw: &str) -> (String, Vec<usize>) {
    let mut out = String::new();
    let mut map = Vec::new();
    for (idx, ch) in raw.trim().chars().enumerate() {
        if ch.is_whitespace() || ch == '_' || ch == '-' {
            continue;
        }
        let lower = ch.to_lowercase().next().unwrap_or(ch);
        let mapped_char = if let Some(mapped) = homoglyph_to_ascii(lower) {
            mapped
        } else if lower.is_ascii_alphanumeric() {
            lower
        } else if lower == '|' {
            'l'
        } else if lower == '[' || lower == ']' {
            continue;
        } else if lower.is_alphanumeric() {
            // Keep other scripts/letters so they can still compare.
            lower
        } else {
            // Punctuation/symbols are OCR separators/noise for identity.
            continue;
        };
        out.push(mapped_char);
        map.push(idx);
    }
    (out, map)
}

/// A known roster player mention found inside merged OCR killfeed text.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct NameMention {
    /// Profile key (SteamID64 when anchored).
    pub profile_key: String,
    /// Optional SteamID64.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub steam_id: Option<String>,
    /// Profile canonical display name.
    pub canonical_name: String,
    /// Raw OCR substring covering the mention (trimmed).
    pub raw_text: String,
    /// Weighted edit cost (0 = exact normalized match).
    pub cost: f32,
    /// Confidence derived from cost/length.
    pub confidence: f32,
}

fn homoglyph_to_ascii(ch: char) -> Option<char> {
    let mapped = match ch {
        'а' => 'a',
        'в' => 'b',
        'е' => 'e',
        'к' => 'k',
        'м' => 'm',
        'н' => 'h',
        'о' => 'o',
        'р' => 'p',
        'с' => 'c',
        'т' => 't',
        'у' => 'y',
        'х' => 'x',
        'і' => 'i',
        'ј' => 'j',
        'ѕ' => 's',
        'ԁ' => 'd',
        'ɡ' => 'g',
        'ɑ' => 'a',
        'ı' => 'i',
        'ł' => 'l',
        'ø' => 'o',
        'đ' => 'd',
        _ => return None,
    };
    Some(mapped)
}

/// Weighted OCR-confusable edit distance between two normalized names.
///
/// Substitution costs are low for visually confusable glyph pairs
/// (`0/o`, `1/l/i`, `5/s`, etc.) and 1.0 for unrelated characters; insertions
/// and deletions cost 1.0. Equal chars cost 0.
pub fn weighted_edit_cost(a: &str, b: &str) -> f32 {
    let a: Vec<char> = a.chars().collect();
    let b: Vec<char> = b.chars().collect();
    if a.is_empty() {
        return b.len() as f32;
    }
    if b.is_empty() {
        return a.len() as f32;
    }
    let mut prev: Vec<f32> = (0..=b.len()).map(|j| j as f32).collect();
    let mut current = vec![0.0f32; b.len() + 1];
    for i in 1..=a.len() {
        current[0] = i as f32;
        for j in 1..=b.len() {
            let sub_cost = char_substitution_cost(a[i - 1], b[j - 1]);
            let deletion = prev[j] + 1.0;
            let insertion = current[j - 1] + 1.0;
            let substitution = prev[j - 1] + sub_cost;
            current[j] = deletion.min(insertion).min(substitution);
        }
        std::mem::swap(&mut prev, &mut current);
    }
    prev[b.len()]
}

fn char_substitution_cost(a: char, b: char) -> f32 {
    if a == b {
        return 0.0;
    }
    let confusable = matches!(
        (a, b),
        ('0', 'o')
            | ('o', '0')
            | ('1', 'l')
            | ('l', '1')
            | ('1', 'i')
            | ('i', '1')
            | ('l', 'i')
            | ('i', 'l')
            | ('5', 's')
            | ('s', '5')
            | ('8', 'b')
            | ('b', '8')
            | ('3', 'e')
            | ('e', '3')
            | ('2', 'z')
            | ('z', '2')
            | ('6', 'b')
            | ('b', '6')
            | ('9', 'g')
            | ('g', '9')
            | ('0', 'd')
            | ('d', '0')
            | ('c', 'e')
            | ('e', 'c')
            | ('u', 'v')
            | ('v', 'u')
    );
    if confusable {
        0.35
    } else {
        1.0
    }
}

/// Strip a leading clan tag (`[TAG] Name` -> `Name`), if present.
pub fn strip_clan_tag(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix('[') {
        if let Some(end) = rest.find(']') {
            let core = rest[end + 1..].trim();
            if !core.is_empty() {
                return Some(core);
            }
        }
    }
    // Some OCR renders pick up a leading tag with a garbled bracket; only
    // handle well-formed leading bracket pairs here to avoid corrupting names.
    None
}

/// Extract a leading clan tag (`[TAG] Name` -> `TAG`).
pub fn clan_tag(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    let rest = trimmed.strip_prefix('[')?;
    let end = rest.find(']')?;
    Some(&rest[..end])
}

/// Split assisted-kill text `"killer + assister"` into trimmed parts.
///
/// Returns an empty vector when the text contains no `+`; the caller keeps
/// the raw text as a single name candidate in that case.
pub fn split_assisted_names(text: &str) -> Vec<String> {
    text.split('+')
        .map(|part| part.trim().trim_matches(',').trim())
        .filter(|part| !part.is_empty())
        .map(ToString::to_string)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn roster() -> IdentityResolver {
        let mut resolver = IdentityResolver::new();
        resolver.add_gsi_profile("76561198000000001", "certa1n", Some(IdentitySide::CT));
        resolver.add_gsi_profile("76561198000000002", "n1neteenn", Some(IdentitySide::CT));
        resolver.add_gsi_profile("76561198000000003", "Ex3rcice", Some(IdentitySide::CT));
        resolver.add_gsi_profile("76561198000000004", "bambu5-", Some(IdentitySide::CT));
        resolver.add_gsi_profile("76561198000000005", "donk666", Some(IdentitySide::T));
        resolver.add_gsi_profile("76561198000000006", "Kazior1", Some(IdentitySide::T));
        resolver.add_gsi_profile("76561198000000007", "Magnojezzz", Some(IdentitySide::T));
        resolver.add_gsi_profile("76561198000000008", "Shten1k", Some(IdentitySide::T));
        resolver.add_gsi_profile("76561198000000009", "ant3k--", Some(IdentitySide::T));
        resolver.profiles[2].add_alias("[MBAPPEE] Ex3rcice");
        resolver
    }

    #[test]
    fn exact_and_alias_resolution() {
        let resolver = roster();
        let exact = resolver.resolve("Kazior1", Some(IdentitySide::T));
        assert!(exact.is_resolved());
        assert_eq!(exact.tier, MatchTier::Exact);
        assert_eq!(exact.steam_id.as_deref(), Some("76561198000000006"));
        let alias = resolver.resolve("[MBAPPE] Ex3rcice", None);
        assert!(alias.is_resolved(), "{alias:?}");
        assert_eq!(alias.key.as_deref(), Some("76561198000000003"));
    }

    #[test]
    fn ocr_confusables_and_cortrusion_resolve() {
        let resolver = roster();
        // l/1 confusion in certa1n -> certaln
        let r = resolver.resolve_with_tag_fallback("certaln", Some(IdentitySide::CT));
        assert!(r.is_resolved(), "{r:?}");
        assert_eq!(r.key.as_deref(), Some("76561198000000001"));
        assert!(matches!(r.tier, MatchTier::Confusable | MatchTier::Exact));
        // 5/s confusion in bambu5-
        let r = resolver.resolve_with_tag_fallback("bambus-", Some(IdentitySide::CT));
        assert!(r.is_resolved(), "{r:?}");
        assert_eq!(r.key.as_deref(), Some("76561198000000004"));
    }

    #[test]
    fn clan_tag_difference_is_same_base_name_but_confusable() {
        let mut resolver = roster();
        resolver.add_gsi_profile(
            "76561198000000010",
            "[MBAPPEEEK] Ex3rcice",
            Some(IdentitySide::CT),
        );
        let r = resolver.resolve("[MBAPPEE] Ex3rcice", None);
        assert_eq!(r.status, ResolutionStatus::Ambiguous);
        assert!(!r.is_resolved());
    }

    #[test]
    fn homoglyph_and_cyrillic_normalization() {
        assert_eq!(normalize_name("[T] Сerta1n"), "tcerta1n");
        assert_eq!(strip_clan_tag("[TAG] Player"), Some("Player"));
        let mut resolver = IdentityResolver::new();
        resolver.add_gsi_profile("1", "Player", None);
        let r = resolver.resolve("Рlayer", None); // Cyrillic Р -> p
        assert!(r.is_resolved());
    }

    #[test]
    fn assisted_kill_is_not_a_single_identity() {
        let resolver = roster();
        let r = resolver.resolve("certa1n + Ex3rcice", None);
        assert_eq!(r.status, ResolutionStatus::Unknown);
        assert!(!r.is_resolved());
        assert_eq!(
            split_assisted_names("certa1n + Ex3rcice"),
            vec!["certa1n", "Ex3rcice"]
        );
    }

    #[test]
    fn side_hint_gates_mismatched_players() {
        let resolver = roster();
        let r = resolver.resolve("Kazior1", Some(IdentitySide::CT));
        assert!(!r.is_resolved());
        assert_eq!(r.status, ResolutionStatus::Unknown);
    }

    #[test]
    fn ambiguity_is_rejected_not_guessed() {
        let mut resolver = IdentityResolver::new();
        resolver.add_gsi_profile("1", "player_one", None);
        resolver.add_gsi_profile("2", "player_two", None);
        let r = resolver.resolve("player_", None);
        assert!(!r.is_resolved());
        assert!(matches!(
            r.status,
            ResolutionStatus::Ambiguous | ResolutionStatus::Unknown
        ));
    }

    #[test]
    fn truncation_prefix_resolves() {
        let resolver = roster();
        let r = resolver.resolve("Magnoj", None);
        assert!(r.is_resolved(), "{r:?}");
        assert_eq!(r.key.as_deref(), Some("76561198000000007"));
    }

    #[test]
    fn fuzzy_requires_review_and_is_not_auto_resolved() {
        let mut resolver = IdentityResolver::new();
        resolver.add_gsi_profile("1", "abcdefgh", None);
        let r = resolver.resolve("abxxfghz", None);
        assert!(!r.is_resolved());
    }

    #[test]
    fn find_mentions_splits_merged_ocr_with_roster() {
        let mut resolver = IdentityResolver::new();
        resolver.add_gsi_profile("1", "alpha", None);
        resolver.add_gsi_profile("2", "bravo", None);
        resolver.add_gsi_profile("3", "charlie", None);
        // Merged killer/victim with a clan tag.
        let mentions = resolver.find_mentions("alpha[XX) bravo");
        let keys: Vec<&str> = mentions.iter().map(|m| m.profile_key.as_str()).collect();
        assert_eq!(keys, vec!["1", "2"], "{mentions:?}");
        // Fully glued OCR text with confusable letter.
        let mentions = resolver.find_mentions("alphabravocharlie");
        let keys: Vec<&str> = mentions.iter().map(|m| m.profile_key.as_str()).collect();
        assert_eq!(keys, vec!["1", "2", "3"], "{mentions:?}");
        // Fuzzy single-char OCR error.
        let mentions = resolver.find_mentions("alphebravo");
        let keys: Vec<&str> = mentions.iter().map(|m| m.profile_key.as_str()).collect();
        assert_eq!(keys, vec!["1", "2"], "{mentions:?}");
        // Unknown text produces no mentions.
        assert!(resolver.find_mentions("zzzzxxxxyyyy").is_empty());
    }

    #[test]
    fn fixture_identity_cases_resolve_conservatively() {
        let fixture: serde_json::Value =
            serde_json::from_str(include_str!("../../../fixtures/vision/identity_cases.json"))
                .unwrap();
        let mut resolver = IdentityResolver::new();
        for item in fixture["roster"].as_array().unwrap() {
            let mut profile = PlayerProfile::gsi(
                item["steamId"].as_str().unwrap(),
                item["name"].as_str().unwrap(),
            );
            if let Some(side) = item.get("side").and_then(serde_json::Value::as_str) {
                profile.side_hint = match side {
                    "CT" => Some(IdentitySide::CT),
                    "T" => Some(IdentitySide::T),
                    _ => None,
                };
            }
            for alias in item
                .get("aliases")
                .and_then(serde_json::Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(serde_json::Value::as_str)
            {
                profile.add_alias(alias);
            }
            resolver.add_profile(profile);
        }
        for case in fixture["cases"].as_array().unwrap() {
            let text = case["text"].as_str().unwrap();
            let side = case
                .get("side")
                .and_then(serde_json::Value::as_str)
                .map(|s| match s {
                    "CT" => IdentitySide::CT,
                    "T" => IdentitySide::T,
                    other => panic!("unexpected side {other}"),
                });
            let tag_fallback = case
                .get("tagFallback")
                .and_then(serde_json::Value::as_bool)
                .unwrap_or(false);
            let result = if tag_fallback {
                resolver.resolve_with_tag_fallback(text, side)
            } else {
                resolver.resolve(text, side)
            };
            let expect = &case["expect"];
            let expected_resolved = expect["resolved"].as_bool().unwrap();
            assert_eq!(
                result.is_resolved(),
                expected_resolved,
                "case {case}: got {result:?}"
            );
            if expected_resolved {
                if let Some(key) = expect["key"].as_str() {
                    assert_eq!(result.key.as_deref(), Some(key), "case {case}");
                }
            } else if let Some(status) = expect["status"].as_str() {
                let actual = serde_json::to_value(result.status)
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .to_string();
                assert_eq!(actual, status, "case {case}");
            }
            if let Some(tier) = expect["tier"].as_str() {
                let actual = serde_json::to_value(result.tier)
                    .unwrap()
                    .as_str()
                    .unwrap()
                    .to_string();
                assert_eq!(actual, tier, "case {case}");
            }
        }
        for case in fixture["mentionCases"].as_array().unwrap() {
            let text = case["text"].as_str().unwrap();
            let got: Vec<String> = resolver
                .find_mentions(text)
                .into_iter()
                .map(|m| m.profile_key)
                .collect();
            let expect: Vec<String> = case["expectKeys"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().to_string())
                .collect();
            assert_eq!(got, expect, "mention case {text}");
        }
        for case in fixture["assistedCases"].as_array().unwrap() {
            let text = case["text"].as_str().unwrap();
            let names: Vec<String> = split_assisted_names(text);
            let expect: Vec<String> = case["expectNames"]
                .as_array()
                .unwrap()
                .iter()
                .map(|v| v.as_str().unwrap().to_string())
                .collect();
            assert_eq!(names, expect);
        }
    }

    #[test]
    fn alias_learning_is_bounded_and_deterministic() {
        let mut resolver = IdentityResolver::new();
        resolver.add_gsi_profile("1", "player", None);
        for i in 0..30 {
            assert!(resolver.learn_alias("1", &format!("varianti{i}")));
        }
        assert!(resolver.profiles[0].aliases.len() <= MAX_ALIASES_PER_PROFILE);
        assert!(!resolver.learn_alias("missing", "x"));
    }
}
