use std::process::Command;

fn fixture(name: &str) -> String {
    format!("{}/tests/fixtures/{name}", env!("CARGO_MANIFEST_DIR"))
}

#[test]
fn practice_runs_end_to_end_and_reports_synthetic_transcript() {
    let output = Command::new(env!("CARGO_BIN_EXE_glotcap"))
        .args(["practice", &fixture("practice.wav")])
        .output()
        .expect("failed to run glotcap practice");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("\"mode\": \"SYNTHETIC\""),
        "stdout: {stdout}"
    );
    assert!(
        stdout.contains("SYNTHETIC final samples="),
        "stdout: {stdout}"
    );
    assert!(
        stdout.contains("\"status\": \"completed\""),
        "stdout: {stdout}"
    );
    assert!(stdout.contains("transcript_partial"), "stdout: {stdout}");
}

#[test]
fn help_lists_the_generated_commands_and_practice() {
    let output = Command::new(env!("CARGO_BIN_EXE_glotcap"))
        .arg("--help")
        .output()
        .expect("failed to run glotcap --help");
    assert!(output.status.success());
    let stdout = String::from_utf8_lossy(&output.stdout);
    for name in [
        "start-session",
        "append-audio",
        "finish-session",
        "cancel-session",
        "read-events",
        "practice",
    ] {
        assert!(stdout.contains(name), "missing {name} in: {stdout}");
    }
}

#[test]
fn generated_start_session_dispatches_through_the_shared_tool() {
    let output = Command::new(env!("CARGO_BIN_EXE_glotcap"))
        .args(["start-session", "--format", "pcm_s16le_16000_mono"])
        .output()
        .expect("failed to run glotcap start-session");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("\"session_id\""), "stdout: {stdout}");
    assert!(stdout.contains("\"status\""), "stdout: {stdout}");
    assert!(
        stdout.contains("pcm_s16le_16000_mono") || stdout.contains("\"open\""),
        "stdout: {stdout}"
    );
}
