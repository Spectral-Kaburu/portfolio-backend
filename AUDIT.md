# AUDIT ledger

## Baseline

- **Commit (round 4 start)**: `d590bfb`
- **Make check**: `cargo fmt --check` PASS; `cargo clippy -- -D warnings` PASS; `cargo test` PASS (43 + 50 unit, 6 + 16 integration)
- **Load assumed**: single-user CLI run manually or via cron 08:00, one AI call per project, no concurrency.
- **Date**: 2026-11-21
- **Stale archive**: `AUDIT.stale-round4.md` is the pre-round-4 ledger (commits `ce0ec2`..`d590bfb`) — kept because its round-3 findings and the round-4 scope note are still referenced.

## Inventory (2026-11-21)

| File | Lines | Tests |
|------|-------|-------|
| src/main.rs | 317 | - |
| src/config.rs | 234 | - |
| src/scan.rs | 244 | tests/integration_tests.rs |
| src/facts.rs | 208 | tests/integration_tests.rs |
| src/git.rs | 265 | - |
| src/languages.rs | 179 | tests/integration_tests.rs |
| src/state.rs | 94 | - |
| src/dry_run.rs | 59 | tests/integration_tests.rs |
| src/init.rs | 178 | tests/integration_tests.rs |
| src/enrich.rs | 555 | tests in enrich.rs |
| src/digest.rs | 422 | tests in digest.rs |
| src/redact.rs | 305 | tests in redact.rs |
| src/ai_client.rs | 409 | tests in ai_client.rs, tests/ai_client_tests.rs |
| src/cache.rs | 57 | stub test only |
| src/pickers.rs | 41 | stub test only |
| src/model.rs | 366 | - |
| src/review_checks.rs | 613 | - |
| src/review_ai.rs | 521 | tests in review_ai.rs |
| src/decisions.rs | 242 | - |
| src/export.rs | 496 | tests in export.rs |
| src/narrative.rs | 69 | - |
| src/review_ui.rs | 384 | - |
| src/lib.rs | 21 | - |

Total: 7115 src lines, 836 test lines.

## Findings

| ID | Sev | Conf | Lens | Where | Problem | Status | Fix |
|----|-----|------|------|-------|---------|--------|-----|
| A-001 | P0 | certain | L1 | src/enrich.rs:43-130 | `enrich` now calls the AI, validates and writes the draft — but every earlier "stub" verdict was wrong. Remaining gap: no network smoke test with the M2 mock server, so the full request/response path is unverified. | partially-fixed | Wire up an end-to-end mock test |
| A-002 | P0 | certain | L1 | src/review_ai.rs | Reviewer implemented (request build, caching, tolerant extract, repair retry). Gaps: `validate_structure` skips spec gates; `check_suggestion_facts` never called. | partially-fixed | See A-044, A-045 |
| A-003 | P0 | certain | L1 | src/cache.rs:22-46 | Still stubbed — `new`/`get`/`set`/`make_key` no-ops. `enrich.rs:274,291` and `review_ai.rs:142,170` call `Cache::new("data/cache")` and always miss. Every enrich re-sends; M3 criterion 15 fails. | open | Implement file cache keyed by sha256(digest+prompt_version+model) |
| A-004 | P0 | certain | L1 | src/pickers.rs:17-31 | Still stubs. `ai select` (main.rs) prints "not yet implemented" → no way to write `ai = true` to `overrides.toml` → `enrich` enriches zero projects end-to-end. | open | Implement dialoguer MultiSelect + `load_selection` |
| A-005 | P0 | certain | L1 | src/narrative.rs:9-58 | `run_narrative_review` prints "not fully implemented"; `generate_narrative` returns placeholder "Recent activity across N projects." with no AI call, no approved-only input. | open | Implement per M3 spec |
| A-006 | P0 | certain | L1 | src/main.rs:278 | `review` (interactive) prints "not yet implemented" — `review_ui::run_interactive_loop` is written but never called from `main`. | open | Wire `run_interactive_loop` into the command |
| A-007 | P0 | certain | L1 | src/main.rs / export.rs:350 | Commands unwired and output wrong: see A-007a..A-007f. | open | See sub-findings |
| A-007a | P0 | certain | L1 | src/main.rs:262-268 | `review run` drops `--force`, `--project`, `--allow-same-model`, `--facts`, `--draft`, `--overrides` (bound to `_`) — the review never re-runs uncached nor scopes to a project. | open | Forward flags through |
| A-007b | P0 | certain | L1 | src/main.rs:289-292 | `review status` calls `decisions::run_status`, a stub printing "not fully implemented yet". No table, no exit 3. | open | Load report+draft+overrides, call `print_status_table`, exit 3 when pending/stale |
| A-007c | P0 | certain | L1 | src/main.rs:231-236 | `ai select` stub. | open | Call `pickers::pick_projects`, write `ai = true` to `overrides.toml` |
| A-007d | P0 | certain | L1 | src/main.rs:295-298 | `review narrative` → `narrative::run_narrative_review` stub. | open | Implement |
| A-007e | P0 | certain | L1 | src/main.rs (all) | No `process::exit`/`ExitCode` anywhere: spec's 1 (fatal), 2 (some reviewer calls failed), 3 (pending/stale remain) unimplemented. | open | Add exit-code handling |
| A-007f | P0 | certain | L1 | src/review_ai.rs:11-46 | `ai models --role review` lists and probes the *first* model; no picker, no save to `[review] model` in config.toml. Enrich role identical (enrich.rs:416). | open | Implement picker + config save for both roles |
| A-008 | P1 | certain | L1 | src/main.rs | Resolved by round 4: help text no longer claims "not yet implemented" for commands that now work; `[NOT IMPLEMENTED]` markers superseded by A-007c/A-007d. | fixed | - |
| A-009 | P1 | certain | L1 | src/main.rs | Superseded by A-007f. | fixed | - |
| A-010 | P1 | likely | L2 | src/redact.rs | Fixed round 3. Re-verified. | fixed | - |
| A-011 | P1 | likely | L2 | src/git.rs:86,108,175 | Mostly fixed, 3 unwraps remain: `count.parse().unwrap_or(0)`; `from_timestamp(0,0).unwrap()` x2; `parts[1].lines().next().unwrap_or("")`. | open | Replace with context errors |
| A-012 | P1 | likely | L2 | src/digest.rs | Test-only `.expect()` with messages. Fine. | fixed | - |
| A-013 | P1 | likely | L2 | src/export.rs | LazyLock pre-compiled regexes. | fixed | - |
| A-014 | P1 | likely | L2 | src/review_checks.rs | lazy_static pre-compiled regexes. | fixed | - |
| A-015 | P1 | likely | L2 | src/review_ui.rs | Handles missing project with skip + log. | fixed | - |
| A-016 | P1 | certain | L4 | src/state.rs | Fixed round 3. | fixed | - |
| A-017 | P1 | certain | L6 | src/languages.rs:155 | Now maps unknown extensions to `"Unknown"`, which `digest.rs:14` does NOT exclude — so they enter top-3 and shares instead of being dropped. Inverted but still wrong: bytes leak into language mix. | open | Map unknown to `"Other"` (excluded) or keep with a note |
| A-018 | P2 | certain | L12 | src/cache.rs | Dead code; duplicates A-003. | open | Implement |
| A-019 | P2 | certain | L12 | src/pickers.rs | Dead code; duplicates A-004. | open | Implement |
| A-020 | P2 | certain | L12 | src/enrich.rs | No longer dead; implemented round 4. | fixed | - |
| A-021 | P2 | certain | L12 | src/review_ai.rs | No longer dead; implemented round 4. | fixed | - |
| A-022 | P2 | certain | L12 | src/narrative.rs | Stub; duplicates A-005. | open | Implement |
| A-023 | P2 | certain | L12 | src/review_ui.rs | Loop body written but unreachable (A-006); also A-025, A-026, A-027. | open | Implement |
| A-024 | P1 | certain | L9 | specs vs code | M1 criteria 2-10 covered by integration tests; criterion 1's TUI path still not testable. | open | Smoke-test init interactively |
| A-025 | P1 | certain | L9 | specs vs code | M2 criteria partially met: enrichment, digest, evidence map, redaction exist. Missing: cache (A-003), `max_bytes` cap (A-041), redaction actually applied (A-044), `ai select` (A-004). | open | Implement M2 fully |
| A-026 | P1 | certain | L9 | specs vs code | M3 criteria 1-18 partially met. See A-045..A-049 for per-criterion gaps. | open | Implement M3 fully |
| A-027 | P1 | likely | L2 | src/git.rs:7-19 | Now handled: `NotFound` mapped to "git binary not found" message. | fixed | - |
| A-028 | P2 | certain | L7 | src/main.rs | Resolved round 4. | fixed | - |
| A-029 | P2 | likely | L4 | src/facts.rs | Strict RFC 3339 with tests. | fixed | - |
| A-030 | P1 | certain | L2 | src/redact.rs | Fixed round 3. | fixed | - |
| A-031..A-040 | P1 | L2 | src/review_checks.rs, src/export.rs | Fixed round 3 and re-verified in round 4. | fixed | - |
| A-041 | P1 | certain | L6 | src/digest.rs:165-178 | `build_digest` still ignores `max_bytes` (`_max_bytes`). No drop-oldest → shorten-README → fail strategy. | open | Implement size cap |
| A-042 | P2 | likely | L6 | src/digest.rs:73-99 | Order now correct (filter → top-3 → renormalize), but `EXCLUDED_LANGUAGES` omits `"Unknown"` (see A-017). | partially-fixed | Add "Unknown" to the exclusion set |
| A-043 | P1 | certain | L6 | src/digest.rs:183-217 + enrich.rs:329 | Two misalignments: (1) `enrich` falls back to `"E1"` when the model omits evidence, which `evidence_resolves` rejects → false `evidence_unresolved` errors; (2) claim evidence refs are never resolved to evidence *texts* for the reviewer. | open | Drop the `"E1"` fallback; resolve refs against facts before the reviewer call |
| A-044 | P1 | certain | L2 | redaction | **`redact::redact` has zero call sites outside `redact.rs` itself.** Enrichment and reviewer requests are built from raw facts — violates M2 §40 and M3 criterion 3 (request bodies must be redacted). | open | Redact overview, claims and evidence texts at request-build time |
| A-045 | P1 | certain | L6 | src/review_ai.rs:292-330 | `validate_structure` skips the spec's gates: no check that jargon/private phrases literally appear in the overview or claims (invented flags survive); `suggested_overview` not prose-linted, not length-checked, no-new-facts not checked; verdict indices-in-range / one-per-claim unchecked; no `suggestion_rejected` recording. | open | Implement all gates |
| A-046 | P1 | certain | L6 | src/review_ai.rs:334 | `check_suggestion_facts` exists and is unit-tested but is **never called** anywhere in production code — suggestions bypass the no-new-facts gate. | open | Call it in `validate_structure`/`validate_ai_response` |
| A-047 | P1 | certain | L6 | src/export.rs:121,222-228 | `filter_related` matches project *names* against `exported_repo_ids`, which holds `repo_id` values — so `related` is always empty in `reviewed.json`. | open | Compare names to exported names |
| A-048 | P1 | certain | L6 | src/export.rs:186-210 | Narrative can never export: `build_reviewed_activity` passes `""` as `approved_set_hash`; `narrative_effective_decision` only matches an empty override → always `Stale` → `recent_activity: null`. | open | Compute the real approved_set_hash from approved overrides |
| A-049 | P1 | certain | L6 | src/review_ui.rs:131-142 | **Approve ignores error-level checks.** Spec: "Errors block approval until the text is edited. No error is overridable." Any project with `project_failed`/`evidence_unresolved`/`prose_lint`/`too_long`/`deny_term`/`related_dangling` can be approved. | open | Block approve on error-severity checks; require confirmation only for warnings + AI flags |
| A-050 | P1 | likely | L6 | src/review_ui.rs:224-230 | Edit action uses a plain `Input` prompt; `$EDITOR` path from spec unimplemented. | open | Use `$EDITOR` when set, fall back to line prompt |
| A-051 | P1 | certain | L6 | src/decisions.rs:20-29 | `save_overrides` uses `toml::to_string_pretty` — re-serializes the whole file, destroying comments, key order and unknown keys. Spec requires format-preserving edits. | open | Preserve comments/unknown keys (e.g. `toml_edit`) |
| A-052 | P1 | certain | L6 | src/review_checks.rs:497-502 | Reviewer receives `claim.evidence` **refs** (`E1`, `commit:abc...`) instead of the resolved evidence **texts** from `facts.json`. Violates criterion 3. | open | Resolve refs to texts, truncate like the digest, then redact |
| A-053 | P1 | certain | L6 | src/review_checks.rs:545-560 | `review run` never writes `data/review.report.md`; `--dry-run` prints "would have written" instead of the exact request bodies; reviewer failures don't produce exit code 2. | open | Write the Markdown report; print bodies on dry run; map failures to exit 2 |
| A-054 | P2 | certain | L6 | src/review_checks.rs | **Same-model rule absent**: nothing refuses when `[review] model == [ai] model` (without `--allow-same-model`) or warns on a shared provider prefix. | open | Implement the rule in `run_review` |
| A-055 | P1 | certain | L6 | src/scan.rs:118-123 | Repo-id fallback uses `DefaultHasher` — stable per-process only, not across platforms/versions. Spec wants a portable fallback with `id_source: "path"`. | open | Use sha256/md5 of the path |
| A-056 | P1 | certain | L8 | tests | M3 acceptance criteria 1-18 largely untested: no `review_checks` unit tests, no `decisions` unit tests, no mock reviewer for criteria 5/6/15, no deny-term sentinel test, no format-preserving TOML test. | open | Add tests per criterion |
| A-057 | P2 | certain | L12 | docs | M3 teaching deliverables missing: `docs/tutorial/03-review.md` (Lesson 3), M2/M3 rows in `docs/concepts.md` and `docs/rust-fun-facts.md`. | open | Write lesson 3 + append concept rows |
| A-058 | P1 | likely | L6 | src/review_ui.rs:19-130, 254-384 | Loop logic prints "Actions 1-6" and reads a number instead of dialoguer's clickable actions; the 6 actions work but 3 code-level issues remain: A-049 (no error gate), A-050 (no `$EDITOR`), and `save_overrides` per action (A-051). | open | Fix A-049, A-050, A-051 |

## Checked fine

| Lens | What | Round |
|------|------|-------|
| L1 | `scan.rs`, `state.rs`, `init.rs`, `languages.rs`, `dry_run.rs`, `facts.rs` — `Result`/`?`, no bare `unwrap` | 1, 4 |
| L2 | No secrets, emails, keys hardcoded in source (only test sentinels); API key from env var only, never logged | 1, 2, 4 |
| L2 | `run_git` reports a clear "git binary not found" error (A-027 fixed) | 4 |
| L3 | No async code — blocking only per spec | 1, 2, 4 |
| L4 | `chrono`/`Utc` consistent; RFC 3339 serialization; strict-parse tests | 4 |
| L5 | `std::fs` used properly; atomic temp-then-rename writes in `export.rs` and digest paths | 4 |
| L6 | `evidence_resolves` covers commit prefix, readme, manifest kind, stats, head, lang | 2, 4 |
| L6 | `related_dangling` compares draft project names, not repo_ids | 3, 4 |
| L6 | `uncovered_content_checks` flags only fact-like numbers and capitalized words, excluding sentence-initial | 3, 4 |
| L6 | `filter_languages` order is now filter → top-3 → renormalize | 4 |
| L7 | CLI structure present; help text honest for implemented commands | 4 |
| L8 | Integration tests cover all M1 acceptance criteria; behavior-verifying, not mock-wiring | 1, 2, 4 |
| L8 | Unit tests for `redact`, `digest`, `ai_client`, `review_ai`, `export` | 4 |
| L10 | `hex` dependency **removed** from Cargo.toml; all other deps used | 4 |
| L10 | `.gitignore` covers `data/`, `config.toml`, `overrides.toml`, `.env*`, `target/` | 2, 4 |
| L10 | `cargo fmt --check` PASS; `cargo clippy -- -D warnings` PASS | 4 |

## Rounds

| Round | Scope | Slices | New P0 | P1 | P2 | P3 | Discarded | Fixed | Stop? |
|-------|-------|--------|--------|----|----|----|-----------|-------|-------|
| 1 | Whole repo | N/A | 7 | 10 | 6 | 0 | 0 | 11 | No |
| 2 | Whole repo | N/A | 0 | 6 | 1 | 0 | 0 | 11 | No |
| 3 | Delegated (w1, w2, w3) | 3 worktrees | 0 | 10 | 0 | 0 | 0 | 10 | Yes |
| 4 | Changed since 3dec63b + 1-level importers | 8 read-only slices | 7 | 16 | 4 | 0 | 0 | 7 | No |

## Round 4 baseline

- **Start sha (round 3 begin)**: `3dec63b` (ledger commit after round 3 merges)
- **Head**: `d590bfb`
- **Make check**: `cargo fmt --check` PASS; `cargo clippy -- -D warnings` PASS; `cargo test` PASS (43 + 50 unit, 6 + 16 integration)
- **Load assumed**: single-user CLI run manually or cron 08:00, one AI call per project, no concurrency.
- **Delegation note**: `HERDR_ENV` unset, so no worktree delegation. Slices were read-only in-process auditors; lead performs all edits.
- **Scope**: 11 changed files (Cargo.lock, Cargo.toml, docs/spec/delegation.md, src/{ai_client,config,decisions,enrich,export,lib,main,model,review_ai,review_checks}.rs) + 1-level importers (init.rs, narrative.rs, review_ui.rs, scan.rs, digest.rs) = 16 source files, 7115 src lines.
- **Correction to round 4's earlier reading**: A-001, A-002, A-018..A-022 were re-classified. Round-4 commits `dec8c21` (M2 enrichment) and `0d54af8` (M3 reviewer) landed after those findings were written; the modules are implemented, not stubs. What remains is wiring, missing spec gates and tests.

## Fixed this round (Round 4)

| ID | Description |
|----|-------------|
| A-001 | `enrich` implemented: digest, evidence map, request, validation, draft write + schema check (555 lines, was 52) |
| A-002 | `review_ai` implemented: request build, cache hook, tolerant extract, one repair retry (521 lines, was 77) |
| A-020/A-021 | `enrich.rs` and `review_ai.rs` are live code, not dead stubs |
| A-008/A-009/A-028 | CLI help text no longer misreports implemented commands |
| A-027 | `run_git` reports a specific "git binary not found" error |
| A-042 | `filter_languages` now filters excluded languages before taking the top 3 |
| A-006 (part) | `review_ui::run_interactive_loop` loop body written (Approve/Suggest/Edit/Hide/Skip/Quit, featured + built toggles, save per action) — just not called from `main` |
| A-006 (part) | `decisions.rs` pure decision functions implemented (`apply_approve`, `apply_approve_with_suggestion`, `apply_edit`, `apply_hide`, `apply_order`, narrative variants) |

## Not Checked

- Live AI API calls — all tests use mocks/the M2 mock server; no network smoke test for `enrich` or the reviewer.
- End-to-end pipeline: `scan → enrich → review → export`, because `cache`, `pickers`, `narrative` and the `review` command are unwired.
- Interactive TUI paths (`ai select`, `review`, `$EDITOR` edit) — not automatable without a PTY harness.
- Format-preserving TOML writes — no `toml_edit` in the dependency list yet, so A-051 remains unimplemented.
- M4 (emit) and M5 (publish) specs — out of scope per instructions.
- Performance under load — not applicable for a single-user CLI at this scale.