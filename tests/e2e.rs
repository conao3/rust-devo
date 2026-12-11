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
    socket: String,
    path_env: std::ffi::OsString,
}

impl IsolatedTmux {
    fn new(test_name: &str) -> Self {
        let real_tmux = find_real_tmux();
        let seq = COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let socket = format!("devo-e2e-{pid}-{seq}-{test_name}");

        let root = env::temp_dir().join(format!("devo-e2e-{pid}-{seq}-{test_name}"));
        let bin_dir = root.join("bin");
        let runtime_dir = root.join("runtime");
        fs::create_dir_all(&bin_dir).expect("create wrapper bin dir");
        fs::create_dir_all(&runtime_dir).expect("create runtime dir");

        let wrapper_path = bin_dir.join("tmux");
        let real_tmux_str = real_tmux
            .to_str()
            .expect("tmux path must be valid UTF-8 for wrapper");
        let wrapper_script = format!(
            "#!/usr/bin/env bash\nexec {} -L {} \"$@\"\n",
            sh_single_quote(real_tmux_str),
            sh_single_quote(&socket),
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
        let init = Command::new(&real_tmux)
            .args([
                "-f",
                "/dev/null",
                "-L",
                &socket,
                "start-server",
                ";",
                "set-option",
                "-s",
                "exit-empty",
                "off",
            ])
            .env("PATH", &path_env)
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
            .env_remove("TMUX");
        cmd
    }

    fn show_global_hooks(&self) -> String {
        let out = Command::new(&self.real_tmux)
            .args(["-L", &self.socket, "show-hooks", "-g"])
            .env("PATH", &self.path_env)
            .env_remove("TMUX")
            .output()
            .expect("run tmux show-hooks -g");
        assert!(
            out.status.success(),
            "tmux show-hooks -g failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).into_owned()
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
            .args(["-L", &self.socket, "kill-server"])
            .env("PATH", &self.path_env)
            .env_remove("TMUX")
            .output();
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn e2e_start_describe_stop_and_cleanup() {
    let harness = IsolatedTmux::new("lifecycle");
    let session_name = "devo-e2e-session";
    let hook_marker = harness.root().join("hook-ran");
    let config_path = harness.root().join("devo.yaml");

    let config = format!(
        r#"session: {session_name}
root: {}
inherit_env:
  - DEVO_E2E_ENV
hook_session_closed: "touch {}"
tasks:
  - id: alpha
    cmd: "echo alpha"
  - id: beta
    cmd: "echo beta"
    right_of: alpha
"#,
        sh_single_quote(harness.root().to_str().expect("root utf-8")),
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
