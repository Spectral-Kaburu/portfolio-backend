# Implementation Plan: Fix Portfolio Engine Audit Findings (Round 4)

## Overview
This plan addresses 58 findings from the Round 4 audit (A-001 through A-058). The repo has M1 (scan) complete and tested, M2 (enrich) implemented but unwired/unredacted, M3 (review) implemented in modules but unreachable from CLI. The plan slices work **vertically** — each task delivers a working end-to-end path — ordered by dependency graph.

## Architecture Decisions
1. **Vertical slicing**: Fix the minimal blocking path first (`ai select` → `enrich` → `review run` → `review export`) so the pipeline runs end-to-end, then fix correctness bugs in the pipeline.
2. **Redaction first**: `redact::redact` must be called before any AI request is built — this is a privacy gate (M2 §40, M3 criterion 3).
3. **Format-preserving TOML**: Add `toml_edit` dependency for `save_overrides` (A-051) as it's a hard spec requirement.
4. **Cache implementation**: File-based cache keyed by sha256(digest+prompt_version+model) — reuses M2 mock server patterns.
5. **Exit codes**: Use `std::process::ExitCode` (Rust 1.67+) throughout.

## Dependency Graph
```
cache.rs (foundation)
    │
    ├── pickers.rs (ai select)
    │       │
    │       └── enrich.rs (needs cache + pickers for ai=true)
    │               │
    │               └── review_checks.rs run_review (needs enrich output + cache + redaction)
    │                       │
    │                       ├── review_ui.rs run_interactive_loop (needs review report)
    │                       │
    │                       ├── decisions.rs run_status (needs report + draft + overrides)
    │                       │
    │                       ├── narrative.rs (needs approved projects + cache + redaction)
    │                       │
    │                       └── export.rs (needs approved non-stale projects + decisions)
    │
    ├── redact.rs (already works, just needs call sites)
    │
    └── main.rs wiring (connects all commands)
```

## Task List

### Phase 1: Foundation — Cache & Redaction (Blocks Everything)

#### Task 1: Implement file-based cache (`cache.rs`)
**Description:** Replace stub `Cache` with a working file cache keyed by sha256(digest + prompt_version + model). Used by both `enrich` and `review_ai`.

**Acceptance criteria:**
- [ ] `Cache::new(path)` creates/loads cache directory
- [ ] `make_key(digest, prompt_version, model)` returns stable sha256 hex
- [ ] `get(key)` returns cached entry on hit, `None` on miss
- [ ] `set(key, entry)` writes atomically (temp + rename)
- [ ] Cache persists across CLI invocations
- [ ] `cargo test` passes (new unit tests for cache)

**Verification:**
- [ ] `cargo test cache::tests` passes
- [ ] Manual: run `enrich` twice with `--force=false`, second run makes zero API calls (verify via mock)

**Dependencies:** None

**Files:**
- `src/cache.rs`
- `tests/integration_tests.rs` (add cache integration test)

**Estimated scope:** Medium (3-5 files)

---

#### Task 2: Wire `redact::redact` into enrichment request building
**Description:** Call `redact::redact` on the overview, claims, and evidence texts before building the enrichment request. Also apply to reviewer request.

**Acceptance criteria:**
- [ ] `build_enrichment_request` (or `call_enrichment`) redacts user content before sending
- [ ] `build_reviewer_request` redacts overview, claims, evidence texts, code flags
- [ ] Redaction count logged at debug level
- [ ] No sensitive patterns leak in request bodies (verify with `--dry-run`)
- [ ] `cargo test redact::tests` still passes

**Verification:**
- [ ] `enrich --dry-run` shows `[REDACTED]` markers in printed bodies
- [ ] `review run --dry-run` shows `[REDACTED]` markers
- [ ] Sentinel test: inject fake API key in facts, verify it's redacted in request

**Dependencies:** Task 1 (cache must work for enrich to complete)

**Files:**
- `src/enrich.rs` (call_enrichment, build_enrichment_user_content)
- `src/review_ai.rs` (build_reviewer_request, call_reviewer)
- `src/redact.rs` (ensure `#[allow(dead_code)]` removed from `redact`)

**Estimated scope:** Medium (3-5 files)

---

#### Task 3: Fix `evidence_resolves` false positives & resolve evidence refs to texts
**Description:** 
- Remove the `"E1"` fallback in `enrich.rs:329` — let missing evidence be a validation failure
- In `review_checks.rs`, resolve evidence refs (`commit:abc`, `readme`, `manifest:kind`, `stats`) to actual texts from `facts.json` before passing to reviewer

**Acceptance criteria:**
- [ ] `enrich.rs` no longer injects `"E1"` — validation fails if model omits evidence
- [ ] `review_checks.rs` `run_review` resolves each claim's evidence refs to texts
- [ ] Resolved texts truncated like M2 digest (max chars per evidence)
- [ ] Resolved texts are redacted before reviewer call
- [ ] `evidence_unresolved` check only fires for genuinely unresolved refs

**Verification:**
- [ ] Unit test: enrich a project where model omits evidence → failure recorded
- [ ] Unit test: reviewer receives resolved evidence texts, not refs
- [ ] Integration: `review run` on fixture with valid refs → no `evidence_unresolved` errors

**Dependencies:** Task 2 (redaction must work on resolved texts)

**Files:**
- `src/enrich.rs` (validate_enrichment_response)
- `src/review_checks.rs` (run_review, evidence_resolves, new resolve_evidence_texts)
- `src/redact.rs` (reuse)

**Estimated scope:** Medium (3-5 files)

---

### Phase 2: Unblock Pipeline — `ai select` & `enrich` End-to-End

#### Task 4: Implement `pickers.rs` with dialoguer MultiSelect
**Description:** Build interactive project picker for `ai select` command. Writes `ai = true` to `overrides.toml` preserving comments.

**Acceptance criteria:**
- [ ] `pick_projects(facts)` shows interactive MultiSelect with project names + repo_ids
- [ ] Returns selected repo_ids
- [ ] `load_selection(overrides_path)` reads current `ai = true` projects
- [ ] Selection written to `overrides.toml` preserving comments/unknown keys (needs `toml_edit`)
- [ ] `ai select` command in `main.rs` calls picker and saves

**Verification:**
- [ ] Manual: run `ai select`, pick projects, verify `overrides.toml` has `ai = true`
- [ ] Unit test: `load_selection` parses existing overrides
- [ ] `cargo test pickers::tests` passes

**Dependencies:** Task 1 (cache), need `toml_edit` in Cargo.toml

**Files:**
- `src/pickers.rs` (full implementation)
- `src/main.rs` (AiSelect command handler)
- `Cargo.toml` (add `toml_edit = "0.22"`)

**Estimated scope:** Medium (3-5 files)

---

#### Task 5: Wire `enrich` end-to-end (remove stub markers, pass flags)
**Description:** 
- Remove `[NOT IMPLEMENTED]` from `Enrich` command help
- Pass `--force` and `--dry-run` through to `enrich::enrich`/`dry_run`
- Ensure `enrich` only processes projects with `ai = true` in overrides
- Cache integration working (Task 1)

**Acceptance criteria:**
- [ ] `enrich --help` shows real help, not stub
- [ ] `enrich --dry-run` prints redacted request bodies, sends nothing
- [ ] `enrich --force` bypasses cache
- [ ] Only opted-in projects (`ai = true`) are enriched
- [ ] Output written to `data/enriched.draft.json`

**Verification:**
- [ ] `cargo test enrich::tests` passes
- [ ] Integration: `scan → ai select → enrich --dry-run → enrich` works

**Dependencies:** Task 1, Task 2, Task 4

**Files:**
- `src/main.rs` (Enrich command handler)
- `src/enrich.rs` (ensure force/dry_run passed to call_enrichment)

**Estimated scope:** Small (1-2 files)

---

### Phase 3: Review Pipeline — Code Checks & AI Review

#### Task 6: Implement `review_checks.rs` validator gates (A-045, A-046)
**Description:** Complete `validate_structure` with all spec gates:
- Jargon/private phrases must literally appear in overview/claims (drop invented)
- `suggested_overview` prose-linted, length-checked, no-new-facts (call `check_suggestion_facts`)
- Verdict indices in range, one per claim
- Record `suggestion_rejected` when suggestion discarded

**Acceptance criteria:**
- [ ] All 6 gates implemented in `validate_structure`
- [ ] `check_suggestion_facts` called and tested
- [ ] Unit tests for each gate (invented jargon dropped, bad suggestion rejected, etc.)
- [ ] `ai_review_failed` recorded on second repair failure

**Verification:**
- [ ] `cargo test review_ai::tests` passes (add gate tests)
- [ ] Mock reviewer returning invalid responses → gates catch them

**Dependencies:** Task 2 (redaction), Task 3 (evidence texts)

**Files:**
- `src/review_ai.rs` (validate_structure, call check_suggestion_facts)
- `src/review_checks.rs` (prose_lint_checks reused)

**Estimated scope:** Medium (3-5 files)

---

#### Task 7: Wire `review run` command (pass all flags, exit codes)
**Description:** 
- Forward `--force`, `--project`, `--allow-same-model`, `--facts`, `--draft`, `--overrides` to `run_review`
- Implement same-model rule (refuse when `[review] model == [ai] model`, warn on shared provider prefix)
- Exit code 2 when any reviewer call fails
- Write `data/review.report.md` (Markdown) in addition to JSON
- `--dry-run` prints exact redacted request bodies

**Acceptance criteria:**
- [ ] All flags accepted and used
- [ ] Same-model rule enforced (unless `--allow-same-model`)
- [ ] Exit code 2 on reviewer failures
- [ ] `review.report.md` written with summary table + flags per project
- [ ] `--dry-run` prints request bodies, sends nothing, writes nothing

**Verification:**
- [ ] `review run --no-ai` works (already works per audit)
- [ ] `review run --dry-run` prints bodies with `[REDACTED]`
- [ ] Same-model refusal test
- [ ] Exit code 2 verified with mock reviewer failure

**Dependencies:** Task 2, Task 3, Task 6

**Files:**
- `src/main.rs` (ReviewRun command handler)
- `src/review_checks.rs` (run_review signature + implementation)
- `src/review_ai.rs` (same-model check)

**Estimated scope:** Medium (3-5 files)

---

### Phase 4: Interactive Review & Decisions

#### Task 8: Wire `review` interactive command + fix approve gate (A-049, A-050, A-051)
**Description:**
- Call `review_ui::run_interactive_loop` from `main.rs`
- Block **Approve** on error-severity checks (spec: "Errors block approval until edited. No error overridable.")
- Implement `$EDITOR` fallback for Edit action
- Fix `save_overrides` to preserve comments/unknown keys using `toml_edit`

**Acceptance criteria:**
- [ ] `review` command launches interactive loop
- [ ] Approve blocked when any error check present (project_failed, evidence_unresolved, prose_lint, too_long, deny_term, related_dangling)
- [ ] Warnings and AI flags need one confirmation
- [ ] Edit opens `$EDITOR` if set, else line prompt
- [ ] `overrides.toml` preserves comments, key order, unknown keys

**Verification:**
- [ ] Manual: run `review`, try to approve project with error → blocked
- [ ] Manual: edit with `$EDITOR=cat` → works
- [ ] Unit test: `save_overrides` preserves comments
- [ ] `cargo test review_ui::tests` passes (add tests)

**Dependencies:** Task 7 (review report must exist), Task 4 (toml_edit)

**Files:**
- `src/main.rs` (Review command handler)
- `src/review_ui.rs` (run_interactive_loop: approve gate, $EDITOR)
- `src/decisions.rs` (save_overrides using toml_edit)

**Estimated scope:** Large (5+ files) — **break into subtasks if needed**

---

#### Task 9: Implement `review status` command (A-007b, A-053 exit code 3)
**Description:** Wire `decisions::run_status` to load report + draft + overrides, print table, exit 3 if pending/stale remain.

**Acceptance criteria:**
- [ ] `review status` prints table (project, decision, error count, warning count, stale marker)
- [ ] Narrative row included
- [ ] Exit code 0 when no pending/stale, exit code 3 otherwise
- [ ] Uses `print_status_table` from `review_ui.rs`

**Verification:**
- [ ] `review status` on clean state → exit 0
- [ ] `review status` with pending → exit 3, shows table
- [ ] `cargo test decisions::tests` passes

**Dependencies:** Task 7, Task 8

**Files:**
- `src/main.rs` (ReviewStatus handler)
- `src/decisions.rs` (run_status implementation)

**Estimated scope:** Small (1-2 files)

---

### Phase 5: Narrative & Export

#### Task 10: Implement `review narrative` command
**Description:** Generate narrative from approved active projects only, run code checks + AI review, let owner approve/edit/reject.

**Acceptance criteria:**
- [ ] `review narrative` loads approved active projects from overrides + draft
- [ ] Generates narrative using M2 prompt (reuse `generate_narrative` logic)
- [ ] Runs code checks (prose_lint, jargon, deny_term)
- [ ] Runs AI reviewer (reusing review_ai with approved overviews as evidence)
- [ ] Owner can approve/edit/reject → saved to `data/narrative.review.json` and overrides
- [ ] `--dry-run` prints request body

**Verification:**
- [ ] `review narrative --dry-run` prints body
- [ ] `review narrative --no-ai` runs code checks only
- [ ] Approved narrative appears in `review export` output

**Dependencies:** Task 2, Task 6, Task 7, Task 8

**Files:**
- `src/main.rs` (ReviewNarrative handler)
- `src/narrative.rs` (full implementation)
- `src/review_ai.rs` (reuse for narrative review)
- `src/decisions.rs` (narrative decision functions)

**Estimated scope:** Medium (3-5 files)

---

#### Task 11: Fix `export.rs` bugs (A-047, A-048) + export exit code 1
**Description:**
- Fix `filter_related`: compare project *names* to exported project *names* (not repo_ids)
- Fix `build_reviewed_activity`: compute real `approved_set_hash` from approved overrides
- Re-run error checks at export, exit 1 on any error

**Acceptance criteria:**
- [ ] `related` in `reviewed.json` contains only exported project names
- [ ] `recent_activity` present when narrative approved and not stale
- [ ] Staleness: narrative stale when approved set or any approved text changes
- [ ] Export exits 1 if any included text has error-level check
- [ ] Output validates against `schemas/reviewed.schema.json`

**Verification:**
- [ ] `review export` writes valid `reviewed.json`
- [ ] Schema validation passes
- [ ] Related filtering test: hidden project name absent from related
- [ ] Narrative staleness test

**Dependencies:** Task 8 (decisions must be correct), Task 10 (narrative)

**Files:**
- `src/export.rs` (filter_related, build_reviewed_activity, run_export)
- `src/decisions.rs` (compute approved_set_hash)

**Estimated scope:** Medium (3-5 files)

---

### Phase 6: AI Models Commands & Remaining Fixes

#### Task 12: Implement `ai models --role review` picker + save
**Description:** Mirror `enrich` role picker: list models, probe chosen, refuse failed probe, save to `[review] model`.

**Acceptance criteria:**
- [ ] `ai models --role review` lists models from API
- [ ] Interactive picker (dialoguer Select)
- [ ] Probe chosen model
- [ ] Save to `config.toml` `[review] model`
- [ ] Same behavior as enrich role

**Verification:**
- [ ] Manual: run command, pick model, verify config.toml
- [ ] Unit test: probe failure → not saved

**Dependencies:** Task 4 (picker pattern), Task 5 (enrich models works)

**Files:**
- `src/review_ai.rs` (run_ai_models_review)
- `src/main.rs` (already wired)

**Estimated scope:** Small (1-2 files)

---

#### Task 13: Fix language "Unknown" exclusion (A-017, A-042)
**Description:** Map unknown extensions to `"Other"` (excluded by `EXCLUDED_LANGUAGES`) instead of `"Unknown"`.

**Acceptance criteria:**
- [ ] `languages.rs` maps unknown → `"Other"`
- [ ] `"Unknown"` no longer appears in top-3 or shares
- [ ] `cargo test languages::tests` passes

**Verification:**
- [ ] Unit test: unknown extension → "Other" → excluded
- [ ] Integration: scan repo with unknown ext → not in language mix

**Dependencies:** None (independent)

**Files:**
- `src/languages.rs` (map_extension)

**Estimated scope:** XS (1 file)

---

#### Task 14: Implement `build_digest` max_bytes strategy (A-041)
**Description:** Implement drop-oldest → shorten-README → fail strategy when digest exceeds `max_bytes`.

**Acceptance criteria:**
- [ ] `build_digest` respects `max_bytes` parameter
- [ ] Strategy: drop oldest commits first, then shorten README, then fail with error
- [ ] `cargo test digest::tests` passes

**Verification:**
- [ ] Unit test: oversized digest → truncated per strategy
- [ ] Integration: large repo scan → digest within limit

**Dependencies:** None (independent)

**Files:**
- `src/digest.rs` (build_digest)

**Estimated scope:** Small (1-2 files)

---

#### Task 15: Fix git.rs unwraps (A-011)
**Description:** Replace remaining `unwrap()` calls with proper error handling using `.context()`.

**Acceptance criteria:**
- [ ] `count.parse().unwrap_or(0)` → `.context("parse count")?`
- [ ] `from_timestamp(0,0).unwrap()` → proper error
- [ ] `parts[1].lines().next().unwrap_or("")` → safe access
- [ ] No `unwrap()` outside tests in git.rs

**Verification:**
- [ ] `cargo clippy -- -D warnings` clean
- [ ] `cargo test` passes

**Dependencies:** None (independent)

**Files:**
- `src/git.rs`

**Estimated scope:** XS (1 file)

---

#### Task 16: Fix scan.rs repo-id fallback (A-055)
**Description:** Replace `DefaultHasher` with portable sha256/md5 of the path.

**Acceptance criteria:**
- [ ] Repo-id fallback uses `sha2::Sha256` of absolute path
- [ ] Stable across platforms/versions
- [ ] `id_source: "path"` in facts.json

**Verification:**
- [ ] Same repo path → same repo_id on different machines
- [ ] `cargo test scan::tests` passes

**Dependencies:** None (independent)

**Files:**
- `src/scan.rs`

**Estimated scope:** XS (1 file)

---

### Phase 7: Tests & Documentation (Teaching Deliverables)

#### Task 17: Add M3 acceptance criteria tests (A-056)
**Description:** Unit tests for review_checks, decisions, mock reviewer for criteria 5/6/15, deny-term sentinel, format-preserving TOML.

**Acceptance criteria:**
- [ ] `review_checks.rs` unit tests for all check codes
- [ ] `decisions.rs` unit tests for all decision functions (criterion 7)
- [ ] Mock reviewer tests for criteria 5 (malformed responses), 6 (suggestion untouched until accepted), 15 (cache)
- [ ] Deny-term sentinel test (criterion 2)
- [ ] Format-preserving TOML test (criterion 7, 8)

**Verification:**
- [ ] `cargo test` all new tests pass
- [ ] Coverage: all 18 M3 criteria have at least one test

**Dependencies:** Tasks 6, 8, 11

**Files:**
- `src/review_checks.rs` (add `#[cfg(test)]` module)
- `src/decisions.rs` (add tests)
- `src/review_ai.rs` (add mock reviewer tests)
- `tests/integration_tests.rs` (add e2e mock tests)

**Estimated scope:** Large (5+ files) — **break into subtasks**

---

#### Task 18: Write `docs/tutorial/03-review.md` (A-057)
**Description:** M3 Lesson 3 covering: enums as state machines, pure core with thin shell, reuse through traits, hashing for change detection, word-boundary matching, Option ordering, format-preserving TOML edits, collecting errors.

**Acceptance criteria:**
- [ ] Tutorial covers all concepts listed in M3 spec §157
- [ ] Each concept: what, why, file:line, "try breaking this" exercise with expected compiler error
- [ ] Appended to `docs/concepts.md` (concept → file)
- [ ] 2+ new facts in `docs/rust-fun-facts.md`

**Verification:**
- [ ] Human reviews tutorial for clarity
- [ ] Concepts.md and rust-fun-facts.md updated

**Dependencies:** All implementation tasks (doc reflects final code)

**Files:**
- `docs/tutorial/03-review.md`
- `docs/concepts.md`
- `docs/rust-fun-facts.md`

**Estimated scope:** Medium (3-5 files)

---

#### Task 19: End-to-end mock test (A-023, A-056)
**Description:** Full `scan → enrich → review run → review export` test using M2 mock server.

**Acceptance criteria:**
- [ ] Integration test creates temp git repos
- [ ] Runs full pipeline with mock AI
- [ ] Verifies `reviewed.json` output matches expectations
- [ ] No real network calls

**Verification:**
- [ ] `cargo test` integration test passes
- [ ] Can run in CI

**Dependencies:** All prior tasks

**Files:**
- `tests/integration_tests.rs`

**Estimated scope:** Medium (1-2 files)

---

## Checkpoints

### Checkpoint 1: Foundation (After Tasks 1-3)
- [ ] Cache works and persists
- [ ] Redaction applied to all AI requests
- [ ] Evidence refs resolved to texts, no false positives
- [ ] `cargo fmt --check`, `cargo clippy -- -D warnings`, `cargo test` all pass

### Checkpoint 2: Pipeline Unblocked (After Tasks 4-5)
- [ ] `ai select` works, writes `ai = true` to overrides
- [ ] `enrich` runs end-to-end on opted-in projects
- [ ] `enrich --dry-run` shows redacted bodies
- [ ] Second `enrich` run makes zero API calls (cache hit)

### Checkpoint 3: Review Core (After Tasks 6-7)
- [ ] `review run --no-ai` produces report with all code checks
- [ ] `review run` with AI works, validator gates catch bad responses
- [ ] Same-model rule enforced
- [ ] Exit codes 0/2 work
- [ ] `review.report.md` written

### Checkpoint 4: Interactive & Decisions (After Tasks 8-9)
- [ ] `review` interactive loop runs, approve gate blocks errors
- [ ] `$EDITOR` edit works
- [ ] `overrides.toml` preserves comments
- [ ] `review status` prints table, exit 3 on pending/stale

### Checkpoint 5: Narrative & Export (After Tasks 10-11)
- [ ] `review narrative` works end-to-end
- [ ] `review export` produces valid `reviewed.json`
- [ ] Related filtering correct, narrative staleness correct
- [ ] Export exits 1 on error

### Checkpoint 6: Complete (After Tasks 12-19)
- [ ] All 58 audit findings addressed
- [ ] All M3 acceptance criteria tested
- [ ] Tutorial written
- [ ] `cargo fmt --check`, `cargo clippy -- -D warnings`, `cargo test` all pass

---

## Risks and Mitigations

| Risk | Impact | Mitigation |
|------|--------|------------|
| `toml_edit` API differs from `toml` | Medium | Prototype `save_overrides` early (Task 4); if issues, use `toml_edit` only for writes, `toml` for reads |
| Cache key collision | Low | Include prompt_version + model in key; sha256 is 256-bit |
| Redaction over-redacts (false positives) | Low | Spec allows false positives; test with real code patterns |
| dialoguer not testable in CI | Medium | Keep UI thin; core logic in pure functions (already done in decisions, review_checks) |
| Narrative generation reuses M2 prompt but with different evidence | Medium | Explicitly test narrative reviewer with approved overviews as evidence |
| Format-preserving TOML loses unknown keys | High | Test `save_overrides` with comments + unknown keys early |

---

## Open Questions
1. **M2 mock server reuse**: The audit says "M2 mock server exists" — confirm it's in `tests/ai_client_tests.rs` and compatible with reviewer calls.
2. **`schemas/reviewed.schema.json`**: Does it exist? If not, need to create it for export validation (M3 spec §106).
3. **`config.example.toml`**: Needs `[review]` section with defaults per M3 spec §22.
4. **`deny_terms` sentinel**: What sentinel value to use for test that never appears in requests?

---

## Parallelization Opportunities
- **Safe to parallelize** (after Checkpoint 1): Tasks 13, 14, 15, 16 are independent bug fixes
- **Safe to parallelize** (after Checkpoint 3): Task 10 (narrative) and Task 11 (export) can proceed independently
- **Must be sequential**: Tasks 1→2→3→4→5→6→7→8→9→10→11 (dependency chain)
- **Needs coordination**: Tasks 8 and 11 both touch `decisions.rs` and `export.rs` — sequence them

---

## Verification Before Starting
- [ ] `tasks/plan.md` and `tasks/todo.md` created (this step)
- [ ] Human reviews and approves plan
- [ ] No pre-existing incomplete plan overwritten