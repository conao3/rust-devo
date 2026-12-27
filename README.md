<p align="center"><img src="docs/assets/banner.png" alt="devo: Generate and run reproducible tmux development workflows from a small DSL" width="880"></p>
<p align="center"><strong>Generate and run reproducible tmux development workflows from a small DSL</strong></p>
<p align="center"><a href="https://github.com/conao3/rust-devo/actions/workflows/ci.yml"><img src="https://github.com/conao3/rust-devo/actions/workflows/ci.yml/badge.svg?branch=master" alt="CI"></a> <a href="https://github.com/conao3/rust-devo/releases"><img src="https://img.shields.io/github/v/tag/conao3/rust-devo" alt="Latest tag"></a> <a href="LICENSE"><img src="https://img.shields.io/github/license/conao3/rust-devo" alt="License"></a> <a href="https://github.com/conao3/rust-devo/stargazers"><img src="https://img.shields.io/github/stars/conao3/rust-devo?style=flat" alt="GitHub stars"></a></p>
<p align="center"><a href="#quick-start">Quick start</a> | <a href="#commands">Commands</a> | <a href="#documentation">Documentation</a> | <a href="#license">License</a></p>
<h1>devo</h1>

Recreating a multi-pane `tmux` workspace by hand after every reboot or branch switch wastes time and drifts across teammates. `devo` ("dev orchestrator") compiles a small YAML DSL (`devo.yaml`) into reproducible `tmux` shell commands and runs them via `bash`.

## Quick start

`devo` (v2.0.3) requires `tmux`. Install from crates.io or build from source with Nix:

```bash
# Cargo
cargo install devo

# From source
nix develop && make build
```

Validate your `devo.yaml`, inspect the generated script, and start the session:

```bash
devo session validate-config --file devo.yaml --strict
devo session generate-session-script --file devo.yaml
devo session start-session --file devo.yaml --attach-or-create
```

## Example configuration

```yaml
session_name: "${PROJECT_NAME:-myapp}-dev"
inherit_env:
  - RUST_LOG
hook_session_started: "echo session started"
hook_session_closed: "echo session closed"
tasks:
  editor:
    layout: root
    command: "nvim"
    focus: true
  server:
    layout: "right_of:editor"
    command: "cargo watch -x run"
  logs:
    layout: "down_of:server"
    command: "tail -f app.log"
```

Running `devo session generate-session-script` emits the exact `tmux` commands that build this layout, so you can review or pipe the script before executing it.

## Commands

| Command | Purpose |
| --- | --- |
| `devo session validate-config` | Check `devo.yaml` syntax and layout references |
| `devo session generate-session-script` | Print the generated `tmux` shell script |
| `devo session start-session` | Generate and execute the session script via `bash` |
| `devo session describe-session` | Inspect the resolved session structure and tasks |
| `devo session stop-session` | Stop a running `tmux` session |

Common flags:

- `--file <path>`: path to the YAML workflow file.
- `--strict`: fail validation on warnings or ambiguous definitions.
- `--session-name <name>`: override the session name from `devo.yaml`.
- `--attach` / `--attach-or-create`: attach immediately or reuse an existing session.
- `--inherit-all-env`: snapshot the full calling environment into the session.
- `--output json|text|table`: choose the output format for inspection commands.

## Capabilities

- **Declarative pane layouts**: place panes with `root`, `right_of:<task>`, and `down_of:<task>`, plus explicit pane focus control.
- **Dynamic session naming**: expand `${VAR:-default}` expressions in session names.
- **Private environment snapshots**: source `inherit_env` values from `$XDG_RUNTIME_DIR/devo/<hexkey>/env.sh` with mode `600`.
- **Lifecycle hooks**: run shell commands on `hook_session_started` and `hook_session_closed`.

## Documentation

See [docs/dsl-and-examples.md](docs/dsl-and-examples.md) for the full YAML schema, layout rules, and multi-window examples.

## License

Licensed under the [Apache-2.0](LICENSE) license. Copyright (c) conao3.
