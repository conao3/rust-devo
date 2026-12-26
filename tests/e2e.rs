use serde_json::Value;
use std::env;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::thread;
use std::time::{Duration, Instant};

static COUNTER: AtomicU64 = AtomicU64::new(0);

fn find_real_tmux() -> PathBuf {
    let path_var = env::var_os("PATH").unwrap_or_default();
    for dir in env::split_paths(&path_var) {
        let candidate = dir.join("tmux");
        if let Ok(meta) = fs::metadata(&candidate) {
            if meta.is_file() && (meta.permissions().mode() & 0o111 != 0) {
                return candidate;
            }
        }
    }
    panic!("tmux executable not found in PATH; e2e tests require tmux");
}

fn session_key(session_name: &str) -> String {
    session_name
        .bytes()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn sh_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

struct IsolatedTmux {
    root: PathBuf,
    runtime_dir: PathBuf,
    real_tmux: PathBuf,
    socket: PathBuf,
    path_env: std::ffi::OsString,
}

impl IsolatedTmux {
    fn new(test_name: &str) -> Self {
        Self::with_runtime_dir(test_name, "runtime")
    }

    fn with_runtime_dir(test_name: &str, runtime_dir_name: &str) -> Self {
        let real_tmux = find_real_tmux();
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        // Unix-domain socket paths must be short, especially on macOS.
        let root = Path::new("/tmp").join(format!("devo-e2e-{pid}-{seq}-{test_name}"));
        let socket = root.join("tmux.sock");
        let bin_dir = root.join("bin");
        let runtime_dir = root.join(runtime_dir_name);
        fs::create_dir_all(&bin_dir).expect("create wrapper bin dir");
        fs::create_dir_all(&runtime_dir).expect("create runtime dir");

        let wrapper_path = bin_dir.join("tmux");
        let real_tmux_str = real_tmux
            .to_str()
            .expect("tmux path must be valid UTF-8 for wrapper");
        let wrapper_script = format!(
            "#!/usr/bin/env bash\nexec {} -S {} \"$@\"\n",
            sh_single_quote(real_tmux_str),
            sh_single_quote(socket.to_str().expect("socket UTF-8")),
        );
        fs::write(&wrapper_path, wrapper_script).expect("write tmux wrapper");
        fs::set_permissions(&wrapper_path, fs::Permissions::from_mode(0o755))
            .expect("chmod tmux wrapper");

        let mut paths = vec![bin_dir.clone()];
        if let Some(existing) = env::var_os("PATH") {
            paths.extend(env::split_paths(&existing));
        }
        let path_env = env::join_paths(paths).expect("join PATH");

        // Start the isolated server with exit-empty off so `show-hooks -g`
        // can inspect global hooks after the last session closes.
        let bash = env::split_paths(&path_env)
            .map(|path| path.join("bash"))
            .find(|path| path.is_file())
            .expect("bash on PATH");
        let shell_command = format!(
            "exec {} --noprofile --norc",
            sh_single_quote(bash.to_str().expect("bash path UTF-8")),
        );
        let init = Command::new(&real_tmux)
            .args(["-f", "/dev/null", "-S"])
            .arg(&socket)
            .args([
                "start-server",
                ";",
                "set-option",
                "-s",
                "exit-empty",
                "off",
                ";",
                "set-option",
                "-g",
                "default-shell",
            ])
            .arg(bash)
            .args([";", "set-option", "-g", "default-command", &shell_command])
            .env("PATH", &path_env)
            .env("TMUX_TMPDIR", &root)
            .env_remove("BASH_ENV")
            .env_remove("TMUX")
            .output()
            .expect("start isolated tmux server");
        assert!(
            init.status.success(),
            "failed to start isolated tmux server: {}",
            String::from_utf8_lossy(&init.stderr)
        );

        Self {
            root,
            runtime_dir,
            real_tmux,
            socket,
            path_env,
        }
    }

    fn devo_cmd(&self) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_devo"));
        cmd.env("PATH", &self.path_env)
            .env("XDG_RUNTIME_DIR", &self.runtime_dir)
            .env("TMUX_TMPDIR", &self.root)
            .env("TMPDIR", &self.root)
            .current_dir(&self.root)
            .env_remove("BASH_ENV")
            .env_remove("TMUX");
        cmd
    }

    fn tmux(&self, args: &[&str]) -> String {
        let out = Command::new(&self.real_tmux)
            .arg("-S")
            .arg(&self.socket)
            .args(args)
            .env("PATH", &self.path_env)
            .env("TMUX_TMPDIR", &self.root)
            .env_remove("TMUX")
            .output()
            .expect("run tmux");
        assert!(
            out.status.success(),
            "tmux {args:?} failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
    }

    fn show_global_hooks(&self) -> String {
        self.tmux(&["show-hooks", "-g"])
    }

    fn root(&self) -> &Path {
        &self.root
    }

    fn runtime_dir(&self) -> &Path {
        &self.runtime_dir
    }
}

impl Drop for IsolatedTmux {
    fn drop(&mut self) {
        let _ = Command::new(&self.real_tmux)
            .arg("-S")
            .arg(&self.socket)
            .arg("kill-server")
            .env("PATH", &self.path_env)
            .env("TMUX_TMPDIR", &self.root)
            .env_remove("TMUX")
            .output();
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn output_text(output: &std::process::Output) -> String {
    format!(
        "status: {}\nstdout:\n{}\nstderr:\n{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    )
}

/// The sorted entry names of `dir`, which has to exist and be readable.
fn entries(dir: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(dir)
        .unwrap_or_else(|error| panic!("read {}: {error}", dir.display()))
        .map(|entry| {
            entry
                .expect("dir entry")
                .file_name()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    names.sort();
    names
}

impl IsolatedTmux {
    fn describe(&self, config_path: &Path, session_name: &str) -> Value {
        let output = self
            .devo_cmd()
            .args(["--output", "json", "session", "describe-session", "--file"])
            .arg(config_path)
            .arg("--session-name")
            .arg(session_name)
            .output()
            .expect("run describe-session");
        assert!(
            output.status.success(),
            "describe-session failed: {}",
            output_text(&output)
        );
        serde_json::from_slice(&output.stdout).expect("parse describe-session JSON")
    }

    /// Starts, describes and stops a session named `session_name`, then
    /// waits up to 5 seconds until its directory and its `session-closed`
    /// hook are gone and, when given, `hook_marker` exists.
    fn run_lifecycle(
        &self,
        session_name: &str,
        hook_session_closed: &str,
        hook_marker: Option<&Path>,
    ) {
        let config_path = self.root().join("devo.yaml");
        let config = format!(
            "inherit_env:\n  - DEVO_E2E_ENV\nhook_session_closed: {}\ntasks:\n  - id: alpha\n    cmd: \"echo alpha\"\n  - id: beta\n    pane: right_of:alpha\n    cmd: \"echo beta\"\n",
            serde_json::to_string(hook_session_closed).expect("quote hook"),
        );
        fs::write(&config_path, config).expect("write devo.yaml");

        let start = self
            .devo_cmd()
            .env("DEVO_E2E_ENV", "devo-e2e-value")
            .args(["session", "start-session", "--file"])
            .arg(&config_path)
            .arg("--session-name")
            .arg(session_name)
            .output()
            .expect("run start-session");
        assert!(
            start.status.success(),
            "start-session failed: {}",
            output_text(&start)
        );

        let devo_dir = self.runtime_dir().join("devo");
        assert_eq!(entries(&devo_dir), vec![session_key(session_name)]);
        assert!(devo_dir
            .join(session_key(session_name))
            .join("env.sh")
            .is_file());
        assert!(
            self.show_global_hooks().contains("session-closed["),
            "expected global session-closed hook to be registered after start-session"
        );

        let described = self.describe(&config_path, session_name);
        assert_eq!(described["Exists"], Value::Bool(true));
        assert_eq!(
            described["SessionName"],
            Value::String(session_name.to_owned())
        );
        let pane_task_ids: Vec<&str> = described["Panes"]
            .as_array()
            .expect("Panes array")
            .iter()
            .filter_map(|p| p["TaskId"].as_str())
            .collect();
        assert!(
            pane_task_ids.contains(&"alpha"),
            "Panes[].TaskId: {pane_task_ids:?}"
        );
        assert!(
            pane_task_ids.contains(&"beta"),
            "Panes[].TaskId: {pane_task_ids:?}"
        );

        let stop = self
            .devo_cmd()
            .args(["session", "stop-session", "--file"])
            .arg(&config_path)
            .arg("--session-name")
            .arg(session_name)
            .output()
            .expect("run stop-session");
        assert!(
            stop.status.success(),
            "stop-session failed: {}",
            output_text(&stop)
        );

        assert_eq!(
            self.describe(&config_path, session_name)["Exists"],
            Value::Bool(false)
        );

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let devo_entries = entries(&devo_dir);
            let runtime_entries = entries(self.runtime_dir());
            let hooks = self.show_global_hooks();
            let hook_ran = hook_marker.is_none_or(Path::exists);
            let hook_removed = !hooks.contains("session-closed[");
            if devo_entries.is_empty() && runtime_entries == ["devo"] && hook_ran && hook_removed {
                break;
            }
            if Instant::now() >= deadline {
                panic!(
                    "cleanup did not finish within 5s for {session_name:?}: devo dir entries {devo_entries:?}, runtime dir entries {runtime_entries:?}, hook_ran={hook_ran}, hook_removed={hook_removed}\nhooks:\n{hooks}"
                );
            }
            thread::sleep(Duration::from_millis(50));
        }
    }
}

fn touch_hook(harness: &IsolatedTmux) -> (String, PathBuf) {
    let marker = harness.root().join("hook-ran");
    let hook = format!(
        "touch {}",
        sh_single_quote(marker.to_str().expect("marker utf-8"))
    );
    (hook, marker)
}

#[test]
fn e2e_session_name_with_a_space_is_cleaned_up() {
    let harness = IsolatedTmux::new("space");
    let (hook, marker) = touch_hook(&harness);
    harness.run_lifecycle("my app", &hook, Some(&marker));
}

#[test]
fn e2e_session_name_with_a_single_quote_is_cleaned_up() {
    let harness = IsolatedTmux::new("quote");
    let (hook, marker) = touch_hook(&harness);
    harness.run_lifecycle("it's", &hook, Some(&marker));
}

#[test]
fn e2e_session_name_with_a_slash_is_cleaned_up() {
    let harness = IsolatedTmux::new("slash");
    let (hook, marker) = touch_hook(&harness);
    harness.run_lifecycle("feature/x", &hook, Some(&marker));
}

#[test]
fn e2e_session_name_with_a_parent_component_is_cleaned_up() {
    let harness = IsolatedTmux::new("dotdot");
    let (hook, marker) = touch_hook(&harness);
    harness.run_lifecycle("../x", &hook, Some(&marker));
}

#[test]
fn e2e_failing_session_closed_hook_still_cleans_up() {
    let harness = IsolatedTmux::new("failhook");
    harness.run_lifecycle("devo-e2e-fail", "false", None);
}

#[test]
fn e2e_runtime_dir_with_a_space_is_cleaned_up() {
    let harness = IsolatedTmux::with_runtime_dir("rtspace", "run time's #1 $dir");
    let (hook, marker) = touch_hook(&harness);
    harness.run_lifecycle("devo-e2e-rt", &hook, Some(&marker));
}

#[test]
fn e2e_start_describe_stop_and_cleanup() {
    let harness = IsolatedTmux::new("lifecycle");
    let session_name = "devo-e2e-session";
    let hook_marker = harness.root().join("hook-ran");
    let config_path = harness.root().join("devo.yaml");

    let config = format!(
        r#"session: {session_name}
inherit_env:
  - DEVO_E2E_ENV
hook_session_closed: "touch {}"
tasks:
  - id: alpha
    cmd: "echo alpha"
  - id: beta
    cmd: "echo beta"
    pane: right_of:alpha
"#,
        sh_single_quote(hook_marker.to_str().expect("marker utf-8")),
    );
    fs::write(&config_path, config).expect("write devo.yaml");

    // 1. start-session (no --attach) exits 0
    let start = harness
        .devo_cmd()
        .env("DEVO_E2E_ENV", "devo-e2e-value")
        .args(["session", "start-session", "--file"])
        .arg(&config_path)
        .output()
        .expect("run start-session");
    assert!(
        start.status.success(),
        "start-session failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&start.stdout),
        String::from_utf8_lossy(&start.stderr)
    );

    let session_dir = harness
        .runtime_dir()
        .join("devo")
        .join(session_key(session_name));
    assert!(
        session_dir.is_dir(),
        "expected runtime session dir {} to exist after start-session",
        session_dir.display()
    );
    assert!(
        harness.show_global_hooks().contains("session-closed["),
        "expected global session-closed hook to be registered after start-session"
    );

    // 2. describe-session reports Exists: true and each task id in Panes[].TaskId
    let describe_running = harness
        .devo_cmd()
        .args(["--output", "json", "session", "describe-session", "--file"])
        .arg(&config_path)
        .output()
        .expect("run describe-session");
    assert!(
        describe_running.status.success(),
        "describe-session failed: {}",
        String::from_utf8_lossy(&describe_running.stderr)
    );
    let described: Value =
        serde_json::from_slice(&describe_running.stdout).expect("parse describe-session JSON");
    assert_eq!(described["Exists"], Value::Bool(true));
    let pane_task_ids: Vec<&str> = described["Panes"]
        .as_array()
        .expect("Panes array")
        .iter()
        .filter_map(|p| p["TaskId"].as_str())
        .collect();
    assert!(
        pane_task_ids.contains(&"alpha"),
        "expected alpha in Panes[].TaskId, got {:?}",
        pane_task_ids
    );
    assert!(
        pane_task_ids.contains(&"beta"),
        "expected beta in Panes[].TaskId, got {:?}",
        pane_task_ids
    );

    // 3. stop-session exits 0
    let stop = harness
        .devo_cmd()
        .args(["session", "stop-session", "--file"])
        .arg(&config_path)
        .output()
        .expect("run stop-session");
    assert!(
        stop.status.success(),
        "stop-session failed:\nstdout:\n{}\nstderr:\n{}",
        String::from_utf8_lossy(&stop.stdout),
        String::from_utf8_lossy(&stop.stderr)
    );

    // 4. describe-session reports Exists: false
    let describe_stopped = harness
        .devo_cmd()
        .args(["--output", "json", "session", "describe-session", "--file"])
        .arg(&config_path)
        .output()
        .expect("run describe-session after stop");
    assert!(
        describe_stopped.status.success(),
        "describe-session after stop failed: {}",
        String::from_utf8_lossy(&describe_stopped.stderr)
    );
    let described_after: Value =
        serde_json::from_slice(&describe_stopped.stdout).expect("parse describe-session JSON");
    assert_eq!(described_after["Exists"], Value::Bool(false));

    // 5. Within 5 seconds, runtime session dir is gone and global session-closed hook is removed
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let dir_gone = !session_dir.exists();
        let hook_ran = hook_marker.exists();
        let hooks = harness.show_global_hooks();
        let hook_removed = !hooks.contains("session-closed[");

        if dir_gone && hook_ran && hook_removed {
            break;
        }
        if Instant::now() >= deadline {
            panic!(
                "cleanup did not finish within 5s: dir_gone={dir_gone} ({}) hook_ran={hook_ran} hook_removed={hook_removed}\nhooks:\n{hooks}",
                session_dir.display()
            );
        }
        thread::sleep(Duration::from_millis(50));
    }
}

#[test]
fn e2e_normalized_worktree_names_remain_distinct() {
    let harness = IsolatedTmux::new("slug");
    let config_path = harness.root().join("devo.yaml");
    fs::write(
        &config_path,
        "session: work-${SLUG:-main}\ninherit_env: [SLUG]\ntasks: [{id: app, cmd: ':'}]\n",
    )
    .unwrap();

    for slug in ["feature.one", "feature_one"] {
        let available = harness.describe(&config_path, &format!("work-{slug}"));
        assert_eq!(available["Exists"], false, "found a different worktree");
        let out = harness
            .devo_cmd()
            .args(["session", "start-session", "--file"])
            .arg(&config_path)
            .env("SLUG", slug)
            .output()
            .unwrap();
        assert!(out.status.success(), "{}", output_text(&out));
    }

    let first = harness.describe(&config_path, "work-feature.one");
    let second = harness.describe(&config_path, "work-feature_one");
    assert_eq!(first["Exists"], true);
    assert_eq!(second["Exists"], true);
    assert_ne!(first["Panes"][0]["PaneId"], second["Panes"][0]["PaneId"]);
    assert!(harness
        .runtime_dir()
        .join("devo")
        .join(session_key("work-feature.one"))
        .is_dir());
    assert!(harness
        .runtime_dir()
        .join("devo")
        .join(session_key("work-feature_one"))
        .is_dir());

    let out = harness
        .devo_cmd()
        .args(["session", "stop-session", "--file"])
        .arg(&config_path)
        .env("SLUG", "feature_one")
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", output_text(&out));
    assert_eq!(
        harness.describe(&config_path, "work-feature_one")["Exists"],
        false
    );
    assert_eq!(
        harness.describe(&config_path, "work-feature.one")["Exists"],
        true
    );
}

#[test]
fn e2e_literal_snapshot_path_and_close_hook_reach_their_shells() {
    let harness = IsolatedTmux::with_runtime_dir("literal", "runtime's #1 $dir \"quoted\"");
    let config_path = harness.root().join("devo.yaml");
    let hook = "cat > hook-result <<'PAYLOAD'\n__DEVO_HOOK__\n$literal \"quotes\"\nPAYLOAD";
    let hook = format!(
        "cd {}\n{hook}",
        sh_single_quote(harness.root().to_str().unwrap())
    );
    fs::write(&config_path, format!(
        "inherit_env: [DEVO_E2E_LITERAL]\nhook_session_closed: {}\ntasks:\n  - id: app\n    cmd: {}\n",
        serde_json::to_string(&hook).unwrap(),
        serde_json::to_string("printf '%s' \"$DEVO_E2E_LITERAL\" > pane-result").unwrap(),
    )).unwrap();
    let value = "text with 'quotes', $dollars and a backslash \\";
    let out = harness
        .devo_cmd()
        .args(["session", "start-session", "--file"])
        .arg(&config_path)
        .args(["--session-name", "literal"])
        .env("DEVO_E2E_LITERAL", value)
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", output_text(&out));
    let pane_result = harness.root().join("pane-result");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if fs::read_to_string(&pane_result).as_deref().ok() == Some(value) {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "pane output: {:?}",
            fs::read_to_string(&pane_result)
        );
        thread::sleep(Duration::from_millis(25));
    }

    let out = harness
        .devo_cmd()
        .args(["session", "stop-session", "--file"])
        .arg(&config_path)
        .args(["--session-name", "literal"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", output_text(&out));
    let hook_result = harness.root().join("hook-result");
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        if fs::read_to_string(&hook_result).as_deref().ok()
            == Some("__DEVO_HOOK__\n$literal \"quotes\"\n")
        {
            break;
        }
        assert!(
            Instant::now() < deadline,
            "hook output: {:?}",
            fs::read_to_string(&hook_result)
        );
        thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn e2e_sessions_are_found_in_a_non_utf8_locale() {
    let harness = IsolatedTmux::new("clocale");
    let config_path = harness.root().join("devo.yaml");
    fs::write(&config_path, "tasks: [{id: app, cmd: ':'}]\n").unwrap();
    let run = |operation: &str| {
        harness
            .devo_cmd()
            .env("LC_ALL", "C")
            .args(["session", operation, "--file"])
            .arg(&config_path)
            .args(["--session-name", "locale \u{65e5}"])
            .output()
            .unwrap()
    };

    let out = run("start-session");
    assert!(out.status.success(), "{}", output_text(&out));
    let out = run("start-session");
    assert_eq!(out.status.code(), Some(254));
    assert!(output_text(&out).contains("tmux session already exists"));
    let out = run("describe-session");
    assert!(out.status.success(), "{}", output_text(&out));
    let described: Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(described["Exists"], true);
    assert_eq!(described["Panes"][0]["TaskId"], "app");
    let out = run("stop-session");
    assert!(out.status.success(), "{}", output_text(&out));
}

#[test]
fn e2e_number_signs_in_names_are_not_expanded_by_tmux() {
    let harness = IsolatedTmux::new("format");
    let config_path = harness.root().join("devo.yaml");
    fs::write(&config_path, "tasks: [{id: 'app#{pane_id}#1', cmd: ':'}]\n").unwrap();
    let marker = harness.root().join("expanded");
    let session_name = format!("fix#{{session_id}}#(touch {})", marker.display());
    let out = harness
        .devo_cmd()
        .args(["session", "start-session", "--file"])
        .arg(&config_path)
        .args(["--session-name", &session_name])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", output_text(&out));

    let described = harness.describe(&config_path, &session_name);
    assert_eq!(described["Panes"][0]["TaskId"], "app#{pane_id}#1");
    assert_eq!(described["Panes"][0]["Title"], "app#{pane_id}#1");
    let names = harness.tmux(&["-u", "list-sessions", "-F", "#{session_name}"]);
    assert_eq!(names.trim_end(), session_name.replace('.', "_"));
    assert!(!marker.exists());
}

#[test]
fn e2e_failed_pane_creation_removes_the_new_session() {
    let harness = IsolatedTmux::new("rollback");
    let config_path = harness.root().join("devo.yaml");
    let marker = harness.root().join("hook-ran");
    let tasks: String = (0..20)
        .map(|index| format!("  - {{id: t{index}, cmd: ':'}}\n"))
        .collect();
    fs::write(
        &config_path,
        format!(
            "inherit_env: [PATH]\nhook_session_closed: touch {}\ntasks:\n{tasks}",
            marker.display()
        ),
    )
    .unwrap();
    let out = harness
        .devo_cmd()
        .args(["session", "start-session", "--file"])
        .arg(&config_path)
        .args(["--session-name", "rollback"])
        .output()
        .unwrap();
    let out_text = output_text(&out);
    assert_eq!(out.status.code(), Some(254), "{out_text}");
    assert!(
        out_text.contains("no space for new pane")
            || out_text.contains("no space for a new pane")
            || out_text.contains("pane too small"),
        "unexpected tmux pane error: {out_text}"
    );
    assert_eq!(harness.describe(&config_path, "rollback")["Exists"], false);

    let devo_dir = harness.runtime_dir().join("devo");
    let deadline = Instant::now() + Duration::from_secs(5);
    while !(marker.exists()
        && entries(&devo_dir).is_empty()
        && !harness.show_global_hooks().contains("session-closed["))
    {
        assert!(Instant::now() < deadline, "cleanup did not finish");
        thread::sleep(Duration::from_millis(25));
    }
}

#[test]
fn e2e_describe_session_lists_the_panes_of_every_window() {
    let harness = IsolatedTmux::new("windows");
    let config_path = harness.root().join("devo.yaml");
    fs::write(&config_path, "tasks: [{id: app, cmd: ':'}]\n").unwrap();
    let out = harness
        .devo_cmd()
        .args(["session", "start-session", "--file"])
        .arg(&config_path)
        .args(["--session-name", "windows"])
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", output_text(&out));
    harness.tmux(&["new-window", "-t", "windows:"]);

    let described = harness.describe(&config_path, "windows");
    let task_ids: Vec<&str> = described["Panes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|pane| pane["TaskId"].as_str().unwrap())
        .collect();
    assert_eq!(task_ids, ["app", ""]);
}
