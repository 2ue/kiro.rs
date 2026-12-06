# Verification status

Runtime is unchanged from the complete-test source fingerprint `8958b06f89665e8e4af8983009fdaace65057db8306c3092283de6feb0424e0b`. After complete regression, one test function was appended to `src/anthropic/handlers/tests.rs`; every other file in the 211-file manifest is unchanged. Current source fingerprint is `434c1a8e03f00a0bd8f146f252d89800e3a926e287bdde13f1c973c7da95eaa0`, matching its start/end manifests.

Evidence directory: `/root/ops/kiro-dubias-fingerprint-analysis-20261206/`. No push, release tag, deployment, or actual model API call.

Passed:

- Original module reproduction: eight cases retained with source provenance.
- Complete default-feature Rust regression: 3547 passed, 0 failed, 21 pre-existing ignored; load-test binary 31 passed, 0 failed.
- Complete no-default-features Rust regression: 3547 passed, 0 failed, same 21 ignored; load-test binary 31 passed, 0 failed.
- Final targeted default-feature suite after the extra test: 7 passed, 0 failed, 0 ignored. Existing complete-test runtime is unchanged.
- External retry/failover: eight configurations (JSON/SSE × opt-in/off × raw/normalized), two primary sends then one secondary send per configuration, exactly 24 physical sends; all original fixture answers survived unchanged.
- The appended Local→External fixture also passed under no-default-features (1 test, four cases, 6.04 s).
- Additional Local→External actual HTTP502 handoff: raw/normalized × JSON/SSE four cases. Each sends once to Local with exactly one opted-in system block; External receives no Local-only block, preserves original client messages/system, succeeds, and records ExternalFallbackAfterLocalAttempts.
- Storage environment is mandatory, using dedicated local PG `59374` and Redis `59375`; zero missing-environment skips.
- Existing 21 ignored annotations/function identities exactly match baseline 308; none were added or expanded.
- Clippy on Rust 1.92.0 after the extra test: 736 warnings, no bucket regression, checked-in allowance 849; baseline unchanged.
- UI tests: 121 passed, 0 failed, 0 skipped; TypeScript and production UI build passed.
- Rollback cleanup: actual old308 parser accepts script-cleaned config; isolated PostgreSQL cleanup deletes only the new default/route items, preserves unrelated fresh config, and is idempotent. See rollback-cleanup-validation.json.

Retained intermediate failures and corrections:

- An initial directory-form Node invocation could not locate the directory as a module; the explicit-file invocation passed.
- The first supplementary test compilation omitted the tokio::time namespace; fixed without runtime changes.
- A supplementary fixture using an HTTP200 JSON ThrottlingException returned 429 with Local hit1/External hit0; it did not enter a cross-pool handoff. Both failed attempts remain in targeted-v3/v4 logs. To test actual permitted handoff, the final fixture uses a real HTTP502 and explicitly configured local cooldown/fallback. No runtime routing logic or success/scope assertion was weakened.

Final independent delta review is pending. Tests use synthetic local upstreams and do not establish actual detector classification accuracy.
