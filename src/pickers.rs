//! Project selection UI for the `ai select` command.
//!
//! The flow is: read `facts.json` (already redacted by `scan`), show a
//! `dialoguer::MultiSelect` of the projects, then write the chosen
//! `repo_id`s to `overrides.toml` as `[projects."<repo_id>"] ai = true`.
//!
//! RUST NOTE: writing uses `toml_edit` instead of `toml` because `toml`
//! (de)serialises through `serde` and rebuilds the document from scratch:
//! comments, key order and hand-written formatting are lost. `toml_edit`
//! keeps the original document and only touches the keys we change.

use crate::facts::Facts;
use anyhow::{Context, Result};
use std::path::Path;

/// Projects the user picked for AI enrichment.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectSelection {
    /// `repo_id`s to opt in, in the order the user selected them.
    pub selected: Vec<String>,
}

/// Interactive project selection.
///
/// Shows every project in `facts` as `name (repo_id)`, with the projects
/// already marked `ai = true` (from `previously_selected`) pre-checked.
/// Returns an empty selection (not an error) when the user clears the list.
pub fn pick_projects(facts: &Facts, previously_selected: &[String]) -> Result<ProjectSelection> {
    if facts.projects.is_empty() {
        anyhow::bail!("No projects to pick from. Run `scan` first (it writes data/facts.json).");
    }

    let labels: Vec<String> = facts
        .projects
        .iter()
        .map(|project| format!("{} ({})", project.name, project.repo_id))
        .collect();

    let defaults: Vec<bool> = facts
        .projects
        .iter()
        .map(|project| previously_selected.contains(&project.repo_id))
        .collect();

    let selections =
        dialoguer::MultiSelect::with_theme(&dialoguer::theme::ColorfulTheme::default())
            .with_prompt("Select projects to enrich with AI")
            .items(&labels)
            .defaults(&defaults)
            .interact()
            .context("Project selection prompt failed (is a terminal attached?)")?;

    Ok(ProjectSelection {
        selected: selections
            .into_iter()
            .filter_map(|index| facts.projects.get(index).map(|p| p.repo_id.clone()))
            .collect(),
    })
}

/// Read the `ai = true` projects out of `overrides.toml`.
///
/// A missing file means "nothing selected yet", which is not an error.
/// Values are read as strings and compared to `true` afterwards so a
/// malformed `ai` value (e.g. `ai = "yes"`) does not abort the command.
pub fn load_selection(overrides_path: &Path) -> Result<ProjectSelection> {
    if !overrides_path.exists() {
        return Ok(ProjectSelection::default());
    }

    let content = std::fs::read_to_string(overrides_path)
        .with_context(|| format!("Failed to read overrides from {}", overrides_path.display()))?;

    // RUST NOTE: `DocumentMut` (older `toml_edit::Document`, now a deprecated
    // alias) is the parse tree that also keeps every original prefix, so
    // `to_string()` reproduces the file byte for byte unless edited.
    let document: toml_edit::DocumentMut = content.parse().with_context(|| {
        format!(
            "Failed to parse overrides from {} (check for a syntax error)",
            overrides_path.display()
        )
    })?;

    let mut selected = Vec::new();
    if let Some(projects) = document.get("projects").and_then(|p| p.as_table_like()) {
        for (repo_id, entry) in projects.iter() {
            let ai = entry
                .get("ai")
                .and_then(|value| value.as_bool())
                .unwrap_or(false);
            if ai {
                selected.push(repo_id.to_string());
            }
        }
    }

    Ok(ProjectSelection { selected })
}

/// Write `selection` into `overrides.toml` as `ai = true`, preserving
/// comments, key order and every unknown key in the file.
///
/// Projects already present are only flipped to `true`; projects that are
/// no longer selected are flipped to `false` so `enrich` skips them again.
/// Entries the user selects that have no `[projects]` table yet get a new
/// one appended at the end of the file.
pub fn save_selection(selection: &ProjectSelection, overrides_path: &Path) -> Result<()> {
    // An existing file is edited in place; otherwise start from an empty
    // document so the output still looks hand-written rather than
    // serde-generated.
    let content = if overrides_path.exists() {
        std::fs::read_to_string(overrides_path).with_context(|| {
            format!("Failed to read overrides from {}", overrides_path.display())
        })?
    } else {
        String::new()
    };

    let mut document: toml_edit::DocumentMut = content.parse().with_context(|| {
        format!(
            "Failed to parse overrides from {}",
            overrides_path.display()
        )
    })?;

    // `doc["projects"]` creates an implicit (inline-path) table when it is
    // absent, so create a real one explicitly to get `[projects]` on its own
    // line with a dotted child key like `[projects."a/b"]`.
    if !document.contains_key("projects") {
        let mut table = toml_edit::Table::new();
        table.set_implicit(true);
        document["projects"] = toml_edit::Item::Table(table);
    }

    // Existing entries first, so their key order survives.
    let existing_ids: Vec<String> = document
        .get("projects")
        .and_then(|item| item.as_table_like())
        .map(|table| table.iter().map(|(key, _)| key.to_string()).collect())
        .unwrap_or_default();

    for repo_id in existing_ids {
        let entry = &mut document["projects"][&repo_id];
        if !entry.is_table_like() {
            continue;
        }
        // Flips `ai` to true/false; any other key in the table is untouched.
        set_ai(entry, selection.selected.contains(&repo_id))?;
    }

    // Then the newly selected projects, appended in selection order.
    for repo_id in &selection.selected {
        if document["projects"]
            .get(repo_id)
            .and_then(|entry| entry.as_table_like())
            .is_some()
        {
            continue;
        }
        let mut entry = toml_edit::Table::new();
        entry["ai"] = toml_edit::value(true);
        document["projects"][repo_id] = toml_edit::Item::Table(entry);
    }

    std::fs::write(overrides_path, document.to_string())
        .with_context(|| format!("Failed to write overrides to {}", overrides_path.display()))?;

    Ok(())
}

/// Set (or overwrite) the `ai` key inside one `[projects."<repo_id>"]`
/// table, keeping whatever other keys that table already has.
fn set_ai(entry: &mut toml_edit::Item, ai: bool) -> Result<()> {
    let table = entry
        .as_table_like_mut()
        .context("Project override entry is not a table")?;

    // Build the new value with the same decor as the old one so indentation
    // and any same-line comment survive a rewrite.
    let mut new_value = toml_edit::value(ai);
    if let Some(existing) = table.get("ai") {
        // RUST NOTE: `decor()` is the whitespace/comment wrapper a parser
        // attached to a key-value pair; copying it keeps the hand-written
        // formatting of the line we are only re-valuing.
        if let Some(new_value_decor) = new_value.as_value_mut() {
            *new_value_decor.decor_mut() = existing
                .as_value()
                .map(|value| value.decor().clone())
                .unwrap_or_default();
        }
    }
    table.insert("ai", new_value);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::facts::{Facts, Manifest, Project, RecentCommit};
    use chrono::{TimeZone, Utc};
    use std::fs;

    fn project(repo_id: &str, name: &str) -> Project {
        Project {
            repo_id: repo_id.to_string(),
            name: name.to_string(),
            remote_url: None,
            head: "abc123".to_string(),
            commit_count: 3,
            first_commit_at: Utc.with_ymd_and_hms(2026, 1, 1, 0, 0, 0).unwrap(),
            last_commit_at: Utc.with_ymd_and_hms(2026, 2, 1, 0, 0, 0).unwrap(),
            languages: Vec::new(),
            manifests: vec![Manifest {
                file: "Cargo.toml".to_string(),
                kind: "cargo".to_string(),
            }],
            readme_excerpt: None,
            recent_commits: vec![RecentCommit {
                hash: "abc123".to_string(),
                at: Utc.with_ymd_and_hms(2026, 2, 1, 0, 0, 0).unwrap(),
                subject: "init".to_string(),
                files_changed: 1,
                insertions: 1,
                deletions: 0,
            }],
            new_commits_since_last_scan: 0,
            id_source: None,
        }
    }

    fn facts() -> Facts {
        Facts::new(vec![
            project("alpha", "Alpha"),
            project("beta", "Beta"),
            project("gamma", "Gamma"),
        ])
    }

    /// A unique throwaway directory per test process.
    fn temp_dir() -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "portfolio-pickers-{}-{}",
            std::process::id(),
            Utc::now().timestamp_nanos_opt().unwrap_or(0)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn load_selection_missing_file_is_empty() {
        let dir = temp_dir();
        let path = dir.join("overrides.toml");

        let selection = load_selection(&path).unwrap();

        assert_eq!(selection, ProjectSelection::default());
        assert!(selection.selected.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_selection_reads_true_entries_only() {
        let dir = temp_dir();
        let path = dir.join("overrides.toml");
        fs::write(
            &path,
            r#"# hand written
[projects."alpha"]
ai = true

[projects."beta"]
ai = false

[projects.gamma]
ai = true
"#,
        )
        .unwrap();

        let selection = load_selection(&path).unwrap();

        assert_eq!(selection.selected, vec!["alpha", "gamma"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn load_selection_tolerates_missing_ai_key() {
        let dir = temp_dir();
        let path = dir.join("overrides.toml");
        fs::write(
            &path,
            r#"[projects."alpha"]
decision = "hidden"
"#,
        )
        .unwrap();

        let selection = load_selection(&path).unwrap();

        assert!(selection.selected.is_empty());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_selection_creates_document_when_missing() {
        let dir = temp_dir();
        let path = dir.join("overrides.toml");

        save_selection(
            &ProjectSelection {
                selected: vec!["beta".to_string()],
            },
            &path,
        )
        .unwrap();

        let written = fs::read_to_string(&path).unwrap();
        assert!(written.contains("[projects."), "got: {written}");
        assert!(written.contains("beta"));

        let reloaded = load_selection(&path).unwrap();
        assert_eq!(reloaded.selected, vec!["beta"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_selection_preserves_comments_order_and_unknown_keys() {
        let dir = temp_dir();
        let path = dir.join("overrides.toml");
        let original = r#"# my overrides
[narrative]
decision = "pending"

# alpha is published
[projects."alpha"]
ai = false # was off on purpose
featured = true
order = 2

[projects."beta"]
ai = true
overview = "some text"
"#;
        fs::write(&path, original).unwrap();

        save_selection(
            &ProjectSelection {
                selected: vec!["alpha".to_string(), "gamma".to_string()],
            },
            &path,
        )
        .unwrap();

        let written = fs::read_to_string(&path).unwrap();

        // comments survive
        assert!(written.contains("# my overrides"));
        assert!(written.contains("# alpha is published"));
        assert!(written.contains("# was off on purpose"));

        // unknown keys survive
        assert!(written.contains("featured = true"));
        assert!(written.contains("order = 2"));
        assert!(written.contains(r#"overview = "some text""#));
        assert!(written.contains(r#"decision = "pending""#));

        // key order survives: alpha before beta
        let alpha_at = written.find("[projects.\"alpha\"]").unwrap();
        let beta_at = written.find("[projects.\"beta\"]").unwrap();
        assert!(alpha_at < beta_at, "order changed:\n{written}");

        // new selection appended at the end
        let gamma_at = written.find("[projects.gamma]").unwrap();
        assert!(gamma_at > beta_at, "gamma not appended:\n{written}");

        // values are flipped as expected
        assert!(written.contains("ai = true # was off on purpose"));
        let reloaded = load_selection(&path).unwrap();
        assert_eq!(reloaded.selected, vec!["alpha", "gamma"]);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_selection_deselects_removed_projects() {
        let dir = temp_dir();
        let path = dir.join("overrides.toml");
        fs::write(
            &path,
            r#"[projects."alpha"]
ai = true

[projects."beta"]
ai = true
"#,
        )
        .unwrap();

        save_selection(&ProjectSelection::default(), &path).unwrap();

        let reloaded = load_selection(&path).unwrap();
        assert!(reloaded.selected.is_empty());
        // both entries still exist, just flipped
        let written = fs::read_to_string(&path).unwrap();
        assert_eq!(written.matches("ai = false").count(), 2);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_selection_is_idempotent_after_reload() {
        let dir = temp_dir();
        let path = dir.join("overrides.toml");

        let selection = ProjectSelection {
            selected: vec!["alpha".to_string(), "gamma".to_string()],
        };
        save_selection(&selection, &path).unwrap();
        let first = fs::read_to_string(&path).unwrap();

        save_selection(&selection, &path).unwrap();
        let second = fs::read_to_string(&path).unwrap();

        assert_eq!(first, second);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn save_selection_reports_invalid_toml() {
        let dir = temp_dir();
        let path = dir.join("overrides.toml");
        fs::write(&path, "this is not toml =").unwrap();

        let error = save_selection(&ProjectSelection::default(), &path).unwrap_err();

        let message = error.to_string();
        assert!(
            message.contains("Failed to parse overrides"),
            "got: {message}"
        );
        assert!(message.contains("overrides.toml"), "got: {message}");
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn pick_projects_rejects_empty_facts() {
        let empty = Facts::new(Vec::new());

        let error = pick_projects(&empty, &[]).unwrap_err();

        assert!(error.to_string().contains("No projects to pick from"));
    }
}
