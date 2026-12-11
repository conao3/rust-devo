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
