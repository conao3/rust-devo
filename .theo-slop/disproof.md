# Stage 2 independent disproof

Audited `7b57b661a99c89af072820db7bdba2355cdee754` against base `dcc9b0b961ceae41773379c015f7d703b5509a75`.

**8 survived, 5 disproved, 0 vetoed.** Reviewed all six Stage 1 files. Counts cover the 13 audit IDs once each. Disproved includes changes rejected as churn. Only the stated portions of mixed findings survive.

Cargo.toml defines a binary only. Preserve all of api-surface.before.txt, including all five operations, flag precedence, help, output fields, templates, exit codes and script bytes. Preserve debug keys and the runtime path contract used by downstream tools. No source, test or workflow changes.

No victim sleeps proposed. tests/e2e.rs lines 327, 513, 609, 633 and 731 poll cleanup or output conditions at 25 or 50 ms with five-second deadlines. Keep all intervals, deadlines and intentional child delays.

## Independent checks

Built the pinned, unchanged binary with Rust 1.100.1 and cargo build --locked --release. Targeted CLI checks only. The full suite was not rerun.

Finding 2. Running start-session with --debug --file missing.invalid --session-name from-flag --attach --no-attach --inherit-all-env emitted File, SessionName, Attach=false and InheritAllEnv=true before extension validation stopped execution.

Finding 4. Recalculated the 12 pairs in 10wh.md (median 12.69x, minimum 9.35x). Independently ran session validate-config --file on 8,000 tasks t00000 through t07999 with cmd ':' in flow mappings. Compared omitted panes with explicit root then down_of:<previous ID> on the same release binary. After one warmup each, alternated AB and BA for 12 pairs, timing subprocess.check_output with perf_counter_ns. All 26 outputs matched byte for byte (560044 bytes). Median paired implicit/explicit ratio 11.17x, minimum 9.03x. Explicit YAML adds parsing work but bypasses all 128016000 ID comparisons. This control corroborates the bottleneck, without timing a patched build or claiming gains on small inputs.

Finding 12. Running session generate-session-script --file examples/devo.yaml --output table produced 143 physical lines. 139 lacked paired border characters, including the shebang row and the following bare set command. With --output text the bytes matched examples/devo.plan.sh.

Reject dropping cargo check in ci.yml:103 and ci-macos.yml:66. Stage 1 cold totals give 20.047409 / 15.417008 = 1.30x. Warm check took 74 ms against a 1.66 to 3.98 s warm test range in baseline.json. A single pair cannot attribute the warm difference to check or establish a deterministic gain. Keep diagnostics and action locks.

## Verdicts

### 1. Parallel environment writes (survived)

`src/main.rs:1677,1706,1750-1761,2248-2280,2531`

Distinct keys cannot isolate the Unix process environment. Multiple tests write concurrently with other writers and vars_os at 736. Unwinding skips restoration and var().ok() loses non-UTF-8 values. The parity child already uses env/env_remove. Use Template::resolve with injected values for pure cases and process-local child settings for shell and launcher tests. Keep real expansion and inheritance coverage.

### 2. PascalCase regression escapes the test (survived)

`src/main.rs:174-185,241,411,1519-1544`

Replacing pascal_case with identity at its definition changes both insertion and lookup together. All four assertions still pass while --debug prints the raw map with changed keys. Output struct tests exercise separate serde logic. Check SessionName and InheritAllEnv directly alongside default File and explicit Attach=false. Keep accessor checks.

### 3. Directory read errors look empty (survived)

`tests/e2e.rs:195-210,262,314-327,725-731`

The start assertion expects a nonempty list. Normal cleanup also requires runtime entries equal to ["devo"], excluding a persistently absent parent but accepting an unreadable one or a regular file named devo. Rollback lacks even that cross-check. A stale session hidden by a read error passes the emptiness predicate. Require a successful listing for an empty parent, retaining hook, marker and deadline checks.

### 4. Implicit pane lookup only (survived)

`src/main.rs:759-770,868-907,947,484-491,1079,1211,1300`

Each missing pane scans to its own ID in the original list. Validation, two sorts and status formatting total 4*n*(n+1)/2 comparisons. Explicit panes bypass position(). Preserve original predecessors even after reordering, strict YAML checks, cycle errors, execution order and describe config order. No independent timing supports reusing the sort or changing graph ownership.

### 5. Unreachable private branches (survived)

`src/main.rs:57-165,259-275,596,769,1293-1300,1473-1481`

All six Param definitions set required=false. No external registry exists. Only describe calls session_status with a validated immutable config, so its own tasks cannot fail pane resolution. An empty str is the only one without a first char. Remove only inactive metadata and duplicate guards, propagate unexpected status errors without panicking and preserve help, Params::text errors and empty-name diagnostics.

### 6. Options constructor (disproved)

`src/main.rs:506,523,679-694,1653,1657,2409,2550,2777`

Both production callers and five test call sites use the constructor. The booleans map to the intended fields. Switching to literals is a readability preference with no demonstrated defect or speedup.

### 7. Split directions (disproved)

`src/main.rs:1215-1234`

The two arms emit distinct tmux commands. examples/devo.plan.sh:105,114,121,128 exercises both flags and tests/example_plan.rs:24 compares bytes. A shared formatter still needs orientation dispatch. No divergent behavior or material improvement justifies this small rewrite.

### 8. Duplicated tracing fixture (survived)

`src/main.rs:1939-1990,2343-2405`

StubRun already installs the same executable and runs the same script with identical Bash tracing, PATH and runtime setup. Its extra stub logging and TMUX removal do not disable tracing or change this single-task snapshot. Supply DEVO_TEST_SECRET through configure, keep success and both stream checks, and rely on Drop for cleanup.

### 9. Lifecycle cases differ (disproved)

`tests/e2e.rs:213-329,345-379,383-514`

The helper always passes --session-name, supports a failing hook, checks env.sh and exact directory contents. The standalone case uses YAML throughout, explicitly requests JSON and checks session directory removal. Reusing the helper as written would mask YAML regressions. Parameterizing both flows is speculative.

### 10. Lifecycle comments (disproved)

`tests/e2e.rs:405,434,466,480,496`

The headings identify the unattached path, running and stopped states and asynchronous cleanup boundary in a long test. None contradicts the assertions. Editing only this prose is low signal.

### 11. Independent session key oracle (disproved)

`tests/e2e.rs:26-31,262-264,423,548-553 and src/main.rs:1356-1361,2415-2449`

The integration binary cannot import the private helper. Computing expected paths independently covers dynamic names and tmux normalization collisions. Fixed ASCII, traversal and UTF-8 vectors already anchor the unit tests alongside shell parity. Keep this independent check.

### 12. Multiline table corruption (survived)

`src/render.rs:46-61,101-154,173-186 and src/main.rs:1289`

Script is a scalar and retains literal newlines. grid sums the whole string width and wraps it only once. The existing wide-character test covers single-line cells only. Size columns by the widest physical line and pad adjacent cells on continuations. Preserve blank lines, wide characters, single-line tables and exact text and JSON output.

### 13. Duplicate directory collection (survived)

`src/main.rs:2476-2486,2742,2763-2774`

Both paths require successful read_dir and successful entries, convert file names with identical lossy conversion and collect without sorting. Only the outer expect label differs. Use entries_of on the same devo path and retain exact singleton equality against session_key("feature/x").
