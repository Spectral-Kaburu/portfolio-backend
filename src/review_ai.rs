//! Review AI module - AI reviewer for M3.

use crate::ai_client::{ChatMessage, ChatRequest, HttpChatClient};
use crate::cache::Cache;
use crate::config::{AiConfig, ReviewConfig};
use crate::model::{AiReviewResult, ReviewCheck, Verdict};
use anyhow::{Context, Result};
use std::path::Path;

/// Run AI models command for review role.
pub fn run_ai_models_review(config: &crate::config::Config) -> Result<()> {
    let client = HttpChatClient::new(&config.ai)?;

    // Use the sync version for CLI commands
    let models = client.list_models_sync().context("Failed to list models")?;

    println!("Available models:");
    for model in &models {
        println!("  {}", model);
    }

    // Probe the first model or a reasonable default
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

/// Build reviewer request for a project.
pub fn build_reviewer_request(
    project_overview: &str,
    claims: &[String],
    evidence_texts: &[String],
    code_flags: &[ReviewCheck],
    config: &ReviewConfig,
) -> ChatRequest {
    let mut messages = vec![ChatMessage {
        role: "system".to_string(),
        content: build_system_prompt(config),
    }];

    let user_content = build_user_content(project_overview, claims, evidence_texts, code_flags);
    messages.push(ChatMessage {
        role: "user".to_string(),
        content: user_content,
    });

    ChatRequest {
        model: config.model.clone(),
        messages,
        temperature: 0.2,
        max_tokens: 1500,
    }
}

fn build_system_prompt(config: &ReviewConfig) -> String {
    let jargon_list = config.jargon_terms.join(", ");
    format!(
        r#"You are an editor checking portfolio copy for a student developer's site.
For each claim, decide whether its evidence text supports it.
List jargon with plain alternatives. Known jargon terms: {}.
List private-looking phrases (personal names, employers, client names, course codes, internal hostnames).
Optionally suggest a plainer overview using only facts already in the claims.
Reply with JSON only in this exact format:
{{
  "claims": [{{"index": 0, "verdict": "supported|partial|unsupported", "reason": "one short sentence"}}],
  "jargon": [{{"phrase": "string", "plain": "plain wording"}}],
  "private": [{{"phrase": "string", "why": "short reason"}}],
  "suggested_overview": "string or null",
  "overall": "ok|needs_attention"
}}
No extra text, no code fences."#,
        jargon_list
    )
}

fn build_user_content(
    project_overview: &str,
    claims: &[String],
    evidence_texts: &[String],
    code_flags: &[ReviewCheck],
) -> String {
    let mut redaction_count = 0usize;

    // RUST NOTE: every piece of user content passes through `redact` before
    // it is joined, so a leak in any one field never reaches the model.
    let overview = crate::redact::redact(project_overview);
    redaction_count += overview.count;

    let mut parts = vec![
        "OVERVIEW:".to_string(),
        overview.text,
        "".to_string(),
        "CLAIMS:".to_string(),
    ];
    for (i, claim) in claims.iter().enumerate() {
        let claim_text = crate::redact::redact(claim);
        redaction_count += claim_text.count;
        parts.push(format!("{}: {}", i, claim_text.text));
    }
    parts.push("".to_string());
    parts.push("EVIDENCE:".to_string());
    for (i, evidence) in evidence_texts.iter().enumerate() {
        let evidence_text = crate::redact::redact(evidence);
        redaction_count += evidence_text.count;
        parts.push(format!("E{}: {}", i + 1, evidence_text.text));
    }
    parts.push("".to_string());

    if !code_flags.is_empty() {
        parts.push("CODE_FLAGS:".to_string());
        for flag in code_flags {
            let message = crate::redact::redact(&flag.message);
            redaction_count += message.count;
            parts.push(format!(
                "- {} ({:?}) : {}",
                flag.code, flag.severity, message.text
            ));
        }
    }

    if redaction_count > 0 {
        eprintln!(
            "Redacted {} sensitive pattern(s) from reviewer request content",
            redaction_count
        );
    }

    parts.join("\n")
}

/// Call reviewer with caching.
pub fn call_reviewer(
    client: &HttpChatClient,
    request: &ChatRequest,
    cache_key: &str,
    config: &AiConfig,
    force: bool,
) -> Result<AiReviewResult> {
    // Try cache first (unless force)
    #[allow(clippy::collapsible_if)]
    if !force {
        if let Ok(cache) = Cache::new(Path::new("data/cache")) {
            if let Some(entry) = cache.get(cache_key) {
                if entry.hit {
                    if let Ok(result) = serde_json::from_str::<AiReviewResult>(&entry.output) {
                        return Ok(result);
                    }
                }
            }
        }
    }

    // Call the API
    let response = client
        .chat_sync(request)
        .context("Reviewer API call failed")?;

    // Extract content from response
    let content = response
        .choices
        .first()
        .map(|c| c.message.content.clone())
        .unwrap_or_default();

    // Validate and possibly repair
    let result = validate_ai_response_with_retry(client, request, &content, config)
        .context("AI reviewer validation failed")?;

    // Cache the result
    if let Ok(mut cache) = Cache::new(Path::new("data/cache")) {
        let entry = crate::cache::CacheEntry {
            output: serde_json::to_string(&result).context("Failed to serialize cache entry")?,
            hit: false,
        };
        let _ = cache.set(cache_key.to_string(), entry);
    }

    Ok(result)
}

/// Validate AI response with one repair retry.
fn validate_ai_response_with_retry(
    client: &HttpChatClient,
    request: &ChatRequest,
    response: &str,
    config: &AiConfig,
) -> Result<AiReviewResult> {
    // First attempt
    match validate_ai_response(response) {
        Ok(result) if !result.failed => Ok(result),
        Ok(result) => {
            // Failed validation but parsed - try repair
            repair_and_retry(
                client,
                request,
                config,
                &result.failure_reason.unwrap_or_default(),
            )
        }
        Err(_) => {
            // Parse failed - try repair
            repair_and_retry(client, request, config, "Failed to parse JSON response")
        }
    }
}

/// Attempt to repair a failed response by asking the model to fix it.
fn repair_and_retry(
    client: &HttpChatClient,
    original_request: &ChatRequest,
    _config: &AiConfig,
    error_reason: &str,
) -> Result<AiReviewResult> {
    let mut repair_request = original_request.clone();
    repair_request.messages.push(ChatMessage {
        role: "assistant".to_string(),
        content: "INVALID RESPONSE".to_string(),
    });
    repair_request.messages.push(ChatMessage {
        role: "user".to_string(),
        content: format!(
            "Your previous response was invalid: {}. Reply with ONLY the JSON object, no code fences, no extra text.",
            error_reason
        ),
    });

    let response = client
        .chat_sync(&repair_request)
        .context("Repair retry failed")?;

    let content = response
        .choices
        .first()
        .map(|c| c.message.content.clone())
        .unwrap_or_default();

    validate_ai_response(&content)
}

/// Validate AI response.
pub fn validate_ai_response(response: &str) -> Result<AiReviewResult> {
    // Tolerant extraction: find JSON object in response
    let json_str = extract_json(response)?;

    // Parse typed
    let mut result: AiReviewResult =
        serde_json::from_str(&json_str).context("Failed to parse AI review JSON")?;

    // Validate structure
    validate_structure(&mut result)?;

    Ok(result)
}

fn extract_json(response: &str) -> Result<String> {
    // Try to find JSON object in the response
    let trimmed = response.trim();

    // If wrapped in code fences, extract
    if trimmed.starts_with("```") {
        let start = trimmed.find('{');
        let end = trimmed.rfind('}');
        if let (Some(s), Some(e)) = (start, end) {
            return Ok(trimmed[s..=e].to_string());
        }
    }

    // If starts with {, find matching }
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

    // Fallback: return as-is
    Ok(trimmed.to_string())
}

fn validate_structure(result: &mut AiReviewResult) -> Result<()> {
    // Validate overall
    if result.overall != "ok" && result.overall != "needs_attention" {
        result.overall = "needs_attention".to_string();
    }

    // Validate each claim verdict
    for verdict in &mut result.claims {
        match verdict.verdict {
            Verdict::Supported | Verdict::Partial | Verdict::Unsupported => {}
        }
        if verdict.reason.len() > 160 {
            verdict.reason.truncate(160);
        }
    }

    // Validate jargon phrases
    for flag in &mut result.jargon {
        if flag.plain.is_empty() {
            flag.plain = "technical term".to_string();
        }
    }

    // Validate private phrases
    for flag in &mut result.private {
        if flag.why.is_empty() {
            flag.why = "Potentially private".to_string();
        }
    }

    // Validate suggested_overview
    if let Some(ref suggestion) = result.suggested_overview
        && suggestion.is_empty()
    {
        result.suggested_overview = None;
    }

    Ok(())
}

/// Check if suggestion adds new facts.
#[allow(dead_code)]
pub fn check_suggestion_facts(
    suggestion: &str,
    original_overview: &str,
    claims: &[String],
    project_name: &str,
) -> bool {
    // Extract all "facts" from suggestion: digit sequences and capitalized words
    let suggestion_facts = extract_facts(suggestion);
    let allowed_facts = extract_allowed_facts(original_overview, claims, project_name);

    // Every fact in suggestion must appear in allowed facts
    for fact in &suggestion_facts {
        if !allowed_facts.contains(fact) {
            return false;
        }
    }
    true
}

#[allow(dead_code)]
fn extract_facts(text: &str) -> Vec<String> {
    let mut facts = Vec::new();
    let words: Vec<&str> = text.split_whitespace().collect();

    for word in words {
        let core = word.trim_matches(|c: char| !c.is_alphanumeric());
        if core.is_empty() {
            continue;
        }

        // Check if it's a digit sequence (2+ digits or with unit)
        if core.chars().all(|c| c.is_ascii_digit()) && core.len() >= 2 {
            facts.push(core.to_lowercase());
        } else if core.len() >= 2
            && core.chars().next().unwrap().is_ascii_digit()
            && core.chars().any(|c| c.is_ascii_alphabetic())
        {
            // Has digits and letters (like "5MB")
            facts.push(core.to_lowercase());
        }

        // Check if it's a capitalized word (3+ letters, not at sentence start)
        if core.len() >= 3
            && core.chars().next().unwrap().is_ascii_uppercase()
            && core.chars().all(|c| c.is_ascii_alphabetic())
        {
            facts.push(core.to_lowercase());
        }
    }

    facts
}

#[allow(dead_code)]
fn extract_allowed_facts(
    original_overview: &str,
    claims: &[String],
    project_name: &str,
) -> std::collections::HashSet<String> {
    let mut allowed = std::collections::HashSet::new();

    // Add facts from project name
    for word in project_name.split_whitespace() {
        let core = word.trim_matches(|c: char| !c.is_alphanumeric());
        if !core.is_empty() {
            allowed.insert(core.to_lowercase());
        }
    }

    // Add facts from original overview
    for fact in extract_facts(original_overview) {
        allowed.insert(fact);
    }

    // Add facts from claims
    for claim in claims {
        for fact in extract_facts(claim) {
            allowed.insert(fact);
        }
    }

    allowed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{ClaimVerdict, JargonFlag, PrivateFlag, ReviewCheck, Severity, Verdict};

    #[test]
    fn test_check_suggestion_facts_allows_existing() {
        let overview = "Built a REST API with 5 endpoints";
        let claims = vec!["Added 5 endpoints".to_string()];
        let project = "MyProject";

        assert!(check_suggestion_facts(
            "Built a REST API",
            overview,
            &claims,
            project
        ));
        assert!(check_suggestion_facts(
            "5 endpoints",
            overview,
            &claims,
            project
        ));
    }

    #[test]
    fn test_check_suggestion_facts_rejects_new_number() {
        let overview = "Built a REST API";
        let claims = vec!["Added endpoints".to_string()];
        let project = "MyProject";

        assert!(!check_suggestion_facts(
            "Built 10 endpoints",
            overview,
            &claims,
            project
        ));
    }

    #[test]
    fn test_check_suggestion_facts_rejects_new_capitalized() {
        let overview = "Built an API";
        let claims = vec!["Added endpoints".to_string()];
        let project = "MyProject";

        assert!(!check_suggestion_facts(
            "Built a Database",
            overview,
            &claims,
            project
        ));
    }

    #[test]
    fn test_extract_json_from_code_fence() {
        let response = r#"```json
{"claims": [], "jargon": [], "private": [], "suggested_overview": null, "overall": "ok"}
```"#;
        let extracted = extract_json(response).unwrap();
        assert!(extracted.starts_with('{'));
        assert!(extracted.ends_with('}'));
    }

    #[test]
    fn test_extract_json_plain() {
        let response = r#"{"claims": [], "jargon": [], "private": [], "suggested_overview": null, "overall": "ok"}"#;
        let extracted = extract_json(response).unwrap();
        assert_eq!(extracted, response);
    }

    #[test]
    fn test_validate_structure_fixes_overall() {
        let mut result = AiReviewResult {
            claims: vec![],
            jargon: vec![],
            private: vec![],
            suggested_overview: None,
            overall: "invalid".to_string(),
            failed: false,
            failure_reason: None,
        };
        validate_structure(&mut result).unwrap();
        assert_eq!(result.overall, "needs_attention");
    }

    #[test]
    fn test_validate_structure_fixes_verdict() {
        let mut result = AiReviewResult {
            claims: vec![ClaimVerdict {
                index: 0,
                verdict: Verdict::Unsupported,
                reason: "test".to_string(),
            }],
            jargon: vec![],
            private: vec![],
            suggested_overview: None,
            overall: "ok".to_string(),
            failed: false,
            failure_reason: None,
        };
        validate_structure(&mut result).unwrap();
        assert_eq!(result.claims[0].verdict, Verdict::Unsupported);
    }
}
