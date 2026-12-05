# G7 evidence archive

Status: INTERMEDIATE-REVIEW-ONLY; completed-local-and-B2-B16-PASS; B15-42PASS-2FAIL; runtime-full-and-modes-pending

This directory contains only explicitly selected evidence. Final success is never inferred.

| Role | File | Transform | Original SHA256 |
|---|---|---|---|
| SDK/CLI actual oracle and controlled upstream | [tools/sdk/common.mjs](tools/sdk/common.mjs) | original bytes | `30ab8993db650c0d6b45b1cc6b7297c83ac2c7afb6c738e108c23dbb1c660065` |
| SDK/CLI actual oracle and controlled upstream | [tools/sdk/matrix.mjs](tools/sdk/matrix.mjs) | original bytes | `6841bba91e09f96dccc3f09a871c659cd52b34595997f40895cf448969754949` |
| SDK/CLI actual oracle and controlled upstream | [tools/sdk/python-matrix.py](tools/sdk/python-matrix.py) | original bytes | `b0e89be9dd6550f501c641771bb9a337725f118f3ece01677f6f5e198219e2a9` |
| SDK/CLI actual oracle and controlled upstream | [tools/sdk/js-matrix.mjs](tools/sdk/js-matrix.mjs) | original bytes | `f820bea6aaf482c48ea9769aa2a9eee7ce4b22085bb888e3a8e94d3d1e92f898` |
| SDK/CLI actual oracle and controlled upstream | [tools/sdk/cli-matrix.mjs](tools/sdk/cli-matrix.mjs) | original bytes | `b53c0a95c63fb50d4a3818f37b922d2caf9f80845955f56301ebf7bb097dfaf8` |
| SDK/CLI actual oracle and controlled upstream | [tools/sdk/cli-config.mjs](tools/sdk/cli-config.mjs) | original bytes | `87d9165e105d2870946d0a0b20c46da1a96c7f955f18f85337f0f94475a4cac5` |
| SDK/CLI actual oracle and controlled upstream | [tools/sdk/cli-local-only.cjs](tools/sdk/cli-local-only.cjs) | original bytes | `eb16608777eb2bc1de615f63a058781d111f28f7e20c35e92f4c4c356718e11a` |
| SDK/CLI actual oracle and controlled upstream | [tools/sdk/heartbeat-contract.mjs](tools/sdk/heartbeat-contract.mjs) | original bytes | `2bdd9609aade3cf43c6904d763846ce8287b24ea8db802d46e8ac2e621520e93` |
| SDK/CLI actual oracle and controlled upstream | [tools/sdk/upstream-mock.mjs](tools/sdk/upstream-mock.mjs) | original bytes | `412f1f6896bc92b65418604449756785152bb1a5ceb63a521ce6c2ed2f11a5f4` |
| Claude six-case oracle/parser/association | [tools/claude/run_cli_matrix.py](tools/claude/run_cli_matrix.py) | original bytes | `b6b02036c73f30f436c1c6ec8a0c51ad77c3ed542054272064de7b6c7a85c66b` |
| Claude six-case oracle/parser/association | [tools/claude/compare_reports.py](tools/claude/compare_reports.py) | original bytes | `1268ba5544d8ab9a3873404a4dc0927455cd987f0a385cef16d5144443e228fd` |
| Claude six-case oracle/parser/association | [tools/claude/usage_association.py](tools/claude/usage_association.py) | original bytes | `de636dc494ec3d5689c0c052a2774f1821c2ef1d908c196afa938c229fae4ef8` |
| Claude six-case oracle/parser/association | [tools/claude/cli-controlled-upstream.mjs](tools/claude/cli-controlled-upstream.mjs) | original bytes | `506d3370b9e65518a9a7dba71f6331e77205247e16ce15300637cb7fc2255744` |
| B2 oracle and pure contract | [tools/loadtest/mixed-platform-isolation.mjs](tools/loadtest/mixed-platform-isolation.mjs) | original bytes | `744ad840d0902e5f97ace1a8fc19c9feaf271a3f1e52747b2f2bb0a339945316` |
| B2 oracle and pure contract | [tools/loadtest/mixed-platform-contract.test.mjs](tools/loadtest/mixed-platform-contract.test.mjs) | original bytes | `b1005d2f1a9f372835f13c1f2bc5d98a12e07aba3f76ecb948516d59833268d5` |
| B2 oracle and pure contract | [tools/loadtest/lib/mixed-platform-contract.mjs](tools/loadtest/lib/mixed-platform-contract.mjs) | original bytes | `f67aa29330813edd71fa77e31f1d64d4399564f6536588da6b835cfa529365ee` |
| B2 oracle and pure contract | [tools/loadtest/lib/mixed-platform-mock.mjs](tools/loadtest/lib/mixed-platform-mock.mjs) | original bytes | `94916e669da4f57e94d004c6ef98de7991b63ecf6a9a10a0c16e6fbd895f1c37` |
| owned runtime lifecycle | [tools/run-owned-sdk.py](tools/run-owned-sdk.py) | original bytes | `f2cc63e310119f523255b1447a3c844fd30d2de096c6b7be55ea3bcf07fb3a1a` |
| owned runtime lifecycle | [tools/run-final-matrix.py](tools/run-final-matrix.py) | original bytes | `50dab55381d81bdfc59b4b6dcb061591cc34de5693270915d28c17f60b45ce85` |
| completed local validation log | [logs/ui-final-tests.log.gz](logs/ui-final-tests.log.gz) | byte-exact gzip; mtime=0 | `66749f5380e425e4565c72e6f1eb4ff03c967fc076cea58998f670f9d75bf4ec` |
| completed local validation log | [logs/ui-final-build.log.gz](logs/ui-final-build.log.gz) | byte-exact gzip; mtime=0 | `111f835b84c04c9b2887fa34be3b3b631c71f7fc9b7816fcc63b79e42eb91719` |
| completed local validation log | [logs/loadtest-final-tests.log.gz](logs/loadtest-final-tests.log.gz) | byte-exact gzip; mtime=0 | `cb02e5a2dfa27fff88146bef2df4ce813bf7e11866686c67297506adea23b4f9` |
| completed local validation log | [logs/mixed-b2-dto-fix-tests.log.gz](logs/mixed-b2-dto-fix-tests.log.gz) | byte-exact gzip; mtime=0 | `9e20234d6c8b8eb557a740c3f4783a96c0bfee6d10bec497df578efee868e822` |
| first B15 failure, never reclassified | [intermediate/b15-first-python.json](intermediate/b15-first-python.json) | sdk-summary; structured credential redaction | `cf09d98a9b91fcfbed2c417e63034470c43b3f85f891e6171b92cb47a2d38a97` |
| first B15 failure, never reclassified | [intermediate/b15-first-js.json](intermediate/b15-first-js.json) | sdk-summary; structured credential redaction | `6378645fe4583da38429a407f7e17fd0a234598230e32c1546d580296a426fe9` |
| first B15 failure, never reclassified | [intermediate/b15-first-cli.json](intermediate/b15-first-cli.json) | sdk-summary; structured credential redaction | `f63cdd1b09cb1fb96eedb4913108a751be15e77bc0eea1a30808cce8b4b961a9` |
| first B15 lifecycle cleanup failure | [intermediate/b15-first-lifecycle.json](intermediate/b15-first-lifecycle.json) | json; structured credential redaction | `d318d6b22dc1e4631f3545ed2673fe6bae301d352aa4e3e3b69668e63f1a8b03` |
| first B2 zero-phase failure | [intermediate/b2-first.json](intermediate/b2-first.json) | b2-summary; structured credential redaction | `cd0fc4cf2ad309426063c0490fda7bc1fc3ddd25b575d3ec6e351aad818e75a9` |
| source and official SDK provenance | [static/heartbeat-eof-bom-source-freeze.json](static/heartbeat-eof-bom-source-freeze.json) | json; structured credential redaction | `717a61fd843d4f8929ee96d3fda986ff193a992e4e7a343fe1b1b08dd26cfbd8` |
| source and official SDK provenance | [static/b2-sdk-path-freeze.json](static/b2-sdk-path-freeze.json) | json; structured credential redaction | `c751528d7f8d981531ad108425203caeefdb90fbc8419a58621ac25a321c87b1` |
| source and official SDK provenance | [static/js-sdk-review-version-boundary.json](static/js-sdk-review-version-boundary.json) | json; structured credential redaction | `58fbfc1892f478ac9b0157f04658ffd18493a3bdf5213c804cc108f96d316ffb` |
| source and official SDK provenance | [static/js-sdk-review-runtime-3.7.0-integrity-report.json](static/js-sdk-review-runtime-3.7.0-integrity-report.json) | json; structured credential redaction | `e05355562807904d278a6bba63935a17c78f1724a6e1ad69543e99b3c2cd362d` |
| source and official SDK provenance | [static/js-sdk-review-runtime-3.7.0-import-report.json](static/js-sdk-review-runtime-3.7.0-import-report.json) | json; structured credential redaction | `e07bf9dcf7842517b4fb4bd99dda398c809dc6343afbd8ef1c514a9d19bf6dc9` |
| final default Rust suite | [final/default.log.gz](final/default.log.gz) | byte-exact gzip; mtime=0 | `d5ed78c43b1ed80cfdcbc7edd49e842dc53cbfff56203e591347dd42cd07d1e8` |
| final no-default Rust suite | [final/nodefault.log.gz](final/nodefault.log.gz) | byte-exact gzip; mtime=0 | `eaae1bf05764fd0ec377eaefae858580dff237d8eb93fea0df8eb219dc3914bb` |
| final timing gate | [final/timing.log.gz](final/timing.log.gz) | byte-exact gzip; mtime=0 | `238e5d371453e9b420944e8d6fff5b8b0cf35c2e6f2c21595a4d251278d386bb` |
| final Clippy baseline gate actual549of573 | [final/clippy.log.gz](final/clippy.log.gz) | byte-exact gzip; mtime=0 | `7790b793c8039045ed55b5668698a2c33ae0f83ad73c9942dfb580e5358febc9` |
| final full source freeze | [final/source-freeze.json](final/source-freeze.json) | json; structured credential redaction | `04a7c020cf082c2c2b5ff4e532fc36d923b8609acd5f85b1132d81deb50d8bab` |
| final SDK lifecycle and cleanup | [final/sdk-lifecycle.json](final/sdk-lifecycle.json) | json; structured credential redaction | `d1abbcc250b3b12a69fe19b50df79339bfbffbda331ca518cd7a91c49a47c69e` |
| final SDK actual dispatch statistics | [final/sdk-postflight.json](final/sdk-postflight.json) | json; structured credential redaction | `07b26e7d898a96268924d9bee0d104559e0abf3beca5bbc607cfe41c320726a0` |
| final B2 report | [final/b2.json](final/b2.json) | b2-summary; structured credential redaction | `48059e2eeafa6028588b59a5b2df51871995140cccac53940f0d1321c90451f8` |
| final Claude six cases and cleanup | [final/claude-current.json](final/claude-current.json) | cli-summary; structured credential redaction | `3561ff14819a222eb5554fb0cf55a8105cccc82282beb0588f8e67b83012d137` |
| final Claude old baseline and cleanup | [final/claude-baseline.json](final/claude-baseline.json) | cli-summary; structured credential redaction | `b421c982e52586cd0ba8500345e6f6ff4c50392eb136642d8363ec0b35a9d9d6` |
| same native CLI six-case comparison | [final/claude-comparison.json](final/claude-comparison.json) | json; structured credential redaction | `82e374706f36a61c6036b6b1b392dd9a9dc451b77d0ff0cf790a81464233eff3` |
| final actual SDK case results | [final/sdk-python.json](final/sdk-python.json) | sdk-summary; structured credential redaction | `542e8fc2f1134aa8576fa6002865d24241bfa8921d5cc836b9e4486e3a73f519` |
| final actual SDK case results | [final/sdk-js.json](final/sdk-js.json) | sdk-summary; structured credential redaction | `dfc4c046a79fa6f5a52cf0cc35f4477290e50489066b0c218c5c495786d4a56c` |
| final actual SDK case results | [final/sdk-cli.json](final/sdk-cli.json) | sdk-summary; structured credential redaction | `b79b159b25ddf60c6772738caf3761a2254fa1989e791e22c417dc44246a550d` |
| first default full suite four failures, original bytes | [intermediate/default-before-eof-fix.log.gz](intermediate/default-before-eof-fix.log.gz) | byte-exact gzip; mtime=0 | `6c41e93b18b9f78676fbd6541e0ed830e7d01ef15929a13bc513a7d927d757b4` |
| first default complete four panic audit | [intermediate/default-first-failure-review.json](intermediate/default-first-failure-review.json) | json; structured credential redaction | `7114ae9ea434a0cc77a2b9d853a0e73361a9201822751bee4911ac6a56668bfa` |
| PG legacy fixture dependency correction report with actual validation boundary | [final/fixes/pg-fixture-report.md](final/fixes/pg-fixture-report.md) | text; credential redaction | `fa703fe75af2a9f3214b6807095de9e4aa32873483d2f79f379d61aa27b5ba74` |
| PG legacy fixture source freeze | [final/fixes/pg-fixture-source-freeze.json](final/fixes/pg-fixture-source-freeze.json) | json; structured credential redaction | `42666442fd08e034c9c12763e01730c7551e14fd1cb78756d7375175e79bdc55` |
| shared deadline correction report with 404 remaining diagnosis boundary | [final/fixes/deadline-report.md](final/fixes/deadline-report.md) | text; credential redaction | `07cde3b9f73cb1090ac839443c1996a1095614ed16454af69a42a8049c87c4bb` |
| final correction source freeze after unchanged deadline module moved to file end | [final/fixes/deadline-source-freeze.json](final/fixes/deadline-source-freeze.json) | json; structured credential redaction | `3ba46192f4adb8b982998d21cb40361aae3fd5b6a398554c34d27078c1bde9e2` |
| B15 final observed failure and completeness review | [final/b15-review.json](final/b15-review.json) | json; structured credential redaction | `653b280d1bb1a985a24a97f6b9fb217b11bd88c6826631a8ef4ed24f4472a734` |
| B15 final observed failure review narrative | [final/b15-review.md](final/b15-review.md) | text; credential redaction | `c666f6f80187c334c3f2f0ada3ce06b67b7e9f41bab58d6c8a70c0f51aa7fcbf` |
| B15 actual SDK version matrix provenance | [final/sdk-matrix.json](final/sdk-matrix.json) | json; structured credential redaction | `c0e3891b7c168f67dd3d527c42834ebc20e32c450d075c08b5aa596eb3cce6ac` |
| final B2 actual lifecycle and cleanup | [final/b2-lifecycle.json](final/b2-lifecycle.json) | json; structured credential redaction | `6b941a8778565ef92c59fb9a988f860e85aa32b8d5b0676fb7d7c01b5739127a` |
| second B2 original auth failure | [intermediate/b2-second-auth-failure.json](intermediate/b2-second-auth-failure.json) | b2-summary; structured credential redaction | `3a28f201758cdf90ef492c47afcba02d8da8b6c3de61c4cc5af99e7dcc2496a5` |
| second B2 original cleanup6/6 | [intermediate/b2-second-auth-lifecycle.json](intermediate/b2-second-auth-lifecycle.json) | json; structured credential redaction | `9076705c9bfba438beeeb66baa0c90b8eacd8af83155bb55902e3829aafaa116` |
| B2 minimal tool auth correction diagnosis | [final/fixes/b2-auth-fixture-diagnosis.md](final/fixes/b2-auth-fixture-diagnosis.md) | text; credential redaction | `3d3fc6bb699ebe7ab1cab1a94ff16774f945090529de45148e96ad47ce00c9ca` |
| B2 minimal tool auth correction evidence | [final/fixes/b2-auth-fixture-diagnosis.json](final/fixes/b2-auth-fixture-diagnosis.json) | json; structured credential redaction | `80a1b4ffa554e3e8f76ed5e81ad4df7685b4ce79afc60ad76880ec6f2877616f` |
| B2 B16 independent existing-file audit | [final/b2-b16-review.json](final/b2-b16-review.json) | json; structured credential redaction | `67e0a7d5c55030a22e4b303fe79a11a83234af786c19a67784c6b7b0b7effc06` |
| B2 B16 evidence interpretation and boundaries | [final/b2-b16-review.md](final/b2-b16-review.md) | text; credential redaction | `232c254a2f0930b6a8a0e035dc174eb80398e24d9925aa69433fbb811f431157` |
| B2 B16 reproducible existing-file audit script | [tools/audit-b2-b16-final.py](tools/audit-b2-b16-final.py) | original bytes | `508cdcd6ff6503755ec0ba8a8d8a9e43bc77a0aa4cca9c4b0cde679b91f5a7ac` |
| final no-default feature cargo check | [final/check-no-default.log.gz](final/check-no-default.log.gz) | byte-exact gzip; mtime=0 | `8ce4d66fc310368b4a3786ff67c30822d45d3477e56b67613f54816ab8794c89` |
| final executable build | [final/build.log.gz](final/build.log.gz) | byte-exact gzip; mtime=0 | `90323255a39c97c9035fae24abdabf56cbe502d2cbbdcbfb34cbb927d17dff3e` |
| final formatting gate | [final/fmt.log.gz](final/fmt.log.gz) | byte-exact gzip; mtime=0 | `e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855` |
| final diff gate | [final/diff.log.gz](final/diff.log.gz) | byte-exact gzip; mtime=0 | `e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855` |
| final module dependencies zero violations | [final/module-deps.log.gz](final/module-deps.log.gz) | byte-exact gzip; mtime=0 | `c57513c11c5bf0289a2ecb985e81c7c6e02583a7545e51544b6244fd09a0620e` |
| final protocol literals zero violations | [final/protocol-literals.log.gz](final/protocol-literals.log.gz) | byte-exact gzip; mtime=0 | `e2c9a45b99454c76aee4dc303c11d7aa83b557c5dc1584884f77c6f18faa002b` |
| final Gemini targeted178 tests | [final/gemini-targeted.log.gz](final/gemini-targeted.log.gz) | byte-exact gzip; mtime=0 | `6ca04926cabf452381ff183f5058e6981fa8741477f3cb313a26cdf0c56ff829` |
| final deterministic capacity deadline tests | [final/capacity-deadline.log.gz](final/capacity-deadline.log.gz) | byte-exact gzip; mtime=0 | `278d0b09e5c28a9b5fa900f68b03cfb7722da9061a785484332505bafc36adf3` |
| final original shared deadline exact recheck | [final/rechecks/deadline.log.gz](final/rechecks/deadline.log.gz) | byte-exact gzip; mtime=0 | `20306b1bc4cc65575a947bd645a2d154647983e85676f0abdd9d23810d6574c3` |
| final original404 exact recheck | [final/rechecks/model-retry.log.gz](final/rechecks/model-retry.log.gz) | byte-exact gzip; mtime=0 | `030b95e1cf017a082d5f7536613c2a49c73e1428a56f1bac729987ef1007113e` |
| final original platform migration exact recheck | [final/rechecks/platform-migration.log.gz](final/rechecks/platform-migration.log.gz) | byte-exact gzip; mtime=0 | `eab48ee2e543dd83959c0b965635835fae46813262fddf8e861903c82c89796f` |
| final original dashboard migration exact recheck | [final/rechecks/dashboard-migration.log.gz](final/rechecks/dashboard-migration.log.gz) | byte-exact gzip; mtime=0 | `ea02e00f0e07c27e00e4457fa75ce374a0fdd9aa719323906a004b6e2aac52b4` |
| completed local gate command sequence | [tools/run-final-local-gates.sh](tools/run-final-local-gates.sh) | original bytes | `5ab2f128e8c15cb08abab4abb2c9915f98942edd4f5e0b68334d48d2a189fd4c` |
| completed final local gate marker and independent audit | [final/rust-review.json](final/rust-review.json) | json; structured credential redaction | `5613ab53b641dadcf10899da74119002d5f9213e509a2f78818d2013c4597fac` |
| local final validation and deadline historical/final hashes | [final/rust-review.md](final/rust-review.md) | text; credential redaction | `47d088e7850cb62798038b123d14456068bbdef69b911103b144508210ab3b49` |
| existing-file local gate audit tool | [tools/audit-rust-final.py](tools/audit-rust-final.py) | original bytes | `5dd3cc2cee8c395faa0b0a98b9ae0633774088f1ae2c65f0752812386b503a6d` |
| historical Clippy new category failure retained | [intermediate/clippy-items-after-test-module-failure.log.gz](intermediate/clippy-items-after-test-module-failure.log.gz) | byte-exact gzip; mtime=0 | `2357dd0bb89f53298c21f49dad45a2565f5aeb4ba90989bc53f8ba3b91b0b482` |
| historical first deadline fix manifest unchanged | [intermediate/deadline-first-manifest.json](intermediate/deadline-first-manifest.json) | json; structured credential redaction | `e72f0d2ac3b5a3ab73cd5622898eb7807fd032ea189a9c7fdadaa8ab705a83d1` |
| B2 auth tool pure tests final | [final/b2-auth-fixture-tests.log.gz](final/b2-auth-fixture-tests.log.gz) | byte-exact gzip; mtime=0 | `f3eda991357ed9adefecbbcf0e86166e74465eea5a19f09b9f859631940e6430` |
| completed gate original PASS marker bytes copied to text for archive | [final/local-gates.PASS.txt](final/local-gates.PASS.txt) | text; credential redaction | `be90b8f6c7df1cd6204920cd5107287ea81994cbe518b1981b2b0ad464d375b0` |
