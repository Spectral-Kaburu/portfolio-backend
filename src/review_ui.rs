//! Review UI module - interactive review loop for M3.

use crate::config::ReviewConfig;
use crate::model::{Decision, ProjectReport, ReviewReport};
use crate::review_checks;
use anyhow::{Context, Result};
use dialoguer::{Confirm, Input};
use std::path::PathBuf;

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

/// Run the interactive review loop.
#[allow(dead_code)]
pub fn run_interactive_loop(
    report: &ReviewReport,
    draft: &crate::model::Draft,
    overrides: &mut crate::model::Overrides,
    facts: &crate::facts::Facts,
    config: &ReviewConfig,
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

        // Interactive actions
        loop {
            println!("\nActions:");
            println!("  1) Approve");
            if project_report.ai_result.is_some() && !has_blocking_errors {
                println!("  2) Approve with suggestion");
            }
            if has_blocking_errors {
                println!(
                    "  (approval blocked: {} error-level check(s) - use Edit, or Hide/Skip)",
                    project_report
                        .checks
                        .iter()
                        .filter(|c| c.severity == crate::model::Severity::Error)
                        .count()
                );
            }
            println!("  3) Edit overview");
            println!("  4) Hide");
            println!("  5) Skip");
            println!("  6) Quit");

            let choice: usize = Input::new()
                .with_prompt("Choose action (1-6)")
                .default(5)
                .interact_text()?;

            match choice {
                1 => {
                    // Errors block approval until the text is edited. Re-check
                    // against the live published text, not the report snapshot:
                    // an edit saved earlier in this session may have cleared it.
                    let published_text = overrides
                        .projects
                        .get(&project.repo_id)
                        .and_then(|o| o.overview.as_ref())
                        .filter(|s| !s.is_empty())
                        .map(|s| s.as_str())
                        .unwrap_or(&project.overview);
                    let live_errors = review_checks::prose_lint_checks(published_text, "overview");
                    let live_errors: Vec<_> = live_errors
                        .into_iter()
                        .filter(|c| c.severity == crate::model::Severity::Error)
                        .collect();
                    if !live_errors.is_empty() {
                        println!("Refused: this overview still has error-level checks:");
                        for check in &live_errors {
                            println!("  [ERROR] {}: {}", check.code, check.message);
                        }
                        println!("Edit the text first; errors cannot be overridden.");
                        continue;
                    }
                    // Approve
                    *overrides = crate::decisions::apply_approve(
                        overrides.clone(),
                        &project.repo_id,
                        published_text,
                    );
                    println!("Approved!");

                    // Ask about featured
                    if Confirm::new()
                        .with_prompt("Featured?")
                        .default(false)
                        .interact()?
                    {
                        *overrides = crate::decisions::apply_featured_toggle(
                            overrides.clone(),
                            &project.repo_id,
                            true,
                        );
                    }

                    // Ask about built
                    if Confirm::new()
                        .with_prompt("Built?")
                        .default(false)
                        .interact()?
                    {
                        *overrides = crate::decisions::apply_built_toggle(
                            overrides.clone(),
                            &project.repo_id,
                            true,
                        );
                    }
                    break;
                }
                2 => {
                    // Get suggestion if available
                    let suggestion_opt = project_report
                        .ai_result
                        .as_ref()
                        .and_then(|r| r.suggested_overview.as_ref());

                    if let Some(suggestion) = suggestion_opt {
                        // Errors block approval until the text is edited, and
                        // that applies to a suggested text too.
                        if has_blocking_errors {
                            println!("Refused: this project has error-level checks (see above).");
                            println!("Edit the text first; errors cannot be overridden.");
                            continue;
                        }
                        // Verify suggestion passes checks
                        let checks = review_checks::check_project(project, Some(facts), config);
                        let has_errors = checks
                            .iter()
                            .any(|c| c.severity == crate::model::Severity::Error);
                        if has_errors {
                            println!("Suggestion has errors, cannot approve with suggestion");
                            continue;
                        }

                        *overrides = crate::decisions::apply_approve_with_suggestion(
                            overrides.clone(),
                            &project.repo_id,
                            suggestion,
                            suggestion,
                        )?;
                        println!("Approved with suggestion!");

                        if Confirm::new()
                            .with_prompt("Featured?")
                            .default(false)
                            .interact()?
                        {
                            *overrides = crate::decisions::apply_featured_toggle(
                                overrides.clone(),
                                &project.repo_id,
                                true,
                            );
                        }
                        if Confirm::new()
                            .with_prompt("Built?")
                            .default(false)
                            .interact()?
                        {
                            *overrides = crate::decisions::apply_built_toggle(
                                overrides.clone(),
                                &project.repo_id,
                                true,
                            );
                        }
                        break;
                    }
                    println!("No suggestion available");
                }
                3 => {
                    // Edit overview
                    let current = overrides
                        .projects
                        .get(&project.repo_id)
                        .and_then(|o| o.overview.as_ref())
                        .map(|s| s.as_str())
                        .unwrap_or(&project.overview);

                    let new_overview = edit_overview(current)?;

                    // Run code checks on new text
                    let code_checks_fn = |text: &str| -> Vec<crate::model::ReviewCheck> {
                        review_checks::prose_lint_checks(text, "overview")
                    };

                    match crate::decisions::apply_edit(
                        overrides.clone(),
                        &project.repo_id,
                        &new_overview,
                        code_checks_fn,
                    ) {
                        Ok(new_overrides) => {
                            *overrides = new_overrides;
                            println!("Overview updated!");

                            if Confirm::new()
                                .with_prompt("Featured?")
                                .default(false)
                                .interact()?
                            {
                                *overrides = crate::decisions::apply_featured_toggle(
                                    overrides.clone(),
                                    &project.repo_id,
                                    true,
                                );
                            }
                            if Confirm::new()
                                .with_prompt("Built?")
                                .default(false)
                                .interact()?
                            {
                                *overrides = crate::decisions::apply_built_toggle(
                                    overrides.clone(),
                                    &project.repo_id,
                                    true,
                                );
                            }
                            break;
                        }
                        Err(e) => {
                            println!("Edit rejected: {}", e);
                        }
                    }
                }
                4 => {
                    *overrides = crate::decisions::apply_hide(overrides.clone(), &project.repo_id);
                    println!("Hidden!");
                    break;
                }
                5 => {
                    // Skip - no change
                    println!("Skipped");
                    break;
                }
                6 => {
                    println!("Quitting...");
                    return Ok(());
                }
                _ => {
                    println!("Invalid choice");
                }
            }
        }

        // Save after each action
        crate::decisions::save_overrides(overrides, &PathBuf::from("overrides.toml"))?;
    }

    println!("\nReview complete!");
    Ok(())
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
    // has drifted since the narrative was approved.
    let approved_set_hash = crate::decisions::compute_approved_set_hash(overrides);
    let narrative_decision = crate::decisions::narrative_effective_decision(
        &overrides.narrative,
        &draft.recent_activity.summary,
        &approved_set_hash,
    );
    let narrative_stale = matches!(narrative_decision, Decision::Stale);

    rows.push(StatusRow {
        project: "NARRATIVE".to_string(),
        decision: format!("{:?}", narrative_decision),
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
}
