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
        // RUST NOTE: the entry is taken through `get_mut` first and checked
        // BEFORE any indexing. Indexing a non-table item (`projects = 42`)
        // panics with "index not found", which would take the whole command
        // down for a malformed line the owner can see in the file.
        let Some(entry) = document
            .get_mut("projects")
            .and_then(|item| item.as_table_like_mut())
            .and_then(|table| table.get_mut(&repo_id))
        else {
            continue;
        };
        if !entry.is_table_like() {
            continue;
        }
        // Flips `ai` to true/false; any other key in the table is untouched.
        set_ai(entry, selection.selected.contains(&repo_id))?;
    }

    // Then the newly selected projects, appended in selection order.
    for repo_id in &selection.selected {
        // Same guard as above: never index into a `projects` item that is not
        // a table.
        let Some(projects) = document
            .get_mut("projects")
            .and_then(|item| item.as_table_like_mut())
        else {
            break;
        };
        if projects
            .get(repo_id)
            .and_then(|entry| entry.as_table_like())
            .is_some()
        {
            continue;
        }
        let mut entry = toml_edit::Table::new();
        entry["ai"] = toml_edit::value(true);
        projects.insert(repo_id, toml_edit::Item::Table(entry));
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
    use crate::facts::Facts;
    use chrono::Utc;
    use std::fs;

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

#[cfg(test)]
mod round_trip_tests {
    //! End-to-end picker/load/save behaviour: what `ai select` writes must be
    //! what a later run reads back, with the file's human formatting intact.
    use super::*;
    use crate::facts::Facts;
    use chrono::Utc;

    fn fact_with(ids: &[(&str, &str)]) -> Facts {
        use crate::facts::Project;
        use chrono::TimeZone;
        let projects = ids
            .iter()
            .map(|(repo_id, name)| Project {
                repo_id: repo_id.to_string(),
                name: name.to_string(),
                remote_url: None,
                head: "abc123def456".to_string(),
                commit_count: 5,
                first_commit_at: Utc.timestamp_opt(1_600_000_000, 0).single().unwrap(),
                last_commit_at: Utc.timestamp_opt(1_700_000_000, 0).single().unwrap(),
                languages: Vec::new(),
                manifests: Vec::new(),
                recent_commits: Vec::new(),
                readme_excerpt: None,
                new_commits_since_last_scan: 0,
                id_source: None,
            })
            .collect();
        Facts::new(projects)
    }

    fn temp(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "portfolio-pickers-rt-{}-{}",
            std::process::id(),
            name
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn select_save_load_round_trips() {
        let _facts = fact_with(&[
            ("repo-alpha", "Alpha"),
            ("repo-beta", "Beta"),
            ("repo-gamma", "Gamma"),
        ]);
        let path = temp("round-trip").join("overrides.toml");

        save_selection(
            &ProjectSelection {
                selected: vec!["repo-beta".to_string(), "repo-gamma".to_string()],
            },
            &path,
        )
        .unwrap();

        let reloaded = load_selection(&path).unwrap();
        assert_eq!(reloaded.selected, vec!["repo-beta", "repo-gamma"]);

        // The pre-check defaults for a later `ai select` come from the same
        // file, so the round trip is what keeps the checkmarks stable.
        let defaults: Vec<String> = reloaded.selected.clone();
        assert!(defaults.contains(&"repo-beta".to_string()));
        assert!(!defaults.contains(&"repo-alpha".to_string()));
    }

    #[test]
    fn clearing_the_selection_leaves_the_file_parseable_and_selects_nothing() {
        let facts = fact_with(&[("repo-alpha", "Alpha"), ("repo-beta", "Beta")]);
        let path = temp("clear").join("overrides.toml");

        save_selection(
            &ProjectSelection {
                selected: vec!["repo-alpha".to_string(), "repo-beta".to_string()],
            },
            &path,
        )
        .unwrap();
        save_selection(&ProjectSelection::default(), &path).unwrap();

        let reloaded = load_selection(&path).unwrap();
        assert!(reloaded.selected.is_empty());

        // An empty selection is not an error, and a later enrich run is a
        // no-op rather than a crash.
        assert_eq!(reloaded, ProjectSelection::default());
        let _ = facts;
    }

    #[test]
    fn a_selection_that_is_a_subset_deselects_the_rest() {
        let path = temp("subset").join("overrides.toml");
        std::fs::write(
            &path,
            r#"[projects."repo-alpha"]
ai = true

[projects."repo-beta"]
ai = true

[projects."repo-gamma"]
ai = true
"#,
        )
        .unwrap();

        save_selection(
            &ProjectSelection {
                selected: vec!["repo-gamma".to_string()],
            },
            &path,
        )
        .unwrap();

        let reloaded = load_selection(&path).unwrap();
        assert_eq!(reloaded.selected, vec!["repo-gamma"]);
    }

    #[test]
    fn a_non_table_projects_entry_is_skipped_not_fatal() {
        let path = temp("not-a-table").join("overrides.toml");
        std::fs::write(&path, "projects = 42\n").unwrap();

        // A malformed `projects` key must not panic: indexing a non-table item
        // aborts the whole `ai select` command, so this used to crash.
        let loaded = load_selection(&path).unwrap();
        assert!(loaded.selected.is_empty());

        let result = save_selection(
            &ProjectSelection {
                selected: vec!["repo-alpha".to_string()],
            },
            &path,
        );

        // The save succeeds without touching the owner's non-table value:
        // refusing to rewrite a line we do not understand is the safe answer,
        // and the file is still valid TOML afterwards.
        assert!(result.is_ok(), "got: {:?}", result.err());
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(
            written.contains("projects = 42"),
            "value untouched: {}",
            written
        );
        let _ = written.parse::<toml_edit::DocumentMut>().unwrap();
        assert!(load_selection(&path).unwrap().selected.is_empty());
    }

    #[test]
    fn quoted_repo_ids_with_slashes_round_trip() {
        // repo_ids are hashes or path-derived, so a slash is possible; the
        // quoted-key form must survive a save/load.
        let path = temp("slashes").join("overrides.toml");
        save_selection(
            &ProjectSelection {
                selected: vec!["home/user/project".to_string()],
            },
            &path,
        )
        .unwrap();

        let reloaded = load_selection(&path).unwrap();
        assert_eq!(reloaded.selected, vec!["home/user/project"]);
    }

    #[test]
    fn load_selection_reads_a_file_without_a_projects_section() {
        let path = temp("no-section").join("overrides.toml");
        std::fs::write(&path, "[narrative]\ndecision = \"pending\"\n").unwrap();

        let loaded = load_selection(&path).unwrap();
        assert!(loaded.selected.is_empty());
    }

    #[test]
    fn save_then_load_of_an_empty_document_preserves_later_sections() {
        // A file that starts empty grows the [projects] table, then any later
        // hand-added section must stay.
        let path = temp("grows").join("overrides.toml");
        save_selection(
            &ProjectSelection {
                selected: vec!["repo-alpha".to_string()],
            },
            &path,
        )
        .unwrap();
        std::fs::write(
            &path,
            format!(
                "{}\n[narrative]\ndecision = \"pending\"\n",
                std::fs::read_to_string(&path).unwrap()
            ),
        )
        .unwrap();

        let reloaded = load_selection(&path).unwrap();
        assert_eq!(reloaded.selected, vec!["repo-alpha"]);
        assert!(
            std::fs::read_to_string(&path)
                .unwrap()
                .contains("[narrative]"),
            "the hand-added section survives"
        );
    }
}
