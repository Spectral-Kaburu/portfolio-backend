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

    // Build digest for all projects
    let _digest = build_digest(&facts, active_days, ai_config.digest_max_bytes)
        .map_err(|e| anyhow::anyhow!("Failed to build digest: {}", e))?;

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

        let project_digest = build_project_digest(project, active_days);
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

    ChatRequest {
        model: config.model.clone(),
        messages,
        temperature: config.temperature,
        max_tokens: config.max_tokens,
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

    // Validate evidence: each claim must have at least one evidence ref
    for claim in &enrichment.claims {
        if claim.evidence.is_empty() {
            enrichment.failure = Some("Claim missing evidence".to_string());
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

/// Run AI models command for enrich role.
pub fn run_ai_models_enrich(config: &crate::config::Config) -> Result<()> {
    let client = HttpChatClient::new(&config.ai)?;
    let models = client.list_models_sync().context("Failed to list models")?;

    println!("Available models:");
    for model in &models {
        println!("  {}", model);
    }

    if let Some(probe_model) = models.first() {
        println!("\nProbing model: {}", probe_model);
        let test_request = ChatRequest {
            model: probe_model.clone(),
            messages: vec![ChatMessage {
                role: "user".to_string(),
                content: "test".to_string(),
            }],
            temperature: 0.2,
            max_tokens: 10,
        };

        match client.chat_sync(&test_request) {
            Ok(_) => {
                println!("Probe successful");
            }
            Err(e) => {
                println!("Probe failed: {}", e);
            }
        }
    }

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
