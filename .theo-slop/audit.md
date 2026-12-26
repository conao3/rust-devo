# Stage 1 audit

Base `dcc9b0b961ceae41773379c015f7d703b5509a75`. Full review of all three Rust source files, both integration suites and the example YAML and script. These 13 findings await independent verification before any removal.

No wholly vacuous test identified. The 25 and 50 ms sleeps in tests/e2e.rs are condition-driven polls with five-second deadlines. No fixed-delay or victim-process sleep is flagged.

## 1. Correctness

`src/main.rs:1750-1761,2248-2280`

Tests mutate process-wide environment variables while the test harness runs other threads. Distinct names do not satisfy Unix set_var and remove_var safety requirements. A panic also skips restoration. Use Template::resolve with a map and set environment overrides on child commands.

## 2. Test blind spot

`src/main.rs:1519-1544`

The PascalCase parameter test reads through accessors using the same pascal_case conversion as insertion. An identity conversion on both sides passes the key check. Assert the raw SessionName and InheritAllEnv keys as well as the flag and default behavior.

## 3. Test blind spot

`tests/e2e.rs:195-210,310-328,720-735`

entries converts every read_dir failure to an empty list. A missing or unreadable devo directory can satisfy the empty-directory check. Require a successful read where the parent must persist.

## 4. Duplicate work

`src/main.rs:484,868,888,892-907,947,1079`

Validation sorts and clones the task graph, then validate-config and script generation sort it again. Default pane lookup also scans from the first task each time. Reuse the validated order and compute defaults by original index. Only the lookup change is timed in 10wh.md.

## 5. Inactive paths

`src/main.rs:259-275,1300,1473-1481`

All registered parameters have required=false. The required error and help branches have no current caller. Validated tasks cannot reach the <invalid> pane fallback. The empty-name guard also makes the subsequent missing-first-character error unreachable. Check intended extension points before simplifying.

## 6. Redundant wrapper

`src/main.rs:679-694`

RunOptions::new only assigns fields. Three positional booleans obscure which behavior each call selects. Named fields would make the call sites explicit.

## 7. Duplicate logic

`src/main.rs:1215-1234`

The RightOf and DownOf arms repeat the base lookup and split-window formatting. Only the orientation flag differs. Preserve both directions in the example plan.

## 8. Duplicate fixture

`src/main.rs:1939-1990,2345-2405`

The tracing test manually prepares a stub executable, runtime directory, PATH and Bash invocation already provided by StubRun. Keep the sentinel checks and supply the value through the configure callback.

## 9. Duplicate lifecycle

`tests/e2e.rs:233-329,383-514`

The two lifecycle paths repeat start, describe, pane checks, stop and cleanup polling. Preserve the distinct YAML session and CLI override cases when sharing the assertions.

## 10. Repeated comments

`tests/e2e.rs:405,434,466,480,496`

Numbered comments restate the commands, status assertions and cleanup deadline. The distinction between YAML and CLI session selection would explain the purpose of this case.

## 11. Duplicate logic

`src/main.rs:1356-1361 and tests/e2e.rs:26-31`

The integration session_key helper mirrors production byte formatting. Keep independent fixed hex expectations.

## 12. Correctness

`src/render.rs:101-154`

grid treats every cell as one line. A generated script contains embedded newlines, so table output places script lines outside the borders. Reproduce with devo session generate-session-script --file examples/devo.yaml --output table. Render each physical line separately.

## 13. Duplicate logic

`src/main.rs:2476-2486,2763-2774`

The session directory test maps directory entries to file names exactly as entries_of does. Reuse the existing helper while retaining the exact expected list.
