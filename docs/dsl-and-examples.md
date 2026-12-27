# devo DSL Examples and Commands

Full DSL examples and command reference for `devo`. See [README.md](../README.md) for quick start.

## examples

### simple example

`devo.yaml`:

```yaml
tasks:
  - id: editor
    cmd: nvim

  - id: logs
    cmd: tail -f /var/log/system.log
```

Layout result (conceptual):

```text
+-------------------------+
| editor (root)           |
| nvim                    |
+-------------------------+
| logs (down_of:editor)   |
| tail -f ...             |
+-------------------------+
```

Generated command flow (simplified):

```text
new-session -> capture root pane id
editor uses root pane
split down from editor -> logs pane
send-keys to editor and logs
```

### advanced example

`devo.yaml`:

```yaml
hook_session_closed: run-shell 'cd $PROJECT_ROOT && nix run $FLAKE_REF#dev-stop'
hook_session_started: |
  echo "session started: $SESSION_NAME"
inherit_env:
  - DEV_CMD
  - DEV_FRONTEND
  - DEV_KINTONE_JS
  - BIND_IP
  - COMPOSE_PROJECT_NAME

tasks:
  - id: backend
    pane: root
    cmd: $DEV_CMD make start-backend-dev

  - id: repl
    pane: right_of:backend
    cmd:
      - $DEV_CMD make -C backend repl NREPL_HOST='${BIND_IP}'
      - (go)

  - id: frontend
    pane: down_of:backend
    cmd: $DEV_CMD $DEV_FRONTEND

  - id: kintone_js
    pane: down_of:frontend
    cmd: $DEV_CMD $DEV_KINTONE_JS

  - id: compose
    pane: down_of:repl
    cmd: env UID=$(id -u) GID=$(id -g) HOST_IP='${BIND_IP}' docker compose -p $COMPOSE_PROJECT_NAME up
```

Layout result (conceptual):

```text
+-----------------------------+-----------------------------+
| backend (root)              | repl (right_of:backend)    |
| make start-backend-dev      | make -C backend repl       |
+-----------------------------+-----------------------------+
| frontend (down_of:backend)  | compose (down_of:repl)     |
| $DEV_FRONTEND               | docker compose up           |
+-----------------------------+-----------------------------+
| kintone_js (down_of:front.) |                             |
| $DEV_KINTONE_JS             |                             |
+-----------------------------+-----------------------------+
```

Execution ordering rules:

```text
1) pane dependency: right_of/down_of requires its base pane task
2) if multiple tasks are available, file order is preserved
```

## commands

devo follows the AWS CLI grammar: `devo [global options] <command> <subcommand> [--parameter value ...]`.
All parameters are named; there are no positional arguments.

```bash
devo session validate-config --file devo.yaml --strict --output table
devo session generate-session-script --file devo.yaml --output text
devo session start-session --file devo.yaml
devo session start-session --session-name my-worktree --file devo.yaml
devo session start-session --attach-or-create --session-name my-worktree
nix develop -c devo session start-session --attach --inherit-all-env
devo session describe-session --session-name my-worktree
devo session stop-session --session-name my-worktree
```

| subcommand | parameters | output |
|---|---|---|
| `session validate-config` | `--file`, `--strict` | `Valid`, `Focus`, `Tasks[].TaskId`, `Tasks[].Pane` |
| `session generate-session-script` | `--file`, `--session-name`, `--inherit-all-env` | `Script` |
| `session start-session` | `--file`, `--session-name`, `--attach`, `--attach-or-create`, `--inherit-all-env` | `SessionName`, `Created`, `Attached` |
| `session describe-session` | `--file`, `--session-name` | `SessionName`, `Exists`, `Tasks[].TaskId`, `Tasks[].Pane`, `Panes[].PaneId`, `Panes[].PaneIndex`, `Panes[].TaskId`, `Panes[].Title`, `Panes[].Active`, `Panes[].CurrentCommand`, `Panes[].CurrentPath` |
| `session stop-session` | `--file`, `--session-name` | `SessionName`, `Stopped` |

`--file` defaults to `devo.yaml` and requires a `.yaml` or `.yml` extension (other extensions exit with `252` before the file is read). Booleans take `--flag` / `--no-flag`.
A value starting with `file://` is read from that file (`file:///dev/stdin` reads standard input); one final line break is dropped.

Global options: `--output json|text|table` (default `json`), `--debug`, `--version`.
`help` works at every level: `devo help`, `devo session help`, `devo session start-session help`.

Exit codes: `0` success, `252` invalid command line or parameter, `254` failure on the target side (config cannot be read or is invalid, the session does not exist or already exists, tmux or the session script fails), `255` any other failure.

`validate-config` checks YAML, session-template syntax, and the pane graph, then lists tasks in execution order with their effective pane placements. It does not resolve environment variables, run hooks or pane commands, or contact tmux. Use `--strict` to catch unknown top-level or task keys such as a misspelled `pane`; otherwise unknown keys are ignored for compatibility.

`generate-session-script` returns the generated shell script; `--output text` prints it as is. `start-session` runs the script with `bash` and then prints its result. Without `--attach`, the output of the script goes to stderr so that stdout carries only the result. With `--attach` or `--attach-or-create` the terminal is handed to tmux and the result is printed after you detach. When creating the session or its panes fails, the script removes the new session; a failing `hook_session_started` leaves it running.

`--session-name` overrides the `session` value from `devo.yaml`. This is intended for external tools that need to choose deterministic tmux session names per worktree or task. An empty value (`--session-name ""`) exits with `252`.

`--attach-or-create` attaches to an existing session when it exists (`Created` is `false`). If it does not exist, devo creates it from the config and attaches afterward.

`--inherit-all-env` snapshots every environment variable of the process that runs devo and sources it before each pane command, the same way `inherit_env` does for the listed names. tmux panes otherwise start from the tmux server environment, so this is how a `nix develop -c devo session start-session` (or any wrapper that prepares `PATH` and friends) reaches the panes. Shell- and terminal-specific variables (`PWD`, `SHLVL`, `SHELL`, `TERM`, `TMUX`, `TMUX_PANE`, `HOME`, `USER`, `TMPDIR` and the other `nix develop` temp-dir variables, `DIRENV_*`, ...) stay with each pane.

When `inherit_env`, `--inherit-all-env` or `hook_session_closed` is used, the session script keeps the environment snapshot (`env.sh`, mode 600) and the cleanup script of the session in a session directory, `$XDG_RUNTIME_DIR/devo/<key>/`, or `${TMPDIR:-/tmp}/devo-<uid>/<key>/` when `XDG_RUNTIME_DIR` is not set. `<key>` is the lowercase hex encoding of the session name's bytes, so the name is at most 127 bytes. The script creates the parent with mode 700 when it is missing, and stops unless the parent is a directory owned by the current user and not a symbolic link. It replaces a stale per-session directory only after creating the new tmux session. When the session closes, a global `session-closed` hook runs `hook_session_closed`, then unregisters itself and removes the session directory, whatever the exit status of `hook_session_closed`. A session directory left behind by a killed tmux server is removed on the next start of the same session name.

Devo stores the key in the session option `@devo_session_key` and uses that key to find its sessions. It falls back to the exact tmux name only for sessions with no Devo key. tmux changes dots and colons to underscores in displayed names. When that display name is already in use by a different session, Devo lets tmux choose a display name and continues to use the original logical name for start, describe and stop. Session names may include spaces, quotes, `/`, `.`, `:` or backslashes, but must not contain control characters.

`describe-session` reports whether the tmux session exists (`Exists`; a missing session is not an error), the configured tasks, and the current tmux panes in all windows of the session (`Panes[].PaneIndex` is relative to its window). Devo stores each task id in the pane-local tmux option `@devo_task_id` when creating panes, so external tools can correlate panes with tasks (`Panes[].TaskId`).

`stop-session` kills the session and exits with `254` when the session does not exist.
