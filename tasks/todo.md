# Portfolio Engine Audit Fixes — Task List

## Phase 1: Foundation — Cache & Redaction

- [ ] **Task 1**: Implement file-based cache (`cache.rs`)
  - [ ] `Cache::new(path)` creates/loads cache directory
  - [ ] `make_key(digest, prompt_version, model)` returns stable sha256 hex
  - [ ] `get(key)` returns cached entry on hit, `None` on miss
  - [ ] `set(key, entry)` writes atomically (temp + rename)
  - [ ] Cache persists across CLI invocations
  - [ ] Unit tests pass
  - **Files**: `src/cache.rs`, `tests/integration_tests.rs`

- [ ] **Task 2**: Wire `redact::redact` into enrichment & reviewer request building
  - [ ] `build_enrichment_request`/`call_enrichment` redacts overview, claims, evidence before sending
  - [ ] `build_reviewer_request` redacts overview, claims, evidence texts, code flags
  - [ ] Redaction count logged at debug level
  - [ ] No sensitive patterns leak in `--dry-run` output
  - [ ] `redact` tests still pass
  - **Files**: `src/enrich.rs`, `src/review_ai.rs`, `src/redact.rs`

- [ ] **Task 3**: Fix `evidence_resolves` false positives & resolve evidence refs to texts
  - [ ] Remove `"E1"` fallback in `enrich.rs:329` — validate fails if model omits evidence
  - [ ] Resolve evidence refs (`commit:abc`, `readme`, `manifest:kind`, `stats`) to actual texts from `facts.json`
  - [ ] Resolved texts truncated like M2 digest
  - [ ] Resolved texts redacted before reviewer call
  - [ ] `evidence_unresolved` only fires for genuinely unresolved refs
  - **Files**: `src/enrich.rs`, `src/review_checks.rs`, `src/redact.rs`

### Checkpoint 1: Foundation
- [ ] Cache works and persists across runs
- [ ] Redaction applied to all AI request bodies (verify with `--dry-run`)
- [ ] Evidence refs resolved to texts, no false `evidence_unresolved` positives
- [ ] `cargo fmt --check` PASS
- [ ] `cargo clippy -- -D warnings` PASS
- [ ] `cargo test` PASS

---

## Phase 2: Unblock Pipeline — `ai select` & `enrich`

- [ ] **Task 4**: Implement `pickers.rs` with dialoguer MultiSelect
  - [ ] `pick_projects(facts)` shows interactive MultiSelect with project names + repo_ids
  - [ ] Returns selected repo_ids
  - [ ] `load_selection(overrides_path)` reads current `ai = true` projects
  - [ ] Selection written to `overrides.toml` preserving comments/unknown keys (needs `toml_edit`)
  - [ ] `ai select` command in `main.rs` calls picker and saves
  - **Files**: `src/pickers.rs`, `src/main.rs`, `Cargo.toml` (add `toml_edit`)

- [ ] **Task 5**: Wire `enrich` end-to-end (remove stub markers, pass flags)
  - [ ] Remove `[NOT IMPLEMENTED]` from `Enrich` command help
  - [ ] Pass `--force` and `--dry-run` through to `enrich::enrich`/`dry_run`
  - [ ] Ensure `enrich` only processes projects with `ai = true` in overrides
  - [ ] Cache integration working
  - [ ] Output written to `data/enriched.draft.json`
  - **Files**: `src/main.rs`, `src/enrich.rs`

### Checkpoint 2: Pipeline Unblocked
- [ ] `ai select` works, writes `ai = true` to `overrides.toml`
- [ ] `enrich` runs end-to-end on opted-in projects
- [ ] `enrich --dry-run` shows redacted request bodies
- [ ] Second `enrich` run makes zero API calls (cache hit verified via mock)
- [ ] `cargo fmt --check`, `cargo clippy -- -D warnings`, `cargo test` PASS

---

## Phase 3: Review Pipeline — Code Checks & AI Review

- [ ] **Task 6**: Implement `review_checks.rs` validator gates (A-045, A-046)
  - [ ] Jargon/private phrases must literally appear in overview/claims (drop invented)
  - [ ] `suggested_overview` prose-linted, length-checked, no-new-facts (`check_suggestion_facts` called)
  - [ ] Verdict indices in range, one per claim
  - [ ] Record `suggestion_rejected` when suggestion discarded
  - [ ] Unit tests for each gate
  - **Files**: `src/review_ai.rs`, `src/review_checks.rs`

- [ ] **Task 7**: Wire `review run` command (pass all flags, exit codes, report.md)
  - [ ] Forward `--force`, `--project`, `--allow-same-model`, `--facts`, `--draft`, `--overrides`
  - [ ] Same-model rule: refuse when `[review] model == [ai] model` (unless `--allow-same-model`)
  - [ ] Warn on shared provider prefix
  - [ ] Exit code 2 when any reviewer call fails
  - [ ] Write `data/review.report.md` (Markdown summary + flags)
  - [ ] `--dry-run` prints exact redacted request bodies, sends nothing, writes nothing
  - **Files**: `src/main.rs`, `src/review_checks.rs`, `src/review_ai.rs`

### Checkpoint 3: Review Core
- [ ] `review run --no-ai` produces report with all code checks
- [ ] `review run` with AI works, validator gates catch bad responses
- [ ] Same-model rule enforced
- [ ] Exit codes 0/2 work correctly
- [ ] `review.report.md` written with summary table
- [ ] `cargo fmt --check`, `cargo clippy -- -D warnings`, `cargo test` PASS

---

## Phase 4: Interactive Review & Decisions

- [ ] **Task 8**: Wire `review` interactive command + fix approve gate + $EDITOR + format-preserving TOML
  - [ ] Call `review_ui::run_interactive_loop` from `main.rs`
  - [ ] **Block Approve** on error-severity checks (project_failed, evidence_unresolved, prose_lint, too_long, deny_term, related_dangling)
  - [ ] Warnings and AI flags need one confirmation
  - [ ] Edit opens `$EDITOR` if set, else line prompt
  - [ ] `save_overrides` preserves comments, key order, unknown keys using `toml_edit`
  - **Files**: `src/main.rs`, `src/review_ui.rs`, `src/decisions.rs`

- [ ] **Task 9**: Implement `review status` command (table + exit code 3)
  - [ ] Load report + draft + overrides, print table (project, decision, error count, warning count, stale)
  - [ ] Include narrative row
  - [ ] Exit 0 when no pending/stale, exit 3 otherwise
  - [ ] Uses `print_status_table` from `review_ui.rs`
  - **Files**: `src/main.rs`, `src/decisions.rs`

### Checkpoint 4: Interactive & Decisions
- [ ] `review` interactive loop runs, approve gate blocks errors
- [ ] `$EDITOR` edit works (test with `EDITOR=cat`)
- [ ] `overrides.toml` preserves comments and unknown keys
- [ ] `review status` prints table, exit 3 on pending/stale
- [ ] `cargo fmt --check`, `cargo clippy -- -D warnings`, `cargo test` PASS

---

## Phase 5: Narrative & Export

- [ ] **Task 10**: Implement `review narrative` command
  - [ ] Load approved active projects from overrides + draft
  - [ ] Generate narrative using M2 prompt (reuse logic)
  - [ ] Run code checks (prose_lint, jargon, deny_term)
  - [ ] Run AI reviewer (reusing review_ai with approved overviews as evidence)
  - [ ] Owner approve/edit/reject → saved to `data/narrative.review.json` and overrides
  - [ ] `--dry-run` prints request body
  - **Files**: `src/main.rs`, `src/narrative.rs`, `src/review_ai.rs`, `src/decisions.rs`

- [ ] **Task 11**: Fix `export.rs` bugs + export exit code 1
  - [ ] Fix `filter_related`: compare project *names* to exported project *names* (not repo_ids)
  - [ ] Fix `build_reviewed_activity`: compute real `approved_set_hash` from approved overrides
  - [ ] Re-run error checks at export, exit 1 on any error
  - [ ] Output validates against `schemas/reviewed.schema.json`
  - **Files**: `src/export.rs`, `src/decisions.rs`

### Checkpoint 5: Narrative & Export
- [ ] `review narrative` works end-to-end
- [ ] `review export` produces valid `reviewed.json`
- [ ] Related filtering correct (hidden project names absent)
- [ ] Narrative staleness correct (stale when approved set or any approved text changes)
- [ ] Export exits 1 on error
- [ ] `cargo fmt --check`, `cargo clippy -- -D warnings`, `cargo test` PASS

---

## Phase 6: AI Models Commands & Remaining Fixes

- [ ] **Task 12**: Implement `ai models --role review` picker + save
  - [ ] List models from API
  - [ ] Interactive picker (dialoguer Select)
  - [ ] Probe chosen model
  - [ ] Save to `config.toml` `[review] model`
  - [ ] Same behavior as enrich role
  - **Files**: `src/review_ai.rs`, `src/main.rs`

- [ ] **Task 13**: Fix language "Unknown" exclusion (A-017, A-042)
  - [ ] Map unknown extensions to `"Other"` (excluded by `EXCLUDED_LANGUAGES`)
  - [ ] `"Unknown"` no longer appears in top-3 or shares
  - **Files**: `src/languages.rs`

- [ ] **Task 14**: Implement `build_digest` max_bytes strategy (A-041)
  - [ ] Respect `max_bytes` parameter
  - [ ] Strategy: drop oldest commits → shorten README → fail
  - **Files**: `src/digest.rs`

- [ ] **Task 15**: Fix git.rs unwraps (A-011)
  - [ ] Replace `count.parse().unwrap_or(0)` with proper error
  - [ ] Replace `from_timestamp(0,0).unwrap()` with proper error
  - [ ] Replace `parts[1].lines().next().unwrap_or("")` with safe access
  - **Files**: `src/git.rs`

- [ ] **Task 16**: Fix scan.rs repo-id fallback (A-055)
  - [ ] Use `sha2::Sha256` of absolute path
  - [ ] Stable across platforms/versions
  - [ ] `id_source: "path"` in facts.json
  - **Files**: `src/scan.rs`

---

## Phase 7: Tests & Documentation

- [ ] **Task 17**: Add M3 acceptance criteria tests (A-056)
  - [ ] `review_checks.rs` unit tests for all check codes
  - [ ] `decisions.rs` unit tests for all decision functions (criterion 7)
  - [ ] Mock reviewer tests for criteria 5 (malformed responses), 6 (suggestion untouched), 15 (cache)
  - [ ] Deny-term sentinel test (criterion 2)
  - [ ] Format-preserving TOML test (criterion 7, 8)
  - **Files**: `src/review_checks.rs`, `src/decisions.rs`, `src/review_ai.rs`, `tests/integration_tests.rs`

- [ ] **Task 18**: Write `docs/tutorial/03-review.md` (A-057)
  - [ ] Cover: enums as state machines, pure core/thin shell, reuse through traits, hashing, word-boundary matching, Option ordering, format-preserving TOML, collecting errors
  - [ ] Each concept: what, why, file:line, "try breaking this" with expected compiler error
  - [ ] Append to `docs/concepts.md` (concept → file)
  - [ ] 2+ new facts in `docs/rust-fun-facts.md`
  - **Files**: `docs/tutorial/03-review.md`, `docs/concepts.md`, `docs/rust-fun-facts.md`

- [ ] **Task 19**: End-to-end mock test (A-023, A-056)
  - [ ] Integration test creates temp git repos
  - [ ] Runs full pipeline with mock AI
  - [ ] Verifies `reviewed.json` output matches expectations
  - [ ] No real network calls
  - **Files**: `tests/integration_tests.rs`

### Checkpoint 6: Complete
- [ ] All 58 audit findings addressed
- [ ] All 18 M3 acceptance criteria have tests
- [ ] Tutorial written and reviewed
- [ ] `cargo fmt --check` PASS
- [ ] `cargo clippy -- -D warnings` PASS
- [ ] `cargo test` PASS (all unit + integration)

---

## Parallelization Notes
- **After Checkpoint 1**: Tasks 13, 14, 15, 16 are independent — can run in parallel
- **After Checkpoint 3**: Tasks 10 and 11 can proceed independently
- **Sequential chain**: 1→2→3→4→5→6→7→8→9→10→11 (must be in order)
- **Coordination needed**: Tasks 8 and 11 both touch `decisions.rs` and `export.rs`