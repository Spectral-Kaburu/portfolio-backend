//! Review UI module - interactive review loop for M3.

use crate::config::ReviewConfig;
use crate::model::{Decision, ProjectReport, ReviewReport};
use crate::review_checks;
use anyhow::{Context, Result};
use dialoguer::{Confirm, Input, Select};
use std::path::Path;

/// Counter making temp edit-file names unique within one process.
static EDIT_SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Get edited overview text: `$EDITOR` if set and non-empty, else a line prompt.
///
/// Editors add a trailing newline they consider insignificant, so exactly one
/// is trimmed; the rest of the text is the owner's.
fn edit_overview(current: &str) -> Result<String> {
    let editor = std::env::var("EDITOR").unwrap_or_default();
    let editor = editor.trim();
    if editor.is_empty() {
        let new_overview: String = Input::new()
            .with_prompt("New overview")
            .default(current.to_string())
            .interact_text()?;
        return Ok(new_overview);
    }

    let seq = EDIT_SEQ.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let path = std::env::temp_dir().join(format!("pe-edit-{}-{}", std::process::id(), seq));
    std::fs::write(&path, current)
        .with_context(|| format!("Failed to write editor buffer {}", path.display()))?;

    let status = std::process::Command::new(editor)
        .arg(&path)
        .status()
        .with_context(|| format!("Failed to run editor '{}'", editor))?;
    if !status.success() {
        let code = status.code().unwrap_or(-1);
        let _ = std::fs::remove_file(&path);
        anyhow::bail!("Editor '{}' exited with status {}", editor, code);
    }

    let read = std::fs::read_to_string(&path)
        .with_context(|| format!("Failed to read editor buffer {}", path.display()));
    let _ = std::fs::remove_file(&path);
    let mut edited = read?;
    if edited.ends_with('\n') {
        edited.pop();
    }
    Ok(edited)
}

/// The text the owner is reviewing: the owner override if it is set and
/// non-empty, otherwise the draft overview.
///
/// An empty override counts as absent, so a cleared one falls back rather than
/// approving a blank page.
fn published_text_of<'a>(
    overrides: &'a crate::model::Overrides,
    project: &'a crate::model::ProjectOverview,
) -> &'a str {
    overrides
        .projects
        .get(&project.repo_id)
        .and_then(|o| o.overview.as_deref())
        .filter(|s| !s.is_empty())
        .unwrap_or(&project.overview)
}

/// Error-level checks for a candidate text.
///
/// The lint runs on the text the owner is actually approving (draft, suggestion
/// or edited), and the draft-wide checks (evidence, dangling related names,
/// length) run on the project as it stands, since those describe the entry
/// rather than this one string. Anything lint-free still can block on a
/// `too_long` or `related_dangling` problem attached to the project.
fn error_checks_on_text(
    text: &str,
    project: &crate::model::ProjectOverview,
    facts: &crate::facts::Facts,
    config: &ReviewConfig,
) -> Vec<crate::model::ReviewCheck> {
    let mut errors: Vec<crate::model::ReviewCheck> =
        review_checks::prose_lint_checks(text, "overview")
            .into_iter()
            .filter(|c| c.severity == crate::model::Severity::Error)
            .collect();
    if text.chars().count() > config.max_overview_chars {
        errors.push(crate::model::ReviewCheck {
            code: "too_long".to_string(),
            severity: crate::model::Severity::Error,
            message: format!(
                "Overview exceeds {} characters (actual: {})",
                config.max_overview_chars,
                text.chars().count()
            ),
        });
    }
    errors.extend(
        review_checks::check_project(project, Some(facts), config)
            .into_iter()
            .filter(|c| {
                c.severity == crate::model::Severity::Error
                    // The per-project checks that concern this text are the ones
                    // already covered above; repeating them would double-count.
                    && c.code != "too_long"
            }),
    );
    errors
}

/// The text shown before the one advisory confirmation, or `None` when there is
/// nothing to confirm.
///
/// Pure on purpose: the decision "is anything advisory present" is separated
/// from the terminal read so it can be tested without a PTY.
fn advisory_confirmation_needed(report: &ProjectReport) -> Option<String> {
    let warnings: Vec<&crate::model::ReviewCheck> = report
        .checks
        .iter()
        .filter(|c| c.severity == crate::model::Severity::Warning)
        .collect();
    let ai = report.ai_result.as_ref();
    let ai_needs = ai.map(|a| a.overall == "needs_attention").unwrap_or(false);

    if warnings.is_empty() && !ai_needs {
        return None;
    }

    let mut prompt = String::from("This text has non-blocking problems:");
    for check in &warnings {
        prompt.push_str(&format!("\n  [WARN] {}: {}", check.code, check.message));
    }
    if let Some(ai) = ai {
        if ai.overall == "needs_attention" {
            prompt.push_str("\n  [AI] reviewer overall: needs_attention");
        }
        if ai.suggestion_rejected {
            prompt.push_str("\n  [AI] a suggested overview was rejected by the checks");
        }
    }
    Some(prompt)
}

/// Warnings and AI flags are advisory, and the spec asks for exactly one
/// confirmation before they are waved through.
///
/// Returns `true` when there is nothing to confirm, so a clean project is
/// approved without a needless prompt.
fn confirm_advisory_flags(report: &ProjectReport) -> Result<bool> {
    let Some(prompt) = advisory_confirmation_needed(report) else {
        return Ok(true);
    };
    println!("{}", prompt);

    Confirm::new()
        .with_prompt("Approve anyway?")
        .default(false)
        .interact()
        .context("Failed to read the confirmation prompt")
}

/// The narrative row's decision label and stale marker.
///
/// `n/a` when there is no narrative at all: an owner who never made one is not
/// behind on one.
fn narrative_row_label(
    overrides: &crate::model::Overrides,
    draft: &crate::model::Draft,
) -> (String, bool) {
    if !crate::decisions::narrative_exists(overrides, draft) {
        return ("n/a".to_string(), false);
    }
    let approved_set_hash = crate::decisions::approved_set_hash_for_draft(overrides, draft);
    let decision = crate::decisions::narrative_effective_decision(
        &overrides.narrative,
        &draft.recent_activity.summary,
        &approved_set_hash,
    );
    (
        format!("{:?}", decision),
        matches!(decision, Decision::Stale),
    )
}

/// Featured / Built toggles the spec offers right after approving.
fn ask_toggles(overrides: &mut crate::model::Overrides, repo_id: &str) -> Result<()> {
    if Confirm::new()
        .with_prompt("Featured?")
        .default(false)
        .interact()
        .context("Failed to read the Featured prompt")?
    {
        *overrides = crate::decisions::apply_featured_toggle(overrides.clone(), repo_id, true);
    }

    if Confirm::new()
        .with_prompt("Built?")
        .default(false)
        .interact()
        .context("Failed to read the Built prompt")?
    {
        *overrides = crate::decisions::apply_built_toggle(overrides.clone(), repo_id, true);
    }

    Ok(())
}

/// Run the interactive review loop, writing decisions to the default
/// `overrides.toml`.
///
/// Compatibility entry point for the CLI wiring as it stands; callers that
/// steer where decisions land use [`run_interactive_loop_with_path`].
pub fn run_interactive_loop(
    report: &ReviewReport,
    draft: &crate::model::Draft,
    overrides: &mut crate::model::Overrides,
    facts: &crate::facts::Facts,
    config: &ReviewConfig,
) -> Result<()> {
    run_interactive_loop_with_path(
        report,
        draft,
        overrides,
        facts,
        config,
        Path::new("overrides.toml"),
    )
}

/// The actions the interactive loop offers (M3: "Clickable actions: Approve,
/// Approve with suggestion, Edit, Hide, Skip, Quit").
///
/// RUST NOTE: the menu is a list of these values rather than integers, so the
/// terminal layer paints the labels and the handler matches on meaning. An
/// off-by-one in a numeric prompt can silently approve a project the owner
/// asked to hide; matching on a variant cannot.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProjectAction {
    Approve,
    ApproveWithSuggestion,
    Edit,
    Hide,
    Skip,
    Quit,
}

impl ProjectAction {
    /// The label the owner sees in the clickable menu.
    pub fn label(self) -> &'static str {
        match self {
            ProjectAction::Approve => "Approve",
            ProjectAction::ApproveWithSuggestion => "Approve with suggestion",
            ProjectAction::Edit => "Edit overview",
            ProjectAction::Hide => "Hide",
            ProjectAction::Skip => "Skip",
            ProjectAction::Quit => "Quit",
        }
    }
}

/// The narrative loop's actions, in menu order (M3: "let the owner approve,
/// edit or reject it").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NarrativeMenuAction {
    Approve,
    ApproveWithSuggestion,
    Edit,
    Reject,
    Quit,
}

impl NarrativeMenuAction {
    /// The label the owner sees in the clickable menu.
    pub fn label(self) -> &'static str {
        match self {
            NarrativeMenuAction::Approve => "Approve",
            NarrativeMenuAction::ApproveWithSuggestion => "Approve with suggestion",
            NarrativeMenuAction::Edit => "Edit narrative",
            NarrativeMenuAction::Reject => "Reject (hide the narrative)",
            NarrativeMenuAction::Quit => "Quit",
        }
    }
}

/// The narrative actions offered, omitting the approval entries while errors
/// block them.
pub fn narrative_action_menu(has_suggestion: bool, blocked: bool) -> Vec<NarrativeMenuAction> {
    let mut actions = Vec::new();
    if !blocked {
        actions.push(NarrativeMenuAction::Approve);
        if has_suggestion {
            actions.push(NarrativeMenuAction::ApproveWithSuggestion);
        }
    }
    actions.push(NarrativeMenuAction::Edit);
    actions.push(NarrativeMenuAction::Reject);
    actions.push(NarrativeMenuAction::Quit);
    actions
}

/// The actions offered for this project, in menu order.
///
/// Pure, so the mapping from report state to menu content is testable without a
/// terminal:
/// - `approve_with_suggestion` needs an accepted suggestion to exist;
/// - both approval actions are *omitted*, not greyed out, when the report has
///   error-level checks, because errors block approval and cannot be
///   overridden, so offering them would only invite a refusal;
/// - Edit, Hide, Skip and Quit are always available (though never editing the
///   checks away silently: the edit is re-checked before it is saved).
pub fn action_menu(has_suggestion: bool, has_blocking_errors: bool) -> Vec<ProjectAction> {
    let mut actions = Vec::new();
    if !has_blocking_errors {
        actions.push(ProjectAction::Approve);
        if has_suggestion {
            actions.push(ProjectAction::ApproveWithSuggestion);
        }
    }
    actions.push(ProjectAction::Edit);
    actions.push(ProjectAction::Hide);
    actions.push(ProjectAction::Skip);
    actions.push(ProjectAction::Quit);
    actions
}

/// Run the interactive review loop.
///
/// The overrides path is passed in rather than hardcoded so the loop is testable
/// against a temp file and `--overrides` on the CLI actually decides where
/// decisions land.
pub fn run_interactive_loop_with_path(
    report: &ReviewReport,
    draft: &crate::model::Draft,
    overrides: &mut crate::model::Overrides,
    facts: &crate::facts::Facts,
    config: &ReviewConfig,
    overrides_path: &Path,
) -> Result<()> {
    println!("=== Interactive Review ===");
    println!(
        "Review report has {} projects",
        report.project_reports.len()
    );

    // Filter projects that need review (pending or stale, errors first)
    let mut projects_to_review: Vec<&ProjectReport> = report
        .project_reports
        .iter()
        .filter(|pr| {
            let project = draft.projects.iter().find(|p| p.repo_id == pr.repo_id);
            let override_opt = overrides.projects.get(&pr.repo_id);
            let decision = project
                .map(|p| crate::decisions::effective_decision(override_opt, p))
                .unwrap_or(Decision::Hidden);
            matches!(decision, Decision::Pending | Decision::Stale)
        })
        .collect();

    // Sort: errors first, then by name
    projects_to_review.sort_by(|a, b| {
        let a_errors = a
            .checks
            .iter()
            .filter(|c| c.severity == crate::model::Severity::Error)
            .count();
        let b_errors = b
            .checks
            .iter()
            .filter(|c| c.severity == crate::model::Severity::Error)
            .count();
        b_errors.cmp(&a_errors).then_with(|| {
            let a_project = draft.projects.iter().find(|p| p.repo_id == a.repo_id);
            let b_project = draft.projects.iter().find(|p| p.repo_id == b.repo_id);
            a_project
                .map(|p| p.name.as_str())
                .unwrap_or("")
                .cmp(b_project.map(|p| p.name.as_str()).unwrap_or(""))
        })
    });

    for project_report in projects_to_review {
        let project = draft
            .projects
            .iter()
            .find(|p| p.repo_id == project_report.repo_id)
            .or_else(|| {
                eprintln!(
                    "Warning: project {} not found in draft, skipping",
                    project_report.repo_id
                );
                None
            });
        let project = match project {
            Some(p) => p,
            None => continue,
        };

        println!("\n--- Project: {} ({}) ---", project.name, project.repo_id);
        println!("Overview: {}", project.overview);
        println!("Status: {:?}", project.status);
        println!("Claims: {}", project.claims.len());

        // Show code checks
        for check in &project_report.checks {
            let severity_str = match check.severity {
                crate::model::Severity::Error => "ERROR",
                crate::model::Severity::Warning => "WARN",
            };
            println!("  [{}] {}: {}", severity_str, check.code, check.message);
        }

        // Show AI result if present
        if let Some(ai_result) = &project_report.ai_result {
            println!("AI Review: {}", ai_result.overall);
            for claim in &ai_result.claims {
                println!(
                    "  Claim {}: {:?} - {}",
                    claim.index, claim.verdict, claim.reason
                );
            }
            for jargon in &ai_result.jargon {
                println!("  Jargon: '{}' -> '{}'", jargon.phrase, jargon.plain);
            }
            for private in &ai_result.private {
                println!("  Private: '{}' ({})", private.phrase, private.why);
            }
            if let Some(suggestion) = &ai_result.suggested_overview {
                println!("  Suggestion: {}", suggestion);
            }
        }

        // Error-level checks block approval until the text is edited; they are
        // never overridable (spec: "Errors block approval until the text is
        // edited. No error is overridable.").
        let has_blocking_errors = project_report
            .checks
            .iter()
            .any(|c| c.severity == crate::model::Severity::Error);

        // Clickable actions (M3): a `Select` menu rather than a numbered prompt, so a
        // mistyped number cannot approve or hide the wrong project.
        let has_suggestion = project_report
            .ai_result
            .as_ref()
            .and_then(|r| r.suggested_overview.clone())
            .is_some();
        let menu = action_menu(has_suggestion, has_blocking_errors);
        if has_blocking_errors {
            println!(
                "\n(approval blocked: {} error-level check(s) - use Edit, or Hide/Skip)",
                project_report
                    .checks
                    .iter()
                    .filter(|c| c.severity == crate::model::Severity::Error)
                    .count()
            );
        }

        loop {
            let labels: Vec<&str> = menu.iter().map(|a| a.label()).collect();
            let choice = Select::new()
                .with_prompt("Choose an action")
                .items(&labels)
                .default(0)
                .interact()
                .context("Failed to read the action choice")?;
            let action = menu[choice];

            match action {
                ProjectAction::Approve => {
                    // Errors block approval until the text is edited. Re-check
                    // against the live published text, not the report snapshot:
                    // an edit saved earlier in this session may have cleared it.
                    let published_text = published_text_of(overrides, project);
                    let errors = error_checks_on_text(published_text, project, facts, config);
                    if !errors.is_empty() {
                        println!("Refused: this overview still has error-level checks:");
                        for check in &errors {
                            println!("  [ERROR] {}: {}", check.code, check.message);
                        }
                        println!("Edit the text first; errors cannot be overridden.");
                        continue;
                    }
                    // Warnings and AI flags are advisory, and the spec asks for
                    // exactly one confirmation before they are waved through.
                    if !confirm_advisory_flags(project_report)? {
                        println!("Not approved.");
                        continue;
                    }

                    *overrides = crate::decisions::apply_approve(
                        overrides.clone(),
                        &project.repo_id,
                        published_text,
                    );
                    println!("Approved!");
                    ask_toggles(overrides, &project.repo_id)?;
                    break;
                }
                ProjectAction::ApproveWithSuggestion => {
                    // Get suggestion if available
                    let suggestion_opt = project_report
                        .ai_result
                        .as_ref()
                        .and_then(|r| r.suggested_overview.as_ref());

                    if let Some(suggestion) = suggestion_opt {
                        // The gate checks the *suggested* text, not the draft
                        // one: a clean project overview does not make a
                        // hash-carrying suggestion publishable.
                        let errors = error_checks_on_text(suggestion, project, facts, config);
                        if !errors.is_empty() {
                            println!("Refused: this suggestion has error-level checks:");
                            for check in &errors {
                                println!("  [ERROR] {}: {}", check.code, check.message);
                            }
                            println!("Edit the text first; errors cannot be overridden.");
                            continue;
                        }
                        if !confirm_advisory_flags(project_report)? {
                            println!("Not approved with suggestion.");
                            continue;
                        }

                        *overrides = crate::decisions::apply_approve_with_suggestion(
                            overrides.clone(),
                            &project.repo_id,
                            suggestion,
                            suggestion,
                        )?;
                        println!("Approved with suggestion!");
                        ask_toggles(overrides, &project.repo_id)?;
                        break;
                    }
                    println!("No suggestion available");
                }
                ProjectAction::Edit => {
                    // Edit overview
                    let current = published_text_of(overrides, project).to_string();

                    let new_overview = edit_overview(&current)?;

                    // Re-run the code checks on the new text; `apply_edit`
                    // refuses to store text with error-level checks.
                    let errors = error_checks_on_text(&new_overview, project, facts, config);
                    if !errors.is_empty() {
                        println!("Edit rejected: the new text has error-level checks:");
                        for check in &errors {
                            println!("  [ERROR] {}: {}", check.code, check.message);
                        }
                        continue;
                    }

                    match crate::decisions::apply_edit(
                        overrides.clone(),
                        &project.repo_id,
                        &new_overview,
                        |_| Vec::new(),
                    ) {
                        Ok(new_overrides) => {
                            *overrides = new_overrides;
                            println!("Overview updated!");
                            ask_toggles(overrides, &project.repo_id)?;
                            break;
                        }
                        Err(e) => {
                            println!("Edit rejected: {}", e);
                        }
                    }
                }
                ProjectAction::Hide => {
                    *overrides = crate::decisions::apply_hide(overrides.clone(), &project.repo_id);
                    println!("Hidden!");
                    break;
                }
                ProjectAction::Skip => {
                    // Skip - no change
                    println!("Skipped");
                    break;
                }
                ProjectAction::Quit => {
                    println!("Quitting...");
                    return Ok(());
                }
            }
        }

        // Save after each action, so quitting mid-loop loses nothing.
        crate::decisions::save_overrides(overrides, overrides_path)?;
    }

    println!("\nReview complete!");
    Ok(())
}

/// The narrative review loop: approve, edit or reject the generated text.
///
/// Thin by design: it shows the text, offers the choice and saves immediately,
/// so quitting mid-loop loses nothing. Returns `None` when the owner quits, in
/// which case the caller must not touch the stored decision.
pub fn run_narrative_loop(
    current: &crate::model::NarrativeDecision,
    published_text: &str,
    suggestion: Option<&str>,
    approved_set_hash: &str,
    checks: &[crate::model::ReviewCheck],
    config: &ReviewConfig,
) -> Result<Option<crate::model::NarrativeDecision>> {
    println!("\n=== Narrative review ===");
    println!("Narrative: {}", published_text);
    if !checks.is_empty() {
        let error_count = checks
            .iter()
            .filter(|c| c.severity == crate::model::Severity::Error)
            .count();
        for check in checks {
            let severity = match check.severity {
                crate::model::Severity::Error => "ERROR",
                crate::model::Severity::Warning => "WARN",
            };
            println!("  [{}] {}: {}", severity, check.code, check.message);
        }
        if error_count > 0 {
            println!(
                " (approval blocked: {} error-level check(s) - use Edit, Reject or Quit)",
                error_count
            );
        }
    }

    let blocked = checks
        .iter()
        .any(|c| c.severity == crate::model::Severity::Error);

    // Clickable actions for the narrative, same reasoning as the project loop:
    // a menu of variants, not a numbered prompt, and no approval entry at all
    // while errors block it.
    let menu = narrative_action_menu(suggestion.is_some(), blocked);
    if let Some(s) = suggestion {
        println!("Suggestion: {}", s);
    }

    loop {
        let labels: Vec<&str> = menu.iter().map(|a| a.label()).collect();
        let choice = Select::new()
            .with_prompt("Choose an action")
            .items(&labels)
            .default(0)
            .interact()
            .context("Failed to read the action choice")?;
        let action = menu[choice];

        match action {
            NarrativeMenuAction::Approve => {
                if blocked {
                    println!("Refused: this narrative still has error-level checks.");
                    println!("Edit the text first; errors cannot be overridden.");
                    continue;
                }
                let decision = crate::narrative::apply_narrative_action(
                    current.clone(),
                    crate::narrative::NarrativeAction::Approve,
                    published_text,
                    approved_set_hash,
                    checks,
                )?;
                println!("Narrative approved!");
                return Ok(Some(decision));
            }
            NarrativeMenuAction::ApproveWithSuggestion => {
                let Some(suggestion_text) = suggestion else {
                    println!("No suggestion available");
                    continue;
                };
                if blocked {
                    println!("Refused: this narrative still has error-level checks.");
                    println!("Edit the text first; errors cannot be overridden.");
                    continue;
                }
                // The suggestion is checked before it can be approved.
                let suggestion_checks =
                    crate::narrative::check_narrative_text(suggestion_text, config);
                if crate::narrative::has_blocking_errors(&suggestion_checks) {
                    println!("Refused: this suggestion has error-level checks:");
                    for check in &suggestion_checks {
                        println!("  [ERROR] {}: {}", check.code, check.message);
                    }
                    continue;
                }
                let decision = crate::narrative::apply_narrative_action(
                    current.clone(),
                    crate::narrative::NarrativeAction::Edit,
                    suggestion_text,
                    approved_set_hash,
                    &suggestion_checks,
                )?;
                println!("Narrative approved with suggestion!");
                return Ok(Some(decision));
            }
            NarrativeMenuAction::Edit => {
                let edited = edit_overview(published_text)?;
                let edited_checks = crate::narrative::check_narrative_text(&edited, config);
                if crate::narrative::has_blocking_errors(&edited_checks) {
                    println!("Edit rejected: the new text has error-level checks:");
                    for check in &edited_checks {
                        println!("  [ERROR] {}: {}", check.code, check.message);
                    }
                    continue;
                }
                let decision = crate::narrative::apply_narrative_action(
                    current.clone(),
                    crate::narrative::NarrativeAction::Edit,
                    &edited,
                    approved_set_hash,
                    &edited_checks,
                )?;
                println!("Narrative updated!");
                return Ok(Some(decision));
            }
            NarrativeMenuAction::Reject => {
                let decision = crate::narrative::apply_narrative_action(
                    current.clone(),
                    crate::narrative::NarrativeAction::Reject,
                    published_text,
                    approved_set_hash,
                    checks,
                )?;
                println!("Narrative rejected.");
                return Ok(Some(decision));
            }
            NarrativeMenuAction::Quit => {
                println!("Quitting without a narrative decision.");
                return Ok(None);
            }
        }
    }
}

/// Print status table.
pub fn print_status_table(
    report: &ReviewReport,
    draft: &crate::model::Draft,
    overrides: &crate::model::Overrides,
) -> Result<()> {
    use tabled::{Table, Tabled};

    #[derive(Tabled)]
    struct StatusRow {
        project: String,
        decision: String,
        errors: usize,
        warnings: usize,
        stale: bool,
    }

    let mut rows = Vec::new();

    for project_report in &report.project_reports {
        let project = draft
            .projects
            .iter()
            .find(|p| p.repo_id == project_report.repo_id);
        let project_name = project.map(|p| p.name.as_str()).unwrap_or("unknown");
        let override_opt = overrides.projects.get(&project_report.repo_id);
        let decision = if let Some(project) = project {
            crate::decisions::effective_decision(override_opt, project)
        } else {
            Decision::Pending
        };

        let errors = project_report
            .checks
            .iter()
            .filter(|c| c.severity == crate::model::Severity::Error)
            .count();
        let warnings = project_report
            .checks
            .iter()
            .filter(|c| c.severity == crate::model::Severity::Warning)
            .count();
        let stale = matches!(decision, Decision::Stale);

        rows.push(StatusRow {
            project: project_name.to_string(),
            decision: format!("{:?}", decision),
            errors,
            warnings,
            stale,
        });
    }

    // Add narrative row. The approved-set hash decides whether the approved set
    // has drifted since the narrative was approved, and a narrative that does
    // not exist reads `n/a` rather than demanding a review of nothing.
    let (narrative_label, narrative_stale) = narrative_row_label(overrides, draft);

    rows.push(StatusRow {
        project: "NARRATIVE".to_string(),
        decision: narrative_label,
        errors: 0,
        warnings: 0,
        stale: narrative_stale,
    });

    let table = Table::new(rows);
    println!("{}", table);

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ProjectStatus, ReviewCheck, Severity};

    fn check(code: &str, severity: Severity) -> ReviewCheck {
        ReviewCheck {
            code: code.to_string(),
            severity,
            message: code.to_string(),
        }
    }

    /// The interactive loop's gate: error-level checks refuse approval.
    fn approval_blocked(checks: &[ReviewCheck]) -> bool {
        checks.iter().any(|c| c.severity == Severity::Error)
    }

    #[test]
    fn errors_block_approval_warnings_do_not() {
        assert!(!approval_blocked(&[check("jargon", Severity::Warning)]));
        assert!(!approval_blocked(&[]));
        assert!(approval_blocked(&[
            check("jargon", Severity::Warning),
            check("too_long", Severity::Error)
        ]));
    }

    #[test]
    fn edit_clears_gate_after_an_edit() {
        // The gate re-checks the live published text, so an edit saved earlier
        // in the session allows approval even though the report snapshot has
        // the original error.
        let report_checks = vec![check("deny_term", Severity::Error)];
        assert!(approval_blocked(&report_checks));

        let edited = crate::review_checks::prose_lint_checks("A clean sentence.", "overview");
        let edited_errors: Vec<_> = edited
            .into_iter()
            .filter(|c| c.severity == Severity::Error)
            .collect();
        assert!(
            edited_errors.is_empty(),
            "clean text must pass the lint: {edited_errors:?}"
        );
    }

    #[test]
    fn status_table_renders_for_report_and_overrides() {
        let report = ReviewReport {
            schema_version: 1,
            generated_at: chrono::Utc::now(),
            project_reports: vec![ProjectReport {
                repo_id: "repo/a".to_string(),
                name: "Repo A".to_string(),
                checks: vec![check("jargon", Severity::Warning)],
                ai_result: None,
                text_hash: String::new(),
                review_model: String::new(),
                prompt_version: "1".into(),
                timestamp: chrono::Utc::now(),
            }],
        };
        let draft = crate::model::Draft {
            schema_version: 1,
            enriched_at: chrono::Utc::now(),
            model: "m".into(),
            prompt_version: "1".into(),
            projects: vec![crate::model::ProjectOverview {
                repo_id: "repo/a".to_string(),
                name: "Repo A".to_string(),
                status: ProjectStatus::Active,
                overview: "A clean sentence.".to_string(),
                claims: vec![],
                related: vec![],
                claims_dropped: 0,
                failure: None,
            }],
            recent_activity: crate::model::RecentActivity {
                summary: "A narrative.".to_string(),
                claims: vec![],
                failure: None,
            },
        };
        let overrides = crate::model::Overrides::default();

        print_status_table(&report, &draft, &overrides).unwrap();
    }

    /// A project whose published text is clean passes the gate, so the loop
    /// does not ask the owner a pointless question.
    #[test]
    fn advisory_confirmation_not_needed_when_clean() {
        let report = ProjectReport {
            repo_id: "repo/a".to_string(),
            name: "Repo A".to_string(),
            checks: vec![],
            ai_result: None,
            text_hash: String::new(),
            review_model: String::new(),
            prompt_version: "1".into(),
            timestamp: chrono::Utc::now(),
        };
        assert!(advisory_confirmation_needed(&report).is_none());
    }

    /// Warnings and AI flags alone leave the approval advisory, one
    /// confirmation each.
    #[test]
    fn advisory_confirmation_asked_for_warnings_and_ai_flags() {
        let mut report = ProjectReport {
            repo_id: "repo/a".to_string(),
            name: "Repo A".to_string(),
            checks: vec![check("jargon", Severity::Warning)],
            ai_result: None,
            text_hash: String::new(),
            review_model: String::new(),
            prompt_version: "1".into(),
            timestamp: chrono::Utc::now(),
        };
        let prompt = advisory_confirmation_needed(&report).expect("warning asks");
        assert!(
            prompt.contains("jargon"),
            "the prompt names the flag: {}",
            prompt
        );

        // An AI `overall: needs_attention` is advisory too.
        report.checks.clear();
        report.ai_result = Some(crate::model::AiReviewResult {
            claims: vec![],
            jargon: vec![],
            private: vec![crate::model::PrivateFlag {
                phrase: "Acme".into(),
                why: "employer".into(),
            }],
            suggested_overview: None,
            overall: "needs_attention".to_string(),
            failed: false,
            failure_reason: None,
            suggestion_rejected: false,
        });
        let prompt = advisory_confirmation_needed(&report).expect("AI flag asks");
        assert!(prompt.contains("needs_attention"), "prompt: {}", prompt);
    }

    /// The published text is the owner override when it is set and non-empty,
    /// and the draft text otherwise.
    #[test]
    fn published_text_uses_override_then_draft() {
        let project = crate::model::ProjectOverview {
            repo_id: "repo/a".to_string(),
            name: "Repo A".to_string(),
            status: ProjectStatus::Active,
            overview: "Draft text".to_string(),
            claims: vec![],
            related: vec![],
            claims_dropped: 0,
            failure: None,
        };
        let mut overrides = crate::model::Overrides::default();
        assert_eq!(published_text_of(&overrides, &project), "Draft text");

        overrides.projects.insert(
            "repo/a".to_string(),
            crate::model::ProjectDecision {
                ai: true,
                decision: Decision::Approved,
                approved_hash: None,
                overview: Some("Owner text".to_string()),
                featured: None,
                status: None,
                order: None,
            },
        );
        assert_eq!(published_text_of(&overrides, &project), "Owner text");

        // An empty override falls back rather than approving a blank page.
        overrides.projects.get_mut("repo/a").unwrap().overview = Some(String::new());
        assert_eq!(published_text_of(&overrides, &project), "Draft text");
    }

    /// The status table's narrative row: `n/a` with no narrative, the decision
    /// when one exists.
    #[test]
    fn narrative_row_distinguishes_missing_from_pending() {
        let draft = crate::model::Draft::default();

        let none = crate::model::Overrides::default();
        let label = narrative_row_label(&none, &draft);
        assert_eq!(label, ("n/a".to_string(), false));

        // Draft narrative text exists but nothing decided: pending.
        let mut with_text = crate::model::Draft::default();
        with_text.recent_activity.summary = "Worked on things.".into();
        let label = narrative_row_label(&none, &with_text);
        assert_eq!(label.0, "Pending");
        assert!(!label.1);

        // Approved but the approved set moved on: stale.
        let mut decided = crate::model::Overrides::default();
        decided.narrative.decision = Decision::Approved;
        decided.narrative.approved_hash = Some(crate::export::compute_text_hash("old"));
        decided.narrative.approved_set_hash = Some("not-the-current-hash".into());
        let label = narrative_row_label(&decided, &with_text);
        assert_eq!(label.0, "Stale");
        assert!(label.1, "the stale marker is set");

        // Approved with matching hashes: approved, no stale marker.
        decided.narrative.approved_hash = Some(crate::export::compute_text_hash(
            &with_text.recent_activity.summary,
        ));
        decided.narrative.approved_set_hash = Some(crate::decisions::approved_set_hash_for_draft(
            &decided, &with_text,
        ));
        let label = narrative_row_label(&decided, &with_text);
        assert_eq!(label, ("Approved".to_string(), false));
    }

    /// A clean project with a suggestion offers both approvals.
    #[test]
    fn clean_project_menu_offers_all_actions() {
        let menu = action_menu(true, false);
        assert_eq!(
            menu,
            vec![
                ProjectAction::Approve,
                ProjectAction::ApproveWithSuggestion,
                ProjectAction::Edit,
                ProjectAction::Hide,
                ProjectAction::Skip,
                ProjectAction::Quit,
            ]
        );
    }

    /// With no suggestion there is nothing to approve with, so the entry is
    /// absent rather than offered and then refused.
    #[test]
    fn menu_without_suggestion_omits_that_entry() {
        let menu = action_menu(false, false);
        assert!(!menu.contains(&ProjectAction::ApproveWithSuggestion));
        assert!(menu.contains(&ProjectAction::Approve));
    }

    /// Errors block approval, and the spec says no error is overridable, so the
    /// approval entries are absent from the menu entirely.
    #[test]
    fn blocking_errors_remove_both_approval_entries() {
        let with_suggestion = action_menu(true, true);
        let without = action_menu(false, true);
        assert_eq!(
            with_suggestion, without,
            "suggestion is irrelevant when blocked"
        );
        for menu in [&with_suggestion, &without] {
            assert!(!menu.contains(&ProjectAction::Approve));
            assert!(!menu.contains(&ProjectAction::ApproveWithSuggestion));
            // The always-available actions stay so the owner is never trapped.
            assert_eq!(menu[0], ProjectAction::Edit);
            assert!(menu.contains(&ProjectAction::Hide));
            assert!(menu.contains(&ProjectAction::Skip));
            assert_eq!(menu[menu.len() - 1], ProjectAction::Quit);
        }
    }

    /// Labels are what the owner reads: each is non-empty and unique so a menu
    /// can never show two identical rows.
    #[test]
    fn project_action_labels_are_unique_and_non_empty() {
        let mut seen = std::collections::HashSet::new();
        for action in action_menu(true, false) {
            let label = action.label();
            assert!(!label.is_empty());
            assert!(seen.insert(label), "duplicate label: {}", label);
        }
    }

    /// The narrative menu follows the same rules.
    #[test]
    fn narrative_menu_matches_blocking_rules() {
        assert_eq!(
            narrative_action_menu(true, false),
            vec![
                NarrativeMenuAction::Approve,
                NarrativeMenuAction::ApproveWithSuggestion,
                NarrativeMenuAction::Edit,
                NarrativeMenuAction::Reject,
                NarrativeMenuAction::Quit,
            ]
        );
        let blocked = narrative_action_menu(true, true);
        assert!(!blocked.contains(&NarrativeMenuAction::Approve));
        assert!(!blocked.contains(&NarrativeMenuAction::ApproveWithSuggestion));
        assert!(blocked.contains(&NarrativeMenuAction::Reject));
        assert_eq!(blocked[blocked.len() - 1], NarrativeMenuAction::Quit);
    }

    /// Every menu entry has a label, so a `Select` can never render a blank row.
    #[test]
    fn narrative_action_labels_are_non_empty() {
        for action in narrative_action_menu(true, false) {
            assert!(!action.label().is_empty());
        }
    }
}
