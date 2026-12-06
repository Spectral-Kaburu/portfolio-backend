//! Export module - builds and writes reviewed.json for M3.

use crate::config::ReviewConfig;
use crate::facts::{Facts, Project};
use crate::model::{
    Draft, Overrides, ProjectDecision, ProjectOverview, ReviewedActivity, ReviewedExport,
    ReviewedProject,
};
use crate::review_checks::word_boundary_regex;
use anyhow::{Context, Result};
use chrono::Utc;
use jsonschema::Validator;
use std::collections::HashSet;
use std::path::Path;
use std::sync::LazyLock;

// RUST NOTE: LazyLock provides thread-safe, one-time initialization of static regexes.
// This avoids panicking at runtime if a regex pattern is invalid (which shouldn't happen
// with these hardcoded patterns, but we avoid unwrap() entirely as a defensive practice).
static HEX_REGEX: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"\b[0-9a-f]{7,}\b").unwrap());
static PATH_REGEX: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"\b[a-zA-Z0-9_.-]+(?:/[a-zA-Z0-9_.-]+){2,}\b").unwrap());
static EXTENSION_REGEX: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(
        r"\b[a-zA-Z0-9_-]+\.(rs|js|ts|py|json|toml|yaml|yml|md|txt|html|css|go|java|cpp|h)\b",
    )
    .unwrap()
});
static URL_REGEX: LazyLock<regex::Regex> =
    LazyLock::new(|| regex::Regex::new(r"https?://\S+").unwrap());
static EMAIL_REGEX: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"\b[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Z|a-z]{2,}\b").unwrap()
});
static API_KEY_REGEX: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r"(?i)(api[_-]?key|token|secret|password|auth)[_-]?[:=]\s*\S+").unwrap()
});

/// The status values an owner override may set (spec: "active | dormant | built").
/// Anything else in `overrides.toml` is ignored and the computed status is used.
static VALID_STATUSES: [&str; 3] = ["active", "dormant", "built"];

/// Build the reviewed export from draft, overrides, and facts.
pub fn build_reviewed_export(
    draft: &Draft,
    overrides: &Overrides,
    facts: Option<&Facts>,
    config: &ReviewConfig,
    active_days: i64,
) -> Result<ReviewedExport> {
    let mut exported_projects = Vec::new();
    let mut exported_repo_ids = HashSet::new();
    // The set of names of the projects that made it into the export. `related`
    // in the draft holds project *names*, while overrides and decisions are
    // keyed by repo_id, so this is the set the filter must compare against.
    let mut exported_names = HashSet::new();

    // Sort by order (unset last), then name
    let mut sorted_projects = draft.projects.clone();
    sorted_projects.sort_by(|a, b| {
        let order_a = overrides
            .projects
            .get(&a.repo_id)
            .and_then(|o| o.order)
            .unwrap_or(i32::MAX);
        let order_b = overrides
            .projects
            .get(&b.repo_id)
            .and_then(|o| o.order)
            .unwrap_or(i32::MAX);
        order_a.cmp(&order_b).then_with(|| a.name.cmp(&b.name))
    });

    for project in sorted_projects {
        let repo_id = &project.repo_id;
        let override_opt = overrides.projects.get(repo_id);
        let decision = effective_decision(override_opt, &project);

        if decision != crate::model::Decision::Approved {
            continue;
        }

        exported_repo_ids.insert(repo_id.clone());
        exported_names.insert(project.name.clone());
    }

    // Second pass: build exported projects with correct order
    let mut sorted_projects = draft.projects.clone();
    sorted_projects.sort_by(|a, b| {
        let order_a = overrides
            .projects
            .get(&a.repo_id)
            .and_then(|o| o.order)
            .unwrap_or(i32::MAX);
        let order_b = overrides
            .projects
            .get(&b.repo_id)
            .and_then(|o| o.order)
            .unwrap_or(i32::MAX);
        order_a.cmp(&order_b).then_with(|| a.name.cmp(&b.name))
    });

    for project in sorted_projects {
        let repo_id = &project.repo_id;
        let override_opt = overrides.projects.get(repo_id);
        let decision = effective_decision(override_opt, &project);

        if decision != crate::model::Decision::Approved {
            continue;
        }

        // A non-empty owner override replaces the draft overview; an empty string
        // is treated as absent and falls back to the draft text.
        let published_text = override_opt
            .and_then(|o| o.overview.as_deref())
            .filter(|s| !s.is_empty())
            .unwrap_or(&project.overview);

        let featured = override_opt.and_then(|o| o.featured).unwrap_or(false);
        let order = override_opt.and_then(|o| o.order);
        // Only the schema's statuses are honored; anything else falls back to computed.
        let status = override_opt
            .and_then(|o| o.status.as_deref())
            .filter(|s| VALID_STATUSES.contains(s))
            .map(str::to_string)
            .unwrap_or_else(|| project.status.to_string());

        let related = filter_related(&project.related, &exported_names);

        exported_projects.push(ReviewedProject {
            repo_id: repo_id.clone(),
            name: project.name.clone(),
            status,
            overview: published_text.to_string(),
            featured,
            order,
            related,
            source: "ai".to_string(),
        });
    }

    // Every scanned project the owner never sent to the writer is still in the
    // portfolio, as a card generated from its facts. The alternative was to
    // leave them out entirely, which made a project invisible forever once the
    // scan found it: the owner would have to opt in to AI just to have anything
    // published at all. A card carries no AI text, needs no review decision and
    // costs nothing, so the portfolio covers the whole scan surface.
    for project in minimal_card_projects(draft, facts) {
        let override_opt = overrides.projects.get(&project.repo_id);
        // Hidden stays hidden: an owner who hid a project meant it, and a card
        // must not reintroduce it.
        if override_opt.is_some_and(|o| o.decision == crate::model::Decision::Hidden) {
            continue;
        }
        let featured = override_opt.and_then(|o| o.featured).unwrap_or(false);
        let order = override_opt.and_then(|o| o.order);
        let status = override_opt
            .and_then(|o| o.status.as_deref())
            .filter(|s| VALID_STATUSES.contains(s))
            .map(str::to_string)
            // Same story in the status field as in the card text: the digest's
            // rule, computed from the same `active_days`, printed lowercase
            // because that is what the schema enumerates.
            .unwrap_or_else(|| project_status_word(project, active_days).to_lowercase());

        exported_projects.push(ReviewedProject {
            repo_id: project.repo_id.clone(),
            name: project.name.clone(),
            status,
            overview: build_minimal_card(project, config, active_days),
            featured,
            order,
            related: Vec::new(),
            source: "minimal".to_string(),
        });
    }

    // Cards join the same ordering as the reviewed projects: owner `order`
    // first, then name.
    exported_projects.sort_by(|a, b| {
        let order_a = a.order.unwrap_or(i32::MAX);
        let order_b = b.order.unwrap_or(i32::MAX);
        order_a.cmp(&order_b).then_with(|| a.name.cmp(&b.name))
    });

    // Build recent activity from the approved narrative.
    //
    // The exported set is the source of truth for the set hash: it holds the
    // repo_ids whose published text the approved narrative was written from.
    let approved_set_hash = crate::decisions::approved_set_hash_for_draft(overrides, draft);
    let recent_activity = build_reviewed_activity(
        &overrides.narrative,
        &draft.recent_activity,
        &approved_set_hash,
    );

    let export = ReviewedExport {
        schema_version: 1,
        exported_at: Utc::now(),
        projects: exported_projects,
        recent_activity,
    };

    Ok(export)
}

/// Projects that deserve a generated card: scanned, but not in the draft.
///
/// The draft only holds projects the owner sent to the writer, so something in
/// `facts.json` but absent from the draft is by definition not enriched. `facts`
/// being `None` (no file) yields nothing, because there is nothing to build from.
fn minimal_card_projects<'a>(draft: &Draft, facts: Option<&'a Facts>) -> Vec<&'a Project> {
    let Some(facts) = facts else {
        return Vec::new();
    };
    let drafted: HashSet<&str> = draft.projects.iter().map(|p| p.repo_id.as_str()).collect();
    facts
        .projects
        .iter()
        .filter(|p| !drafted.contains(p.repo_id.as_str()))
        .collect()
}

/// Build the minimal card text for a project from its facts.
///
/// The card is public output with no human in the loop, so it is built from
/// facts only (name, status, commit count, language names) and every built-in
/// privacy guard that review applies to AI prose is applied here too:
///
/// - `deny_terms`: the owner's private words are checked against the card, and
///   a hit replaces the card with a neutral line rather than dropping the
///   project. The message never names the term (see `review_checks`).
/// - prose lint: paths, hex strings, URLs and emails can appear in a project
///   name or a manifest kind, so the same patterns that gate AI text gate this.
///
/// The result is short by construction: a name, a status, a count, up to three
/// language names. Nothing else.
fn build_minimal_card(project: &Project, config: &ReviewConfig, active_days: i64) -> String {
    let status = project_status_word(project, active_days);
    let languages = top_language_names(project, 3);
    let card = if languages.is_empty() {
        format!(
            "{}. {} commit{} so far.",
            project.name,
            project.commit_count,
            if project.commit_count == 1 { "" } else { "s" }
        )
    } else {
        format!(
            "{}. {}. {} commit{}. Written mainly in {}.",
            project.name,
            status,
            project.commit_count,
            if project.commit_count == 1 { "" } else { "s" },
            languages.join(", ")
        )
    };

    // Deny terms can reach a card through a project name or a language name:
    // the owner's private list is not limited to AI-written prose.
    for term in &config.deny_terms {
        // A term the owner never matched is a config typo: skipping it is what
        // the review path does too, so both paths agree.
        let Ok(re) = word_boundary_regex(term) else {
            continue;
        };
        // The message deliberately does not name the term: the deny list is the
        // owner's private vocabulary and a card must not leak any part of it.
        if re.is_match(&card) {
            return "This project is private.".to_string();
        }
    }

    // A lint hit means the card itself carries something the portfolio must
    // never show (a path-shaped token, an email, a hex string). Falling back to
    // a neutral card keeps the entry present without publishing the leak.
    if !prose_lint_checks(&card, "card").is_empty() {
        return "This project is private.".to_string();
    }

    card
}

/// Top N programming language names, in the order facts carried them.
fn top_language_names(project: &Project, limit: usize) -> Vec<String> {
    project
        .languages
        .iter()
        .filter(|l| !NON_LANGUAGE_NAMES.contains(&l.name.as_str()))
        .take(limit)
        .map(|l| l.name.clone())
        .collect()
}

/// The non-language kinds the digest already excludes (see M2 spec). A markdown
/// byte count is not a fact worth printing.
const NON_LANGUAGE_NAMES: [&str; 6] = ["Other", "Markdown", "Text", "JSON", "TOML", "YAML"];

/// The project's computed status word, exactly as the digest computes it, so a
/// card and an AI overview of the same project never disagree. Same rule, same
/// config value: the digest's `determine_status` is the single definition.
fn project_status_word(project: &Project, active_days: i64) -> &'static str {
    crate::digest::determine_status_for_card(project.last_commit_at, active_days)
}

/// Determine effective decision for a project.
fn effective_decision(
    override_opt: Option<&ProjectDecision>,
    project: &ProjectOverview,
) -> crate::model::Decision {
    use crate::export::compute_text_hash;
    use crate::model::Decision;

    match override_opt {
        Some(ov) => {
            if ov.decision == Decision::Hidden {
                Decision::Hidden
            } else if ov.decision == Decision::Approved {
                // Empty override text counts as absent so the draft text is hashed.
                let published_text = ov
                    .overview
                    .as_deref()
                    .filter(|s| !s.is_empty())
                    .unwrap_or(&project.overview);
                let hash = compute_text_hash(published_text);
                if ov.approved_hash == Some(hash) {
                    Decision::Approved
                } else {
                    Decision::Stale
                }
            } else {
                Decision::Pending
            }
        }
        None => Decision::Pending,
    }
}

/// Build reviewed activity if narrative is approved and not stale.
fn build_reviewed_activity(
    narrative_override: &crate::model::NarrativeDecision,
    draft_narrative: &crate::model::RecentActivity,
    approved_set_hash: &str,
) -> Option<ReviewedActivity> {
    use crate::decisions::narrative_effective_decision;
    use crate::model::Decision;

    // The narrative is stale when its own text changed (compared in
    // `narrative_effective_decision` through the stored `approved_hash`)
    // or when the approved set or any approved text changed, which shows
    // up as a different `approved_set_hash` here.
    let decision = narrative_effective_decision(
        narrative_override,
        &draft_narrative.summary,
        approved_set_hash,
    );

    if decision == Decision::Approved {
        Some(ReviewedActivity {
            summary: narrative_override
                .summary
                .clone()
                .unwrap_or_else(|| draft_narrative.summary.clone()),
        })
    } else {
        None
    }
}

/// Compute SHA-256 hash of text.
#[allow(dead_code)]
pub fn compute_text_hash(text: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut hasher = Sha256::new();
    hasher.update(text.as_bytes());
    format!("{:x}", hasher.finalize())
}

/// Filter related projects to only exported ones.
///
/// `related` holds project **names** (see `ProjectOverview::related`), so the
/// set it is compared against must hold names too. Passing repo_ids here made
/// the filter reject everything, and a rejected entry would have leaked the
/// name of a hidden project into `reviewed.json`.
#[allow(dead_code)]
pub fn filter_related(related: &[String], exported_names: &HashSet<String>) -> Vec<String> {
    related
        .iter()
        .filter(|name| exported_names.contains(*name))
        .cloned()
        .collect()
}

/// Serialize any serde value to `path`, atomically (write to a sibling temp
/// file, then rename over the target).
///
/// Atomic so a crash mid-write cannot leave a half-written `reviewed.json` or
/// `narrative.review.json` behind for the next command to read.
pub fn write_json_atomic<T: serde::Serialize>(value: &T, path: &Path) -> Result<()> {
    let content = serde_json::to_string_pretty(value).context("Failed to serialize JSON")?;
    let tmp_path = path.with_extension("tmp");
    std::fs::write(&tmp_path, content).context("Failed to write temp file")?;
    std::fs::rename(&tmp_path, path).context("Failed to rename temp file")?;
    Ok(())
}

/// Write reviewed export to JSON file atomically.
pub fn write_reviewed_json(export: &ReviewedExport, path: &Path) -> Result<()> {
    let content = serde_json::to_string_pretty(export).context("Failed to serialize export")?;
    let tmp_path = path.with_extension("tmp");
    std::fs::write(&tmp_path, content).context("Failed to write temp file")?;
    std::fs::rename(&tmp_path, path).context("Failed to rename temp file")?;
    Ok(())
}

/// Validate reviewed export against schema.
pub fn validate_reviewed_schema(export: &ReviewedExport, schema_path: &Path) -> Result<()> {
    let schema_content =
        std::fs::read_to_string(schema_path).context("Failed to read schema file")?;
    let schema = Validator::new(&serde_json::from_str(&schema_content)?)
        .context("Failed to compile JSON schema")?;
    let instance = serde_json::to_value(export).context("Failed to serialize export")?;
    match schema.validate(&instance) {
        Ok(()) => Ok(()),
        Err(errors) => {
            let error_msgs: Vec<String> = errors.map(|e| e.to_string()).collect();
            anyhow::bail!("Schema validation failed: {}", error_msgs.join("; "));
        }
    }
}

/// Run error-level checks on all included texts at export time.
pub fn run_export_error_checks(
    export: &ReviewedExport,
    _config: &ReviewConfig,
) -> Vec<crate::model::ReviewCheck> {
    let mut checks = Vec::new();

    for project in &export.projects {
        checks.extend(prose_lint_checks(
            &project.overview,
            &format!("project {}", project.name),
        ));
    }

    if let Some(activity) = &export.recent_activity {
        checks.extend(prose_lint_checks(&activity.summary, "recent_activity"));
    }

    // Filter to error severity only
    checks.retain(|c| c.severity == crate::model::Severity::Error);
    checks
}

/// Prose lint checks for a text.
fn prose_lint_checks(text: &str, location: &str) -> Vec<crate::model::ReviewCheck> {
    let mut checks = Vec::new();

    // Hex string of 7+ characters
    if HEX_REGEX.is_match(text) {
        checks.push(crate::model::ReviewCheck {
            code: "prose_lint".to_string(),
            severity: crate::model::Severity::Error,
            message: format!("Hex string (7+ chars) found in {}", location),
        });
    }

    // Path-like token
    if PATH_REGEX.is_match(text) {
        checks.push(crate::model::ReviewCheck {
            code: "prose_lint".to_string(),
            severity: crate::model::Severity::Error,
            message: format!("Path-like token found in {}", location),
        });
    }

    // File extension
    if EXTENSION_REGEX.is_match(text) {
        checks.push(crate::model::ReviewCheck {
            code: "prose_lint".to_string(),
            severity: crate::model::Severity::Error,
            message: format!("File extension found in {}", location),
        });
    }

    // Backtick
    if text.contains('`') {
        checks.push(crate::model::ReviewCheck {
            code: "prose_lint".to_string(),
            severity: crate::model::Severity::Error,
            message: format!("Backtick found in {}", location),
        });
    }

    // URL
    if URL_REGEX.is_match(text) {
        checks.push(crate::model::ReviewCheck {
            code: "prose_lint".to_string(),
            severity: crate::model::Severity::Error,
            message: format!("URL found in {}", location),
        });
    }

    // Email
    if EMAIL_REGEX.is_match(text) {
        checks.push(crate::model::ReviewCheck {
            code: "prose_lint".to_string(),
            severity: crate::model::Severity::Error,
            message: format!("Email found in {}", location),
        });
    }

    // Key-like pattern
    if API_KEY_REGEX.is_match(text) {
        checks.push(crate::model::ReviewCheck {
            code: "prose_lint".to_string(),
            severity: crate::model::Severity::Error,
            message: format!("Key-like pattern found in {}", location),
        });
    }

    checks
}

/// Run export command.
///
/// Every input path is passed in so `--draft`, `--overrides` and `--facts` on
/// the CLI actually steer the export, and so tests can drive it from a temp dir
/// without touching the repo's real data. The config is the full one because
/// `[review]` settings (overview length, deny terms) gate the exported text.
pub fn run_export_with_paths(
    config: &ReviewConfig,
    draft_path: &std::path::Path,
    overrides_path: &std::path::Path,
    facts_path: &std::path::Path,
    output_path: &std::path::Path,
    active_days: i64,
) -> anyhow::Result<()> {
    use crate::facts::Facts;
    use crate::model::Draft;

    if !draft_path.exists() {
        return Err(anyhow::anyhow!(
            "Draft not found at {}. Run enrich first.",
            draft_path.display()
        ));
    }

    let draft_content = std::fs::read_to_string(draft_path).context("Failed to read draft")?;
    let draft: Draft = serde_json::from_str(&draft_content).context("Failed to parse draft")?;

    let overrides =
        crate::decisions::load_overrides(overrides_path).context("Failed to load overrides")?;

    // Facts are optional: the export never publishes evidence, it only needs
    // them to re-run the error-level checks at export time. A missing file
    // with a draft present is a legitimate older-layout state, so the export
    // proceeds with the mechanical checks only.
    let facts = if facts_path.exists() {
        let facts_content = std::fs::read_to_string(facts_path).context("Failed to read facts")?;
        Some(Facts::from_json(&facts_content)?)
    } else {
        None
    };

    let export = build_reviewed_export(&draft, &overrides, facts.as_ref(), config, active_days)
        .context("Failed to build reviewed export")?;

    // Validate against schema
    let schema_path = std::path::Path::new("schemas/reviewed.schema.json");
    if schema_path.exists() {
        validate_reviewed_schema(&export, schema_path).context("Schema validation failed")?;
    }

    // Run error-level checks
    let error_checks = run_export_error_checks(&export, config);
    if !error_checks.is_empty() {
        return Err(anyhow::anyhow!(
            "Export failed error checks: {:?}",
            error_checks
        ));
    }

    write_reviewed_json(&export, output_path).context("Failed to write reviewed.json")?;

    println!(
        "Export complete. {} projects written to {}",
        export.projects.len(),
        output_path.display()
    );

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Decision, NarrativeDecision, ProjectStatus, RecentActivity};

    /// One project with a clean, lint-free overview.
    fn project(repo_id: &str, name: &str, related: Vec<&str>) -> ProjectOverview {
        ProjectOverview {
            repo_id: repo_id.to_string(),
            name: name.to_string(),
            status: ProjectStatus::Active,
            overview: format!("Studio tool for tracking {} work.", name.to_lowercase()),
            claims: Vec::new(),
            related: related.iter().map(|r| r.to_string()).collect(),
            claims_dropped: 0,
            failure: None,
        }
    }

    /// A facts project, for building the scanned set the cards come from.
    fn facts_project(repo_id: &str, name: &str, last_commit_at: &str) -> Project {
        use crate::facts::{Language, Manifest, RecentCommit};
        use chrono::TimeZone;
        Project {
            repo_id: repo_id.to_string(),
            name: name.to_string(),
            remote_url: None,
            head: "0123456789ab".to_string(),
            commit_count: 12,
            first_commit_at: chrono::Utc.with_ymd_and_hms(2025, 1, 1, 0, 0, 0).unwrap(),
            last_commit_at: last_commit_at.parse().expect("a valid RFC 3339 timestamp"),
            languages: vec![
                Language {
                    name: "Rust".to_string(),
                    bytes: 9000,
                    share: 0.8,
                },
                Language {
                    name: "Markdown".to_string(),
                    bytes: 2000,
                    share: 0.2,
                },
            ],
            manifests: vec![Manifest {
                file: "Cargo.toml".to_string(),
                kind: "Cargo.toml".to_string(),
            }],
            readme_excerpt: None,
            recent_commits: vec![RecentCommit {
                hash: "0123456789abcdef".to_string(),
                at: chrono::Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap(),
                subject: "a commit".to_string(),
                files_changed: 1,
                insertions: 2,
                deletions: 0,
            }],
            new_commits_since_last_scan: 0,
            id_source: None,
        }
    }

    fn facts_of(projects: Vec<Project>) -> Facts {
        use chrono::TimeZone;
        Facts {
            schema_version: 1,
            scanned_at: chrono::Utc.with_ymd_and_hms(2026, 12, 6, 0, 0, 0).unwrap(),
            projects,
        }
    }

    /// Approved override whose hash matches the given published text.
    fn approved(hash_text: &str, overview: Option<&str>) -> ProjectDecision {
        ProjectDecision {
            ai: true,
            decision: Decision::Approved,
            approved_hash: Some(compute_text_hash(hash_text)),
            overview: overview.map(str::to_string),
            ..ProjectDecision::default()
        }
    }

    fn overrides_of(entries: Vec<(&str, ProjectDecision)>) -> Overrides {
        let mut overrides = Overrides::default();
        for (repo_id, entry) in entries {
            overrides.projects.insert(repo_id.to_string(), entry);
        }
        overrides
    }

    fn build(draft: &Draft, overrides: &Overrides) -> ReviewedExport {
        build_reviewed_export(draft, overrides, None, &ReviewConfig::default(), 30)
            .expect("export builds")
    }

    fn export_json(export: &ReviewedExport) -> String {
        serde_json::to_string(export).expect("serializes")
    }

    #[test]
    fn empty_overview_override_falls_back_to_draft() {
        let p = project("r1", "Alpha", vec![]);
        let mut draft = Draft::default();
        draft.projects.push(p.clone());
        let export = build(
            &draft,
            &overrides_of(vec![("r1", approved(&p.overview, Some("")))]),
        );
        assert_eq!(export.projects.len(), 1);
        assert_eq!(export.projects[0].overview, p.overview);
    }

    #[test]
    fn invalid_status_override_falls_back_to_computed() {
        let p = project("r1", "Alpha", vec![]);
        let mut draft = Draft::default();
        draft.projects.push(p.clone());
        let mut entry = approved(&p.overview, None);
        entry.status = Some("shipped".to_string());
        let export = build(&draft, &overrides_of(vec![("r1", entry)]));
        assert_eq!(export.projects[0].status, "active");
    }

    #[test]
    fn valid_status_override_is_honored() {
        let p = project("r1", "Alpha", vec![]);
        let mut draft = Draft::default();
        draft.projects.push(p.clone());
        let mut entry = approved(&p.overview, None);
        entry.status = Some("built".to_string());
        let export = build(&draft, &overrides_of(vec![("r1", entry)]));
        assert_eq!(export.projects[0].status, "built");
    }

    #[test]
    fn non_empty_overview_override_is_honored() {
        let p = project("r1", "Alpha", vec![]);
        let mut draft = Draft::default();
        draft.projects.push(p.clone());
        let export = build(
            &draft,
            &overrides_of(vec![(
                "r1",
                approved("Owner edited text", Some("Owner edited text")),
            )]),
        );
        assert_eq!(export.projects.len(), 1);
        assert_eq!(export.projects[0].overview, "Owner edited text");
    }

    /// The exported JSON must validate against the real schema file, with the
    /// override status also accepted by the schema's enum.
    #[test]
    fn export_validates_against_reviewed_schema() {
        let p = project("r1", "Alpha", vec![]);
        let mut draft = Draft::default();
        draft.projects.push(p.clone());
        let mut entry = approved(&p.overview, None);
        entry.status = Some("built".to_string());
        let export = build(&draft, &overrides_of(vec![("r1", entry)]));

        let schema_path = Path::new("schemas/reviewed.schema.json");
        validate_reviewed_schema(&export, schema_path).expect("export matches schema");
    }

    /// `related` holds project names, so the exported set must be compared by
    /// name: an approved name survives, a hidden or pending name is dropped.
    #[test]
    fn related_keeps_only_exported_project_names() {
        let alpha = project("repo-alpha", "Alpha", vec!["Beta", "Gamma"]);
        let beta = project("repo-beta", "Beta", vec!["Alpha"]);
        let gamma = project("repo-gamma", "Gamma", vec!["Alpha"]);
        let mut draft = Draft::default();
        draft
            .projects
            .extend([alpha.clone(), beta.clone(), gamma.clone()]);

        // Gamma is hidden, Beta approved, Alpha approved.
        let gamma_entry = ProjectDecision {
            decision: Decision::Hidden,
            ..ProjectDecision::default()
        };
        let overrides = overrides_of(vec![
            ("repo-alpha", approved(&alpha.overview, None)),
            ("repo-beta", approved(&beta.overview, None)),
            ("repo-gamma", gamma_entry),
        ]);

        let export = build(&draft, &overrides);
        assert_eq!(export.projects.len(), 2);

        let alpha_out = export
            .projects
            .iter()
            .find(|p| p.name == "Alpha")
            .expect("Alpha exported");
        assert_eq!(alpha_out.related, vec!["Beta".to_string()]);
        assert!(!alpha_out.related.contains(&"Gamma".to_string()));

        // The filtered function itself must reject names, not repo_ids.
        let names: HashSet<String> = export.projects.iter().map(|p| p.name.clone()).collect();
        assert_eq!(
            filter_related(&["Beta".to_string(), "Gamma".to_string()], &names),
            vec!["Beta".to_string()]
        );
        let ids: HashSet<String> = export.projects.iter().map(|p| p.repo_id.clone()).collect();
        assert!(filter_related(&["Beta".to_string()], &ids).is_empty());
    }

    /// A hidden project's name may appear nowhere in the exported JSON.
    #[test]
    fn hidden_project_name_absent_from_whole_export() {
        let alpha = project("repo-alpha", "Alpha", vec!["Ghost"]);
        let ghost = project("repo-ghost", "Ghost", vec!["Alpha"]);
        let mut draft = Draft::default();
        draft.projects.extend([alpha.clone(), ghost.clone()]);
        draft.recent_activity = RecentActivity {
            summary: "Recent activity across Alpha and Ghost.".to_string(),
            claims: Vec::new(),
            failure: None,
        };

        let ghost_entry = ProjectDecision {
            decision: Decision::Hidden,
            ..ProjectDecision::default()
        };
        let overrides = overrides_of(vec![
            ("repo-alpha", approved(&alpha.overview, None)),
            ("repo-ghost", ghost_entry),
        ]);

        // The generated narrative still names the hidden project (it came from
        // the M2 draft), and it is neither approved nor fresh, so export must
        // leave it out rather than publish that name.
        let export = build(&draft, &overrides);
        let json = export_json(&export);
        assert!(!json.contains("Ghost"), "hidden name leaked: {}", json);
        assert!(export.recent_activity.is_none());

        // Even an approved narrative that was not refreshed after the hide (its
        // set hash predates it) is stale, so the name stays out.
        let stale_overrides = crate::decisions::apply_narrative_approve(
            overrides.clone(),
            &draft.recent_activity.summary,
            "before-the-hide",
        );
        let export = build(&draft, &stale_overrides);
        assert!(!export_json(&export).contains("Ghost"));
        assert!(export.recent_activity.is_none());
    }

    /// Without a correct approved_set_hash the narrative can never be approved,
    /// so a stale or unapproved one must yield `recent_activity: null`.
    #[test]
    fn unapproved_narrative_yields_null_recent_activity() {
        let alpha = project("repo-alpha", "Alpha", vec![]);
        let mut draft = Draft::default();
        draft.projects.push(alpha.clone());
        draft.recent_activity = RecentActivity {
            summary: "Worked on Alpha.".to_string(),
            claims: Vec::new(),
            failure: None,
        };

        // No [narrative] override at all.
        let overrides = overrides_of(vec![("repo-alpha", approved(&alpha.overview, None))]);
        let export = build(&draft, &overrides);
        assert!(export.recent_activity.is_none());

        // Approved, but the approved set hash does not match -> stale.
        let mut overrides = overrides_of(vec![("repo-alpha", approved(&alpha.overview, None))]);
        overrides.narrative = NarrativeDecision {
            decision: Decision::Approved,
            approved_hash: Some(compute_text_hash(&draft.recent_activity.summary)),
            approved_set_hash: Some("deadbeef".to_string()),
            summary: None,
        };
        let export = build(&draft, &overrides);
        assert!(export.recent_activity.is_none());

        // Approved with the right set hash -> exported.
        let mut overrides = overrides_of(vec![("repo-alpha", approved(&alpha.overview, None))]);
        let set_hash = crate::decisions::approved_set_hash_for_draft(&overrides, &draft);
        overrides.narrative = NarrativeDecision {
            decision: Decision::Approved,
            approved_hash: Some(compute_text_hash(&draft.recent_activity.summary)),
            approved_set_hash: Some(set_hash),
            summary: None,
        };
        let export = build(&draft, &overrides);
        let activity = export.recent_activity.as_ref().expect("narrative approved");
        assert_eq!(activity.summary, "Worked on Alpha.");

        // An owner-edited summary replaces the generated one.
        let mut overrides = overrides_of(vec![("repo-alpha", approved(&alpha.overview, None))]);
        let set_hash = crate::decisions::approved_set_hash_for_draft(&overrides, &draft);
        // The hash lives in the *generated* text, but the exported text is the
        // override's summary, so the staleness comparison must use the draft
        // text. An edit therefore always reads as stale until `review
        // narrative` re-approves it, which is the intended safety.
        overrides.narrative = crate::decisions::apply_narrative_edit(
            overrides.clone(),
            "Owner edited narrative.",
            |_| Vec::new(),
        )
        .expect("edit applies")
        .narrative
        .clone();
        overrides.narrative.approved_set_hash = Some(set_hash.clone());
        let export = build(&draft, &overrides);
        assert!(export.recent_activity.is_none());

        // Re-approving the generated text with the same set hash publishes the
        // owner-edited summary instead of the draft's.
        overrides.narrative = crate::decisions::apply_narrative_approve(
            overrides.clone(),
            &draft.recent_activity.summary,
            &set_hash,
        )
        .narrative
        .clone();
        let export = build(&draft, &overrides);
        assert_eq!(
            export.recent_activity.as_ref().map(|a| a.summary.as_str()),
            Some("Owner edited narrative.")
        );
    }

    /// The approved set hash changes when any approved text changes.
    #[test]
    fn approved_set_hash_tracks_approved_text() {
        let alpha = project("repo-alpha", "Alpha", vec![]);
        let beta = project("repo-beta", "Beta", vec![]);
        // The draft is what supplies a project's published text when the owner
        // set no override, so the hash must be computed against it.
        let mut draft = Draft::default();
        draft.projects.extend([alpha.clone(), beta.clone()]);
        let mut overrides = overrides_of(vec![
            ("repo-alpha", approved(&alpha.overview, None)),
            ("repo-beta", approved(&beta.overview, None)),
        ]);
        let first = crate::decisions::approved_set_hash_for_draft(&overrides, &draft);

        // Owner re-edits Alpha's published text -> different hash.
        overrides.projects.insert(
            "repo-alpha".to_string(),
            approved("Another look at Alpha.", Some("Another look at Alpha.")),
        );
        let second = crate::decisions::approved_set_hash_for_draft(&overrides, &draft);
        assert_ne!(first, second);

        // Same text again -> same hash, so unchanged text does not look stale.
        let mut again = overrides_of(vec![
            (
                "repo-alpha",
                approved("Another look at Alpha.", Some("Another look at Alpha.")),
            ),
            ("repo-beta", approved(&beta.overview, None)),
        ]);
        again.projects.insert(
            "repo-alpha".to_string(),
            approved("Another look at Alpha.", Some("Another look at Alpha.")),
        );
        assert_eq!(
            second,
            crate::decisions::approved_set_hash_for_draft(&again, &draft)
        );
    }

    /// Sorting honours `order` ascending, unset last, then name.
    #[test]
    fn projects_sorted_by_order_then_name() {
        let alpha = project("repo-alpha", "Alpha", vec![]);
        let beta = project("repo-beta", "Beta", vec![]);
        let gamma = project("repo-gamma", "Gamma", vec![]);
        let delta = project("repo-delta", "Delta", vec![]);
        let mut draft = Draft::default();
        draft
            .projects
            .extend([alpha.clone(), beta.clone(), gamma.clone(), delta.clone()]);

        let mut with_order = approved(&alpha.overview, None);
        with_order.order = Some(2);
        let mut explicit_zero = approved(&gamma.overview, None);
        explicit_zero.order = Some(0);
        let overrides = overrides_of(vec![
            ("repo-alpha", with_order),
            ("repo-beta", approved(&beta.overview, None)),
            ("repo-gamma", explicit_zero),
            ("repo-delta", approved(&delta.overview, None)),
        ]);

        let export = build(&draft, &overrides);
        let names: Vec<&str> = export.projects.iter().map(|p| p.name.as_str()).collect();
        assert_eq!(names, vec!["Gamma", "Alpha", "Beta", "Delta"]);
    }

    /// Export must fail with a fatal error when any included text has an
    /// error-level check.
    #[test]
    fn run_export_error_checks_rejects_bad_text() {
        let alpha = project("repo-alpha", "Alpha", vec![]);
        let mut draft = Draft::default();
        draft.projects.push(alpha.clone());
        let overrides = overrides_of(vec![("repo-alpha", approved(&alpha.overview, None))]);
        let clean = build(&draft, &overrides);
        assert!(run_export_error_checks(&clean, &ReviewConfig::default()).is_empty());

        let mut bad = clean.clone();
        bad.projects[0].overview =
            "Renames files with the api_key: abc123def456 pattern.".to_string();
        let checks = run_export_error_checks(&bad, &ReviewConfig::default());
        assert!(checks.iter().any(|c| c.code == "prose_lint"));

        // The narrative text is checked too, so a lint hit there also blocks.
        let mut long = clean.clone();
        long.recent_activity = Some(ReviewedActivity {
            summary: "See https://example.com for details".to_string(),
        });
        assert!(!run_export_error_checks(&long, &ReviewConfig::default()).is_empty());
    }

    /// The feature itself: a scanned project the owner never sent to the writer
    /// still appears in the portfolio, as a card built from its facts.
    #[test]
    fn a_scanned_project_not_sent_to_the_writer_is_a_minimal_card() {
        // One enriched project, plus one that was scanned but never opted in.
        let alpha = project("repo-alpha", "Alpha", vec![]);
        let mut draft = Draft::default();
        draft.projects.push(alpha.clone());
        let overrides = overrides_of(vec![("repo-alpha", approved(&alpha.overview, None))]);
        let facts = facts_of(vec![
            facts_project("repo-alpha", "Alpha", "2026-12-01T00:00:00Z"),
            facts_project("repo-beta", "Beta", "2026-12-02T00:00:00Z"),
        ]);
        let export = build_reviewed_export(
            &draft,
            &overrides,
            Some(&facts),
            &ReviewConfig::default(),
            30,
        )
        .expect("export builds");
        assert_eq!(export.projects.len(), 2, "both projects are published");
        let card = export
            .projects
            .iter()
            .find(|p| p.name == "Beta")
            .expect("the scanned project is present");
        assert_eq!(card.source, "minimal");
        assert_eq!(card.status, "active");
        // The card is built from facts: name, status, commit count, languages.
        assert!(card.overview.starts_with("Beta"), "{}", card.overview);
        assert!(card.overview.contains("12 commits"), "{}", card.overview);
        assert!(card.overview.contains("Rust"), "{}", card.overview);
        // Markdown and JSON are not programming languages: never on a card.
        assert!(!card.overview.contains("Markdown"), "{}", card.overview);
        // The enriched project keeps its reviewed prose and its own source.
        let ai = export
            .projects
            .iter()
            .find(|p| p.name == "Alpha")
            .expect("the enriched project is present");
        assert_eq!(ai.source, "ai");
        assert_eq!(ai.overview, alpha.overview);
    }
    /// An owner who hid a project meant it: a card must not reintroduce it.
    #[test]
    fn a_hidden_project_is_not_turned_into_a_card() {
        let alpha = project("repo-alpha", "Alpha", vec![]);
        let mut draft = Draft::default();
        draft.projects.push(alpha.clone());
        let hidden = ProjectDecision {
            ai: true,
            decision: Decision::Hidden,
            ..approved(&alpha.overview, None)
        };
        let overrides = overrides_of(vec![("repo-alpha", approved(&alpha.overview, None))]);
        let mut overrides = overrides;
        overrides.projects.insert("repo-beta".to_string(), hidden);
        let facts = facts_of(vec![
            facts_project("repo-alpha", "Alpha", "2026-12-01T00:00:00Z"),
            facts_project("repo-beta", "Beta", "2026-12-02T00:00:00Z"),
        ]);
        let export = build_reviewed_export(
            &draft,
            &overrides,
            Some(&facts),
            &ReviewConfig::default(),
            30,
        )
        .expect("export builds");
        assert_eq!(export.projects.len(), 1);
        assert!(export.projects.iter().all(|p| p.name != "Beta"));
    }
    /// The card is public output with nobody reviewing it, so the owner's private
    /// words must be refused there too: a deny term in a project name must not be
    /// published, and the card falls back to a neutral line instead.
    #[test]
    fn a_deny_term_in_a_project_name_never_reaches_a_card() {
        let config = ReviewConfig {
            deny_terms: vec!["acme-client".to_string()],
            ..ReviewConfig::default()
        };
        let export = build_minimal_card(
            &facts_project("repo-beta", "acme-client-tool", "2026-12-02T00:00:00Z"),
            &config,
            30,
        );
        assert_eq!(export, "This project is private.");
    }
    /// A project name shaped like a path or an email is a lint hit, and the card
    /// falls back rather than publishing it.
    #[test]
    fn a_lint_hit_in_a_project_name_falls_back_to_a_neutral_card() {
        let config = ReviewConfig::default();
        let card = build_minimal_card(
            &facts_project("repo-x", "/home/user/secrets/tool", "2026-12-02T00:00:00Z"),
            &config,
            30,
        );
        assert_eq!(card, "This project is private.");
    }
    /// With no facts there is nothing to build cards from, and the export behaves
    /// exactly as before: only the reviewed projects.
    #[test]
    fn without_facts_there_are_no_cards() {
        let alpha = project("repo-alpha", "Alpha", vec![]);
        let mut draft = Draft::default();
        draft.projects.push(alpha.clone());
        let overrides = overrides_of(vec![("repo-alpha", approved(&alpha.overview, None))]);
        let export = build_reviewed_export(&draft, &overrides, None, &ReviewConfig::default(), 30)
            .expect("export builds");
        assert_eq!(export.projects.len(), 1);
        assert_eq!(export.projects[0].source, "ai");
    }
    /// The schema must accept the new field and the new source value.
    #[test]
    fn the_schema_accepts_minimal_cards() {
        let alpha = project("repo-alpha", "Alpha", vec![]);
        let mut draft = Draft::default();
        draft.projects.push(alpha.clone());
        let overrides = overrides_of(vec![("repo-alpha", approved(&alpha.overview, None))]);
        let facts = facts_of(vec![
            facts_project("repo-alpha", "Alpha", "2026-12-01T00:00:00Z"),
            facts_project("repo-beta", "Beta", "2026-12-02T00:00:00Z"),
        ]);
        let export = build_reviewed_export(
            &draft,
            &overrides,
            Some(&facts),
            &ReviewConfig::default(),
            30,
        )
        .expect("export builds");
        let dir = std::env::temp_dir().join("pe-schema-check");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let schema_path = dir.join("reviewed.schema.json");
        std::fs::write(
            &schema_path,
            std::fs::read_to_string("schemas/reviewed.schema.json").expect("repo schema"),
        )
        .unwrap();
        validate_reviewed_schema(&export, &schema_path).expect("schema accepts cards");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
