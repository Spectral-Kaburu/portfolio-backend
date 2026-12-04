//! Narrative module - generates and reviews the recent-activity narrative (M3).
//!
//! The M2 narrative was written from every opted-in project, so a project
//! hidden during review could leave a trace in it. This module regenerates the
//! narrative from the **published texts of approved active projects only**,
//! checks it, runs the reviewer on it and lets the owner approve, edit or
//! reject it.
//!
//! RUST NOTE: the noisy plumbing (HTTP client, cache, retries) stays in
//! `review_ai`; this module is the core that assembles inputs, drops
//! non-approved claims and decides staleness, so it is testable without a
//! terminal or a network.

use crate::config::ReviewConfig;
use crate::model::{
    Decision, Draft, NarrativeDecision, Overrides, ProjectOverview, RecentActivity,
    RecentActivityClaim, ReviewCheck, Severity,
};
use anyhow::{Context, Result};
use std::path::Path;

/// Review model prompt version, part of the narrative's cache key.
const NARRATIVE_PROMPT_VERSION: &str = "1.0";

/// A project whose published text feeds the narrative.
#[derive(Debug, Clone)]
pub struct NarrativeInput<'a> {
    pub repo_id: &'a str,
    pub name: &'a str,
    /// The published text: owner override if set and non-empty, else draft.
    pub overview: &'a str,
    /// Commits in the recent window, from `facts.json`.
    pub recent_commits: usize,
}

/// Select the approved, active projects whose published texts feed the
/// narrative, with their recent-window commit counts.
///
/// A project is included only when it is **effectively approved** (the owner
/// approved the text currently published) and its status is `active`. Hidden,
/// pending and stale projects never make it in, which is what keeps their names
/// out of the narrative.
///
/// Sorted by repo_id so the assembled input is deterministic regardless of
/// map iteration order.
pub fn select_narrative_inputs<'a>(
    draft: &'a Draft,
    overrides: &'a Overrides,
    facts: Option<&'a crate::facts::Facts>,
) -> Vec<NarrativeInput<'a>> {
    let mut inputs: Vec<NarrativeInput<'_>> = draft
        .projects
        .iter()
        .filter(|project| {
            let entry = overrides.projects.get(&project.repo_id);
            crate::decisions::effective_decision(entry, project) == Decision::Approved
                && project.status == crate::model::ProjectStatus::Active
        })
        .map(|project| NarrativeInput {
            repo_id: project.repo_id.as_str(),
            name: project.name.as_str(),
            overview: published_text(overrides, project),
            recent_commits: facts
                .and_then(|f| f.projects.iter().find(|p| p.repo_id == project.repo_id))
                .map(|p| p.recent_commits.len())
                .unwrap_or(0),
        })
        .collect();
    inputs.sort_by(|a, b| a.repo_id.cmp(b.repo_id));
    inputs
}

/// The published text: owner override if set and non-empty, else the draft.
///
/// An empty override counts as absent, matching export's published-text rule,
/// so a cleared override does not blank out the project.
pub fn published_text<'a>(overrides: &'a Overrides, project: &'a ProjectOverview) -> &'a str {
    overrides
        .projects
        .get(&project.repo_id)
        .and_then(|o| o.overview.as_deref())
        .filter(|s| !s.is_empty())
        .unwrap_or(&project.overview)
}

/// The request body for the narrative reviewer.
///
/// It contains only the approved active projects' published texts (as the
/// evidence) plus the code flags already found. A hidden project's overview
/// never reaches it, so no hidden name can leak.
pub fn build_narrative_reviewer_request(
    summary: &str,
    approved_overviews: &[String],
    code_flags: &[ReviewCheck],
    config: &ReviewConfig,
) -> crate::ai_client::ChatRequest {
    use crate::ai_client::ChatMessage;

    // RUST NOTE: every piece of user content is redacted before it is joined,
    // so a leak in any one overview never reaches the model.
    let mut parts = vec![
        "NARRATIVE:".to_string(),
        crate::redact::redact(summary).text,
        "".to_string(),
        "APPROVED PROJECT OVERVIEWS (evidence):".to_string(),
    ];
    for (i, overview) in approved_overviews.iter().enumerate() {
        parts.push(format!("{}: {}", i, crate::redact::redact(overview).text));
    }
    parts.push("".to_string());
    if !code_flags.is_empty() {
        parts.push("CODE_FLAGS:".to_string());
        for flag in code_flags {
            let message = crate::redact::redact(&flag.message);
            parts.push(format!(
                "- {} ({:?}) : {}",
                flag.code, flag.severity, message.text
            ));
        }
    }

    // The deny-term list is the owner's private words and is never sent to any
    // API, so it is not part of this prompt.
    let system = format!(
        r#"You are an editor writing a short recent-activity summary for a student developer's portfolio.
Using ONLY the approved project overviews provided as evidence, write one plain-language sentence set (max {max} chars) describing recent work.
Rules:
- Plain language only. No technical jargon.
- Only facts present in the given overviews. Do not name any project that is not in the evidence list.
- Reply with JSON only, no code fences, in this exact shape:
{{
  "summary": "string",
  "claims": [{{"text": "string", "projects": ["project name from the evidence list"]}}]
}}"#,
        max = config.max_overview_chars
    );

    let messages = vec![
        ChatMessage {
            role: "system".to_string(),
            content: system,
        },
        ChatMessage {
            role: "user".to_string(),
            content: parts.join("\n"),
        },
    ];

    crate::ai_client::ChatRequest {
        model: config.model.clone(),
        messages,
        temperature: 0.2,
        max_tokens: 1500,
    }
}

/// Generate the narrative from the selected inputs.
///
/// With no approved active project there is nothing to summarize, and the
/// caller is told so rather than being handed an invented sentence.
pub fn generate_narrative(inputs: &[NarrativeInput<'_>]) -> Result<RecentActivity> {
    if inputs.is_empty() {
        anyhow::bail!("No approved active projects to summarize");
    }

    // Deterministic, offline summary. The narrative prompt M2 used lives with
    // enrich; this regeneration exists because the approved set differs, and a
    // deterministic base text keeps the review and the export reproducible.
    // Each entry carries its recent-window commit count, because the number is
    // a fact the owner can see and check rather than something the text hides.
    let mut summary = format!("Recent work across {} projects", inputs.len());
    if inputs.iter().any(|i| i.recent_commits > 0) {
        summary.push_str(&format!(
            " ({} commits)",
            inputs.iter().map(|i| i.recent_commits).sum::<usize>()
        ));
    }
    summary.push_str(": ");
    for (i, input) in inputs.iter().enumerate() {
        if i > 0 {
            summary.push_str("; ");
        }
        summary.push_str(input.name);
        if input.recent_commits > 0 {
            summary.push_str(&format!(" ({} commits)", input.recent_commits));
        }
    }
    summary.push('.');

    let claims = inputs
        .iter()
        .map(|input| RecentActivityClaim {
            text: format!("Worked on {}", input.name),
            projects: vec![input.name.to_string()],
        })
        .collect();

    Ok(RecentActivity {
        summary,
        claims,
        failure: None,
    })
}

/// The names the narrative is allowed to mention.
pub fn approved_name_set(inputs: &[NarrativeInput<'_>]) -> Vec<String> {
    inputs.iter().map(|i| i.name.to_string()).collect()
}

/// Drop claims citing a name outside the approved set.
///
/// This is the privacy gate of the narrative path: a claim naming a project
/// that was hidden, is pending, or is stale must not survive into the text the
/// owner is shown or publishes. Returns the kept claims and how many were
/// dropped.
pub fn drop_non_approved_claims(
    claims: Vec<RecentActivityClaim>,
    approved_names: &[String],
) -> (Vec<RecentActivityClaim>, usize) {
    let mut kept = Vec::with_capacity(claims.len());
    let mut dropped = 0usize;
    for claim in claims {
        let all_approved = claim
            .projects
            .iter()
            .all(|name| approved_names.iter().any(|approved| approved == name));
        if all_approved {
            kept.push(claim);
        } else {
            dropped += 1;
        }
    }
    (kept, dropped)
}

/// The code checks that apply to the narrative text.
///
/// Lint, jargon and deny terms (no evidence or uncovered-content checks: the
/// narrative is prose over the approved overviews, not a set of claims), plus
/// the length limit.
pub fn check_narrative_text(text: &str, config: &ReviewConfig) -> Vec<ReviewCheck> {
    let mut checks = crate::review_checks::check_narrative(text, &[], config);
    if text.chars().count() > config.max_overview_chars {
        checks.push(ReviewCheck {
            code: "too_long".to_string(),
            severity: Severity::Error,
            message: format!(
                "Narrative exceeds {} characters (actual: {})",
                config.max_overview_chars,
                text.chars().count()
            ),
        });
    }
    checks
}

/// True when the text has any error-level check.
pub fn has_blocking_errors(checks: &[ReviewCheck]) -> bool {
    checks.iter().any(|c| c.severity == Severity::Error)
}

/// Run the narrative command with the default paths (`data/facts.json`,
/// `data/enriched.draft.json`, `overrides.toml`).
///
/// Compatibility entry point for the CLI wiring as it stands: the `[ai]`
/// settings come from the default `config.toml`, and the caller's `[review]`
/// config is what steers the checks. New callers that steer their own paths
/// use [`run_narrative_review_with_paths`].
pub fn run_narrative_review(review_config: &ReviewConfig, dry_run: bool) -> Result<()> {
    let config_path = std::path::PathBuf::from("config.toml");
    let mut config = crate::config::Config::load(&config_path)
        .with_context(|| format!("Failed to load config from {}", config_path.display()))?;
    // The caller already chose the review settings; only borrow the `[ai]`
    // block from the file, which this module needs for the network path.
    config.review = review_config.clone();

    run_narrative_review_with_paths(
        &config,
        std::path::Path::new("data/facts.json"),
        std::path::Path::new("data/enriched.draft.json"),
        std::path::Path::new("overrides.toml"),
        dry_run,
        false,
        false,
    )
    .context("Narrative review failed")
}

/// Run the narrative command: regenerate, check, review (unless `--dry-run`),
/// then let the owner approve, edit or reject the result.
///
/// Every input path is passed in so `--facts`, `--draft` and `--overrides`
/// steer the run, and `config` is the full one because generation and review
/// use `[ai]` for base URL, key and model while `[review]` holds the limits.
#[allow(clippy::too_many_arguments)]
pub fn run_narrative_review_with_paths(
    config: &crate::config::Config,
    facts_path: &Path,
    draft_path: &Path,
    overrides_path: &Path,
    dry_run: bool,
    force: bool,
    allow_same_model: bool,
) -> Result<()> {
    let review_config = &config.review;

    let draft = load_draft(draft_path)?;
    let facts = crate::facts::Facts::from_json(
        &std::fs::read_to_string(facts_path)
            .with_context(|| format!("Failed to read facts from {}", facts_path.display()))?,
    )
    .with_context(|| format!("Failed to parse facts from {}", facts_path.display()))?;

    let mut overrides = crate::decisions::load_overrides(overrides_path)
        .with_context(|| format!("Failed to load overrides from {}", overrides_path.display()))?;

    let inputs = select_narrative_inputs(&draft, &overrides, Some(&facts));
    if inputs.is_empty() {
        // Spec: "With no approved active project, say so and skip."
        println!("No approved active projects: the narrative is skipped.");
        return Ok(());
    }

    let approved_overviews: Vec<String> = inputs.iter().map(|i| i.overview.to_string()).collect();
    let approved_names = approved_name_set(&inputs);

    // Regenerate the narrative from the approved active projects only, dropping
    // any claim that mentions a name outside the approved set.
    let generated = generate_narrative(&inputs)?;
    let (kept_claims, dropped) =
        drop_non_approved_claims(generated.claims.clone(), &approved_names);
    let generated_summary = generated.summary.clone();

    // The owner's saved summary replaces the generated one, exactly as with a
    // project's overview: the published text is what everything downstream
    // checks, hashes and exports.
    let published_summary = overrides
        .narrative
        .summary
        .clone()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| generated_summary.clone());

    // Code checks: prose lint, jargon, deny terms, and the length limit.
    let checks = check_narrative_text(&published_summary, review_config);
    for check in &checks {
        let severity = match check.severity {
            Severity::Error => "ERROR",
            Severity::Warning => "WARN",
        };
        println!("  [{}] {}: {}", severity, check.code, check.message);
    }

    // Dry run prints the exact redacted request body, sends nothing and writes
    // nothing.
    if dry_run {
        let request = build_narrative_reviewer_request(
            &published_summary,
            &approved_overviews,
            &checks,
            review_config,
        );
        println!("=== Dry run: narrative reviewer request ===");
        for message in &request.messages {
            println!("--- {} ---", message.role);
            println!("{}", message.content);
        }
        println!("=== End of request ===");
        println!("Dry run complete: no request sent, no report written.");
        return Ok(());
    }

    // The AI reviewer sees only this narrative plus the approved overviews as
    // its evidence: no hidden project's text can reach the machine.
    if !allow_same_model && !config.ai.model.is_empty() && config.ai.model == review_config.model {
        anyhow::bail!(
            "Review model '{}' is identical to the AI model '{}'. Use --allow-same-model to override.",
            review_config.model,
            config.ai.model
        );
    }

    let client = crate::ai_client::HttpChatClient::new(&config.ai)
        .context("Failed to create the reviewer client")?;
    let request = build_narrative_reviewer_request(
        &published_summary,
        &approved_overviews,
        &checks,
        review_config,
    );
    let cache_key = crate::cache::Cache::make_key(
        &format!("{}{}", published_summary, approved_overviews.join("")),
        NARRATIVE_PROMPT_VERSION,
        &review_config.model,
    );

    let mut suggestion: Option<String> = None;
    let mut reviewer_failed = false;
    match crate::review_ai::call_reviewer(
        &client,
        &request,
        &cache_key,
        &config.ai,
        force,
        // The narrative's own text is what the gates are checked against; the
        // approved overviews act as its "claims" (the evidence it may use).
        Some(&crate::review_ai::ReviewContext {
            overview: &published_summary,
            claims: &approved_overviews,
            project_name: &approved_names.join(", "),
            max_overview_chars: review_config.max_overview_chars,
        }),
    ) {
        Ok(result) => {
            if result.failed {
                reviewer_failed = true;
                eprintln!(
                    "Narrative review failed: {}",
                    result.failure_reason.unwrap_or_default()
                );
            } else {
                println!("Reviewer overall: {}", result.overall);
                for flag in &result.jargon {
                    println!("  Jargon: '{}' -> '{}'", flag.phrase, flag.plain);
                }
                for flag in &result.private {
                    println!("  Private: '{}' ({})", flag.phrase, flag.why);
                }
                suggestion = result.suggested_overview.clone();
                if let Some(s) = &suggestion
                    && s != &published_summary
                {
                    println!("  Suggested narrative: {}", s);
                }
            }
        }
        Err(e) => {
            // An advisory reviewer failure must not block the owner: the spec
            // keeps the human gate, so the code checks alone still decide.
            reviewer_failed = true;
            eprintln!("Narrative review failed: {}", e);
        }
    }

    // Persist the generated narrative so the next command (review, status,
    // export) sees it even if the owner rejects it.
    let narrative_path = draft_path.with_file_name("narrative.review.json");
    let report = RecentActivity {
        summary: published_summary.clone(),
        claims: kept_claims.clone(),
        failure: None,
    };
    crate::export::write_json_atomic(&report, &narrative_path)
        .with_context(|| format!("Failed to write {}", narrative_path.display()))?;

    // The owner's approve / edit / reject decision, with the staleness inputs
    // the spec pins down: the hash of the published text plus the hash of the
    // approved set the narrative was written from.
    let approved_set_hash = crate::decisions::approved_set_hash_for_draft(&overrides, &draft);
    let decision = crate::review_ui::run_narrative_loop(
        &overrides.narrative,
        &published_summary,
        suggestion.as_deref(),
        &approved_set_hash,
        &checks,
        review_config,
    )?;

    if let Some(decision) = decision {
        overrides.narrative = decision;
        crate::decisions::save_overrides(&overrides, overrides_path)
            .with_context(|| format!("Failed to save overrides to {}", overrides_path.display()))?;
    }

    println!(
        "Narrative saved to {} ({} claim(s), {} dropped for naming a non-approved project)",
        narrative_path.display(),
        kept_claims.len(),
        dropped
    );
    if reviewer_failed {
        // The run completed with a reviewer failure: exit 2, like `review run`.
        std::process::exit(2);
    }
    Ok(())
}

fn load_draft(path: &Path) -> Result<Draft> {
    let content = std::fs::read_to_string(path)
        .with_context(|| format!("Failed to read draft from {}", path.display()))?;
    serde_json::from_str::<Draft>(&content)
        .with_context(|| format!("Failed to parse draft from {}", path.display()))
}

/// The narrative decision the owner's actions build up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NarrativeAction {
    Approve,
    Edit,
    Reject,
}

/// Apply a narrative decision to the overrides, with the staleness inputs.
///
/// Errors in the narrative text block approval exactly as they do for a
/// project; there is no override for them.
pub fn apply_narrative_action(
    narrative: NarrativeDecision,
    action: NarrativeAction,
    published_text: &str,
    approved_set_hash: &str,
    checks: &[ReviewCheck],
) -> Result<NarrativeDecision> {
    if has_blocking_errors(checks) {
        anyhow::bail!("The narrative has error-level checks and cannot be approved");
    }

    let hash = crate::export::compute_text_hash(published_text);
    Ok(match action {
        NarrativeAction::Approve => NarrativeDecision {
            decision: Decision::Approved,
            approved_hash: Some(hash),
            approved_set_hash: Some(approved_set_hash.to_string()),
            summary: None,
        },
        NarrativeAction::Edit => NarrativeDecision {
            decision: Decision::Approved,
            approved_hash: Some(hash),
            approved_set_hash: Some(approved_set_hash.to_string()),
            summary: Some(published_text.to_string()),
        },
        NarrativeAction::Reject => NarrativeDecision {
            decision: Decision::Hidden,
            ..narrative
        },
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Claim, ProjectOverview, ProjectStatus, RecentActivity};

    fn project(
        repo_id: &str,
        name: &str,
        status: ProjectStatus,
        overview: &str,
    ) -> ProjectOverview {
        ProjectOverview {
            repo_id: repo_id.to_string(),
            name: name.to_string(),
            status,
            overview: overview.to_string(),
            claims: vec![Claim {
                text: "Built a thing".to_string(),
                evidence: vec!["readme".to_string()],
            }],
            related: vec![],
            claims_dropped: 0,
            failure: None,
        }
    }

    fn draft(projects: Vec<ProjectOverview>, summary: &str) -> Draft {
        Draft {
            schema_version: 1,
            enriched_at: chrono::Utc::now(),
            model: "m".into(),
            prompt_version: "1".into(),
            projects,
            recent_activity: RecentActivity {
                summary: summary.to_string(),
                claims: vec![],
                failure: None,
            },
        }
    }

    fn approved_of(project: &ProjectOverview) -> crate::model::ProjectDecision {
        crate::model::ProjectDecision {
            ai: true,
            decision: Decision::Approved,
            approved_hash: Some(crate::export::compute_text_hash(&project.overview)),
            overview: None,
            featured: None,
            status: None,
            order: None,
        }
    }

    fn facts_for(repo_id: &str, commits: usize) -> crate::facts::Facts {
        crate::facts::Facts::new(vec![crate::facts::Project {
            repo_id: repo_id.to_string(),
            name: repo_id.to_string(),
            remote_url: None,
            head: "abc".into(),
            commit_count: commits as u32,
            first_commit_at: chrono::Utc::now(),
            last_commit_at: chrono::Utc::now(),
            languages: vec![],
            manifests: vec![],
            readme_excerpt: Some("A README".into()),
            recent_commits: (0..commits)
                .map(|i| crate::facts::RecentCommit {
                    hash: format!("{:040x}", i),
                    at: chrono::Utc::now(),
                    subject: format!("commit {}", i),
                    files_changed: 1,
                    insertions: 1,
                    deletions: 0,
                })
                .collect(),
            new_commits_since_last_scan: 0,
            id_source: None,
        }])
    }

    fn input_of<'a>(inputs: &'a [NarrativeInput<'a>], repo_id: &str) -> &'a NarrativeInput<'a> {
        inputs.iter().find(|i| i.repo_id == repo_id).expect("input")
    }

    /// A hidden project's name must never reach the narrative input.
    #[test]
    fn hidden_project_is_excluded_from_narrative_inputs() {
        let visible = project(
            "repo/visible",
            "Visible",
            ProjectStatus::Active,
            "Visible text",
        );
        let ghost = project("repo/ghost", "Ghost", ProjectStatus::Active, "Ghost text");
        let d = draft(vec![visible.clone(), ghost.clone()], "");
        let mut overrides = Overrides::default();
        overrides
            .projects
            .insert("repo/visible".into(), approved_of(&visible));
        let mut hidden = approved_of(&ghost);
        hidden.decision = Decision::Hidden;
        overrides.projects.insert("repo/ghost".into(), hidden);

        let inputs = select_narrative_inputs(&d, &overrides, None);
        assert_eq!(inputs.len(), 1);
        assert_eq!(inputs[0].name, "Visible");
        assert!(!approved_name_set(&inputs).contains(&"Ghost".to_string()));
    }

    /// A pending project is not approved either.
    #[test]
    fn pending_project_is_excluded_and_active_only() {
        let active = project(
            "repo/active",
            "Active",
            ProjectStatus::Active,
            "Active text",
        );
        let dormant = project(
            "repo/dormant",
            "Dormant",
            ProjectStatus::Dormant,
            "Dormant text",
        );
        let d = draft(vec![active.clone(), dormant.clone()], "");
        let mut overrides = Overrides::default();
        overrides
            .projects
            .insert("repo/active".into(), approved_of(&active));
        overrides
            .projects
            .insert("repo/dormant".into(), approved_of(&dormant));

        let inputs = select_narrative_inputs(&d, &overrides, None);
        assert_eq!(inputs.len(), 1, "only the active project is summarized");
        assert_eq!(inputs[0].name, "Active");
    }

    /// A stale project (text changed since approval) is not approved either.
    #[test]
    fn stale_project_is_excluded_from_narrative_inputs() {
        let stale = project("repo/stale", "Stale", ProjectStatus::Active, "New text");
        let d = draft(vec![stale.clone()], "");
        let mut overrides = Overrides::default();
        let mut entry = approved_of(&stale);
        entry.approved_hash = Some("not-the-current-hash".into());
        overrides.projects.insert("repo/stale".into(), entry);

        assert!(select_narrative_inputs(&d, &overrides, None).is_empty());
    }

    /// Recent-window commit counts come from facts.
    #[test]
    fn recent_commit_counts_come_from_facts() {
        let p = project("repo/a", "Alpha", ProjectStatus::Active, "Alpha text");
        let d = draft(vec![p.clone()], "");
        let mut overrides = Overrides::default();
        overrides.projects.insert("repo/a".into(), approved_of(&p));

        let facts = facts_for("repo/a", 4);
        let inputs = select_narrative_inputs(&d, &overrides, Some(&facts));
        assert_eq!(input_of(&inputs, "repo/a").recent_commits, 4);
        assert_eq!(inputs[0].overview, "Alpha text");
    }

    /// The owner override replaces the draft text in the narrative input.
    #[test]
    fn owner_override_replaces_draft_text() {
        let p = project("repo/a", "Alpha", ProjectStatus::Active, "Draft text");
        let d = draft(vec![p.clone()], "");
        let mut overrides = Overrides::default();
        let mut entry = approved_of(&p);
        entry.overview = Some("Owner edited text".into());
        entry.approved_hash = Some(crate::export::compute_text_hash("Owner edited text"));
        overrides.projects.insert("repo/a".into(), entry);

        let inputs = select_narrative_inputs(&d, &overrides, None);
        assert_eq!(inputs[0].overview, "Owner edited text");
    }

    /// An empty owner override falls back to the draft text.
    #[test]
    fn empty_override_falls_back_to_draft() {
        let p = project("repo/a", "Alpha", ProjectStatus::Active, "Draft text");
        let mut overrides = Overrides::default();
        let mut entry = approved_of(&p);
        entry.overview = Some(String::new());
        overrides.projects.insert("repo/a".into(), entry);

        assert_eq!(
            published_text(&overrides, &p),
            "Draft text",
            "an empty override is absent, not a blank text"
        );
    }

    /// Inputs are sorted by repo_id, so the assembled text is deterministic.
    #[test]
    fn inputs_are_sorted_by_repo_id() {
        let b = project("repo/b", "Beta", ProjectStatus::Active, "Beta text");
        let a = project("repo/a", "Alpha", ProjectStatus::Active, "Alpha text");
        let d = draft(vec![b.clone(), a.clone()], "");
        let mut overrides = Overrides::default();
        overrides.projects.insert("repo/b".into(), approved_of(&b));
        overrides.projects.insert("repo/a".into(), approved_of(&a));

        let ids: Vec<&str> = select_narrative_inputs(&d, &overrides, None)
            .iter()
            .map(|i| i.repo_id)
            .collect();
        assert_eq!(ids, vec!["repo/a", "repo/b"]);
    }

    /// A claim naming a non-approved project is dropped, not rewritten.
    #[test]
    fn claims_citing_non_approved_names_are_dropped() {
        let claims = vec![
            RecentActivityClaim {
                text: "Worked on Alpha".into(),
                projects: vec!["Alpha".into()],
            },
            RecentActivityClaim {
                text: "Worked on Ghost".into(),
                projects: vec!["Ghost".into()],
            },
            RecentActivityClaim {
                text: "Worked on both".into(),
                projects: vec!["Alpha".into(), "Ghost".into()],
            },
        ];
        let (kept, dropped) = drop_non_approved_claims(claims, &["Alpha".to_string()]);
        assert_eq!(kept.len(), 1);
        assert_eq!(kept[0].text, "Worked on Alpha");
        assert_eq!(dropped, 2);
    }

    /// A claim with no project names is not silently dropped just because it names none.
    #[test]
    fn claims_with_no_projects_survive() {
        let claims = vec![RecentActivityClaim {
            text: "General work".into(),
            projects: vec![],
        }];
        let (kept, dropped) = drop_non_approved_claims(claims, &["Alpha".to_string()]);
        assert_eq!(kept.len(), 1);
        assert_eq!(dropped, 0);
    }

    /// With no approved active project there is nothing to summarize.
    #[test]
    fn generate_narrative_refuses_when_input_is_empty() {
        assert!(generate_narrative(&[]).is_err());
    }

    /// The generated text names the approved projects and their commit counts.
    #[test]
    fn generate_narrative_names_approved_projects() {
        let inputs = vec![
            NarrativeInput {
                repo_id: "repo/a",
                name: "Alpha",
                overview: "Alpha text",
                recent_commits: 2,
            },
            NarrativeInput {
                repo_id: "repo/b",
                name: "Beta",
                overview: "Beta text",
                recent_commits: 0,
            },
        ];
        let narrative = generate_narrative(&inputs).expect("a summary");
        assert!(narrative.summary.contains("Alpha"));
        assert!(narrative.summary.contains("Beta"));
        assert!(narrative.summary.contains("2 commits"));
        assert_eq!(narrative.claims.len(), 2);
    }

    /// The reviewer request carries only the approved overviews: a hidden
    /// project's overview is not in the body.
    #[test]
    fn reviewer_request_omits_non_approved_text() {
        let request = build_narrative_reviewer_request(
            "Recent work across 1 projects: Alpha.",
            &["Approved Alpha overview".to_string()],
            &[],
            &ReviewConfig::default(),
        );
        let body = request
            .messages
            .iter()
            .map(|m| m.content.clone())
            .collect::<Vec<_>>()
            .join("\n");
        assert!(body.contains("Approved Alpha overview"));
        assert!(!body.contains("Ghost"));
    }

    /// Deny terms never appear in the request, including the prompt.
    #[test]
    fn deny_terms_never_reach_the_request() {
        let config = ReviewConfig {
            deny_terms: vec!["acme-client".to_string()],
            ..ReviewConfig::default()
        };
        let request = build_narrative_reviewer_request(
            "A clean summary.",
            &["Alpha overview".to_string()],
            &[],
            &config,
        );
        for message in &request.messages {
            assert!(
                !message.content.contains("acme-client"),
                "deny term leaked into the request: {}",
                message.content
            );
        }
    }

    /// Error-level checks block narrative approval and cannot be overridden.
    #[test]
    fn approval_blocked_on_errors() {
        let checks = vec![ReviewCheck {
            code: "deny_term".into(),
            severity: Severity::Error,
            message: "deny term".into(),
        }];
        for action in [
            NarrativeAction::Approve,
            NarrativeAction::Edit,
            NarrativeAction::Reject,
        ] {
            let result = apply_narrative_action(
                NarrativeDecision::default(),
                action.clone(),
                "A summary.",
                "set-hash",
                &checks,
            );
            assert!(result.is_err(), "action {:?} must be blocked", action);
        }
    }

    /// Approve, edit and reject each persist the right fields.
    #[test]
    fn narrative_actions_persist_the_right_fields() {
        let approved = apply_narrative_action(
            NarrativeDecision::default(),
            NarrativeAction::Approve,
            "A summary.",
            "set-hash",
            &[],
        )
        .expect("approve");
        assert_eq!(approved.decision, Decision::Approved);
        assert_eq!(approved.summary, None);
        assert_eq!(approved.approved_set_hash.as_deref(), Some("set-hash"));
        assert_eq!(
            approved.approved_hash.as_deref(),
            Some(crate::export::compute_text_hash("A summary.").as_str())
        );

        let edited = apply_narrative_action(
            NarrativeDecision::default(),
            NarrativeAction::Edit,
            "Owner text.",
            "set-hash",
            &[],
        )
        .expect("edit");
        assert_eq!(edited.summary.as_deref(), Some("Owner text."));

        let rejected = apply_narrative_action(
            NarrativeDecision::default(),
            NarrativeAction::Reject,
            "A summary.",
            "set-hash",
            &[],
        )
        .expect("reject");
        assert_eq!(rejected.decision, Decision::Hidden);
    }

    /// Lint, jargon, deny terms and length all apply to the narrative text.
    #[test]
    fn narrative_checks_cover_lint_jargon_deny_and_length() {
        let config = ReviewConfig {
            deny_terms: vec!["acme".to_string()],
            max_overview_chars: 10,
            ..ReviewConfig::default()
        };

        let deny = check_narrative_text("Worked for acme recently.", &config);
        assert!(deny.iter().any(|c| c.code == "deny_term"));
        assert!(deny.iter().any(|c| c.code == "too_long"));

        let jargon = check_narrative_text("Refactored the middleware.", &ReviewConfig::default());
        assert!(jargon.iter().any(|c| c.code == "jargon"));

        let lint = check_narrative_text("See https://example.com/x", &ReviewConfig::default());
        assert!(lint.iter().any(|c| c.code == "prose_lint"));
    }

    /// Confirmation needs a decision the owner can answer.
    #[test]
    fn has_blocking_errors_counts_only_errors() {
        let checks = vec![
            ReviewCheck {
                code: "jargon".into(),
                severity: Severity::Warning,
                message: "warn".into(),
            },
            ReviewCheck {
                code: "deny_term".into(),
                severity: Severity::Error,
                message: "err".into(),
            },
        ];
        assert!(has_blocking_errors(&checks));
        assert!(!has_blocking_errors(&[ReviewCheck {
            code: "jargon".into(),
            severity: Severity::Warning,
            message: "warn".into(),
        }]));
        assert!(!has_blocking_errors(&[]));
    }
}
