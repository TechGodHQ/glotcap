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

#[test]
fn practice_drains_events_for_inputs_longer_than_the_retention_window() {
    // 15 s of 16 kHz mono PCM16 is 150 chunks at the CLI's 3200-byte append
    // size, more than the 128-event retention window. The practice command
    // must drain events while appending so the cursor never expires.
    let path =
        std::env::temp_dir().join(format!("glotcap-practice-long-{}.wav", std::process::id()));
    write_pcm16_wav(&path, 15);
    let output = Command::new(env!("CARGO_BIN_EXE_glotcap"))
        .args(["practice", path.to_str().expect("temp path is UTF-8")])
        .output()
        .expect("failed to run glotcap practice");
    let _ = std::fs::remove_file(&path);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("\"status\": \"completed\""),
        "stdout: {stdout}"
    );
    assert!(
        stdout.contains("SYNTHETIC final samples=240000"),
        "stdout: {stdout}"
    );
    assert!(stdout.contains("transcript_partial"), "stdout: {stdout}");
}

#[test]
fn practice_accepts_sixty_one_seconds_with_a_120_second_budget() {
    let path = std::env::temp_dir().join(format!(
        "glotcap-practice-61s-budget-120-{}.wav",
        std::process::id()
    ));
    write_pcm16_wav(&path, 61);
    let output = Command::new(env!("CARGO_BIN_EXE_glotcap"))
        .args(["practice", path.to_str().expect("temp path is UTF-8")])
        .env("GLOTCAP_MAX_SECONDS", "120")
        .output()
        .expect("failed to run glotcap practice");
    let _ = std::fs::remove_file(&path);
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        stdout.contains("\"status\": \"completed\""),
        "stdout: {stdout}"
    );
    assert!(
        stdout.contains("SYNTHETIC final samples=976000"),
        "stdout: {stdout}"
    );
}

#[test]
fn practice_rejects_audio_past_the_default_budget_with_duration_limit() {
    let path = std::env::temp_dir().join(format!(
        "glotcap-practice-61s-default-{}.wav",
        std::process::id()
    ));
    write_pcm16_wav(&path, 61);
    let output = Command::new(env!("CARGO_BIN_EXE_glotcap"))
        .args(["practice", path.to_str().expect("temp path is UTF-8")])
        .output()
        .expect("failed to run glotcap practice");
    let _ = std::fs::remove_file(&path);
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("duration_limit"), "stderr: {stderr}");
}

#[test]
fn invalid_max_seconds_values_fail_fast_without_creating_a_session() {
    for value in ["", "abc", "0", "-5", "3601", "1.5"] {
        let output = Command::new(env!("CARGO_BIN_EXE_glotcap"))
            .args(["start-session", "--format", "pcm_s16le_16000_mono"])
            .env("GLOTCAP_MAX_SECONDS", value)
            .output()
            .expect("failed to run glotcap start-session");
        assert!(
            !output.status.success(),
            "value {value:?} unexpectedly succeeded"
        );
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(
            stderr.contains("GLOTCAP_MAX_SECONDS"),
            "value {value:?} stderr: {stderr}"
        );
        assert!(
            output.stdout.is_empty(),
            "value {value:?} produced stdout: {}",
            String::from_utf8_lossy(&output.stdout)
        );
    }
}

#[test]
fn max_seconds_boundaries_are_accepted() {
    for value in ["1", "3600"] {
        let output = Command::new(env!("CARGO_BIN_EXE_glotcap"))
            .args(["start-session", "--format", "pcm_s16le_16000_mono"])
            .env("GLOTCAP_MAX_SECONDS", value)
            .output()
            .expect("failed to run glotcap start-session");
        assert!(
            output.status.success(),
            "value {value:?} stderr: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        let stdout = String::from_utf8_lossy(&output.stdout);
        assert!(
            stdout.contains("\"session_id\""),
            "value {value:?} stdout: {stdout}"
        );
    }
}

#[test]
fn practice_exports_web_compatible_markdown() {
    let path =
        std::env::temp_dir().join(format!("glotcap-practice-export-{}.md", std::process::id()));
    let output = Command::new(env!("CARGO_BIN_EXE_glotcap"))
        .args([
            "practice",
            &fixture("practice.wav"),
            "--export",
            path.to_str().expect("temp path is UTF-8"),
        ])
        .output()
        .expect("failed to run glotcap practice with --export");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let markdown = std::fs::read_to_string(&path).expect("failed to read the Markdown export");
    let _ = std::fs::remove_file(&path);

    assert!(markdown.starts_with("# Transcript\n"), "{markdown}");
    assert!(
        markdown.contains("target language: synthetic"),
        "{markdown}"
    );
    assert!(markdown.contains("started_at: "), "{markdown}");
    assert!(markdown.contains("duration: "), "{markdown}");
    for provider in ["stt", "llm", "tts"] {
        assert!(
            markdown.contains(&format!("{provider} provider: synthetic")),
            "{markdown}"
        );
        assert!(
            markdown.contains(&format!("{provider} model: synthetic")),
            "{markdown}"
        );
    }
    let entries: Vec<&str> = markdown
        .lines()
        .filter(|line| line.starts_with("- **"))
        .collect();
    assert_eq!(entries.len(), 2, "{markdown}");
    assert!(entries[0].contains(" — You:** "), "{}", entries[0]);
    assert!(
        entries[0].contains("SYNTHETIC samples=1600"),
        "{}",
        entries[0]
    );
    assert!(entries[1].contains(" — You:** "), "{}", entries[1]);
    assert!(
        entries[1].contains("SYNTHETIC final samples=2000"),
        "{}",
        entries[1]
    );
}

#[test]
fn practice_exports_json_with_declared_keys_and_finalized_segments() {
    let path = std::env::temp_dir().join(format!(
        "glotcap-practice-export-{}.json",
        std::process::id()
    ));
    let output = Command::new(env!("CARGO_BIN_EXE_glotcap"))
        .args([
            "practice",
            &fixture("practice.wav"),
            "--export",
            path.to_str().expect("temp path is UTF-8"),
            "--format",
            "json",
        ])
        .output()
        .expect("failed to run glotcap practice with a JSON export");
    assert!(
        output.status.success(),
        "stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let raw = std::fs::read_to_string(&path).expect("failed to read the JSON export");
    let _ = std::fs::remove_file(&path);
    let value: serde_json::Value = serde_json::from_str(&raw).expect("export is valid JSON");

    let session = &value["session"];
    for key in [
        "target_language",
        "started_at",
        "duration_ms",
        "stt_provider",
        "stt_model",
        "llm_provider",
        "llm_model",
        "tts_provider",
        "tts_model",
    ] {
        assert!(session.get(key).is_some(), "missing session.{key}: {raw}");
    }
    let events = value["events"].as_array().expect("events must be an array");
    assert_eq!(events.len(), 2, "{raw}");
    for event in events {
        assert!(event["at_ms"].is_u64(), "{raw}");
        assert_eq!(event["speaker"], "user", "{raw}");
        assert_eq!(event["is_final"], true, "{raw}");
    }
    assert!(
        events[0]["text"]
            .as_str()
            .is_some_and(|text| text.contains("SYNTHETIC samples=1600")),
        "{raw}"
    );
    assert!(
        events[1]["text"]
            .as_str()
            .is_some_and(|text| text.contains("SYNTHETIC final samples=2000")),
        "{raw}"
    );
}

#[test]
fn practice_export_to_a_missing_directory_exits_nonzero() {
    let path = std::env::temp_dir().join(format!(
        "glotcap-missing-export-{}/transcript.md",
        std::process::id()
    ));
    let output = Command::new(env!("CARGO_BIN_EXE_glotcap"))
        .args([
            "practice",
            &fixture("practice.wav"),
            "--export",
            path.to_str().expect("temp path is UTF-8"),
        ])
        .output()
        .expect("failed to run glotcap practice with a missing export directory");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("failed to write export"), "{stderr}");
    assert!(stderr.contains("does not exist"), "{stderr}");
}

#[test]
fn practice_rejects_format_without_export() {
    let output = Command::new(env!("CARGO_BIN_EXE_glotcap"))
        .args(["practice", &fixture("practice.wav"), "--format", "json"])
        .output()
        .expect("failed to run glotcap practice with --format but no --export");
    assert!(!output.status.success());
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--format requires --export"), "{stderr}");
}

#[test]
fn practice_stdout_is_unchanged_without_export() {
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
    let value: serde_json::Value =
        serde_json::from_str(&stdout).expect("practice stdout is still JSON");
    for key in ["mode", "session_id", "status", "transcript", "events"] {
        assert!(value.get(key).is_some(), "missing {key}: {stdout}");
    }
    assert!(!stdout.contains("# Transcript"), "{stdout}");
}

#[test]
fn practice_mic_with_a_file_is_a_usage_error() {
    let output = Command::new(env!("CARGO_BIN_EXE_glotcap"))
        .args(["practice", &fixture("practice.wav"), "--mic"])
        .output()
        .expect("failed to run glotcap practice --mic with a FILE");
    assert_eq!(
        output.status.code(),
        Some(2),
        "expected a clap usage error, stderr: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(stderr.contains("--mic"), "stderr: {stderr}");
}

#[test]
fn practice_mic_without_an_audio_device_fails_with_a_documented_error() {
    // A machine with a real capture device would start recording, so this
    // subprocess check only runs where the container/CI has no /dev/snd.
    if std::path::Path::new("/dev/snd").exists() {
        return;
    }
    let output = Command::new(env!("CARGO_BIN_EXE_glotcap"))
        .args(["practice", "--mic"])
        .output()
        .expect("failed to run glotcap practice --mic");
    assert!(!output.status.success());
    assert!(
        output.stdout.is_empty(),
        "stdout: {}",
        String::from_utf8_lossy(&output.stdout)
    );
    let stderr = String::from_utf8_lossy(&output.stderr);
    assert!(
        stderr.contains("no input device") || stderr.contains("does not support"),
        "stderr: {stderr}"
    );
}

fn write_pcm16_wav(path: &std::path::Path, seconds: u32) {
    const SAMPLE_RATE: u32 = 16_000;
    let data_len = SAMPLE_RATE * seconds * 2;
    let mut bytes = Vec::with_capacity(44 + data_len as usize);
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + data_len).to_le_bytes());
    bytes.extend_from_slice(b"WAVE");
    bytes.extend_from_slice(b"fmt ");
    bytes.extend_from_slice(&16u32.to_le_bytes());
    bytes.extend_from_slice(&1u16.to_le_bytes()); // PCM
    bytes.extend_from_slice(&1u16.to_le_bytes()); // mono
    bytes.extend_from_slice(&SAMPLE_RATE.to_le_bytes());
    bytes.extend_from_slice(&(SAMPLE_RATE * 2).to_le_bytes()); // byte rate
    bytes.extend_from_slice(&2u16.to_le_bytes()); // block align
    bytes.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&data_len.to_le_bytes());
    bytes.resize(44 + data_len as usize, 0);
    std::fs::write(path, bytes).expect("failed to write the generated WAV fixture");
}
