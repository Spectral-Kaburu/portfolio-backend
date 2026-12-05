//! Review AI module - AI reviewer for M3.

use crate::ai_client::{ChatMessage, ChatRequest, HttpChatClient};
use crate::cache::Cache;
use crate::config::{AiConfig, ReviewConfig};
use crate::model::{AiReviewResult, ReviewCheck, Verdict};
use anyhow::{Context, Result};
use std::path::Path;

/// What the picker loop does once a probe has finished.
///
/// RUST NOTE: the decision is a pure function on purpose. The retry policy is
/// the part worth testing, and this function has no terminal, no network and no
/// filesystem, so its tests are deterministic.
enum ReviewProbeOutcome {
    /// The model answered: save it to `[review] model` and stop asking.
    Chosen,
    /// The model stayed silent: say why, write nothing, and ask again.
    Retry(String),
}

/// Decide what a finished probe means for the review model.
fn review_probe_outcome(model: &str, answered: bool) -> ReviewProbeOutcome {
    if answered {
        ReviewProbeOutcome::Chosen
    } else {
        ReviewProbeOutcome::Retry(format!(
            "Model '{}' did not answer its probe. Pick another model below, or \
             press Esc to cancel — nothing was saved.",
            model
        ))
    }
}

/// Run AI models command for review role.
///
/// Lists the models the configured endpoint offers, lets the owner pick one,
/// probes it with a tiny request, and — only if the probe answers — saves the
/// choice to `[review] model` in `config.toml`.
///
/// The save is format-preserving (`toml_edit`), so comments, key order and
/// every other key in the file survive. Pick and probe repeat until a model
/// answers: a failed probe writes nothing, and the picker comes back so the
/// owner can try another model without restarting the command.
// RUST NOTE: `loop` here is not a busy wait — each pass blocks on the terminal
// or on the network. The two ways out are a saved model and a cancelled picker
// (`interact()` reports Esc as an error).
pub fn run_ai_models_review(config: &crate::config::Config, config_path: &Path) -> Result<()> {
    let client = HttpChatClient::new(&config.ai)?;

    // Use the sync version for CLI commands
    let models = client.list_models_sync().context("Failed to list models")?;

    if models.is_empty() {
        anyhow::bail!("The endpoint offered no models. Check `[ai] base_url` and your API key.");
    }

    println!("Available models:");
    for model in &models {
        let marker = if model == &config.review.model {
            " (current review model)"
        } else {
            ""
        };
        println!("  {}{}", model, marker);
    }

    loop {
        let selection = dialoguer::Select::with_theme(&dialoguer::theme::ColorfulTheme::default())
            .with_prompt("Pick the reviewer model")
            .items(&models)
            .default(0)
            .interact()
            .context("Model picker failed (is a terminal attached?)")?;

        let chosen = &models[selection];

        // The reviewer must not be the writer: the whole point is a second
        // opinion from a different family. Warn, but let the owner keep the
        // choice.
        if chosen == &config.ai.model {
            println!(
                "Note: this is the same model as `[ai] model`. A different model \
                 decorrelates blind spots; you can pass --allow-same-model to use it anyway."
            );
        }

        println!("\nProbing model: {}", chosen);
        let answered = probe_model(&client, chosen)?;
        println!("Probe: {}", if answered { "ok" } else { "no answer" });

        match review_probe_outcome(chosen, answered) {
            ReviewProbeOutcome::Chosen => {
                save_review_model(config_path, chosen)?;
                println!(
                    "Saved review model '{}' to {} ([review] model)",
                    chosen,
                    config_path.display()
                );
                return Ok(());
            }
            ReviewProbeOutcome::Retry(reason) => {
                // Nothing was written: the picker is shown again so the owner
                // can try another model without restarting the command.
                println!("{}", reason);
            }
        }
    }
}

/// Send the probe request the picker uses to decide a model works.
///
/// Small on purpose: the answer is checked for shape, not content, so the
/// cheapest request that proves the model responds is enough.
fn probe_model(client: &HttpChatClient, model: &str) -> Result<bool> {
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

/// Write `model` into `[review] model`, preserving the rest of the file.
///
/// RUST NOTE: a `toml_edit::DocumentMut` keeps the original whitespace and
/// comments; inserting a value through it rewrites only that key's line. A
/// `toml::to_string` round-trip would rebuild the document from the parsed
/// value and lose every comment and key order.
pub fn save_review_model(config_path: &Path, model: &str) -> Result<()> {
    let content = std::fs::read_to_string(config_path)
        .with_context(|| format!("Failed to read config from {}", config_path.display()))?;
    let mut document: toml_edit::DocumentMut = content.parse().with_context(|| {
        format!(
            "Failed to parse config from {} (check for a syntax error)",
            config_path.display()
        )
    })?;

    // Create an explicit `[review]` table when the file has none: a dotted
    // index would create one implicitly, which prints as `[review]`'s contents
    // without the header the owner expects to see.
    if !document.contains_key("review") {
        let mut table = toml_edit::Table::new();
        table.set_implicit(true);
        document["review"] = toml_edit::Item::Table(table);
    }

    document["review"]["model"] = toml_edit::value(model);

    std::fs::write(config_path, document.to_string())
        .with_context(|| format!("Failed to write config to {}", config_path.display()))?;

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

    let user_content = build_user_content(
        project_overview,
        claims,
        evidence_texts,
        code_flags,
        &config.deny_terms,
    );
    messages.push(ChatMessage {
        role: "user".to_string(),
        content: user_content,
    });

    // RUST NOTE: no token cap: `None` drops the field from the JSON body
    // (`skip_serializing_if`), so the model's own limit applies.
    ChatRequest {
        model: config.model.clone(),
        messages,
        temperature: 0.2,
        max_tokens: None,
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
    deny_terms: &[String],
) -> String {
    let mut redaction_count = 0usize;

    // RUST NOTE: `clean` applies the two redactions every outbound field needs:
    // `redact::redact` for key-like patterns and emails, then the deny terms,
    // which are the owner's private words. The deny list itself is never
    // printed or sent; only its effect on the text is observable.
    let clean = |text: &str, count: &mut usize| -> String {
        let after_patterns = crate::redact::redact(text);
        *count += after_patterns.count;
        deny_redact(&after_patterns.text, deny_terms, count)
    };

    // RUST NOTE: every piece of user content passes through `clean` before
    // it is joined, so a leak in any one field never reaches the model.
    let overview = clean(project_overview, &mut redaction_count);

    let mut parts = vec![
        "OVERVIEW:".to_string(),
        overview,
        "".to_string(),
        "CLAIMS:".to_string(),
    ];
    for (i, claim) in claims.iter().enumerate() {
        let claim_text = clean(claim, &mut redaction_count);
        parts.push(format!("{}: {}", i, claim_text));
    }
    parts.push("".to_string());
    parts.push("EVIDENCE:".to_string());
    for (i, evidence) in evidence_texts.iter().enumerate() {
        let evidence_text = clean(evidence, &mut redaction_count);
        parts.push(format!("E{}: {}", i + 1, evidence_text));
    }
    parts.push("".to_string());

    if !code_flags.is_empty() {
        parts.push("CODE_FLAGS:".to_string());
        for flag in code_flags {
            // The flag code names the check, never the offending text, so only
            // the message can carry a private word.
            let message = clean(&flag.message, &mut redaction_count);
            parts.push(format!(
                "- {} ({:?}) : {}",
                flag.code, flag.severity, message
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

/// Replace every deny term with a neutral marker.
///
/// Case-insensitive whole-word matching, the same rule the code checks use, so
/// "Acme" redacts "ACME Corp" and "acme's" but not "Acmeville". The marker
/// carries no information about the word it replaced.
fn deny_redact(text: &str, deny_terms: &[String], count: &mut usize) -> String {
    use crate::review_checks::word_boundary_regex;
    let mut out = text.to_string();
    for term in deny_terms {
        if term.trim().is_empty() {
            continue;
        }
        let Ok(re) = word_boundary_regex(term) else {
            continue;
        };
        let replaced: Vec<String> = re.find_iter(&out).map(|m| m.as_str().to_string()).collect();
        if replaced.is_empty() {
            continue;
        }
        *count += replaced.len();
        out = re.replace_all(&out, "[PRIVATE]").into_owned();
    }
    out
}

/// Call reviewer with caching.
///
/// `cache_dir` is an explicit path rather than a hard-coded `data/cache` so
/// the caller (which knows where the draft came from) keeps the cache beside
/// its own data, and so tests can point it at a temp directory.
pub fn call_reviewer(
    client: &HttpChatClient,
    request: &ChatRequest,
    cache_key: &str,
    config: &AiConfig,
    force: bool,
    review: Option<&ReviewContext<'_>>,
    cache_dir: &Path,
) -> Result<AiReviewResult> {
    // Try cache first (unless force)
    #[allow(clippy::collapsible_if)]
    if !force {
        if let Ok(cache) = Cache::new(cache_dir) {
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
    if let Ok(mut cache) = Cache::new(cache_dir) {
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
            // Failed validation but parsed - try repair. The reason is
            // normalised first: an already-flagged failure from a cache entry
            // or a structural gate can carry no reason, and the prompt below
            // would otherwise read "Your previous response was invalid: .".
            let reason = repair_reason(result.failure_reason.as_deref());
            repair_and_retry(client, request, config, review, &reason)
        }
        Err(error) => {
            // Parse failed - try repair. The typed error's message describes
            // what was wrong (an out-of-range verdict index, a truncated
            // object), which is far more actionable than a generic label.
            let reason = repair_reason(Some(&error.to_string()));
            repair_and_retry(client, request, config, review, &reason)
        }
    }
}

/// The reason a repair request tells the model it failed.
///
/// Never empty: the repair prompt reads "Your previous response was invalid:
/// {reason}", so an empty reason tells the model nothing about the problem it
/// is being asked to fix, and a whitespace-only reason is no better. The
/// fallback names the gate set rather than inventing a specific fault. The
/// reason is also capped, because a long error chain (a serde parse error
/// lists the offending line and column) wastes tokens without helping.
fn repair_reason(reason: Option<&str>) -> String {
    const MAX_REASON_CHARS: usize = 200;
    let raw = reason
        .map(str::trim)
        .filter(|r| !r.is_empty())
        .unwrap_or("Validation gates failed");
    if raw.chars().count() <= MAX_REASON_CHARS {
        return raw.to_string();
    }
    // RUST NOTE: truncate() cuts at a byte offset, which panics inside a
    // multi-byte character, so the cut is taken at a char boundary instead.
    let cut = raw
        .char_indices()
        .nth(MAX_REASON_CHARS)
        .map(|(i, _)| i)
        .unwrap_or(raw.len());
    format!("{}...", &raw[..cut])
}

/// Attempt to repair a failed response by asking the model to fix it.
fn repair_and_retry(
    client: &HttpChatClient,
    original_request: &ChatRequest,
    _config: &AiConfig,
    review: Option<&ReviewContext<'_>>,
    error_reason: &str,
) -> Result<AiReviewResult> {
    // Normalise here too, so the prompt can never carry an empty or blank
    // reason regardless of what the caller passes: the model is told what to
    // fix, and a blank "invalid: ." is a wasted retry.
    let reason = repair_reason(Some(error_reason));
    let mut repair_request = original_request.clone();
    repair_request.messages.push(ChatMessage {
        role: "assistant".to_string(),
        content: "INVALID RESPONSE".to_string(),
    });
    repair_request.messages.push(ChatMessage {
        role: "user".to_string(),
        content: format!(
            "Your previous response was invalid: {}. Reply with ONLY the JSON object, no code fences, no extra text.",
            reason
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

    // Code fences: take the first `{` to the last `}` inside them. The reply
    // may be exactly the fence plus its JSON, so the whole string is searched.
    if trimmed.starts_with("```") {
        let start = trimmed.find('{');
        let end = trimmed.rfind('}');
        if let (Some(s), Some(e)) = (start, end) {
            return Ok(trimmed[s..=e].to_string());
        }
    }

    // A leading `{` is the common case, and balanced-brace scanning from the
    // start avoids mistaking a `{` inside prose for the object's start.
    if trimmed.starts_with('{')
        && let Some(end) = matching_brace_end(trimmed)
    {
        return Ok(trimmed[..end].to_string());
    }

    // Otherwise the model wrapped the object in prose ("Here is my review:").
    // Scan for the first `{` whose braces balance to the next matching `}`
    // and that spans a plausible object, rather than a stray brace in text.
    for (start, _) in trimmed.char_indices().filter(|(_, c)| *c == '{') {
        if let Some(end) = matching_brace_end(&trimmed[start..]) {
            let candidate = &trimmed[start..start + end];
            // Only accept a candidate that actually parses as an object with
            // the shape the reviewer returns: this is what keeps prose that
            // happens to contain braces from being "extracted".
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(candidate)
                && value.is_object()
            {
                return Ok(candidate.to_string());
            }
        }
    }

    // Fallback: return as-is; the typed parse reports the real problem.
    Ok(trimmed.to_string())
}

/// Byte index just past the `}` that closes the `{` at the start of `text`.
///
/// Returns `None` when the braces never balance, which is what a truncated
/// reply looks like. Braces inside JSON strings are ignored, so a value like
/// `"{not a brace}"` cannot unbalance the scan.
fn matching_brace_end(text: &str) -> Option<usize> {
    let mut depth = 0usize;
    let mut in_string = false;
    let mut escaped = false;
    for (i, ch) in text.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_string => escaped = true,
            '"' => in_string = !in_string,
            '{' if !in_string => depth += 1,
            '}' if !in_string => {
                depth -= 1;
                if depth == 0 {
                    return Some(i + 1);
                }
            }
            _ => {}
        }
    }
    None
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

#[cfg(test)]
mod mock_tests {
    //! Mock-server tests for the reviewer path: real `HttpChatClient` calls
    //! against an in-process listener, no external network. The helper shapes
    //! mirror `tests/ai_client_tests.rs`, which is the established pattern.
    use super::*;
    use std::io::{Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::thread;
    use std::time::Duration;

    /// A sentinel API key that must never reach any body, file or message.
    const SENTINEL_KEY: &str = "sk-sentinel_reviewer_key_0123456789abcdef";

    fn chat_body(content: &str) -> Vec<u8> {
        let body = format!(
            r#"{{"choices":[{{"index":0,"message":{{"role":"assistant","content":{}}}}}]}}"#,
            serde_json::to_string(content).unwrap()
        );
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
        .into_bytes()
    }

    fn models_body() -> Vec<u8> {
        let body = r#"{"data":[{"id":"reviewer-model-a"},{"id":"reviewer-model-b"}]}"#;
        format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
            body.len(),
            body
        )
        .into_bytes()
    }

    /// A mock server that records every request it is sent.
    ///
    /// Recording the bodies is what makes the sentinel assertions possible: a
    /// leak into a request is observable here even when it is never printed.
    struct MockServer {
        addr: std::net::SocketAddr,
        requests: Arc<std::sync::Mutex<Vec<String>>>,
        count: Arc<AtomicU32>,
    }

    fn spawn_server(responses: Vec<Vec<u8>>) -> (MockServer, thread::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let requests = Arc::new(std::sync::Mutex::new(Vec::new()));
        let count = Arc::new(AtomicU32::new(0));
        let handle = {
            let requests = Arc::clone(&requests);
            let count = Arc::clone(&count);
            thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(stream) = stream else { continue };
                    let responses = responses.clone();
                    let requests = Arc::clone(&requests);
                    let count = Arc::clone(&count);
                    thread::spawn(move || serve(stream, &responses, requests, count));
                }
            })
        };
        (
            MockServer {
                addr,
                requests,
                count,
            },
            handle,
        )
    }

    fn serve(
        mut stream: TcpStream,
        responses: &[Vec<u8>],
        requests: Arc<std::sync::Mutex<Vec<String>>>,
        count: Arc<AtomicU32>,
    ) {
        // Read until the headers end: one read is enough for the tiny bodies
        // used here, and the Content-Length tells us when to stop.
        let mut buf = [0u8; 8192];
        let read = stream.read(&mut buf).unwrap_or(0);
        let text = String::from_utf8_lossy(&buf[..read]).to_string();
        if let Some(body) = text.split("\r\n\r\n").nth(1) {
            requests.lock().unwrap().push(body.to_string());
        }
        let n = count.fetch_add(1, Ordering::SeqCst);
        let response = responses
            .get(n as usize)
            .unwrap_or(&responses[responses.len() - 1]);
        let _ = stream.write_all(response);
        let _ = stream.flush();
    }

    /// A config pointed at `server`, with the sentinel key in the environment.
    fn config_for(server: &MockServer) -> crate::config::Config {
        crate::config::Config {
            ai: crate::config::AiConfig {
                base_url: format!("http://{}", server.addr),
                ..crate::config::AiConfig::default()
            },
            review: crate::config::ReviewConfig {
                model: "reviewer-model-a".to_string(),
                ..crate::config::ReviewConfig::default()
            },
            ..crate::config::Config::default()
        }
    }

    fn client_for(config: &crate::config::Config) -> HttpChatClient {
        HttpChatClient::new(&config.ai).unwrap()
    }

    /// Build a reviewer request from a fixture text and one claim.
    fn request_for(config: &crate::config::Config, parts: &[&str]) -> ChatRequest {
        build_reviewer_request(
            parts[0],
            &parts[1..2]
                .iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>(),
            &parts[1..].iter().map(|s| s.to_string()).collect::<Vec<_>>(),
            &[],
            &config.review,
        )
    }

    fn context_for<'a>(overview: &'a str, claims: &'a [String]) -> ReviewContext<'a> {
        ReviewContext {
            overview,
            claims,
            project_name: "Fixture",
            max_overview_chars: 700,
        }
    }

    /// The JSON of a valid reviewer reply whose evidence line is the one the
    /// caller chooses, so rejection tests can target one gate at a time.
    fn clean_reply() -> String {
        r#"{"claims":[{"index":0,"verdict":"supported","reason":"The evidence confirms it"}],
            "jargon":[],"private":[],"suggested_overview":null,"overall":"ok"}"#
            .to_string()
    }

    fn temp_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "portfolio-reviewer-{}-{}",
            std::process::id(),
            name
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn mock_reviewer_returns_a_validated_result() {
        unsafe {
            std::env::set_var("NVIDIA_API_KEY", SENTINEL_KEY);
        }
        let (server, _handle) = spawn_server(vec![chat_body(&clean_reply())]);
        let config = config_for(&server);
        let client = client_for(&config);
        let request = request_for(&config, &["Renames files in a folder", "Renames files"]);
        let claims = vec!["Renames files".to_string()];

        let result = call_reviewer(
            &client,
            &request,
            "key-valid",
            &config.ai,
            true,
            Some(&context_for("Renames files in a folder", &claims)),
            &temp_dir("valid"),
        )
        .unwrap();

        assert_eq!(result.claims.len(), 1);
        assert_eq!(result.claims[0].verdict, crate::model::Verdict::Supported);
        assert!(!result.failed);
    }

    #[test]
    fn code_fenced_reply_is_tolerated() {
        unsafe {
            std::env::set_var("NVIDIA_API_KEY", SENTINEL_KEY);
        }
        let fenced = format!("```json\n{}\n```", clean_reply());
        let (server, _handle) = spawn_server(vec![chat_body(&fenced)]);
        let config = config_for(&server);
        let client = client_for(&config);
        let request = request_for(&config, &["Renames files in a folder", "Renames files"]);
        let claims = vec!["Renames files".to_string()];

        let result = call_reviewer(
            &client,
            &request,
            "key-fenced",
            &config.ai,
            true,
            Some(&context_for("Renames files in a folder", &claims)),
            &temp_dir("fenced"),
        )
        .unwrap();

        assert_eq!(result.claims.len(), 1, "fenced JSON is still parsed");
    }

    #[test]
    fn chatter_before_the_json_is_tolerated() {
        unsafe {
            std::env::set_var("NVIDIA_API_KEY", SENTINEL_KEY);
        }
        let chatter = format!("Here is my review:\n{}", clean_reply());
        let (server, _handle) = spawn_server(vec![chat_body(&chatter)]);
        let config = config_for(&server);
        let client = client_for(&config);
        let request = request_for(&config, &["Renames files in a folder", "Renames files"]);
        let claims = vec!["Renames files".to_string()];

        let result = call_reviewer(
            &client,
            &request,
            "key-chatter",
            &config.ai,
            true,
            Some(&context_for("Renames files in a folder", &claims)),
            &temp_dir("chatter"),
        )
        .unwrap();

        assert_eq!(result.claims.len(), 1, "chatter does not lose the JSON");
    }

    #[test]
    fn empty_content_then_valid_reply_records_a_second_call() {
        unsafe {
            std::env::set_var("NVIDIA_API_KEY", SENTINEL_KEY);
        }
        // First reply has no parseable JSON at all; the repair retry answers
        // correctly. The retry must be a second request, not a silent success.
        let (server, _handle) = spawn_server(vec![chat_body(""), chat_body(&clean_reply())]);
        let config = config_for(&server);
        let client = client_for(&config);
        let request = request_for(&config, &["Renames files in a folder", "Renames files"]);
        let claims = vec!["Renames files".to_string()];
        let dir = temp_dir("empty");

        let result = call_reviewer(
            &client,
            &request,
            "key-empty",
            &config.ai,
            true,
            Some(&context_for("Renames files in a folder", &claims)),
            &dir,
        )
        .unwrap();

        assert_eq!(result.claims.len(), 1);
        assert_eq!(
            server.count.load(Ordering::SeqCst),
            2,
            "a broken first reply gets exactly one repair retry"
        );
    }

    #[test]
    fn two_broken_replies_both_return_a_result_and_both_hit_the_server() {
        unsafe {
            std::env::set_var("NVIDIA_API_KEY", SENTINEL_KEY);
        }
        let (server, _handle) = spawn_server(vec![
            chat_body("not json at all"),
            chat_body("still not json"),
        ]);
        let config = config_for(&server);
        let client = client_for(&config);
        let request = request_for(&config, &["Renames files in a folder", "Renames files"]);
        let claims = vec!["Renames files".to_string()];

        let _ = call_reviewer(
            &client,
            &request,
            "key-twice-broken",
            &config.ai,
            true,
            Some(&context_for("Renames files in a folder", &claims)),
            &temp_dir("twice-broken"),
        );

        assert_eq!(
            server.count.load(Ordering::SeqCst),
            2,
            "the repair retry is a real request"
        );
    }

    #[test]
    fn second_chance_cache_entry_is_written_after_a_successful_call() {
        unsafe {
            std::env::set_var("NVIDIA_API_KEY", SENTINEL_KEY);
        }
        let (server, _handle) = spawn_server(vec![chat_body(&clean_reply())]);
        let config = config_for(&server);
        let client = client_for(&config);
        let request = request_for(&config, &["Renames files in a folder", "Renames files"]);
        let claims = vec!["Renames files".to_string()];
        let dir = temp_dir("cache-write");

        let key = "cache-write-key";
        let _ = call_reviewer(
            &client,
            &request,
            key,
            &config.ai,
            true,
            Some(&context_for("Renames files in a folder", &claims)),
            &dir,
        )
        .unwrap();

        assert!(dir.join(format!("{}.json", key)).exists(), "result cached");

        // A second review with the same key and a fresh server must make no
        // new request: the cache answers (M3 criterion 15).
        let (server2, _handle2) = spawn_server(vec![chat_body(&clean_reply())]);
        let config2 = config_for(&server2);
        let client2 = client_for(&config2);
        let _ = call_reviewer(
            &client2,
            &request,
            key,
            &config2.ai,
            true,
            Some(&context_for("Renames files in a folder", &claims)),
            &dir,
        )
        .unwrap();

        // `force = true` bypasses the cache by design, so that call did send;
        // the same call without force must not.
        let (server3, _handle3) = spawn_server(vec![chat_body(&clean_reply())]);
        let config3 = config_for(&server3);
        let _ = call_reviewer(
            &client_for(&config3),
            &request,
            key,
            &config3.ai,
            false,
            Some(&context_for("Renames files in a folder", &claims)),
            &dir,
        )
        .unwrap();

        assert_eq!(
            server3.count.load(Ordering::SeqCst),
            0,
            "cached result makes zero requests"
        );
    }

    #[test]
    fn force_ignores_the_cache() {
        unsafe {
            std::env::set_var("NVIDIA_API_KEY", SENTINEL_KEY);
        }
        let (server, _handle) = spawn_server(vec![chat_body(&clean_reply())]);
        let config = config_for(&server);
        let request = request_for(&config, &["Renames files in a folder", "Renames files"]);
        let claims = vec!["Renames files".to_string()];
        let dir = temp_dir("force");
        let key = "force-key";

        let _ = call_reviewer(
            &client_for(&config),
            &request,
            key,
            &config.ai,
            true,
            Some(&context_for("Renames files in a folder", &claims)),
            &dir,
        )
        .unwrap();

        let (server2, _handle2) = spawn_server(vec![chat_body(&clean_reply())]);
        let config2 = config_for(&server2);
        let _ = call_reviewer(
            &client_for(&config2),
            &request,
            key,
            &config2.ai,
            true,
            Some(&context_for("Renames files in a folder", &claims)),
            &dir,
        )
        .unwrap();

        assert_eq!(
            server2.count.load(Ordering::SeqCst),
            1,
            "force sends even when a cached result exists"
        );
    }

    #[test]
    fn api_key_never_reaches_any_request_body() {
        unsafe {
            std::env::set_var("NVIDIA_API_KEY", SENTINEL_KEY);
        }
        let (server, _handle) = spawn_server(vec![chat_body(&clean_reply())]);
        let config = config_for(&server);
        let request = request_for(&config, &["Renames files in a folder", "Renames files"]);
        let claims = vec!["Renames files".to_string()];

        let _ = call_reviewer(
            &client_for(&config),
            &request,
            "key-leak-check",
            &config.ai,
            true,
            Some(&context_for("Renames files in a folder", &claims)),
            &temp_dir("key-leak"),
        )
        .unwrap();

        let bodies = server.requests.lock().unwrap();
        assert_eq!(bodies.len(), 1, "one request was recorded");
        assert!(
            !bodies[0].contains(SENTINEL_KEY),
            "the key must not appear in the body: {}",
            bodies[0]
        );
    }

    #[test]
    fn deny_term_never_reaches_a_request_body() {
        unsafe {
            std::env::set_var("NVIDIA_API_KEY", SENTINEL_KEY);
        }
        const PRIVATE: &str = "handshake-codon";
        let mut config = crate::config::Config::default();
        config.review.model = "reviewer-model-a".to_string();
        config.review.deny_terms = vec![PRIVATE.to_string()];
        let server = spawn_server(vec![chat_body(&clean_reply())]).0;
        config.ai.base_url = format!("http://{}", server.addr);

        // The private word sits in every field that could carry it: the
        // overview, the claim, the evidence text and a check message.
        let request = build_reviewer_request(
            "Built a tool tracking handshake-codon usage",
            &["Tracks handshake-codon daily".to_string()],
            &["Readme mentions handshake-codon support".to_string()],
            &[ReviewCheck {
                code: "deny_term".to_string(),
                severity: crate::model::Severity::Error,
                message: format!("Deny term '{}' found in overview", PRIVATE),
            }],
            &config.review,
        );

        let _ = call_reviewer(
            &client_for(&config),
            &request,
            "deny-sentinel-key",
            &config.ai,
            true,
            None,
            &temp_dir("deny-sentinel"),
        );
        settle();

        let bodies = server.requests.lock().unwrap();
        assert_eq!(bodies.len(), 1, "one request was recorded");
        assert!(
            !bodies[0].to_lowercase().contains(PRIVATE),
            "the deny term must not appear in the body: {}",
            bodies[0]
        );
    }

    #[test]
    fn request_body_contains_only_this_project_and_resolved_evidence() {
        unsafe {
            std::env::set_var("NVIDIA_API_KEY", SENTINEL_KEY);
        }
        let config = {
            let mut c = crate::config::Config::default();
            c.review.model = "reviewer-model-a".to_string();
            c
        };
        let request = build_reviewer_request(
            "Renames files in a folder",
            &["Renames files".to_string(), "Sorts by date".to_string()],
            &["Commit abc123def456: rename helper".to_string()],
            &[ReviewCheck {
                code: "jargon".to_string(),
                severity: crate::model::Severity::Warning,
                message: "Jargon term 'pipeline' found in overview".to_string(),
            }],
            &config.review,
        );
        let body = serde_json::to_string(&request).unwrap();

        assert!(body.contains("Renames files in a folder"), "overview sent");
        assert!(body.contains("Sorts by date"), "second claim sent");
        assert!(
            body.contains("rename helper"),
            "resolved evidence text sent"
        );
        assert!(body.contains("CODE_FLAGS"), "code flags sent");
        // The claim evidence ref itself is never sent: only the text it
        // resolves to. A bare ref in the body would mean the model is being
        // asked to resolve citations it cannot see (A-052).
        assert!(
            !body.contains("commit:abc123def456"),
            "the raw evidence ref must not be sent: {}",
            body
        );
    }

    #[test]
    fn no_new_project_data_in_the_request() {
        let config = crate::config::Config::default();
        // A second project's overview must not be a field anyone can pass in.
        let request = build_reviewer_request(
            "Only this project's text",
            &["Only this claim".to_string()],
            &[],
            &[],
            &config.review,
        );
        let body = serde_json::to_string(&request).unwrap();
        assert!(!body.contains("SomeOtherProject"));
        // No token cap in the body: the reviewer request shape is freed of the
        // config number entirely, so this is the production shape.
        assert!(
            !body.contains("max_tokens"),
            "unpinned cap expected: {}",
            body
        );
    }

    #[test]
    fn deny_redact_replaces_whole_words_only() {
        let mut count = 0usize;
        let out = deny_redact(
            "The Handshake-Codon tool is handy",
            &["handshake-codon".to_string()],
            &mut count,
        );
        assert!(out.contains("[PRIVATE]"), "get: {}", out);
        assert_eq!(count, 1);
        assert!(out.contains("handy"), "a longer word is untouched");
    }

    #[test]
    fn deny_redact_leaves_unmatched_text_alone() {
        let mut count = 0usize;
        let out = deny_redact("A clean sentence", &["acme".to_string()], &mut count);
        assert_eq!(out, "A clean sentence");
        assert_eq!(count, 0);
    }

    #[test]
    fn deny_redact_ignores_an_empty_term() {
        let mut count = 0usize;
        let out = deny_redact("Some text", &["   ".to_string()], &mut count);
        assert_eq!(out, "Some text");
        assert_eq!(count, 0);
    }

    #[test]
    fn save_review_model_preserves_comments_and_other_keys() {
        let dir = temp_dir("save-config");
        let path = dir.join("config.toml");
        std::fs::write(
            &path,
            r#"# my config
active_days = 30

[ai]
model = "writer-model"
base_url = "https://api.example.com/v1"

[review]
model = ""
max_overview_chars = 700
deny_terms = ["private-word"]
"#,
        )
        .unwrap();

        save_review_model(&path, "reviewer-model-b").unwrap();

        let written = std::fs::read_to_string(&path).unwrap();
        assert!(written.contains("# my config"), "comments survive");
        assert!(
            written.contains(r#"model = "writer-model""#),
            "the writer model survives"
        );
        assert!(
            written.contains(r#"deny_terms = ["private-word"]"#),
            "unknown keys survive"
        );
        assert!(
            written.contains(r#"model = "reviewer-model-b""#),
            "the new review model is written"
        );
        // Key order survives: `model` is still the first key of [review].
        let review_at = written.find("[review]").unwrap();
        let deny_at = written.find("deny_terms").unwrap();
        assert!(review_at < deny_at, "key order changed:\n{}", written);
    }

    #[test]
    fn save_review_model_creates_the_review_table_when_absent() {
        let dir = temp_dir("save-no-review");
        let path = dir.join("config.toml");
        std::fs::write(&path, "active_days = 30\n\n[ai]\nmodel = \"writer\"\n").unwrap();

        save_review_model(&path, "reviewer-x").unwrap();

        let written = std::fs::read_to_string(&path).unwrap();
        assert!(written.contains("[review]"), "review table added");
        assert!(written.contains(r#"model = "reviewer-x""#), "model written");
        let parsed: toml_edit::DocumentMut = written.parse().unwrap();
        assert_eq!(
            parsed["review"]["model"].as_str(),
            Some("reviewer-x"),
            "the written value parses back"
        );
    }

    #[test]
    fn save_review_model_reports_invalid_toml_without_writing() {
        let dir = temp_dir("save-invalid");
        let path = dir.join("config.toml");
        std::fs::write(&path, "this is not toml =").unwrap();
        let before = std::fs::read_to_string(&path).unwrap();

        let error = save_review_model(&path, "reviewer-x").unwrap_err();
        assert!(
            error.to_string().contains("Failed to parse config"),
            "got: {}",
            error
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            before,
            "a parse failure writes nothing"
        );
    }

    #[test]
    fn mock_models_endpoint_is_answered() {
        unsafe {
            std::env::set_var("NVIDIA_API_KEY", SENTINEL_KEY);
        }
        let (server, _handle) = spawn_server(vec![models_body()]);
        let config = config_for(&server);
        let models = client_for(&config).list_models_sync().unwrap();
        assert_eq!(
            models,
            vec![
                "reviewer-model-a".to_string(),
                "reviewer-model-b".to_string()
            ]
        );
    }

    /// Wait for the mock server thread to record what it recorded.
    ///
    /// The reply is written synchronously, but the request body is read on the
    /// server thread, so a test that inspects bodies immediately can race it.
    fn settle() {
        thread::sleep(Duration::from_millis(50));
    }
}

#[cfg(test)]
mod model_picker_tests {
    //! `ai models --role review` retry policy: the pure decision under the
    //! picker loop. No terminal, network or filesystem is involved, so these
    //! tests are deterministic.
    use super::*;

    /// A model that answered stops the loop: the choice is saved, not retried.
    #[test]
    fn an_answered_probe_selects_the_model() {
        assert!(matches!(
            review_probe_outcome("reviewer-model-a", true),
            ReviewProbeOutcome::Chosen
        ));
    }

    /// A silent model sends the picker round again with a message that names
    /// the model, explains what happened and how to leave.
    #[test]
    fn a_silent_probe_retries_and_explains_itself() {
        match review_probe_outcome("reviewer-model-b", false) {
            ReviewProbeOutcome::Retry(message) => {
                assert!(
                    message.contains("reviewer-model-b"),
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
            ReviewProbeOutcome::Chosen => panic!("a failed probe must not select the model"),
        }
    }
}

#[cfg(test)]
mod repair_reason_tests {
    //! Regression tests for review round 1 finding F4: a failed validation
    //! must reach the repair prompt with a descriptive, nonempty reason.
    use super::*;

    #[test]
    fn f4_empty_and_blank_reasons_get_a_descriptive_fallback() {
        for blank in [None, Some(""), Some("   "), Some("\n\t ")] {
            let reason = repair_reason(blank);
            assert!(
                !reason.trim().is_empty(),
                "blank input produced an empty repair reason"
            );
        }
        assert_eq!(repair_reason(None), "Validation gates failed");
        assert_eq!(repair_reason(Some("")), "Validation gates failed");
    }

    /// A caller that passes an already-normalised reason keeps it verbatim.
    #[test]
    fn f4_a_descriptive_reason_survives_unchanged() {
        let reason = repair_reason(Some(
            "AI returned a verdict for claim index 7, but the project has 1 claim(s)",
        ));
        assert!(
            reason.contains("index 7"),
            "the specific reason must reach the model: {}",
            reason
        );
        assert!(
            !reason.ends_with("..."),
            "no needless truncation: {}",
            reason
        );
    }

    /// A long reason is capped so the prompt does not waste tokens.
    #[test]
    fn f4_a_long_reason_is_capped_with_an_ellipsis() {
        let long = "x".repeat(500);
        let reason = repair_reason(Some(&long));
        assert!(
            reason.ends_with("..."),
            "got: {}",
            &reason[..reason.len().min(20)]
        );
        assert!(
            reason.chars().count() <= 203,
            "got {} chars",
            reason.chars().count()
        );
    }

    /// Cutting inside a multi-byte character must not panic.
    #[test]
    fn f4_cutting_a_multibyte_reason_does_not_panic() {
        let reason = repair_reason(Some(&"é".repeat(300)));
        assert!(reason.ends_with("..."), "multibyte cut is safe");
        assert!(reason.is_char_boundary(reason.len()));
    }

    /// The end-to-end case F4 names: a `failed` result with no reason must
    /// still produce a repair prompt that describes a real problem.
    #[test]
    fn f4_the_repair_prompt_is_never_blank() {
        // This is the exact prompt shape repair_and_retry builds; the reason
        // is gone through repair_reason first, so build it the same way and
        // assert the message still tells the model what to fix.
        let reason = repair_reason(None);
        let prompt = format!(
            "Your previous response was invalid: {}. Reply with ONLY the JSON object, no code fences, no extra text.",
            reason
        );
        assert!(
            prompt.contains("invalid: Validation gates failed"),
            "got: {}",
            prompt
        );
        assert!(
            !prompt.contains("invalid: ."),
            "a blank reason must not reach the model"
        );
    }
}
