//! Entry triage domain types, validated matcher witnesses, and classifier status models.

use std::fmt;
use std::path::PathBuf;
use std::str::FromStr;
use std::time::Duration;

use regex::{Regex, RegexBuilder};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use super::ids::{EntryId, FeedId, TriageRuleId};
use super::time::UnixMillis;

/// Maximum allowed character count for a triage rule name, keyword, or semantic criterion.
pub const MAX_RULE_PATTERN_CHARS: usize = 500;

/// Maximum compiled NFA/DFA size in bytes for user-supplied regex patterns (1 MiB).
const MAX_REGEX_SIZE_BYTES: usize = 1 << 20;

/// Entry triage classification state persisted on each entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilterState {
    /// Standard entry shown in regular streams.
    #[default]
    Normal,
    /// Low-relevance entry auto-marked read and surfaced in the Filtered audit stream.
    Muted,
    /// High-relevance entry visually emphasized in streams.
    Highlighted,
}

/// Error returned when parsing a [`FilterState`] string fails.
#[derive(Debug, Error, PartialEq, Eq)]
#[error("unknown filter state '{value}'")]
pub struct ParseFilterStateError {
    /// Unrecognized string value.
    pub value: String,
}

impl FilterState {
    /// Returns the canonical database/serialized string value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Normal => "normal",
            Self::Muted => "muted",
            Self::Highlighted => "highlighted",
        }
    }
}

impl FromStr for FilterState {
    type Err = ParseFilterStateError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let trimmed = s.trim();
        if trimmed.eq_ignore_ascii_case("normal") {
            Ok(Self::Normal)
        } else if trimmed.eq_ignore_ascii_case("muted") {
            Ok(Self::Muted)
        } else if trimmed.eq_ignore_ascii_case("highlighted") {
            Ok(Self::Highlighted)
        } else {
            Err(ParseFilterStateError {
                value: s.to_owned(),
            })
        }
    }
}

/// Error returned when constructing a [`ConfidenceScore`] outside `0.0..=1.0` or non-finite.
#[derive(Debug, Error, PartialEq)]
#[error("confidence score {value} is out of range (expected finite value in 0.0..=1.0)")]
pub struct ConfidenceOutOfRangeError {
    /// Invalid raw floating-point value.
    pub value: f32,
}

/// Validated finite probability/confidence score normalized to `0.0..=1.0`.
///
/// Negative zero (`-0.0`) is normalized to `0.0` at construction so bit-wise equality
/// and total ordering agree with mathematical equality.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(try_from = "f32", into = "f32")]
pub struct ConfidenceScore(f32);

impl ConfidenceScore {
    /// Default confidence threshold used for semantic triage rules (`0.70`).
    pub const DEFAULT_THRESHOLD: Self = Self(0.70);

    /// Constructs a validated [`ConfidenceScore`] from a finite value in `0.0..=1.0`.
    ///
    /// # Errors
    /// Returns [`ConfidenceOutOfRangeError`] if `value` is `NaN`, infinite, `< 0.0`, or `> 1.0`.
    pub fn new(value: f32) -> Result<Self, ConfidenceOutOfRangeError> {
        if !value.is_finite() || !(0.0..=1.0).contains(&value) {
            return Err(ConfidenceOutOfRangeError { value });
        }
        let normalized = if value == 0.0 { 0.0 } else { value };
        Ok(Self(normalized))
    }

    /// Returns the inner floating-point confidence value in `0.0..=1.0`.
    #[must_use]
    pub const fn value(self) -> f32 {
        self.0
    }

    /// Returns the score rounded to the nearest integer percentage (`0..=100`).
    #[must_use]
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "value is finite and clamped to 0.0..=100.0 before rounding"
    )]
    pub fn as_percent(self) -> u8 {
        (self.0 * 100.0).round().clamp(0.0, 100.0) as u8
    }
}

impl Default for ConfidenceScore {
    fn default() -> Self {
        Self::DEFAULT_THRESHOLD
    }
}

impl PartialEq for ConfidenceScore {
    fn eq(&self, other: &Self) -> bool {
        self.0.to_bits() == other.0.to_bits()
    }
}

impl Eq for ConfidenceScore {}

impl PartialOrd for ConfidenceScore {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}

impl Ord for ConfidenceScore {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.0.total_cmp(&other.0)
    }
}

impl From<ConfidenceScore> for f32 {
    fn from(score: ConfidenceScore) -> Self {
        score.0
    }
}

impl TryFrom<f32> for ConfidenceScore {
    type Error = ConfidenceOutOfRangeError;

    fn try_from(value: f32) -> Result<Self, Self::Error> {
        Self::new(value)
    }
}

/// Action taken when a triage rule matches an entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TriageAction {
    /// Mute the entry and auto-mark it read.
    Mute,
    /// Visually highlight the entry as high-relevance.
    Highlight,
}

/// Error returned when parsing a [`TriageAction`] string fails.
#[derive(Debug, Error, PartialEq, Eq)]
#[error("unknown triage action '{value}'")]
pub struct ParseTriageActionError {
    /// Unrecognized string value.
    pub value: String,
}

impl TriageAction {
    /// Returns the canonical database/serialized string value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Mute => "mute",
            Self::Highlight => "highlight",
        }
    }

    /// Maps this rule action to the resulting entry [`FilterState`].
    #[must_use]
    pub const fn filter_state(self) -> FilterState {
        match self {
            Self::Mute => FilterState::Muted,
            Self::Highlight => FilterState::Highlighted,
        }
    }
}

impl FromStr for TriageAction {
    type Err = ParseTriageActionError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let trimmed = s.trim();
        if trimmed.eq_ignore_ascii_case("mute") {
            Ok(Self::Mute)
        } else if trimmed.eq_ignore_ascii_case("highlight") {
            Ok(Self::Highlight)
        } else {
            Err(ParseTriageActionError {
                value: s.to_owned(),
            })
        }
    }
}

/// Entry field targeted by a keyword or regex triage rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MatchField {
    /// Match against title, body plain text, or author.
    #[default]
    Any,
    /// Match against the entry title only.
    Title,
    /// Match against the entry plain-text body only.
    Body,
    /// Match against the entry author only.
    Author,
}

/// Error returned when parsing a [`MatchField`] string fails.
#[derive(Debug, Error, PartialEq, Eq)]
#[error("unknown match field '{value}'")]
pub struct ParseMatchFieldError {
    /// Unrecognized string value.
    pub value: String,
}

impl MatchField {
    /// Returns the canonical serialized string value.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Any => "any",
            Self::Title => "title",
            Self::Body => "body",
            Self::Author => "author",
        }
    }
}

impl FromStr for MatchField {
    type Err = ParseMatchFieldError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let trimmed = s.trim();
        if trimmed.eq_ignore_ascii_case("any") {
            Ok(Self::Any)
        } else if trimmed.eq_ignore_ascii_case("title") {
            Ok(Self::Title)
        } else if trimmed.eq_ignore_ascii_case("body") {
            Ok(Self::Body)
        } else if trimmed.eq_ignore_ascii_case("author") {
            Ok(Self::Author)
        } else {
            Err(ParseMatchFieldError {
                value: s.to_owned(),
            })
        }
    }
}

/// Error returned when parsing a [`RulePattern`] fails.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum ParseRulePatternError {
    /// Pattern was empty or whitespace-only.
    #[error("rule pattern cannot be empty")]
    Empty,
    /// Pattern exceeded [`MAX_RULE_PATTERN_CHARS`].
    #[error("rule pattern is too long ({len} chars; max {MAX_RULE_PATTERN_CHARS})")]
    TooLong {
        /// Actual character count after trimming.
        len: usize,
    },
}

/// Validated, trimmed, non-empty rule name, keyword, author pattern, or semantic criterion.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct RulePattern(String);

impl RulePattern {
    /// Parses and validates a rule text pattern.
    ///
    /// # Errors
    /// Returns [`ParseRulePatternError`] if the trimmed string is empty or exceeds
    /// [`MAX_RULE_PATTERN_CHARS`].
    pub fn parse(raw: &str) -> Result<Self, ParseRulePatternError> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err(ParseRulePatternError::Empty);
        }
        let len = trimmed.chars().count();
        if len > MAX_RULE_PATTERN_CHARS {
            return Err(ParseRulePatternError::TooLong { len });
        }
        Ok(Self(trimmed.to_owned()))
    }

    /// Returns the trimmed pattern slice.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for RulePattern {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for RulePattern {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<RulePattern> for String {
    fn from(pattern: RulePattern) -> Self {
        pattern.0
    }
}

impl FromStr for RulePattern {
    type Err = ParseRulePatternError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl TryFrom<String> for RulePattern {
    type Error = ParseRulePatternError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

/// Error returned when compiling a [`CompiledRegex`] pattern fails.
#[derive(Debug, Error)]
pub enum ParseRegexPatternError {
    /// Pattern was empty or whitespace-only.
    #[error("regex pattern cannot be empty")]
    Empty,
    /// Pattern exceeded [`MAX_RULE_PATTERN_CHARS`].
    #[error("regex pattern is too long ({len} chars; max {MAX_RULE_PATTERN_CHARS})")]
    TooLong {
        /// Actual character count after trimming.
        len: usize,
    },
    /// Pattern failed to compile or exceeded the compiled-size `DoS` guard.
    #[error("invalid regex pattern '{pattern}': {source}")]
    Invalid {
        /// Raw pattern string.
        pattern: String,
        /// Underlying `regex` compilation error.
        #[source]
        source: regex::Error,
    },
}

/// Pre-compiled, case-insensitive, size-bounded regular expression witness.
#[derive(Clone, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct CompiledRegex {
    source: String,
    regex: Regex,
}

impl CompiledRegex {
    /// Parses and compiles a case-insensitive regular expression with a 1 MiB size limit.
    ///
    /// # Errors
    /// Returns [`ParseRegexPatternError`] if the trimmed pattern is empty, too long, invalid,
    /// or exceeds the compiled-size limit.
    pub fn parse(pattern: &str) -> Result<Self, ParseRegexPatternError> {
        let trimmed = pattern.trim();
        if trimmed.is_empty() {
            return Err(ParseRegexPatternError::Empty);
        }
        let len = trimmed.chars().count();
        if len > MAX_RULE_PATTERN_CHARS {
            return Err(ParseRegexPatternError::TooLong { len });
        }
        let regex = RegexBuilder::new(trimmed)
            .case_insensitive(true)
            .size_limit(MAX_REGEX_SIZE_BYTES)
            .build()
            .map_err(|source| ParseRegexPatternError::Invalid {
                pattern: trimmed.to_owned(),
                source,
            })?;
        Ok(Self {
            source: trimmed.to_owned(),
            regex,
        })
    }

    /// Returns the original trimmed pattern string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.source
    }

    /// Returns `true` if this regular expression matches anywhere inside `text`.
    #[must_use]
    pub fn is_match(&self, text: &str) -> bool {
        self.regex.is_match(text)
    }
}

impl fmt::Debug for CompiledRegex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_tuple("CompiledRegex").field(&self.source).finish()
    }
}

impl fmt::Display for CompiledRegex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.source)
    }
}

impl PartialEq for CompiledRegex {
    fn eq(&self, other: &Self) -> bool {
        self.source == other.source
    }
}

impl Eq for CompiledRegex {}

impl AsRef<str> for CompiledRegex {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl From<CompiledRegex> for String {
    fn from(value: CompiledRegex) -> Self {
        value.source
    }
}

impl FromStr for CompiledRegex {
    type Err = ParseRegexPatternError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl TryFrom<String> for CompiledRegex {
    type Error = ParseRegexPatternError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

/// Predicate determining whether a [`TriageRule`] matches an entry.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum TriageMatcher {
    /// Case-insensitive substring match against the selected field.
    Keyword {
        /// Keyword or phrase to match.
        pattern: RulePattern,
        /// Target entry field.
        field: MatchField,
    },
    /// Case-insensitive regular-expression match against the selected field.
    Regex {
        /// Pre-compiled regular expression.
        pattern: CompiledRegex,
        /// Target entry field.
        field: MatchField,
    },
    /// Case-insensitive substring match against the entry author.
    Author {
        /// Author substring to match.
        pattern: RulePattern,
    },
    /// Natural-language criterion scored by a configured semantic classifier.
    Semantic {
        /// Classification criterion prompt/label.
        criterion: RulePattern,
        /// Minimum confidence required to trigger the rule action.
        threshold: ConfidenceScore,
    },
}

/// Persistent entry triage rule (global or scoped to a single feed).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TriageRule {
    /// Unique rule identifier.
    pub id: TriageRuleId,
    /// Optional feed scope (`None` applies to all feeds).
    pub feed_id: Option<FeedId>,
    /// Human-readable rule name shown in match reasons.
    pub name: RulePattern,
    /// Action taken when the rule matches.
    pub action: TriageAction,
    /// Rule matching predicate.
    pub matcher: TriageMatcher,
    /// Whether this rule participates in classification.
    pub enabled: bool,
    /// Creation timestamp.
    pub created_at: UnixMillis,
    /// Last modification timestamp.
    pub updated_at: UnixMillis,
}

/// Input payload for creating a new [`TriageRule`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewTriageRule {
    /// Optional feed scope (`None` applies to all feeds).
    pub feed_id: Option<FeedId>,
    /// Human-readable rule name.
    pub name: RulePattern,
    /// Action taken when the rule matches.
    pub action: TriageAction,
    /// Rule matching predicate.
    pub matcher: TriageMatcher,
    /// Whether the rule starts enabled.
    pub enabled: bool,
}

/// Editable fields for updating an existing [`TriageRule`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriageRuleUpdate {
    /// Updated human-readable rule name.
    pub name: RulePattern,
    /// Updated optional feed scope (`None` makes the rule global).
    pub feed_id: Option<FeedId>,
    /// Updated action.
    pub action: TriageAction,
    /// Updated matcher predicate.
    pub matcher: TriageMatcher,
    /// Updated enabled flag.
    pub enabled: bool,
}

/// Outcome produced by classifying a single entry against active triage rules.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct TriageDecision {
    /// Resulting filter state (`Normal`, `Muted`, or `Highlighted`).
    pub filter_state: FilterState,
    /// Confidence score returned by a semantic scorer, if applicable.
    pub relevance_score: Option<ConfidenceScore>,
    /// Short human-readable explanation of why the rule matched.
    pub filter_reason: Option<String>,
}

impl TriageDecision {
    /// Returns the default neutral decision leaving an entry untouched.
    #[must_use]
    pub const fn normal() -> Self {
        Self {
            filter_state: FilterState::Normal,
            relevance_score: None,
            filter_reason: None,
        }
    }
}

/// Lightweight projection of an entry used when reapplying triage rules.
///
/// Omits heavy HTML columns (`summary_html`, `content_html`, `full_text_html`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TriageEntryCandidate {
    /// Entry identifier.
    pub id: EntryId,
    /// Parent feed identifier.
    pub feed_id: FeedId,
    /// Plain-text entry title.
    pub title: String,
    /// Stripped plain-text body.
    pub plain_text: String,
    /// Optional author name(s).
    pub author: Option<String>,
    /// Current persisted filter state (used to count cleared entries).
    pub filter_state: FilterState,
}

/// Summary counts returned after reapplying triage rules across existing entries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct ReapplyTriageStats {
    /// Number of entries evaluated.
    pub evaluated: u64,
    /// Number of entries whose state became or remained `Muted`.
    pub muted: u64,
    /// Number of entries whose state became or remained `Highlighted`.
    pub highlighted: u64,
    /// Number of previously triaged entries cleared back to `Normal`.
    pub cleared: u64,
}

/// Default Hugging Face repository identifier for the Tier 1 local zero-shot NLI classifier.
pub const DEFAULT_LOCAL_MODEL_ID: &str = "MoritzLaurer/ModernBERT-base-zeroshot-v2.0";

/// Maximum length in characters for each `<org>` / `<name>` segment in a [`ModelId`].
const MAX_MODEL_SEGMENT_LEN: usize = 80;

/// Compute backend preference for Tier 1 local semantic inference.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LocalDevicePreference {
    /// Automatically prefer an available GPU accelerator (e.g. Metal) and fall back to CPU.
    #[default]
    Auto,
    /// Force pure-CPU inference even when a GPU accelerator is available.
    Cpu,
    /// Require a GPU accelerator and fail initialization if none is available.
    Gpu,
}

/// Error returned when parsing a [`LocalDevicePreference`] string fails.
#[derive(Debug, Error, PartialEq, Eq)]
#[error("unknown local device preference '{value}' (expected 'auto', 'cpu', or 'gpu')")]
pub struct ParseLocalDevicePreferenceError {
    /// Unrecognized string value.
    pub value: String,
}

impl LocalDevicePreference {
    /// Returns the canonical serialized string representation.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Cpu => "cpu",
            Self::Gpu => "gpu",
        }
    }
}

impl FromStr for LocalDevicePreference {
    type Err = ParseLocalDevicePreferenceError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let trimmed = s.trim();
        if trimmed.eq_ignore_ascii_case("auto") {
            Ok(Self::Auto)
        } else if trimmed.eq_ignore_ascii_case("cpu") {
            Ok(Self::Cpu)
        } else if trimmed.eq_ignore_ascii_case("gpu") {
            Ok(Self::Gpu)
        } else {
            Err(ParseLocalDevicePreferenceError {
                value: s.to_owned(),
            })
        }
    }
}

/// Error returned when parsing a Hugging Face [`ModelId`] fails.
#[derive(Debug, Error, PartialEq, Eq)]
#[error(
    "invalid model id '{input}' (expected '<org>/<name>' with 1..=80 ASCII [A-Za-z0-9._-] chars per segment)"
)]
pub struct ParseModelIdError {
    /// Invalid raw model identifier string.
    pub input: String,
}

/// Validated Hugging Face repository identifier in `<org>/<name>` form.
///
/// Both segments are restricted to `1..=80` ASCII `[A-Za-z0-9._-]` characters with no leading or
/// trailing `.` and neither `.` nor `..`, making filesystem path traversal unrepresentable.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct ModelId(String);

impl ModelId {
    /// Parses and validates a Hugging Face `<org>/<name>` model identifier.
    ///
    /// # Errors
    /// Returns [`ParseModelIdError`] if `raw` does not contain exactly two `/`‑separated segments
    /// or either segment violates the length, character, or path-safety rules.
    pub fn parse(raw: &str) -> Result<Self, ParseModelIdError> {
        let trimmed = raw.trim();
        let Some((org, name)) = trimmed.split_once('/') else {
            return Err(ParseModelIdError {
                input: raw.to_owned(),
            });
        };
        if name.contains('/') || !is_valid_model_segment(org) || !is_valid_model_segment(name) {
            return Err(ParseModelIdError {
                input: raw.to_owned(),
            });
        }
        Ok(Self(trimmed.to_owned()))
    }

    /// Returns the canonical `<org>/<name>` identifier string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Returns a filesystem-safe directory slug (`<org>--<name>`).
    #[must_use]
    pub fn dir_slug(&self) -> String {
        self.0.replace('/', "--")
    }
}

fn is_valid_model_segment(segment: &str) -> bool {
    let len = segment.len();
    (1..=MAX_MODEL_SEGMENT_LEN).contains(&len)
        && segment != "."
        && segment != ".."
        && !segment.starts_with('.')
        && !segment.ends_with('.')
        && segment
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

impl AsRef<str> for ModelId {
    fn as_ref(&self) -> &str {
        self.as_str()
    }
}

impl fmt::Display for ModelId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl From<ModelId> for String {
    fn from(id: ModelId) -> Self {
        id.0
    }
}

impl FromStr for ModelId {
    type Err = ParseModelIdError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

impl TryFrom<String> for ModelId {
    type Error = ParseModelIdError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

/// Configuration for the embedded Tier 1 local ML semantic classifier.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalMlConfig {
    /// Hugging Face repository identifier for the classifier model.
    pub model: ModelId,
    /// Local directory holding `config.json`, `tokenizer.json`, and `model.safetensors`.
    pub model_dir: PathBuf,
    /// Preferred compute backend (`auto`, `cpu`, or `gpu`).
    pub device: LocalDevicePreference,
    /// Optional idle duration after which loaded model weights are dropped to reclaim RAM.
    pub idle_unload: Option<Duration>,
}

/// Runtime availability status of the optional Tier 1/2 semantic classifier.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum ClassifierStatus {
    /// Only deterministic Tier 0 rules are active.
    Disabled,
    /// Local CPU semantic inference model is active.
    LocalCpu {
        /// Loaded model identifier.
        model: String,
    },
    /// Local GPU-accelerated semantic inference model is active.
    LocalGpu {
        /// Active accelerator backend (e.g. `metal`, `cuda`).
        backend: String,
        /// Loaded model identifier.
        model: String,
    },
    /// Semantic classifier was configured but is currently unavailable.
    Unavailable {
        /// Human-readable reason explaining unavailability.
        reason: String,
    },
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confidence_score_validates_bounds_and_normalizes_negative_zero()
    -> Result<(), ConfidenceOutOfRangeError> {
        let neg_zero = ConfidenceScore::new(-0.0)?;
        let pos_zero = ConfidenceScore::new(0.0)?;
        assert_eq!(neg_zero, pos_zero);
        assert_eq!(neg_zero.value().to_bits(), 0.0_f32.to_bits());
        assert_eq!(neg_zero.as_percent(), 0);

        let full = ConfidenceScore::new(1.0)?;
        assert_eq!(full.as_percent(), 100);
        assert_eq!(ConfidenceScore::DEFAULT_THRESHOLD.as_percent(), 70);
        assert!(pos_zero < ConfidenceScore::DEFAULT_THRESHOLD);
        assert!(ConfidenceScore::DEFAULT_THRESHOLD < full);

        assert!(ConfidenceScore::new(-0.01).is_err());
        assert!(ConfidenceScore::new(1.01).is_err());
        assert!(ConfidenceScore::new(f32::NAN).is_err());
        assert!(ConfidenceScore::new(f32::INFINITY).is_err());
        assert!(ConfidenceScore::new(f32::NEG_INFINITY).is_err());
        Ok(())
    }

    #[test]
    fn compiled_regex_validates_and_matches_case_insensitively()
    -> Result<(), ParseRegexPatternError> {
        let re = CompiledRegex::parse(r"\brust\s+1\.\d+\b")?;
        assert_eq!(re.as_str(), r"\brust\s+1\.\d+\b");
        assert!(re.is_match("Announcing RUST 1.88 today"));
        assert!(!re.is_match("Python 3.13 released"));

        assert!(matches!(
            CompiledRegex::parse("   "),
            Err(ParseRegexPatternError::Empty)
        ));
        assert!(matches!(
            CompiledRegex::parse("[unclosed"),
            Err(ParseRegexPatternError::Invalid { .. })
        ));
        assert!(matches!(
            CompiledRegex::parse(&"a".repeat(MAX_RULE_PATTERN_CHARS + 1)),
            Err(ParseRegexPatternError::TooLong { .. })
        ));
        Ok(())
    }

    #[test]
    fn rule_pattern_trims_and_enforces_limits() -> Result<(), ParseRulePatternError> {
        let pat = RulePattern::parse("  sponsored  ")?;
        assert_eq!(pat.as_str(), "sponsored");
        assert!(matches!(
            RulePattern::parse("   "),
            Err(ParseRulePatternError::Empty)
        ));
        assert!(matches!(
            RulePattern::parse(&"x".repeat(MAX_RULE_PATTERN_CHARS + 1)),
            Err(ParseRulePatternError::TooLong { .. })
        ));
        Ok(())
    }

    #[test]
    fn model_id_validates_format_and_rejects_traversal() -> Result<(), ParseModelIdError> {
        let default = ModelId::parse(DEFAULT_LOCAL_MODEL_ID)?;
        assert_eq!(default.as_str(), DEFAULT_LOCAL_MODEL_ID);
        assert_eq!(
            default.dir_slug(),
            "MoritzLaurer--ModernBERT-base-zeroshot-v2.0"
        );

        let trimmed = ModelId::parse("  org_1/model-2.0  ")?;
        assert_eq!(trimmed.as_str(), "org_1/model-2.0");

        for invalid in [
            "",
            "single-segment",
            "a/b/c",
            "/name",
            "org/",
            "./model",
            "../model",
            "org/..",
            "org/.",
            ".org/model",
            "org/.model",
            "org./model",
            "org/model.",
            "org/mo del",
            "org\\name/model",
        ] {
            assert!(
                ModelId::parse(invalid).is_err(),
                "should reject {invalid:?}"
            );
        }

        let too_long = format!("{}/model", "a".repeat(MAX_MODEL_SEGMENT_LEN + 1));
        assert!(ModelId::parse(&too_long).is_err());
        Ok(())
    }

    #[test]
    fn local_device_preference_parses_and_round_trips_serde()
    -> Result<(), Box<dyn std::error::Error>> {
        for (input, expected, serialized) in [
            ("auto", LocalDevicePreference::Auto, "\"auto\""),
            ("CPU", LocalDevicePreference::Cpu, "\"cpu\""),
            ("  gpu ", LocalDevicePreference::Gpu, "\"gpu\""),
        ] {
            let parsed: LocalDevicePreference = input.parse()?;
            assert_eq!(parsed, expected);
            assert_eq!(serde_json::to_string(&parsed)?, serialized);
            assert_eq!(
                serde_json::from_str::<LocalDevicePreference>(serialized)?,
                expected
            );
        }
        assert!("tpu".parse::<LocalDevicePreference>().is_err());
        Ok(())
    }

    #[test]
    fn triage_matcher_serde_round_trip() -> Result<(), Box<dyn std::error::Error>> {
        let matchers = vec![
            TriageMatcher::Keyword {
                pattern: RulePattern::parse("rust")?,
                field: MatchField::Title,
            },
            TriageMatcher::Regex {
                pattern: CompiledRegex::parse(r"sponsor(ed)?")?,
                field: MatchField::Any,
            },
            TriageMatcher::Author {
                pattern: RulePattern::parse("alice")?,
            },
            TriageMatcher::Semantic {
                criterion: RulePattern::parse("deep systems engineering")?,
                threshold: ConfidenceScore::new(0.85)?,
            },
        ];

        for matcher in matchers {
            let json = serde_json::to_string(&matcher)?;
            let decoded: TriageMatcher = serde_json::from_str(&json)?;
            assert_eq!(decoded, matcher);
        }
        Ok(())
    }
}
