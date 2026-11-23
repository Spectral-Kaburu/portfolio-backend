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
    review: Option<&ReviewContext<'_>>,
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
    let result = validate_ai_response_with_retry(client, request, &content, config, review)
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
    review: Option<&ReviewContext<'_>>,
) -> Result<AiReviewResult> {
    // First attempt. The context-bearing validator is used whenever the caller
    // supplied the draft text, so gates run on the first reply rather than only
    // after a repair.
    let first = match review {
        Some(ctx) => validate_ai_response_with_context(
            response,
            ctx.overview,
            ctx.claims,
            ctx.project_name,
            ctx.max_overview_chars,
        ),
        None => validate_ai_response(response),
    };

    match first {
        Ok(result) if !result.failed => Ok(result),
        Ok(result) => {
            // Failed validation but parsed - try repair
            repair_and_retry(
                client,
                request,
                config,
                review,
                &result.failure_reason.unwrap_or_default(),
            )
        }
        Err(_) => {
            // Parse failed - try repair
            repair_and_retry(
                client,
                request,
                config,
                review,
                "Failed to parse JSON response",
            )
        }
    }
}

/// Attempt to repair a failed response by asking the model to fix it.
fn repair_and_retry(
    client: &HttpChatClient,
    original_request: &ChatRequest,
    _config: &AiConfig,
    review: Option<&ReviewContext<'_>>,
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

    // The repaired reply goes through the same gates, with the same context:
    // a repair must not be a way around them.
    match review {
        Some(ctx) => validate_ai_response_with_context(
            &content,
            ctx.overview,
            ctx.claims,
            ctx.project_name,
            ctx.max_overview_chars,
        ),
        None => validate_ai_response(&content),
    }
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

/// Validate an AI response against the draft text the reviewer was shown.
///
/// This is the gate-bearing entry point: with only the response, flags that
/// invent phrases and suggestions that add facts cannot be detected, so
/// production code calls this one with the project's own text.
pub fn validate_ai_response_with_context(
    response: &str,
    overview: &str,
    claims: &[String],
    project_name: &str,
    max_overview_chars: usize,
) -> Result<AiReviewResult> {
    let json_str = extract_json(response)?;
    let mut result: AiReviewResult =
        serde_json::from_str(&json_str).context("Failed to parse AI review JSON")?;

    validate_structure_with(
        &mut result,
        Some(&ReviewContext {
            overview,
            claims,
            project_name,
            max_overview_chars,
        }),
    )?;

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
    validate_structure_with(result, None)
}

/// The full gate set from the M3 spec, given the text the reviewer saw.
///
/// `overview`, `claims`, `project_name` and `max_overview_chars` come from the
/// draft entry under review; they are what "appears literally in the text" and
/// "adds no facts" are checked against. Passing `None` disables only the gates
/// that need that context, which is what the public one-argument wrapper does.
fn validate_structure_with(
    result: &mut AiReviewResult,
    context: Option<&ReviewContext<'_>>,
) -> Result<()> {
    // Validate overall
    if result.overall != "ok" && result.overall != "needs_attention" {
        result.overall = "needs_attention".to_string();
    }

    // --- Gate 1: exactly one verdict per claim, indices in range, reason <= 160 chars.
    if let Some(ctx) = context {
        let claim_count = ctx.claims.len();
        let mut seen = std::collections::HashSet::new();
        for verdict in &result.claims {
            if verdict.index >= claim_count {
                anyhow::bail!(
                    "AI returned a verdict for claim index {}, but the project has {} claim(s)",
                    verdict.index,
                    claim_count
                );
            }
            if !seen.insert(verdict.index) {
                anyhow::bail!(
                    "AI returned more than one verdict for claim index {}",
                    verdict.index
                );
            }
        }
        // Every claim needs a verdict: a missing one is a real gap, not something
        // to fill in with a guess.
        for i in 0..claim_count {
            if !seen.contains(&i) {
                anyhow::bail!("AI returned no verdict for claim index {}", i);
            }
        }
    }

    // --- Validate each claim verdict: reason at most 160 characters.
    for verdict in &mut result.claims {
        match verdict.verdict {
            Verdict::Supported | Verdict::Partial | Verdict::Unsupported => {}
        }
        // RUST NOTE: truncate() on a String works on BYTES, so a cut inside a
        // multi-byte character would panic. Char-boundary truncation cannot.
        if verdict.reason.chars().count() > 160 {
            let cut = verdict
                .reason
                .char_indices()
                .nth(160)
                .map(|(i, _)| i)
                .unwrap_or(verdict.reason.len());
            verdict.reason.truncate(cut);
            verdict.reason.push_str("...");
        }
    }

    // --- Gate 2: a jargon or private phrase must literally appear in the text.
    // A phrase the model invented cannot be flagged; dropping it is what stops
    // invented flags from reaching the owner.
    if let Some(ctx) = context {
        result
            .jargon
            .retain(|flag| phrase_appears(&flag.phrase, ctx));
        result
            .private
            .retain(|flag| phrase_appears(&flag.phrase, ctx));
    }

    // --- Gate 4: `overall` is needs_attention if any claim is unsupported or
    // any private phrase was flagged, whatever the model said.
    let has_private_flag = !result.private.is_empty();
    let has_unsupported = result
        .claims
        .iter()
        .any(|v| v.verdict == Verdict::Unsupported);
    if has_private_flag || has_unsupported {
        result.overall = "needs_attention".to_string();
    }

    // --- Validate jargon phrases
    for flag in &mut result.jargon {
        if flag.plain.is_empty() {
            flag.plain = "technical term".to_string();
        }
    }

    // --- Validate private phrases
    for flag in &mut result.private {
        if flag.why.is_empty() {
            flag.why = "Potentially private".to_string();
        }
    }

    // --- Gate 3: suggested_overview must pass the lint, fit, and add no facts.
    if let Some(suggestion) = result.suggested_overview.clone() {
        let mut rejected = false;

        if suggestion.is_empty() {
            result.suggested_overview = None;
            return Ok(());
        }

        if let Some(ctx) = context {
            // Prose lint: the suggestion is prose that will be published, so it
            // must not carry a hash, a path, a URL or an email.
            if !crate::review_checks::prose_lint_checks(&suggestion, "suggested_overview")
                .is_empty()
            {
                rejected = true;
            }
            if suggestion.chars().count() > ctx.max_overview_chars {
                rejected = true;
            }
            // No new facts: every digit sequence and every capitalized word must
            // already appear in the overview, the claims or the project name.
            if !check_suggestion_facts(&suggestion, ctx.overview, ctx.claims, ctx.project_name) {
                rejected = true;
            }
        }

        if rejected {
            result.suggested_overview = None;
            result.suggestion_rejected = true;
        }
    }

    Ok(())
}

/// The draft text the reviewer was shown, used to reject flags and suggestions
/// that reference facts the text does not contain.
///
/// Public because `review_checks::run_review` is what builds it: the caller
/// knows the project, this module only needs the values.
pub struct ReviewContext<'a> {
    pub overview: &'a str,
    pub claims: &'a [String],
    pub project_name: &'a str,
    pub max_overview_chars: usize,
}

/// True when `phrase` appears literally in the overview or one of the claims.
///
/// Case-insensitive and on word boundaries, per the spec's matching rule. A
/// phrase the model produced as a fragment (say "API" when the text says
/// "APIs") does not count as appearing.
fn phrase_appears(phrase: &str, ctx: &ReviewContext<'_>) -> bool {
    if phrase.trim().is_empty() {
        return false;
    }

    // Build the patterns lazily: this runs once per flagged phrase, so the
    // compile cost is paid only when there is something to check.
    let escaped = regex::escape(phrase.trim());
    let Ok(re) = regex::Regex::new(&format!(r"(?i)\b{}\b", escaped)) else {
        return false;
    };

    if re.is_match(ctx.overview) {
        return true;
    }
    ctx.claims.iter().any(|c| re.is_match(c))
}

/// Check if suggestion adds new facts.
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
    use crate::model::{ClaimVerdict, Verdict};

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
            suggestion_rejected: false,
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
            suggestion_rejected: false,
        };
        validate_structure(&mut result).unwrap();
        assert_eq!(result.claims[0].verdict, Verdict::Unsupported);
    }

    // ---- Gate 1: one verdict per claim, indices in range, reason <= 160 chars.

    fn ctx<'a>(
        overview: &'a str,
        claims: &'a [String],
        name: &'a str,
        max: usize,
    ) -> ReviewContext<'a> {
        ReviewContext {
            overview,
            claims,
            project_name: name,
            max_overview_chars: max,
        }
    }

    fn guard(response: &str, ctx: &ReviewContext<'_>) -> Result<AiReviewResult> {
        let mut result: AiReviewResult = serde_json::from_str(response).unwrap();
        validate_structure_with(&mut result, Some(ctx))?;
        Ok(result)
    }

    #[test]
    fn gate_index_out_of_range_is_rejected() {
        let claims = vec!["One claim".to_string()];
        let context = ctx("An overview", &claims, "Proj", 700);
        let response = r#"{"claims":[{"index":7,"verdict":"supported","reason":"fine"}],
            "jargon":[],"private":[],"suggested_overview":null,"overall":"ok"}"#;

        let err = guard(response, &context).unwrap_err().to_string();
        assert!(
            err.contains("index 7"),
            "error names the bad index: {}",
            err
        );
    }

    #[test]
    fn gate_missing_verdict_for_a_claim_is_rejected() {
        let claims = vec!["First".to_string(), "Second".to_string()];
        let context = ctx("An overview", &claims, "Proj", 700);
        let response = r#"{"claims":[{"index":0,"verdict":"supported","reason":"fine"}],
            "jargon":[],"private":[],"suggested_overview":null,"overall":"ok"}"#;

        let err = guard(response, &context).unwrap_err().to_string();
        assert!(err.contains("no verdict for claim index 1"), "err: {}", err);
    }

    #[test]
    fn gate_duplicate_verdict_for_one_claim_is_rejected() {
        let claims = vec!["Only claim".to_string()];
        let context = ctx("An overview", &claims, "Proj", 700);
        let response = r#"{"claims":[{"index":0,"verdict":"supported","reason":"ok"},
            {"index":0,"verdict":"unsupported","reason":"no"}],
            "jargon":[],"private":[],"suggested_overview":null,"overall":"ok"}"#;

        let err = guard(response, &context).unwrap_err().to_string();
        assert!(err.contains("more than one verdict"), "err: {}", err);
    }

    #[test]
    fn gate_over_length_reason_is_truncated() {
        let claims = vec!["Only claim".to_string()];
        let context = ctx("An overview", &claims, "Proj", 700);
        let long = "x".repeat(400);
        let response = format!(
            r#"{{"claims":[{{"index":0,"verdict":"supported","reason":"{}"}}],
               "jargon":[],"private":[],"suggested_overview":null,"overall":"ok"}}"#,
            long
        );

        let result = guard(&response, &context).unwrap();
        assert!(result.claims[0].reason.chars().count() <= 163);
        assert!(result.claims[0].reason.ends_with("..."));
    }

    // ---- Gate 2: a flag must appear literally, or it is dropped.

    #[test]
    fn gate_invented_jargon_phrase_is_dropped() {
        let claims = vec!["Renames files in a folder".to_string()];
        let context = ctx("Renames files in a folder", &claims, "Folder Tool", 700);
        let response = r#"{"claims":[{"index":0,"verdict":"supported","reason":"fine"}],
            "jargon":[{"phrase":"middleware","plain":"connector"}],
            "private":[],"suggested_overview":null,"overall":"ok"}"#;

        let result = guard(response, &context).unwrap();
        assert!(result.jargon.is_empty(), "invented jargon must be dropped");
    }

    #[test]
    fn gate_invented_private_phrase_is_dropped() {
        let claims = vec!["Renames files in a folder".to_string()];
        let context = ctx("Renames files in a folder", &claims, "Folder Tool", 700);
        let response = r#"{"claims":[{"index":0,"verdict":"supported","reason":"fine"}],
            "jargon":[],"private":[{"phrase":"Acme Corp","why":"employer"}],
            "suggested_overview":null,"overall":"ok"}"#;

        let result = guard(response, &context).unwrap();
        assert!(
            result.private.is_empty(),
            "invented private flag must be dropped"
        );
    }

    #[test]
    fn gate_present_jargon_phrase_survives() {
        let claims = vec!["Added a regex helper".to_string()];
        let context = ctx("Built a small regex tool", &claims, "Regex Tool", 700);
        let response = r#"{"claims":[{"index":0,"verdict":"supported","reason":"fine"}],
            "jargon":[{"phrase":"regex","plain":"pattern matching"}],
            "private":[],"suggested_overview":null,"overall":"ok"}"#;

        let result = guard(response, &context).unwrap();
        assert_eq!(
            result.jargon.len(),
            1,
            "a phrase present in the text survives"
        );
    }

    // ---- Gate 3: suggested_overview must lint-clean, fit, and add no facts.

    #[test]
    fn gate_suggestion_adding_a_number_is_rejected() {
        let claims = vec!["Added endpoints".to_string()];
        let context = ctx("Built a REST API", &claims, "MyProject", 700);
        let response = r#"{"claims":[{"index":0,"verdict":"supported","reason":"fine"}],
            "jargon":[],"private":[],"suggested_overview":"Built 10 endpoints","overall":"ok"}"#;

        let result = guard(response, &context).unwrap();
        assert!(result.suggested_overview.is_none());
        assert!(result.suggestion_rejected, "rejection must be recorded");
    }

    #[test]
    fn gate_suggestion_adding_a_capitalized_word_is_rejected() {
        let claims = vec!["Added endpoints".to_string()];
        let context = ctx("Built an API", &claims, "MyProject", 700);
        let response = r#"{"claims":[{"index":0,"verdict":"supported","reason":"fine"}],
            "jargon":[],"private":[],"suggested_overview":"Built a Database","overall":"ok"}"#;

        let result = guard(response, &context).unwrap();
        assert!(result.suggested_overview.is_none());
        assert!(result.suggestion_rejected);
    }

    #[test]
    fn gate_suggestion_failing_the_lint_is_rejected() {
        let claims = vec!["Added endpoints".to_string()];
        let context = ctx("Built an API", &claims, "MyProject", 700);
        // Contains a 7+ char hex string, which the prose lint treats as a leak.
        let response = r#"{"claims":[{"index":0,"verdict":"supported","reason":"fine"}],
            "jargon":[],"private":[],
            "suggested_overview":"Built an API using deadbeef","overall":"ok"}"#;

        let result = guard(response, &context).unwrap();
        assert!(result.suggested_overview.is_none());
        assert!(result.suggestion_rejected);
    }

    #[test]
    fn gate_suggestion_too_long_is_rejected() {
        let claims = vec!["Added endpoints".to_string()];
        let context = ctx("Built an API", &claims, "MyProject", 20);
        let response = r#"{"claims":[{"index":0,"verdict":"supported","reason":"fine"}],
            "jargon":[],"private":[],
            "suggested_overview":"Built an API with far more words than the cap allows","overall":"ok"}"#;

        let result = guard(response, &context).unwrap();
        assert!(result.suggested_overview.is_none());
        assert!(result.suggestion_rejected);
    }

    #[test]
    fn gate_clean_suggestion_is_kept_and_not_marked_rejected() {
        let claims = vec!["Added endpoints".to_string()];
        let context = ctx("Built an API", &claims, "MyProject", 700);
        let response = r#"{"claims":[{"index":0,"verdict":"supported","reason":"fine"}],
            "jargon":[],"private":[],
            "suggested_overview":"Built an API with endpoints","overall":"ok"}"#;

        let result = guard(response, &context).unwrap();
        assert_eq!(
            result.suggested_overview.as_deref(),
            Some("Built an API with endpoints")
        );
        assert!(!result.suggestion_rejected);
    }

    // ---- Gate 4: overall is forced by unsupported claims and private flags.

    #[test]
    fn gate_overall_forced_to_needs_attention_on_unsupported() {
        let claims = vec!["Only claim".to_string()];
        let context = ctx("An overview", &claims, "Proj", 700);
        let response = r#"{"claims":[{"index":0,"verdict":"unsupported","reason":"no evidence"}],
            "jargon":[],"private":[],"suggested_overview":null,"overall":"ok"}"#;

        let result = guard(response, &context).unwrap();
        assert_eq!(result.overall, "needs_attention");
    }

    #[test]
    fn gate_overall_forced_to_needs_attention_on_private_flag() {
        let claims = vec!["Works on Acme tools".to_string()];
        let context = ctx("Built tooling", &claims, "Proj", 700);
        let response = r#"{"claims":[{"index":0,"verdict":"supported","reason":"fine"}],
            "jargon":[],"private":[{"phrase":"Acme","why":"employer"}],
            "suggested_overview":null,"overall":"ok"}"#;

        let result = guard(response, &context).unwrap();
        assert_eq!(result.overall, "needs_attention");
    }

    #[test]
    fn gate_ok_overall_survives_when_nothing_forces_it() {
        let claims = vec!["Only claim".to_string()];
        let context = ctx("An overview", &claims, "Proj", 700);
        let response = r#"{"claims":[{"index":0,"verdict":"supported","reason":"fine"}],
            "jargon":[],"private":[],"suggested_overview":null,"overall":"ok"}"#;

        let result = guard(response, &context).unwrap();
        assert_eq!(result.overall, "ok");
    }

    #[test]
    fn context_bearing_validator_is_the_public_entry_point() {
        let claims = vec!["Only claim".to_string()];
        let response = r#"{"claims":[{"index":0,"verdict":"supported","reason":"fine"}],
            "jargon":[],"private":[],"suggested_overview":null,"overall":"ok"}"#;

        let result =
            validate_ai_response_with_context(response, "An overview", &claims, "Proj", 700)
                .unwrap();
        assert_eq!(result.overall, "ok");
        assert!(!result.failed);
    }
}
