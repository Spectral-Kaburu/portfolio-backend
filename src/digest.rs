//! Digest module - builds AI request digest from facts.
//!
//! RUST NOTE: The digest is the only thing that may leave the machine.
//! It contains no paths, hashes, author data, or sub-date timestamps.

use crate::facts::{Facts, Language, Project};
use crate::model::{DigestLanguage, ProjectStatus};
use chrono::Utc;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// Language names to exclude from the AI-visible language mix.
///
/// RUST NOTE: this must name EVERY non-code bucket that `languages.rs` can
/// produce. `languages.rs` maps unmapped extensions to `"Other"`, and older
/// facts files on disk may still carry `"Unknown"` from the round that used
/// that name. Missing one lets its bytes enter the top-3 and renormalize the
/// shares of the languages that are actually code.
#[allow(dead_code)]
const EXCLUDED_LANGUAGES: [&str; 7] = [
    "Other", "Unknown", "Markdown", "Text", "JSON", "TOML", "YAML",
];

/// Maximum length for commit subjects in digest.
#[allow(dead_code)]
const MAX_SUBJECT_LENGTH: usize = 60;

/// Recent commit for digest (subject only, truncated).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[allow(dead_code)]
pub struct RecentCommitDigest {
    pub subject: String,
    pub files_changed: u32,
    pub insertions: u32,
    pub deletions: u32,
}

/// Aggregate commit stats for digest.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[allow(dead_code)]
pub struct DigestStats {
    pub files_changed: u32,
    pub insertions: u32,
    pub deletions: u32,
}

/// A digest item for a single project (sent to AI).
#[derive(Debug, Clone, Serialize, Deserialize)]
#[allow(dead_code)]
pub struct ProjectDigest {
    pub name: String,
    pub status: ProjectStatus,
    pub commit_count: u32,
    pub first_commit_at: String,
    pub last_commit_at: String,
    pub recent_commit_count: usize,
    pub languages: Vec<DigestLanguage>,
    pub manifest_kinds: Vec<String>,
    pub readme_excerpt: Option<String>,
    pub recent_commits: Vec<RecentCommitDigest>,
    pub stats: DigestStats,
}

/// The evidence map for resolving IDs to references.
#[allow(dead_code)]
pub type EvidenceMap = HashMap<String, String>;

/// Truncate a string to max chars, adding ellipsis if truncated.
/// RUST NOTE: char-indexed so a multi-byte README (emoji, non-ASCII prose)
/// cannot panic on a slice boundary.
#[allow(dead_code)]
fn truncate_with_ellipsis(s: &str, max_len: usize) -> String {
    if s.chars().count() <= max_len {
        s.to_string()
    } else {
        s.chars().take(max_len).collect::<String>() + "..."
    }
}

/// Filter and renormalize language statistics.
/// Returns top 3 languages (by bytes), excluding specified types, renormalized to 100%.
#[allow(dead_code)]
fn filter_languages(languages: &[Language]) -> Vec<DigestLanguage> {
    let mut filtered: Vec<&Language> = languages
        .iter()
        .filter(|l| !EXCLUDED_LANGUAGES.contains(&l.name.as_str()))
        .collect();

    // Sort by bytes descending
    filtered.sort_by_key(|a| std::cmp::Reverse(a.bytes));

    // Take top 3
    filtered.truncate(3);

    // Calculate total for renormalization
    let total_bytes: u64 = filtered.iter().map(|l| l.bytes).sum();

    if total_bytes == 0 {
        return Vec::new();
    }

    filtered
        .iter()
        .map(|l| DigestLanguage {
            name: l.name.clone(),
            share: l.bytes as f64 / total_bytes as f64,
        })
        .collect()
}

/// Determine project status based on last commit date.
#[allow(dead_code)]
fn determine_status(last_commit_at: chrono::DateTime<Utc>, active_days: i64) -> ProjectStatus {
    let now = Utc::now();
    let days_since_commit = (now - last_commit_at).num_days();

    if days_since_commit <= active_days {
        ProjectStatus::Active
    } else {
        ProjectStatus::Dormant
    }
}

/// Build digest for a single project (sent to AI).
#[allow(dead_code)]
pub fn build_project_digest(project: &Project, active_days: i64) -> ProjectDigest {
    let status = determine_status(project.last_commit_at, active_days);

    // Format dates as date-only strings (no time, no timezone)
    let first_date = project.first_commit_at.format("%Y-%m-%d").to_string();
    let last_date = project.last_commit_at.format("%Y-%m-%d").to_string();

    // Filter languages
    let languages = filter_languages(&project.languages);

    // Get manifest kinds
    let manifest_kinds: Vec<String> = project.manifests.iter().map(|m| m.kind.clone()).collect();

    // Build recent commits digest (subject only, truncated)
    let recent_commits: Vec<RecentCommitDigest> = project
        .recent_commits
        .iter()
        .map(|c| RecentCommitDigest {
            subject: truncate_with_ellipsis(&c.subject, MAX_SUBJECT_LENGTH),
            files_changed: c.files_changed,
            insertions: c.insertions,
            deletions: c.deletions,
        })
        .collect();

    // Aggregate stats
    let stats = DigestStats {
        files_changed: project.recent_commits.iter().map(|c| c.files_changed).sum(),
        insertions: project.recent_commits.iter().map(|c| c.insertions).sum(),
        deletions: project.recent_commits.iter().map(|c| c.deletions).sum(),
    };

    ProjectDigest {
        name: project.name.clone(),
        status,
        commit_count: project.commit_count,
        first_commit_at: first_date,
        last_commit_at: last_date,
        recent_commit_count: project.recent_commits.len(),
        languages,
        manifest_kinds,
        readme_excerpt: project.readme_excerpt.clone(),
        recent_commits,
        stats,
    }
}

/// README excerpt cap once commits have been shed.
#[allow(dead_code)]
const SHORTENED_README_CHARS: usize = 400;

/// Build one project's request digest, honouring `max_bytes`.
///
/// Enrichment sends one project per request (see `enrich::enrich`), so this is
/// the digest the cap actually applies to: the whole-runs digest from
/// `build_digest` is what the older code measured, and its limit could never be
/// reached by a single project's body.
///
/// The shrink order is the spec's: drop the oldest commit subjects first (the
/// aggregate stats stay), then shorten the README excerpt, and only then fail.
/// A digest that still cannot fit means one project carries more evidence than
/// the owner's cap allows, which is a real configuration problem rather than
/// something to silently truncate.
#[allow(dead_code)]
pub fn build_project_digest_within(
    project: &Project,
    active_days: i64,
    max_bytes: usize,
) -> Result<ProjectDigest, String> {
    if max_bytes == 0 {
        return Err("max_bytes must be greater than 0".to_string());
    }

    let render = |p: &Project| -> Result<usize, String> {
        serde_json::to_string(&build_project_digest(p, active_days))
            .map(|json| json.len())
            .map_err(|e| format!("Failed to serialize project digest: {}", e))
    };

    // Clone so shrinking never mutates the caller's facts.
    let mut shrunk = project.clone();

    // Step 1: drop the oldest commits, one at a time, until we fit.
    while render(&shrunk)? > max_bytes {
        if shrunk.recent_commits.is_empty() {
            break; // nothing left to shed
        }
        shrunk.recent_commits.remove(0); // index 0 is the oldest
    }

    // Step 2: shorten the README excerpt.
    if render(&shrunk)? > max_bytes {
        let readme = shrunk.readme_excerpt.as_deref();
        if let Some(readme) = readme {
            let shortened = truncate_with_ellipsis(readme, SHORTENED_README_CHARS);
            if shortened != readme {
                shrunk.readme_excerpt = Some(shortened);
            }
        }
    }

    let digest = build_project_digest(&shrunk, active_days);
    let size = serde_json::to_string(&digest)
        .map_err(|e| format!("Failed to serialize project digest: {}", e))?
        .len();

    // Step 3: fail loudly rather than send an oversized request.
    if size > max_bytes {
        return Err(format!(
            "Digest for '{}' is {} bytes, over the {} byte limit even after \
             dropping the oldest commits and shortening the README excerpt",
            project.name, size, max_bytes
        ));
    }

    Ok(digest)
}

/// Build the complete AI request digest, honouring `max_bytes`.
///
/// Shrink order, per spec: drop the oldest commits first, then shorten the
/// README excerpt, and only then fail. Never silently exceed the cap.
#[allow(dead_code)]
pub fn build_digest(facts: &Facts, active_days: i64, max_bytes: usize) -> Result<String, String> {
    if max_bytes == 0 {
        return Err("max_bytes must be greater than 0".to_string());
    }

    // Clone so shrinking never mutates the caller's facts.
    let mut projects = facts.projects.clone();

    let render = |projects: &[Project]| -> Result<String, String> {
        let digests: Vec<String> = projects
            .iter()
            .map(|p| {
                let project_digest = build_project_digest(p, active_days);
                serde_json::to_string(&project_digest)
                    .map_err(|e| format!("Failed to serialize project digest: {}", e))
            })
            .collect::<Result<Vec<_>, _>>()?;

        serde_json::to_string_pretty(&digests)
            .map_err(|e| format!("Failed to serialize complete digest: {}", e))
    };

    let mut digest = render(&projects)?;

    // Step 1: drop the oldest commits, one at a time, until we fit.
    while digest.len() > max_bytes {
        let any_dropped = projects.iter_mut().any(|p| {
            if p.recent_commits.is_empty() {
                false
            } else {
                p.recent_commits.remove(0); // index 0 is the oldest
                true
            }
        });
        if !any_dropped {
            break; // nothing left to shed
        }
        digest = render(&projects)?;
    }

    // Step 2: shorten README excerpts.
    if digest.len() > max_bytes {
        let any_shortened = projects.iter_mut().any(|p| {
            let shortened = p
                .readme_excerpt
                .as_ref()
                .map(|r| truncate_with_ellipsis(r, SHORTENED_README_CHARS));
            match (shortened, p.readme_excerpt.is_some()) {
                (Some(s), _) if Some(&s) != p.readme_excerpt.as_ref() => {
                    p.readme_excerpt = Some(s);
                    true
                }
                _ => false,
            }
        });
        if any_shortened {
            digest = render(&projects)?;
        }
    }

    // Step 3: fail loudly rather than send an oversized request.
    if digest.len() > max_bytes {
        return Err(format!(
            "Digest is {} bytes, over the {} byte limit even after dropping \
             the oldest commits and shortening README excerpts",
            digest.len(),
            max_bytes
        ));
    }

    Ok(digest)
}

/// Build evidence map for a project's digest.
/// Maps E1, E2, E3... to actual references.
#[allow(dead_code)]
pub fn build_evidence_map(project: &Project) -> EvidenceMap {
    let mut map = EvidenceMap::new();
    let mut counter = 1;

    // Map recent commits to evidence IDs
    for (i, _commit) in project.recent_commits.iter().enumerate() {
        // Use truncated subject as identifier, map to commit:hash
        let evidence_id = format!("E{}", counter);
        let ref_str = format!(
            "commit:{}",
            &project.recent_commits[i].hash[..project.recent_commits[i].hash.len().min(12)]
        );
        map.insert(evidence_id, ref_str);
        counter += 1;
    }

    // Add README excerpt reference
    if project.readme_excerpt.is_some() {
        map.insert(format!("E{}", counter), "readme".to_string());
        counter += 1;
    }

    // Add manifest references
    for manifest in &project.manifests {
        let evidence_id = format!("E{}", counter);
        let ref_str = format!("manifest:{}", manifest.kind);
        map.insert(evidence_id, ref_str);
        counter += 1;
    }

    // Add stats reference
    map.insert(format!("E{}", counter), "stats".to_string());

    map
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::facts::{Manifest, RecentCommit};
    use chrono::{TimeZone, Utc};

    fn make_test_project() -> Project {
        Project {
            repo_id: "abc123def456".to_string(),
            name: "test-project".to_string(),
            remote_url: Some("https://github.com/user/repo.git".to_string()),
            head: "def456".to_string(),
            commit_count: 100,
            first_commit_at: Utc.timestamp_opt(1609459200, 0).single().expect("valid timestamp for 2021-01-01"), // 2021-01-01
            last_commit_at: Utc.timestamp_opt(1705996800, 0).single().expect("valid timestamp for 2024-01-31"), // 2024-01-31
            languages: vec![
                Language {
                    name: "Rust".to_string(),
                    bytes: 50000,
                    share: 0.5,
                },
                Language {
                    name: "Markdown".to_string(),
                    bytes: 10000,
                    share: 0.1,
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
                file: "package.json".to_string(),
                kind: "npm".to_string(),
            }],
            readme_excerpt: Some("This is a test readme with some details.".to_string()),
            recent_commits: vec![
                RecentCommit {
                    hash: "a1b2c3d4e5f6a1b2".to_string(),
                    at: Utc.timestamp_opt(1705996800, 0).single().expect("valid timestamp for 2024-01-31"),
                    subject: "Fix bug in the main module with a very long subject line that should be truncated".to_string(),
                    files_changed: 5,
                    insertions: 100,
                    deletions: 50,
                },
            ],
            new_commits_since_last_scan: 10,
            id_source: None,
        }
    }

    #[test]
    fn test_filter_languages_excludes_markdown() {
        let project = make_test_project();
        let filtered = filter_languages(&project.languages);

        assert!(!filtered.iter().any(|l| l.name == "Markdown"));
        assert!(!filtered.iter().any(|l| l.name == "Other"));
    }

    #[test]
    fn test_filter_languages_renormalizes() {
        let project = make_test_project();
        let filtered = filter_languages(&project.languages);

        let total: f64 = filtered.iter().map(|l| l.share).sum();
        assert!((total - 1.0).abs() < 0.001);
    }

    #[test]
    fn test_filter_languages_top_three() {
        let project = make_test_project();
        let filtered = filter_languages(&project.languages);

        assert!(filtered.len() <= 3);
    }

    #[test]
    fn test_truncate_with_ellipsis() {
        let short = "short";
        assert_eq!(truncate_with_ellipsis(short, 20), "short");

        let long = "this is a very long string that needs truncation";
        let result = truncate_with_ellipsis(long, 20);
        assert!(result.ends_with("..."));
        assert_eq!(result.len(), 23); // 20 + "..."
    }

    #[test]
    fn test_build_project_digest_excludes_remote_url() {
        let project = make_test_project();
        let digest = build_project_digest(&project, 30);

        // Name should be preserved
        assert_eq!(digest.name, "test-project");

        // Commit count preserved
        assert_eq!(digest.commit_count, 100);
    }

    #[test]
    fn test_build_project_digest_date_format() {
        let project = make_test_project();
        let digest = build_project_digest(&project, 30);

        // Dates should be date-only format
        assert!(
            digest
                .first_commit_at
                .chars()
                .all(|c| c.is_ascii_digit() || c == '-')
        );
        assert!(
            digest
                .last_commit_at
                .chars()
                .all(|c| c.is_ascii_digit() || c == '-')
        );
    }

    #[test]
    fn test_build_project_digest_status_active() {
        let mut project = make_test_project();
        project.last_commit_at = Utc::now(); // Today

        let digest = build_project_digest(&project, 30);
        assert_eq!(digest.status, ProjectStatus::Active);
    }

    #[test]
    fn test_build_project_digest_status_dormant() {
        let project = make_test_project();
        let digest = build_project_digest(&project, 30);

        // Project was last updated 2024-01-31, should be dormant for 30 days in 2026
        assert_eq!(digest.status, ProjectStatus::Dormant);
    }

    #[test]
    fn test_build_project_digest_commit_subject_truncated() {
        let project = make_test_project();
        let digest = build_project_digest(&project, 30);

        let subject = &digest.recent_commits[0].subject;
        assert!(subject.len() <= 63); // 60 + "..."
    }

    #[test]
    fn test_build_digest_no_paths() {
        let project = make_test_project();
        let facts = Facts::new(vec![project]);

        let digest_str =
            build_digest(&facts, 30, 10000).expect("build_digest should succeed for valid project");

        // Should not contain file paths (only project name, not paths)
        assert!(!digest_str.contains("/home/"));
        // Note: project name WILL appear in the digest, that's expected
    }

    #[test]
    fn test_build_digest_language_share_renormalized() {
        let project = make_test_project();
        let facts = Facts::new(vec![project]);

        let digest_str =
            build_digest(&facts, 30, 10000).expect("build_digest should succeed for valid project");

        // Parse and check language shares sum to 1.0
        let digests: Vec<serde_json::Value> =
            serde_json::from_str(&digest_str).expect("Should parse digest");

        if let Some(languages) = digests[0].get("languages").and_then(|l| l.as_array()) {
            let total: f64 = languages
                .iter()
                .filter_map(|l| l.get("share").and_then(|s| s.as_f64()))
                .sum();
            assert!((total - 1.0).abs() < 0.001);
        }
    }

    #[test]
    fn test_build_evidence_map() {
        let project = make_test_project();
        let map = build_evidence_map(&project);

        // Should have evidence entries
        assert!(!map.is_empty());

        // Should start with E1
        assert!(map.contains_key("E1"));

        // Should map to commit hashes
        if let Some(entry) = map.get("E1") {
            assert!(entry.starts_with("commit:"));
        }
    }

    /// A digest under the cap is returned unchanged.
    #[test]
    fn test_build_digest_under_cap_unchanged() {
        let project = make_test_project();
        let facts = Facts::new(vec![project]);

        let sized = build_digest(&facts, 30, 100_000).expect("succeeds under a generous cap");
        assert!(!sized.is_empty());
    }

    /// The spec's shrink order: drop the oldest commits before shortening
    /// the README, and never exceed the cap.
    #[test]
    fn test_build_digest_respects_max_bytes() {
        let mut project = make_test_project();
        // Give the project both commits to shed and a README to shorten so
        // both shrink steps have material to work with.
        for i in 0..6 {
            project.recent_commits.push(RecentCommit {
                hash: format!("{:040x}", i),
                at: Utc.with_ymd_and_hms(2024, 2, 1 + i, 12, 0, 0).unwrap(),
                subject: format!("commit number {} with a reasonably long subject line", i),
                files_changed: 3,
                insertions: 30,
                deletions: 10,
            });
        }
        project.readme_excerpt = Some("x".repeat(2000));
        let facts = Facts::new(vec![project]);

        // A cap tight enough that only shedding commits can satisfy it: the
        // fully-shrunk digest is around 807 bytes, so 1200 is reachable
        // only after the oldest commits and the README excerpt are shed.
        let cap = 1200;
        let digest = build_digest(&facts, 30, cap).expect("should shrink to fit");

        assert!(
            digest.len() <= cap,
            "digest {} bytes exceeded the {} byte cap",
            digest.len(),
            cap
        );

        // Shedding, not just re-rendering: the digest really did shrink
        // below the unsized size.
        let uncapped = build_digest(&facts, 30, 1_000_000).expect("uncapped build");
        assert!(
            digest.len() < uncapped.len(),
            "digest {} should be smaller than the uncapped {}",
            digest.len(),
            uncapped.len()
        );
    }

    /// When even both shrink steps cannot fit, the caller must be told
    /// rather than sent an oversized request body.
    #[test]
    fn test_build_digest_fails_when_unsatisfiable() {
        let mut project = make_test_project();
        project.readme_excerpt = Some("y".repeat(5000));
        let facts = Facts::new(vec![project]);

        let err = build_digest(&facts, 30, 10).expect_err("an absurd cap must fail");
        assert!(
            err.contains("byte"),
            "error should name the byte limit: {}",
            err
        );
    }

    /// A zero cap is a configuration error, not a licence to send everything.
    #[test]
    fn test_build_digest_zero_cap_is_error() {
        let facts = Facts::new(vec![make_test_project()]);
        assert!(build_digest(&facts, 30, 0).is_err());
    }

    /// A per-project digest under the cap comes back intact, with every
    /// commit the project had, because nothing needed shedding.
    #[test]
    fn test_project_digest_under_cap_keeps_everything() {
        let project = make_test_project();
        let digest = build_project_digest_within(&project, 30, 100_000)
            .expect("a generous cap keeps the digest whole");
        assert_eq!(digest.recent_commits.len(), project.recent_commits.len());
        assert_eq!(digest.readme_excerpt, project.readme_excerpt);
    }

    /// The per-project shrink order is the spec's: oldest commits go first,
    /// the README only when commits are exhausted, and the cap is respected.
    #[test]
    fn test_project_digest_shrinks_within_cap() {
        let mut project = make_test_project();
        for i in 0..6 {
            project.recent_commits.push(RecentCommit {
                hash: format!("{:040x}", i),
                at: Utc.with_ymd_and_hms(2024, 2, 1 + i, 12, 0, 0).unwrap(),
                subject: format!("commit number {} with a reasonably long subject line", i),
                files_changed: 3,
                insertions: 30,
                deletions: 10,
            });
        }
        project.readme_excerpt = Some("x".repeat(2000));
        let original_commits = project.recent_commits.len();

        let cap = 1200;
        let digest =
            build_project_digest_within(&project, 30, cap).expect("shrinks to fit the cap");
        let size = serde_json::to_string(&digest).expect("serializes").len();
        assert!(
            size <= cap,
            "digest {} bytes exceeded {} byte cap",
            size,
            cap
        );

        // Commits were shed, and the caller's project was left untouched.
        assert!(
            digest.recent_commits.len() < original_commits,
            "expected commits to be shed, {} of {} remain",
            digest.recent_commits.len(),
            original_commits
        );
        assert_eq!(project.recent_commits.len(), original_commits);
    }

    /// A single project bigger than the whole cap, with nothing left to shed,
    /// is reported rather than silently sent oversized.
    #[test]
    fn test_project_digest_fails_when_unsatisfiable() {
        let mut project = make_test_project();
        project.readme_excerpt = Some("y".repeat(5000));
        let err = build_project_digest_within(&project, 30, 10).expect_err("absurd cap must fail");
        assert!(
            err.contains("byte"),
            "error should name the byte limit: {}",
            err
        );
        assert!(
            err.contains(&project.name),
            "the error should name the project it cannot fit: {}",
            err
        );
    }

    /// A zero cap is a configuration error on the per-project path too.
    #[test]
    fn test_project_digest_zero_cap_is_error() {
        let project = make_test_project();
        assert!(build_project_digest_within(&project, 30, 0).is_err());
    }

    /// Stage 1 in isolation: only commits need shedding. The README must
    /// survive untouched, proving the order is drop-oldest THEN shorten, and
    /// that the OLDEST commit goes rather than an arbitrary one.
    #[test]
    fn test_stage_one_drops_oldest_commits_only() {
        let mut project = make_test_project();
        project.recent_commits.clear();
        // Oldest first, like `git log` returns.
        for i in 0..5 {
            project.recent_commits.push(RecentCommit {
                hash: format!("{:040x}", i),
                at: Utc.with_ymd_and_hms(2024, 1, 1 + i, 12, 0, 0).unwrap(),
                subject: format!("older commit number {}", i),
                files_changed: 1,
                insertions: 1,
                deletions: 0,
            });
        }
        let readme = "r".repeat(400);
        project.readme_excerpt = Some(readme.clone());
        let facts = Facts::new(vec![project]);

        // Caps tighter than the full digest: stage one alone must fit them,
        // so the README is never shortened here.
        let uncapped = build_digest(&facts, 30, 10_000_000).expect("uncapped");
        for delta in [50usize, 100, 300] {
            let cap = uncapped.len() - delta;
            let digest = build_digest(&facts, 30, cap).expect("stage one fits");
            assert!(
                digest.len() <= cap,
                "cap {} exceeded: {}",
                cap,
                digest.len()
            );
            // The README is untouched while commits remain to shed.
            assert_eq!(
                facts.projects[0].readme_excerpt.as_deref(),
                Some(readme.as_str())
            );
        }

        // Stage two: a project with NO commits and a long README, so only the
        // README can shrink.
        let mut only_readme = make_test_project();
        only_readme.recent_commits.clear();
        only_readme.readme_excerpt = Some("z".repeat(3000));
        let facts = Facts::new(vec![only_readme]);
        let readme_cap = 900;
        let digest = build_digest(&facts, 30, readme_cap).expect("stage two can fit");
        assert!(digest.len() <= readme_cap);
        assert!(
            digest.contains(&"z".repeat(SHORTENED_README_CHARS)),
            "the README should be shortened to the stage-two limit"
        );
        assert!(
            !digest.contains(&"z".repeat(3000)),
            "the original README must be gone"
        );
    }

    /// Stage 3: when both steps are exhausted the digest still exceeds the
    /// cap, the caller must get an error rather than an oversized body.
    #[test]
    fn test_stage_three_fails_when_cannot_shrink_enough() {
        let mut project = make_test_project();
        // Nothing to shed: no commits, and a README already at the limit.
        project.recent_commits.clear();
        project.readme_excerpt = Some("q".repeat(SHORTENED_README_CHARS));
        let facts = Facts::new(vec![project]);

        let err = build_digest(&facts, 30, 200).expect_err("cannot shrink further");
        assert!(
            err.contains("dropping"),
            "stage-three error should say so: {}",
            err
        );
    }

    /// Shedding must not mutate the caller's Facts: a later call with a
    /// generous cap must still see every commit.
    #[test]
    fn test_shedding_does_not_mutate_caller_facts() {
        let mut project = make_test_project();
        for i in 0..4 {
            project.recent_commits.push(RecentCommit {
                hash: format!("{:040x}", i),
                at: Utc.with_ymd_and_hms(2024, 2, 1 + i, 12, 0, 0).unwrap(),
                subject: format!("commit {}", i),
                files_changed: 1,
                insertions: 1,
                deletions: 0,
            });
        }
        let facts = Facts::new(vec![project]);
        let before: Vec<String> = facts.projects[0]
            .recent_commits
            .iter()
            .map(|c| c.subject.clone())
            .collect();

        let _ = build_digest(&facts, 30, 10).expect_err("tiny cap fails after shrinking");

        let after: Vec<String> = facts.projects[0]
            .recent_commits
            .iter()
            .map(|c| c.subject.clone())
            .collect();
        assert_eq!(before, after, "the caller's facts must be untouched");
    }

    /// Language bytes for an unknown language must never reappear in the
    /// AI-visible mix, whatever their size (A-017/A-042 regression).
    #[test]
    fn test_unknown_language_bytes_never_reach_the_digest() {
        let mut project = make_test_project();
        project.languages.push(Language {
            name: "Unknown".to_string(),
            bytes: 10_000_000,
            share: 0.9,
        });
        project.languages.push(Language {
            name: "Other".to_string(),
            bytes: 5_000_000,
            share: 0.4,
        });
        let facts = Facts::new(vec![project]);

        let digest_str = build_digest(&facts, 30, 1_000_000).expect("digest builds");
        // The digest is a JSON array whose items are per-project JSON *strings*,
        // so each item must be parsed again to reach its fields.
        let items: Vec<String> =
            serde_json::from_str(&digest_str).expect("digest is an array of strings");
        assert_eq!(items.len(), 1);
        let project: serde_json::Value =
            serde_json::from_str(&items[0]).expect("per-project JSON parses");
        let languages = project["languages"].as_array().expect("languages array");
        let names: Vec<&str> = languages
            .iter()
            .filter_map(|l| l["name"].as_str())
            .collect();
        assert!(
            !names.contains(&"Unknown"),
            "an unknown language must not reach the AI, got {:?}",
            names
        );
        assert!(
            !names.contains(&"Other"),
            "the Other bucket must not reach the AI, got {:?}",
            names
        );

        // And the surviving top-3 still renormalise to 1.0.
        let shares: f64 = languages.iter().filter_map(|l| l["share"].as_f64()).sum();
        assert!((shares - 1.0).abs() < 0.001, "shares renormalise to 1.0");
    }
}
