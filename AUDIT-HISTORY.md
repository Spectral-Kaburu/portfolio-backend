# Audit history

## Completion

- **Completed**: 2026-12-05
- **Integration branch**: `integration/audit-fix-loop`
- **Baseline**: `f53a050`
- **Outcome**: all findings A-001…A-062 are resolved; no active audit queue remains.
- **Load assumed**: single-user CLI, run manually or by one scheduled job; no concurrency.

## Rounds

| Round | Scope | Approach | Result |
|---|---|---|---|
| 1 | Whole repository | Initial audit | 11 fixes; further rounds required |
| 2 | Whole repository | Re-review | 6 new P1 and 1 new P2 findings |
| 3 | Delegated modules | Three worktrees | 10 fixes |
| 4 | Changed files and importers | Eight read-only slices | 7 new P0, 16 new P1 and 4 new P2 findings |
| 5 | Round-4 findings and integration regressions | Three implementation workers plus independent reviews | 44 closures, including new A-059…A-062; complete |

## Major corrections

- Implemented and verified persistent caching, digest limits, portable repository IDs, language filtering and git numstat parsing.
- Completed enrichment and reviewer request redaction, evidence resolution, response validation, repair handling, reports, caching and model-family checks.
- Completed narrative generation/review, hash-bound decisions, format-preserving overrides, clickable review actions, editor support and reviewed export.
- Wired nested CLI commands, explicit file paths, model pickers and documented exit codes.
- Hardened cache-key encoding and ensured failed model probes never write configuration.
- Updated Lessons 2 and 3, concept mappings, Rust facts and CLI examples.

## Review and verification

- Independent reviews passed for foundations, decisions and reviewer slices, including follow-up rechecks.
- Final integrated-artifact review passed with zero findings.
- `cargo fmt --check`: PASS.
- `cargo clippy --all-targets -- -D warnings`: PASS.
- `cargo test`: 473 tests passed across six targets.
- PTY smoke tests passed for `init`, `ai select`, interactive review, clickable Edit/Quit, `$EDITOR`, and both model-picker roles with successful and failed probes.
- All external request tests used local mock servers and isolated temporary fixtures; no real API keys or owner repositories were used.

## Follow-up: CLI help and model-picker retries

- Commit `fd2665d` rewrote top-level and nested help in plain language: `ai` chooses models and projects, `enrich` writes project descriptions, and `review` checks and approves them before publishing.
- Worker commits `f8d6587` and `a119b45` changed both model pickers so a failed probe returns to model selection instead of ending the session. Configuration is written only after a successful probe; Escape still cancels.
- Verification: 481 tests passed, formatting and all-target clippy passed, and PTY tests confirmed a failed first probe followed by a successful second selection for both roles.
- Independent review of these two follow-up commits is pending; they have not yet been merged into `main`.

## Scope limits

- No live external AI API calls were made.
- Pipeline stages and CLI contracts were verified separately rather than in one uninterrupted `scan → enrich → review → export` session.
- M4 (emit) and M5 (publish) were outside the audit scope.
- Performance under concurrent or multi-user load was not assessed; it is outside the assumed load.
