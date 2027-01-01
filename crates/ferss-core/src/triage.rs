//! Deterministic Tier 0 triage classifier and pluggable async Tier 1/2 semantic scoring interface.

pub mod cache;
#[cfg(feature = "local-ml")]
pub mod local_ml;
pub mod models;

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::future::Future;
use std::ops::Range;
use std::pin::Pin;
use std::sync::Arc;

use thiserror::Error;

pub use cache::{MAX_SCORE_CACHE_ENTRIES, SemanticScoreCache};
use cache::{hash_text, normalize_clause};

#[cfg(feature = "local-ml")]
pub use local_ml::{
    ActiveDevice, InitLocalMlError, ModernBertNliScorer, ProbeDeviceError, probe_device,
};
pub use models::{
    DownloadModelError, InstalledModel, ListModelsError, MODEL_FILES, download_hf_model,
    download_model_from_base, is_model_installed, list_installed_models, model_dir_for,
};

use crate::domain::{
    ClassifierStatus, ConfidenceScore, FeedId, MatchField, TriageAction, TriageDecision,
    TriageMatcher, TriageRule,
};

/// Boxed `Send` future returned by [`SemanticScorer`] implementations.
pub type SemanticScoreFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Maximum characters sent to a [`SemanticScorer`] so huge articles do not blow up token limits.
const MAX_SEMANTIC_TEXT_CHARS: usize = 2_000;

/// Entry text fields evaluated during triage classification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TriageInput<'a> {
    /// Parent feed identifier used to scope per-feed rules.
    pub feed_id: FeedId,
    /// Entry title.
    pub title: &'a str,
    /// Stripped plain-text body.
    pub plain_text: &'a str,
    /// Optional author name.
    pub author: Option<&'a str>,
}

/// Error returned by a [`SemanticScorer`] backend when scoring criteria fails.
#[derive(Debug, Error)]
pub enum SemanticScoreError {
    /// The configured semantic classifier backend is currently unavailable.
    #[error("semantic classifier unavailable: {reason}")]
    Unavailable {
        /// Human-readable unavailability reason.
        reason: String,
    },
    /// Inference or remote scoring request failed.
    #[error("semantic classification failed: {reason}")]
    Inference {
        /// Human-readable failure message.
        reason: String,
    },
    /// Backend returned a score vector whose length did not match the requested criteria.
    #[error("semantic classifier returned {actual} scores for {expected} criteria")]
    LengthMismatch {
        /// Number of criteria submitted.
        expected: usize,
        /// Number of scores returned.
        actual: usize,
    },
}

/// Optional async semantic classifier (local `candle` encoder or remote HTTP decision API).
///
/// Implementations score multiple natural-language criteria against a single entry text in one
/// batched call so multi-rule classification stays fast and cost-effective.
pub trait SemanticScorer: Send + Sync + fmt::Debug {
    /// Reports the runtime availability status of this classifier backend.
    fn status(&self) -> ClassifierStatus;

    /// Scores each criterion in `criteria` against `text`, returning one [`ConfidenceScore`] per
    /// criterion in the same order.
    fn score_criteria<'a>(
        &'a self,
        text: &'a str,
        criteria: &'a [&'a str],
    ) -> SemanticScoreFuture<'a, Result<Vec<ConfidenceScore>, SemanticScoreError>>;

    /// Unloads cached model resources if the backend supports idle unloading and has been idle
    /// longer than its configured threshold.
    fn maybe_unload_idle(&self) {}
}

/// Entry classification engine running deterministic Tier 0 rules first and optionally delegating
/// unmatched entries to a configured [`SemanticScorer`].
#[derive(Debug, Default)]
pub struct TriageEngine {
    semantic: Option<Arc<dyn SemanticScorer>>,
    score_cache: SemanticScoreCache,
}

struct SemanticCandidate<'a> {
    rule: &'a TriageRule,
    clause_range: Range<usize>,
    threshold: ConfidenceScore,
}

struct SemanticBatch<'a> {
    candidates: Vec<SemanticCandidate<'a>>,
    clauses: Vec<&'a str>,
}

impl TriageEngine {
    /// Creates an engine using only deterministic Tier 0 rules (zero ML dependencies).
    #[must_use]
    pub const fn tier0_only() -> Self {
        Self {
            semantic: None,
            score_cache: SemanticScoreCache::new(),
        }
    }

    /// Creates an engine that runs Tier 0 rules first and falls back to `scorer` for enabled
    /// semantic rules.
    #[must_use]
    pub fn with_semantic_scorer(scorer: Arc<dyn SemanticScorer>) -> Self {
        Self {
            semantic: Some(scorer),
            score_cache: SemanticScoreCache::new(),
        }
    }

    /// Returns the runtime status of the configured classifier backend.
    #[must_use]
    pub fn status(&self) -> ClassifierStatus {
        self.semantic
            .as_ref()
            .map_or(ClassifierStatus::Disabled, |scorer| scorer.status())
    }

    /// Asks the configured semantic scorer (if any) to release cached model memory when idle.
    pub fn maybe_unload_idle(&self) {
        if let Some(scorer) = &self.semantic {
            scorer.maybe_unload_idle();
        }
    }

    /// Evaluates enabled deterministic (non-semantic) rules matching `input.feed_id`.
    ///
    /// Priority order:
    /// 1. Per-feed rules before global rules.
    /// 2. Within each scope, [`TriageAction::Highlight`] before [`TriageAction::Mute`].
    /// 3. Original slice order for ties.
    #[must_use]
    pub fn evaluate_tier0(rules: &[TriageRule], input: &TriageInput<'_>) -> Option<TriageDecision> {
        let mut candidates: Vec<(u8, u8, usize, &TriageRule)> = rules
            .iter()
            .enumerate()
            .filter(|(_, rule)| rule_applies_to_feed(rule, input.feed_id))
            .filter(|(_, rule)| !matches!(rule.matcher, TriageMatcher::Semantic { .. }))
            .map(|(idx, rule)| (scope_rank(rule), action_rank(rule.action), idx, rule))
            .collect();
        candidates.sort_by_key(|&(scope, action, idx, _)| (scope, action, idx));

        candidates
            .into_iter()
            .find(|(_, _, _, rule)| matches_tier0(&rule.matcher, input))
            .map(|(_, _, _, rule)| TriageDecision {
                filter_state: rule.action.filter_state(),
                relevance_score: None,
                filter_reason: Some(format!("Rule: {}", rule.name)),
            })
    }

    /// Classifies `input` against `rules`, short-circuiting immediately on any Tier 0 match and
    /// gracefully falling back to [`TriageDecision::normal`] if semantic scoring fails.
    pub async fn classify(&self, rules: &[TriageRule], input: &TriageInput<'_>) -> TriageDecision {
        if let Some(decision) = Self::evaluate_tier0(rules, input) {
            return decision;
        }

        let Some(scorer) = &self.semantic else {
            return TriageDecision::normal();
        };

        let Some(batch) = collect_semantic_batch(rules, input.feed_id) else {
            return TriageDecision::normal();
        };
        let text = build_semantic_text(input);
        if text.is_empty() {
            return TriageDecision::normal();
        }

        let status = scorer.status();
        let model_key = model_cache_key(&status);
        let text_hash = model_key.map(|_| hash_text(&text));

        let mut resolved: Vec<Option<ConfidenceScore>> = vec![None; batch.clauses.len()];
        let mut clause_to_missing: Vec<Option<usize>> = vec![None; batch.clauses.len()];
        let mut missing_clauses: Vec<&str> = Vec::new();
        let mut missing_norm_to_idx: HashMap<String, usize> = HashMap::new();
        let mut missing_norms: Vec<String> = Vec::new();

        for (idx, &clause) in batch.clauses.iter().enumerate() {
            let norm = normalize_clause(clause);
            if let (Some(model), Some(hash)) = (model_key, text_hash)
                && let Some(score) = self.score_cache.lookup(model, hash, &norm)
            {
                resolved[idx] = Some(score);
                continue;
            }
            if let Some(&missing_idx) = missing_norm_to_idx.get(&norm) {
                clause_to_missing[idx] = Some(missing_idx);
            } else {
                let missing_idx = missing_clauses.len();
                missing_clauses.push(clause);
                missing_norm_to_idx.insert(norm.clone(), missing_idx);
                missing_norms.push(norm);
                clause_to_missing[idx] = Some(missing_idx);
            }
        }

        if !missing_clauses.is_empty() {
            let new_scores = match scorer.score_criteria(&text, &missing_clauses).await {
                Ok(values) => values,
                Err(err) => {
                    // Semantic classifier errors must never break feed polling or triage reapplication.
                    tracing::warn!(
                        feed_id = %input.feed_id,
                        error = %err,
                        "semantic triage classification failed; leaving entry normal"
                    );
                    return TriageDecision::normal();
                }
            };
            if new_scores.len() != missing_clauses.len() {
                tracing::warn!(
                    feed_id = %input.feed_id,
                    expected = missing_clauses.len(),
                    actual = new_scores.len(),
                    "semantic classifier score count mismatch; leaving entry normal"
                );
                return TriageDecision::normal();
            }

            if let (Some(model), Some(hash)) = (model_key, text_hash) {
                for (norm, &score) in missing_norms.iter().zip(&new_scores) {
                    self.score_cache.insert(model, hash, norm, score);
                }
            }
            for (slot, missing_idx) in resolved.iter_mut().zip(clause_to_missing) {
                if let Some(m_idx) = missing_idx {
                    *slot = Some(new_scores[m_idx]);
                }
            }
        }

        let Some(predictions) = resolved.into_iter().collect::<Option<Vec<_>>>() else {
            return TriageDecision::normal();
        };

        pick_semantic_decision(&batch, &predictions)
    }
}

const fn model_cache_key(status: &ClassifierStatus) -> Option<&str> {
    match status {
        ClassifierStatus::LocalCpu { model } | ClassifierStatus::LocalGpu { model, .. } => {
            Some(model.as_str())
        }
        ClassifierStatus::Disabled | ClassifierStatus::Unavailable { .. } => None,
    }
}

fn collect_semantic_batch(rules: &[TriageRule], feed_id: FeedId) -> Option<SemanticBatch<'_>> {
    struct Entry<'a> {
        scope: u8,
        action: u8,
        idx: usize,
        rule: &'a TriageRule,
        clauses: Vec<&'a str>,
        threshold: ConfidenceScore,
    }

    let mut entries: Vec<Entry<'_>> = rules
        .iter()
        .enumerate()
        .filter(|(_, rule)| rule_applies_to_feed(rule, feed_id))
        .filter_map(|(idx, rule)| match &rule.matcher {
            TriageMatcher::Semantic {
                criterion,
                threshold,
            } => {
                let clauses = split_semantic_clauses(criterion.as_str());
                (!clauses.is_empty()).then_some(Entry {
                    scope: scope_rank(rule),
                    action: action_rank(rule.action),
                    idx,
                    rule,
                    clauses,
                    threshold: *threshold,
                })
            }
            TriageMatcher::Keyword { .. }
            | TriageMatcher::Regex { .. }
            | TriageMatcher::Author { .. } => None,
        })
        .collect();
    if entries.is_empty() {
        return None;
    }
    entries.sort_by_key(|e| (e.scope, e.action, e.idx));

    let mut clauses = Vec::new();
    let mut candidates = Vec::with_capacity(entries.len());
    for entry in entries {
        let start = clauses.len();
        clauses.extend(entry.clauses);
        let end = clauses.len();
        candidates.push(SemanticCandidate {
            rule: entry.rule,
            clause_range: start..end,
            threshold: entry.threshold,
        });
    }
    Some(SemanticBatch {
        candidates,
        clauses,
    })
}

fn pick_semantic_decision(
    batch: &SemanticBatch<'_>,
    predictions: &[ConfidenceScore],
) -> TriageDecision {
    batch
        .candidates
        .iter()
        .find_map(|candidate| {
            let is_multi_clause = candidate.clause_range.len() > 1;
            let (best_clause, best_score) = batch.clauses[candidate.clause_range.clone()]
                .iter()
                .copied()
                .zip(predictions[candidate.clause_range.clone()].iter().copied())
                .reduce(
                    |(best_c, best_s), (c, s)| {
                        if s > best_s { (c, s) } else { (best_c, best_s) }
                    },
                )?;
            if best_score < candidate.threshold {
                return None;
            }
            let filter_reason = if is_multi_clause {
                format!(
                    "Topic: {} — {} ({}%)",
                    candidate.rule.name,
                    best_clause,
                    best_score.as_percent()
                )
            } else {
                format!(
                    "Topic: {} ({}%)",
                    candidate.rule.name,
                    best_score.as_percent()
                )
            };
            Some(TriageDecision {
                filter_state: candidate.rule.action.filter_state(),
                relevance_score: Some(best_score),
                filter_reason: Some(filter_reason),
            })
        })
        .unwrap_or_else(TriageDecision::normal)
}

/// Splits a natural-language semantic criterion into independent OR clauses on commas,
/// semicolons, and newlines, stripping a single leading `or ` or `and ` connector while keeping
/// mid-phrase conjunctions intact.
fn split_semantic_clauses(criterion: &str) -> Vec<&str> {
    let mut seen = HashSet::new();
    let mut clauses = Vec::new();
    for raw in criterion.split([',', ';', '\n']) {
        let trimmed = raw.trim();
        let cleaned = strip_leading_conjunction(trimmed);
        if cleaned.is_empty() {
            continue;
        }
        if seen.insert(cleaned.to_lowercase()) {
            clauses.push(cleaned);
        }
    }
    clauses
}

fn strip_leading_conjunction(segment: &str) -> &str {
    for prefix in ["or ", "and "] {
        if let Some(rest) = segment
            .get(..prefix.len())
            .filter(|head| head.eq_ignore_ascii_case(prefix))
            .map(|_| segment[prefix.len()..].trim())
            .filter(|rest| !rest.is_empty())
        {
            return rest;
        }
    }
    segment
}

fn rule_applies_to_feed(rule: &TriageRule, feed_id: FeedId) -> bool {
    rule.enabled && rule.feed_id.is_none_or(|scoped_id| scoped_id == feed_id)
}

const fn scope_rank(rule: &TriageRule) -> u8 {
    if rule.feed_id.is_some() { 0 } else { 1 }
}

const fn action_rank(action: TriageAction) -> u8 {
    match action {
        TriageAction::Highlight => 0,
        TriageAction::Mute => 1,
    }
}

fn build_semantic_text(input: &TriageInput<'_>) -> String {
    let title = input.title.trim();
    let body = input.plain_text.trim();
    if title.is_empty() {
        truncate_chars(body, MAX_SEMANTIC_TEXT_CHARS).to_owned()
    } else if body.is_empty() {
        truncate_chars(title, MAX_SEMANTIC_TEXT_CHARS).to_owned()
    } else {
        let title_part = truncate_chars(title, MAX_SEMANTIC_TEXT_CHARS);
        let title_chars = title_part.chars().count();
        let remaining = MAX_SEMANTIC_TEXT_CHARS.saturating_sub(title_chars.saturating_add(2));
        if remaining == 0 {
            title_part.to_owned()
        } else {
            format!("{title_part}\n\n{}", truncate_chars(body, remaining))
        }
    }
}

fn truncate_chars(text: &str, max_chars: usize) -> &str {
    text.char_indices()
        .nth(max_chars)
        .map_or(text, |(byte_idx, _)| &text[..byte_idx])
}

fn non_empty_author(author: Option<&str>) -> Option<&str> {
    author.map(str::trim).filter(|a| !a.is_empty())
}

fn matches_tier0(matcher: &TriageMatcher, input: &TriageInput<'_>) -> bool {
    match matcher {
        TriageMatcher::Keyword { pattern, field } => {
            matches_field(*field, input, |text| contains_ci(text, pattern.as_str()))
        }
        TriageMatcher::Regex { pattern, field } => {
            matches_field(*field, input, |text| pattern.is_match(text))
        }
        TriageMatcher::Author { pattern } => non_empty_author(input.author)
            .is_some_and(|author| contains_ci(author, pattern.as_str())),
        TriageMatcher::Semantic { .. } => false,
    }
}

fn matches_field(
    field: MatchField,
    input: &TriageInput<'_>,
    predicate: impl Fn(&str) -> bool,
) -> bool {
    match field {
        MatchField::Title => predicate(input.title),
        MatchField::Body => predicate(input.plain_text),
        MatchField::Author => non_empty_author(input.author).is_some_and(predicate),
        MatchField::Any => {
            predicate(input.title)
                || predicate(input.plain_text)
                || non_empty_author(input.author).is_some_and(predicate)
        }
    }
}

fn contains_ci(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() {
        return false;
    }
    if haystack.is_ascii() && needle.is_ascii() {
        let needle_bytes = needle.as_bytes();
        haystack
            .as_bytes()
            .windows(needle_bytes.len())
            .any(|window| window.eq_ignore_ascii_case(needle_bytes))
    } else {
        haystack.to_lowercase().contains(&needle.to_lowercase())
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::*;
    use crate::domain::{CompiledRegex, FilterState, RulePattern, TriageRuleId, UnixMillis};

    fn make_rule(
        feed_id: Option<FeedId>,
        name: &str,
        action: TriageAction,
        matcher: TriageMatcher,
        enabled: bool,
    ) -> Result<TriageRule, Box<dyn std::error::Error>> {
        let now = UnixMillis::from_millis(1_000);
        Ok(TriageRule {
            id: TriageRuleId::new(),
            feed_id,
            name: RulePattern::parse(name)?,
            action,
            matcher,
            enabled,
            created_at: now,
            updated_at: now,
        })
    }

    #[derive(Debug)]
    struct MockScorer {
        calls: AtomicUsize,
        result: Result<Vec<f32>, &'static str>,
    }

    impl SemanticScorer for MockScorer {
        fn status(&self) -> ClassifierStatus {
            ClassifierStatus::LocalCpu {
                model: "mock-encoder".to_owned(),
            }
        }

        fn score_criteria<'a>(
            &'a self,
            _text: &'a str,
            _criteria: &'a [&'a str],
        ) -> SemanticScoreFuture<'a, Result<Vec<ConfidenceScore>, SemanticScoreError>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            let outcome = match &self.result {
                Ok(values) => values
                    .iter()
                    .map(|&v| ConfidenceScore::new(v))
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(|err| SemanticScoreError::Inference {
                        reason: err.to_string(),
                    }),
                Err(msg) => Err(SemanticScoreError::Unavailable {
                    reason: (*msg).to_owned(),
                }),
            };
            Box::pin(async move { outcome })
        }
    }

    #[test]
    fn tier0_priority_per_feed_before_global_and_highlight_before_mute()
    -> Result<(), Box<dyn std::error::Error>> {
        let feed_a = FeedId::new();
        let feed_b = FeedId::new();

        let global_mute = make_rule(
            None,
            "Global Mute Rust",
            TriageAction::Mute,
            TriageMatcher::Keyword {
                pattern: RulePattern::parse("rust")?,
                field: MatchField::Any,
            },
            true,
        )?;
        let global_highlight = make_rule(
            None,
            "Global Highlight Rust",
            TriageAction::Highlight,
            TriageMatcher::Keyword {
                pattern: RulePattern::parse("rust")?,
                field: MatchField::Title,
            },
            true,
        )?;
        let feed_mute = make_rule(
            Some(feed_a),
            "Feed A Mute",
            TriageAction::Mute,
            TriageMatcher::Regex {
                pattern: CompiledRegex::parse(r"rust\s+1\.\d+")?,
                field: MatchField::Title,
            },
            true,
        )?;
        let disabled_feed_highlight = make_rule(
            Some(feed_a),
            "Disabled Highlight",
            TriageAction::Highlight,
            TriageMatcher::Author {
                pattern: RulePattern::parse("alice")?,
            },
            false,
        )?;

        let rules = vec![
            global_mute,
            global_highlight,
            feed_mute,
            disabled_feed_highlight,
        ];
        let input_a = TriageInput {
            feed_id: feed_a,
            title: "Rust 1.88 release notes",
            plain_text: "Details about the compiler.",
            author: Some("Alice"),
        };
        let decision_a = TriageEngine::evaluate_tier0(&rules, &input_a).ok_or("expected match")?;
        assert_eq!(decision_a.filter_state, FilterState::Muted);
        assert_eq!(
            decision_a.filter_reason.as_deref(),
            Some("Rule: Feed A Mute")
        );

        let input_b = TriageInput {
            feed_id: feed_b,
            title: "Rust 1.88 release notes",
            plain_text: "Details about the compiler.",
            author: None,
        };
        let decision_b = TriageEngine::evaluate_tier0(&rules, &input_b).ok_or("expected match")?;
        assert_eq!(decision_b.filter_state, FilterState::Highlighted);
        assert_eq!(
            decision_b.filter_reason.as_deref(),
            Some("Rule: Global Highlight Rust")
        );
        Ok(())
    }

    #[test]
    fn tier0_matches_across_fields_and_unicode_case() -> Result<(), Box<dyn std::error::Error>> {
        let feed_id = FeedId::new();
        let author_rule = make_rule(
            None,
            "Sponsored Author",
            TriageAction::Mute,
            TriageMatcher::Author {
                pattern: RulePattern::parse("büro")?,
            },
            true,
        )?;
        let body_rule = make_rule(
            None,
            "Body Only",
            TriageAction::Highlight,
            TriageMatcher::Keyword {
                pattern: RulePattern::parse("allocator")?,
                field: MatchField::Body,
            },
            true,
        )?;
        let rules = vec![author_rule, body_rule];

        let author_hit = TriageInput {
            feed_id,
            title: "Unrelated title",
            plain_text: "Unrelated body",
            author: Some("BÜRO Editorial"),
        };
        assert_eq!(
            TriageEngine::evaluate_tier0(&rules, &author_hit).map(|d| d.filter_state),
            Some(FilterState::Muted)
        );

        let title_only = TriageInput {
            feed_id,
            title: "Allocator deep dive",
            plain_text: "Nothing matches here.",
            author: None,
        };
        assert!(TriageEngine::evaluate_tier0(&rules, &title_only).is_none());

        let body_hit = TriageInput {
            feed_id,
            title: "Memory notes",
            plain_text: "Custom Allocator benchmarks.",
            author: None,
        };
        assert_eq!(
            TriageEngine::evaluate_tier0(&rules, &body_hit).map(|d| d.filter_state),
            Some(FilterState::Highlighted)
        );
        Ok(())
    }

    #[tokio::test]
    async fn tier0_short_circuits_semantic_scorer_and_batches_criteria()
    -> Result<(), Box<dyn std::error::Error>> {
        let feed_id = FeedId::new();
        let tier0 = make_rule(
            None,
            "Exact Match",
            TriageAction::Highlight,
            TriageMatcher::Keyword {
                pattern: RulePattern::parse("kernel")?,
                field: MatchField::Title,
            },
            true,
        )?;
        let sem_mute = make_rule(
            None,
            "Crypto Promo",
            TriageAction::Mute,
            TriageMatcher::Semantic {
                criterion: RulePattern::parse("cryptocurrency promotion")?,
                threshold: ConfidenceScore::new(0.75)?,
            },
            true,
        )?;
        let sem_highlight = make_rule(
            None,
            "Systems",
            TriageAction::Highlight,
            TriageMatcher::Semantic {
                criterion: RulePattern::parse("systems programming")?,
                threshold: ConfidenceScore::new(0.70)?,
            },
            true,
        )?;
        let rules = vec![tier0, sem_mute, sem_highlight];

        let scorer = Arc::new(MockScorer {
            calls: AtomicUsize::new(0),
            result: Ok(vec![0.82, 0.91]),
        });
        let engine =
            TriageEngine::with_semantic_scorer(Arc::clone(&scorer) as Arc<dyn SemanticScorer>);
        assert_eq!(
            engine.status(),
            ClassifierStatus::LocalCpu {
                model: "mock-encoder".to_owned(),
            }
        );

        // Tier 0 match must not invoke semantic scorer at all.
        let hit_tier0 = engine
            .classify(
                &rules,
                &TriageInput {
                    feed_id,
                    title: "Linux Kernel 7.0",
                    plain_text: "Notes",
                    author: None,
                },
            )
            .await;
        assert_eq!(hit_tier0.filter_state, FilterState::Highlighted);
        assert_eq!(hit_tier0.relevance_score, None);
        assert_eq!(scorer.calls.load(Ordering::SeqCst), 0);

        // Unmatched Tier 0 invokes semantic scorer once for both criteria and prefers Highlight over Mute.
        let hit_sem = engine
            .classify(
                &rules,
                &TriageInput {
                    feed_id,
                    title: "Lock-free ring buffers",
                    plain_text: "Deep systems talk",
                    author: None,
                },
            )
            .await;
        assert_eq!(scorer.calls.load(Ordering::SeqCst), 1);
        assert_eq!(hit_sem.filter_state, FilterState::Highlighted);
        assert_eq!(hit_sem.relevance_score, Some(ConfidenceScore::new(0.82)?));
        assert_eq!(
            hit_sem.filter_reason.as_deref(),
            Some("Topic: Systems (82%)")
        );
        Ok(())
    }

    #[tokio::test]
    async fn semantic_scorer_error_degrades_gracefully_to_normal()
    -> Result<(), Box<dyn std::error::Error>> {
        let feed_id = FeedId::new();
        let rule = make_rule(
            None,
            "Flaky Topic",
            TriageAction::Mute,
            TriageMatcher::Semantic {
                criterion: RulePattern::parse("press release")?,
                threshold: ConfidenceScore::DEFAULT_THRESHOLD,
            },
            true,
        )?;
        let scorer = Arc::new(MockScorer {
            calls: AtomicUsize::new(0),
            result: Err("model crashed"),
        });
        let engine = TriageEngine::with_semantic_scorer(scorer);
        let decision = engine
            .classify(
                &[rule],
                &TriageInput {
                    feed_id,
                    title: "Company announces partnership",
                    plain_text: "Press text",
                    author: None,
                },
            )
            .await;
        assert_eq!(decision, TriageDecision::normal());
        Ok(())
    }

    #[tokio::test]
    async fn semantic_text_truncates_on_char_boundary_and_skips_empty_input()
    -> Result<(), Box<dyn std::error::Error>> {
        let feed_id = FeedId::new();
        let long_body = "é".repeat(MAX_SEMANTIC_TEXT_CHARS + 500);
        let composed = build_semantic_text(&TriageInput {
            feed_id,
            title: "  Headline  ",
            plain_text: &long_body,
            author: Some("   "),
        });
        assert!(composed.starts_with("Headline\n\n"));
        assert_eq!(composed.chars().count(), MAX_SEMANTIC_TEXT_CHARS);

        assert_eq!(
            build_semantic_text(&TriageInput {
                feed_id,
                title: "  Only Title  ",
                plain_text: "   ",
                author: None,
            }),
            "Only Title"
        );
        assert_eq!(
            build_semantic_text(&TriageInput {
                feed_id,
                title: "  ",
                plain_text: "  Only Body  ",
                author: Some(""),
            }),
            "Only Body"
        );

        let rule = make_rule(
            None,
            "Topic",
            TriageAction::Mute,
            TriageMatcher::Semantic {
                criterion: RulePattern::parse("marketing")?,
                threshold: ConfidenceScore::DEFAULT_THRESHOLD,
            },
            true,
        )?;
        let scorer = Arc::new(MockScorer {
            calls: AtomicUsize::new(0),
            result: Ok(vec![0.99]),
        });
        let engine =
            TriageEngine::with_semantic_scorer(Arc::clone(&scorer) as Arc<dyn SemanticScorer>);
        let decision = engine
            .classify(
                &[rule],
                &TriageInput {
                    feed_id,
                    title: "   ",
                    plain_text: "",
                    author: Some(""),
                },
            )
            .await;
        assert_eq!(decision, TriageDecision::normal());
        assert_eq!(scorer.calls.load(Ordering::SeqCst), 0);

        // Blank author must not trigger a regex matching empty strings.
        let empty_author_rule = make_rule(
            None,
            "Empty Author",
            TriageAction::Mute,
            TriageMatcher::Regex {
                pattern: CompiledRegex::parse("^$")?,
                field: MatchField::Author,
            },
            true,
        )?;
        assert!(
            TriageEngine::evaluate_tier0(
                &[empty_author_rule],
                &TriageInput {
                    feed_id,
                    title: "Post",
                    plain_text: "Body",
                    author: Some("   "),
                },
            )
            .is_none()
        );
        Ok(())
    }

    #[test]
    fn split_semantic_clauses_handles_commas_semicolons_newlines_and_leading_or() {
        let criterion = "Rust programming, Chaos Communication Congress (*c3) talks, AI security or tooling, or notable new open source project";
        assert_eq!(
            split_semantic_clauses(criterion),
            vec![
                "Rust programming",
                "Chaos Communication Congress (*c3) talks",
                "AI security or tooling",
                "notable new open source project",
            ]
        );

        assert_eq!(
            split_semantic_clauses("  Rust; rust\n and systems,\n  or,  kernels  "),
            vec!["Rust", "systems", "or", "kernels"]
        );
        assert_eq!(split_semantic_clauses("single topic"), vec!["single topic"]);
        assert_eq!(split_semantic_clauses(" , ; \n "), [] as [&str; 0]);
    }

    #[derive(Debug)]
    struct CapturingScorer {
        calls: AtomicUsize,
        captured: std::sync::Mutex<Vec<Vec<String>>>,
        scores: Vec<f32>,
    }

    impl SemanticScorer for CapturingScorer {
        fn status(&self) -> ClassifierStatus {
            ClassifierStatus::LocalCpu {
                model: "capturing-encoder".to_owned(),
            }
        }

        fn score_criteria<'a>(
            &'a self,
            _text: &'a str,
            criteria: &'a [&'a str],
        ) -> SemanticScoreFuture<'a, Result<Vec<ConfidenceScore>, SemanticScoreError>> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if let Ok(mut guard) = self.captured.lock() {
                guard.push(criteria.iter().map(|s| (*s).to_owned()).collect());
            }
            let outcome = self
                .scores
                .iter()
                .map(|&v| ConfidenceScore::new(v))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|err| SemanticScoreError::Inference {
                    reason: err.to_string(),
                });
            Box::pin(async move { outcome })
        }
    }

    #[tokio::test]
    async fn multi_clause_semantic_rule_uses_max_clause_score_and_reports_matched_clause()
    -> Result<(), Box<dyn std::error::Error>> {
        let feed_id = FeedId::new();
        let multi = make_rule(
            None,
            "Global Tier 2",
            TriageAction::Highlight,
            TriageMatcher::Semantic {
                criterion: RulePattern::parse(
                    "Rust programming, Chaos Communication Congress (*c3) talks, AI security or tooling, or notable new open source project",
                )?,
                threshold: ConfidenceScore::new(0.70)?,
            },
            true,
        )?;
        let single = make_rule(
            None,
            "Fallback Mute",
            TriageAction::Mute,
            TriageMatcher::Semantic {
                criterion: RulePattern::parse("sports news")?,
                threshold: ConfidenceScore::new(0.70)?,
            },
            true,
        )?;
        let scorer = Arc::new(CapturingScorer {
            calls: AtomicUsize::new(0),
            captured: std::sync::Mutex::new(Vec::new()),
            // Highest score is clause index 1 ("Chaos Communication Congress (*c3) talks").
            scores: vec![0.12, 0.89, 0.30, 0.89, 0.05],
        });
        let engine =
            TriageEngine::with_semantic_scorer(Arc::clone(&scorer) as Arc<dyn SemanticScorer>);

        let decision = engine
            .classify(
                &[multi, single],
                &TriageInput {
                    feed_id,
                    title: "40C3 news",
                    plain_text: "Talks from Hamburg",
                    author: None,
                },
            )
            .await;

        assert_eq!(scorer.calls.load(Ordering::SeqCst), 1);
        let captured = scorer
            .captured
            .lock()
            .map_err(|_| "mutex poisoned")?
            .clone();
        assert_eq!(
            captured,
            vec![vec![
                "Rust programming",
                "Chaos Communication Congress (*c3) talks",
                "AI security or tooling",
                "notable new open source project",
                "sports news",
            ]]
        );
        assert_eq!(decision.filter_state, FilterState::Highlighted);
        assert_eq!(decision.relevance_score, Some(ConfidenceScore::new(0.89)?));
        assert_eq!(
            decision.filter_reason.as_deref(),
            Some("Topic: Global Tier 2 — Chaos Communication Congress (*c3) talks (89%)")
        );
        Ok(())
    }

    #[derive(Debug)]
    struct DynamicModelScorer {
        model: std::sync::Mutex<String>,
        captured: std::sync::Mutex<Vec<Vec<String>>>,
        score_map: HashMap<String, f32>,
    }

    impl SemanticScorer for DynamicModelScorer {
        fn status(&self) -> ClassifierStatus {
            let model = self
                .model
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .clone();
            ClassifierStatus::LocalCpu { model }
        }

        fn score_criteria<'a>(
            &'a self,
            _text: &'a str,
            criteria: &'a [&'a str],
        ) -> SemanticScoreFuture<'a, Result<Vec<ConfidenceScore>, SemanticScoreError>> {
            self.captured
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .push(criteria.iter().map(|s| (*s).to_owned()).collect());
            let outcome = criteria
                .iter()
                .map(|clause| {
                    let val = self
                        .score_map
                        .get(&clause.trim().to_lowercase())
                        .copied()
                        .unwrap_or(0.10);
                    ConfidenceScore::new(val)
                })
                .collect::<Result<Vec<_>, _>>()
                .map_err(|err| SemanticScoreError::Inference {
                    reason: err.to_string(),
                });
            Box::pin(async move { outcome })
        }
    }

    fn make_dynamic_scorer() -> Arc<DynamicModelScorer> {
        Arc::new(DynamicModelScorer {
            model: std::sync::Mutex::new("model-v1".to_owned()),
            captured: std::sync::Mutex::new(Vec::new()),
            score_map: HashMap::from([
                ("rust compilers".to_owned(), 0.88),
                ("database internals".to_owned(), 0.81),
                ("security advisories".to_owned(), 0.92),
            ]),
        })
    }

    fn captured_batches(scorer: &DynamicModelScorer) -> Vec<Vec<String>> {
        scorer
            .captured
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    #[tokio::test]
    async fn score_cache_hits_across_feeds_rules_and_misses_on_model_switch()
    -> Result<(), Box<dyn std::error::Error>> {
        let feed_a = FeedId::new();
        let feed_b = FeedId::new();
        let scorer = make_dynamic_scorer();
        let engine =
            TriageEngine::with_semantic_scorer(Arc::clone(&scorer) as Arc<dyn SemanticScorer>);

        // Two rules share "Rust Compilers" / "rust compilers" in the same classify call.
        let rule_a1 = make_rule(
            Some(feed_a),
            "Highlight Rust",
            TriageAction::Highlight,
            TriageMatcher::Semantic {
                criterion: RulePattern::parse("Rust Compilers, database internals")?,
                threshold: ConfidenceScore::new(0.80)?,
            },
            true,
        )?;
        let rule_a2 = make_rule(
            Some(feed_a),
            "Mute Rust",
            TriageAction::Mute,
            TriageMatcher::Semantic {
                criterion: RulePattern::parse("rust compilers")?,
                threshold: ConfidenceScore::new(0.50)?,
            },
            true,
        )?;
        let input_a = TriageInput {
            feed_id: feed_a,
            title: "Incremental query evaluation in rustc",
            plain_text: "Compiler engineering notes",
            author: None,
        };
        let decision_a = engine.classify(&[rule_a1, rule_a2], &input_a).await;
        assert_eq!(decision_a.filter_state, FilterState::Highlighted);
        assert_eq!(
            decision_a.relevance_score,
            Some(ConfidenceScore::new(0.88)?)
        );
        assert_eq!(
            captured_batches(&scorer),
            vec![vec![
                "Rust Compilers".to_owned(),
                "database internals".to_owned(),
            ]]
        );

        // Different feed, action, and threshold with identical clauses hits cache (0 new calls).
        let rule_b_full_hit = make_rule(
            Some(feed_b),
            "Mute Rust High",
            TriageAction::Mute,
            TriageMatcher::Semantic {
                criterion: RulePattern::parse("RUST COMPILERS")?,
                threshold: ConfidenceScore::new(0.85)?,
            },
            true,
        )?;
        let input_b = TriageInput {
            feed_id: feed_b,
            title: input_a.title,
            plain_text: input_a.plain_text,
            author: Some("Different Author"),
        };
        let decision_b = engine
            .classify(std::slice::from_ref(&rule_b_full_hit), &input_b)
            .await;
        assert_eq!(decision_b.filter_state, FilterState::Muted);
        assert_eq!(captured_batches(&scorer).len(), 1);

        // Partial hit: only the new clause ("security advisories") is sent to the scorer.
        let rule_b_partial = make_rule(
            Some(feed_b),
            "Mixed Topics",
            TriageAction::Highlight,
            TriageMatcher::Semantic {
                criterion: RulePattern::parse("rust compilers, security advisories")?,
                threshold: ConfidenceScore::new(0.90)?,
            },
            true,
        )?;
        let decision_partial = engine.classify(&[rule_b_partial], &input_b).await;
        assert_eq!(decision_partial.filter_state, FilterState::Highlighted);
        assert_eq!(
            decision_partial.relevance_score,
            Some(ConfidenceScore::new(0.92)?)
        );
        assert_eq!(
            captured_batches(&scorer)[1],
            vec!["security advisories".to_owned()]
        );

        // Switching the reported model name misses the cache cleanly.
        "model-v2".clone_into(
            &mut scorer
                .model
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
        let decision_v2 = engine.classify(&[rule_b_full_hit], &input_b).await;
        assert_eq!(decision_v2.filter_state, FilterState::Muted);
        assert_eq!(
            captured_batches(&scorer)[2],
            vec!["RUST COMPILERS".to_owned()]
        );
        Ok(())
    }
}
