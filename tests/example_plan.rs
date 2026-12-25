use std::fs;
use std::path::Path;
use std::process::Command;

#[test]
fn example_plan_script_matches_generator_output() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let config_path = manifest_dir.join("examples/devo.yaml");
    let expected_path = manifest_dir.join("examples/devo.plan.sh");

    let output = Command::new(env!("CARGO_BIN_EXE_devo"))
        .args(["session", "generate-session-script", "--file"])
        .arg(&config_path)
        .args(["--output", "text"])
        .output()
        .expect("run devo generate-session-script");

    assert!(
        output.status.success(),
        "devo failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );

    let expected = fs::read(&expected_path).expect("read examples/devo.plan.sh");
    assert_eq!(
        output.stdout,
        expected,
        "examples/devo.plan.sh is out of date; regenerate it with:\n  cargo run -- session generate-session-script --file examples/devo.yaml --output text > examples/devo.plan.sh"
    );
}

#[test]
fn validate_config_reports_the_execution_order_without_tmux() {
    let dir = std::env::temp_dir().join(format!("devo-validate-{}", std::process::id()));
    fs::create_dir(&dir).unwrap();
    let config = dir.join("devo.yaml");
    fs::write(
        &config,
        r#"session: 'work${SLUG:+-${SLUG}}'
tasks:
  - {id: tests, pane: 'down_of:editor', cmd: ':'}
  - {id: editor, pane: root, cmd: ':'}
  - {id: logs, cmd: ':'}
focus: editor
"#,
    )
    .unwrap();

    let validate = |strict| {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_devo"));
        cmd.args(["session", "validate-config", "--file"])
            .arg(&config)
            .env_clear();
        if strict {
            cmd.arg("--strict");
        }
        cmd.output().unwrap()
    };
    let out = validate(true);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    let json: serde_json::Value = serde_json::from_slice(&out.stdout).unwrap();
    assert_eq!(
        json,
        serde_json::json!({
            "Valid": true,
            "Focus": "editor",
            "Tasks": [
                {"TaskId":"editor", "Pane":"root"},
                {"TaskId":"tests", "Pane":"down_of:editor"},
                {"TaskId":"logs", "Pane":"down_of:editor"}
            ]
        })
    );

    fs::write(&config, "tasks: [{id: dev, cmd: ':', right_of: typo}]\n").unwrap();
    assert!(validate(false).status.success());
    let out = validate(true);
    assert_eq!(out.status.code(), Some(254));
    let diagnostic = String::from_utf8_lossy(&out.stderr);
    assert!(
        diagnostic.contains("tasks[1]: unknown key \"right_of\""),
        "{diagnostic}"
    );

    fs::write(
        &config,
        "session: '${SLUG:+${MISSING:?unused}}'\ntasks: [{id: dev, cmd: ':'}]\n",
    )
    .unwrap();
    let out = validate(false);
    assert_eq!(out.status.code(), Some(254));
    assert!(String::from_utf8_lossy(&out.stderr).contains("unsupported expansion for MISSING"));

    fs::write(&config, "tasks: [{id: dev, pane: sideways, cmd: ':'}]\n").unwrap();
    let out = validate(false);
    assert_eq!(out.status.code(), Some(254));
    assert!(String::from_utf8_lossy(&out.stderr).contains("task \"dev\": pane: invalid pane spec"));

    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn closed_or_full_stdout_does_not_panic() {
    let manifest_dir = Path::new(env!("CARGO_MANIFEST_DIR"));
    let command = || {
        let mut command = Command::new(env!("CARGO_BIN_EXE_devo"));
        command
            .args(["session", "validate-config", "--file"])
            .arg(manifest_dir.join("examples/devo.yaml"));
        command
    };

    let (reader, writer) = std::io::pipe().unwrap();
    drop(reader);
    let out = command().stdout(writer).output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(out.stderr.is_empty());

    if cfg!(target_os = "linux") {
        let full = fs::OpenOptions::new()
            .write(true)
            .open("/dev/full")
            .unwrap();
        let out = command().stdout(full).output().unwrap();
        assert_eq!(out.status.code(), Some(255));
        assert!(String::from_utf8_lossy(&out.stderr).contains("failed to write the result"));
    }
}
