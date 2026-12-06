//! Decisions module - handles overrides.toml loading/saving and decision logic for M3.

use crate::model::{
    Decision, Draft, NarrativeDecision, Overrides, ProjectDecision, ProjectOverview, ReviewReport,
};
use anyhow::{Context, Result};
use sha2::{Digest, Sha256};
use std::path::Path;
use toml_edit::Key;

/// Load overrides from file.
pub fn load_overrides(path: &Path) -> Result<Overrides> {
    if !path.exists() {
        return Ok(Overrides::default());
    }
    let content = std::fs::read_to_string(path)
        .with_context(|| format!("Failed to read overrides from {}", path.display()))?;
    let overrides: Overrides = toml::from_str(&content)
        .with_context(|| format!("Failed to parse overrides from {}", path.display()))?;
    Ok(overrides)
}

/// Keys a `[projects."<repo_id>"]` table owns. Anything else in that table is
/// not ours to touch.
const PROJECT_KEYS: &[&str] = &[
    "ai",
    "decision",
    "approved_hash",
    "overview",
    "featured",
    "status",
    "order",
];

/// Keys the `[narrative]` table owns.
const NARRATIVE_KEYS: &[&str] = &["decision", "approved_hash", "approved_set_hash", "summary"];

/// Turn our typed value into a `toml_edit` value, keeping formatting neutral.
fn toml_value(value: &toml::Value) -> toml_edit::Value {
    match value {
        toml::Value::String(s) => toml_edit::Value::from(s.clone()),
        toml::Value::Integer(i) => toml_edit::Value::from(*i),
        toml::Value::Boolean(b) => toml_edit::Value::from(*b),
        toml::Value::Float(f) => toml_edit::Value::from(*f),
        toml::Value::Datetime(d) => toml_edit::Value::from(d.to_string()),
        toml::Value::Array(a) => {
            let mut arr = toml_edit::Array::new();
            for item in a {
                arr.push(toml_value(item));
            }
            toml_edit::Value::Array(arr)
        }
        toml::Value::Table(t) => {
            let mut table = toml_edit::InlineTable::new();
            for (k, v) in t {
                table.insert(k, toml_value(v));
            }
            toml_edit::Value::InlineTable(table)
        }
    }
}

/// Write only the keys we own, leaving comments, key order and every unknown
/// key in the parsed document untouched.
///
/// A key we own but no longer carry (`None`, e.g. `status` after the Built
/// toggle is turned off) is *removed* rather than left behind: `toml::Value`
/// cannot tell "absent" from "cleared", so a stale key would survive the edit
/// and every later read would see the old value.
fn set_owned(table: &mut toml_edit::Table, owned: &toml::Table, keys: &[&str]) {
    for key in keys {
        match owned.get(*key) {
            Some(value) => {
                table[*key] = toml_edit::value(toml_value(value));
            }
            None => {
                table.remove(key);
            }
        }
    }
}

/// Save overrides to file, preserving comments, key order and unknown keys.
///
/// RUST NOTE: the file is parsed as an editing document (`DocumentMut`) rather
/// than a value, so its original whitespace and comments survive; only the keys
/// this module owns are rewritten.
pub fn save_overrides(overrides: &Overrides, path: &Path) -> Result<()> {
    let mut doc = if path.exists() {
        let content = std::fs::read_to_string(path)
            .with_context(|| format!("Failed to read overrides from {}", path.display()))?;
        content
            .parse::<toml_edit::DocumentMut>()
            .with_context(|| format!("Failed to parse overrides from {}", path.display()))?
    } else {
        toml_edit::DocumentMut::new()
    };

    // Always emit `[projects]` even when empty: `Overrides` requires the key, so a
    // file without it would not load back.
    let projects = doc
        .as_table_mut()
        .entry("projects")
        .or_insert(toml_edit::Item::Table(toml_edit::Table::new()))
        .as_table_mut()
        .ok_or_else(|| anyhow::anyhow!("Overrides key 'projects' is not a table"))?;

    for (repo_id, decision) in &overrides.projects {
        let key = Key::new(repo_id);
        let table = projects
            .entry_format(&key)
            .or_insert(toml_edit::Item::Table(toml_edit::Table::new()))
            .as_table_mut()
            .ok_or_else(|| anyhow::anyhow!("Overrides key '{}' is not a table", repo_id))?;
        let owned = toml::Value::try_from(decision)
            .map_err(|e| anyhow::anyhow!("Failed to encode decision: {}", e))?;
        let owned = owned.as_table().cloned().unwrap_or_default();
        set_owned(table, &owned, PROJECT_KEYS);
    }

    let owned = toml::Value::try_from(&overrides.narrative)
        .map(|v| v.as_table().cloned().unwrap_or_default())
        .unwrap_or_default();
    let narrative = doc
        .as_table_mut()
        .entry("narrative")
        .or_insert(toml_edit::Item::Table(toml_edit::Table::new()))
        .as_table_mut()
        .ok_or_else(|| anyhow::anyhow!("Overrides key 'narrative' is not a table"))?;
    set_owned(narrative, &owned, NARRATIVE_KEYS);

    std::fs::write(path, doc.to_string())
        .with_context(|| format!("Failed to write overrides to {}", path.display()))?;
    Ok(())
}

/// Determine effective decision for a project.
pub fn effective_decision(
    override_opt: Option<&ProjectDecision>,
    project: &ProjectOverview,
) -> Decision {
    let Some(override_data) = override_opt else {
        return Decision::Pending;
    };

    match override_data.decision {
        Decision::Hidden => Decision::Hidden,
        Decision::Approved => {
            let published_text = override_data
                .overview
                .as_deref()
                .unwrap_or(&project.overview);
            let text_hash = crate::export::compute_text_hash(published_text);

            if override_data.approved_hash.as_ref() == Some(&text_hash) {
                Decision::Approved
            } else {
                Decision::Stale
            }
        }
        Decision::Pending => Decision::Pending,
        Decision::Stale => Decision::Stale,
    }
}
/// Check if a project is stale.
#[allow(dead_code)]
pub fn is_stale(override_opt: Option<&ProjectDecision>, project: &ProjectOverview) -> bool {
    matches!(effective_decision(override_opt, project), Decision::Stale)
}

/// Apply approve action.
pub fn apply_approve(mut overrides: Overrides, repo_id: &str, published_text: &str) -> Overrides {
    let text_hash = crate::export::compute_text_hash(published_text);
    let entry = overrides.projects.entry(repo_id.to_string()).or_default();
    entry.decision = Decision::Approved;
    entry.approved_hash = Some(text_hash);
    overrides
}

/// Apply approve with suggestion action.
pub fn apply_approve_with_suggestion(
    mut overrides: Overrides,
    repo_id: &str,
    suggestion: &str,
    published_text: &str,
) -> Result<Overrides> {
    let text_hash = crate::export::compute_text_hash(published_text);
    let entry = overrides.projects.entry(repo_id.to_string()).or_default();
    entry.decision = Decision::Approved;
    entry.overview = Some(suggestion.to_string());
    entry.approved_hash = Some(text_hash);
    Ok(overrides)
}

/// Apply edit action.
pub fn apply_edit(
    mut overrides: Overrides,
    repo_id: &str,
    new_overview: &str,
    code_checks_fn: impl FnOnce(&str) -> Vec<crate::model::ReviewCheck>,
) -> Result<Overrides> {
    // Run code checks on the new text
    let checks = code_checks_fn(new_overview);
    let has_errors = checks
        .iter()
        .any(|c| c.severity == crate::model::Severity::Error);
    if has_errors {
        anyhow::bail!("Edited text has error-level checks: {:?}", checks);
    }

    let text_hash = crate::export::compute_text_hash(new_overview);
    let entry = overrides.projects.entry(repo_id.to_string()).or_default();
    entry.decision = Decision::Approved;
    entry.overview = Some(new_overview.to_string());
    entry.approved_hash = Some(text_hash);
    Ok(overrides)
}

/// Apply hide action.
pub fn apply_hide(mut overrides: Overrides, repo_id: &str) -> Overrides {
    let entry = overrides.projects.entry(repo_id.to_string()).or_default();
    entry.decision = Decision::Hidden;
    overrides
}

/// Apply skip action (no change).
#[allow(dead_code)]
pub fn apply_skip(overrides: Overrides, _repo_id: &str) -> Overrides {
    overrides
}

/// Apply featured toggle.
pub fn apply_featured_toggle(mut overrides: Overrides, repo_id: &str, featured: bool) -> Overrides {
    let entry = overrides.projects.entry(repo_id.to_string()).or_default();
    entry.featured = Some(featured);
    overrides
}

/// Apply built toggle.
pub fn apply_built_toggle(mut overrides: Overrides, repo_id: &str, built: bool) -> Overrides {
    let entry = overrides.projects.entry(repo_id.to_string()).or_default();
    entry.status = if built {
        Some("built".to_string())
    } else {
        None
    };
    overrides
}

/// Apply order override.
#[allow(dead_code)]
pub fn apply_order(mut overrides: Overrides, repo_id: &str, order: i32) -> Overrides {
    let entry = overrides.projects.entry(repo_id.to_string()).or_default();
    entry.order = Some(order);
    overrides
}

/// Determine effective decision for narrative.
pub fn narrative_effective_decision(
    narrative_override: &NarrativeDecision,
    current_narrative: &str,
    approved_set_hash: &str,
) -> Decision {
    match narrative_override.decision {
        Decision::Approved => {
            let text_hash = crate::export::compute_text_hash(current_narrative);
            if narrative_override.approved_hash.as_ref() == Some(&text_hash)
                && narrative_override.approved_set_hash.as_deref() == Some(approved_set_hash)
            {
                Decision::Approved
            } else {
                Decision::Stale
            }
        }
        Decision::Pending => Decision::Pending,
        Decision::Hidden => Decision::Hidden,
        Decision::Stale => Decision::Stale,
    }
}

/// Check if narrative is stale.
#[allow(dead_code)]
pub fn narrative_is_stale(
    narrative_override: &NarrativeDecision,
    current_narrative: &str,
    approved_set_hash: &str,
) -> bool {
    matches!(
        narrative_effective_decision(narrative_override, current_narrative, approved_set_hash),
        Decision::Stale
    )
}

/// Apply narrative approve.
#[allow(dead_code)]
pub fn apply_narrative_approve(
    mut overrides: Overrides,
    narrative_text: &str,
    approved_set_hash: &str,
) -> Overrides {
    let text_hash = crate::export::compute_text_hash(narrative_text);
    overrides.narrative.decision = Decision::Approved;
    overrides.narrative.approved_hash = Some(text_hash);
    overrides.narrative.approved_set_hash = Some(approved_set_hash.to_string());
    overrides
}

/// Apply narrative edit.
#[allow(dead_code)]
pub fn apply_narrative_edit(
    mut overrides: Overrides,
    new_summary: &str,
    code_checks_fn: impl FnOnce(&str) -> Vec<crate::model::ReviewCheck>,
) -> Result<Overrides> {
    let checks = code_checks_fn(new_summary);
    let has_errors = checks
        .iter()
        .any(|c| c.severity == crate::model::Severity::Error);
    if has_errors {
        anyhow::bail!("Edited narrative has error-level checks: {:?}", checks);
    }

    let text_hash = crate::export::compute_text_hash(new_summary);
    overrides.narrative.decision = Decision::Approved;
    overrides.narrative.summary = Some(new_summary.to_string());
    overrides.narrative.approved_hash = Some(text_hash);
    Ok(overrides)
}

/// Apply narrative reject.
#[allow(dead_code)]
pub fn apply_narrative_reject(mut overrides: Overrides) -> Overrides {
    overrides.narrative.decision = Decision::Hidden;
    overrides
}

/// Outcome of the `review status` command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StatusOutcome {
    /// Nothing pending or stale: exit 0.
    Clear,
    /// At least one project or the narrative is pending or stale: exit 3.
    PendingOrStale,
}

/// SHA-256 over the sorted list of approved repo ids with the SHA-256 of the
/// text the narrative was written from (spec: `approved_set_hash` under
/// `[narrative]`).
///
/// The current published text is hashed, not the stored `approved_hash`,
/// because a project whose text changed without re-approval is exactly what
/// must make the narrative stale. `effective_decision` marks that project
/// stale, but the narrative needs its own signal: if it hashed the stored
/// value, an owner editing an approved overview would leave a narrative that
/// no longer matches the projects it describes.
///
/// `published_text_override` supplies the draft overview for projects whose
/// owner never set an override, so this hash stays comparable to the one the
/// narrative was approved against. Without it an entry with no `overview`
/// would hash the empty string and a re-approval would never match.
///
/// Sorted by repo_id so the hash never depends on map iteration order.
pub fn compute_approved_set_hash_with(
    overrides: &Overrides,
    published_text_override: impl Fn(&str) -> Option<String>,
) -> String {
    let mut entries: Vec<(String, String)> = overrides
        .projects
        .iter()
        .filter(|(_, decision)| decision.decision == Decision::Approved)
        .map(|(repo_id, decision)| {
            // An empty override counts as absent, matching export's published
            // text rule, so an override cleared to "" falls back to the draft.
            let published = decision
                .overview
                .as_deref()
                .filter(|s| !s.is_empty())
                .map(str::to_string)
                .or_else(|| published_text_override(repo_id))
                .unwrap_or_default();
            (
                repo_id.clone(),
                crate::export::compute_text_hash(&published),
            )
        })
        .collect();
    entries.sort();

    let mut hasher = Sha256::new();
    for (repo_id, hash) in &entries {
        hasher.update(repo_id.as_bytes());
        hasher.update(b"\n");
        hasher.update(hash.as_bytes());
        hasher.update(b"\n");
    }
    format!("{:x}", hasher.finalize())
}

/// SHA-256 over the sorted approved repo ids and their current published texts,
/// with no draft lookup: a project with no override contributes the hash of the
/// empty string. Production callers have the draft and must use
/// [`approved_set_hash_for_draft`]; this form exists for tests that want to
/// check the hash directly against overrides alone.
#[cfg(test)]
pub fn compute_approved_set_hash(overrides: &Overrides) -> String {
    compute_approved_set_hash_with(overrides, |_| None)
}

/// The approved-set hash as the narrative path computes it.
///
/// The narrative is written from the *published* texts of the approved active
/// projects, and a project with no owner override publishes its draft text, so
/// the draft must supply that text here too. Getting this wrong is exactly what
/// kept an approved narrative permanently stale (A-048).
pub fn approved_set_hash_for_draft(overrides: &Overrides, draft: &Draft) -> String {
    compute_approved_set_hash_with(overrides, |repo_id| {
        draft
            .projects
            .iter()
            .find(|p| p.repo_id == repo_id)
            .map(|p| p.overview.clone())
    })
}

/// True when there is a narrative to review at all.
///
/// The M3 status rule is "pending or stale items remain", and a narrative that
/// does not exist is not an item: an empty draft and a missing `[narrative]`
/// table both mean the owner never made one, so `review status` reports a clean
/// run instead of demanding a review of nothing.
///
/// An owner decision of `hidden` counts as existing: being *rejected* is a
/// decision the owner took, and it must keep the row (and its null export)
/// visible rather than vanish from the table.
pub fn narrative_exists(overrides: &Overrides, draft: &Draft) -> bool {
    overrides.narrative.decision != Decision::Pending
        || overrides.narrative.approved_hash.is_some()
        || overrides.narrative.approved_set_hash.is_some()
        || overrides.narrative.summary.is_some()
        || !draft.recent_activity.summary.trim().is_empty()
}

/// Run status command: print the table and report whether anything is pending.
pub fn run_status_table(
    report_path: &Path,
    draft_path: &Path,
    overrides_path: &Path,
) -> Result<StatusOutcome> {
    let report = load_report(report_path)?;
    let draft = load_draft(draft_path)?;
    let overrides = load_overrides(overrides_path)?;

    crate::review_ui::print_status_table(&report, &draft, &overrides)?;

    let mut pending_or_stale = false;
    for project_report in &report.project_reports {
        let Some(project) = draft
            .projects
            .iter()
            .find(|p| p.repo_id == project_report.repo_id)
        else {
            // A report row with no draft entry can no longer be decided.
            pending_or_stale = true;
            continue;
        };
        let decision = effective_decision(overrides.projects.get(&project_report.repo_id), project);
        if matches!(decision, Decision::Pending | Decision::Stale) {
            pending_or_stale = true;
        }
    }

    // Only an existing narrative can hold a pending decision: with no narrative
    // at all (empty draft text, no `[narrative]` keys) there is nothing to
    // review, so it must not force exit 3.
    if narrative_exists(&overrides, &draft) {
        let approved_set_hash = approved_set_hash_for_draft(&overrides, &draft);
        let narrative_decision = narrative_effective_decision(
            &overrides.narrative,
            &draft.recent_activity.summary,
            &approved_set_hash,
        );
        if matches!(
            narrative_decision,
            Decision::Pending | Decision::Stale | Decision::Hidden
        ) {
            pending_or_stale = true;
        }
    }

    if pending_or_stale {
        Ok(StatusOutcome::PendingOrStale)
    } else {
        Ok(StatusOutcome::Clear)
    }
}

fn load_report(path: &Path) -> Result<ReviewReport> {
    let content = std::fs::read_to_string(path)
        .with_context(|| format!("Failed to read review report from {}", path.display()))?;
    serde_json::from_str::<ReviewReport>(&content)
        .with_context(|| format!("Failed to parse review report from {}", path.display()))
}

fn load_draft(path: &Path) -> Result<Draft> {
    let content = std::fs::read_to_string(path)
        .with_context(|| format!("Failed to read draft from {}", path.display()))?;
    serde_json::from_str::<Draft>(&content)
        .with_context(|| format!("Failed to parse draft from {}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ProjectReport, ProjectStatus, ReviewCheck, Severity};
    use tempfile::tempdir;

    fn project(repo_id: &str, overview: &str) -> ProjectOverview {
        ProjectOverview {
            repo_id: repo_id.to_string(),
            name: repo_id.to_string(),
            status: ProjectStatus::Active,
            overview: overview.to_string(),
            claims: vec![],
            related: vec![],
            claims_dropped: 0,
            failure: None,
            source: crate::model::ProjectSource::Full,
        }
    }

    fn error_check() -> ReviewCheck {
        ReviewCheck {
            code: "prose_lint".to_string(),
            severity: Severity::Error,
            message: "hex found".to_string(),
        }
    }

    fn warning_check() -> ReviewCheck {
        ReviewCheck {
            code: "jargon".to_string(),
            severity: Severity::Warning,
            message: "jargon found".to_string(),
        }
    }

    #[test]
    fn save_overrides_preserves_comments_and_unknown_keys() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("overrides.toml");
        let original = "# hello\n\n[extra]\nx = 1\n";
        std::fs::write(&path, original).unwrap();

        let mut overrides = Overrides::default();
        overrides = apply_approve(overrides, "repo/a", "Some text");

        save_overrides(&overrides, &path).unwrap();

        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(saved.contains("# hello"), "comment lost: {saved}");
        assert!(saved.contains("[extra]"), "unknown table lost: {saved}");
        assert!(saved.contains("x = 1"), "unknown key lost: {saved}");
        // And our own keys did land.
        let reloaded = load_overrides(&path).unwrap();
        let decision = reloaded.projects.get("repo/a").unwrap();
        assert_eq!(decision.decision, Decision::Approved);
    }

    #[test]
    fn save_overrides_starts_from_empty_when_missing() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("missing.toml");
        let mut overrides = Overrides::default();
        overrides = apply_hide(overrides, "repo/a");
        save_overrides(&overrides, &path).unwrap();
        let reloaded = load_overrides(&path).unwrap();
        assert_eq!(
            reloaded.projects.get("repo/a").unwrap().decision,
            Decision::Hidden
        );
    }

    /// Clearing an owned key must remove it from the file, not leave the old
    /// value behind: a `status = "built"` that survives a toggle-off would
    /// still read as built on the next run.
    #[test]
    fn save_overrides_removes_cleared_owned_keys() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("overrides.toml");
        std::fs::write(
            &path,
            "# comment survives\n[projects.\"repo/a\"]\nai = true\ndecision = \"approved\"\nstatus = \"built\"\ncustom = \"keep me\"\n\n[narrative]\ndecision = \"pending\"\n",
        )
        .unwrap();

        let mut overrides = load_overrides(&path).unwrap();
        // Turning Built off in the interactive loop clears the override.
        overrides = apply_built_toggle(overrides, "repo/a", false);
        save_overrides(&overrides, &path).unwrap();

        let saved = std::fs::read_to_string(&path).unwrap();
        assert!(
            !saved.contains("status = \"built\""),
            "cleared key survived: {saved}"
        );
        assert!(
            saved.contains("# comment survives"),
            "comment lost: {saved}"
        );
        assert!(
            saved.contains("custom = \"keep me\""),
            "unknown key lost: {saved}"
        );
        assert_eq!(
            load_overrides(&path).unwrap().projects["repo/a"].status,
            None
        );
    }

    /// The `[narrative]` table is ours too: its keys are written and cleared
    /// without disturbing anything else in the file.
    #[test]
    fn save_overrides_writes_narrative_keys() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("overrides.toml");
        std::fs::write(&path, "# top\n").unwrap();

        let mut overrides = Overrides::default();
        overrides = apply_approve(overrides, "repo/a", "One text");
        let set_hash = compute_approved_set_hash(&overrides);
        overrides = apply_narrative_approve(overrides, "A summary.", &set_hash);
        save_overrides(&overrides, &path).unwrap();

        let reloaded = load_overrides(&path).unwrap();
        assert_eq!(reloaded.narrative.decision, Decision::Approved);
        assert_eq!(
            reloaded.narrative.approved_set_hash.as_deref(),
            Some(set_hash.as_str())
        );
        assert!(std::fs::read_to_string(&path).unwrap().contains("# top"));
    }

    #[test]
    fn apply_approve_stores_decision_and_hash_of_published_text() {
        let overrides = apply_approve(Overrides::default(), "repo/a", "One published text");
        let decision = overrides.projects.get("repo/a").unwrap();
        assert_eq!(decision.decision, Decision::Approved);
        assert_eq!(
            decision.approved_hash.as_deref(),
            Some(crate::export::compute_text_hash("One published text").as_str())
        );
        assert_eq!(decision.overview, None);
    }

    #[test]
    fn apply_approve_with_suggestion_stores_overview_and_hash() {
        let result = apply_approve_with_suggestion(
            Overrides::default(),
            "repo/a",
            "Suggested text",
            "Suggested text",
        )
        .unwrap();
        let decision = result.projects.get("repo/a").unwrap();
        assert_eq!(decision.decision, Decision::Approved);
        assert_eq!(decision.overview.as_deref(), Some("Suggested text"));
        assert_eq!(
            decision.approved_hash.as_deref(),
            Some(crate::export::compute_text_hash("Suggested text").as_str())
        );
    }

    #[test]
    fn apply_edit_blocks_on_errors() {
        let err = apply_edit(Overrides::default(), "repo/a", "bad text", |_| {
            vec![error_check()]
        });
        assert!(
            err.is_err(),
            "an edit with error-level checks must not save"
        );
    }

    #[test]
    fn apply_edit_saves_when_checks_are_clean() {
        let result = apply_edit(Overrides::default(), "repo/a", "clean text", |_| {
            vec![warning_check()]
        })
        .unwrap();
        let decision = result.projects.get("repo/a").unwrap();
        assert_eq!(decision.decision, Decision::Approved);
        assert_eq!(decision.overview.as_deref(), Some("clean text"));
    }

    #[test]
    fn apply_hide_stores_hidden() {
        let overrides = apply_hide(Overrides::default(), "repo/a");
        assert_eq!(
            overrides.projects.get("repo/a").unwrap().decision,
            Decision::Hidden
        );
    }

    #[test]
    fn apply_skip_returns_input_unchanged() {
        let overrides = apply_approve(Overrides::default(), "repo/a", "text");
        let after = apply_skip(overrides.clone(), "repo/a");
        assert_eq!(
            after.projects.get("repo/a").unwrap().decision,
            Decision::Approved
        );
        assert_eq!(after.projects.len(), 1);
    }

    #[test]
    fn approved_set_hash_changes_when_approved_hash_changes() {
        let base = apply_approve(Overrides::default(), "repo/a", "text");
        let before = compute_approved_set_hash(&base);

        let mut changed = base.clone();
        // compute_approved_set_hash hashes the CURRENT published text (overview or draft),
        // not the stored approved_hash. Changing the overview changes the hash.
        changed.projects.get_mut("repo/a").unwrap().overview = Some("different text".to_string());
        assert_ne!(before, compute_approved_set_hash(&changed));
    }

    #[test]
    fn approved_set_hash_ignores_pending_and_hidden() {
        let mut overrides = apply_approve(Overrides::default(), "repo/a", "text");
        let before = compute_approved_set_hash(&overrides);

        overrides = apply_hide(overrides, "repo/b");
        overrides = apply_skip(overrides, "repo/c");
        assert_eq!(before, compute_approved_set_hash(&overrides));
    }

    #[test]
    fn status_outcome_reports_pending_and_stale() {
        let dir = tempdir().unwrap();
        let report_path = dir.path().join("report.json");
        let draft_path = dir.path().join("draft.json");
        let overrides_path = dir.path().join("overrides.toml");

        let draft = Draft {
            schema_version: 1,
            enriched_at: chrono::Utc::now(),
            model: "m".into(),
            prompt_version: "1".into(),
            projects: vec![project("repo/a", "Text one")],
            recent_activity: crate::model::RecentActivity {
                summary: String::new(),
                claims: vec![],
                failure: None,
            },
        };
        std::fs::write(&draft_path, serde_json::to_string(&draft).unwrap()).unwrap();

        let report = ReviewReport {
            schema_version: 1,
            generated_at: chrono::Utc::now(),
            project_reports: vec![ProjectReport {
                repo_id: "repo/a".to_string(),
                name: "repo/a".to_string(),
                checks: vec![],
                ai_result: None,
                text_hash: String::new(),
                review_model: String::new(),
                prompt_version: "1".into(),
                timestamp: chrono::Utc::now(),
            }],
        };
        std::fs::write(&report_path, serde_json::to_string(&report).unwrap()).unwrap();

        // Nothing decided yet: pending.
        save_overrides(&Overrides::default(), &overrides_path).unwrap();
        assert_eq!(
            run_status_table(&report_path, &draft_path, &overrides_path).unwrap(),
            StatusOutcome::PendingOrStale
        );

        // Approve the published text and leave the narrative completely untouched:
        // no `[narrative]` keys, no draft narrative text. That is not a pending
        // item (the owner never made one), so the run is clear.
        let mut overrides = apply_approve(Overrides::default(), "repo/a", "Text one");
        save_overrides(&overrides, &overrides_path).unwrap();
        assert_eq!(
            run_status_table(&report_path, &draft_path, &overrides_path).unwrap(),
            StatusOutcome::Clear
        );

        // Change the approved text: stale.
        overrides.projects.get_mut("repo/a").unwrap().approved_hash =
            Some("not-the-hash".to_string());
        save_overrides(&overrides, &overrides_path).unwrap();
        assert_eq!(
            run_status_table(&report_path, &draft_path, &overrides_path).unwrap(),
            StatusOutcome::PendingOrStale
        );
    }

    /// A project with no override must never be silently approved (the
    /// `None => Pending` arm), and the approved-set hash must not treat that
    /// missing entry as an approved project with an empty text.
    #[test]
    fn approved_set_hash_neither_approves_nor_hashes_a_missing_entry() {
        let p = project("repo/a", "One");
        let mut overrides = Overrides::default();

        assert_eq!(
            effective_decision(overrides.projects.get("repo/a"), &p),
            Decision::Pending
        );
        let without_entry = compute_approved_set_hash(&overrides);

        // A hidden project is not approved either.
        overrides = apply_hide(overrides, "repo/a");
        assert_eq!(
            effective_decision(overrides.projects.get("repo/a"), &p),
            Decision::Hidden
        );
        assert_eq!(without_entry, compute_approved_set_hash(&overrides));
    }

    /// A narrative that the owner never generated is not a pending item.
    #[test]
    fn status_is_clear_when_the_only_project_is_approved_and_no_narrative_exists() {
        let dir = tempdir().unwrap();
        let report_path = dir.path().join("report.json");
        let draft_path = dir.path().join("draft.json");
        let overrides_path = dir.path().join("overrides.toml");

        let draft = Draft {
            schema_version: 1,
            enriched_at: chrono::Utc::now(),
            model: "m".into(),
            prompt_version: "1".into(),
            projects: vec![project("repo/a", "Text one")],
            // No narrative text: M2 never wrote one and the owner never ran
            // `review narrative`.
            recent_activity: crate::model::RecentActivity {
                summary: String::new(),
                claims: vec![],
                failure: None,
            },
        };
        std::fs::write(&draft_path, serde_json::to_string(&draft).unwrap()).unwrap();

        let report = ReviewReport {
            schema_version: 1,
            generated_at: chrono::Utc::now(),
            project_reports: vec![ProjectReport {
                repo_id: "repo/a".to_string(),
                name: "repo/a".to_string(),
                checks: vec![],
                ai_result: None,
                text_hash: String::new(),
                review_model: String::new(),
                prompt_version: "1".into(),
                timestamp: chrono::Utc::now(),
            }],
        };
        std::fs::write(&report_path, serde_json::to_string(&report).unwrap()).unwrap();

        // Approve the published text and say nothing about the narrative.
        let overrides = apply_approve(Overrides::default(), "repo/a", "Text one");
        save_overrides(&overrides, &overrides_path).unwrap();

        assert!(
            !narrative_exists(&overrides, &draft),
            "no narrative text and no [narrative] keys: nothing exists to review"
        );
        assert_eq!(
            run_status_table(&report_path, &draft_path, &overrides_path).unwrap(),
            StatusOutcome::Clear,
            "a missing narrative must not force exit 3"
        );
    }

    /// A narrative that does exist (draft text, no decision yet) is pending.
    #[test]
    fn status_is_pending_when_an_unreviewed_narrative_exists() {
        let dir = tempdir().unwrap();
        let report_path = dir.path().join("report.json");
        let draft_path = dir.path().join("draft.json");
        let overrides_path = dir.path().join("overrides.toml");

        let draft = Draft {
            schema_version: 1,
            enriched_at: chrono::Utc::now(),
            model: "m".into(),
            prompt_version: "1".into(),
            projects: vec![project("repo/a", "Text one")],
            recent_activity: crate::model::RecentActivity {
                summary: "Worked on Text one.".to_string(),
                claims: vec![],
                failure: None,
            },
        };
        std::fs::write(&draft_path, serde_json::to_string(&draft).unwrap()).unwrap();
        let report = ReviewReport {
            schema_version: 1,
            generated_at: chrono::Utc::now(),
            project_reports: vec![ProjectReport {
                repo_id: "repo/a".to_string(),
                name: "repo/a".to_string(),
                checks: vec![],
                ai_result: None,
                text_hash: String::new(),
                review_model: String::new(),
                prompt_version: "1".into(),
                timestamp: chrono::Utc::now(),
            }],
        };
        std::fs::write(&report_path, serde_json::to_string(&report).unwrap()).unwrap();
        save_overrides(&Overrides::default(), &overrides_path).unwrap();

        assert!(narrative_exists(&Overrides::default(), &draft));
        assert_eq!(
            run_status_table(&report_path, &draft_path, &overrides_path).unwrap(),
            StatusOutcome::PendingOrStale
        );
    }

    #[test]
    fn effective_decision_treats_hidden_as_never_stale() {
        let p = project("repo/a", "One");
        let overrides = apply_hide(Overrides::default(), "repo/a");
        assert!(!is_stale(overrides.projects.get("repo/a"), &p));
        assert_eq!(
            effective_decision(overrides.projects.get("repo/a"), &p),
            Decision::Hidden
        );
    }
}
