# CI execution time

One measured opportunity is the separate Cargo check in ci.yml lines 103-104 and ci-macos.yml lines 66-67. The test command builds this binary for integration tests as well as compiling unit tests. Consider keeping just the test step if separate early diagnostics are optional.

Codex Cloud Linux, Rust 1.100.1, tmux 3.5a, downloaded crates, separate empty CARGO_TARGET_DIR per arm. Python perf_counter measures each subprocess including output capture. A runs `cargo check --locked --all-features` then `cargo test --locked --all-features`. B runs the same test command alone. Each arm repeats once warm. All six commands exit 0.

| Cache | A check (s) | A test (s) | B test (s) | A total minus B (s) |
| --- | ---: | ---: | ---: | ---: |
| Cold | 10.806912 | 9.240497 | 15.417008 | 4.630401 |
| Warm | 0.073803 | 3.242774 | 1.827182 | 1.489395 |

The cold comparison includes shared compilation between check and test. Warm check costs only 0.074 s and test variance dominates the warm difference. One observation per state gives no reliable hosted-runner projection. Queue time is excluded.

Both CI workflows cache Cargo registry, git and target data. PR concurrency cancels superseded runs. All jobs across CI and release have timeouts. No forced single-job builds. Unscheduled test and coverage jobs use nix develop for tmux without explicit Nix store caching. Coverage compiles cargo-llvm-cov from source. Manual release has no explicit Cargo cache and builds cross from Git in two Linux jobs. These costs are unmeasured and excluded from the count. Distinct release targets and instrumented coverage serve separate purposes. No workflow or action lock changes.
