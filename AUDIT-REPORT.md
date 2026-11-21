# Audit Report: portfolio-engine (Round 4 re-verification)

## What this repo does
A Rust CLI that scans local git repositories, extracts facts (commits, languages, manifests), and drives them through `scan` → `enrich` (AI) → `review` (AI + human) → `emit` → `publish` on GitHub Pages. M1 (scan) is complete and tested. M2 (enrichment) and M3 (review) were **implemented after round 3** (commits `dec8c21`, `0d54af8`) — the round-3 report's "entire pipeline stubbed" verdicts are stale; see the archive `AUDIT-REPORT.stale-round4.md`. What actually remains is missing wiring, absent spec gates in the validator, and untested acceptance criteria.

**Load assumed:** one person running the CLI manually or via cron at 08:00. One AI call per project. No concurrent users, no server.

**Correction to the round-3 report:** M2/M3 are no longer stubbed. `src/enrich.rs` (555 lines, was 52) and `src/review_ai.rs` (521 lines, was 77) are implemented, `src/cache.rs` and `src/pickers.rs` are still stubs, `src/narrative.rs` and `src/review_ui.rs` are written but unreachable from `main.rs`.

---

## Must Fix

**1. `redact::redact` is never called (L2, data-leaving-the-machine).** Zero call sites outside `redact.rs`. M2 §40 requires redaction before anything leaves the machine; M3 criterion 3 requires request bodies redacted. `enrich.rs` and `review_ai.rs` build request bodies from raw facts.

**2. Exit codes unimplemented.** No `process::exit` / `ExitCode` anywhere. Spec: 0 success, 1 fatal, 2 run completed but some reviewer calls failed, 3 (`review status` only) pending/stale remain.

**3. `ai select` does nothing → `enrich` can enrich nothing end-to-end.** `main.rs` prints "not yet implemented"; `pickers.rs` is a stub. Without a way to write `ai = true` into `overrides.toml`, `enrich.rs:75` skips every project. **Highest user-visible blocker.**

**4. `review` (interactive) unwired.** `review_ui::run_interactive_loop` is written but never called. Owner cannot approve anything, so `review export` produces nothing and M4 gets no input.

**5. `review status` unwired.** `decisions::run_status` is a stub. No table, no exit 3.

**6. `review narrative` unwired.** `narrative::run_narrative_review` prints "not fully implemented"; `generate_narrative` returns a placeholder string with no AI call.

**7. Cache stubbed.** `cache.rs` `new`/`get`/`set`/`make_key` no-ops. `enrich.rs:274,291` and `review_ai.rs:142,170` call `Cache::new("data/cache")` and always miss. Every enrichment re-sends; M3 criterion 15 (second run = zero requests) fails.

**8. Approve ignores error-level checks (review_ui.rs).** Spec: "Errors block approval until the text is edited. No error is overridable." Any project can be approved with `project_failed`/`evidence_unresolved`/`prose_lint`/`too_long`/`deny_term`/`related_dangling`.

**9. Reviewer gets evidence refs instead of evidence texts (review_checks.rs).** `claim.evidence` strings (`E1`, `commit:abc…`) are passed where resolved evidence text from `facts.json` is required.

**10. Reviewer validation gates missing (review_ai.rs).** No phrase-appearance check (invented jargon/private flags survive); `suggested_overview` not prose-linted or length-checked; `check_suggestion_facts` exists and is unit-tested but **never called**; verdict indices-in-range / one-per-claim unchecked; no `suggestion_rejected` recording.

**11. `related` always empty in `reviewed.json` (export.rs).** `filter_related` matches project *names* against a set of `repo_id` values — never equal.

**12. Narrative can never be exported (export.rs).** `build_reviewed_activity` passes `""` as `approved_set_hash`; `narrative_effective_decision` only matches an empty override → always `Stale` → `recent_activity: null`.

**13. Dropped flags in `review run`.** `--force`, `--project`, `--allow-same-model`, `--facts`, `--draft`, `--overrides` bound to `_`. The same-model rule (refuse when `[review] model == [ai] model`; warn on shared provider prefix) is absent entirely.

**14. `ai models --role review` has no picker and saves nothing.** Lists models, probes the *first*; `[review] model` never written to config.toml.

**15. `evidence_unresolved` false positives.** `enrich.rs:329` sets evidence to `"E1"` when the model omits it; `evidence_resolves` doesn't recognize bare IDs → hard error on a valid claim.

**16. Unknown extensions enter the language mix (languages.rs:155).** Mapped to `"Unknown"`, which `digest.rs`'s `EXCLUDED_LANGUAGES` omits (only `"Other"` is excluded) → they enter top-3 and shares.

**17. `build_digest` ignores `max_bytes` (digest.rs).** No drop-oldest → shorten-README → fail strategy.

**18. `save_overrides` destroys comments (decisions.rs).** `toml::to_string_pretty` re-serializes the whole file. Spec requires format-preserving edits; needs `toml_edit`.

**19. Repo-id fallback non-portable (scan.rs).** `DefaultHasher` is stable per-process only, not across platforms/versions.

**20. No `review.report.md`.** `review run --dry-run` prints "would have written" instead of the exact request bodies.

**21. Remaining unwraps in `git.rs`.** `count.parse().unwrap_or(0)`; `from_timestamp(0,0).unwrap()` x2; `parts[1].lines().next().unwrap_or("")`.

---

## Should Fix

**22. M3 acceptance criteria 1-18 largely untested.** No unit tests in `review_checks.rs` or `decisions.rs`; no mock reviewer for criteria 5/6/15; no deny-term sentinel test; no format-preserving TOML test. `decision` logic (criterion 7) is pure-function testable today but has zero tests.

**23. No end-to-end mock test for `enrich` or the reviewer.** The M2 mock server exists (`tests/ai_client_tests.rs`) but is not exercised through the full request/response path.

**24. `--force` never reaches the cache layer** — `call_enrichment`/`call_reviewer` receive hardcoded `false`.

**25. Duplicated prose lint.** `export.rs` and `review_checks.rs` each hold their own copy of the six lint regexes; drift risk (`export.rs`'s hex regex is missing `(?i)` and the evidence-ref exclusion that `review_checks.rs` has).

---

## Nice to Have

**26. `docs/tutorial/03-review.md` (M3 Lesson 3) missing** — required by AGENTS.md; also M2/M3 rows absent from `docs/concepts.md` and `docs/rust-fun-facts.md`.

**27. `#[allow(dead_code)]` on `check_suggestion_facts`** signals an unwired gate — same root cause as #10.

**28. Strict RFC 3339 parsing in `facts.rs`** — correct per spec, fails fast on corrupt input.

---

## Fixed Since Round 3 (re-verified)

| ID | Finding | Evidence |
|----|---------|----------|
| A-001 | `enrich` stub | Implemented, 555 lines; digest + evidence map + request + validation + draft write + schema check |
| A-002 | Reviewer stub | Implemented, 521 lines; tolerant extract, typed parse, one repair retry |
| A-020/A-021 | Dead code | `enrich.rs`, `review_ai.rs` now live |
| A-006 (part) | Review UI placeholder | Loop body written with all six actions + featured/built toggles — never called from `main` |
| A-006 (part) | Decision logic | `decisions.rs` pure functions implemented |
| A-008/009/028 | Misleading CLI help | Resolved |
| A-027 | Missing git binary | Specific "git binary not found" error |
| A-037 | Unused `hex` dependency | Removed from Cargo.toml |
| A-042 | Language filter order | filter → top-3 → renormalize (but "Unknown" still unexcluded) |
| A-010..A-016, A-029, A-030 | Round-3 regex/parse/error fixes | Re-verified in current code |

Carried over from round 3, still valid: A-031..A-040 (`Option<&Facts>` panic, `evidence_resolves`, `related_dangling` names, `uncovered_content_checks` refinement, URL-credential pattern, hex pattern + `is_evidence_ref`, OpenAI-key hyphens, status validation, empty-overview fallback).

---

## Verdict

**Status: M1 complete; M2 implemented but unwired and unredacted; M3 implemented in modules, unreachable from the CLI; P1 bugs remain in export, review validation and review UI.**

`scan`/`init`/`facts`/`git`/`languages`/`state` remain solid and well-tested. Round 3's privacy controls (redaction patterns, allowlisted reads, no author data) are intact — but redaction itself is now the largest gap: the function exists, is tested, and is never invoked on the AI path.

`enrich` and `review_ai` are real implementations with real bugs in the validator gates, not stubs. The modules are unreachable end-to-end by the smallest set of blockers: **cache**, **pickers/`ai select`**, the **`review` and `review status` command wiring**, and **exit codes**. Fix those four and the M2→M3 pipeline runs; then the export bugs (#11, #12) and the approve gate (#8) determine whether the output is correct.

`review run --no-ai` is the only M3 sub-command that works today, and it still doesn't write `data/review.report.md`.

**Lean findings:** ~220 lines of true dead code (`cache.rs` 57, `pickers.rs` 41, plus `check_suggestion_facts` + `narrative`'s 69 unwired stub lines). Everything else is implemented-but-unreachable.

**Test state:** 43 + 50 unit, 6 + 16 integration, all green. `cargo fmt --check` and `cargo clippy -- -D warnings` clean.

---

## Not Checked

- Live AI calls — mocks only; no network smoke test for `enrich` or the reviewer.
- End-to-end `scan → enrich → review → export` — blocked by #3, #4, #5, #7.
- Interactive TUI paths (`ai select`, `review`, `$EDITOR` edit) — no PTY harness.
- Format-preserving TOML writes — no `toml_edit` dependency yet, so #18 is unimplemented.
- M4 (emit) and M5 (publish) specs — excluded per instructions.
- Performance under load — not applicable at this scale.