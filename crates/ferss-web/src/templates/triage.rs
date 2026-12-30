//! Templates for the `/filters` triage rules management page.

use std::collections::HashMap;

use ferss_core::{
    ClassifierStatus, FeedId, SidebarSummary, TriageAction, TriageMatcher, TriageRule,
};
use maud::{Html, html};

/// Parameters for rendering the `/filters` management page.
#[derive(Debug)]
pub struct TriagePage<'a> {
    /// Active triage rules persisted in the store.
    pub rules: &'a [TriageRule],
    /// Current runtime status of the optional Tier 1 semantic classifier.
    pub status: &'a ClassifierStatus,
    /// Sidebar summary providing feed options and display titles.
    pub summary: &'a SidebarSummary,
    /// Optional feed ID pre-selected in the Add Rule Scope selector.
    pub selected_feed_id: Option<FeedId>,
}

/// Renders the `/filters` management page content.
#[must_use]
pub fn render(page: &TriagePage<'_>) -> Html {
    let feed_titles: HashMap<FeedId, &str> = page
        .summary
        .folders
        .iter()
        .flat_map(|folder| folder.feeds.iter())
        .chain(page.summary.uncategorized.iter())
        .map(|feed_ov| (feed_ov.feed.id, feed_ov.feed.display_title()))
        .collect();

    let mut feeds: Vec<(FeedId, &str)> = feed_titles
        .iter()
        .map(|(&id, &title)| (id, title))
        .collect();
    feeds.sort_by_key(|a| a.1.to_lowercase());

    let (global_rules, per_feed_rules): (Vec<&TriageRule>, Vec<&TriageRule>) =
        page.rules.iter().partition(|rule| rule.feed_id.is_none());

    html! {
        section.filters-page {
            header.page-header {
                div {
                    h1.page-title { "Filters" }
                    p.filters-subtitle {
                        "Highlight important posts or mute noise automatically on ingest. Muted items remain accessible in the Filtered audit stream."
                    }
                }
                div.page-actions {
                    a.btn href="/stream/filtered" { "View Filtered stream" }
                    button #btn-reapply-triage.btn.btn-primary type="button" {
                        "Apply rules to recent entries"
                    }
                }
            }

            (render_engine_status(page.status))
            (render_add_rule_form(&feeds, page.selected_feed_id))

            div.filters-groups {
                section.filters-group {
                    header.filters-group-header {
                        h2.filters-section-title { "Global Rules" }
                        span #global-rules-count.header-count { (global_rules.len()) }
                    }
                    p #global-rules-empty.filters-empty hidden[!global_rules.is_empty()] {
                        "No global rules yet. Add a rule above to apply it across all feeds."
                    }
                    div #global-rules-list.rules-list hidden[global_rules.is_empty()] {
                        @for rule in global_rules {
                            (render_rule_row(rule, None))
                        }
                    }
                }

                section.filters-group {
                    header.filters-group-header {
                        h2.filters-section-title { "Per-Feed Rules" }
                        span #per-feed-rules-count.header-count { (per_feed_rules.len()) }
                    }
                    p #per-feed-rules-empty.filters-empty hidden[!per_feed_rules.is_empty()] {
                        "No per-feed rules yet. Select a specific feed in Scope to target one subscription."
                    }
                    div #per-feed-rules-list.rules-list hidden[per_feed_rules.is_empty()] {
                        @for rule in per_feed_rules {
                            (render_rule_row(
                                rule,
                                rule.feed_id.map(|id| feed_titles.get(&id).copied().unwrap_or("Unknown feed")),
                            ))
                        }
                    }
                }
            }
        }
        (render_edit_rule_modal(&feeds))
    }
}

fn render_engine_status(status: &ClassifierStatus) -> Html {
    let (pill_class, tier1_label, tier1_detail) = match status {
        ClassifierStatus::Disabled => (
            "status-pill-muted",
            "Disabled",
            "Local semantic classification is off. Configure [triage.local] in config.toml and build with --features local-ml.".to_owned(),
        ),
        ClassifierStatus::Unavailable { reason } => {
            let detail = if reason.contains("ferss models pull") {
                reason.clone()
            } else {
                format!("{reason} (run `ferss models pull` to download weights)")
            };
            ("status-pill-warn", "Unavailable", detail)
        }
        ClassifierStatus::LocalCpu { model } => (
            "status-pill-ok",
            "Active (CPU)",
            format!("Model: {model} on CPU"),
        ),
        ClassifierStatus::LocalGpu { backend, model } => (
            "status-pill-ok",
            "Active (GPU)",
            format!("Model: {model} on {backend}"),
        ),
    };

    html! {
        section.filters-card.filters-status aria-label="Triage engine status" {
            div.status-row {
                div.status-item {
                    span.status-tier { "Tier 0" }
                    span.status-pill.status-pill-ok { "Active" }
                    span.status-detail { "Deterministic rules: Active" }
                }
                div.status-item {
                    span.status-tier { "Tier 1" }
                    span.status-pill.(pill_class) { (tier1_label) }
                    span.status-detail { (tier1_detail) }
                }
            }
        }
    }
}

fn render_add_rule_form(feeds: &[(FeedId, &str)], selected_feed_id: Option<FeedId>) -> Html {
    html! {
        section.filters-card {
            h2.filters-section-title { "Add Rule" }
            form #triage-rule-form.triage-rule-form {
                div.field-row {
                    label.field-label for="rule-name" { "Rule name" }
                    input #rule-name.input
                        type="text"
                        name="name"
                        placeholder="e.g. Mute sponsored posts"
                        maxlength="500"
                        required;
                }

                div.field-row {
                    label.field-label for="rule-feed-id" { "Scope" }
                    select #rule-feed-id.select name="feed_id" {
                        option value="" selected[selected_feed_id.is_none()] { "Global (all feeds)" }
                        @for (feed_id, title) in feeds {
                            option value=(feed_id) selected[selected_feed_id == Some(*feed_id)] {
                                (*title)
                            }
                        }
                    }
                }

                div.field-row {
                    label.field-label for="rule-action" { "Action" }
                    select #rule-action.select name="action" {
                        option value="mute" { "Mute" }
                        option value="highlight" { "Highlight" }
                    }
                }

                div.field-row {
                    label.field-label for="rule-matcher-kind" { "Matcher" }
                    select #rule-matcher-kind.select name="matcher_kind" {
                        option value="keyword" { "Keyword" }
                        option value="regex" { "Regex" }
                        option value="author" { "Author" }
                        option value="semantic" { "Semantic (Tier 1)" }
                    }
                }

                div #rule-field-row.field-row {
                    label.field-label for="rule-field" { "Field" }
                    select #rule-field.select name="field" {
                        option value="any" { "Any (title, body, author)" }
                        option value="title" { "Title" }
                        option value="body" { "Body" }
                        option value="author" { "Author" }
                    }
                }

                div.field-row.rule-pattern-row {
                    label #rule-pattern-label.field-label for="rule-pattern" { "Keyword / phrase" }
                    input #rule-pattern.input
                        type="text"
                        name="pattern"
                        placeholder="e.g. sponsored"
                        maxlength="500"
                        required;
                    p #rule-pattern-hint.field-hint {
                        "Matches as a case-insensitive substring."
                    }
                }

                div #rule-threshold-row.field-row.rule-threshold-row hidden {
                    label.field-label for="rule-threshold" {
                        "Confidence threshold: "
                        span #rule-threshold-value { "75%" }
                    }
                    input #rule-threshold.rule-range
                        type="range"
                        name="threshold"
                        min="0.30"
                        max="0.95"
                        step="0.05"
                        value="0.75";
                }

                div #triage-form-error.form-error.rule-error-row hidden role="alert" {}

                div.rule-submit-row {
                    button #btn-add-rule.btn.btn-primary type="submit" { "Add rule" }
                }
            }
        }
    }
}

fn render_rule_row(rule: &TriageRule, feed_title: Option<&str>) -> Html {
    let action_is_highlight = rule.action == TriageAction::Highlight;
    let action_label = if action_is_highlight {
        "Highlight"
    } else {
        "Mute"
    };
    let toggle_label = if rule.enabled { "Disable" } else { "Enable" };
    let matcher_summary = format_matcher_summary(&rule.matcher);
    let feed_id_attr = rule.feed_id.map_or_else(String::new, |id| id.to_string());
    let (matcher_kind, matcher_field, matcher_pattern, matcher_threshold) = match &rule.matcher {
        TriageMatcher::Keyword { pattern, field } => {
            ("keyword", field.as_str(), pattern.as_str(), String::new())
        }
        TriageMatcher::Regex { pattern, field } => {
            ("regex", field.as_str(), pattern.as_str(), String::new())
        }
        TriageMatcher::Author { pattern } => ("author", "any", pattern.as_str(), String::new()),
        TriageMatcher::Semantic {
            criterion,
            threshold,
        } => (
            "semantic",
            "any",
            criterion.as_str(),
            format!("{:.2}", threshold.value()),
        ),
    };

    html! {
        article.rule-row.is-disabled[!rule.enabled]
            data-rule-id=(rule.id)
            data-rule-name=(rule.name.as_str())
            data-rule-feed-id=(feed_id_attr)
            data-rule-action=(rule.action.as_str())
            data-rule-enabled=(rule.enabled)
            data-rule-matcher-kind=(matcher_kind)
            data-rule-field=(matcher_field)
            data-rule-pattern=(matcher_pattern)
            data-rule-threshold=(matcher_threshold)
        {
            div.rule-main {
                div.rule-title-line {
                    span.rule-name { (rule.name.as_str()) }
                    span.triage-badge
                        .triage-badge-highlight[action_is_highlight]
                        .triage-badge-muted[!action_is_highlight]
                    {
                        (action_label)
                    }
                    @if let Some(title) = feed_title {
                        span.rule-scope-pill { (title) }
                    }
                    @if !rule.enabled {
                        span.rule-disabled-label { "Disabled" }
                    }
                }
                p.rule-matcher { (matcher_summary) }
            }
            div.rule-actions {
                button.btn.btn-sm
                    type="button"
                    data-edit-rule-id=(rule.id)
                {
                    "Edit"
                }
                button.btn.btn-sm
                    type="button"
                    data-toggle-rule-id=(rule.id)
                    data-rule-enabled=(rule.enabled)
                {
                    (toggle_label)
                }
                button.btn.btn-sm.btn-danger
                    type="button"
                    data-delete-rule-id=(rule.id)
                {
                    "Delete"
                }
            }
        }
    }
}

fn render_edit_rule_modal(feeds: &[(FeedId, &str)]) -> Html {
    html! {
        div #edit-rule-modal.modal hidden role="dialog" aria-modal="true" aria-labelledby="edit-rule-modal-title" {
            div.modal-backdrop data-close-modal {}
            div.modal-card.modal-card-wide {
                div.modal-header {
                    h2 #edit-rule-modal-title { "Edit rule" }
                    button.icon-btn type="button" data-close-modal aria-label="Close modal" { "×" }
                }
                div.modal-body {
                    form #edit-rule-form.triage-rule-form {
                        input #edit-rule-id type="hidden" name="id" value="";

                        div.field-row {
                            label.field-label for="edit-rule-name" { "Rule name" }
                            input #edit-rule-name.input
                                type="text"
                                name="name"
                                maxlength="500"
                                required;
                        }

                        div.field-row {
                            label.field-label for="edit-rule-feed-id" { "Scope" }
                            select #edit-rule-feed-id.select name="feed_id" {
                                option value="" { "Global (all feeds)" }
                                @for (feed_id, title) in feeds {
                                    option value=(feed_id) { (*title) }
                                }
                            }
                        }

                        div.field-row {
                            label.field-label for="edit-rule-action" { "Action" }
                            select #edit-rule-action.select name="action" {
                                option value="mute" { "Mute" }
                                option value="highlight" { "Highlight" }
                            }
                        }

                        div.field-row {
                            label.field-label for="edit-rule-matcher-kind" { "Matcher" }
                            select #edit-rule-matcher-kind.select name="matcher_kind" {
                                option value="keyword" { "Keyword" }
                                option value="regex" { "Regex" }
                                option value="author" { "Author" }
                                option value="semantic" { "Semantic (Tier 1)" }
                            }
                        }

                        div #edit-rule-field-row.field-row {
                            label.field-label for="edit-rule-field" { "Field" }
                            select #edit-rule-field.select name="field" {
                                option value="any" { "Any (title, body, author)" }
                                option value="title" { "Title" }
                                option value="body" { "Body" }
                                option value="author" { "Author" }
                            }
                        }

                        div.field-row.rule-pattern-row {
                            label #edit-rule-pattern-label.field-label for="edit-rule-pattern" { "Keyword / phrase" }
                            input #edit-rule-pattern.input
                                type="text"
                                name="pattern"
                                maxlength="500"
                                required;
                            p #edit-rule-pattern-hint.field-hint {
                                "Matches as a case-insensitive substring."
                            }
                        }

                        div #edit-rule-threshold-row.field-row.rule-threshold-row hidden {
                            label.field-label for="edit-rule-threshold" {
                                "Confidence threshold: "
                                span #edit-rule-threshold-value { "75%" }
                            }
                            input #edit-rule-threshold.rule-range
                                type="range"
                                name="threshold"
                                min="0.30"
                                max="0.95"
                                step="0.05"
                                value="0.75";
                        }

                        div.rule-enabled-row {
                            label.checkbox-row {
                                input #edit-rule-enabled type="checkbox" name="enabled" checked;
                                "Enabled"
                            }
                        }

                        div #edit-rule-error.form-error.rule-error-row hidden role="alert" {}

                        div.rule-submit-row.modal-footer {
                            button.btn type="button" data-close-modal { "Cancel" }
                            button #btn-save-rule.btn.btn-primary type="submit" { "Save changes" }
                        }
                    }
                }
            }
        }
    }
}

fn format_matcher_summary(matcher: &TriageMatcher) -> String {
    match matcher {
        TriageMatcher::Keyword { pattern, field } => {
            format!("Keyword \"{}\" in {}", pattern.as_str(), field.as_str())
        }
        TriageMatcher::Regex { pattern, field } => {
            format!("Regex /{}/ in {}", pattern.as_str(), field.as_str())
        }
        TriageMatcher::Author { pattern } => {
            format!("Author \"{}\"", pattern.as_str())
        }
        TriageMatcher::Semantic {
            criterion,
            threshold,
        } => {
            format!(
                "Semantic \"{}\" ≥ {}%",
                criterion.as_str(),
                threshold.as_percent()
            )
        }
    }
}
