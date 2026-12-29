//! HTML pages and JSON API handlers for entry triage rules and the Filtered audit stream.

use std::sync::Arc;

use axum::extract::{Path, Query, State};
use axum::http::StatusCode;
use axum::response::Html;
use axum::{Extension, Json};
use ferss_core::{
    ClassifierStatus, CompiledRegex, ConfidenceScore, EntryId, FeedId, MatchField, NewTriageRule,
    ReadFilter, ReaderService, ReapplyTriageStats, RulePattern, SidebarSummary, StreamScope,
    TriageAction, TriageMatcher, TriageRule, TriageRuleId, TriageRuleUpdate, UnixMillis,
};
use serde::{Deserialize, Serialize};

use crate::WebState;
use crate::auth::RequestAuth;
use crate::error::{ApiError, PageError, WebError};
use crate::templates::layout::{self, ActiveNav, PageContext};
use crate::templates::{stream, triage as triage_tpl};

use super::api::{PatchField, deserialize_patch_field};
use super::pages::page_prelude;
use super::{NormalizedStreamOptions, StreamParams, load_stream_page};

const DEFAULT_REAPPLY_LIMIT: u32 = 500;
const MIN_REAPPLY_LIMIT: u32 = 1;
const MAX_REAPPLY_LIMIT: u32 = 2_000;

/// Optional query parameters for `GET /filters`.
#[derive(Debug, Default, Deserialize)]
pub struct FiltersPageParams {
    /// Optional feed ID pre-selected in the Add Rule Scope selector.
    pub feed: Option<String>,
}

/// Renders the triage rules management page (`GET /filters`).
///
/// # Errors
/// Returns [`PageError`] if `feed` is malformed or loading rules/sidebar metadata fails.
pub async fn filters_page(
    State(state): State<Arc<WebState>>,
    Extension(service): Extension<Arc<ReaderService>>,
    Extension(auth): Extension<RequestAuth>,
    Query(params): Query<FiltersPageParams>,
) -> Result<Html<String>, PageError> {
    let selected_feed_id = parse_optional_feed_id(params.feed.as_deref())?;
    let (_now, summary, preferences) = page_prelude(&service, state.config().session_gap).await?;
    let rules = service.store().list_triage_rules().await?;
    let status = service.triage_status();

    let ctx = PageContext {
        title: "Filters",
        active_nav: ActiveNav::Filters,
        summary: &summary,
        preferences,
        search_query: "",
        stream_controls: None,
        csrf_token: auth.csrf_token(),
        current_user: auth.user(),
    };
    let content = triage_tpl::render(&triage_tpl::TriagePage {
        rules: &rules,
        status: &status,
        summary: &summary,
        selected_feed_id,
    });
    Ok(Html(layout::page_shell(&ctx, &content).into_string()))
}

/// Renders the Filtered audit stream listing muted entries (`GET /stream/filtered`).
///
/// Forces [`ReadFilter::All`] because muted entries are automatically marked read on ingest.
///
/// # Errors
/// Returns [`PageError`] if updating session state or querying entries fails.
pub async fn stream_filtered(
    State(state): State<Arc<WebState>>,
    Extension(service): Extension<Arc<ReaderService>>,
    Extension(auth): Extension<RequestAuth>,
    Query(params): Query<StreamParams>,
) -> Result<Html<String>, PageError> {
    let (now, summary, preferences) = page_prelude(&service, state.config().session_gap).await?;
    let mut options = NormalizedStreamOptions::from_params(&params, preferences);
    options.filter = ReadFilter::All;

    let scope = StreamScope::Filtered;
    let page = load_stream_page(&service, state.config().page_size, scope, options).await?;

    let ctx = PageContext {
        title: "Filtered",
        active_nav: ActiveNav::Filtered,
        summary: &summary,
        preferences,
        search_query: "",
        stream_controls: None,
        csrf_token: auth.csrf_token(),
        current_user: auth.user(),
    };
    let content = stream::render(&stream::StreamPage {
        header: stream::StreamHeader::Filtered {
            total_filtered: summary.total_filtered,
        },
        entries: &page.entries,
        view: options.view,
        filter: options.filter,
        sort: options.sort,
        snapshot_at: now,
        has_more: page.has_more,
        next_offset: page.next_offset,
    });
    Ok(Html(layout::page_shell(&ctx, &content).into_string()))
}

/// Response body for `GET /api/triage/rules`.
#[derive(Debug, Serialize)]
pub struct TriageRulesResponse {
    /// Active triage rules in creation order.
    pub rules: Vec<TriageRule>,
    /// Current runtime status of the configured classifier backend.
    pub status: ClassifierStatus,
}

/// Lists all active triage rules and classifier status (`GET /api/triage/rules`).
///
/// # Errors
/// Returns [`ApiError`] if querying rules fails.
pub async fn api_list_rules(
    Extension(service): Extension<Arc<ReaderService>>,
) -> Result<Json<TriageRulesResponse>, ApiError> {
    let rules = service.store().list_triage_rules().await?;
    let status = service.triage_status();
    Ok(Json(TriageRulesResponse { rules, status }))
}

/// Raw matcher payload parsed into validated [`TriageMatcher`] witnesses so validation returns
/// `400 Bad Request` JSON instead of Axum's `422` deserialization rejection.
#[derive(Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum MatcherInput {
    /// Case-insensitive keyword substring match.
    Keyword {
        /// Keyword or phrase.
        pattern: String,
        /// Optional target field (defaults to `any`).
        field: Option<String>,
    },
    /// Case-insensitive regular-expression match.
    Regex {
        /// Regex pattern.
        pattern: String,
        /// Optional target field (defaults to `any`).
        field: Option<String>,
    },
    /// Case-insensitive author substring match.
    Author {
        /// Author substring.
        pattern: String,
    },
    /// Natural-language semantic criterion scored by Tier 1.
    Semantic {
        /// Criterion description.
        criterion: String,
        /// Confidence threshold (`0.0..=1.0`, defaults to `ConfidenceScore::DEFAULT_THRESHOLD`).
        threshold: Option<f32>,
    },
}

/// Request body for `POST /api/triage/rules`.
#[derive(Debug, Deserialize)]
pub struct CreateRuleRequest {
    /// Human-readable rule name.
    pub name: String,
    /// Optional feed scope (`None` or empty string creates a global rule).
    pub feed_id: Option<String>,
    /// Action (`"mute"` or `"highlight"`).
    pub action: String,
    /// Rule matcher predicate.
    pub matcher: MatcherInput,
    /// Whether the rule starts enabled (defaults to `true`).
    #[serde(default = "default_enabled")]
    pub enabled: bool,
}

const fn default_enabled() -> bool {
    true
}

/// Response body for `POST /api/triage/rules` and `PATCH /api/triage/rules/{id}`.
#[derive(Debug, Serialize)]
pub struct TriageRuleResponse {
    /// Created or updated triage rule.
    pub rule: TriageRule,
}

/// Creates a new triage rule (`POST /api/triage/rules`).
///
/// # Errors
/// Returns [`ApiError`] if validation fails (`400`), the referenced feed is missing (`404`),
/// or persistence fails (`500`).
pub async fn api_create_rule(
    Extension(service): Extension<Arc<ReaderService>>,
    Json(body): Json<CreateRuleRequest>,
) -> Result<(StatusCode, Json<TriageRuleResponse>), ApiError> {
    let name = RulePattern::parse(&body.name).map_err(WebError::from)?;
    let feed_id = parse_optional_feed_id(body.feed_id.as_deref())?;
    let action: TriageAction = body.action.parse().map_err(WebError::from)?;
    let matcher = parse_matcher(body.matcher)?;

    let rule = service
        .store()
        .create_triage_rule(
            NewTriageRule {
                feed_id,
                name,
                action,
                matcher,
                enabled: body.enabled,
            },
            UnixMillis::now(),
        )
        .await?;
    Ok((StatusCode::CREATED, Json(TriageRuleResponse { rule })))
}

/// Request body for `PATCH /api/triage/rules/{id}`.
#[derive(Debug, Deserialize)]
pub struct UpdateRuleRequest {
    /// Optional updated rule name.
    pub name: Option<String>,
    /// Optional updated feed scope (omit to keep, `null`/`""` to clear to global).
    #[serde(default, deserialize_with = "deserialize_patch_field")]
    pub feed_id: PatchField<String>,
    /// Optional updated action (`"mute"` or `"highlight"`).
    pub action: Option<String>,
    /// Optional updated matcher predicate.
    pub matcher: Option<MatcherInput>,
    /// Optional updated enabled flag.
    pub enabled: Option<bool>,
}

/// Updates an existing triage rule (`PATCH /api/triage/rules/{id}`).
///
/// # Errors
/// Returns [`ApiError`] if IDs or fields are invalid (`400`), the rule or feed is missing (`404`),
/// or persistence fails (`500`).
pub async fn api_update_rule(
    Extension(service): Extension<Arc<ReaderService>>,
    Path(raw_id): Path<String>,
    Json(body): Json<UpdateRuleRequest>,
) -> Result<Json<TriageRuleResponse>, ApiError> {
    let rule_id: TriageRuleId = raw_id.parse().map_err(WebError::from)?;
    let now = UnixMillis::now();

    let only_enabled = body.name.is_none()
        && matches!(body.feed_id, PatchField::Unchanged)
        && body.action.is_none()
        && body.matcher.is_none();
    if only_enabled && let Some(enabled) = body.enabled {
        let rule = service
            .store()
            .set_triage_rule_enabled(rule_id, enabled, now)
            .await?;
        return Ok(Json(TriageRuleResponse { rule }));
    }

    let existing = service
        .store()
        .triage_rule(rule_id)
        .await?
        .ok_or_else(|| WebError::not_found(format!("triage rule {rule_id} not found")))?;

    let name = match body.name {
        Some(raw) => RulePattern::parse(&raw).map_err(WebError::from)?,
        None => existing.name,
    };
    let feed_id = match body.feed_id {
        PatchField::Set(raw) => parse_optional_feed_id(Some(&raw))?,
        PatchField::Clear => None,
        PatchField::Unchanged => existing.feed_id,
    };
    let action = match body.action {
        Some(raw) => raw.parse::<TriageAction>().map_err(WebError::from)?,
        None => existing.action,
    };
    let matcher = match body.matcher {
        Some(raw) => parse_matcher(raw)?,
        None => existing.matcher,
    };
    let enabled = body.enabled.unwrap_or(existing.enabled);

    let rule = service
        .store()
        .update_triage_rule(
            rule_id,
            TriageRuleUpdate {
                name,
                feed_id,
                action,
                matcher,
                enabled,
            },
            now,
        )
        .await?;
    Ok(Json(TriageRuleResponse { rule }))
}

/// Response body for `DELETE /api/triage/rules/{id}`.
#[derive(Debug, Serialize)]
pub struct DeleteRuleResponse {
    /// Always `true`.
    pub deleted: bool,
}

/// Soft-deletes a triage rule (`DELETE /api/triage/rules/{id}`).
///
/// # Errors
/// Returns [`ApiError`] if `id` is invalid (`400`), the rule is missing (`404`), or deletion fails.
pub async fn api_delete_rule(
    Extension(service): Extension<Arc<ReaderService>>,
    Path(raw_id): Path<String>,
) -> Result<Json<DeleteRuleResponse>, ApiError> {
    let rule_id: TriageRuleId = raw_id.parse().map_err(WebError::from)?;
    service
        .store()
        .delete_triage_rule(rule_id, UnixMillis::now())
        .await?;
    Ok(Json(DeleteRuleResponse { deleted: true }))
}

/// Optional request body for `POST /api/triage/reapply`.
#[derive(Debug, Default, Deserialize)]
pub struct ReapplyRequest {
    /// Number of recent entries to re-evaluate (defaults to `500`, clamped to `1..=2000`).
    pub limit: Option<u32>,
}

/// Response body for `POST /api/triage/reapply`.
#[derive(Debug, Serialize)]
pub struct ReapplyResponse {
    /// Counts of evaluated, highlighted, muted, and cleared entries.
    pub stats: ReapplyTriageStats,
    /// Updated sidebar counts reflecting newly muted entries.
    pub counts: SidebarSummary,
}

/// Re-evaluates active triage rules against recent entries (`POST /api/triage/reapply`).
///
/// # Errors
/// Returns [`ApiError`] if loading rules, querying entries, or updating triage states fails.
pub async fn api_reapply(
    Extension(service): Extension<Arc<ReaderService>>,
    body: Option<Json<ReapplyRequest>>,
) -> Result<Json<ReapplyResponse>, ApiError> {
    let limit = body
        .and_then(|Json(req)| req.limit)
        .unwrap_or(DEFAULT_REAPPLY_LIMIT)
        .clamp(MIN_REAPPLY_LIMIT, MAX_REAPPLY_LIMIT);
    let stats = service.reapply_triage_rules(None, limit).await?;
    let counts = service.store().sidebar_summary().await?;
    Ok(Json(ReapplyResponse { stats, counts }))
}

/// Response body for `POST /api/entries/{id}/unmute`.
#[derive(Debug, Serialize)]
pub struct UnmuteEntryResponse {
    /// Entry that was restored to `Normal` unread state.
    pub entry_id: EntryId,
    /// Always `true`.
    pub unmuted: bool,
    /// Updated sidebar counts reflecting the restored unread entry and reduced filtered count.
    pub counts: SidebarSummary,
}

/// Restores a muted entry to normal unread state (`POST /api/entries/{id}/unmute`).
///
/// # Errors
/// Returns [`ApiError`] if `id` is invalid (`400`), the entry is missing (`404`), or persistence fails.
pub async fn api_unmute_entry(
    Extension(service): Extension<Arc<ReaderService>>,
    Path(raw_id): Path<String>,
) -> Result<Json<UnmuteEntryResponse>, ApiError> {
    let entry_id: EntryId = raw_id.parse().map_err(WebError::from)?;
    service
        .store()
        .unmute_entry(entry_id, UnixMillis::now())
        .await?;
    let counts = service.store().sidebar_summary().await?;
    Ok(Json(UnmuteEntryResponse {
        entry_id,
        unmuted: true,
        counts,
    }))
}

fn parse_optional_feed_id(raw: Option<&str>) -> Result<Option<FeedId>, WebError> {
    match raw.map(str::trim) {
        None | Some("") => Ok(None),
        Some(value) => value.parse::<FeedId>().map(Some).map_err(Into::into),
    }
}

fn parse_matcher(input: MatcherInput) -> Result<TriageMatcher, WebError> {
    match input {
        MatcherInput::Keyword { pattern, field } => {
            let pattern = RulePattern::parse(&pattern)?;
            let field = parse_optional_match_field(field.as_deref())?;
            Ok(TriageMatcher::Keyword { pattern, field })
        }
        MatcherInput::Regex { pattern, field } => {
            let pattern = CompiledRegex::parse(&pattern)?;
            let field = parse_optional_match_field(field.as_deref())?;
            Ok(TriageMatcher::Regex { pattern, field })
        }
        MatcherInput::Author { pattern } => {
            let pattern = RulePattern::parse(&pattern)?;
            Ok(TriageMatcher::Author { pattern })
        }
        MatcherInput::Semantic {
            criterion,
            threshold,
        } => {
            let criterion = RulePattern::parse(&criterion)?;
            let threshold =
                threshold.map_or(Ok(ConfidenceScore::DEFAULT_THRESHOLD), ConfidenceScore::new)?;
            Ok(TriageMatcher::Semantic {
                criterion,
                threshold,
            })
        }
    }
}

fn parse_optional_match_field(raw: Option<&str>) -> Result<MatchField, WebError> {
    match raw.map(str::trim) {
        None | Some("") => Ok(MatchField::Any),
        Some(value) => value.parse::<MatchField>().map_err(Into::into),
    }
}
