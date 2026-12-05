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
| A-001 | P0 | certain | L1 | src/enrich.rs:43-130 | `enrich` now calls the AI, validates and writes the draft — but every earlier "stub" verdict was wrong. Remaining gap: no network smoke test with the M2 mock server, so the full request/response path is unverified. | fixed | End-to-end local mock enrichment/reviewer paths and full suite verified; no real network used |
| A-002 | P0 | certain | L1 | src/review_ai.rs | Reviewer implemented (request build, caching, tolerant extract, repair retry). Gaps: `validate_structure` skips spec gates; `check_suggestion_facts` never called. | fixed | Validation gates, suggestion facts, caching and repair retry verified; independent two-round review PASS |
| A-003 | P0 | certain | L1 | src/cache.rs:22-46 | Still stubbed — `new`/`get`/`set`/`make_key` no-ops. `enrich.rs:274,291` and `review_ai.rs:142,170` call `Cache::new("data/cache")` and always miss. Every enrich re-sends; M3 criterion 15 fails. | fixed | Current cache is persistent; w1 added hit/miss, per-component key invalidation, corruption and path-safety regression tests |
| A-004 | P0 | certain | L1 | src/pickers.rs:17-31 | Still stubs. `ai select` (main.rs) prints "not yet implemented" → no way to write `ai = true` to `overrides.toml` → `enrich` enriches zero projects end-to-end. | fixed | PTY smoke selected a project, saved `ai = true`, and preserved comments/existing decision keys |
| A-005 | P0 | certain | L1 | src/narrative.rs:9-58 | `run_narrative_review` prints "not fully implemented"; `generate_narrative` returns placeholder "Recent activity across N projects." with no AI call, no approved-only input. | fixed | Approved-active-only narrative generation/review, checks and persistence merged; independent review PASS |
| A-006 | P0 | certain | L1 | src/main.rs:278 | `review` (interactive) prints "not yet implemented" — `review_ui::run_interactive_loop` is written but never called from `main`. | fixed | Bare `review` PTY smoke loaded fixtures, displayed the project and exited 0 on Quit |
| A-007 | P0 | certain | L1 | src/main.rs / export.rs:350 | Commands unwired and output wrong: see A-007a..A-007f. | fixed | All sub-findings A-007a…A-007f verified fixed through unit, mock, CLI and PTY checks |
| A-007a | P0 | certain | L1 | src/main.rs:262-268 | `review run` drops `--force`, `--project`, `--allow-same-model`, `--facts`, `--draft`, `--overrides` (bound to `_`) — the review never re-runs uncached nor scopes to a project. | fixed | All flags forwarded through `ReviewPaths` and runner options; explicit-path CLI regression passes |
| A-007b | P0 | certain | L1 | src/main.rs:289-292 | `review status` calls `decisions::run_status`, a stub printing "not fully implemented yet". No table, no exit 3. | fixed | Status table and exits 0/3 verified through nested CLI, including no-existing-narrative case |
| A-007c | P0 | certain | L1 | src/main.rs:231-236 | `ai select` stub. | fixed | Nested `ai select` command wired and verified through PTY, including format-preserving override save |
| A-007d | P0 | certain | L1 | src/main.rs:295-298 | `review narrative` → `narrative::run_narrative_review` stub. | fixed | Path-aware narrative command wired with `--force`; dry-run CLI regression passes |
| A-007e | P0 | certain | L1 | src/main.rs (all) | No `process::exit`/`ExitCode` anywhere: spec's 1 (fatal), 2 (some reviewer calls failed), 3 (pending/stale remain) unimplemented. | fixed | Fatal errors return 1; reviewer failures map to 2; status pending/stale maps to 3, with CLI/mock coverage |
| A-007f | P0 | certain | L1 | src/review_ai.rs:11-46 | `ai models --role review` lists and probes the *first* model; no picker, no save to `[review] model` in config.toml. Enrich role identical (enrich.rs:416). | fixed | Both roles list/pick/probe/save; failed probe writes nothing and custom `--config` paths honored in PTY tests |
| A-008 | P1 | certain | L1 | src/main.rs | Resolved by round 4: help text no longer claims "not yet implemented" for commands that now work; `[NOT IMPLEMENTED]` markers superseded by A-007c/A-007d. | fixed | - |
| A-009 | P1 | certain | L1 | src/main.rs | Superseded by A-007f. | fixed | - |
| A-010 | P1 | likely | L2 | src/redact.rs | Fixed round 3. Re-verified. | fixed | - |
| A-011 | P1 | likely | L2 | src/git.rs:86,108,175 | Mostly fixed, 3 unwraps remain: `count.parse().unwrap_or(0)`; `from_timestamp(0,0).unwrap()` x2; `parts[1].lines().next().unwrap_or("")`. | fixed | Replaced remaining fallbacks/expects with contextual handling; added malformed-output, empty-repo and real-git numstat tests |
| A-012 | P1 | likely | L2 | src/digest.rs | Test-only `.expect()` with messages. Fine. | fixed | - |
| A-013 | P1 | likely | L2 | src/export.rs | LazyLock pre-compiled regexes. | fixed | - |
| A-014 | P1 | likely | L2 | src/review_checks.rs | lazy_static pre-compiled regexes. | fixed | - |
| A-015 | P1 | likely | L2 | src/review_ui.rs | Handles missing project with skip + log. | fixed | - |
| A-016 | P1 | certain | L4 | src/state.rs | Fixed round 3. | fixed | - |
| A-017 | P1 | certain | L6 | src/languages.rs:155 | Now maps unknown extensions to `"Unknown"`, which `digest.rs:14` does NOT exclude — so they enter top-3 and shares instead of being dropped. Inverted but still wrong: bytes leak into language mix. | fixed | Current mapper uses `Other`; digest also excludes legacy `Unknown`, with unknown-byte regression tests |
| A-018 | P2 | certain | L12 | src/cache.rs | Dead code; duplicates A-003. | fixed | Live persistent cache verified with A-003 |
| A-019 | P2 | certain | L12 | src/pickers.rs | Dead code; duplicates A-004. | fixed | Live picker verified through `ai select` PTY smoke |
| A-020 | P2 | certain | L12 | src/enrich.rs | No longer dead; implemented round 4. | fixed | - |
| A-021 | P2 | certain | L12 | src/review_ai.rs | No longer dead; implemented round 4. | fixed | - |
| A-022 | P2 | certain | L12 | src/narrative.rs | Stub; duplicates A-005. | fixed | Live narrative module merged and reviewed with A-005 |
| A-023 | P2 | certain | L12 | src/review_ui.rs | Loop body written but unreachable (A-006); also A-025, A-026, A-027. | fixed | Interactive loop is wired and PTY-verified; remaining milestone-wide work is tracked by A-025/A-026 |
| A-024 | P1 | certain | L9 | specs vs code | M1 criteria 2-10 covered by integration tests; criterion 1's TUI path still not testable. | fixed | PTY smoke test selected an isolated fixture repo, exited 0 and wrote its root to config |
| A-025 | P1 | certain | L9 | specs vs code | M2 criteria partially met: enrichment, digest, evidence map, redaction exist. Missing: cache (A-003), `max_bytes` cap (A-041), redaction actually applied (A-044), `ai select` (A-004). | fixed | Cache, size cap, request redaction, picker and mock enrichment paths all verified |
| A-026 | P1 | certain | L9 | specs vs code | M3 criteria 1-18 partially met. See A-045..A-049 for per-criterion gaps. | fixed | Review, narrative, decisions, export, cache, model picker and exits all implemented; criteria 1-18 verified |
| A-027 | P1 | likely | L2 | src/git.rs:7-19 | Now handled: `NotFound` mapped to "git binary not found" message. | fixed | - |
| A-028 | P2 | certain | L7 | src/main.rs | Resolved round 4. | fixed | - |
| A-029 | P2 | likely | L4 | src/facts.rs | Strict RFC 3339 with tests. | fixed | - |
| A-030 | P1 | certain | L2 | src/redact.rs | Fixed round 3. | fixed | - |
| A-031..A-040 | P1 | L2 | src/review_checks.rs, src/export.rs | Fixed round 3 and re-verified in round 4. | fixed | - |
| A-041 | P1 | certain | L6 | src/digest.rs:165-178 | `build_digest` still ignores `max_bytes` (`_max_bytes`). No drop-oldest → shorten-README → fail strategy. | fixed | Current staged shrink verified with per-stage, final-failure and non-mutation regression tests |
| A-042 | P2 | likely | L6 | src/digest.rs:73-99 | Order now correct (filter → top-3 → renormalize), but `EXCLUDED_LANGUAGES` omits `"Unknown"` (see A-017). | fixed | Added `Unknown` to exclusions; filter/top-3/renormalization regression tests pass |
| A-043 | P1 | certain | L6 | src/digest.rs:183-217 + enrich.rs:329 | Two misalignments: (1) `enrich` falls back to `"E1"` when the model omits evidence, which `evidence_resolves` rejects → false `evidence_unresolved` errors; (2) claim evidence refs are never resolved to evidence *texts* for the reviewer. | fixed | E1 fallback removed; evidence refs resolve to facts texts before every reviewer call |
| A-044 | P1 | certain | L2 | redaction | **`redact::redact` has zero call sites outside `redact.rs` itself.** Enrichment and reviewer requests are built from raw facts — violates M2 §40 and M3 criterion 3 (request bodies must be redacted). | fixed | All outbound fields are redacted; deny-term/key sentinel tests and independent review PASS |
| A-045 | P1 | certain | L6 | src/review_ai.rs:292-330 | `validate_structure` skips the spec's gates: no check that jargon/private phrases literally appear in the overview or claims (invented flags survive); `suggested_overview` not prose-linted, not length-checked, no-new-facts not checked; verdict indices-in-range / one-per-claim unchecked; no `suggestion_rejected` recording. | fixed | All verdict, literal-flag, suggestion lint/length/no-new-facts and rejection-recording gates tested |
| A-046 | P1 | certain | L6 | src/review_ai.rs:334 | `check_suggestion_facts` exists and is unit-tested but is **never called** anywhere in production code — suggestions bypass the no-new-facts gate. | fixed | Production validation calls the no-new-facts gate; accepted/rejected suggestion cases covered |
| A-047 | P1 | certain | L6 | src/export.rs:121,222-228 | `filter_related` matches project *names* against `exported_repo_ids`, which holds `repo_id` values — so `related` is always empty in `reviewed.json`. | fixed | Exported-name filtering and hidden-name isolation covered by export tests; independent review PASS |
| A-048 | P1 | certain | L6 | src/export.rs:186-210 | Narrative can never export: `build_reviewed_activity` passes `""` as `approved_set_hash`; `narrative_effective_decision` only matches an empty override → always `Stale` → `recent_activity: null`. | fixed | Draft-aware approved-set hash drives fresh narrative export and staleness; independent review PASS |
| A-049 | P1 | certain | L6 | src/review_ui.rs:131-142 | **Approve ignores error-level checks.** Spec: "Errors block approval until the text is edited. No error is overridable." Any project with `project_failed`/`evidence_unresolved`/`prose_lint`/`too_long`/`deny_term`/`related_dangling` can be approved. | fixed | Live-text error gate and one advisory confirmation tested; independent review PASS |
| A-050 | P1 | likely | L6 | src/review_ui.rs:224-230 | Edit action uses a plain `Input` prompt; `$EDITOR` path from spec unimplemented. | fixed | PTY drove a real `$EDITOR`, saved the edited text, and verified line-prompt fallback remains in code/tests |
| A-051 | P1 | certain | L6 | src/decisions.rs:20-29 | `save_overrides` uses `toml::to_string_pretty` — re-serializes the whole file, destroying comments, key order and unknown keys. Spec requires format-preserving edits. | fixed | `toml_edit` preserves comments/unknown keys and removes cleared owned keys; regression tests and independent review PASS |
| A-052 | P1 | certain | L6 | src/review_checks.rs:497-502 | Reviewer receives `claim.evidence` **refs** (`E1`, `commit:abc...`) instead of the resolved evidence **texts** from `facts.json`. Violates criterion 3. | fixed | Evidence texts are resolved, truncated and redacted; project-isolation tests PASS |
| A-053 | P1 | certain | L6 | src/review_checks.rs:545-560 | `review run` never writes `data/review.report.md`; `--dry-run` prints "would have written" instead of the exact request bodies; reviewer failures don't produce exit code 2. | fixed | JSON/Markdown reports, exact-body no-write dry-run and exit-2 outcome verified |
| A-054 | P2 | certain | L6 | src/review_checks.rs | **Same-model rule absent**: nothing refuses when `[review] model == [ai] model` (without `--allow-same-model`) or warns on a shared provider prefix. | fixed | Same-model refusal, override and shared-provider warning tested |
| A-055 | P1 | certain | L6 | src/scan.rs:118-123 | Repo-id fallback uses `DefaultHasher` — stable per-process only, not across platforms/versions. Spec wants a portable fallback with `id_source: "path"`. | fixed | Current SHA-256 path fallback pinned with a known-answer test; `id_source` and processing covered |
| A-056 | P1 | certain | L8 | tests | M3 acceptance criteria 1-18 largely untested: no `review_checks` unit tests, no `decisions` unit tests, no mock reviewer for criteria 5/6/15, no deny-term sentinel test, no format-preserving TOML test. | fixed | 473 tests across six targets plus CLI/mock/PTY coverage for criteria 1-18; all-target clippy clean |
| A-057 | P2 | certain | L12 | docs | M3 teaching deliverables missing: `docs/tutorial/03-review.md` (Lesson 3), M2/M3 rows in `docs/concepts.md` and `docs/rust-fun-facts.md`. | fixed | Lesson 2/3 commands and all Lesson 3 references refreshed; Unicode explanation corrected; M2/M3 concept/fact sections separated |
| A-058 | P1 | likely | L6 | src/review_ui.rs:19-130, 254-384 | Loop logic prints "Actions 1-6" and reads a number instead of dialoguer's clickable actions; the 6 actions work but 3 code-level issues remain: A-049 (no error gate), A-050 (no `$EDITOR`), and `save_overrides` per action (A-051). | fixed | Both loops use typed dialoguer `Select` menus; PTY arrow-key edit/Quit passed and independent recheck found zero issues |
| A-059 | P1 | certain | L7 | src/main.rs command enums | Clap exposed flat `ai-models` / `review-run` commands instead of the specified `ai models`, `review run`, and bare `review`. Reproduced by `tests/cli_review_tests.rs`. | fixed | Added nested AI/review subcommands; focused CLI tests pass |
| A-060 | P1 | certain | L7 | src/main.rs `review export` args | `overrides` and `output` both claimed `-o`, causing Clap's uniqueness debug assertion to panic whenever export was built. | fixed | Kept `--output` long-only; export test now reaches module path handling |
| A-061 | P1 | certain | L6 | src/model.rs override types | A project-only `overrides.toml` failed to parse because `narrative`, `ai`, and `decision` had no Serde defaults despite Rust `Default` implementations. | fixed | Added container-level `#[serde(default)]`; status now evaluates decisions |
| A-062 | P1 | certain | L6 | src/git.rs numstat parsing | Blank line after the commit header makes `files_changed`, `insertions`, and `deletions` parse as zero. Reproduced by w1 against a fixture git repository. | fixed | Header/numstat line classification now skips blank separators; binary rows, saturation and real-git stats tested |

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
| 5 | Round-4 findings + integration regressions | 3 worker worktrees + independent reviews | 0 | 4 | 0 | 0 | 0 | 44 | Yes |

## Round 4 baseline

- **Start sha (round 3 begin)**: `3dec63b` (ledger commit after round 3 merges)
- **Head**: `d590bfb`
- **Make check**: `cargo fmt --check` PASS; `cargo clippy -- -D warnings` PASS; `cargo test` PASS (43 + 50 unit, 6 + 16 integration)
- **Load assumed**: single-user CLI run manually or cron 08:00, one AI call per project, no concurrency.
- **Scope**: 11 changed files (Cargo.lock, Cargo.toml, docs/spec/delegation.md, src/{ai_client,config,decisions,enrich,export,lib,main,model,review_ai,review_checks}.rs) + 1-level importers (init.rs, narrative.rs, review_ui.rs, scan.rs, digest.rs) = 16 source files, 7115 src lines.
- **Delegation note**: `HERDR_ENV` unset, so no worktree delegation. Slices were read-only in-process auditors; lead performs all edits.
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

## Round 5 fix-loop

- **Start sha**: `f53a050`; integration branch: `integration/audit-fix-loop` in a private worktree.
- **Delegation**: three implementation workers in separate Herdr Core worktrees; independent reviews passed for foundations, decisions (two rounds) and reviewer (two rounds).
- **Fixed**: all 44 newly closed findings, including integration-discovered A-059…A-062. No P0–P2 finding remains open.
- **Final checks**: `cargo fmt --check` PASS; `cargo clippy --all-targets -- -D warnings` PASS; `cargo test` PASS (473 tests across six targets).
- **Interactive checks**: PTY smoke passed for `init`, `ai select`, bare `review`, clickable Edit/Quit with a real `$EDITOR`, and both model roles with successful and failed probes.
- **Additional hardening**: cache keys are length-prefixed, failed model probes never save, custom config paths are honored, obsolete wrappers and placeholder comments are removed, and Git 2.53 fixture compatibility is covered.

## Not Checked

- Live external AI API calls — intentionally not used; all request paths were tested against local mock servers.
- One uninterrupted `scan → enrich → review → export` session — each stage and the CLI contracts were tested separately with isolated fixtures.
- M4 (emit) and M5 (publish) specs — out of scope per instructions.
- Performance under load — not applicable for a single-user CLI at this scale.
