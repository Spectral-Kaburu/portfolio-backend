use anyhow::{Context, Result};
use clap::{Parser, Subcommand};
use std::path::PathBuf;

mod config;
mod decisions;
mod dry_run;
mod export;
mod facts;
mod git;
mod init;
mod languages;
mod narrative;
mod review_ai;
mod review_checks;
mod review_ui;
mod scan;
mod state;

// M2 modules
mod ai_client;
mod cache;
mod digest;
mod enrich;
mod model;
mod pickers;
mod redact;

#[derive(Parser)]
#[command(name = "portfolio-engine")]
#[command(about = "Scan local git repos and build a portfolio overview")]
#[command(version)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Interactive setup: pick directories to scan
    Init {
        /// Path to config file (default: config.toml)
        #[arg(short, long, default_value = "config.toml")]
        config: PathBuf,
        /// Write example config and exit
        #[arg(long)]
        example: bool,
    },
    /// Scan configured directories and write facts.json
    Scan {
        /// Path to config file (default: config.toml)
        #[arg(short, long, default_value = "config.toml")]
        config: PathBuf,
        /// Dry run: print table and write nothing
        #[arg(long)]
        dry_run: bool,
        /// Validate output against schema (default: true in tests)
        #[arg(long)]
        validate: bool,
    },
    /// List available AI models and probe the chosen one
    AiModels {
        /// Path to config file (default: config.toml)
        #[arg(short, long, default_value = "config.toml")]
        config: PathBuf,
        /// Role: enrich or review (default: enrich)
        #[arg(long, default_value = "enrich")]
        role: String,
    },
    /// Select projects for AI enrichment
    AiSelect {
        /// Path to config file (default: config.toml)
        #[arg(short, long, default_value = "config.toml")]
        config: PathBuf,
        /// Path to facts file (default: data/facts.json)
        #[arg(short, long, default_value = "data/facts.json")]
        facts: PathBuf,
    },
    /// Enrich projects with AI-generated prose
    Enrich {
        /// Path to config file (default: config.toml)
        #[arg(short, long, default_value = "config.toml")]
        config: PathBuf,
        /// Path to facts file (default: data/facts.json)
        #[arg(short, long, default_value = "data/facts.json")]
        facts: PathBuf,
        /// Dry run: print request bodies without sending
        #[arg(long)]
        dry_run: bool,
        /// Force re-fetching from AI (ignore cache)
        #[arg(long)]
        force: bool,
    },
    /// Run review checks and AI review
    ReviewRun {
        /// Path to config file (default: config.toml)
        #[arg(short, long, default_value = "config.toml")]
        config: PathBuf,
        /// Path to facts file (default: data/facts.json)
        #[arg(short, long, default_value = "data/facts.json")]
        facts: PathBuf,
        /// Path to enriched draft (default: data/enriched.draft.json)
        #[arg(short, long, default_value = "data/enriched.draft.json")]
        draft: PathBuf,
        /// Path to overrides file (default: overrides.toml)
        #[arg(short, long, default_value = "overrides.toml")]
        overrides: PathBuf,
        /// Only review a specific project by name
        #[arg(long)]
        project: Option<String>,
        /// Skip AI review (code checks only)
        #[arg(long)]
        no_ai: bool,
        /// Dry run: print request bodies without sending
        #[arg(long)]
        dry_run: bool,
        /// Force re-review (ignore cache)
        #[arg(long)]
        force: bool,
        /// Allow same model as writer
        #[arg(long)]
        allow_same_model: bool,
    },
    /// Interactive review loop
    Review {
        /// Path to config file (default: config.toml)
        #[arg(short, long, default_value = "config.toml")]
        config: PathBuf,
        /// Path to review report (default: data/review.report.json)
        #[arg(short, long, default_value = "data/review.report.json")]
        report: PathBuf,
        /// Path to enriched draft (default: data/enriched.draft.json)
        #[arg(short, long, default_value = "data/enriched.draft.json")]
        draft: PathBuf,
        /// Path to overrides file (default: overrides.toml)
        #[arg(short, long, default_value = "overrides.toml")]
        overrides: PathBuf,
        /// Path to facts file (default: data/facts.json)
        #[arg(short, long, default_value = "data/facts.json")]
        facts: PathBuf,
    },
    /// Show review status table
    ReviewStatus {
        /// Path to config file (default: config.toml)
        #[arg(short, long, default_value = "config.toml")]
        config: PathBuf,
        /// Path to review report (default: data/review.report.json)
        #[arg(short, long, default_value = "data/review.report.json")]
        report: PathBuf,
        /// Path to overrides file (default: overrides.toml)
        #[arg(short, long, default_value = "overrides.toml")]
        overrides: PathBuf,
        /// Path to enriched draft (default: data/enriched.draft.json)
        #[arg(short, long, default_value = "data/enriched.draft.json")]
        draft: PathBuf,
    },
    /// Generate and review narrative
    ReviewNarrative {
        /// Path to config file (default: config.toml)
        #[arg(short, long, default_value = "config.toml")]
        config: PathBuf,
        /// Path to facts file (default: data/facts.json)
        #[arg(short, long, default_value = "data/facts.json")]
        facts: PathBuf,
        /// Path to enriched draft (default: data/enriched.draft.json)
        #[arg(short, long, default_value = "data/enriched.draft.json")]
        draft: PathBuf,
        /// Path to overrides file (default: overrides.toml)
        #[arg(short, long, default_value = "overrides.toml")]
        overrides: PathBuf,
        /// Dry run: print request body without sending
        #[arg(long)]
        dry_run: bool,
        /// Force re-review (ignore cache)
        #[arg(long)]
        force: bool,
    },
    /// Export reviewed.json from approved projects
    ReviewExport {
        /// Path to config file (default: config.toml)
        #[arg(short, long, default_value = "config.toml")]
        config: PathBuf,
        /// Path to facts file (default: data/facts.json)
        #[arg(short, long, default_value = "data/facts.json")]
        facts: PathBuf,
        /// Path to enriched draft (default: data/enriched.draft.json)
        #[arg(short, long, default_value = "data/enriched.draft.json")]
        draft: PathBuf,
        /// Path to overrides file (default: overrides.toml)
        #[arg(short, long, default_value = "overrides.toml")]
        overrides: PathBuf,
        /// Output path (default: data/reviewed.json)
        #[arg(short, long, default_value = "data/reviewed.json")]
        output: PathBuf,
    },
}

fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Commands::Init { config, example } => {
            if example {
                init::write_example_config(&config)?;
            } else {
                init::run_init(&config)?;
            }
        }
        Commands::Scan {
            config,
            dry_run,
            validate,
        } => {
            let config = config::Config::load(&config)
                .with_context(|| format!("Failed to load config from {}", config.display()))?;

            let facts = scan::scan(&config, dry_run).context("Scan failed")?;

            if dry_run {
                dry_run::print_dry_run(&facts)?;
            } else {
                if validate {
                    let schema_path = PathBuf::from("schemas/facts.schema.json");
                    if schema_path.exists() {
                        facts
                            .validate_schema(&schema_path)
                            .context("Schema validation failed")?;
                    }
                }
                println!(
                    "Scan complete. {} projects written to data/facts.json",
                    facts.projects.len()
                );
            }
        }
        Commands::AiModels { config, role } => {
            let config = config::Config::load(&config)
                .with_context(|| format!("Failed to load config from {}", config.display()))?;
            if role == "review" {
                review_ai::run_ai_models_review(&config).context("AI models review failed")?;
            } else if role == "enrich" {
                enrich::run_ai_models_enrich(&config).context("AI models enrich failed")?;
            } else {
                println!("Unknown role: {}. Use 'enrich' or 'review'", role);
            }
        }
        Commands::AiSelect { config, facts, .. } => {
            let _config = config::Config::load(&config)
                .with_context(|| format!("Failed to load config from {}", config.display()))?;

            let overrides_path = std::path::Path::new("overrides.toml");
            let facts_content = std::fs::read_to_string(&facts).with_context(|| {
                format!(
                    "Failed to read facts from {} (run `scan` first)",
                    facts.display()
                )
            })?;
            let facts_data = facts::Facts::from_json(&facts_content)
                .with_context(|| format!("Failed to parse facts from {}", facts.display()))?;

            let previous = pickers::load_selection(overrides_path)
                .context("Failed to read existing selection from overrides.toml")?;

            let selection = pickers::pick_projects(&facts_data, &previous.selected)
                .context("Project selection failed")?;

            pickers::save_selection(&selection, overrides_path)
                .context("Failed to save selection to overrides.toml")?;

            if selection.selected.is_empty() {
                println!(
                    "Saved: no projects selected for AI enrichment in {}",
                    overrides_path.display()
                );
            } else {
                println!(
                    "Saved {} project(s) for AI enrichment to {}:",
                    selection.selected.len(),
                    overrides_path.display()
                );
                for repo_id in &selection.selected {
                    println!("  - {}", repo_id);
                }
            }
        }
        Commands::Enrich {
            config,
            facts: _,
            dry_run,
            force,
        } => {
            let config = config::Config::load(&config)
                .with_context(|| format!("Failed to load config from {}", config.display()))?;
            if dry_run {
                enrich::dry_run(std::path::Path::new("data/facts.json"), &config)
                    .context("Dry run failed")?;
            } else {
                enrich::enrich(std::path::Path::new("data/facts.json"), &config, force)
                    .context("Enrichment failed")?;
            }
        }
        Commands::ReviewRun {
            config,
            facts: _,
            draft: _,
            overrides: _,
            project,
            no_ai,
            dry_run,
            force,
            allow_same_model,
        } => {
            let config = config::Config::load(&config)
                .with_context(|| format!("Failed to load config from {}", config.display()))?;
            let outcome = review_checks::run_review(
                &config,
                no_ai,
                dry_run,
                force,
                allow_same_model,
                project.as_deref(),
            )
            .context("Review run failed")?;
            if outcome == review_checks::RunReviewOutcome::ReviewerFailed {
                // Exit code 2: the run finished, but at least one reviewer call
                // failed. Fatal errors (config, missing draft) are the `?`
                // above, which anyhow's main turns into exit code 1.
                std::process::exit(2);
            }
        }
        Commands::Review {
            config,
            report,
            draft,
            overrides,
            facts,
        } => {
            let config = config::Config::load(&config)
                .with_context(|| format!("Failed to load config from {}", config.display()))?;

            // Exit 1 (fatal) on a missing report: the owner must run `review run`
            // first. The `?` above/here is what anyhow turns into exit code 1.
            if !report.exists() {
                anyhow::bail!(
                    "No review report at {}. Run `review run` first.",
                    report.display()
                );
            }
            if !draft.exists() {
                anyhow::bail!("No draft at {}. Run `enrich` first.", draft.display());
            }
            if !facts.exists() {
                anyhow::bail!("No facts at {}. Run `scan` first.", facts.display());
            }

            let report_json = std::fs::read_to_string(&report)
                .with_context(|| format!("Failed to read report from {}", report.display()))?;
            let report: model::ReviewReport = serde_json::from_str(&report_json)
                .with_context(|| format!("Failed to parse report from {}", report.display()))?;

            let draft_json = std::fs::read_to_string(&draft)
                .with_context(|| format!("Failed to read draft from {}", draft.display()))?;
            let draft: model::Draft = serde_json::from_str(&draft_json)
                .with_context(|| format!("Failed to parse draft from {}", draft.display()))?;

            let facts_json = std::fs::read_to_string(&facts)
                .with_context(|| format!("Failed to read facts from {}", facts.display()))?;
            let facts = facts::Facts::from_json(&facts_json)
                .with_context(|| format!("Failed to parse facts from {}", facts.display()))?;

            let mut overrides_state = decisions::load_overrides(&overrides).with_context(|| {
                format!("Failed to read overrides from {}", overrides.display())
            })?;

            review_ui::run_interactive_loop(
                &report,
                &draft,
                &mut overrides_state,
                &facts,
                &config.review,
            )
            .context("Interactive review failed")?;

            // Persist whatever the loop decided. run_interactive_loop saves per
            // action already; this final write is idempotent and keeps the
            // function's contract if a future action defers its write.
            decisions::save_overrides(&overrides_state, &overrides)
                .with_context(|| format!("Failed to save overrides to {}", overrides.display()))?;
        }
        Commands::ReviewStatus {
            config,
            report,
            overrides,
            draft,
        } => {
            let config = config::Config::load(&config)
                .with_context(|| format!("Failed to load config from {}", config.display()))?;

            let outcome = decisions::run_status_table(&report, &draft, &overrides)
                .context("Review status failed")?;

            // Exit 3 is specific to `review status`: pending or stale items remain.
            if outcome == decisions::StatusOutcome::PendingOrStale {
                std::process::exit(3);
            }
        }
        Commands::ReviewNarrative {
            config,
            facts,
            draft,
            overrides,
            dry_run,
            force,
        } => {
            let config = config::Config::load(&config)
                .with_context(|| format!("Failed to load config from {}", config.display()))?;
            // TODO(w9-narr): the narrative worker lands a 7-arg
            // run_narrative_review; this temporary 2-arg call keeps the binary
            // building until it is merged. Remove this call entirely.
            narrative::run_narrative_review(&config.review, dry_run)
                .context("Narrative review failed")?;
        }
        Commands::ReviewExport {
            config,
            facts: _,
            draft: _,
            overrides: _,
            output,
        } => {
            let config = config::Config::load(&config)
                .with_context(|| format!("Failed to load config from {}", config.display()))?;
            export::run_export(&config.review, &output).context("Review export failed")?;
        }
    }

    Ok(())
}
