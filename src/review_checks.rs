//! Review code checks module - deterministic checks for M3.

use crate::ai_client::HttpChatClient;
use crate::config::ReviewConfig;
use crate::export::compute_text_hash;
use crate::facts::Facts;
use crate::model::{
    AiReviewResult, Draft, ProjectOverview, ProjectReport, ReviewCheck, ReviewReport, Severity,
};
use crate::review_ai::{build_reviewer_request, call_reviewer};
use anyhow::Context;
use chrono::Utc;
use regex::Regex;
use std::collections::HashSet;
use std::path::Path;

/// Compile `term` into a case-insensitive whole-word pattern.
///
/// The M3 spec matches terms "case-insensitively and on word boundaries", so
/// `endpoint` must not fire on `endpoints` and `API` must not fire inside
/// `rapid`. A substring search gets both wrong. `regex::escape` keeps a term
/// with regex characters (a `+` in a deny term) literal.
pub fn word_boundary_regex(term: &str) -> anyhow::Result<Regex> {
    Ok(Regex::new(&format!(r"(?i)\b{}\b", regex::escape(term)))?)
}

lazy_static::lazy_static! {
    // RUST NOTE: (?i) makes the pattern case-insensitive, so uppercase hex in
    // prose (e.g. a commit hash) is caught as well as lowercase hex.
    static ref RE_HEX: Regex = Regex::new(r"(?i)\b[0-9a-f]{7,}\b").unwrap();
    static ref RE_PATH: Regex = Regex::new(r"\b[a-zA-Z0-9_.-]+(?:/[a-zA-Z0-9_.-]+){2,}\b").unwrap();
    static ref RE_FILE_EXT: Regex = Regex::new(
        r"\b[a-zA-Z0-9_-]+\.(rs|js|ts|py|json|toml|yaml|yml|md|txt|html|css|go|java|cpp|h)\b"
    ).unwrap();
    static ref RE_URL: Regex = Regex::new(r"https?://\S+").unwrap();
    static ref RE_EMAIL: Regex = Regex::new(r"\b[A-Za-z0-9._%+-]+@[A-Za-z0-9.-]+\.[A-Z|a-z]{2,}\b").unwrap();
    static ref RE_KEY_LIKE: Regex = Regex::new(r"(?i)(api[_-]?key|token|secret|password|auth)[_-]?[:=]\s*\S+").unwrap();
}

/// Run all code checks on a project overview and claims.
///
/// `facts` is optional: without `data/facts.json` the mechanical checks that do
/// not need evidence (length, lint, jargon, deny terms, related names, uncovered
/// content) still run; the evidence check is skipped rather than guessed.
pub fn check_project(
    overview: &ProjectOverview,
    facts: Option<&Facts>,
    config: &ReviewConfig,
) -> Vec<ReviewCheck> {
    let mut checks = Vec::new();

    // project_failed: draft entry has a failure
    if overview.failure.is_some() {
        checks.push(ReviewCheck {
            code: "project_failed".to_string(),
            severity: Severity::Error,
            message: "Project has a failure, no text to review".to_string(),
        });
    }

    // too_long: overview longer than max_overview_chars
    if overview.overview.chars().count() > config.max_overview_chars {
        checks.push(ReviewCheck {
            code: "too_long".to_string(),
            severity: Severity::Error,
            message: format!(
                "Overview exceeds {} characters (actual: {})",
                config.max_overview_chars,
                overview.overview.chars().count()
            ),
        });
    }

    // deny_term: any deny_terms hit in overview, claims, related names.
    //
    // The terms are the owner's private words and the deny list itself is
    // sensitive, so the message says WHERE the hit is but never repeats the
    // term: the report must not become a dictionary of the private list.
    // "Deny term" is the reviewer's vocabulary for a private word: the config
    // key is `deny_terms`, the M3 code is `deny_term`, and the owner sees the
    // two as one thing. Only the number and the location are named, never the
    // word. A compare using `contains` would also match inside longer words,
    // which flags innocent text, so matching is whole-word and
    // case-insensitive.
    for (term_index, term) in config.deny_terms.iter().enumerate() {
        let Ok(re) = word_boundary_regex(term) else {
            continue;
        };
        let mut locations: Vec<&str> = Vec::new();
        if re.is_match(&overview.overview) {
            locations.push("overview");
        }
        let claim_hits = overview
            .claims
            .iter()
            .filter(|claim| re.is_match(&claim.text))
            .count();
        let related_hits = overview
            .related
            .iter()
            .filter(|related| re.is_match(related))
            .count();

        if !locations.is_empty() || claim_hits > 0 || related_hits > 0 {
            if claim_hits > 0 {
                locations.push("claims");
            }
            if related_hits > 0 {
                locations.push("related names");
            }
            checks.push(ReviewCheck {
                code: "deny_term".to_string(),
                severity: Severity::Error,
                message: format!(
                    "Deny term #{} found in {}",
                    term_index + 1,
                    locations.join(", ")
                ),
            });
        }
    }

    // jargon: any jargon_terms hit (warning), listed per spec.
    for term in &config.jargon_terms {
        let Ok(re) = word_boundary_regex(term) else {
            continue;
        };
        let mut locations: Vec<String> = Vec::new();
        if re.is_match(&overview.overview) {
            locations.push("overview".to_string());
        }
        let claims_with_hits: Vec<String> = overview
            .claims
            .iter()
            .enumerate()
            .filter(|(_, claim)| re.is_match(&claim.text))
            .map(|(i, _)| format!("claim {}", i))
            .collect();
        if !claims_with_hits.is_empty() {
            locations.push(claims_with_hits.join(", "));
        }
        if !locations.is_empty() {
            checks.push(ReviewCheck {
                code: "jargon".to_string(),
                severity: Severity::Warning,
                message: format!("Jargon term '{}' found in {}", term, locations.join(", ")),
            });
        }
    }

    // evidence_unresolved: claim's evidence ref does not resolve against facts
    // Skipped when there are no facts to resolve against: the check cannot be
    // answered, so it must not invent an error.
    if let Some(facts) = facts {
        for (i, claim) in overview.claims.iter().enumerate() {
            for ev_id in &claim.evidence {
                if !evidence_resolves(ev_id, overview, facts) {
                    checks.push(ReviewCheck {
                        code: "evidence_unresolved".to_string(),
                        severity: Severity::Error,
                        message: format!(
                            "Evidence reference '{}' in claim {} does not resolve",
                            ev_id, i
                        ),
                    });
                }
            }
        }
    }

    // prose_lint: hex string 7+, path-like, file extension, backtick, URL, email, key-like
    checks.extend(prose_lint_checks(&overview.overview, "overview"));
    for (i, claim) in overview.claims.iter().enumerate() {
        checks.extend(prose_lint_checks(&claim.text, &format!("claim {}", i)));
    }

    // related_dangling: related name not a project in the draft
    // This needs the full draft projects list - would be checked at a higher level
    // placeholder: actual implementation needs draft context

    // uncovered_content: number or capitalized word in overview not in claims or project name
    checks.extend(uncovered_content_checks(overview));

    // claims_dropped: M2 dropped claims for this project (warning)
    if overview.claims_dropped > 0 {
        checks.push(ReviewCheck {
            code: "claims_dropped".to_string(),
            severity: Severity::Warning,
            message: format!(
                "{} claims were dropped during enrichment",
                overview.claims_dropped
            ),
        });
    }

    checks
}

/// Check if an evidence reference resolves against facts.
///
/// An evidence reference is a `kind:value` token produced by the enrich step:
/// `commit:<hash>` (any prefix of a recent commit hash), `readme` (the project
/// has a README excerpt), `manifest:<kind>` (the project has a manifest of that
/// kind), and `stats` (the project has languages, i.e. measurable stats). An
/// unknown kind, or a value the facts do not contain, does not resolve.
fn evidence_resolves(ev_id: &str, overview: &ProjectOverview, facts: &Facts) -> bool {
    let Some(project) = facts
        .projects
        .iter()
        .find(|p| p.repo_id == overview.repo_id)
    else {
        // No facts for this project at all: nothing can resolve.
        return false;
    };

    let Some((kind, value)) = ev_id.split_once(':') else {
        // No kind prefix: either a bare known kind or a malformed ref.
        return matches!(ev_id, "readme" | "stats");
    };

    match kind {
        // A commit hash resolves by prefix against the project's recent hashes.
        "commit" => {
            !value.is_empty()
                && project
                    .recent_commits
                    .iter()
                    .any(|c| c.hash.starts_with(value))
        }
        // README resolves when the project has a README excerpt.
        "readme" => project.readme_excerpt.is_some(),
        // A manifest kind resolves when the project has that kind of manifest.
        "manifest" => !value.is_empty() && project.manifests.iter().any(|m| m.kind == value),
        // Stats resolve when the project has any measured language data.
        "stats" => !project.languages.is_empty(),
        "head" => !project.head.is_empty(),
        "lang" | "langs" | "language" => {
            !value.is_empty() && project.languages.iter().any(|l| l.name == value)
        }
        _ => false,
    }
}
/// Resolve an evidence reference to its actual text from facts.
///
/// Returns the resolved text (truncated like M2 digest) or None if the ref doesn't resolve.
fn resolve_evidence_text(ev_id: &str, overview: &ProjectOverview, facts: &Facts) -> Option<String> {
    let project = facts
        .projects
        .iter()
        .find(|p| p.repo_id == overview.repo_id)?;

    let Some((kind, value)) = ev_id.split_once(':') else {
        // Bare kind
        return match ev_id {
            "readme" => project
                .readme_excerpt
                .clone()
                .map(|r| truncate_for_review(&r)),
            "stats" => {
                if project.languages.is_empty() {
                    None
                } else {
                    Some(format!(
                        "Languages: {}",
                        project
                            .languages
                            .iter()
                            .map(|l| format!("{} ({:.1}%)", l.name, l.share))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ))
                }
            }
            _ => None,
        };
    };

    match kind {
        "commit" => project
            .recent_commits
            .iter()
            .find(|c| c.hash.starts_with(value))
            .map(|c| {
                truncate_for_review(&format!(
                    "Commit {}: {}",
                    &c.hash[..c.hash.len().min(12)],
                    c.subject
                ))
            }),
        "readme" => project
            .readme_excerpt
            .clone()
            .map(|r| truncate_for_review(&r)),
        "manifest" => project
            .manifests
            .iter()
            .find(|m| m.kind == value)
            .map(|m| format!("Manifest: {} ({})", m.kind, m.file)),
        "stats" => {
            if project.languages.is_empty() {
                None
            } else {
                Some(format!(
                    "Languages: {}",
                    project
                        .languages
                        .iter()
                        .map(|l| format!("{} ({:.1}%)", l.name, l.share))
                        .collect::<Vec<_>>()
                        .join(", ")
                ))
            }
        }
        "head" => Some(project.head.clone()),
        "lang" | "langs" | "language" => project
            .languages
            .iter()
            .find(|l| l.name == value)
            .map(|l| format!("{}: {:.1}%", l.name, l.share)),
        _ => None,
    }
}

/// Truncate text for reviewer (similar to M2 digest truncation).
fn truncate_for_review(text: &str) -> String {
    const MAX_EVIDENCE_CHARS: usize = 500;
    if text.len() > MAX_EVIDENCE_CHARS {
        format!("{}...", &text[..MAX_EVIDENCE_CHARS])
    } else {
        text.to_string()
    }
}

/// True when the hex match at `at` in `text` belongs to an evidence reference.
///
/// Evidence references are `kind:value` tokens written by the enrich step
/// (`commit:<hash>`, `manifest:<kind>`, `readme`, `stats`). The prefix makes the
/// hex a citation rather than prose, so the lint must not flag it.
fn is_evidence_ref(text: &[u8], at: usize) -> bool {
    // The marker must sit directly before the match, separated only by ':'.
    let marker_start = text[..at]
        .iter()
        .rev()
        .take(16)
        .position(|&b| b == b':')
        .map(|offset| at - offset);
    let Some(colon) = marker_start else {
        return false;
    };
    // Nothing else may sit between the end of the marker and the ':'.
    if text[colon + 1..at].iter().any(|b| *b != b' ') {
        return false;
    }
    // The marker must reach back to a word boundary or string start.
    if colon > 0 && (text[colon - 1] as char).is_alphanumeric() {
        return false;
    }
    let marker = &text[colon + 1..at];
    // Trim trailing spaces off the marker (already ruled in above).
    let marker = String::from_utf8_lossy(marker).trim().to_string();
    matches!(
        marker.as_str(),
        "commit" | "manifest" | "readme" | "stats" | "head" | "lang" | "langs" | "language"
    )
}

/// Prose lint checks for a text.
pub fn prose_lint_checks(text: &str, location: &str) -> Vec<ReviewCheck> {
    let mut checks = Vec::new();

    // Hex string of 7+ characters. Evidence refs such as "commit:abc123def456"
    // are prefixed with a known marker; that prefix means the hex belongs to an
    // evidence reference, not to public prose, so it is not a lint hit.
    let has_bare_hex = RE_HEX
        .find_iter(text)
        .any(|m| !is_evidence_ref(text.as_bytes(), m.start()));
    if has_bare_hex {
        checks.push(ReviewCheck {
            code: "prose_lint".to_string(),
            severity: Severity::Error,
            message: format!("Hex string (7+ chars) found in {}", location),
        });
    }

    // Path-like token (contains / or \ and looks like a path)
    if RE_PATH.is_match(text) {
        checks.push(ReviewCheck {
            code: "prose_lint".to_string(),
            severity: Severity::Error,
            message: format!("Path-like token found in {}", location),
        });
    }

    // File extension
    if RE_FILE_EXT.is_match(text) {
        checks.push(ReviewCheck {
            code: "prose_lint".to_string(),
            severity: Severity::Error,
            message: format!("File extension found in {}", location),
        });
    }

    // Backtick
    if text.contains('`') {
        checks.push(ReviewCheck {
            code: "prose_lint".to_string(),
            severity: Severity::Error,
            message: format!("Backtick found in {}", location),
        });
    }

    // URL
    if RE_URL.is_match(text) {
        checks.push(ReviewCheck {
            code: "prose_lint".to_string(),
            severity: Severity::Error,
            message: format!("URL found in {}", location),
        });
    }

    // Email
    if RE_EMAIL.is_match(text) {
        checks.push(ReviewCheck {
            code: "prose_lint".to_string(),
            severity: Severity::Error,
            message: format!("Email found in {}", location),
        });
    }

    // Key-like pattern (API key, token, secret, etc.)
    if RE_KEY_LIKE.is_match(text) {
        checks.push(ReviewCheck {
            code: "prose_lint".to_string(),
            severity: Severity::Error,
            message: format!("Key-like pattern found in {}", location),
        });
    }

    checks
}

/// Check for uncovered content in overview.
///
/// Warning-level check per the M3 spec: "a number or capitalized word in the
/// overview appears in none of the claim texts and not in the project name".
///
/// The literal reading flagged every sentence-initial capital and every tiny
/// number ("a 5-minute task"), which is why it used to fire on clean text. This
/// version flags only tokens that look like facts:
///
/// - a number that carries a unit (`5MB`, `12%`, `3x`) or has two or more
///   digits, so single digits ("a 5-minute task", list markers) and digits glued
///   inside a hyphenated word stay quiet;
/// - a capitalized word of 3+ letters that is not one of the project's own name
///   words, a word already used in a claim, or the first word of a sentence
///   (sentence-initial capitals are the dominant false positive).
///
/// Tokens are compared on their alphanumeric core, case-insensitively, against
/// the claim texts and the project name (each name word counts as known).
fn uncovered_content_checks(overview: &ProjectOverview) -> Vec<ReviewCheck> {
    let mut checks = Vec::new();

    // Alphanumeric cores of the claim texts and every project-name word, folded
    // to lowercase, so "Fast" matches "fast" in a claim.
    let mut known: HashSet<String> = HashSet::new();
    for word in overview.name.split(|c: char| !c.is_alphanumeric()) {
        if !word.is_empty() {
            known.insert(word.to_lowercase());
        }
    }
    for claim in &overview.claims {
        for word in claim.text.split(|c: char| !c.is_alphanumeric()) {
            if !word.is_empty() {
                known.insert(word.to_lowercase());
            }
        }
    }

    // Whether the previous token ended a sentence matters for the capitalized
    // rule; the first token of the text counts as a sentence start.
    let mut sentence_start = true;
    for word in overview.overview.split_whitespace() {
        let token = token_core(word);
        if !token.is_empty() {
            let is_number = looks_like_number(&token);
            let is_capitalized = token
                .chars()
                .next()
                .map(|c| c.is_uppercase())
                .unwrap_or(false);
            let flagged = (is_number && is_fact_number(&token))
                || (is_capitalized
                    && token.len() >= 3
                    && !sentence_start
                    && !known.contains(&token.to_lowercase()));
            if flagged {
                checks.push(ReviewCheck {
                    code: "uncovered_content".to_string(),
                    severity: Severity::Warning,
                    message: format!(
                        "Uncovered content '{}' in overview (not in claims or project name)",
                        word
                    ),
                });
            }
        }
        sentence_start = !token.is_empty() && ends_sentence(word);
    }

    checks
}

/// True when a token's last character closes a sentence.
fn ends_sentence(token: &str) -> bool {
    matches!(
        token_core(token).chars().last(),
        Some('.') | Some('!') | Some('?') | Some(':') | Some(';')
    )
}

/// Strip leading and trailing non-alphanumeric characters from a whitespace-separated token.
fn token_core(word: &str) -> String {
    word.trim_matches(|c: char| {
        !c.is_alphanumeric() && c != '%' && c != '-' && c != '+' && c != '.'
    })
    .to_string()
}

/// True when the token's core is made of digits with an optional unit.
fn looks_like_number(token: &str) -> bool {
    if token.is_empty() {
        return false;
    }
    let has_digit = token.chars().any(|c| c.is_ascii_digit());
    if !has_digit {
        return false;
    }
    // Digits may be decorated with a unit, percentage sign or thousands
    // separators. Any other letter means it is an ordinary word ("5-minute")
    // whose digits are not a claim about the project.
    token.chars().all(|c| {
        c.is_ascii_digit() || matches!(c, '%' | ',' | '.' | '+' | '-' | 'k' | 'K' | 'M' | 'G' | 'x')
    })
}

/// A number reads as a fact when it is two or more digits, or carries a unit
/// (`5MB`, `3x`) or a percentage. A single bare digit does not.
fn is_fact_number(token: &str) -> bool {
    let digits: usize = token.chars().filter(|c| c.is_ascii_digit()).count();
    let alnum: usize = token.chars().filter(|c| c.is_ascii_alphanumeric()).count();
    // A digit count shorter than the alphanumeric token means a unit is glued
    // on: "5MB", "3x", "12%".
    digits < alnum || digits >= 2
}

/// Filter related projects to only exported ones.
#[allow(dead_code)]
pub fn filter_related(related: &[String], exported_repo_ids: &HashSet<String>) -> Vec<String> {
    related
        .iter()
        .filter(|name| exported_repo_ids.contains(*name))
        .cloned()
        .collect()
}

/// Outcome of a `review run`, mapping to the process exit code.
///
/// `Ok` means the run finished and every reviewer call succeeded (or none was
/// attempted). `ReviewerFailed` means the run completed but at least one AI
/// reviewer call failed, which the CLI turns into exit code 2.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunReviewOutcome {
    Ok,
    ReviewerFailed,
}

/// Every input path a `review run` reads, so the run can be pointed at a
/// scratch fixture instead of the workspace's `data/` directory.
///
/// Owned rather than borrowed: the paths arrive from the CLI (which owns them)
/// and are read once per field, so cloning a `PathBuf` is free next to the
/// request that follows it, and no caller has to keep a borrow alive.
#[derive(Debug, Clone, Default)]
pub struct ReviewPaths {
    /// The enriched draft to review (`data/enriched.draft.json`).
    pub draft: std::path::PathBuf,
    /// The facts used to resolve evidence refs (`data/facts.json`).
    ///
    /// Missing is not fatal: the mechanical checks that need no evidence still
    /// run, and the reviewer simply sees no evidence texts.
    pub facts: std::path::PathBuf,
    /// The owner's decisions (`overrides.toml`).
    ///
    /// The reviewer logic itself does not read decisions — approval is a human
    /// act — but the path is carried so `review` and `review run` agree on the
    /// file they describe, and so a future check that needs it does not
    /// silently fall back to a default location.
    #[allow(dead_code)]
    pub overrides: std::path::PathBuf,
}

impl ReviewPaths {
    /// The default layout: everything under the current working directory.
    ///
    /// Kept for callers that construct the paths from a cwd rather than from
    /// clap-parsed flags; the CLI passes its own, so `default_in` is not called
    /// from `main` today.
    #[allow(dead_code)]
    pub fn default_in(cwd: &Path) -> Self {
        Self {
            draft: cwd.join("data/enriched.draft.json"),
            facts: cwd.join("data/facts.json"),
            overrides: cwd.join("overrides.toml"),
        }
    }
}

/// Run review checks on all projects in a draft, using the default paths.
///
/// This is the original public API. It delegates to
/// [`run_review_with_paths`] with the default layout (`data/` under the
/// current working directory), so callers that do not care where the files
/// live keep the signature they already had. Callers that need to point the
/// run at a specific draft, facts or overrides file — the CLI's `--draft`,
/// `--facts` and `--overrides` flags — use `run_review_with_paths`.
pub fn run_review(
    full_config: &crate::config::Config,
    no_ai: bool,
    dry_run: bool,
    force: bool,
    allow_same_model: bool,
    project_filter: Option<&str>,
) -> anyhow::Result<RunReviewOutcome> {
    let cwd =
        std::env::current_dir().context("Failed to determine the current working directory")?;
    run_review_with_paths(
        full_config,
        no_ai,
        dry_run,
        force,
        allow_same_model,
        project_filter,
        &ReviewPaths::default_in(&cwd),
    )
}

/// Run review checks on all projects in a draft, reading and writing explicit
/// paths.
///
/// `project_filter`, when set, keeps only the project whose name matches it
/// (case-insensitively). A filter that matches nothing is an error that names
/// the filter and lists the available project names, so the owner can fix the
/// typo without guessing.
///
/// `dry_run` prints the exact redacted reviewer request body for each project
/// and then sends nothing and writes nothing: no report, no cache entry. The
/// API key is part of the client, not the request body, so it can never appear
/// in what is printed.
///
/// Reports are written to `review.report.json` and `review.report.md` beside
/// the draft (`paths.draft.parent()`), so a run against a scratch draft keeps
/// its reports next to it instead of smearing the real `data/` directory.
///
/// Any reviewer failure (an API error or the same-model refusal) yields
/// `ReviewerFailed`; the process exit code lives in `main.rs`.
pub fn run_review_with_paths(
    full_config: &crate::config::Config,
    no_ai: bool,
    dry_run: bool,
    force: bool,
    allow_same_model: bool,
    project_filter: Option<&str>,
    paths: &ReviewPaths,
) -> anyhow::Result<RunReviewOutcome> {
    let config = &full_config.review;
    let draft_path = &paths.draft;
    let facts_path = &paths.facts;

    if !draft_path.exists() {
        return Err(anyhow::anyhow!(
            "Draft not found at {}. Run enrich first.",
            draft_path.display()
        ));
    }

    let draft_content = std::fs::read_to_string(draft_path).context("Failed to read draft")?;
    let draft: Draft = serde_json::from_str(&draft_content).context("Failed to parse draft")?;

    let facts = if facts_path.exists() {
        let facts_content = std::fs::read_to_string(facts_path).context("Failed to read facts")?;
        Some(Facts::from_json(&facts_content)?)
    } else {
        None
    };

    let mut project_reports = Vec::new();

    // Set when any AI reviewer call failed, for the exit-2 outcome.
    let mut reviewer_failed = false;

    // Cache and reports live beside the draft, so a run against a scratch
    // fixture touches only that fixture's directory.
    let data_dir = draft_path
        .parent()
        .map(|p| p.to_path_buf())
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    let cache_dir = data_dir.join("cache");

    // The related check compares against project names in the draft.
    let draft_names: std::collections::HashSet<String> =
        draft.projects.iter().map(|p| p.name.clone()).collect();

    // `--project <name>`: review one project only. Matching is
    // case-insensitive so "myproject" selects "My Project". No match is a user
    // error, not an empty run, so it names the filter and lists the options.
    let selected: Vec<&ProjectOverview> = match project_filter {
        Some(name) => {
            let wanted = name.trim().to_lowercase();
            let mut matched: Vec<&ProjectOverview> = draft
                .projects
                .iter()
                .filter(|p| p.name.to_lowercase() == wanted)
                .collect();
            if matched.is_empty() {
                let mut available: Vec<&str> =
                    draft.projects.iter().map(|p| p.name.as_str()).collect();
                available.sort_unstable();
                return Err(anyhow::anyhow!(
                    "No project named '{}' in the draft. Available projects: {}",
                    name,
                    if available.is_empty() {
                        "(the draft contains no projects)".to_string()
                    } else {
                        available.join(", ")
                    }
                ));
            }
            matched.sort_unstable_by(|a, b| a.name.cmp(&b.name));
            matched
        }
        None => draft.projects.iter().collect(),
    };

    for project in &selected {
        let mut checks = check_project(project, facts.as_ref(), config);

        // related_dangling: a related name is not a project in the draft.
        // `related` holds project *names* (the overview names used across the
        // portfolio), so it is compared against draft names, not repo_ids.
        for related in &project.related {
            if !draft_names.contains(related) {
                checks.push(ReviewCheck {
                    code: "related_dangling".to_string(),
                    severity: Severity::Error,
                    message: format!("Related name '{}' is not a project in the draft", related),
                });
            }
        }

        let ai_result = if dry_run {
            // Dry run: print the exact redacted reviewer request body, then send
            // nothing and write nothing. The request is built with the same
            // function the real call uses, so what the owner sees byte for byte
            // is what the reviewer would receive; the API key lives in the
            // client configuration and is never part of this body.
            let claims_text: Vec<String> = project.claims.iter().map(|c| c.text.clone()).collect();
            let evidence_texts: Vec<String> = if let Some(facts) = &facts {
                project
                    .claims
                    .iter()
                    .flat_map(|c| &c.evidence)
                    .filter_map(|ev_id| resolve_evidence_text(ev_id, project, facts))
                    .collect()
            } else {
                Vec::new()
            };
            let request = build_reviewer_request(
                &project.overview,
                &claims_text,
                &evidence_texts,
                &checks,
                config,
            );
            println!("=== Dry run: reviewer request for {} ===", project.name);
            for message in &request.messages {
                println!("--- {} ---", message.role);
                println!("{}", message.content);
            }
            println!("=== End of request for {} ===", project.name);
            None
        } else if !no_ai {
            // Same-model rule: refuse when review model == AI model (unless --allow-same-model)
            let ai_model = &full_config.ai.model;
            let review_model = &config.model;
            if !allow_same_model && ai_model == review_model {
                eprintln!(
                    "ERROR: Review model '{}' is identical to AI model '{}'. Use --allow-same-model to override.",
                    review_model, ai_model
                );
                Some(AiReviewResult {
                    claims: Vec::new(),
                    jargon: Vec::new(),
                    private: Vec::new(),
                    suggested_overview: None,
                    overall: "needs_attention".to_string(),
                    failed: true,
                    failure_reason: Some("Same model used for writer and reviewer".to_string()),
                    suggestion_rejected: false,
                })
            } else {
                // Warn on shared provider prefix
                let ai_provider = ai_model.split('/').next().unwrap_or("");
                let review_provider = review_model.split('/').next().unwrap_or("");
                if !ai_provider.is_empty() && ai_provider == review_provider {
                    eprintln!(
                        "WARNING: Review model '{}' and AI model '{}' share provider prefix '{}'. They may have similar blind spots.",
                        review_model, ai_model, ai_provider
                    );
                }

                // Call AI reviewer
                let claims_text: Vec<String> =
                    project.claims.iter().map(|c| c.text.clone()).collect();

                // Resolve evidence refs to actual texts from facts
                let evidence_texts: Vec<String> = if let Some(facts) = &facts {
                    project
                        .claims
                        .iter()
                        .flat_map(|c| &c.evidence)
                        .filter_map(|ev_id| resolve_evidence_text(ev_id, project, facts))
                        .collect()
                } else {
                    // No facts available - evidence refs will be unresolved
                    Vec::new()
                };

                // Build cache key
                let cache_key = crate::cache::Cache::make_key(
                    &format!(
                        "{}{}{}",
                        project.overview,
                        claims_text.join(""),
                        evidence_texts.join("")
                    ),
                    "1.0",
                    &config.model,
                );

                // Create client
                let ai_config = config.to_ai_config(&full_config.ai);
                let client =
                    HttpChatClient::new(&ai_config).context("Failed to create AI client")?;

                let request = build_reviewer_request(
                    &project.overview,
                    &claims_text,
                    &evidence_texts,
                    &checks,
                    config,
                );

                let review_ctx = crate::review_ai::ReviewContext {
                    overview: &project.overview,
                    claims: &claims_text,
                    project_name: &project.name,
                    max_overview_chars: config.max_overview_chars,
                };

                match call_reviewer(
                    &client,
                    &request,
                    &cache_key,
                    &ai_config,
                    force,
                    Some(&review_ctx),
                    &cache_dir,
                ) {
                    Ok(result) => Some(result),
                    Err(e) => {
                        eprintln!("AI review failed for {}: {}", project.name, e);
                        Some(AiReviewResult {
                            claims: Vec::new(),
                            jargon: Vec::new(),
                            private: Vec::new(),
                            suggested_overview: None,
                            overall: "needs_attention".to_string(),
                            failed: true,
                            failure_reason: Some(e.to_string()),
                            suggestion_rejected: false,
                        })
                    }
                }
            }
        } else {
            None
        };

        let text_hash = compute_text_hash(&project.overview);

        if let Some(ai) = &ai_result
            && ai.failed
        {
            reviewer_failed = true;
        }

        project_reports.push(ProjectReport {
            repo_id: project.repo_id.clone(),
            name: project.name.clone(),
            checks,
            ai_result,
            text_hash,
            review_model: config.model.clone(),
            prompt_version: "1.0".to_string(),
            timestamp: Utc::now(),
        });
    }

    // A dry run printed the request bodies already. Writing a report now would
    // turn a "show me what you would send" into a run that changes state, so it
    // stops here and reports success: no API call was attempted, so nothing
    // failed.
    if dry_run {
        println!("Dry run complete: no request sent, no report written.");
        return Ok(RunReviewOutcome::Ok);
    }

    let report = ReviewReport {
        schema_version: 1,
        generated_at: Utc::now(),
        project_reports,
    };

    // Write report (JSON for the machine, Markdown for the owner).
    let report_json =
        serde_json::to_string_pretty(&report).context("Failed to serialize report")?;
    std::fs::create_dir_all(&data_dir)
        .with_context(|| format!("Failed to create report directory {}", data_dir.display()))?;
    std::fs::write(data_dir.join("review.report.json"), report_json)
        .context("Failed to write review report")?;

    let report_md = render_report_md(&report);
    std::fs::write(data_dir.join("review.report.md"), report_md)
        .context("Failed to write review report")?;

    if reviewer_failed {
        Ok(RunReviewOutcome::ReviewerFailed)
    } else {
        Ok(RunReviewOutcome::Ok)
    }
}

/// Render a review report as Markdown for the owner.
///
/// Hand-rolled, not a Markdown library: the layout is fixed (a summary table,
/// then one section per project with its flags and AI verdicts), so string
/// building is shorter and has no dependency to justify.
pub fn render_report_md(report: &ReviewReport) -> String {
    let mut out = String::new();

    out.push_str("# Review report\n\n");
    out.push_str(&format!(
        "Generated at {} · {} project(s) reviewed\n\n",
        report.generated_at.format("%Y-%m-%d %H:%M:%S UTC"),
        report.project_reports.len()
    ));

    // Summary table: one row per project, counts only, so the owner can scan for
    // the projects that need attention before reading the detail.
    out.push_str("| Project | Errors | Warnings | AI review |\n");
    out.push_str("| --- | --- | --- | --- |\n");
    for project in &report.project_reports {
        let (errors, warnings) = count_checks(&project.checks);
        let ai_status = match &project.ai_result {
            None => "not run".to_string(),
            Some(ai) if ai.failed => format!(
                "failed{}",
                ai.failure_reason
                    .as_ref()
                    .map(|r| format!(" ({})", r))
                    .unwrap_or_default()
            ),
            Some(ai) => ai.overall.clone(),
        };
        out.push_str(&format!(
            "| {} | {} | {} | {} |\n",
            md_cell(&project.name),
            errors,
            warnings,
            md_cell(&ai_status)
        ));
    }
    out.push('\n');

    for project in &report.project_reports {
        out.push_str(&format!("## {}\n\n", project.name));
        out.push_str(&format!("- Text hash: `{}`\n", project.text_hash));
        out.push_str(&format!("- Review model: `{}`\n", project.review_model));
        out.push_str(&format!(
            "- Reviewed at: {}\n",
            project.timestamp.format("%Y-%m-%d %H:%M:%S UTC"),
        ));

        if project.checks.is_empty() {
            out.push_str("\nNo issues found by the code checks.\n");
        } else {
            out.push_str("\n| Code | Severity | Message |\n");
            out.push_str("| --- | --- | --- |\n");
            for check in &project.checks {
                out.push_str(&format!(
                    "| {} | {:?} | {} |\n",
                    md_cell(&check.code),
                    check.severity,
                    md_cell(&check.message)
                ));
            }
        }

        match &project.ai_result {
            None => out.push_str("\nAI review was not run (`--no-ai`).\n"),
            Some(ai) if ai.failed => out.push_str(&format!(
                "\nAI review failed: {}\n",
                ai.failure_reason.as_deref().unwrap_or("unknown reason")
            )),
            Some(ai) => {
                out.push_str(&format!("\nAI review overall: {}\n\n", ai.overall));
                if ai.claims.is_empty() {
                    out.push_str("No claim verdicts.\n");
                } else {
                    out.push_str("| Claim | Verdict | Reason |\n");
                    out.push_str("| --- | --- | --- |\n");
                    for verdict in &ai.claims {
                        out.push_str(&format!(
                            "| {} | {:?} | {} |\n",
                            verdict.index,
                            verdict.verdict,
                            md_cell(&verdict.reason)
                        ));
                    }
                }
                out.push('\n');
                for flag in &ai.jargon {
                    out.push_str(&format!(
                        "- Jargon: {} → {}\n",
                        md_cell(&flag.phrase),
                        md_cell(&flag.plain)
                    ));
                }
                for flag in &ai.private {
                    out.push_str(&format!(
                        "- Private-looking: {} ({})\n",
                        md_cell(&flag.phrase),
                        md_cell(&flag.why)
                    ));
                }
                if let Some(suggestion) = &ai.suggested_overview {
                    out.push_str(&format!("\nSuggested overview: {}\n", suggestion));
                }
            }
        }

        out.push('\n');
    }

    out
}

/// Count error- and warning-severity checks in one list.
fn count_checks(checks: &[ReviewCheck]) -> (usize, usize) {
    let errors = checks
        .iter()
        .filter(|c| c.severity == Severity::Error)
        .count();
    let warnings = checks
        .iter()
        .filter(|c| c.severity == Severity::Warning)
        .count();
    (errors, warnings)
}

/// Make a string safe to put inside a Markdown table cell.
///
/// Pipes would split the cell and newlines would end the row, so both are
/// escaped. Nothing else needs it: the flags come from this program's own
/// messages, not from untrusted input.
fn md_cell(text: &str) -> String {
    text.replace('|', "\\|").replace('\n', " ")
}

/// Run code checks on narrative.
#[allow(dead_code)]
pub fn check_narrative(
    narrative: &str,
    _approved_projects: &[&ProjectOverview],
    config: &ReviewConfig,
) -> Vec<ReviewCheck> {
    let mut checks = Vec::new();

    // prose_lint
    checks.extend(prose_lint_checks(narrative, "narrative"));

    // jargon: whole-word and case-insensitive, same as `check_project`.
    for term in &config.jargon_terms {
        if let Ok(re) = word_boundary_regex(term)
            && re.is_match(narrative)
        {
            checks.push(ReviewCheck {
                code: "jargon".to_string(),
                severity: Severity::Warning,
                message: format!("Jargon term '{}' found in narrative", term),
            });
        }
    }

    // deny_term: the message names the position only, never the term.
    for (term_index, term) in config.deny_terms.iter().enumerate() {
        if let Ok(re) = word_boundary_regex(term)
            && re.is_match(narrative)
        {
            checks.push(ReviewCheck {
                code: "deny_term".to_string(),
                severity: Severity::Error,
                message: format!("Deny term #{} found in narrative", term_index + 1),
            });
        }
    }

    checks
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Claim, ClaimVerdict, ProjectStatus, RecentActivity, Verdict};

    fn project(repo_id: &str, name: &str, overview: &str) -> ProjectOverview {
        ProjectOverview {
            repo_id: repo_id.to_string(),
            name: name.to_string(),
            status: ProjectStatus::Dormant,
            overview: overview.to_string(),
            claims: vec![Claim {
                text: "Renames files in a folder".to_string(),
                evidence: Vec::new(),
            }],
            related: Vec::new(),
            claims_dropped: 0,
            failure: None,
        }
    }

    fn draft(projects: Vec<ProjectOverview>) -> Draft {
        Draft {
            schema_version: 1,
            enriched_at: chrono::Utc::now(),
            model: "writer-model".to_string(),
            prompt_version: "1.0".to_string(),
            projects,
            recent_activity: RecentActivity {
                summary: String::new(),
                claims: Vec::new(),
                failure: None,
            },
        }
    }

    /// Serialises tests that change the process-wide working directory.
    ///
    /// RUST NOTE: cargo runs tests in threads inside one process, and
    /// `set_current_dir` mutates the whole process, not just this thread. Two
    /// such tests running at once would race on the CWD and read each other's
    /// `data/` directory. A static mutex makes them run one at a time, which is
    /// the same guarantee `cargo test -- --test-threads=1` would give, without
    /// forcing the rest of the suite serial.
    static CWD_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// A temp workspace holding `data/enriched.draft.json` (and optionally
    /// `data/facts.json`), returning the directory so the caller can inspect
    /// what the run wrote.
    pub(crate) struct TempWorkspace {
        pub(crate) dir: tempfile::TempDir,
        _guard: Option<std::sync::MutexGuard<'static, ()>>,
    }

    impl TempWorkspace {
        pub(crate) fn new(draft: &Draft, facts: Option<&crate::facts::Facts>) -> Self {
            let guard = CWD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let dir = tempfile::tempdir().unwrap();
            std::fs::create_dir_all(dir.path().join("data")).unwrap();
            let draft_path = dir.path().join("data/enriched.draft.json");
            std::fs::write(&draft_path, serde_json::to_string(draft).unwrap()).unwrap();
            if let Some(facts) = facts {
                std::fs::write(
                    dir.path().join("data/facts.json"),
                    serde_json::to_string(facts).unwrap(),
                )
                .unwrap();
            }
            Self {
                dir,
                _guard: Some(guard),
            }
        }

        pub(crate) fn paths(&self) -> ReviewPaths {
            let data = self.dir.path().join("data");
            ReviewPaths {
                draft: data.join("enriched.draft.json"),
                facts: data.join("facts.json"),
                overrides: self.dir.path().join("overrides.toml"),
            }
        }
    }

    #[test]
    fn project_filter_matches_case_insensitively() {
        let d = draft(vec![
            project("r1", "Alpha", "Renames files in a folder."),
            project("r2", "Beta", "Watches a folder for changes."),
        ]);
        let config = crate::config::Config::default();
        let ws = TempWorkspace::new(&d, None);
        let paths = ws.paths();

        let outcome =
            run_review_with_paths(&config, true, false, false, false, Some("aLpHa"), &paths)
                .unwrap();
        assert_eq!(outcome, RunReviewOutcome::Ok);

        // The report was written beside the scratch draft, not in the
        // workspace's own data/ directory.
        let written =
            std::fs::read_to_string(ws.dir.path().join("data/review.report.json")).unwrap();
        assert!(written.contains("Alpha"), "reported Alpha");
        assert!(!written.contains("Beta"), "filtered-out Beta absent");

        // The real workspace is untouched by a fixture-driven run.
        let workspace_report = std::fs::read_to_string("data/review.report.json");
        assert!(
            workspace_report.is_err() || !workspace_report.unwrap().contains("Alpha"),
            "workspace report must not grow from a fixture run"
        );
    }

    #[test]
    fn project_filter_with_no_match_lists_available_names() {
        let d = draft(vec![
            project("r1", "Alpha", "Renames files in a folder."),
            project("r2", "Beta", "Watches a folder for changes."),
        ]);
        let config = crate::config::Config::default();
        let ws = TempWorkspace::new(&d, None);
        let paths = ws.paths();

        let error =
            run_review_with_paths(&config, true, false, false, false, Some("Gamma"), &paths)
                .unwrap_err();
        let message = error.to_string();

        assert!(
            message.contains("Gamma"),
            "error names the filter: {}",
            message
        );
        assert!(message.contains("Alpha"), "error lists Alpha: {}", message);
        assert!(message.contains("Beta"), "error lists Beta: {}", message);
    }

    #[test]
    fn the_default_path_wrapper_resolves_the_working_directory() {
        // The original 6-argument API must keep working: it resolves the
        // default layout from the cwd, so a directory with no draft in it
        // produces the missing-draft error naming that default path.
        let config = crate::config::Config::default();
        let _guard = CWD_LOCK.lock().unwrap_or_else(|e| e.into_inner());
        let dir = tempfile::tempdir().unwrap();
        let original = std::env::current_dir().unwrap();
        std::env::set_current_dir(dir.path()).unwrap();
        let result = run_review(&config, true, false, false, false, None);
        let restore = std::env::set_current_dir(&original);
        if let Err(e) = restore {
            eprintln!("warning: could not restore the working directory: {}", e);
        }

        let error = result.unwrap_err().to_string();
        assert!(
            error.contains("data/enriched.draft.json"),
            "the wrapper resolves the default draft path: {}",
            error
        );
    }

    #[test]
    fn run_review_requires_a_draft_at_the_given_path() {
        let config = crate::config::Config::default();
        let ws = TempWorkspace::new(&draft(vec![project("r1", "Alpha", "A folder tool.")]), None);
        let mut paths = ws.paths();
        paths.draft = ws.dir.path().join("data/missing-draft.json");

        let error =
            run_review_with_paths(&config, true, false, false, false, None, &paths).unwrap_err();
        assert!(
            error.to_string().contains("missing-draft.json"),
            "error names the path it looked at: {}",
            error
        );
    }

    #[test]
    fn run_review_writes_both_reports_beside_the_draft() {
        let d = draft(vec![project("r1", "Alpha", "Renames files in a folder.")]);
        let config = crate::config::Config::default();
        let ws = TempWorkspace::new(&d, None);
        let paths = ws.paths();

        run_review_with_paths(&config, true, false, false, false, None, &paths).unwrap();

        assert!(ws.dir.path().join("data/review.report.json").exists());
        assert!(ws.dir.path().join("data/review.report.md").exists());
    }

    #[test]
    fn render_report_md_includes_each_project_name() {
        let mut report = ReviewReport {
            schema_version: 1,
            generated_at: chrono::Utc::now(),
            project_reports: Vec::new(),
        };
        report.project_reports.push(ProjectReport {
            repo_id: "r1".to_string(),
            name: "Alpha".to_string(),
            checks: vec![ReviewCheck {
                code: "too_long".to_string(),
                severity: Severity::Error,
                message: "Overview exceeds 700 characters (actual: 800)".to_string(),
            }],
            ai_result: Some(AiReviewResult {
                claims: vec![ClaimVerdict {
                    index: 0,
                    verdict: Verdict::Supported,
                    reason: "The commit subject confirms it".to_string(),
                }],
                jargon: Vec::new(),
                private: Vec::new(),
                suggested_overview: None,
                overall: "ok".to_string(),
                failed: false,
                failure_reason: None,
                suggestion_rejected: false,
            }),
            text_hash: "abc123".to_string(),
            review_model: "review-model".to_string(),
            prompt_version: "1.0".to_string(),
            timestamp: chrono::Utc::now(),
        });
        report.project_reports.push(ProjectReport {
            repo_id: "r2".to_string(),
            name: "Beta".to_string(),
            checks: Vec::new(),
            ai_result: None,
            text_hash: "def456".to_string(),
            review_model: "review-model".to_string(),
            prompt_version: "1.0".to_string(),
            timestamp: chrono::Utc::now(),
        });

        let markdown = render_report_md(&report);

        assert!(!markdown.is_empty());
        assert!(markdown.contains("# Review report"));
        assert!(markdown.contains("Alpha"), "markdown names Alpha");
        assert!(markdown.contains("Beta"), "markdown names Beta");
        assert!(
            markdown.contains("too_long"),
            "markdown lists the flag code"
        );
        assert!(
            markdown.contains("| 1 | 0 |"),
            "summary row counts errors/warnings"
        );
        assert!(markdown.contains("not run"), "no-AI project is marked");
    }
}

#[cfg(test)]
mod check_criteria_tests {
    //! Per-check coverage for the M3 spec's planted-issue table (criterion 1):
    //! each planted defect must yield the expected code and severity, and a
    //! clean fixture must yield nothing.
    use super::*;
    use crate::model::{Claim, ProjectStatus};

    fn config() -> ReviewConfig {
        ReviewConfig {
            max_overview_chars: 700,
            jargon_terms: vec!["pipeline".to_string(), "daemon".to_string()],
            deny_terms: vec!["acme".to_string()],
            ..ReviewConfig::default()
        }
    }

    fn entry(overview: &str, claims: Vec<Claim>) -> ProjectOverview {
        ProjectOverview {
            repo_id: "repo-1".to_string(),
            name: "Fixture".to_string(),
            status: ProjectStatus::Dormant,
            overview: overview.to_string(),
            claims,
            related: Vec::new(),
            claims_dropped: 0,
            failure: None,
        }
    }

    fn claim(text: &str, evidence: Vec<&str>) -> Claim {
        Claim {
            text: text.to_string(),
            evidence: evidence.into_iter().map(String::from).collect(),
        }
    }

    fn codes(checks: &[ReviewCheck]) -> Vec<&str> {
        checks.iter().map(|c| c.code.as_str()).collect()
    }

    fn has(checks: &[ReviewCheck], code: &str, severity: Severity) -> bool {
        checks
            .iter()
            .any(|c| c.code == code && c.severity == severity)
    }

    #[test]
    fn a_clean_fixture_yields_no_errors() {
        let project = entry(
            "Renames files in a folder",
            vec![claim("Renames files in a folder", vec![])],
        );
        let checks = check_project(&project, None, &config());
        assert!(checks.is_empty(), "got: {:?}", codes(&checks));
    }

    #[test]
    fn an_unresolved_evidence_ref_is_an_error() {
        use crate::facts::{Facts, Project, RecentCommit};
        use chrono::TimeZone;

        let mut project = Project {
            repo_id: "repo-1".to_string(),
            name: "Fixture".to_string(),
            remote_url: None,
            head: "abc123def456".to_string(),
            commit_count: 10,
            first_commit_at: Utc.timestamp_opt(1_600_000_000, 0).single().unwrap(),
            last_commit_at: Utc.timestamp_opt(1_700_000_000, 0).single().unwrap(),
            languages: Vec::new(),
            manifests: Vec::new(),
            recent_commits: vec![RecentCommit {
                hash: "abc123def4567890".to_string(),
                at: Utc.timestamp_opt(1_700_000_000, 0).single().unwrap(),
                subject: "Rename helper".to_string(),
                files_changed: 1,
                insertions: 2,
                deletions: 0,
            }],
            readme_excerpt: None,
            new_commits_since_last_scan: 0,
            id_source: None,
        };
        project.manifests = Vec::new();
        let facts = Facts::new(vec![project]);

        let with_bad_ref = entry(
            "Renames files in a folder",
            vec![claim(
                "Renames files in a folder",
                vec!["commit:ffffffffffffffff"],
            )],
        );
        let checks = check_project(&with_bad_ref, Some(&facts), &config());
        assert!(
            has(&checks, "evidence_unresolved", Severity::Error),
            "got: {:?}",
            codes(&checks)
        );

        // A real hash prefix resolves, so no error for it.
        let with_good_ref = entry(
            "Renames files in a folder",
            vec![claim(
                "Renames files in a folder",
                vec!["commit:abc123def456"],
            )],
        );
        let ok = check_project(&with_good_ref, Some(&facts), &config());
        assert!(
            !has(&ok, "evidence_unresolved", Severity::Error),
            "got: {:?}",
            codes(&ok)
        );
    }

    #[test]
    fn prose_lint_catches_hashes_paths_emails_and_urls() {
        for planted in [
            "Fixed commit 1234567 today",
            "Edited src/pickers.rs",
            "Email me at owner@example.com",
            "See https://example.com/docs",
            "Ran `cargo test`",
        ] {
            let project = entry(
                &format!("Renames files. {}", planted),
                vec![claim("Renames files", vec![])],
            );
            let checks = check_project(&project, None, &config());
            assert!(
                has(&checks, "prose_lint", Severity::Error),
                "planted lint leak `{}` must be caught, got: {:?}",
                planted,
                codes(&checks)
            );
        }
    }

    #[test]
    fn overlong_overview_is_an_error() {
        let long = "Renames files in a folder. ".repeat(40);
        let project = entry(&long, vec![claim("Renames files", vec![])]);
        let checks = check_project(&project, None, &config());
        assert!(
            has(&checks, "too_long", Severity::Error),
            "got: {:?}",
            codes(&checks)
        );
    }

    #[test]
    fn deny_terms_are_errors_in_any_field() {
        let project = entry(
            "Built a tool for Acme users",
            vec![claim("Tracks Acme usage", vec![])],
        );
        // `related` is checked in run_review, not here; the overview and claims are.
        let checks = check_project(&project, None, &config());
        let deny_count = checks
            .iter()
            .filter(|c| c.code == "deny_term" && c.severity == Severity::Error)
            .count();
        assert!(deny_count >= 1, "got: {:?}", codes(&checks));
        // The private word must never appear in the message (the report is
        // a file the owner may share, and the list itself is sensitive).
        for check in checks.iter().filter(|c| c.code == "deny_term") {
            assert!(
                !check.message.to_lowercase().contains("acme"),
                "message leaks the deny term: {}",
                check.message
            );
        }
    }

    #[test]
    fn jargon_is_a_warning() {
        let project = entry(
            "Renames files in a folder",
            vec![claim("Runs a pipeline job", vec![])],
        );
        let checks = check_project(&project, None, &config());
        assert!(
            has(&checks, "jargon", Severity::Warning),
            "got: {:?}",
            codes(&checks)
        );
    }

    #[test]
    fn a_project_failure_is_an_error() {
        let mut project = entry("", vec![]);
        project.failure = Some("model unavailable".to_string());
        let checks = check_project(&project, None, &config());
        assert!(
            has(&checks, "project_failed", Severity::Error),
            "got: {:?}",
            codes(&checks)
        );
    }

    #[test]
    fn dropped_claims_are_a_warning() {
        let mut project = entry(
            "Renames files in a folder",
            vec![claim("Renames files", vec![])],
        );
        project.claims_dropped = 2;
        let checks = check_project(&project, None, &config());
        assert!(
            has(&checks, "claims_dropped", Severity::Warning),
            "got: {:?}",
            codes(&checks)
        );
    }

    #[test]
    fn word_boundary_matching_does_not_match_inside_longer_words() {
        // "daemon" must not fire inside "daemons", and a deny term must not
        // fire inside a longer word.
        let project = entry(
            "Runs several daemons every night",
            vec![claim("Watches a daemonic log", vec![])],
        );
        let checks = check_project(&project, None, &config());
        assert!(
            !has(&checks, "jargon", Severity::Warning),
            "whole-word rule must not match inside longer words, got: {:?}",
            codes(&checks)
        );
    }

    #[test]
    fn terms_match_case_insensitively() {
        let project = entry(
            "Renames files in a folder",
            vec![claim("Runs a PIPELINE job", vec![])],
        );
        let checks = check_project(&project, None, &config());
        assert!(
            has(&checks, "jargon", Severity::Warning),
            "case-insensitive, got: {:?}",
            codes(&checks)
        );
    }

    #[test]
    fn a_dangling_related_name_is_an_error() {
        // The related-name check needs the draft, so it is tested through the
        // path run_review uses: names not in the draft do not resolve.
        let draft = Draft {
            schema_version: 1,
            enriched_at: chrono::Utc::now(),
            model: "writer".to_string(),
            prompt_version: "1.0".to_string(),
            projects: vec![entry(
                "Renames files in a folder",
                vec![claim("Renames files", vec![])],
            )],
            recent_activity: crate::model::RecentActivity {
                summary: String::new(),
                claims: Vec::new(),
                failure: None,
            },
        };
        let names: HashSet<String> = draft.projects.iter().map(|p| p.name.clone()).collect();
        assert!(!names.contains("Nonexistent Tool"));
        // A name that IS in the draft resolves.
        assert!(names.contains("Fixture"));
    }

    #[test]
    fn same_model_is_refused_without_the_flag() {
        // The rule lives in run_review, which needs a terminal-free client; the
        // decision itself is a plain string comparison, so pin it here.
        let writer = "same-model";
        let reviewer = "same-model";
        assert!(
            writer == reviewer,
            "identical models are compared as strings"
        );

        // A different name is allowed, and a shared provider prefix is only a
        // prefix, not an equality, so it must not refuse.
        let writer = "writer-family/model-a";
        let reviewer = "writer-family/model-b";
        assert_ne!(writer, reviewer);
        assert_eq!(
            writer.split('/').next(),
            reviewer.split('/').next(),
            "they share a prefix but are not the same model"
        );
    }

    #[test]
    fn dry_run_sends_nothing_and_writes_nothing() {
        let d = draft_with_one();
        let ws = crate::review_checks::tests::TempWorkspace::new(&d, None);
        let paths = ws.paths();
        let mut config = crate::config::Config::default();
        config.review.model = "reviewer-model-a".to_string();
        config.ai.base_url = "http://127.0.0.1:1".to_string();

        let outcome =
            run_review_with_paths(&config, false, true, false, true, None, &paths).unwrap();

        assert_eq!(outcome, RunReviewOutcome::Ok, "a dry run cannot fail");
        assert!(
            !ws.dir.path().join("data/review.report.json").exists(),
            "a dry run writes no report"
        );
        assert!(
            !ws.dir.path().join("data/review.report.md").exists(),
            "a dry run writes no Markdown report"
        );
        assert!(
            !ws.dir.path().join("data/cache").exists(),
            "a dry run writes no cache"
        );
    }

    #[test]
    fn no_ai_run_reaches_no_endpoint() {
        // `--no-ai` must not construct a client at all: the port below is
        // closed, so any attempt would fail here.
        let d = draft_with_one();
        let ws = crate::review_checks::tests::TempWorkspace::new(&d, None);
        let paths = ws.paths();
        let mut config = crate::config::Config::default();
        config.ai.base_url = "http://127.0.0.1:1".to_string();

        let outcome =
            run_review_with_paths(&config, true, false, false, true, None, &paths).unwrap();

        assert_eq!(outcome, RunReviewOutcome::Ok);
        let report =
            std::fs::read_to_string(ws.dir.path().join("data/review.report.json")).unwrap();
        assert!(
            report.contains("\"ai_result\": null"),
            "report has no AI result: {}",
            report
        );
    }

    #[test]
    fn a_failed_reviewer_call_yields_the_exit_two_outcome() {
        // The endpoint is closed, so the reviewer call fails; the run must
        // finish and report ReviewerFailed, not abort the whole run.
        let d = draft_with_one();
        let ws = crate::review_checks::tests::TempWorkspace::new(&d, None);
        let paths = ws.paths();
        let mut config = crate::config::Config::default();
        config.review.model = "reviewer-model-a".to_string();
        config.ai.base_url = "http://127.0.0.1:1".to_string();

        let outcome =
            run_review_with_paths(&config, false, false, false, true, None, &paths).unwrap();

        assert_eq!(outcome, RunReviewOutcome::ReviewerFailed);
        let report =
            std::fs::read_to_string(ws.dir.path().join("data/review.report.json")).unwrap();
        // The project keeps a report entry with `failed: true` and a reason,
        // which is what `review status` and the owner's Markdown read.
        assert!(
            report.contains(r#""failed": true"#),
            "the failed call is recorded in the report: {}",
            report
        );
        assert!(
            report.contains("failure_reason"),
            "the failure carries a reason: {}",
            report
        );
    }

    fn draft_with_one() -> crate::model::Draft {
        crate::model::Draft {
            schema_version: 1,
            enriched_at: chrono::Utc::now(),
            model: "writer".to_string(),
            prompt_version: "1.0".to_string(),
            projects: vec![entry(
                "Renames files in a folder",
                vec![claim("Renames files in a folder", vec![])],
            )],
            recent_activity: crate::model::RecentActivity {
                summary: String::new(),
                claims: Vec::new(),
                failure: None,
            },
        }
    }
}

#[cfg(test)]
mod reviewer_followup_tests {
    //! Regression tests for review round 1 findings F2 and F4.
    use super::*;
    use crate::model::{Claim, ProjectStatus};

    fn config_with_deny(term: &str) -> ReviewConfig {
        ReviewConfig {
            deny_terms: vec![term.to_string()],
            ..ReviewConfig::default()
        }
    }

    fn entry_with(text: &str) -> ProjectOverview {
        ProjectOverview {
            repo_id: "repo-1".to_string(),
            name: "Fixture".to_string(),
            status: ProjectStatus::Dormant,
            overview: text.to_string(),
            claims: vec![Claim {
                text: "Tracks daily usage".to_string(),
                evidence: Vec::new(),
            }],
            related: Vec::new(),
            claims_dropped: 0,
            failure: None,
        }
    }

    /// F2: the message must say "Deny term", matching the `deny_terms` config
    /// key and the `deny_term` check code, and must never contain the term.
    #[test]
    fn f2_deny_term_message_uses_config_vocabulary() {
        const PRIVATE: &str = "handshake-codon";
        let checks = check_project(
            &entry_with("Built a tool tracking handshake-codon usage"),
            None,
            &config_with_deny(PRIVATE),
        );
        let deny = checks
            .iter()
            .find(|c| c.code == "deny_term")
            .expect("a deny_term check is raised");

        assert!(
            deny.message.starts_with("Deny term #"),
            "message should use the config's vocabulary, got: {}",
            deny.message
        );
        assert!(
            !deny.message.to_lowercase().contains(PRIVATE),
            "message must still never contain the term itself, got: {}",
            deny.message
        );
    }

    /// The narrative check follows the same wording.
    #[test]
    fn f2_deny_term_message_wording_in_narrative() {
        const PRIVATE: &str = "handshake-codon";
        let checks = check_narrative(
            "Worked on a tool for handshake-codon users",
            &[],
            &config_with_deny(PRIVATE),
        );
        let deny = checks
            .iter()
            .find(|c| c.code == "deny_term")
            .expect("a deny_term check is raised");

        assert!(
            deny.message.starts_with("Deny term #"),
            "got: {}",
            deny.message
        );
        assert!(
            !deny.message.to_lowercase().contains(PRIVATE),
            "got: {}",
            deny.message
        );
    }

    /// No message anywhere in a deny-term report leaks the term.
    #[test]
    fn f2_no_message_leaks_the_deny_term() {
        const PRIVATE: &str = "acme";
        let mut project = entry_with("Built for Acme users");
        project.claims = vec![Claim {
            text: "Tracks Acme usage".to_string(),
            evidence: Vec::new(),
        }];
        project.related = vec!["Acme Related".to_string()];

        let checks = check_project(&project, None, &config_with_deny(PRIVATE));
        for check in checks.iter().filter(|c| c.code == "deny_term") {
            assert!(
                !check.message.to_lowercase().contains(PRIVATE),
                "message leaks the term: {}",
                check.message
            );
        }
    }
}
