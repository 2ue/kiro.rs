# Make integer-list task guidance an explicit opt-in

Clients sending an integer-generation task through Kiro.rs currently receive additional system instructions even when all applicable prompt-injection settings are disabled. The same unconditional rewrite also affects external `raw_passthrough` requests. It forces exact counts, comma separators, and no explanations, which can conflict with translation, negation, quoted instructions, or an explicit JSON/explanation request.

The new `promptInjection.defaults.integerOutputConstraint` item defaults to `{"enabled":false,"externalPool":false}`. Existing configurations without the item acquire the disabled default. The item uses the existing per-field longest route-prefix inheritance, local/external selection, strict-profile suppression, runtime snapshot, catalog, diagnostics, and route import/export behavior. Other saved settings are preserved.

To retain the old guidance on an explicitly chosen route, enable `integerOutputConstraint` in that route's prompt-injection editor. Its external-pool setting must also be enabled for external forwarding. `anthropic-strict` suppresses this task guidance. The existing lexical trigger is intentionally unchanged: it recognizes Chinese/English integer count/range wording and can also match quoted or negated text. The catalog states this limitation. Only enable it on routes where enforcing this format is desired.

With `applyToCountTokens=true`, the count endpoint includes the same opted-in system block; otherwise it does not add it. Duplicate preparation and retries retain a single guidance block. This feature never generates, fills in, sorts, or replaces response numbers.

## Why the Dubias comparison is relevant

Reference repository: https://github.com/Ikaleio/dubias at `aa45af3b51486be84e43c47a9c1dda806a1caf36`; local checkout `/root/code/dubias`. Its `shared/challenge-browser.js` creates multilingual numeric-choice prompts. `shared/detect-run.ts::scoreRound` ranks the numeric output rather than the returned model label. `shared/completion-request.ts` sets the selected reasoning effort and does not set temperature. `shared/types.ts`, `shared/fingerprint-core.js`, and `shared/shared-detector.ts` carry the scoring inputs and implementation.

`data/unified_reference.jsonl` records Opus 5.5 reference samples through fixed OpenRouter/Anthropic Chat Completions with `reasoning_effort=low` (36 samples). `holdout/manifest.json` records the same effort for its independent evaluation groups. Kiro's catalog-derived default can differ; this change does not alter effort or model mappings. A reproducible comparison must fix prompt, system text, API protocol, reasoning effort, stream choice, route, and candidate source.

The user confirms the actual model is Opus 5-5. This work accepts that premise and fixes transparent request compatibility. Static review and offline tests prove the hidden rewrite exists; they do not prove its causal effect on a particular detector ranking or guarantee 100% identification. There are no upstream model calls, channel/account audits, classifier-specific bypasses, response substitutions, or detector-training changes in this patch.

## Evidence and validation

Original rewrite introduced in `762abeecdd49e79db6e2fa5383d26df93ac29ff5` on 2026-11-03 (`fix(anthropic): preserve CCTest response constraints`). Relevant call sites: `src/anthropic/handlers/local_body_pipeline.rs`, `src/external_pool/body_pipeline.rs`; helper `src/anthropic/integer_output.rs`.

The original module was executed offline with minimal surrounding type stubs. Chinese/English tasks and translation/negation/explicit-format counterexamples were rewritten; Japanese/Korean/French examples were not. This evidence is in `/root/ops/kiro-dubias-fingerprint-analysis-20261206/current-integer-output-probe.json`. It is a module reproduction, not a gateway or upstream model test.

Implementation contract and all local validation logs: `/root/ops/kiro-dubias-fingerprint-analysis-20261206/`. Isolated implementation worktree: `/root/code/kiro.rs-integer-output-opt-in-20261206`, based on approved 308 commit `54bc46adaf33e992f494036ba4e9bfa1939b7f35`. The approved release worktree and production are unchanged by this work.

Validation status is recorded separately in `verification.md`. No push, tag, or deployment is part of this isolated implementation step.

## Downgrading to 308

An older `InjectionId` enum rejects this new item even when its setting is false. Before starting 308 against a runtime config saved by this candidate, stop all newer-version config writers and clean only these locations in the fresh authoritative configuration:

- `promptInjection.defaults.integerOutputConstraint`
- `promptInjection.pathOverrides.*.integerOutputConstraint`

Use `remove-unsupported-injection.sql` against the current `runtime_config` row. Its transaction locks and reads the latest row, removes only these item paths, and increments the config version only when it changes. Save its returned before/after snapshot in a private backup file (mode 0600); the snapshot can contain deployment secrets. It does not restore an old complete runtime configuration. Stop newer writers first, because normalization by a running newer instance can recreate the item.

If a process-owned config JSON file/export also contains the item, `python3 remove-unsupported-injection.py CURRENT.json CLEANED.json` creates a new private file with only these locations removed. It refuses to overwrite an existing output. It does not call admin APIs or touch PostgreSQL; cleaning an export alone does not clean the persisted runtime row.

Isolated validation is in `/root/ops/kiro-dubias-fingerprint-analysis-20261206/rollback-cleanup-validation.json`. The real 308 executable rejects the new enum, but parses the script-cleaned fixture successfully and then reaches the intentionally missing `postgres.url` guard without network access. The SQL cleanup ran on a separate test database, preserved unrelated rules/scope/route/fee fields and a fee update made after constructing the export fixture, and was idempotent on the second run. This is configuration cleanup and parser/database validation, not a production rollback claim.
