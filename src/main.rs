mod render;
mod session_template;

use std::collections::{BTreeSet, HashMap};
use std::ffi::OsString;
use std::fs;
use std::io::Write;
use std::os::fd::AsFd;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command as Process, ExitCode, Stdio};

use anyhow::{anyhow, bail, Context};
use clap::{Arg, ArgAction, ArgMatches, Command};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use session_template::Template;

#[derive(Debug)]
enum Failure {
    Usage(String),
    Target(String),
    Other(String),
}

impl Failure {
    fn code(&self) -> u8 {
        match self {
            Failure::Usage(_) => 252,
            Failure::Target(_) => 254,
            Failure::Other(_) => 255,
        }
    }

    fn message(&self) -> &str {
        match self {
            Failure::Usage(message) | Failure::Target(message) | Failure::Other(message) => message,
        }
    }

    fn target(error: anyhow::Error) -> Self {
        Failure::Target(format!("{error:#}"))
    }
}

type Result<T> = std::result::Result<T, Failure>;

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Text,
    Flag,
}

struct Param {
    name: &'static str,
    kind: Kind,
    required: bool,
    default: Option<&'static str>,
    help: &'static str,
}

struct Group {
    name: &'static str,
    about: &'static str,
}

struct Operation {
    group: &'static str,
    name: &'static str,
    about: &'static str,
    params: &'static [Param],
    run: fn(&Params) -> Result<Value>,
}

const FILE: Param = Param {
    name: "file",
    kind: Kind::Text,
    required: false,
    default: Some("devo.yaml"),
    help: "Path to the devo config file (.yaml/.yml)",
};

const SESSION_NAME: Param = Param {
    name: "session-name",
    kind: Kind::Text,
    required: false,
    default: None,
    help: "tmux session name; overrides `session` in the config and the SESSION_NAME environment variable",
};

const INHERIT_ALL_ENV: Param = Param {
    name: "inherit-all-env",
    kind: Kind::Flag,
    required: false,
    default: None,
    help: "Snapshot every environment variable of the launching process for the panes",
};

const GROUPS: &[Group] = &[Group {
    name: "session",
    about: "Validate a devo config and generate, start, describe, or stop its tmux session",
}];

const OPERATIONS: &[Operation] = &[
    Operation {
        group: "session",
        name: "validate-config",
        about: "Validate YAML and show the planned pane order without running tmux or shell commands",
        params: &[
            FILE,
            Param {
                name: "strict",
                kind: Kind::Flag,
                required: false,
                default: None,
                help: "Reject unknown configuration keys in addition to structural errors",
            },
        ],
        run: validate_config_command,
    },
    Operation {
        group: "session",
        name: "generate-session-script",
        about: "Generate the bash script that creates the tmux session, without running it",
        params: &[FILE, SESSION_NAME, INHERIT_ALL_ENV],
        run: generate_session_script,
    },
    Operation {
        group: "session",
        name: "start-session",
        about: "Generate the session script and run it with bash; with --attach the terminal is handed to tmux until detach",
        params: &[
            FILE,
            SESSION_NAME,
            Param {
                name: "attach",
                kind: Kind::Flag,
                required: false,
                default: None,
                help: "Attach to the tmux session after creating it",
            },
            Param {
                name: "attach-or-create",
                kind: Kind::Flag,
                required: false,
                default: None,
                help: "Attach to the session when it exists; otherwise create it and attach",
            },
            INHERIT_ALL_ENV,
        ],
        run: start_session,
    },
    Operation {
        group: "session",
        name: "describe-session",
        about: "Describe whether the tmux session exists, the configured tasks, and the current panes",
        params: &[FILE, SESSION_NAME],
        run: describe_session,
    },
    Operation {
        group: "session",
        name: "stop-session",
        about: "Kill the tmux session",
        params: &[FILE, SESSION_NAME],
        run: stop_session,
    },
];

#[derive(Debug)]
struct Params(Map<String, Value>);

impl Params {
    fn optional_text(&self, name: &str) -> Option<&str> {
        self.0.get(&pascal_case(name)).and_then(Value::as_str)
    }

    fn text(&self, name: &str) -> Result<&str> {
        self.optional_text(name)
            .ok_or_else(|| Failure::Usage(format!("missing required parameter --{name}")))
    }

    fn flag(&self, name: &str) -> bool {
        self.0
            .get(&pascal_case(name))
            .and_then(Value::as_bool)
            .unwrap_or(false)
    }

    fn session_name(&self) -> Result<Option<String>> {
        match self.optional_text("session-name") {
            Some("") => Err(Failure::Usage(
                "--session-name must not be empty".to_owned(),
            )),
            other => Ok(other.map(str::to_owned)),
        }
    }

    fn config(&self) -> Result<Config> {
        load_config_with_mode(Path::new(self.text("file")?), self.flag("strict"))
    }
}

impl Operation {
    fn command(&self) -> Command {
        let mut command = Command::new(self.name).about(self.about);
        for param in self.params {
            command = match param.kind {
                Kind::Text => command.arg(
                    Arg::new(param.name)
                        .long(param.name)
                        .value_name(param.name.to_uppercase().replace('-', "_"))
                        .value_parser(read_value)
                        .help(param_help(param)),
                ),
                Kind::Flag => {
                    let negated = format!("no-{}", param.name);
                    command
                        .arg(
                            Arg::new(param.name)
                                .long(param.name)
                                .action(ArgAction::SetTrue)
                                .overrides_with(negated.clone())
                                .help(param.help),
                        )
                        .arg(
                            Arg::new(negated.clone())
                                .long(negated)
                                .action(ArgAction::SetTrue)
                                .overrides_with(param.name)
                                .help(format!("Turn off --{}", param.name)),
                        )
                }
            };
        }
        command
    }

    fn params(&self, matches: &ArgMatches) -> Result<Params> {
        let mut values = Map::new();
        for param in self.params {
            let key = pascal_case(param.name);
            match param.kind {
                Kind::Text => {
                    if let Some(value) = matches.get_one::<String>(param.name) {
                        values.insert(key.clone(), Value::String(value.clone()));
                    }
                }
                Kind::Flag => {
                    if matches.get_flag(param.name) {
                        values.insert(key.clone(), Value::Bool(true));
                    } else if matches.get_flag(&format!("no-{}", param.name)) {
                        values.insert(key.clone(), Value::Bool(false));
                    }
                }
            }
            if !values.contains_key(&key) {
                if let Some(default) = param.default {
                    values.insert(key, Value::String(default.to_owned()));
                } else if param.required {
                    return Err(Failure::Usage(format!(
                        "missing required parameter --{}",
                        param.name
                    )));
                }
            }
        }
        Ok(Params(values))
    }
}

fn param_help(param: &Param) -> String {
    match (param.required, param.default) {
        (true, _) => format!("{} (required)", param.help),
        (false, Some(default)) => format!("{} [default: {default}]", param.help),
        (false, None) => param.help.to_owned(),
    }
}

fn pascal_case(name: &str) -> String {
    name.split('-')
        .map(|word| {
            let mut characters = word.chars();
            characters
                .next()
                .map(|first| first.to_uppercase().chain(characters).collect::<String>())
                .unwrap_or_default()
        })
        .collect()
}

/// A `file://` value is the content of that file without its final line break.
fn read_value(value: &str) -> std::result::Result<String, String> {
    match value.strip_prefix("file://") {
        Some(path) => {
            let mut content =
                fs::read_to_string(path).map_err(|error| format!("{path}: {error}"))?;
            if content.ends_with('\n') {
                content.pop();
                if content.ends_with('\r') {
                    content.pop();
                }
            }
            Ok(content)
        }
        None => Ok(value.to_owned()),
    }
}

fn cli() -> Command {
    let mut root = Command::new("devo")
        .version(env!("CARGO_PKG_VERSION"))
        .propagate_version(true)
        .about("Generate and run tmux workflows from a small YAML DSL")
        .subcommand_required(true)
        .arg_required_else_help(true)
        .arg(
            Arg::new("output")
                .long("output")
                .global(true)
                .help_heading("Global Options")
                .value_parser(["json", "text", "table"])
                .default_value("json")
                .help("Output format"),
        )
        .arg(
            Arg::new("debug")
                .long("debug")
                .global(true)
                .help_heading("Global Options")
                .action(ArgAction::SetTrue)
                .help("Print the resolved operation and parameters to stderr"),
        );
    for group in GROUPS {
        let mut command = Command::new(group.name)
            .about(group.about)
            .subcommand_required(true)
            .arg_required_else_help(true);
        for operation in OPERATIONS
            .iter()
            .filter(|operation| operation.group == group.name)
        {
            command = command.subcommand(operation.command());
        }
        root = root.subcommand(command);
    }
    root
}

fn normalize_help(mut args: Vec<OsString>) -> Vec<OsString> {
    let length = args.len();
    if length >= 3
        && args[length - 1] == "help"
        && !args[length - 2].to_string_lossy().starts_with('-')
    {
        args[length - 1] = OsString::from("--help");
    }
    args
}

fn main() -> ExitCode {
    let args = normalize_help(std::env::args_os().collect());
    let matches = match cli().try_get_matches_from(args) {
        Ok(matches) => matches,
        Err(error) => {
            let _ = error.print();
            return ExitCode::from(if error.use_stderr() { 252 } else { 0 });
        }
    };
    match execute(&matches) {
        Ok(output) => match print_result(&mut std::io::stdout().lock(), &output) {
            Ok(()) => ExitCode::SUCCESS,
            Err(error) => {
                let _ = writeln!(
                    std::io::stderr(),
                    "error: failed to write the result: {error}"
                );
                ExitCode::from(255)
            }
        },
        Err(failure) => {
            eprintln!("error: {}", failure.message());
            ExitCode::from(failure.code())
        }
    }
}

/// Writes the result. A reader that closes the pipe early (`devo ... | head`)
/// is not a failure.
fn print_result(out: &mut impl Write, output: &str) -> std::io::Result<()> {
    match writeln!(out, "{output}").and_then(|()| out.flush()) {
        Err(error) if error.kind() == std::io::ErrorKind::BrokenPipe => Ok(()),
        result => result,
    }
}

fn execute(matches: &ArgMatches) -> Result<String> {
    let (group, group_matches) = matches
        .subcommand()
        .ok_or_else(|| Failure::Usage("missing command".to_owned()))?;
    let (name, leaf) = group_matches
        .subcommand()
        .ok_or_else(|| Failure::Usage("missing subcommand".to_owned()))?;
    let operation = OPERATIONS
        .iter()
        .find(|operation| operation.group == group && operation.name == name)
        .ok_or_else(|| Failure::Other(format!("operation `{group} {name}` is not defined")))?;
    let debug = leaf.get_flag("debug");
    let params = operation.params(leaf)?;
    if debug {
        eprintln!("debug: operation: {group} {name}");
        eprintln!("debug: parameters: {}", Value::Object(params.0.clone()));
    }
    let output = (operation.run)(&params)?;
    Ok(match leaf.get_one::<String>("output").map(String::as_str) {
        Some("text") => render::text(&output),
        Some("table") => render::table(&output),
        _ => render::json(&output),
    })
}

fn to_value<T: Serialize>(value: &T) -> Result<Value> {
    serde_json::to_value(value).map_err(|error| Failure::Other(error.to_string()))
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct ValidateConfigOutput {
    valid: bool,
    focus: Option<String>,
    tasks: Vec<TaskStatus>,
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct GenerateSessionScriptOutput {
    script: String,
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct StartSessionOutput {
    session_name: String,
    created: bool,
    attached: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
struct DescribeSessionOutput {
    session_name: String,
    exists: bool,
    tasks: Vec<TaskStatus>,
    panes: Vec<PaneStatus>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
struct TaskStatus {
    task_id: String,
    pane: String,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "PascalCase")]
struct PaneStatus {
    pane_id: String,
    pane_index: String,
    task_id: String,
    title: String,
    active: bool,
    current_command: String,
    current_path: String,
}

#[derive(Serialize)]
#[serde(rename_all = "PascalCase")]
struct StopSessionOutput {
    session_name: String,
    stopped: bool,
}

fn validate_config_command(params: &Params) -> Result<Value> {
    let cfg = params.config()?;
    let tasks = topo_sort(&cfg)
        .and_then(|tasks| {
            tasks
                .iter()
                .map(|task| {
                    Ok(TaskStatus {
                        task_id: task.id.clone(),
                        pane: effective_pane_string(&cfg, task)?,
                    })
                })
                .collect()
        })
        .map_err(Failure::target)?;
    to_value(&ValidateConfigOutput {
        valid: true,
        focus: cfg.focus,
        tasks,
    })
}

fn generate_session_script(params: &Params) -> Result<Value> {
    let cfg = params.config()?;
    let opts = RunOptions::new(
        params.session_name()?,
        false,
        false,
        params.flag("inherit-all-env"),
    );
    let script = generate_script(&cfg, &opts).map_err(Failure::target)?;
    to_value(&GenerateSessionScriptOutput { script })
}

fn start_session(params: &Params) -> Result<Value> {
    let cfg = params.config()?;
    let session = params.session_name()?;
    let attach = params.flag("attach");
    let attach_or_create = params.flag("attach-or-create");
    let session_name = resolve_session_name(&cfg, session).map_err(Failure::target)?;
    let created = !(attach_or_create && find_tmux_session(&session_name)?.is_some());
    let opts = RunOptions::new(
        Some(session_name.clone()),
        attach,
        attach_or_create,
        params.flag("inherit-all-env"),
    );
    let script = generate_script(&cfg, &opts).map_err(Failure::target)?;
    let script_file =
        TempScript::write(&script).map_err(|error| Failure::Other(format!("{error:#}")))?;
    let attached = attach || attach_or_create;
    let stdout = if attached {
        Stdio::inherit()
    } else {
        std::io::stderr()
            .as_fd()
            .try_clone_to_owned()
            .map(Stdio::from)
            .map_err(|error| Failure::Other(format!("failed to duplicate stderr: {error}")))?
    };
    let status = Process::new("bash")
        .args(["-eux", "-o", "pipefail", "-o", "posix", "--"])
        .arg(&script_file.0)
        .stdout(stdout)
        .status()
        .map_err(|error| Failure::Other(format!("failed to run bash: {error}")))?;
    if !status.success() {
        return Err(Failure::Target(format!(
            "session script for `{session_name}` failed ({status})"
        )));
    }
    to_value(&StartSessionOutput {
        session_name,
        created,
        attached,
    })
}

struct TempScript(PathBuf);

impl TempScript {
    fn write(script: &str) -> anyhow::Result<Self> {
        let dir = std::env::temp_dir();
        for index in 0..128 {
            let path = dir.join(format!("devo-{}-{index}.sh", std::process::id()));
            let mut file = match fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&path)
            {
                Ok(file) => file,
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => {
                    return Err(error).context("failed to create temporary session script")
                }
            };
            let script_file = Self(path);
            file.write_all(script.as_bytes())
                .context("failed to write temporary session script")?;
            return Ok(script_file);
        }
        bail!("could not allocate a temporary session script");
    }
}

impl Drop for TempScript {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.0);
    }
}

fn describe_session(params: &Params) -> Result<Value> {
    let cfg = params.config()?;
    to_value(&session_status(&cfg, params.session_name()?)?)
}

fn stop_session(params: &Params) -> Result<Value> {
    let cfg = params.config()?;
    let session_name =
        resolve_session_name(&cfg, params.session_name()?).map_err(Failure::target)?;
    let Some(session_id) = find_tmux_session(&session_name)? else {
        return Err(Failure::Target(format!(
            "tmux session `{session_name}` does not exist"
        )));
    };
    let output = Process::new("tmux")
        .arg("kill-session")
        .arg("-t")
        .arg(&session_id)
        .output()
        .map_err(|error| Failure::Other(format!("failed to run tmux kill-session: {error}")))?;
    if !output.status.success() {
        return Err(Failure::Target(format!(
            "tmux kill-session failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    to_value(&StopSessionOutput {
        session_name,
        stopped: true,
    })
}

#[derive(Debug, Deserialize)]
struct Config {
    #[serde(default)]
    session: Option<String>,
    #[serde(default)]
    hook_session_closed: Option<String>,
    #[serde(default)]
    hook_session_started: Option<String>,
    #[serde(default)]
    inherit_env: Vec<String>,
    tasks: Vec<Task>,
    #[serde(default)]
    focus: Option<String>,
}

#[derive(Debug, Deserialize, Clone)]
struct Task {
    id: String,
    #[serde(default)]
    pane: Option<String>,
    cmd: CmdSpec,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(untagged)]
enum CmdSpec {
    One(String),
    Many(Vec<String>),
}

impl CmdSpec {
    fn lines(&self) -> Vec<&str> {
        match self {
            CmdSpec::One(s) => vec![s.as_str()],
            CmdSpec::Many(items) => items.iter().map(|s| s.as_str()).collect(),
        }
    }
}

#[derive(Debug, Clone)]
enum PaneSpec {
    Root,
    RightOf(String),
    DownOf(String),
}

struct RunOptions {
    session: Option<String>,
    attach: bool,
    attach_or_create: bool,
    inherit_all_env: bool,
}

impl RunOptions {
    fn new(
        session: Option<String>,
        attach: bool,
        attach_or_create: bool,
        inherit_all_env: bool,
    ) -> Self {
        Self {
            session,
            attach,
            attach_or_create,
            inherit_all_env,
        }
    }
}

const INHERIT_ALL_ENV_EXCLUDE: &[&str] = &[
    "_",
    "BASHOPTS",
    "HOME",
    "LOGNAME",
    "NIX_BUILD_TOP",
    "NIX_ENFORCE_PURITY",
    "NIX_LOG_FD",
    "NIX_REMOTE",
    "OLDPWD",
    "PPID",
    "PWD",
    "SHELL",
    "SHELLOPTS",
    "SHLVL",
    "SSL_CERT_FILE",
    "TEMP",
    "TEMPDIR",
    "TERM",
    "TMP",
    "TMPDIR",
    "TMUX",
    "TMUX_PANE",
    "TZ",
    "UID",
    "USER",
];

const INHERIT_ALL_ENV_EXCLUDE_PREFIXES: &[&str] = &["DIRENV_"];

fn is_inheritable_env_name(name: &str) -> bool {
    validate_env_var_name(name).is_ok()
        && !INHERIT_ALL_ENV_EXCLUDE.contains(&name)
        && !INHERIT_ALL_ENV_EXCLUDE_PREFIXES
            .iter()
            .any(|prefix| name.starts_with(prefix))
}

fn inherit_env_names(cfg: &Config, opts: &RunOptions) -> Vec<String> {
    let mut names = cfg.inherit_env.clone();
    if opts.inherit_all_env {
        let mut extra: BTreeSet<String> = std::env::vars_os()
            .filter_map(|(name, _)| name.into_string().ok())
            .filter(|name| is_inheritable_env_name(name))
            .collect();
        for name in &cfg.inherit_env {
            extra.remove(name);
        }
        names.extend(extra);
    }
    names
}

fn load_config_with_mode(path: &Path, strict: bool) -> Result<Config> {
    let ext = path
        .extension()
        .and_then(|s| s.to_str())
        .map(|s| s.to_ascii_lowercase());
    if !matches!(ext.as_deref(), Some("yaml") | Some("yml")) {
        return Err(Failure::Usage(format!(
            "unsupported config extension for --file: {} (expected .yaml or .yml)",
            path.display()
        )));
    }
    let body = fs::read_to_string(path).map_err(|error| {
        Failure::Target(format!("failed to read config {}: {error}", path.display()))
    })?;
    let cfg: Config = serde_norway::from_str(&body).map_err(|error| {
        Failure::Target(format!("failed to parse YAML {}: {error}", path.display()))
    })?;
    let validation = (|| {
        if strict {
            reject_unknown_keys(&body)?;
        }
        validate_config(&cfg)
    })();
    validation.map_err(|error| {
        Failure::Target(format!("invalid config {}: {error:#}", path.display()))
    })?;
    Ok(cfg)
}

fn reject_unknown_keys(body: &str) -> anyhow::Result<()> {
    fn check_mapping(
        value: &serde_norway::Value,
        known: &[&str],
        location: &str,
    ) -> anyhow::Result<()> {
        if let Some(mapping) = value.as_mapping() {
            for key in mapping.keys() {
                match key.as_str() {
                    Some(key) if known.contains(&key) => {}
                    Some(key) => bail!("{location}: unknown key {key:?}"),
                    None => bail!("{location}: expected a string key"),
                }
            }
        }
        Ok(())
    }

    let root: serde_norway::Value = serde_norway::from_str(body)?;
    check_mapping(
        &root,
        &[
            "session",
            "hook_session_closed",
            "hook_session_started",
            "inherit_env",
            "tasks",
            "focus",
        ],
        "config",
    )?;
    if let Some(tasks) = root.get("tasks").and_then(serde_norway::Value::as_sequence) {
        for (index, task) in tasks.iter().enumerate() {
            check_mapping(
                task,
                &["id", "pane", "cmd"],
                &format!("tasks[{}]", index + 1),
            )?;
        }
    }
    Ok(())
}

fn validate_config(cfg: &Config) -> anyhow::Result<()> {
    if cfg.tasks.is_empty() {
        bail!("tasks must not be empty");
    }

    if let Some(template) = &cfg.session {
        Template::parse(template)?;
    }
    for name in &cfg.inherit_env {
        validate_env_var_name(name)?;
    }
    for (field, value) in [
        ("hook_session_started", cfg.hook_session_started.as_deref()),
        ("hook_session_closed", cfg.hook_session_closed.as_deref()),
    ] {
        if value.is_some_and(|value| value.contains('\0')) {
            bail!("{field} must not contain a NUL byte");
        }
    }

    let mut ids = HashMap::new();
    let mut pane_vars = HashMap::<String, String>::new();
    for (idx, t) in cfg.tasks.iter().enumerate() {
        if t.id.trim().is_empty() || t.id.chars().any(char::is_control) {
            bail!(
                "tasks[{}].id must be nonblank and contain no control characters",
                idx + 1
            );
        }
        if t.cmd.lines().iter().any(|line| line.contains('\0')) {
            bail!("task {:?}: cmd must not contain a NUL byte", t.id);
        }
        if ids.insert(t.id.clone(), idx).is_some() {
            bail!("duplicate task id: {}", t.id);
        }
        let pane_var = format!("PANE_{}", sanitize_var(&t.id));
        if let Some(prev_id) = pane_vars.insert(pane_var.clone(), t.id.clone()) {
            bail!(
                "task ids {} and {} map to the same pane variable {}",
                prev_id,
                t.id,
                pane_var
            );
        }
    }

    let mut root_count = 0;
    for t in &cfg.tasks {
        match effective_pane_spec(cfg, t).with_context(|| format!("task {:?}: pane", t.id))? {
            PaneSpec::Root => root_count += 1,
            PaneSpec::RightOf(ref base) | PaneSpec::DownOf(ref base) => {
                if !ids.contains_key(base) {
                    bail!("task {} references unknown pane base {}", t.id, base);
                }
            }
        }
    }

    if root_count != 1 {
        bail!("exactly one task must use pane = \"root\" (found {root_count})");
    }

    if let Some(focus) = &cfg.focus {
        if !ids.contains_key(focus) {
            bail!("focus references unknown task {}", focus);
        }
    }

    let _ = topo_sort(cfg)?;
    Ok(())
}

fn effective_pane_spec(cfg: &Config, task: &Task) -> anyhow::Result<PaneSpec> {
    if let Some(pane) = &task.pane {
        return parse_pane_spec(pane);
    }

    let idx = cfg
        .tasks
        .iter()
        .position(|t| t.id == task.id)
        .ok_or_else(|| anyhow!("unknown task {}", task.id))?;
    if idx == 0 {
        return Ok(PaneSpec::Root);
    }

    Ok(PaneSpec::DownOf(cfg.tasks[idx - 1].id.clone()))
}

fn effective_pane_string(cfg: &Config, task: &Task) -> anyhow::Result<String> {
    Ok(match effective_pane_spec(cfg, task)? {
        PaneSpec::Root => "root".to_string(),
        PaneSpec::RightOf(base) => format!("right_of:{base}"),
        PaneSpec::DownOf(base) => format!("down_of:{base}"),
    })
}

fn parse_pane_spec(s: &str) -> anyhow::Result<PaneSpec> {
    if s == "root" {
        return Ok(PaneSpec::Root);
    }
    if let Some(base) = s.strip_prefix("right_of:") {
        if base.is_empty() {
            bail!("pane spec right_of: requires task id");
        }
        return Ok(PaneSpec::RightOf(base.to_string()));
    }
    if let Some(base) = s.strip_prefix("down_of:") {
        if base.is_empty() {
            bail!("pane spec down_of: requires task id");
        }
        return Ok(PaneSpec::DownOf(base.to_string()));
    }
    bail!("invalid pane spec: {s} (expected root | right_of:<task> | down_of:<task>)")
}

fn topo_sort(cfg: &Config) -> anyhow::Result<Vec<Task>> {
    let mut id_to_idx = HashMap::new();
    for (i, t) in cfg.tasks.iter().enumerate() {
        id_to_idx.insert(t.id.clone(), i);
    }

    let n = cfg.tasks.len();
    let mut indeg = vec![0usize; n];
    let mut graph = vec![Vec::<usize>::new(); n];

    for (i, task) in cfg.tasks.iter().enumerate() {
        match effective_pane_spec(cfg, task)? {
            PaneSpec::Root => {}
            PaneSpec::RightOf(base) | PaneSpec::DownOf(base) => {
                let &d = id_to_idx
                    .get(&base)
                    .ok_or_else(|| anyhow!("unknown pane reference {base}"))?;
                graph[d].push(i);
                indeg[i] += 1;
            }
        }
    }

    let mut queue = BTreeSet::new();
    for (i, deg) in indeg.iter().enumerate() {
        if *deg == 0 {
            queue.insert(i);
        }
    }

    let mut out = Vec::with_capacity(n);
    while let Some(i) = queue.pop_first() {
        out.push(cfg.tasks[i].clone());
        for &next in &graph[i] {
            indeg[next] -= 1;
            if indeg[next] == 0 {
                queue.insert(next);
            }
        }
    }

    if out.len() != n {
        bail!("task graph contains a cycle in pane references");
    }

    Ok(out)
}

const SESSION_KEY_LINES: &[&str] = &[
    "if [[ $SESSION_NAME =~ [[:cntrl:]] ]]; then",
    "  echo 'devo: the session name must not contain control characters' >&2",
    "  exit 1",
    "fi",
    "DEVO_SESSION_KEY=\"$(printf '%s' \"$SESSION_NAME\" | od -A n -t x1 -v | tr -d '[:space:]')\"",
    "if [ -z \"$DEVO_SESSION_KEY\" ]; then",
    "  echo \"devo: the session name is empty\" >&2",
    "  exit 1",
    "fi",
];

/// A session directory name is the session key; it has to fit in one path
/// component (255 bytes), so the session name is at most 127 bytes.
const SESSION_KEY_LENGTH_LINES: &[&str] = &[
    "if [ \"${#DEVO_SESSION_KEY}\" -gt 255 ]; then",
    "  echo \"devo: the session name is longer than 127 bytes, the limit for its directory name: $SESSION_NAME\" >&2",
    "  exit 1",
    "fi",
];

/// The session directory lives in a parent directory that the script
/// verifies before it removes or writes anything and before `new-session`:
/// a real directory (not a symbolic link) owned by the current user, mode 700.
const SESSION_DIR_CHECK_LINES: &[&str] = &[
    "if [ -n \"${XDG_RUNTIME_DIR:-}\" ]; then",
    "  DEVO_RUNTIME_DIR=\"$XDG_RUNTIME_DIR/devo\"",
    "else",
    "  DEVO_RUNTIME_DIR=\"${TMPDIR:-/tmp}/devo-$(id -u)\"",
    "fi",
    "if [ ! -e \"$DEVO_RUNTIME_DIR\" ] && [ ! -L \"$DEVO_RUNTIME_DIR\" ]; then",
    "  mkdir -p -m 700 \"$DEVO_RUNTIME_DIR\"",
    "fi",
    "if [ -L \"$DEVO_RUNTIME_DIR\" ] || [ ! -d \"$DEVO_RUNTIME_DIR\" ] || [ ! -O \"$DEVO_RUNTIME_DIR\" ]; then",
    "  echo \"devo: refusing to use $DEVO_RUNTIME_DIR: not a directory owned by the current user, or a symbolic link\" >&2",
    "  exit 1",
    "fi",
    "chmod 700 \"$DEVO_RUNTIME_DIR\"",
    "DEVO_SESSION_DIR=\"$DEVO_RUNTIME_DIR/$DEVO_SESSION_KEY\"",
    "if [ -L \"$DEVO_SESSION_DIR\" ] || { [ -e \"$DEVO_SESSION_DIR\" ] && [ ! -O \"$DEVO_SESSION_DIR\" ]; }; then",
    "  echo \"devo: refusing to use $DEVO_SESSION_DIR: a symbolic link, or not owned by the current user\" >&2",
    "  exit 1",
    "fi",
];

/// The cleanup script starts with its session's id, directory and name,
/// quoted for bash.
const CLEANUP_SCRIPT_HEAD_LINES: &[&str] = &[
    "DEVO_SESSION_CLEANUP_SCRIPT=\"$DEVO_SESSION_DIR/cleanup.sh\"",
    "{",
    "  printf '#!/usr/bin/env bash\\n'",
    "  printf 'devo_session_id=%q\\n' \"$DEVO_SESSION_ID\"",
    "  printf 'devo_session_dir=%q\\n' \"$DEVO_SESSION_DIR\"",
    "  printf 'devo_session_name=%q\\n' \"$SESSION_NAME\"",
    "  printf 'devo_hook_index=%q\\n' \"$DEVO_HOOK_INDEX\"",
    "} > \"$DEVO_SESSION_CLEANUP_SCRIPT\"",
];

/// The cleanup script acts only for the session id it gets as its first
/// argument. Its EXIT trap unregisters the hook and removes the session
/// directory whatever the exit status of `hook_session_closed`, which runs
/// in a subshell after it.
const CLEANUP_SCRIPT_BODY_LINES: &[&str] = &[
    "if [ \"${1-}\" != \"$devo_session_id\" ]; then",
    "  exit 0",
    "fi",
    "trap 'tmux set-hook -gu \"session-closed[$devo_hook_index]\" || true; rm -rf -- \"$devo_session_dir\"' EXIT",
    "export SESSION_NAME=\"$devo_session_name\"",
    "(",
    "set -euo pipefail -o posix",
];

/// The hook runs `run-shell '<cleanup script>' '#{hook_session}'`. The script
/// path is quoted for the shell, its `#` doubled for the tmux format, and the
/// whole command quoted again for the tmux command parser.
const CLEANUP_HOOK_LINES: &[&str] = &[
    r#"DEVO_HOOK_COMMAND="'$(printf '%s' "$DEVO_SESSION_CLEANUP_SCRIPT" | sed -e "s/'/'\\\\''/g" -e 's/#/##/g')' '#{hook_session}'""#,
    r#"DEVO_HOOK_COMMAND="run-shell '$(printf '%s' "$DEVO_HOOK_COMMAND" | sed "s/'/'\\\\''/g")'""#,
    r#"tmux set-hook -g "session-closed[$DEVO_HOOK_INDEX]" "$DEVO_HOOK_COMMAND""#,
    KILL_SESSION_TRAP,
];

/// Removes the new session when the script fails. Once the cleanup hook is
/// registered, closing the session also removes its directory.
const KILL_SESSION_TRAP: &str = "trap 'tmux kill-session -t \"$DEVO_SESSION_ID\" || true' EXIT";

/// Removes the new session and its directory while no cleanup hook is registered.
const REMOVE_SESSION_TRAP: &str =
    "trap 'rm -rf -- \"$DEVO_SESSION_DIR\"; tmux kill-session -t \"$DEVO_SESSION_ID\" || true' EXIT";

fn push_lines(lines: &mut Vec<String>, block: &[&str]) {
    lines.extend(block.iter().map(|line| (*line).to_owned()));
}

fn generate_script(cfg: &Config, opts: &RunOptions) -> anyhow::Result<String> {
    let tasks = topo_sort(cfg)?;

    let mut id_to_var = HashMap::<String, String>::new();
    for t in &cfg.tasks {
        id_to_var.insert(t.id.clone(), format!("PANE_{}", sanitize_var(&t.id)));
    }

    let mut lines = Vec::<String>::new();
    lines.push("#!/usr/bin/env bash".to_string());
    lines.push("set -euxo pipefail -o posix".to_string());
    lines.push(format!(
        "SESSION_NAME={}",
        session_shell_value(cfg, opts.session.as_deref())?
    ));
    let inherit_env_names = inherit_env_names(cfg, opts);
    let use_inherit_env = !inherit_env_names.is_empty();
    let needs_session_dir = use_inherit_env || cfg.hook_session_closed.is_some();

    push_lines(&mut lines, SESSION_KEY_LINES);
    lines.push(format!(
        "DEVO_TMUX_SESSIONS=\"$(tmux -u list-sessions -F '{SESSION_LIST_FORMAT}' 2>/dev/null || true)\""
    ));
    lines.push(
        r#"DEVO_EXISTING_SESSION_ID="$(printf '%s\n' "$DEVO_TMUX_SESSIONS" | DEVO_SESSION_NAME="$SESSION_NAME" awk -F '\t' -v key="$DEVO_SESSION_KEY" '$2 "" == key "" { id = $1; exit } $2 == "" && $3 "" == ENVIRON["DEVO_SESSION_NAME"] "" && named == "" { named = $1 } END { if (id != "") print id; else if (named != "") print named }')""#.to_owned(),
    );
    lines.push("if [ -n \"$DEVO_EXISTING_SESSION_ID\" ]; then".to_string());
    if opts.attach_or_create {
        lines.push("  exec tmux attach-session -t \"$DEVO_EXISTING_SESSION_ID\"".to_string());
    } else {
        lines.push("  echo \"devo: tmux session already exists: $SESSION_NAME\" >&2".to_string());
        lines.push("  exit 1".to_string());
    }
    lines.push("fi".to_string());

    if needs_session_dir {
        push_lines(&mut lines, SESSION_KEY_LENGTH_LINES);
        push_lines(&mut lines, SESSION_DIR_CHECK_LINES);
    }

    push_lines(
        &mut lines,
        &[
            "# tmux normalizes dots and colons in session names to underscores.",
            "# Use a tmux-assigned name when that display name is already in use.",
            "# new-session expands its name as a format, so each # is doubled.",
            r#"DEVO_TMUX_NAME="$(printf '%s' "$SESSION_NAME" | tr '.:' '__')""#,
            r#"if printf '%s\n' "$DEVO_TMUX_SESSIONS" | DEVO_TMUX_NAME="$DEVO_TMUX_NAME" awk -F '\t' '$3 "" == ENVIRON["DEVO_TMUX_NAME"] "" { found = 1 } END { exit !found }'; then"#,
            r#"  DEVO_SESSION_ID="$(tmux new-session -d -P -F '#{session_id}')""#,
            "else",
            r#"  DEVO_SESSION_ID="$(tmux new-session -d -s "${SESSION_NAME//\#/##}" -P -F '#{session_id}')""#,
            "fi",
        ],
    );
    lines.push("# Until the panes are ready, a failure removes the new session.".to_string());
    lines.push(KILL_SESSION_TRAP.to_string());
    lines.push(
        "tmux set-option -t \"$DEVO_SESSION_ID\" @devo_session_key \"$DEVO_SESSION_KEY\""
            .to_string(),
    );

    if needs_session_dir {
        lines.push("rm -rf -- \"$DEVO_SESSION_DIR\"".to_string());
        lines.push("mkdir -m 700 \"$DEVO_SESSION_DIR\"".to_string());
        lines.push(REMOVE_SESSION_TRAP.to_string());
    }

    if use_inherit_env {
        lines.push("{".to_string());
        lines.push("  set +x".to_string());
        lines.push("  DEVO_ENV_SNAPSHOT=\"$DEVO_SESSION_DIR/env.sh\"".to_string());
        lines.push("  : > \"$DEVO_ENV_SNAPSHOT\"".to_string());
        lines.push("  chmod 600 \"$DEVO_ENV_SNAPSHOT\"".to_string());
        for name in &inherit_env_names {
            lines.push(format!(
                "  printf 'export %s=%q\\n' '{}' \"${{{}-}}\" >> \"$DEVO_ENV_SNAPSHOT\"",
                name, name
            ));
        }
        lines.push("  printf -v DEVO_ENV_SOURCE 'source %q' \"$DEVO_ENV_SNAPSHOT\"".to_string());
        lines.push("  set -x".to_string());
        lines.push("} 2>/dev/null".to_string());
    }

    if needs_session_dir {
        lines.push(
            "# tmux set-hook -t <session> session-closed may not fire due to tmux issue #4267"
                .to_string(),
        );
        lines.push("# https://github.com/tmux/tmux/issues/4267".to_string());
        lines.push(
            "# Workaround: use a global session-closed hook and filter by #{hook_session}."
                .to_string(),
        );
        lines.push(
            "DEVO_HOOK_INDEX=$(( $(printf '%s' \"$SESSION_NAME\" | cksum | cut -d' ' -f1) % 2147483647 ))".to_string(),
        );
        push_lines(&mut lines, CLEANUP_SCRIPT_HEAD_LINES);
        let hook = cfg
            .hook_session_closed
            .as_deref()
            .map(normalize_session_closed_hook);
        let mut delimiter = "__DEVO_HOOK__".to_string();
        while hook
            .as_deref()
            .is_some_and(|hook| hook.lines().any(|line| line == delimiter))
        {
            delimiter.push('_');
        }
        lines.push(format!(
            "cat >> \"$DEVO_SESSION_CLEANUP_SCRIPT\" <<'{delimiter}'"
        ));
        push_lines(&mut lines, CLEANUP_SCRIPT_BODY_LINES);
        if let Some(hook) = hook {
            lines.push(hook);
        }
        lines.push(")".to_string());
        lines.push(delimiter);
        lines.push("chmod +x \"$DEVO_SESSION_CLEANUP_SCRIPT\"".to_string());
        push_lines(&mut lines, CLEANUP_HOOK_LINES);
    }

    lines.push(
        "ROOT_PANE=\"$(tmux list-panes -t \"$DEVO_SESSION_ID\" -F '#{pane_id}' | head -n1)\""
            .to_string(),
    );

    for task in tasks {
        let this_var = id_to_var
            .get(&task.id)
            .ok_or_else(|| anyhow!("missing task var for {}", task.id))?
            .clone();

        match effective_pane_spec(cfg, &task)? {
            PaneSpec::Root => {
                lines.push(format!("{}=\"$ROOT_PANE\"", this_var));
            }
            PaneSpec::RightOf(base) => {
                let base_var = id_to_var
                    .get(&base)
                    .ok_or_else(|| anyhow!("missing base task var for {}", base))?;
                lines.push(format!(
                    "{}=\"$(tmux split-window -t \"${{{}}}\" -h -P -F '#{{pane_id}}')\"",
                    this_var, base_var
                ));
            }
            PaneSpec::DownOf(base) => {
                let base_var = id_to_var
                    .get(&base)
                    .ok_or_else(|| anyhow!("missing base task var for {}", base))?;
                lines.push(format!(
                    "{}=\"$(tmux split-window -t \"${{{}}}\" -v -P -F '#{{pane_id}}')\"",
                    this_var, base_var
                ));
            }
        }

        lines.push(format!(
            "tmux set-option -p -t \"${{{}}}\" @devo_task_id {}",
            this_var,
            sh_single_quote(&task.id)
        ));
        // `select-pane -T` expands its title as a format; reading the option
        // back keeps a `#` in the task id literal.
        lines.push(format!(
            "tmux select-pane -t \"${{{}}}\" -T '#{{@devo_task_id}}'",
            this_var
        ));

        if use_inherit_env {
            lines.push(format!(
                "tmux send-keys -t \"${{{}}}\" -l -- \"$DEVO_ENV_SOURCE\"\ntmux send-keys -t \"${{{}}}\" Enter",
                this_var, this_var
            ));
        }

        for line in task.cmd.lines() {
            if line.trim().is_empty() {
                continue;
            }
            lines.push(format!(
                "tmux send-keys -t \"${{{}}}\" -l -- {}\ntmux send-keys -t \"${{{}}}\" Enter",
                this_var,
                sh_single_quote(line),
                this_var
            ));
        }
    }

    if let Some(focus) = &cfg.focus {
        let var = id_to_var
            .get(focus)
            .ok_or_else(|| anyhow!("focus references unknown task {focus}"))?;
        lines.push(format!("tmux select-pane -t \"${{{}}}\"", var));
    }

    lines.push("trap - EXIT".to_string());

    if let Some(hook) = &cfg.hook_session_started {
        lines.push(
            "# hook_session_started runs once after panes and task commands are started."
                .to_string(),
        );
        lines.push("export SESSION_NAME".to_string());
        lines.push(hook.trim_end().to_string());
    }

    if opts.attach || opts.attach_or_create {
        lines.push("tmux attach-session -t \"$DEVO_SESSION_ID\"".to_string());
    }

    lines.push(String::new());
    Ok(lines.join("\n"))
}

fn session_status(cfg: &Config, session: Option<String>) -> Result<DescribeSessionOutput> {
    let session_name = resolve_session_name(cfg, session).map_err(Failure::target)?;
    let tasks = cfg
        .tasks
        .iter()
        .map(|task| TaskStatus {
            task_id: task.id.clone(),
            pane: effective_pane_string(cfg, task).unwrap_or_else(|_| "<invalid>".to_string()),
        })
        .collect();

    let Some(session_id) = find_tmux_session(&session_name)? else {
        return Ok(DescribeSessionOutput {
            session_name,
            exists: false,
            tasks,
            panes: Vec::new(),
        });
    };

    let output = Process::new("tmux")
        .args(["-u", "list-panes", "-s", "-t"])
        .arg(&session_id)
        .arg("-F")
        .arg("#{pane_id}\t#{pane_index}\t#{@devo_task_id}\t#{pane_title}\t#{pane_active}\t#{pane_current_command}\t#{pane_current_path}")
        .output()
        .map_err(|error| Failure::Other(format!("failed to run tmux list-panes: {error}")))?;
    if !output.status.success() {
        return Err(Failure::Target(format!(
            "tmux list-panes failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }

    let panes = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(|line| {
            let mut fields = line.splitn(7, '\t');
            PaneStatus {
                pane_id: fields.next().unwrap_or_default().to_string(),
                pane_index: fields.next().unwrap_or_default().to_string(),
                task_id: fields.next().unwrap_or_default().to_string(),
                title: fields.next().unwrap_or_default().to_string(),
                active: fields.next().unwrap_or_default() == "1",
                current_command: fields.next().unwrap_or_default().to_string(),
                current_path: fields.next().unwrap_or_default().to_string(),
            }
        })
        .collect();

    Ok(DescribeSessionOutput {
        session_name,
        exists: true,
        tasks,
        panes,
    })
}

/// tmux format that `find_tmux_session` and the generated script read to find a session.
const SESSION_LIST_FORMAT: &str = "#{session_id}\t#{@devo_session_key}\t#{session_name}";

/// The session key: lowercase hex of the session name's bytes. It names the
/// session directory and is stored in the session option `@devo_session_key`.
fn session_key(session_name: &str) -> String {
    session_name
        .bytes()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// Returns the id of the session whose `@devo_session_key` is the key of
/// `session_name`, or else the id of the session named exactly `session_name`.
/// Without `-u`, tmux replaces tabs and non-ASCII characters in its output with
/// underscores when the locale is not UTF-8.
fn find_tmux_session(session_name: &str) -> Result<Option<String>> {
    let output = Process::new("tmux")
        .args(["-u", "list-sessions"])
        .arg("-F")
        .arg(SESSION_LIST_FORMAT)
        .stderr(Stdio::null())
        .output()
        .map_err(|error| Failure::Other(format!("failed to run tmux list-sessions: {error}")))?;
    if !output.status.success() {
        return Ok(None);
    }
    Ok(match_tmux_session(
        &String::from_utf8_lossy(&output.stdout),
        session_name,
    ))
}

fn match_tmux_session(list: &str, session_name: &str) -> Option<String> {
    let key = session_key(session_name);
    let sessions: Vec<(&str, &str, &str)> = list
        .lines()
        .filter_map(|line| {
            let mut fields = line.splitn(3, '\t');
            Some((fields.next()?, fields.next()?, fields.next()?))
        })
        .collect();
    sessions
        .iter()
        .find(|(_, session_key, _)| *session_key == key)
        .or_else(|| {
            sessions
                .iter()
                .find(|(_, key, name)| key.is_empty() && *name == session_name)
        })
        .map(|(id, _, _)| (*id).to_owned())
}

fn resolve_session_name(cfg: &Config, override_session: Option<String>) -> anyhow::Result<String> {
    let session = match (override_session, cfg.session.as_deref()) {
        (Some(session), _) => session,
        (None, Some(template)) => expand_env_vars(template)?,
        (None, None) => std::env::var("SESSION_NAME")
            .context("session is not set and SESSION_NAME is not available")?,
    };
    if session.is_empty() {
        bail!("resolved session name is empty");
    }
    if session.chars().any(char::is_control) {
        bail!("resolved session name must not contain control characters");
    }
    Ok(session)
}

fn session_shell_value(cfg: &Config, override_session: Option<&str>) -> anyhow::Result<String> {
    Ok(match (override_session, cfg.session.as_deref()) {
        (Some(session), _) => sh_single_quote(session),
        (None, Some(template)) => Template::parse(template)?.shell_word(),
        (None, None) => {
            "\"${SESSION_NAME:?session is not set and SESSION_NAME is not available}\"".to_string()
        }
    })
}

fn expand_env_vars(input: &str) -> anyhow::Result<String> {
    Ok(Template::parse(input)?.resolve(&|name| std::env::var(name).unwrap_or_default()))
}

fn sh_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\"'\"'"))
}

fn normalize_session_closed_hook(hook: &str) -> String {
    let trimmed = hook.trim();
    let Some(rest) = trimmed
        .strip_prefix("run-shell")
        .filter(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace))
    else {
        return trimmed.to_string();
    };

    let rest = rest.trim();
    if rest.len() >= 2 {
        let first = rest.as_bytes()[0] as char;
        let last = rest.as_bytes()[rest.len() - 1] as char;
        if (first == '\'' && last == '\'') || (first == '"' && last == '"') {
            return rest[1..rest.len() - 1].to_string();
        }
    }
    rest.to_string()
}

fn sanitize_var(id: &str) -> String {
    let mut out = String::new();
    for ch in id.chars() {
        if ch.is_ascii_alphanumeric() {
            out.push(ch.to_ascii_uppercase());
        } else {
            out.push('_');
        }
    }
    if out.is_empty() || out.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        out.insert(0, '_');
    }
    out
}

fn validate_env_var_name(name: &str) -> anyhow::Result<()> {
    if name.is_empty() {
        bail!("inherit_env contains empty variable name");
    }
    let first = name
        .chars()
        .next()
        .ok_or_else(|| anyhow!("inherit_env contains empty variable name"))?;
    if !(first.is_ascii_alphabetic() || first == '_') {
        bail!("invalid env variable name in inherit_env: {name}");
    }
    if !name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
        bail!("invalid env variable name in inherit_env: {name}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parser_definition_is_consistent() {
        cli().debug_assert();
    }

    #[test]
    fn trailing_help_becomes_a_help_flag() {
        let args = |values: &[&str]| values.iter().map(OsString::from).collect::<Vec<_>>();
        assert_eq!(
            normalize_help(args(&["devo", "session", "start-session", "help"])),
            args(&["devo", "session", "start-session", "--help"])
        );
        assert_eq!(
            normalize_help(args(&[
                "devo",
                "session",
                "stop-session",
                "--session-name",
                "help"
            ])),
            args(&["devo", "session", "stop-session", "--session-name", "help"])
        );
    }

    #[test]
    fn command_line_parameters_use_pascal_case_keys_and_defaults() {
        let matches = cli()
            .try_get_matches_from([
                "devo",
                "session",
                "start-session",
                "--session-name",
                "from-flag",
                "--attach",
                "--no-attach",
                "--inherit-all-env",
            ])
            .expect("matches");
        let (_, group) = matches.subcommand().expect("group");
        let (name, leaf) = group.subcommand().expect("operation");
        let operation = OPERATIONS
            .iter()
            .find(|operation| operation.name == name)
            .expect("operation");
        let params = operation.params(leaf).expect("params");
        assert_eq!(params.optional_text("session-name"), Some("from-flag"));
        assert_eq!(params.optional_text("file"), Some("devo.yaml"));
        assert!(!params.flag("attach"));
        assert!(params.flag("inherit-all-env"));
    }

    #[test]
    fn describe_session_output_keys_are_pascal_case() {
        let output = to_value(&DescribeSessionOutput {
            session_name: "devo".to_owned(),
            exists: true,
            tasks: vec![TaskStatus {
                task_id: "web".to_owned(),
                pane: "%1".to_owned(),
            }],
            panes: vec![PaneStatus {
                pane_id: "%1".to_owned(),
                pane_index: "0".to_owned(),
                task_id: "web".to_owned(),
                title: "web".to_owned(),
                active: true,
                current_command: "bash".to_owned(),
                current_path: "/tmp".to_owned(),
            }],
        })
        .expect("output");
        assert_eq!(
            output,
            serde_json::json!({
                "SessionName": "devo",
                "Exists": true,
                "Tasks": [{"TaskId": "web", "Pane": "%1"}],
                "Panes": [{
                    "PaneId": "%1",
                    "PaneIndex": "0",
                    "TaskId": "web",
                    "Title": "web",
                    "Active": true,
                    "CurrentCommand": "bash",
                    "CurrentPath": "/tmp"
                }]
            })
        );
    }

    #[test]
    fn result_output_tolerates_only_a_closed_pipe() {
        struct Failing(std::io::ErrorKind);
        impl Write for Failing {
            fn write(&mut self, _: &[u8]) -> std::io::Result<usize> {
                Err(self.0.into())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        use std::io::ErrorKind::{BrokenPipe, StorageFull};
        assert!(print_result(&mut Failing(BrokenPipe), "x").is_ok());
        assert_eq!(
            print_result(&mut Failing(StorageFull), "x")
                .unwrap_err()
                .kind(),
            StorageFull
        );
        let mut out = Vec::new();
        print_result(&mut out, "x").unwrap();
        assert_eq!(out, b"x\n");
    }

    #[test]
    fn file_values_drop_one_final_line_break() {
        let path = std::env::temp_dir().join(format!("devo-test-value-{}", std::process::id()));
        for (content, expected) in [
            ("name", "name"),
            ("name\n", "name"),
            ("name\r\n", "name"),
            ("name\n\n", "name\n"),
        ] {
            fs::write(&path, content).unwrap();
            assert_eq!(
                read_value(&format!("file://{}", path.display())).unwrap(),
                expected
            );
        }
        fs::remove_file(&path).unwrap();
        assert!(read_value(&format!("file://{}", path.display())).is_err());
    }

    #[test]
    fn hook_session_started_keeps_blank_lines() {
        let hook = "cat <<'EOF'\na\n\nb\nEOF";
        let mut cfg = single_task_config(Vec::new());
        cfg.hook_session_started = Some(format!("{hook}\n"));
        let script = generate_script(&cfg, &run_opts()).expect("script");
        assert!(script.contains(&format!("export SESSION_NAME\n{hook}\n")));
    }

    #[test]
    fn config_errors_are_classified_by_side() {
        assert_eq!(
            load_config_with_mode(Path::new("devo.toml"), false)
                .unwrap_err()
                .code(),
            252
        );
        assert_eq!(
            load_config_with_mode(Path::new("/nonexistent/devo.yaml"), false)
                .unwrap_err()
                .code(),
            254
        );
    }

    fn run_opts() -> RunOptions {
        RunOptions::new(None, false, false, false)
    }

    fn inherit_all_env_opts() -> RunOptions {
        RunOptions::new(None, false, false, true)
    }

    fn single_task_config(inherit_env: Vec<String>) -> Config {
        Config {
            session: Some("test".to_string()),
            hook_session_closed: None,
            hook_session_started: None,
            inherit_env,
            tasks: vec![Task {
                id: "app".to_string(),
                pane: Some("root".to_string()),
                cmd: CmdSpec::One("make dev".to_string()),
            }],
            focus: None,
        }
    }

    #[test]
    fn inherit_all_env_snapshots_launcher_environment_except_shell_specific_names() {
        with_env("DEVO_TEST_INHERIT_ALL", Some("1"), || {
            let cfg = single_task_config(vec!["APP_ROOT".to_string()]);

            let script = generate_script(&cfg, &inherit_all_env_opts()).expect("script");

            assert!(script.contains(
                "printf 'export %s=%q\\n' 'APP_ROOT' \"${APP_ROOT-}\" >> \"$DEVO_ENV_SNAPSHOT\""
            ));
            assert!(script.contains(
                "printf 'export %s=%q\\n' 'DEVO_TEST_INHERIT_ALL' \"${DEVO_TEST_INHERIT_ALL-}\" >> \"$DEVO_ENV_SNAPSHOT\""
            ));
            assert!(script.contains(
                "printf 'export %s=%q\\n' 'PATH' \"${PATH-}\" >> \"$DEVO_ENV_SNAPSHOT\""
            ));
            for name in INHERIT_ALL_ENV_EXCLUDE {
                assert!(!script.contains(&format!("printf 'export %s=%q\\n' '{name}' ")));
            }
            assert_eq!(
                script
                    .matches("printf 'export %s=%q\\n' 'APP_ROOT' ")
                    .count(),
                1
            );
            assert!(script.contains("tmux send-keys -t \"${PANE_APP}\" -l -- \"$DEVO_ENV_SOURCE\""));
        });
    }

    #[test]
    fn inherit_all_env_is_off_by_default() {
        with_env("DEVO_TEST_INHERIT_OFF", Some("1"), || {
            let cfg = single_task_config(Vec::new());

            let script = generate_script(&cfg, &run_opts()).expect("script");

            assert!(!script.contains("DEVO_TEST_INHERIT_OFF"));
            assert!(!script.contains("DEVO_ENV_SNAPSHOT"));
        });
    }

    #[test]
    fn inheritable_env_name_rejects_excluded_and_invalid_names() {
        assert!(is_inheritable_env_name("PATH"));
        assert!(is_inheritable_env_name("PKG_CONFIG_PATH"));
        assert!(!is_inheritable_env_name("TMUX_PANE"));
        assert!(!is_inheritable_env_name("TMPDIR"));
        assert!(!is_inheritable_env_name("DIRENV_DIFF"));
        assert!(!is_inheritable_env_name("BASH_FUNC_foo%%"));
    }

    #[test]
    fn task_commands_are_quoted_without_outer_shell_expansion() {
        let cfg = Config {
            session: Some("test".to_string()),
            hook_session_closed: None,
            hook_session_started: None,
            inherit_env: Vec::new(),
            tasks: vec![Task {
                id: "app".to_string(),
                pane: Some("root".to_string()),
                cmd: CmdSpec::One(
                    "psql \"${DATABASE_URL%%\\?*}\" -c 'select 1' && echo $(id -u)".to_string(),
                ),
            }],
            focus: None,
        };

        let script = generate_script(&cfg, &run_opts()).expect("script");

        assert!(script.contains(
            "tmux send-keys -t \"${PANE_APP}\" -l -- 'psql \"${DATABASE_URL%%\\?*}\" -c '\"'\"'select 1'\"'\"' && echo $(id -u)'"
        ));
    }

    fn with_env<F: FnOnce()>(key: &str, value: Option<&str>, f: F) {
        let prev = std::env::var(key).ok();
        match value {
            Some(v) => unsafe { std::env::set_var(key, v) },
            None => unsafe { std::env::remove_var(key) },
        }
        f();
        match prev {
            Some(v) => unsafe { std::env::set_var(key, v) },
            None => unsafe { std::env::remove_var(key) },
        }
    }

    #[test]
    fn expand_env_vars_supports_plain_and_braced_names() {
        with_env("DEVO_TEST_SESSION_PLAIN", Some("hello"), || {
            assert_eq!(
                expand_env_vars("pre-$DEVO_TEST_SESSION_PLAIN-post").unwrap(),
                "pre-hello-post"
            );
            assert_eq!(
                expand_env_vars("pre-${DEVO_TEST_SESSION_PLAIN}-post").unwrap(),
                "pre-hello-post"
            );
        });
    }

    #[test]
    fn expand_env_vars_supports_default_form() {
        with_env("DEVO_TEST_SLUG_DEFAULT", None, || {
            assert_eq!(
                expand_env_vars("rust-${DEVO_TEST_SLUG_DEFAULT:-fallback}").unwrap(),
                "rust-fallback"
            );
        });
        with_env("DEVO_TEST_SLUG_DEFAULT", Some(""), || {
            assert_eq!(
                expand_env_vars("rust-${DEVO_TEST_SLUG_DEFAULT:-fallback}").unwrap(),
                "rust-fallback"
            );
        });
        with_env("DEVO_TEST_SLUG_DEFAULT", Some("worktree"), || {
            assert_eq!(
                expand_env_vars("rust-${DEVO_TEST_SLUG_DEFAULT:-fallback}").unwrap(),
                "rust-worktree"
            );
        });
    }

    #[test]
    fn expand_env_vars_supports_alternate_form() {
        with_env("DEVO_TEST_SLUG_ALT", None, || {
            assert_eq!(
                expand_env_vars("rust-sa${DEVO_TEST_SLUG_ALT:+-$DEVO_TEST_SLUG_ALT}").unwrap(),
                "rust-sa"
            );
        });
        with_env("DEVO_TEST_SLUG_ALT", Some(""), || {
            assert_eq!(
                expand_env_vars("rust-sa${DEVO_TEST_SLUG_ALT:+-suffix}").unwrap(),
                "rust-sa"
            );
        });
        with_env("DEVO_TEST_SLUG_ALT", Some("feature"), || {
            assert_eq!(
                expand_env_vars("rust-sa${DEVO_TEST_SLUG_ALT:+-suffix}").unwrap(),
                "rust-sa-suffix"
            );
        });
    }

    #[test]
    fn expand_env_vars_rejects_unsupported_operators() {
        assert!(expand_env_vars("${DEVO_TEST_BAD:?missing}").is_err());
        assert!(expand_env_vars("${DEVO_TEST_BAD:=value}").is_err());
    }

    #[test]
    fn expand_env_vars_expands_nested_variables_inside_default_and_alt() {
        with_env("DEVO_TEST_SLUG_NESTED", Some("nested"), || {
            with_env("DEVO_TEST_SLUG_EMPTY", None, || {
                assert_eq!(
                    expand_env_vars(
                        "rust-${DEVO_TEST_SLUG_EMPTY:-pre-$DEVO_TEST_SLUG_NESTED-post}"
                    )
                    .unwrap(),
                    "rust-pre-nested-post"
                );
                assert_eq!(
                    expand_env_vars("rust-${DEVO_TEST_SLUG_NESTED:+-$DEVO_TEST_SLUG_NESTED}")
                        .unwrap(),
                    "rust--nested"
                );
            });
        });
    }

    #[test]
    fn resolve_session_name_rejects_empty_result() {
        with_env("DEVO_TEST_EMPTY_SLUG", None, || {
            let cfg = Config {
                session: Some("${DEVO_TEST_EMPTY_SLUG}".to_string()),
                hook_session_closed: None,
                hook_session_started: None,
                inherit_env: Vec::new(),
                tasks: Vec::new(),
                focus: None,
            };
            assert!(resolve_session_name(&cfg, None).is_err());
        });
    }

    #[test]
    fn env_snapshot_source_still_expands_snapshot_path_in_outer_shell() {
        let cfg = Config {
            session: Some("test".to_string()),
            hook_session_closed: None,
            hook_session_started: None,
            inherit_env: vec!["APP_ROOT".to_string()],
            tasks: vec![Task {
                id: "app".to_string(),
                pane: Some("root".to_string()),
                cmd: CmdSpec::One("cd $APP_ROOT && make dev".to_string()),
            }],
            focus: None,
        };

        let script = generate_script(&cfg, &run_opts()).expect("script");

        assert!(script.contains("tmux send-keys -t \"${PANE_APP}\" -l -- \"$DEVO_ENV_SOURCE\""));
        assert!(
            script.contains("tmux send-keys -t \"${PANE_APP}\" -l -- 'cd $APP_ROOT && make dev'")
        );
    }

    #[test]
    fn hook_session_started_runs_in_outer_script_after_task_commands() {
        let cfg = Config {
            session: Some("test".to_string()),
            hook_session_closed: None,
            hook_session_started: Some("echo \"$SESSION_NAME\"\necho hook done".to_string()),
            inherit_env: Vec::new(),
            tasks: vec![Task {
                id: "app".to_string(),
                pane: Some("root".to_string()),
                cmd: CmdSpec::One("make dev".to_string()),
            }],
            focus: None,
        };

        let script = generate_script(&cfg, &run_opts()).expect("script");

        let task_command = script.find("tmux send-keys -t \"${PANE_APP}\" -l -- 'make dev'");
        let hook_export = script.find("export SESSION_NAME");
        let hook_command = script.find("echo \"$SESSION_NAME\"");
        assert!(task_command.is_some());
        assert!(hook_export.is_some());
        assert!(hook_command.is_some());
        assert!(task_command.unwrap() < hook_export.unwrap());
        assert!(hook_export.unwrap() < hook_command.unwrap());
        assert!(
            !script.contains("tmux send-keys -t \"${PANE_APP}\" -l -- 'echo \"$SESSION_NAME\"'")
        );
    }

    #[test]
    fn env_snapshot_block_disables_xtrace() {
        let cfg = single_task_config(vec!["DEVO_TEST_SECRET".to_string()]);
        let script = generate_script(&cfg, &run_opts()).expect("script");

        let block_start = script
            .find("{\n  set +x\n")
            .expect("snapshot block should open with set +x");
        let block_end = script[block_start..]
            .find("\n  set -x\n} 2>/dev/null")
            .map(|offset| block_start + offset)
            .expect("snapshot block should close with set -x and 2>/dev/null");
        let printf_pos = script
            .find("printf 'export %s=%q\\n' 'DEVO_TEST_SECRET' \"${DEVO_TEST_SECRET-}\" >> \"$DEVO_ENV_SNAPSHOT\"")
            .expect("snapshot printf line");
        let snapshot_init_pos = script
            .find(": > \"$DEVO_ENV_SNAPSHOT\"")
            .expect("snapshot file creation");
        assert!(block_start < snapshot_init_pos);
        assert!(snapshot_init_pos < printf_pos);
        assert!(printf_pos < block_end);
    }

    #[test]
    fn env_snapshot_values_are_not_traced() {
        use std::os::unix::fs::PermissionsExt;

        let unique = format!(
            "devo-test-trace-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        );
        let temp_dir = std::env::temp_dir().join(unique);
        let bin_dir = temp_dir.join("bin");
        let runtime_dir = temp_dir.join("runtime");
        fs::create_dir_all(&bin_dir).expect("create bin dir");
        fs::create_dir_all(&runtime_dir).expect("create runtime dir");

        let stub_tmux = bin_dir.join("tmux");
        fs::write(&stub_tmux, stub_tmux_script()).expect("write stub tmux");
        fs::set_permissions(&stub_tmux, fs::Permissions::from_mode(0o755))
            .expect("chmod stub tmux");

        let cfg = single_task_config(vec!["DEVO_TEST_SECRET".to_string()]);
        let script = generate_script(&cfg, &run_opts()).expect("script");
        let script_path = temp_dir.join("session.sh");
        fs::write(&script_path, &script).expect("write script");

        let sentinel = "devo-sentinel-marker-9f3a7c2e";
        let path_env = format!(
            "{}:{}",
            bin_dir.display(),
            std::env::var("PATH").unwrap_or_default()
        );
        let output = Process::new("bash")
            .args(["-eux", "-o", "pipefail", "-o", "posix"])
            .arg(&script_path)
            .env("PATH", path_env)
            .env("XDG_RUNTIME_DIR", &runtime_dir)
            .env("DEVO_TEST_SECRET", sentinel)
            .output()
            .expect("run generated script");

        let _ = fs::remove_dir_all(&temp_dir);

        assert!(
            output.status.success(),
            "script failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!stdout.contains(sentinel));
        assert!(!stderr.contains(sentinel));
    }

    #[test]
    fn session_dir_uses_runtime_dir_and_safety_checks() {
        let cfg = single_task_config(vec!["APP_ROOT".to_string()]);
        let script = generate_script(&cfg, &run_opts()).expect("script");

        assert!(script.contains("  DEVO_RUNTIME_DIR=\"$XDG_RUNTIME_DIR/devo\""));
        assert!(script.contains("  DEVO_RUNTIME_DIR=\"${TMPDIR:-/tmp}/devo-$(id -u)\""));
        assert!(script.contains("DEVO_SESSION_DIR=\"$DEVO_RUNTIME_DIR/$DEVO_SESSION_KEY\""));
        assert!(script.contains("[ -L \"$DEVO_RUNTIME_DIR\" ]"));
        assert!(script.contains("[ ! -O \"$DEVO_RUNTIME_DIR\" ]"));
        assert!(script.contains("[ -L \"$DEVO_SESSION_DIR\" ]"));
        assert!(script.contains("[ ! -O \"$DEVO_SESSION_DIR\" ]"));
        assert!(script.contains("mkdir -m 700 \"$DEVO_SESSION_DIR\""));
        assert!(!script.contains("mktemp"));
    }

    #[test]
    fn hook_index_is_computed_before_cleanup_heredoc() {
        let mut cfg = single_task_config(vec!["APP_ROOT".to_string()]);
        cfg.hook_session_closed = Some("echo closed".to_string());
        let script = generate_script(&cfg, &run_opts()).expect("script");

        let hook_index_pos = position(&script, "DEVO_HOOK_INDEX=");
        let heredoc_pos = position(
            &script,
            "cat >> \"$DEVO_SESSION_CLEANUP_SCRIPT\" <<'__DEVO_HOOK__'",
        );
        assert!(hook_index_pos < heredoc_pos);
    }

    fn cleanup_heredoc(script: &str) -> &str {
        let start = position(
            script,
            "cat >> \"$DEVO_SESSION_CLEANUP_SCRIPT\" <<'__DEVO_HOOK__'",
        );
        let end = start + position(&script[start..], "\n__DEVO_HOOK__");
        &script[start..end]
    }

    const CLEANUP_TRAP: &str = "trap 'tmux set-hook -gu \"session-closed[$devo_hook_index]\" || true; rm -rf -- \"$devo_session_dir\"' EXIT";

    #[test]
    fn cleanup_hook_is_registered_for_inherit_env_without_hook_session_closed() {
        let cfg = single_task_config(vec!["APP_ROOT".to_string()]);
        let script = generate_script(&cfg, &run_opts()).expect("script");

        assert!(script.contains(
            "tmux set-hook -g \"session-closed[$DEVO_HOOK_INDEX]\" \"$DEVO_HOOK_COMMAND\""
        ));
        assert!(cleanup_heredoc(&script).contains(CLEANUP_TRAP));
    }

    #[test]
    fn cleanup_removal_does_not_depend_on_the_user_hook_status() {
        let mut cfg = single_task_config(vec!["APP_ROOT".to_string()]);
        cfg.hook_session_closed = Some("echo user-cleanup".to_string());
        let script = generate_script(&cfg, &run_opts()).expect("script");
        let heredoc = cleanup_heredoc(&script);

        let filter_pos = position(heredoc, "if [ \"${1-}\" != \"$devo_session_id\" ]; then");
        let trap_pos = position(heredoc, CLEANUP_TRAP);
        let subshell_pos = position(heredoc, "\n(\nset -euo pipefail -o posix\n");
        let user_pos = position(heredoc, "echo user-cleanup");
        assert!(filter_pos < trap_pos);
        assert!(trap_pos < subshell_pos);
        assert!(subshell_pos < user_pos);
        assert!(heredoc[user_pos..].contains("\n)"));
        assert!(!heredoc[..subshell_pos].contains("set -e"));
    }

    #[test]
    fn cleanup_hook_command_passes_one_quoted_script_path_and_the_session_id() {
        let script = named_session_script("devo", None);
        assert!(script.contains(
            r#"DEVO_HOOK_COMMAND="'$(printf '%s' "$DEVO_SESSION_CLEANUP_SCRIPT" | sed -e "s/'/'\\\\''/g" -e 's/#/##/g')' '#{hook_session}'""#
        ));
        assert!(script.contains(
            r#"DEVO_HOOK_COMMAND="run-shell '$(printf '%s' "$DEVO_HOOK_COMMAND" | sed "s/'/'\\\\''/g")'""#
        ));
        assert!(!script.contains("#{hook_session_name}"));
    }

    /// Runs the start script with the stub, then the cleanup script it wrote,
    /// as the hook would, with `hook_session` as its argument.
    fn run_cleanup(
        stub: &StubRun,
        session: &str,
        hook_session_closed: Option<&str>,
        hook_session: &str,
    ) -> PathBuf {
        let output = stub.run(&named_session_script(session, hook_session_closed), |_| {});
        assert!(
            output.status.success(),
            "script failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let session_dir = stub.runtime_dir().join("devo").join(session_key(session));
        let cleanup = session_dir.join("cleanup.sh");
        assert!(cleanup.is_file());
        let path_env = format!(
            "{}:{}",
            stub.root.join("bin").display(),
            std::env::var("PATH").unwrap_or_default()
        );
        Process::new("bash")
            .arg(&cleanup)
            .arg(hook_session)
            .env("PATH", path_env)
            .env("DEVO_STUB_LOG", stub.root.join("tmux-calls.log"))
            .output()
            .expect("run cleanup script");
        session_dir
    }

    #[test]
    fn cleanup_script_removes_its_directory_and_hook_after_a_failing_user_hook() {
        for session in ["my app", "it's", "say \"hi\" $x \\ 日本"] {
            let stub = StubRun::new();
            let session_dir = run_cleanup(&stub, session, Some("false\necho not-reached"), "$0");
            assert!(!session_dir.exists(), "{session:?}: directory left behind");
            assert!(
                stub.tmux_calls().contains("set-hook -gu session-closed["),
                "{session:?}: hook not unregistered"
            );
        }
    }

    #[test]
    fn cleanup_script_ignores_other_sessions() {
        let stub = StubRun::new();
        let session_dir = run_cleanup(&stub, "devo", Some("echo closed"), "$1");
        assert!(session_dir.join("cleanup.sh").is_file());
        assert!(!stub.tmux_calls().contains("set-hook -gu"));
    }

    #[test]
    fn expand_env_vars_supports_nested_default_braces() {
        with_env("DEVO_TEST_NESTED_DEF_A", None, || {
            with_env("DEVO_TEST_NESTED_DEF_B", None, || {
                assert_eq!(
                    expand_env_vars("app-${DEVO_TEST_NESTED_DEF_A:-${DEVO_TEST_NESTED_DEF_B:-x}}")
                        .unwrap(),
                    "app-x"
                );
            });
            with_env("DEVO_TEST_NESTED_DEF_B", Some("b"), || {
                assert_eq!(
                    expand_env_vars("app-${DEVO_TEST_NESTED_DEF_A:-${DEVO_TEST_NESTED_DEF_B:-x}}")
                        .unwrap(),
                    "app-b"
                );
            });
        });
        with_env("DEVO_TEST_NESTED_DEF_A", Some("a"), || {
            with_env("DEVO_TEST_NESTED_DEF_B", Some("b"), || {
                assert_eq!(
                    expand_env_vars("app-${DEVO_TEST_NESTED_DEF_A:-${DEVO_TEST_NESTED_DEF_B:-x}}")
                        .unwrap(),
                    "app-a"
                );
            });
        });
    }

    #[test]
    fn expand_env_vars_supports_nested_alternate_with_default() {
        with_env("DEVO_TEST_NESTED_ALT_A", None, || {
            with_env("DEVO_TEST_NESTED_ALT_B", None, || {
                assert_eq!(
                    expand_env_vars("${DEVO_TEST_NESTED_ALT_A:+${DEVO_TEST_NESTED_ALT_B:-x}}")
                        .unwrap(),
                    ""
                );
            });
        });
        with_env("DEVO_TEST_NESTED_ALT_A", Some("1"), || {
            with_env("DEVO_TEST_NESTED_ALT_B", None, || {
                assert_eq!(
                    expand_env_vars("${DEVO_TEST_NESTED_ALT_A:+${DEVO_TEST_NESTED_ALT_B:-x}}")
                        .unwrap(),
                    "x"
                );
            });
        });
    }

    #[test]
    fn expand_env_vars_matches_bash_parity_table() {
        type ParityCase<'a> = (&'a str, &'a [(&'a str, Option<&'a str>)]);
        let cases: &[ParityCase<'_>] = &[
            (
                "plain-$DEVO_PARITY_V1",
                &[("DEVO_PARITY_V1", Some("hello"))],
            ),
            (
                "braced-${DEVO_PARITY_V2}-end",
                &[("DEVO_PARITY_V2", Some("world"))],
            ),
            (
                "def-unset-${DEVO_PARITY_V3:-fallback}",
                &[("DEVO_PARITY_V3", None)],
            ),
            (
                "def-empty-${DEVO_PARITY_V4:-fallback}",
                &[("DEVO_PARITY_V4", Some(""))],
            ),
            (
                "alt-set-${DEVO_PARITY_V5:+-suffix}",
                &[("DEVO_PARITY_V5", Some("yes"))],
            ),
            (
                "alt-empty-${DEVO_PARITY_V6:+-suffix}",
                &[("DEVO_PARITY_V6", Some(""))],
            ),
            (
                "nest2-unset-${DEVO_PARITY_V7A:-${DEVO_PARITY_V7B:-x}}",
                &[("DEVO_PARITY_V7A", None), ("DEVO_PARITY_V7B", None)],
            ),
            (
                "nest2-second-${DEVO_PARITY_V8A:-${DEVO_PARITY_V8B:-x}}",
                &[
                    ("DEVO_PARITY_V8A", Some("")),
                    ("DEVO_PARITY_V8B", Some("b")),
                ],
            ),
            (
                "nest2-alt-def-${DEVO_PARITY_V9A:+${DEVO_PARITY_V9B:-x}}",
                &[("DEVO_PARITY_V9A", Some("on")), ("DEVO_PARITY_V9B", None)],
            ),
            (
                "nest3-unset-${DEVO_PARITY_V10A:-${DEVO_PARITY_V10B:-${DEVO_PARITY_V10C:-z}}}",
                &[
                    ("DEVO_PARITY_V10A", None),
                    ("DEVO_PARITY_V10B", Some("")),
                    ("DEVO_PARITY_V10C", None),
                ],
            ),
            (
                "nest3-deep-${DEVO_PARITY_V11A:-${DEVO_PARITY_V11B:+pre-${DEVO_PARITY_V11C:-z}}}",
                &[
                    ("DEVO_PARITY_V11A", None),
                    ("DEVO_PARITY_V11B", Some("1")),
                    ("DEVO_PARITY_V11C", Some("c")),
                ],
            ),
            (
                "mixed-${DEVO_PARITY_V12A:-a:+b}-${DEVO_PARITY_V12B:+c:-d}",
                &[
                    ("DEVO_PARITY_V12A", None),
                    ("DEVO_PARITY_V12B", Some("set")),
                ],
            ),
        ];

        for (input, envs) in cases {
            let mut prev = Vec::new();
            for (k, v) in *envs {
                prev.push((*k, std::env::var(k).ok()));
                match v {
                    Some(val) => unsafe { std::env::set_var(k, val) },
                    None => unsafe { std::env::remove_var(k) },
                }
            }

            let rust_result = expand_env_vars(input);

            let mut cmd = Process::new("bash");
            let shell_word = Template::parse(input).unwrap().shell_word();
            cmd.args(["-uc", &format!("printf %s {shell_word}")]);
            for (k, v) in *envs {
                match v {
                    Some(val) => {
                        cmd.env(k, val);
                    }
                    None => {
                        cmd.env_remove(k);
                    }
                }
            }
            let bash_out = cmd.output().expect("run bash");

            for (k, old) in prev {
                match old {
                    Some(val) => unsafe { std::env::set_var(k, val) },
                    None => unsafe { std::env::remove_var(k) },
                }
            }

            assert!(bash_out.status.success(), "bash failed for {input}");
            let bash_str = String::from_utf8(bash_out.stdout).expect("utf8");
            assert_eq!(
                rust_result.unwrap_or_else(|e| panic!("rust failed for {input}: {e}")),
                bash_str,
                "mismatch for {input}"
            );
        }
    }

    #[test]
    fn validate_config_rejects_task_ids_with_colliding_pane_variables() {
        let cfg = Config {
            session: Some("test".to_string()),
            hook_session_closed: None,
            hook_session_started: None,
            inherit_env: Vec::new(),
            tasks: vec![
                Task {
                    id: "a-b".to_string(),
                    pane: Some("root".to_string()),
                    cmd: CmdSpec::One("echo 1".to_string()),
                },
                Task {
                    id: "a_b".to_string(),
                    pane: Some("down_of:a-b".to_string()),
                    cmd: CmdSpec::One("echo 2".to_string()),
                },
            ],
            focus: None,
        };

        let err = validate_config(&cfg).expect_err("colliding pane vars should be rejected");
        let msg = format!("{err:#}");
        assert!(msg.contains("a-b"), "error should mention a-b: {msg}");
        assert!(msg.contains("a_b"), "error should mention a_b: {msg}");
        assert!(
            msg.contains("PANE_A_B"),
            "error should mention PANE_A_B: {msg}"
        );

        let valid_cfg = single_task_config(Vec::new());
        assert!(validate_config(&valid_cfg).is_ok());
    }

    /// Stub `tmux` for running generated scripts: it appends each call to
    /// `$DEVO_STUB_LOG`, fails the command named by `$DEVO_STUB_FAIL`, prints
    /// ids for the commands whose output the script reads, and lists the
    /// sessions in `$DEVO_STUB_SESSIONS` (no server when it is empty).
    /// The stub tmux script, run by the bash found on PATH: a build sandbox has no /usr/bin/env.
    fn stub_tmux_script() -> String {
        let bash = std::env::var_os("PATH")
            .and_then(|paths| {
                std::env::split_paths(&paths)
                    .map(|dir| dir.join("bash"))
                    .find(|candidate| candidate.is_file())
            })
            .expect("bash on PATH");
        format!("#!{}\n{STUB_TMUX_BODY}", bash.display())
    }

    const STUB_TMUX_BODY: &str = "if [ \"${1:-}\" = -u ]; then shift; fi\nif [ -n \"${DEVO_STUB_LOG:-}\" ]; then printf '%s\\n' \"$*\" >> \"$DEVO_STUB_LOG\"; fi\nif [ \"${1:-}\" = \"${DEVO_STUB_FAIL:-}\" ]; then exit 1; fi\ncase \"${1:-}\" in\n  new-session) echo '$0' ;;\n  list-panes|split-window) echo '%0' ;;\n  list-sessions) if [ -n \"${DEVO_STUB_SESSIONS:-}\" ]; then printf '%s\\n' \"$DEVO_STUB_SESSIONS\"; else exit 1; fi ;;\nesac\nexit 0\n";

    struct StubRun {
        root: PathBuf,
    }

    impl StubRun {
        fn new() -> Self {
            use std::os::unix::fs::PermissionsExt;
            use std::sync::atomic::{AtomicU64, Ordering};
            static COUNTER: AtomicU64 = AtomicU64::new(0);

            let root = std::env::temp_dir().join(format!(
                "devo-test-stub-{}-{}",
                std::process::id(),
                COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            let _ = fs::remove_dir_all(&root);
            fs::create_dir_all(root.join("bin")).expect("create stub bin dir");
            fs::create_dir_all(root.join("runtime")).expect("create runtime dir");
            let stub = root.join("bin/tmux");
            fs::write(&stub, stub_tmux_script()).expect("write stub tmux");
            fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).expect("chmod stub tmux");
            Self { root }
        }

        fn runtime_dir(&self) -> PathBuf {
            self.root.join("runtime")
        }

        /// Runs `script` like `start-session` does, with `XDG_RUNTIME_DIR`
        /// set to the runtime directory unless `configure` changes it.
        fn run(&self, script: &str, configure: impl FnOnce(&mut Process)) -> std::process::Output {
            let script_path = self.root.join("session.sh");
            fs::write(&script_path, script).expect("write script");
            let path_env = format!(
                "{}:{}",
                self.root.join("bin").display(),
                std::env::var("PATH").unwrap_or_default()
            );
            let mut command = Process::new("bash");
            command
                .args(["-eux", "-o", "pipefail", "-o", "posix"])
                .arg(&script_path)
                .env("PATH", path_env)
                .env("XDG_RUNTIME_DIR", self.runtime_dir())
                .env("DEVO_STUB_LOG", self.root.join("tmux-calls.log"))
                .env_remove("TMUX");
            configure(&mut command);
            command.output().expect("run generated script")
        }

        fn tmux_calls(&self) -> String {
            fs::read_to_string(self.root.join("tmux-calls.log")).unwrap_or_default()
        }
    }

    impl Drop for StubRun {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }

    fn named_session_script(session: &str, hook_session_closed: Option<&str>) -> String {
        let mut cfg = single_task_config(vec!["DEVO_TEST_STUB_ENV".to_string()]);
        cfg.hook_session_closed = hook_session_closed.map(str::to_owned);
        let opts = RunOptions::new(Some(session.to_owned()), false, false, false);
        generate_script(&cfg, &opts).expect("script")
    }

    #[test]
    fn session_key_is_lowercase_hex_of_the_name_bytes() {
        assert_eq!(session_key("ab"), "6162");
        assert_eq!(session_key("../x"), "2e2e2f78");
        assert_eq!(session_key("日"), "e697a5");
    }

    #[test]
    fn script_session_key_matches_rust_session_key() {
        let names = [
            "devo",
            "my app",
            "it's",
            "say \"hi\"",
            "feature/x",
            "../x",
            "..",
            "$HOME",
            "back\\slash",
            "日本語",
            "tab\there",
            "-n",
        ];
        for name in names {
            let output = Process::new("bash")
                .args([
                    "-c",
                    "printf '%s' \"$1\" | od -A n -t x1 -v | tr -d '[:space:]'",
                    "devo-test",
                    name,
                ])
                .output()
                .expect("run od");
            assert!(output.status.success());
            assert_eq!(
                String::from_utf8(output.stdout).expect("utf8"),
                session_key(name),
                "key mismatch for {name:?}"
            );
        }
    }

    #[test]
    fn script_computes_the_session_key_with_the_same_pipeline() {
        let script = named_session_script("devo", None);
        assert!(script.contains(
            "DEVO_SESSION_KEY=\"$(printf '%s' \"$SESSION_NAME\" | od -A n -t x1 -v | tr -d '[:space:]')\""
        ));
    }

    #[test]
    fn session_directory_is_named_by_the_session_key() {
        let script = named_session_script("feature/x", None);
        assert!(script.contains("DEVO_SESSION_DIR=\"$DEVO_RUNTIME_DIR/$DEVO_SESSION_KEY\""));
        assert!(!script.contains("$DEVO_RUNTIME_DIR/$SESSION_NAME"));

        let stub = StubRun::new();
        let output = stub.run(&script, |_| {});
        assert!(
            output.status.success(),
            "script failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let entries: Vec<String> = fs::read_dir(stub.runtime_dir().join("devo"))
            .expect("read devo dir")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect();
        assert_eq!(entries, vec![session_key("feature/x")]);
    }

    #[test]
    fn session_directory_stays_inside_the_parent_for_any_name() {
        let stub = StubRun::new();
        let sibling = stub.runtime_dir().join("victim");
        fs::create_dir_all(&sibling).expect("create sibling dir");
        fs::write(sibling.join("marker"), "keep").expect("write marker");

        let output = stub.run(&named_session_script("../victim", None), |_| {});

        assert!(
            output.status.success(),
            "script failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(sibling.join("marker").exists());
        assert!(stub
            .runtime_dir()
            .join("devo")
            .join(session_key("../victim"))
            .is_dir());
    }

    #[test]
    fn session_name_too_long_for_a_directory_name_is_refused_before_anything_is_created() {
        let stub = StubRun::new();
        let output = stub.run(&named_session_script(&"a".repeat(128), None), |_| {});

        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("longer than 127 bytes"));
        assert!(!stub.tmux_calls().contains("new-session"));
        assert!(!stub.runtime_dir().join("devo").exists());

        let output = stub.run(&named_session_script(&"a".repeat(127), None), |_| {});
        assert!(
            output.status.success(),
            "script failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    #[test]
    fn empty_session_name_is_refused_before_anything_is_created() {
        with_env("DEVO_TEST_EMPTY_SESSION", None, || {
            let mut cfg = single_task_config(vec!["DEVO_TEST_STUB_ENV".to_string()]);
            cfg.session = Some("${DEVO_TEST_EMPTY_SESSION:-}".to_string());
            let script = generate_script(&cfg, &run_opts()).expect("script");

            let stub = StubRun::new();
            let output = stub.run(&script, |_| {});

            assert!(!output.status.success());
            assert!(String::from_utf8_lossy(&output.stderr).contains("session name is empty"));
            assert!(!stub.tmux_calls().contains("new-session"));
            assert!(!stub.runtime_dir().join("devo").exists());
        });
    }

    #[test]
    fn script_targets_the_session_by_id() {
        let mut cfg = single_task_config(Vec::new());
        cfg.session = Some("a.b:c".to_string());
        let opts = RunOptions::new(None, true, false, false);
        let script = generate_script(&cfg, &opts).expect("script");
        assert!(script.contains(
            "DEVO_SESSION_ID=\"$(tmux new-session -d -s \"${SESSION_NAME//\\#/##}\" -P -F '#{session_id}')\""
        ));
        assert!(script.contains("tmux list-panes -t \"$DEVO_SESSION_ID\""));
        assert!(script.contains("tmux attach-session -t \"$DEVO_SESSION_ID\""));
        assert!(!script.contains("=$SESSION_NAME"));
    }

    #[test]
    fn session_lookup_prefers_the_session_key_and_falls_back_to_the_exact_name() {
        let list = "$1\t\tdevo\n$2\t612e623a63\tother\n$3\t\ta.b\n";
        assert_eq!(match_tmux_session(list, "a.b:c").as_deref(), Some("$2"));
        assert_eq!(match_tmux_session(list, "devo").as_deref(), Some("$1"));
        assert_eq!(match_tmux_session(list, "a.b").as_deref(), Some("$3"));
        assert_eq!(match_tmux_session(list, "a"), None);
        assert_eq!(match_tmux_session(list, "dev"), None);
        assert_eq!(match_tmux_session("", "devo"), None);
        let named_first = format!("$4\t\tdevo\n$5\t{}\trenamed\n", session_key("devo"));
        assert_eq!(
            match_tmux_session(&named_first, "devo").as_deref(),
            Some("$5")
        );
    }

    fn position(script: &str, needle: &str) -> usize {
        script
            .find(needle)
            .unwrap_or_else(|| panic!("script should contain {needle:?}"))
    }

    #[test]
    fn parent_directory_is_verified_before_any_removal_write_or_new_session() {
        let mut cfg = single_task_config(vec!["APP_ROOT".to_string()]);
        cfg.hook_session_closed = Some("echo closed".to_string());
        let script = generate_script(&cfg, &run_opts()).expect("script");

        let parent_check = position(
            &script,
            "if [ -L \"$DEVO_RUNTIME_DIR\" ] || [ ! -d \"$DEVO_RUNTIME_DIR\" ] || [ ! -O \"$DEVO_RUNTIME_DIR\" ]; then",
        );
        let session_dir_check = position(&script, "if [ -L \"$DEVO_SESSION_DIR\" ]");
        assert!(parent_check < session_dir_check);
        assert!(parent_check < position(&script, "chmod "));
        for later in [
            "rm -rf ",
            "tmux new-session",
            "mkdir -m 700 \"$DEVO_SESSION_DIR\"",
            "DEVO_ENV_SNAPSHOT=",
            "> \"$DEVO_SESSION_CLEANUP_SCRIPT\"",
        ] {
            assert!(
                session_dir_check < position(&script, later),
                "{later:?} should come after the directory checks"
            );
        }
        let parent_mkdir = position(&script, "mkdir -p -m 700 \"$DEVO_RUNTIME_DIR\"");
        assert!(parent_mkdir < parent_check);
        assert!(position(&script, "-gt 255 ]") < parent_mkdir);
    }

    #[test]
    fn parent_directory_that_is_a_symbolic_link_is_refused() {
        let stub = StubRun::new();
        let elsewhere = stub.root.join("elsewhere");
        let held = elsewhere.join(session_key("devo"));
        fs::create_dir_all(&held).expect("create held dir");
        fs::write(held.join("marker"), "keep").expect("write marker");
        std::os::unix::fs::symlink(&elsewhere, stub.runtime_dir().join("devo"))
            .expect("symlink parent");

        let output = stub.run(&named_session_script("devo", Some("echo closed")), |_| {});

        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("devo: refusing to use"));
        assert!(held.join("marker").exists());
        let entries: Vec<_> = fs::read_dir(&held).expect("read held dir").collect();
        assert_eq!(entries.len(), 1);
        assert!(!stub.tmux_calls().contains("new-session"));
        assert!(!stub.tmux_calls().contains("set-hook"));
    }

    #[test]
    fn parent_path_that_is_not_a_directory_is_refused() {
        let stub = StubRun::new();
        fs::write(stub.runtime_dir().join("devo"), "keep").expect("write file");

        let output = stub.run(&named_session_script("devo", None), |_| {});

        assert!(!output.status.success());
        assert_eq!(
            fs::read_to_string(stub.runtime_dir().join("devo")).expect("read file"),
            "keep"
        );
        assert!(!stub.tmux_calls().contains("new-session"));
    }

    #[test]
    fn session_directory_that_is_a_symbolic_link_is_refused() {
        let stub = StubRun::new();
        let elsewhere = stub.root.join("elsewhere");
        fs::create_dir_all(&elsewhere).expect("create elsewhere");
        fs::write(elsewhere.join("marker"), "keep").expect("write marker");
        fs::create_dir_all(stub.runtime_dir().join("devo")).expect("create parent");
        std::os::unix::fs::symlink(
            &elsewhere,
            stub.runtime_dir().join("devo").join(session_key("devo")),
        )
        .expect("symlink session dir");

        let output = stub.run(&named_session_script("devo", None), |_| {});

        assert!(!output.status.success());
        assert!(elsewhere.join("marker").exists());
        assert!(!stub.tmux_calls().contains("new-session"));
    }

    #[test]
    fn snapshot_is_mode_600_and_directories_are_mode_700() {
        use std::os::unix::fs::PermissionsExt;

        let stub = StubRun::new();
        let parent = stub.runtime_dir().join("devo");
        fs::create_dir_all(&parent).expect("create parent");
        fs::set_permissions(&parent, fs::Permissions::from_mode(0o755)).expect("chmod parent");

        let output = stub.run(&named_session_script("devo", None), |command| {
            command.env("DEVO_TEST_STUB_ENV", "value");
        });
        assert!(
            output.status.success(),
            "script failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );

        let mode = |path: &Path| fs::metadata(path).expect("metadata").permissions().mode() & 0o777;
        let session_dir = parent.join(session_key("devo"));
        assert_eq!(mode(&parent), 0o700);
        assert_eq!(mode(&session_dir), 0o700);
        assert_eq!(mode(&session_dir.join("env.sh")), 0o600);
    }

    #[test]
    fn parent_directory_without_xdg_runtime_dir_is_per_user_under_tmpdir() {
        use std::os::unix::fs::PermissionsExt;

        let stub = StubRun::new();
        let tmpdir = stub.root.join("tmp");
        fs::create_dir_all(&tmpdir).expect("create tmpdir");

        let output = stub.run(&named_session_script("devo", None), |command| {
            command.env_remove("XDG_RUNTIME_DIR").env("TMPDIR", &tmpdir);
        });
        assert!(
            output.status.success(),
            "script failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );

        let uid = Process::new("id").arg("-u").output().expect("run id -u");
        let uid = String::from_utf8_lossy(&uid.stdout).trim().to_owned();
        let parent = tmpdir.join(format!("devo-{uid}"));
        assert_eq!(
            fs::metadata(&parent).expect("parent").permissions().mode() & 0o777,
            0o700
        );
        assert!(parent.join(session_key("devo")).join("env.sh").is_file());
    }

    #[test]
    fn session_directory_is_removed_when_the_start_fails_before_the_hook_is_registered() {
        let script = named_session_script("devo", Some("echo closed"));
        let mkdir_pos = position(&script, "mkdir -m 700 \"$DEVO_SESSION_DIR\"");
        let trap_pos = position(&script, REMOVE_SESSION_TRAP);
        let snapshot_pos = position(&script, "DEVO_ENV_SNAPSHOT=");
        let hook_pos = position(&script, "tmux set-hook -g ");
        let untrap_pos = position(&script, "\ntrap - EXIT\n");
        assert!(mkdir_pos < trap_pos);
        assert!(trap_pos < snapshot_pos);
        assert!(hook_pos < untrap_pos);

        let stub = StubRun::new();
        let output = stub.run(&script, |command| {
            command
                .env("DEVO_STUB_FAIL", "set-hook")
                .env("DEVO_TEST_STUB_ENV", "value");
        });
        assert!(!output.status.success());
        assert!(stub.tmux_calls().contains("set-hook -g session-closed["));
        assert!(stub.tmux_calls().contains("kill-session -t $0\n"));
        assert_eq!(
            entries_of(&stub.runtime_dir().join("devo")),
            Vec::<String>::new()
        );

        let stub = StubRun::new();
        let output = stub.run(&script, |command| {
            command.env("DEVO_TEST_STUB_ENV", "value");
        });
        assert!(
            output.status.success(),
            "script failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(stub
            .runtime_dir()
            .join("devo")
            .join(session_key("devo"))
            .join("env.sh")
            .is_file());
    }

    fn entries_of(dir: &Path) -> Vec<String> {
        fs::read_dir(dir)
            .expect("read dir")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .to_string_lossy()
                    .into_owned()
            })
            .collect()
    }

    fn existing_session_script(attach_or_create: bool) -> String {
        let cfg = single_task_config(vec!["DEVO_TEST_STUB_ENV".to_string()]);
        let opts = RunOptions::new(Some("devo".to_owned()), false, attach_or_create, false);
        generate_script(&cfg, &opts).expect("script")
    }

    /// Places a session directory for `devo` holding `cleanup.sh`.
    fn place_session_directory(stub: &StubRun) -> PathBuf {
        let session_dir = stub.runtime_dir().join("devo").join(session_key("devo"));
        fs::create_dir_all(&session_dir).expect("create session dir");
        fs::write(session_dir.join("cleanup.sh"), "keep").expect("write cleanup.sh");
        session_dir
    }

    #[test]
    fn existing_session_with_the_key_keeps_its_directory_and_is_not_created_again() {
        let stub = StubRun::new();
        let session_dir = place_session_directory(&stub);
        let sessions = format!("$7\t{}\trenamed", session_key("devo"));

        let output = stub.run(&existing_session_script(false), |command| {
            command.env("DEVO_STUB_SESSIONS", &sessions);
        });

        assert!(!output.status.success());
        assert!(String::from_utf8_lossy(&output.stderr).contains("already exists"));
        assert!(session_dir.join("cleanup.sh").is_file());
        assert!(!stub.tmux_calls().contains("new-session"));
    }

    #[test]
    fn existing_session_with_the_exact_name_keeps_its_directory_and_is_not_created_again() {
        let stub = StubRun::new();
        let session_dir = place_session_directory(&stub);

        let output = stub.run(&existing_session_script(false), |command| {
            command.env("DEVO_STUB_SESSIONS", "$3\t\tdevox\n$7\t\tdevo");
        });

        assert!(!output.status.success());
        assert!(session_dir.join("cleanup.sh").is_file());
        assert!(!stub.tmux_calls().contains("new-session"));
    }

    #[test]
    fn attach_or_create_attaches_to_the_existing_session_by_id_preferring_the_key() {
        let stub = StubRun::new();
        let session_dir = place_session_directory(&stub);
        let sessions = format!("$3\t\tdevo\n$7\t{}\trenamed", session_key("devo"));

        let output = stub.run(&existing_session_script(true), |command| {
            command.env("DEVO_STUB_SESSIONS", &sessions);
        });

        assert!(
            output.status.success(),
            "script failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(stub.tmux_calls().contains("attach-session -t $7\n"));
        assert!(!stub.tmux_calls().contains("new-session"));
        assert!(session_dir.join("cleanup.sh").is_file());
    }

    #[test]
    fn stale_session_directory_is_replaced_when_no_session_of_that_name_exists() {
        let stub = StubRun::new();
        let session_dir = place_session_directory(&stub);
        fs::write(session_dir.join("env.sh"), "stale").expect("write stale env.sh");

        let output = stub.run(&existing_session_script(false), |command| {
            command
                .env("DEVO_STUB_SESSIONS", "$3\t\tother")
                .env("DEVO_TEST_STUB_ENV", "fresh");
        });

        assert!(
            output.status.success(),
            "script failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let env = fs::read_to_string(session_dir.join("env.sh")).expect("read env.sh");
        assert!(env.contains("DEVO_TEST_STUB_ENV=fresh"), "env.sh: {env}");
        assert!(!env.contains("stale"));
        assert_ne!(
            fs::read_to_string(session_dir.join("cleanup.sh")).expect("read cleanup.sh"),
            "keep"
        );
    }
}
