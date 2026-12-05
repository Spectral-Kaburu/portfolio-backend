//! Enrich module - orchestrates AI enrichment.
//!
//! RUST NOTE: This module handles:
//! 1. Building digests from facts
//! 2. Calling the AI API
//! 3. Validating responses
//! 4. Caching results
//! 5. Writing the draft output

use crate::ai_client::{ChatMessage, ChatRequest, ChatResponse, HttpChatClient};
use crate::cache::Cache;
use crate::config::AiConfig;
use crate::digest::{
    EvidenceMap, ProjectDigest, build_digest, build_evidence_map, build_project_digest,
};
use crate::facts::Facts;
use crate::model::{
    Claim, Draft, ProjectOverview, ProjectStatus, RecentActivity, RecentActivityClaim,
};
use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::path::Path;

/// Enrichment response from AI.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[allow(dead_code)]
pub struct EnrichmentResponse {
    pub overview: String,
    pub claims: Vec<Claim>,
    pub recent_activity: RecentActivity,
    pub failure: Option<String>,
}

/// Enrichment result for a single project.
#[derive(Debug, Clone)]
#[allow(dead_code)]
pub struct EnrichmentResult {
    pub draft: Option<Draft>,
    pub failed: Vec<String>, // Project names that failed
}

/// Run enrichment on opted-in projects.
pub fn enrich(
    facts_path: &std::path::Path,
    config: &crate::config::Config,
    force: bool,
) -> anyhow::Result<EnrichmentResult> {
    let active_days = config.active_days as i64;
    let ai_config = &config.ai;

    let facts_content = std::fs::read_to_string(facts_path).context("Failed to read facts")?;

    let facts = Facts::from_json(&facts_content)?;

    let client = HttpChatClient::new(ai_config).context("Failed to create AI client")?;
    let mut projects_overview = Vec::new();
    let mut failed_projects = Vec::new();

    // Each request carries one project's digest, so the byte cap is applied
    // per project inside the loop. Building one digest for the whole run here
    // would measure data that never leaves the machine together, and its error
    // blocked every enrichment once the run outgrew the cap.

    // Build evidence maps for each project
    let evidence_maps: HashMap<String, EvidenceMap> = facts
        .projects
        .iter()
        .map(|p| (p.repo_id.clone(), build_evidence_map(p)))
        .collect();

    // Enrich each project that opted in (ai = true in overrides)
    let overrides =
        crate::decisions::load_overrides(Path::new("overrides.toml")).unwrap_or_default();

    for project in &facts.projects {
        // Check if project opted in for AI enrichment
        let opted_in = overrides
            .projects
            .get(&project.repo_id)
            .map(|p| p.ai)
            .unwrap_or(false);

        if !opted_in {
            continue;
        }

        // One project per request, capped like the spec's shrink order. A
        // project that cannot fit after shrinking is reported, not silently
        // sent oversized and not allowed to end the whole run.
        let project_digest = match crate::digest::build_project_digest_within(
            project,
            active_days,
            ai_config.digest_max_bytes,
        ) {
            Ok(digest) => digest,
            Err(e) => {
                eprintln!(
                    "Digest for {} is too large for the configured limit: {}",
                    project.name, e
                );
                failed_projects.push(project.name.clone());
                continue;
            }
        };
        let evidence_map = evidence_maps
            .get(&project.repo_id)
            .cloned()
            .unwrap_or_default();

        // Build request
        let request = build_enrichment_request(&project_digest, evidence_map, ai_config);

        // Call AI with caching
        let cache_key = crate::cache::Cache::make_key(
            &serde_json::to_string(&project_digest).unwrap_or_default(),
            "1.0",
            &ai_config.model,
        );
        let response = call_enrichment(&client, &request, &cache_key, ai_config, force)?;

        // Validate response
        let enrichment = validate_enrichment_response(&response)?;

        if let Some(failure) = enrichment.failure {
            eprintln!("AI enrichment failed for {}: {}", project.name, failure);
            failed_projects.push(project.name.clone());
            continue;
        }

        // Build ProjectOverview
        let overview = ProjectOverview {
            repo_id: project.repo_id.clone(),
            name: project.name.clone(),
            status: project_digest.status,
            overview: enrichment.overview,
            claims: enrichment.claims,
            related: Vec::new(), // Will be populated by AI
            claims_dropped: 0,
            failure: None,
        };

        projects_overview.push(overview);
    }

    // Generate recent activity narrative
    let narrative = generate_narrative(&projects_overview, &facts, ai_config);

    let draft = Draft {
        schema_version: 1,
        enriched_at: chrono::Utc::now(),
        model: ai_config.model.clone(),
        prompt_version: "1.0".to_string(),
        projects: projects_overview,
        recent_activity: narrative,
    };

    // Write draft
    let draft_json = serde_json::to_string_pretty(&draft).context("Failed to serialize draft")?;
    std::fs::write("data/enriched.draft.json", draft_json).context("Failed to write draft")?;

    // Validate against schema
    let schema_path = Path::new("schemas/enriched.schema.json");
    if schema_path.exists() {
        draft
            .validate_schema(schema_path)
            .context("Schema validation failed")?;
    }

    Ok(EnrichmentResult {
        draft: Some(draft),
        failed: failed_projects,
    })
}

/// Dry-run: print request bodies without sending.
/// Dry-run: print request bodies without sending.
pub fn dry_run(facts_path: &std::path::Path, config: &crate::config::Config) -> anyhow::Result<()> {
    let ai_config = &config.ai;
    let active_days = config.active_days as i64;

    let facts_content = std::fs::read_to_string(facts_path).context("Failed to read facts")?;
    let facts = Facts::from_json(&facts_content)?;

    let digest = build_digest(&facts, active_days, ai_config.digest_max_bytes)
        .map_err(|e| anyhow::anyhow!("Failed to build digest: {}", e))?;
    println!("=== DRY RUN: Would send to AI ===");
    println!("Digest size: {} bytes", digest.len());
    println!("Projects to enrich:");

    for project in &facts.projects {
        let project_digest = build_project_digest(project, active_days);
        println!(
            "  - {} ({} commits)",
            project.name, project_digest.commit_count
        );
    }

    println!("\nDigest preview (first 2000 chars, redacted):");
    let preview = &digest[..digest.len().min(2000)];
    println!("{}", crate::redact::redact(preview).text);

    // Print the exact redacted request body of the first opted-out-free project
    // so `--dry-run` shows what would actually be sent.
    let ai_config_ref = ai_config;
    let first_project = facts.projects.first();
    if let Some(project) = first_project {
        let project_digest = build_project_digest(project, active_days);
        let evidence_map = build_evidence_map(project);
        let request = build_enrichment_request(&project_digest, evidence_map, ai_config_ref);
        println!("\n=== Enrichment request (redacted, nothing is sent) ===");
        println!(
            "{}",
            serde_json::to_string_pretty(&request).unwrap_or_default()
        );
    }

    Ok(())
}

/// Build enrichment request for a project.
fn build_enrichment_request(
    project_digest: &ProjectDigest,
    evidence_map: EvidenceMap,
    config: &AiConfig,
) -> ChatRequest {
    let mut messages = vec![ChatMessage {
        role: "system".to_string(),
        content: build_enrichment_system_prompt(),
    }];

    let user_content = build_enrichment_user_content(project_digest, evidence_map);
    messages.push(ChatMessage {
        role: "user".to_string(),
        content: user_content,
    });

    // RUST NOTE: `max_tokens` is `None`, so the field is left out of the JSON
    // body entirely (`skip_serializing_if` in `ChatRequest`). The provider then
    // caps the reply with its own model limit, which changes with the model
    // instead of being pinned to one number in this repo's config.
    ChatRequest {
        model: config.model.clone(),
        messages,
        temperature: config.temperature,
        max_tokens: None,
    }
}

fn build_enrichment_system_prompt() -> String {
    r#"You are an AI assistant writing portfolio overviews for a student developer's site.
Given a project digest, write:
1. A plain-language overview (max 700 chars) - no jargon, no internal details
2. Specific claims with evidence references (E1, E2, E3...)
3. A recent activity narrative for the portfolio

The digest contains:
- Project name, status (active/dormant), commit count, dates
- Recent commit subjects (truncated to 60 chars)
- Top 3 programming languages (renormalized to 100%)
- Manifest kinds (Cargo.toml, package.json, etc.)
- README excerpt (if available)
- Aggregate stats

Reply with JSON only in this exact format:
{
  "overview": "string",
  "claims": [
    {"text": "string", "evidence": ["E1", "E2"]}
  ],
  "recent_activity": {
    "summary": "string",
    "claims": [{"text": "string", "projects": ["project1"]}]
  },
  "failure": "string or null"
}

Rules:
- Overview must be plain language, no technical jargon
- Every claim must have at least one evidence reference
- Evidence references must come from the provided evidence map
- Do not invent facts - only use what's in the digest
- If the digest lacks info, set failure to a short reason"#
        .to_string()
}

fn build_enrichment_user_content(
    project_digest: &ProjectDigest,
    evidence_map: EvidenceMap,
) -> String {
    let mut redaction_count = 0usize;

    // RUST NOTE: the digest is serialized to JSON first, then redacted, so
    // only the cleaned text ever reaches the request body.
    let mut digest_json = serde_json::to_string_pretty(project_digest).unwrap_or_default();
    let redacted = crate::redact::redact(&digest_json);
    digest_json = redacted.text;
    redaction_count += redacted.count;

    let mut parts = vec![
        "PROJECT DIGEST:".to_string(),
        digest_json,
        "".to_string(),
        "EVIDENCE MAP:".to_string(),
    ];
    for (k, v) in &evidence_map {
        let value = crate::redact::redact(v);
        redaction_count += value.count;
        parts.push(format!("{}: {}", k, value.text));
    }

    if redaction_count > 0 {
        eprintln!(
            "Redacted {} sensitive pattern(s) from enrichment request content",
            redaction_count
        );
    }

    parts.join("\n")
}

/// Call enrichment with caching.
fn call_enrichment(
    client: &HttpChatClient,
    request: &ChatRequest,
    cache_key: &str,
    _config: &AiConfig,
    force: bool,
) -> Result<ChatResponse> {
    // Try cache first (unless force)
    #[allow(clippy::collapsible_if)]
    if !force {
        if let Ok(cache) = Cache::new(Path::new("data/cache")) {
            if let Some(entry) = cache.get(cache_key) {
                if entry.hit {
                    if let Ok(response) = serde_json::from_str::<ChatResponse>(&entry.output) {
                        return Ok(response);
                    }
                }
            }
        }
    }

    // Call the API
    let response = client
        .chat_sync(request)
        .context("Enrichment API call failed")?;

    // Cache the result
    if let Ok(mut cache) = Cache::new(Path::new("data/cache")) {
        let entry = crate::cache::CacheEntry {
            output: serde_json::to_string(&response).context("Failed to serialize cache entry")?,
            hit: false,
        };
        let _ = cache.set(cache_key.to_string(), entry);
    }

    Ok(response)
}

/// Validate enrichment response.
fn validate_enrichment_response(response: &ChatResponse) -> Result<EnrichmentResponse> {
    let content = response
        .choices
        .first()
        .map(|c| c.message.content.clone())
        .unwrap_or_default();

    // Extract JSON
    let json_str = extract_json(&content)?;

    // Parse typed
    let mut enrichment: EnrichmentResponse =
        serde_json::from_str(&json_str).context("Failed to parse enrichment JSON")?;

    // Validate
    if enrichment.overview.is_empty() {
        enrichment.failure = Some("Empty overview".to_string());
    }

    if enrichment.claims.is_empty() {
        enrichment.failure = Some("No claims generated".to_string());
    }

    // Validate evidence: each claim must cite at least one ref from the
    // evidence map the model was shown.
    //
    // A-043: there used to be an `"E1"` fallback here for a claim the model
    // left without evidence. A bare "E1" is not a real ref — `evidence_resolves`
    // cannot resolve it against facts.json — so it produced a false
    // `evidence_unresolved` error in M3 for a claim that was simply weak.
    // The honest answer is a recorded failure: the draft stores no claim whose
    // evidence we invented.
    for claim in &enrichment.claims {
        if claim.evidence.is_empty() {
            enrichment.failure =
                Some("A claim was written without any evidence reference".to_string());
            break;
        }
    }

    Ok(enrichment)
}

fn extract_json(response: &str) -> Result<String> {
    let trimmed = response.trim();

    if trimmed.starts_with("```") {
        let start = trimmed.find('{');
        let end = trimmed.rfind('}');
        if let (Some(s), Some(e)) = (start, end) {
            return Ok(trimmed[s..=e].to_string());
        }
    }

    if trimmed.starts_with('{') {
        let mut depth = 0;
        let mut end = 0;
        for (i, ch) in trimmed.char_indices() {
            if ch == '{' {
                depth += 1;
            } else if ch == '}' {
                depth -= 1;
                if depth == 0 {
                    end = i + 1;
                    break;
                }
            }
        }
        if end > 0 {
            return Ok(trimmed[..end].to_string());
        }
    }

    Ok(trimmed.to_string())
}

/// Generate recent activity narrative from enriched projects.
fn generate_narrative(
    projects: &[ProjectOverview],
    _facts: &Facts,
    _config: &AiConfig,
) -> RecentActivity {
    let active_projects: Vec<&ProjectOverview> = projects
        .iter()
        .filter(|p| p.status == ProjectStatus::Active)
        .collect();

    if active_projects.is_empty() {
        return RecentActivity {
            summary: "No recent activity to summarize.".to_string(),
            claims: Vec::new(),
            failure: None,
        };
    }

    let mut summary = format!(
        "Recent activity across {} projects: ",
        active_projects.len()
    );
    for (i, p) in active_projects.iter().enumerate() {
        if i > 0 {
            summary.push_str(", ");
        }
        summary.push_str(&p.name);
    }
    summary.push('.');

    let claims = active_projects
        .iter()
        .map(|p| RecentActivityClaim {
            text: format!("Worked on {}", p.name),
            projects: vec![p.name.clone()],
        })
        .collect();

    RecentActivity {
        summary,
        claims,
        failure: None,
    }
}

/// What the picker loop does once a probe has finished.
///
/// RUST NOTE: the decision is a pure function on purpose. The retry policy is
/// the part worth testing, and this function has no terminal, no network and
/// no filesystem, so the tests run deterministically.
enum WriterProbeOutcome {
    /// The model answered: save it to `[ai] model` and stop asking.
    Chosen,
    /// The model stayed silent: say why, write nothing, and ask again.
    Retry(String),
}

/// Decide what a finished probe means for the writer model.
fn writer_probe_outcome(model: &str, answered: bool) -> WriterProbeOutcome {
    if answered {
        WriterProbeOutcome::Chosen
    } else {
        WriterProbeOutcome::Retry(format!(
            "Model '{}' did not answer its probe. Pick another model below, or \
             press Esc to cancel — nothing was saved.",
            model
        ))
    }
}

/// Run AI models command for enrich role.
///
/// The writer picker is the same shape as the reviewer's: list, pick, probe,
/// then save to `[ai] model` (format-preserving). Pick and probe repeat until a
/// model answers, so a model that fails its probe costs one round trip instead
/// of ending the command; a chosen-but-broken model is never written.
// RUST NOTE: `loop` here is not a busy wait — each pass blocks on the terminal
// or on the network. The two ways out are a saved model and a cancelled
// picker (`interact()` reports Esc as an error).
pub fn run_ai_models_enrich(config: &crate::config::Config, config_path: &Path) -> Result<()> {
    let client = HttpChatClient::new(&config.ai)?;
    let models = client.list_models_sync().context("Failed to list models")?;

    if models.is_empty() {
        anyhow::bail!("The endpoint offered no models. Check `[ai] base_url` and your API key.");
    }

    println!("Available models:");
    for model in &models {
        let marker = if model == &config.ai.model {
            " (current writer model)"
        } else {
            ""
        };
        println!("  {}{}", model, marker);
    }

    loop {
        let selection = dialoguer::Select::with_theme(&dialoguer::theme::ColorfulTheme::default())
            .with_prompt("Pick the writer model")
            .items(&models)
            .default(0)
            .interact()
            .context("Model picker failed (is a terminal attached?)")?;

        let chosen = &models[selection];

        // The writer must not become the reviewer: a shared model shares blind
        // spots, which is the whole reason M3 wants a different review model.
        if chosen == &config.review.model {
            println!(
                "Note: this is the same model as `[review] model`. Pick a different \
                 model for reviewing, or pass --allow-same-model when running `review run`."
            );
        }

        println!("\nProbing model: {}", chosen);
        let answered = probe_enrich_model(&client, chosen)?;
        println!("Probe: {}", if answered { "ok" } else { "no answer" });

        match writer_probe_outcome(chosen, answered) {
            WriterProbeOutcome::Chosen => {
                save_writer_model(config_path, chosen)?;
                println!(
                    "Saved writer model '{}' to {} ([ai] model)",
                    chosen,
                    config_path.display()
                );
                return Ok(());
            }
            WriterProbeOutcome::Retry(reason) => {
                // Nothing was written: the picker is shown again so the owner
                // can try another model without restarting the command.
                println!("{}", reason);
            }
        }
    }
}

/// Probe a candidate writer model with the smallest request that proves it answers.
fn probe_enrich_model(client: &HttpChatClient, model: &str) -> Result<bool> {
    let request = ChatRequest {
        model: model.to_string(),
        messages: vec![ChatMessage {
            role: "user".to_string(),
            content: "test".to_string(),
        }],
        temperature: 0.0,
        max_tokens: Some(1),
    };
    match client.chat_sync(&request) {
        Ok(_) => Ok(true),
        Err(_) => Ok(false),
    }
}

/// Write `model` into `[ai] model`, preserving the rest of the file.
///
/// RUST NOTE: a `toml_edit::DocumentMut` keeps the original whitespace and
/// comments; inserting a value through it rewrites only that key's line.
pub fn save_writer_model(config_path: &Path, model: &str) -> Result<()> {
    let content = std::fs::read_to_string(config_path)
        .with_context(|| format!("Failed to read config from {}", config_path.display()))?;
    let mut document: toml_edit::DocumentMut = content.parse().with_context(|| {
        format!(
            "Failed to parse config from {} (check for a syntax error)",
            config_path.display()
        )
    })?;

    if !document.contains_key("ai") {
        let mut table = toml_edit::Table::new();
        table.set_implicit(true);
        document["ai"] = toml_edit::Item::Table(table);
    }

    document["ai"]["model"] = toml_edit::value(model);

    std::fs::write(config_path, document.to_string())
        .with_context(|| format!("Failed to write config to {}", config_path.display()))?;

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::facts::{Language, Manifest, Project, RecentCommit};
    use chrono::{TimeZone, Utc};

    fn make_test_project() -> Project {
        Project {
            repo_id: "abc123def456".to_string(),
            name: "test-project".to_string(),
            remote_url: Some("https://github.com/user/repo.git".to_string()),
            head: "def456".to_string(),
            commit_count: 100,
            first_commit_at: Utc
                .timestamp_opt(1609459200, 0)
                .single()
                .expect("valid timestamp"),
            last_commit_at: Utc
                .timestamp_opt(1705996800, 0)
                .single()
                .expect("valid timestamp"),
            languages: vec![
                Language {
                    name: "Rust".to_string(),
                    bytes: 50000,
                    share: 0.5,
                },
                Language {
                    name: "Python".to_string(),
                    bytes: 30000,
                    share: 0.3,
                },
                Language {
                    name: "Other".to_string(),
                    bytes: 10000,
                    share: 0.1,
                },
            ],
            manifests: vec![Manifest {
                file: "Cargo.toml".to_string(),
                kind: "Cargo.toml".to_string(),
            }],
            recent_commits: vec![RecentCommit {
                hash: "abc123def456789".to_string(),
                at: Utc
                    .timestamp_opt(1705996800, 0)
                    .single()
                    .expect("valid timestamp"),
                subject: "Add new feature".to_string(),
                files_changed: 5,
                insertions: 100,
                deletions: 20,
            }],
            readme_excerpt: Some("A test project".to_string()),
            new_commits_since_last_scan: 0,
            id_source: None,
        }
    }

    #[test]
    fn test_build_enrichment_request() {
        let project = make_test_project();
        let config = crate::config::Config::default();
        let project_digest = build_project_digest(&project, config.active_days as i64);
        let evidence_map = build_evidence_map(&project);

        let request = build_enrichment_request(&project_digest, evidence_map, &config.ai);

        assert_eq!(request.model, config.ai.model);
        assert_eq!(request.messages.len(), 2);
        assert_eq!(request.messages[0].role, "system");
        assert_eq!(request.messages[1].role, "user");
        // No token cap: `None` is dropped by `skip_serializing_if`, so the
        // provider applies its own model limit rather than this repo's.
        assert_eq!(request.max_tokens, None);
    }

    #[test]
    fn test_extract_json_from_code_fence() {
        let response = r#"```json
{"overview": "test", "claims": [], "recent_activity": {"summary": "test", "claims": []}, "failure": null}
```"#;
        let extracted = extract_json(response).unwrap();
        assert!(extracted.starts_with('{'));
        assert!(extracted.ends_with('}'));
    }

    #[test]
    fn test_extract_json_plain() {
        let response = r#"{"overview": "test", "claims": [], "recent_activity": {"summary": "test", "claims": []}, "failure": null}"#;
        let extracted = extract_json(response).unwrap();
        assert_eq!(extracted, response);
    }

    #[test]
    fn test_validate_enrichment_response_empty_overview() {
        let response = ChatResponse {
            choices: vec![crate::ai_client::ChatChoice {
                index: 0,
                message: crate::ai_client::ChatMessage {
                    role: "assistant".to_string(),
                    content: r#"{"overview": "", "claims": [], "recent_activity": {"summary": "test", "claims": []}, "failure": null}"#.to_string(),
                },
            }],
        };
        let result = validate_enrichment_response(&response).unwrap();
        assert!(result.failure.is_some());
    }
}

#[cfg(test)]
mod redaction_and_fallback_tests {
    //! Enrichment request privacy (A-044) and the E1 fallback removal (A-043).
    use super::*;

    fn digest_and_map(project: &crate::facts::Project) -> (ProjectDigest, EvidenceMap) {
        (
            build_project_digest(project, 30),
            build_evidence_map(project),
        )
    }

    #[test]
    fn the_enrichment_request_redacts_every_sensitive_field() {
        let mut project = crate::facts::Project {
            repo_id: "repo-1".to_string(),
            name: "Fixture".to_string(),
            remote_url: Some("https://user:pass@example.com/repo.git".to_string()),
            head: "abc123def456".to_string(),
            commit_count: 10,
            first_commit_at: chrono::Utc::now(),
            last_commit_at: chrono::Utc::now(),
            languages: Vec::new(),
            manifests: Vec::new(),
            recent_commits: Vec::new(),
            readme_excerpt: Some(
                "Contact owner@example.com about sk-sentinel_key_0123456789abcdef".to_string(),
            ),
            new_commits_since_last_scan: 0,
            id_source: None,
        };
        project.manifests = vec![crate::facts::Manifest {
            file: "Cargo.toml".to_string(),
            kind: "Cargo.toml".to_string(),
        }];

        let (digest, map) = digest_and_map(&project);
        let request = build_enrichment_request(&digest, map, &crate::config::AiConfig::default());
        let body = serde_json::to_string(&request).unwrap();

        assert!(
            !body.contains("owner@example.com"),
            "email redacted: {}",
            body
        );
        assert!(
            !body.contains("user:pass@"),
            "URL credentials redacted: {}",
            body
        );
        assert!(
            !body.contains("sk-sentinel_key_0123456789abcdef"),
            "key-like string redacted: {}",
            body
        );
        assert!(body.contains("[REDACTED]"), "a redaction marker is present");
    }

    #[test]
    fn the_enrichment_request_carries_the_digest_and_the_evidence_map() {
        let (digest, map) = {
            let project = crate::facts::Project {
                repo_id: "repo-1".to_string(),
                name: "Fixture".to_string(),
                remote_url: None,
                head: "abc123def456".to_string(),
                commit_count: 10,
                first_commit_at: chrono::Utc::now(),
                last_commit_at: chrono::Utc::now(),
                languages: Vec::new(),
                manifests: Vec::new(),
                recent_commits: vec![crate::facts::RecentCommit {
                    hash: "abc123def4567890".to_string(),
                    at: chrono::Utc::now(),
                    subject: "Add a rename helper".to_string(),
                    files_changed: 1,
                    insertions: 4,
                    deletions: 0,
                }],
                readme_excerpt: None,
                new_commits_since_last_scan: 0,
                id_source: None,
            };
            digest_and_map(&project)
        };

        let request = build_enrichment_request(&digest, map, &crate::config::AiConfig::default());
        let body = serde_json::to_string(&request).unwrap();

        assert!(body.contains("Add a rename helper"), "commit subject sent");
        assert!(body.contains("EVIDENCE MAP"), "evidence map sent");
        assert!(
            body.contains("commit:abc123def456"),
            "refs are mapped for the writer"
        );
    }

    #[test]
    fn a_claim_without_evidence_is_a_recorded_failure_not_an_e1_fallback() {
        // A-043: the old code invented an "E1" ref for a claim the model left
        // bare. That ref cannot resolve against facts, so M3 then reported a
        // false `evidence_unresolved` error.
        let response = ChatResponse {
            choices: vec![crate::ai_client::ChatChoice {
                index: 0,
                message: ChatMessage {
                    role: "assistant".to_string(),
                    content: r#"{"overview": "Renames files.",
                        "claims": [{"text": "Renames files", "evidence": []}],
                        "recent_activity": {"summary": "", "claims": []},
                        "failure": null}"#
                        .to_string(),
                },
            }],
        };

        let result = validate_enrichment_response(&response).unwrap();
        assert!(
            result.failure.is_some(),
            "a claim with no evidence is a failure, not a silent fallback"
        );
        assert_eq!(
            result.claims[0].evidence,
            Vec::<String>::new(),
            "no evidence ref is invented for the claim"
        );
    }

    #[test]
    fn an_e1_fallback_ref_would_not_resolve_against_facts() {
        // The claim that used to be produced here must not resolve, which is
        // why it was a false error rather than a correct one.
        let mut project = crate::facts::Project {
            repo_id: "repo-1".to_string(),
            name: "Fixture".to_string(),
            remote_url: None,
            head: "abc123def456".to_string(),
            commit_count: 10,
            first_commit_at: chrono::Utc::now(),
            last_commit_at: chrono::Utc::now(),
            languages: Vec::new(),
            manifests: Vec::new(),
            recent_commits: Vec::new(),
            readme_excerpt: None,
            new_commits_since_last_scan: 0,
            id_source: None,
        };
        project.manifests = Vec::new();
        let facts = crate::facts::Facts::new(vec![project]);

        let entry = crate::model::ProjectOverview {
            repo_id: "repo-1".to_string(),
            name: "Fixture".to_string(),
            status: crate::model::ProjectStatus::Dormant,
            overview: "Renames files".to_string(),
            claims: vec![crate::model::Claim {
                text: "Renames files".to_string(),
                evidence: vec!["E1".to_string()],
            }],
            related: Vec::new(),
            claims_dropped: 0,
            failure: None,
        };

        let checks = crate::review_checks::check_project(
            &entry,
            Some(&facts),
            &crate::config::ReviewConfig::default(),
        );
        assert!(
            checks.iter().any(|c| c.code == "evidence_unresolved"),
            "a bare E1 ref does not resolve, which is why inventing it was wrong"
        );
    }

    #[test]
    fn the_narrative_from_an_empty_run_stays_a_plain_message() {
        let narrative = generate_narrative(
            &[],
            &crate::facts::Facts::new(Vec::new()),
            &crate::config::AiConfig::default(),
        );
        assert!(narrative.failure.is_none());
        assert!(!narrative.summary.is_empty());
    }
}

#[cfg(test)]
mod model_picker_tests {
    //! `ai models` retry policy for the writer: the pure decision under the
    //! picker loop. No terminal, network or filesystem is involved, so these
    //! tests are deterministic.
    use super::*;

    /// A model that answered stops the loop: the choice is saved, not retried.
    #[test]
    fn an_answered_probe_selects_the_model() {
        assert!(matches!(
            writer_probe_outcome("writer-model-a", true),
            WriterProbeOutcome::Chosen
        ));
    }

    /// A silent model sends the picker round again with a message that names
    /// the model, explains what happened and how to leave.
    #[test]
    fn a_silent_probe_retries_and_explains_itself() {
        match writer_probe_outcome("writer-model-b", false) {
            WriterProbeOutcome::Retry(message) => {
                assert!(
                    message.contains("writer-model-b"),
                    "name the model that failed: {}",
                    message
                );
                assert!(
                    message.contains("did not answer"),
                    "explain the probe failure: {}",
                    message
                );
                assert!(
                    message.contains("Esc"),
                    "tell the owner the picker can be cancelled: {}",
                    message
                );
                assert!(
                    message.contains("nothing was saved"),
                    "promise that no config write happened: {}",
                    message
                );
            }
            WriterProbeOutcome::Chosen => panic!("a failed probe must not select the model"),
        }
    }
}

#[cfg(test)]
mod model_save_tests {
    //! `save_writer_model`: format-preserving config writes for `ai models`
    //! (the enrich role), mirroring the reviewer's save in review_ai.rs.
    use super::*;

    fn temp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "portfolio-writer-cfg-{}-{}",
            std::process::id(),
            name
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("config.toml")
    }

    #[test]
    fn saves_the_ai_model_and_keeps_the_review_section() {
        let path = temp("preserve");
        std::fs::write(
            &path,
            r#"# my config
active_days = 30

[ai]
model = ""
base_url = "https://api.example.com/v1"

[review]
model = "reviewer-model-b"
deny_terms = ["private-word"]
"#,
        )
        .unwrap();

        save_writer_model(&path, "writer-model-c").unwrap();

        let written = std::fs::read_to_string(&path).unwrap();
        assert!(written.contains("# my config"), "comment survives");
        assert!(
            written.contains(r#"model = "reviewer-model-b""#),
            "the review model survives"
        );
        assert!(
            written.contains(r#"deny_terms = ["private-word"]"#),
            "unknown keys survive"
        );
        assert!(
            written.contains(r#"model = "writer-model-c""#),
            "the new writer model is written"
        );
    }

    #[test]
    fn creates_the_ai_table_when_absent() {
        let path = temp("no-ai");
        std::fs::write(&path, "active_days = 30\n").unwrap();

        save_writer_model(&path, "writer-x").unwrap();

        let written = std::fs::read_to_string(&path).unwrap();
        assert!(written.contains("[ai]"), "ai table created");
        assert!(written.contains(r#"model = "writer-x""#));
    }

    #[test]
    fn reports_invalid_toml_without_writing() {
        let path = temp("invalid");
        std::fs::write(&path, "not toml =").unwrap();
        let before = std::fs::read_to_string(&path).unwrap();

        let error = save_writer_model(&path, "writer-x").unwrap_err();
        assert!(
            error.to_string().contains("Failed to parse config"),
            "got: {}",
            error
        );
        assert_eq!(std::fs::read_to_string(&path).unwrap(), before);
    }
}
