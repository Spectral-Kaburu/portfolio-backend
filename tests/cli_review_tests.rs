use chrono::Utc;
use portfolio_engine::config::Config;
use portfolio_engine::export::compute_text_hash;
use portfolio_engine::facts::Facts;
use portfolio_engine::model::{Draft, ProjectOverview, ProjectReport, ProjectStatus, ReviewReport};
use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::tempdir;

fn write_config(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("custom-config.toml");
    let config = Config {
        roots: vec![dir.to_path_buf()],
        ..Config::default()
    };
    fs::write(&path, toml::to_string(&config).unwrap()).unwrap();
    path
}

fn write_empty_facts(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("custom-facts.json");
    fs::write(
        &path,
        serde_json::to_string(&Facts::new(Vec::new())).unwrap(),
    )
    .unwrap();
    path
}

fn sample_draft() -> Draft {
    let mut draft = Draft::default();
    draft.projects.push(ProjectOverview {
        repo_id: "repo-1".to_string(),
        name: "Home tracker".to_string(),
        status: ProjectStatus::Active,
        overview: "A simple tracker for home projects.".to_string(),
        claims: Vec::new(),
        related: Vec::new(),
        claims_dropped: 0,
        failure: None,
        source: portfolio_engine::model::ProjectSource::Full,
    });
    draft
}

fn write_draft(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("custom-draft.json");
    fs::write(&path, serde_json::to_string(&sample_draft()).unwrap()).unwrap();
    path
}

fn write_approved_overrides(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("custom-overrides.toml");
    let draft = sample_draft();
    let overview = &draft.projects[0].overview;
    fs::write(
        &path,
        format!(
            "[projects.\"repo-1\"]\nai = true\ndecision = \"approved\"\napproved_hash = \"{}\"\n",
            compute_text_hash(overview)
        ),
    )
    .unwrap();
    path
}

fn write_report(dir: &Path) -> std::path::PathBuf {
    let path = dir.join("custom-report.json");
    let draft = sample_draft();
    let report = ReviewReport {
        schema_version: 1,
        generated_at: Utc::now(),
        project_reports: vec![ProjectReport {
            repo_id: draft.projects[0].repo_id.clone(),
            name: draft.projects[0].name.clone(),
            checks: Vec::new(),
            ai_result: None,
            text_hash: compute_text_hash(&draft.projects[0].overview),
            review_model: "reviewer".to_string(),
            prompt_version: "1.0".to_string(),
            timestamp: Utc::now(),
        }],
    };
    fs::write(&path, serde_json::to_string(&report).unwrap()).unwrap();
    path
}

fn assert_success(output: &Output) {
    assert!(
        output.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

fn run_cli(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_portfolio-engine"))
        .args(args)
        .current_dir(cwd)
        .output()
        .unwrap()
}

#[test]
fn enrich_dry_run_uses_the_explicit_facts_path() {
    let temp = tempdir().unwrap();
    let config = write_config(temp.path());
    let facts = write_empty_facts(temp.path());

    let output = run_cli(
        temp.path(),
        &[
            "enrich",
            "--config",
            config.to_str().unwrap(),
            "--facts",
            facts.to_str().unwrap(),
            "--dry-run",
        ],
    );

    assert!(
        output.status.success(),
        "stdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn ai_models_rejects_an_unknown_role() {
    let temp = tempdir().unwrap();
    let config = write_config(temp.path());

    let output = run_cli(
        temp.path(),
        &[
            "ai",
            "models",
            "--config",
            config.to_str().unwrap(),
            "--role",
            "bogus",
        ],
    );

    assert_eq!(output.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&output.stderr).contains("Unknown role: bogus"));
}

#[test]
fn review_run_uses_explicit_input_paths() {
    let temp = tempdir().unwrap();
    fs::create_dir(temp.path().join("data")).unwrap();
    let config = write_config(temp.path());
    let facts = write_empty_facts(temp.path());
    let draft = write_draft(temp.path());
    let overrides = temp.path().join("custom-overrides.toml");
    fs::write(&overrides, "# owner comment\n").unwrap();

    let output = run_cli(
        temp.path(),
        &[
            "review",
            "run",
            "--config",
            config.to_str().unwrap(),
            "--facts",
            facts.to_str().unwrap(),
            "--draft",
            draft.to_str().unwrap(),
            "--overrides",
            overrides.to_str().unwrap(),
            "--no-ai",
        ],
    );

    assert_success(&output);
    let report = fs::read_to_string(temp.path().join("review.report.json")).unwrap();
    assert!(report.contains("repo-1"));
    assert_eq!(fs::read_to_string(overrides).unwrap(), "# owner comment\n");
}

#[test]
fn review_export_uses_explicit_input_paths() {
    let temp = tempdir().unwrap();
    let config = write_config(temp.path());
    let facts = write_empty_facts(temp.path());
    let draft = write_draft(temp.path());
    let overrides = write_approved_overrides(temp.path());
    let output_path = temp.path().join("custom-reviewed.json");

    let output = run_cli(
        temp.path(),
        &[
            "review",
            "export",
            "--config",
            config.to_str().unwrap(),
            "--facts",
            facts.to_str().unwrap(),
            "--draft",
            draft.to_str().unwrap(),
            "--overrides",
            overrides.to_str().unwrap(),
            "--output",
            output_path.to_str().unwrap(),
        ],
    );

    assert_success(&output);
    let reviewed: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(output_path).unwrap()).unwrap();
    assert_eq!(reviewed["projects"][0]["repo_id"], "repo-1");
}

#[test]
fn review_status_is_clear_when_projects_are_approved_and_no_narrative_exists() {
    let temp = tempdir().unwrap();
    let config = write_config(temp.path());
    let report = write_report(temp.path());
    let draft = write_draft(temp.path());
    let overrides = write_approved_overrides(temp.path());

    let output = run_cli(
        temp.path(),
        &[
            "review",
            "status",
            "--config",
            config.to_str().unwrap(),
            "--report",
            report.to_str().unwrap(),
            "--draft",
            draft.to_str().unwrap(),
            "--overrides",
            overrides.to_str().unwrap(),
        ],
    );

    assert_success(&output);
}

#[test]
fn review_status_exits_three_for_a_pending_project() {
    let temp = tempdir().unwrap();
    let config = write_config(temp.path());
    let report = write_report(temp.path());
    let draft = write_draft(temp.path());
    let overrides = temp.path().join("missing-overrides.toml");

    let output = run_cli(
        temp.path(),
        &[
            "review",
            "status",
            "--config",
            config.to_str().unwrap(),
            "--report",
            report.to_str().unwrap(),
            "--draft",
            draft.to_str().unwrap(),
            "--overrides",
            overrides.to_str().unwrap(),
        ],
    );

    assert_eq!(output.status.code(), Some(3));
}

#[test]
fn review_narrative_uses_explicit_paths_and_preserves_overrides_on_dry_run() {
    let temp = tempdir().unwrap();
    let config = write_config(temp.path());
    let facts = write_empty_facts(temp.path());
    let draft = write_draft(temp.path());
    let overrides = write_approved_overrides(temp.path());
    let before = fs::read_to_string(&overrides).unwrap();

    let output = run_cli(
        temp.path(),
        &[
            "review",
            "narrative",
            "--config",
            config.to_str().unwrap(),
            "--facts",
            facts.to_str().unwrap(),
            "--draft",
            draft.to_str().unwrap(),
            "--overrides",
            overrides.to_str().unwrap(),
            "--dry-run",
            "--force",
        ],
    );

    assert_success(&output);
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("A simple tracker for home projects."));
    assert!(!temp.path().join("data/narrative.review.json").exists());
    assert_eq!(fs::read_to_string(overrides).unwrap(), before);
}
