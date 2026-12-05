# Tutorial 3: Review — State, Gates and the Human in the Loop

Milestone 3 (M3) decides what gets published. Code checks catch mechanical
problems, an AI reviewer reading a *different* model flags weak claims and
jargon, and the owner approves, edits or hides each project. Decisions live in
`overrides.toml` so they survive regeneration.

## Concepts Covered

1. **Enums as state machines and exhaustive `match`**
2. **A pure core with a thin shell** (how to test interactive code)
3. **Reuse through traits** (the M2 fake client)
4. **Hashing for change detection**
5. **Word-boundary and case-insensitive matching** (and its Unicode pitfalls)
6. **Sorting with `Option` ordering**
7. **Format-preserving TOML edits**
8. **Collecting many errors instead of returning at the first with `?`**

---

## 1. Enums as state machines and exhaustive `match`

**What it is:** An `enum` whose variants are the states a value can be in, with
`match` handling every one. The compiler then refuses to build until each state
is handled.

**Why Rust works this way:** A decision that is one of four things is not a
string, and it is not two booleans. `ProjectDecision.decision` being
`Decision::Pending | Approved | Hidden | Stale` means "hidden", "approved" and
"stale" cannot be confused, and adding a fifth state later breaks every `match`
that forgot it — which is exactly what you want, because every one of those
sites needs a decision about the new state.

**Where it appears:**
- `src/model.rs:240-248` — `Decision` enum: `Pending`, `Approved`, `Hidden`, `Stale`
- `src/model.rs:137-143` — `Severity` enum: `Error`, `Warning`
- `src/decisions.rs:138-164` — `effective_decision`, an exhaustive `match` over the four states
- `src/decisions.rs:167-169` — `is_stale`, a one-line wrapper over that match

The interesting case is `Approved`: it is only really approved when the stored
hash still matches the current text. So "approved" splits into `Approved` and
`Stale` at *read* time, and every consumer downstream just matches on the
result. Nobody has to remember to compare hashes.

**Try breaking this:**
```rust
// In decisions.rs, delete the Stale arm of `effective_decision`
Decision::Approved => { /* ...hash check... */ }
Decision::Pending => Decision::Pending,
// Decision::Stale => Decision::Stale,   <-- remove this
```
**Expected error:** `non-exhaustive patterns: `Decision::Stale` not covered`.
The compiler is listing every place that would silently mishandle a stale
project if you let it.

---

## 2. A pure core with a thin shell (how to test interactive code)

**What it is:** All the logic lives in pure functions that take values and
return values. The terminal (reading keys, printing tables) is a thin wrapper
that only moves data in and out.

**Why Rust works this way:** A function like
`apply_approve(overrides, repo_id, text) -> Overrides` has no terminal, no
clock and no network in it, so a test can call it a thousand times and assert on
the result. If the approve logic is inside the dialoguer loop, the only way to
test it is to drive a fake TUI — and nobody does that. The spec's criterion 7
("the decision logic, tested as pure functions without a terminal") is this
idea written as a requirement.

**Where it appears:**
- `src/decisions.rs:172-178` — `apply_approve`: takes `Overrides`, returns `Overrides`, no I/O
- `src/decisions.rs:181-193` — `apply_approve_with_suggestion`
- `src/decisions.rs:196-217` — `apply_edit`, which takes a `code_checks_fn` closure instead of calling the checker itself, so the "re-check and block on errors" rule is testable without a draft on disk
- `src/decisions.rs:220-224` — `apply_hide`; `:228-230` — `apply_skip` returns the input unchanged
- `src/review_ui.rs:310` — `run_interactive_loop_with_path` is the shell; its job is to print a project, offer typed actions, call a pure function, save, and continue

Note the pattern in `apply_edit`: the function needs to know "does this text
have errors?" but must not depend on the checker. So it accepts
`impl FnOnce(&str) -> Vec<ReviewCheck>`. The production caller passes the real
`check_project`; a test passes a closure that always returns an error. Same rule,
two worlds.

**Try breaking this:**
```rust
// Move the approve logic INSIDE run_interactive_loop's dialoguer block,
// mutating a local variable directly instead of calling apply_approve.
// The code still runs — but there is no way left to test criterion 7
// without a TTY, so the acceptance criteria become unverifiable.
```
**Expected error:** none. This is why the rule is a code-review rule and not a
compiler error: the compiler cannot see that you have made your own program
untestable.

---

## 3. Reuse through traits (the M2 fake client)

**What it is:** M2 defined `ChatClient` with `chat()`, `list_models()` and
`probe_model()`. The reviewer and the narrative reuse it rather than writing a
second HTTP path.

**Why Rust works this way:** One retry policy, one throttle, one error taxonomy,
one place where the API key is read from the environment. A second copy would
also be a second place for the key to leak. The trait is what makes "swap the
real client for a mock" a one-line change in a test.

**Where it appears:**
- `src/review_ai.rs:279-328` — `call_reviewer` takes `&HttpChatClient` and goes through the same `client.chat_sync` path `enrich` uses, so retries and throttling are shared
- `src/review_ai.rs:331` — `validate_ai_response_with_retry`, the one repair retry from the spec
- `tests/ai_client_tests.rs` and the mock-server tests in `src/review_ai.rs` — local-only HTTP fixtures; criterion 18 ("no test uses the real network") is satisfied by this reuse

**Try breaking this:**
```rust
// In review_ai.rs, replace client.chat_sync(request) with a direct
// reqwest::blocking post that builds its own headers and its own retry loop.
// Everything still compiles and the happy path still works.
```
**Expected error:** none at compile time. What you have lost is the shared
retry/throttle and the mock-server tests, and you have added a second place
where an Authorization header is constructed.

---

## 4. Hashing for change detection

**What it is:** Store a SHA-256 of the text that was approved. On every later
run, hash the current text and compare. Different hash means the text changed
and the approval no longer applies.

**Why Rust works this way:** It answers "is this the same text I approved?"
without storing the text twice or diffing it. It is also content-addressed, so
it does not care when or how the text was produced. M1's `DefaultHasher` would
break this — it is stable only within one process and one Rust version — so the
hashes use `sha2`, which is stable across platforms and releases. The same fix
was applied to the repo-id fallback in `scan.rs`.

**Where it appears:**
- `src/export.rs:226-231` — `compute_text_hash`, `sha2::Sha256` over the text bytes
- `src/decisions.rs:138-164` — `effective_decision` re-hashes the published text and compares to `approved_hash`; a mismatch is `Stale`
- `src/decisions.rs:172-178` — `apply_approve` writes that hash at approval time
- `src/cache.rs:67-76` — `make_key` length-prefixes and hashes digest + prompt version + model, so a changed model or prompt invalidates the cache without delimiter ambiguity

This is the mechanism behind the spec's "hash-bound approvals: regenerated text
can never be published unreviewed."

**Try breaking this:**
```rust
// In compute_text_hash, use DefaultHasher instead of Sha256.
use std::collections::hash_map::DefaultHasher;
let mut h = DefaultHasher(); h.update(text.as_bytes());
format!("{:x}", h.finish())
```
**Expected error:** none. But approvals approved before the change stop
matching after it, every project silently reads as `Stale`, and the export
empties out. The failure is quiet and total — which is the worst kind.

---

## 5. Word-boundary and case-insensitive matching

**What it is:** Matching "API" against portfolio prose without also matching
"rapid", and matching it whether the writer typed "api", "API" or "Api".

**Why Rust works this way:** A plain `text.contains("api")` has false positives
("rapid", "therapy"). Rust's `regex` crate gives `\b` word boundaries and the
`(?i)` case-insensitive flag, with no catastrophic backtracking. The Unicode
pitfall is that both features are Unicode-aware: word boundaries follow Unicode
word characters, and case folding is not a one-byte ASCII mapping. Terms made
mostly of punctuation or emoji, or text with composed versus decomposed accents,
need tests based on the owner's real wording rather than ASCII intuition.

**Where it appears:**
- `src/review_checks.rs:22-40` — `word_boundary_regex` and the compiled-once `lazy_static` patterns
- `src/review_checks.rs:72-140` — deny-term and jargon matching over the overview, claims and related names
- `src/review_checks.rs:335-361` — `is_evidence_ref`: the same hex regex must *not* fire on `commit:abc123def456`, because that is a citation, not prose. The `kind:value` prefix tells the lint to look away.

Deny terms deserve a note: they are the owner's private words and are checked
in code only. They are never sent to any API, which is why `deny_terms` is
absent from every prompt in `review_ai.rs`.

**Try breaking this:**
```rust
// Drop the word boundary from the deny-term check:
if overview.to_lowercase().contains(&term.to_lowercase()) { ... }
// Then deny "cat" and watch "certificate", "category" and "educate" all
// block approval on perfectly clean text.
```
**Expected error:** none. The bug is a false positive that only shows up when
the owner's private word happens to be a substring of an ordinary word.

---

## 6. Sorting with `Option` ordering

**What it is:** Projects are ordered by `order` ascending, where an unset order
sorts last, and ties break by name.

**Why Rust works this way:** `Option<T>` implements `Ord` with `None` *less*
than `Some(_)`. That is the opposite of what we want, so "unset last" is
`unwrap_or(i32::MAX)`. Then `then_with` chains the name comparison only when
the orders are equal — `then_with` rather than `then`, because the closure is
only evaluated when the first comparison was a tie.

**Where it appears:**
- `src/export.rs:58-69` — the first sort, which builds the set of exported names
- `src/export.rs:87-99` — the second sort, which emits the projects in that order

Note that the sort happens twice with identical comparators: once to compute
which projects are exported (so `related` can be filtered), once to emit. The
duplication is deliberate — the filter and the output must agree, and the
cheapest way to guarantee that is to sort the same way.

**Try breaking this:**
```rust
// Change unwrap_or(i32::MAX) to unwrap_or(0) (or to unwrap_or_default()).
// Every project without an explicit order now sorts to the TOP instead of
// the bottom, and the portfolio's hand-arranged order is silently ignored.
```
**Expected error:** none. `unwrap_or_default()` on `Option<i32>` is `0`, which is
a perfectly legal order value — the compiler has no way to know you meant "no
preference, put me last".

---

## 7. Format-preserving TOML edits

**What it is:** Writing `overrides.toml` so the owner's comments, key order and
hand-written formatting survive, while the keys we own change.

**Why Rust works this way:** `toml::to_string_pretty` goes through `serde`:
struct in, string out. Everything the struct does not model — comments,
whitespace, unknown keys — is gone. `toml_edit` parses into a document tree that
keeps the original text and lets you touch one key, so `to_string()`
reproduces the file byte for byte except where you edited.

**Where it appears:**
- `src/pickers.rs:107` — `save_selection`: `ai select` writes `ai = true` into
  `overrides.toml` and must not flatten the rest of the owner's file
- `src/decisions.rs:88-135` — `save_overrides`, the same rule for `decision`,
  `approved_hash`, `overview`, `featured`, `status`, `order` and the
  `[narrative]` keys

The spec's requirement is explicit: "`review` never touches keys it does not
own. Comments and unknown keys are preserved." `toml` cannot express that.

**Try breaking this:**
```rust
// Save via toml::to_string_pretty(&overrides) as the M3 stub did.
let content = toml::to_string_pretty(&overrides)?;
std::fs::write(path, content)?;
```
**Expected error:** none. Add a `# why I hid this project` comment to
`overrides.toml`, run any `review` action, and read the file: the comment is
gone, the key order is alphabetical, and the owner's manual edits have been
reordered. Spec criterion 7 fails.

---

## 8. Collecting many errors instead of returning at the first with `?`

**What it is:** Running every check and returning a list of findings, rather
than `?`-ing on the first failure.

**Why Rust works this way:** `?` returns early, which is right when one failure
makes the rest meaningless. It is wrong for a review: an owner wants to know
that a project is too long *and* has a dangling related name *and* mentions a
deny term, all in one pass, so they can fix them together. So
`check_project` returns `Vec<ReviewCheck>` and never `?`s on a finding. `?` is
still used for the failures that really are terminal — a missing draft file, an
unparseable JSON line.

**Where it appears:**
- `src/review_checks.rs:44-177` — `check_project` builds `checks` with `push`
  and `extend` throughout and returns the vector; the spec's "Checks collect
  all problems; they do not stop at the first" is this signature
- `src/review_checks.rs:698-709` — the `related_dangling` check is pushed on after
  `check_project` returns, because it needs the whole draft's name list that
  `check_project` does not have; the two-stage push keeps both functions simple
- `src/review_checks.rs:364` — `prose_lint_checks` is called once per claim and each
  call extends the same vector

`checks.extend(...)` rather than `for c in x { checks.push(c) }` is the idiom:
`Extend` says "add all of these" and avoids the nested loop.

**Try breaking this:**
```rust
// Make the first error return early:
if overview.overview.chars().count() > config.max_overview_chars {
    return Err(anyhow::anyhow!("too long"));   // was a push + continue
}
// Now a project that is too long AND contains a deny term reports only the
// length. The owner fixes it, re-runs, and finds the deny term on the next
// pass. Criterion 1 ("each planted issue yields the expected check code")
// fails for every issue after the first.
```
**Expected error:** a type error — `check_project` returns
`Vec<ReviewCheck>`, so `return Err(...)` will not compile. The signature is
what enforces the rule.

---

## Running the Code

```bash
cargo build

# Run the code checks with no network call
cargo run -- review run --no-ai

# Review one project, by name
cargo run -- review run --project my-project --no-ai

# See exactly what the reviewer would be sent, sending nothing
cargo run -- review run --dry-run

# Full review run (the review model must differ from the AI model)
cargo run -- review run

# Override the same-model refusal when you really mean it
cargo run -- review run --allow-same-model

# The interactive loop, then the status table, then the export
cargo run -- review
cargo run -- review status
cargo run -- review export
```

## Summary

M3 is the milestone where "what the AI wrote" becomes "what gets published",
and it needs a different set of habits from M2:

- **States, not strings:** `Decision` and `Severity` are enums, and `match`
  forces every consumer to handle every state.
- **Logic out of the terminal:** pure `apply_*` functions in `decisions.rs` are
  what makes acceptance criteria 7 and 8 testable at all.
- **Reuse the M2 client:** one HTTP path means one retry policy and one place
  for the key.
- **Hash what you approve:** `sha256` is the difference between "approved" and
  "approved of this text".
- **Boundaries, not substrings:** `\b` and `(?i)` for jargon and deny terms,
  applied in reverse to keep evidence refs out of the lint.
- **`None` is not `0`:** `unwrap_or(i32::MAX)` is how "no preference" becomes
  "sort last".
- **`toml_edit` preserves, `toml` replaces:** the owner's comments are part of
  the file.
- **Collect, don't short-circuit:** `Vec<ReviewCheck>` with `extend`, and `?`
  reserved for failures that make the rest meaningless.