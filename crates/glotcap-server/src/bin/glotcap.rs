//! Runnable synthetic GlotCap CLI over the committed Hydra projection.
//!
//! Every command goes through the one shared `glotcap_server::tool` dispatch on
//! a single long-lived `AppState`. Output is SYNTHETIC (a sample counter), never
//! speech recognition.

// Hydra owns the exact bytes of generated/cli.rs; keep rustfmt away from it.
#[rustfmt::skip]
#[path = "../../../../generated/cli.rs"]
mod generated;

use base64::{Engine, engine::general_purpose::STANDARD};
use clap::{Arg, ArgMatches, Command, FromArgMatches, Subcommand};
use glotcap::{BYTES_PER_SECOND, DEFAULT_MAX_SECONDS, MAX_SECONDS_CEILING, max_bytes_for_seconds};
use glotcap_server::{AppState, Config, tool};
use serde_json::{Value, json};
use std::fs;
use std::io::{Read, Write};
use std::path::Path;
use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const FORMAT: &str = "pcm_s16le_16000_mono";
const MAX_APPEND_BYTES: usize = 3200;
const MAX_SECONDS_ENV: &str = "GLOTCAP_MAX_SECONDS";
const BYTES_PER_MILLISECOND: u64 = BYTES_PER_SECOND as u64 / 1000;
const DEFAULT_EXPORT_FORMAT: &str = "markdown";
const SYNTHETIC: &str = "synthetic";

fn main_command() -> Command {
    let command = Command::new("glotcap")
        .version(env!("CARGO_PKG_VERSION"))
        .about("SYNTHETIC GlotCap session CLI (sample counter, not speech recognition)")
        .subcommand_required(true)
        .arg_required_else_help(true);
    let command = generated::GeneratedCommand::augment_subcommands(command);
    command.subcommand(
        Command::new("practice")
            .about(
                "Run a 16 kHz mono PCM16 WAV file (or raw PCM on stdin with '-') through a SYNTHETIC session",
            )
            .arg(
                Arg::new("file")
                    .value_name("FILE")
                    .required(true)
                    .help("WAV file path, or '-' for raw PCM on stdin"),
            )
            .arg(
                Arg::new("export")
                    .long("export")
                    .value_name("PATH")
                    .help("Write the finished transcript to PATH (Markdown by default)"),
            )
            .arg(
                Arg::new("format")
                    .long("format")
                    .value_name("FORMAT")
                    .value_parser(["markdown", "json"])
                    .help("Export format: markdown (default) or json; requires --export"),
            ),
    )
}

#[tokio::main]
async fn main() -> ExitCode {
    let matches = main_command().get_matches();
    // Validate the configured budget before any session exists.
    let budget = match session_budget() {
        Ok(budget) => budget,
        Err(error) => {
            eprintln!("error: {error}");
            return ExitCode::FAILURE;
        }
    };
    let state = AppState::synthetic(Config {
        max_bytes: budget,
        ..Config::default()
    });
    let result = match matches.subcommand() {
        Some(("practice", sub_matches)) => {
            let export = sub_matches.get_one::<String>("export");
            let format = sub_matches.get_one::<String>("format");
            if export.is_none() && format.is_some() {
                Err("--format requires --export".to_string())
            } else if let Some(file) = sub_matches.get_one::<String>("file") {
                let format = format.map_or(DEFAULT_EXPORT_FORMAT, String::as_str);
                run_practice(&state, file, budget, export.map(String::as_str), format).await
            } else {
                Err("practice requires a FILE argument".to_string())
            }
        }
        Some(_) => run_generated(&state, &matches).await,
        None => Err("no command supplied".to_string()),
    };
    state.shutdown().await;
    match result {
        Ok(value) => match serde_json::to_string_pretty(&value) {
            Ok(text) => {
                println!("{text}");
                ExitCode::SUCCESS
            }
            Err(error) => {
                eprintln!("error: failed to render result: {error}");
                ExitCode::FAILURE
            }
        },
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

fn session_budget() -> Result<usize, String> {
    let raw = match std::env::var(MAX_SECONDS_ENV) {
        Ok(raw) => raw,
        Err(std::env::VarError::NotPresent) => {
            return Ok(max_bytes_for_seconds(DEFAULT_MAX_SECONDS));
        }
        Err(std::env::VarError::NotUnicode(_)) => {
            return Err(format!("{MAX_SECONDS_ENV} must be valid UTF-8"));
        }
    };
    let seconds: u32 = raw.parse().map_err(|_| {
        format!(
            "{MAX_SECONDS_ENV} must be an integer number of seconds in 1..={MAX_SECONDS_CEILING}, got {raw:?}"
        )
    })?;
    if !(1..=MAX_SECONDS_CEILING).contains(&seconds) {
        return Err(format!(
            "{MAX_SECONDS_ENV} must be in 1..={MAX_SECONDS_CEILING} seconds, got {raw:?}"
        ));
    }
    Ok(max_bytes_for_seconds(seconds))
}

async fn run_generated(state: &AppState, matches: &ArgMatches) -> Result<Value, String> {
    let command = generated::GeneratedCommand::from_arg_matches(matches)
        .map_err(|error| error.to_string())?;
    tool(state, command.operation_name(), command.parameters_json())
        .await
        .map_err(|error| error.to_string())
}

#[derive(Clone)]
struct TimedEvent {
    at_ms: u64,
    value: Value,
}

async fn run_practice(
    state: &AppState,
    file: &str,
    budget: usize,
    export: Option<&str>,
    export_format: &str,
) -> Result<Value, String> {
    let audio = load_audio(file, budget)?;
    let started_at = SystemTime::now();
    let started = tool(state, "start_session", json!({ "format": FORMAT }))
        .await
        .map_err(|error| format!("start_session failed: {error}"))?;
    let session_id = started["session_id"]
        .as_str()
        .ok_or("start_session returned no session_id")?
        .to_string();
    let mut after: u32 = 0;
    let mut appended_bytes: u64 = 0;
    let mut events: Vec<TimedEvent> = Vec::new();
    for (sequence, chunk) in (0_u32..).zip(audio.chunks(MAX_APPEND_BYTES)) {
        if !chunk.len().is_multiple_of(2) {
            return Err("audio is not aligned to PCM16 samples".to_string());
        }
        let encoded = STANDARD.encode(chunk);
        loop {
            match tool(
                state,
                "append_audio",
                json!({
                    "session_id": session_id,
                    "sequence": sequence,
                    "data_base64": encoded,
                }),
            )
            .await
            {
                Ok(_) => break,
                Err("backpressure") => tokio::time::sleep(Duration::from_millis(5)).await,
                Err(error) => {
                    return Err(format!(
                        "append_audio failed at sequence {sequence}: {error}"
                    ));
                }
            }
        }
        appended_bytes = appended_bytes.saturating_add(chunk.len() as u64);
        // The session retains only `Config::default().events` (128) events.
        // Drain after every accepted chunk so the tracked cursor never falls
        // behind that window on inputs longer than roughly 12.8 s. Events
        // observed after a chunk are stamped with the decoded audio offset.
        let at_ms = appended_bytes / BYTES_PER_MILLISECOND;
        read_page(state, &session_id, &mut after, at_ms, &mut events).await?;
    }
    let finished = tool(state, "finish_session", json!({ "session_id": session_id }))
        .await
        .map_err(|error| format!("finish_session failed: {error}"))?;
    let mut status = finished["status"]
        .as_str()
        .unwrap_or("draining")
        .to_string();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    while !is_terminal(&status) {
        if tokio::time::Instant::now() >= deadline {
            return Err("timed out waiting for the session to reach a terminal state".to_string());
        }
        let at_ms = appended_bytes / BYTES_PER_MILLISECOND;
        status = read_page(state, &session_id, &mut after, at_ms, &mut events).await?;
        if !is_terminal(&status) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
    let transcript = events
        .iter()
        .rev()
        .find_map(|event| event.value["text"].as_str())
        .map(str::to_string);
    let duration_ms = appended_bytes / BYTES_PER_MILLISECOND;
    if let Some(path) = export {
        write_export(path, export_format, started_at, duration_ms, &events)?;
    }
    let event_values: Vec<Value> = events.into_iter().map(|event| event.value).collect();
    Ok(json!({
        "mode": "SYNTHETIC",
        "session_id": session_id,
        "status": status,
        "transcript": transcript,
        "events": event_values,
    }))
}

async fn read_page(
    state: &AppState,
    session_id: &str,
    after: &mut u32,
    at_ms: u64,
    events: &mut Vec<TimedEvent>,
) -> Result<String, String> {
    let page = tool(
        state,
        "read_events",
        json!({ "session_id": session_id, "after": *after }),
    )
    .await
    .map_err(|error| format!("read_events failed: {error}"))?;
    if let Some(list) = page["events"].as_array() {
        for event in list {
            if let Some(id) = event["event_id"].as_u64() {
                *after = u32::try_from(id).map_err(|_| "event id overflow".to_string())?;
            }
            events.push(TimedEvent {
                at_ms,
                value: event.clone(),
            });
        }
    }
    Ok(page["status"].as_str().unwrap_or("").to_string())
}

fn is_terminal(status: &str) -> bool {
    matches!(status, "completed" | "failed" | "cancelled")
}

fn write_export(
    path: &str,
    format: &str,
    started_at: SystemTime,
    duration_ms: u64,
    events: &[TimedEvent],
) -> Result<(), String> {
    let content = match format {
        "markdown" => render_markdown(started_at, duration_ms, events),
        "json" => render_json(started_at, duration_ms, events)?,
        other => {
            return Err(format!(
                "unsupported export format {other:?}; expected markdown or json"
            ));
        }
    };
    write_atomic(path, content.as_bytes())
        .map_err(|error| format!("failed to write export {path}: {error}"))
}

fn render_markdown(started_at: SystemTime, duration_ms: u64, events: &[TimedEvent]) -> String {
    let mut output = String::from("# Transcript\n\n");
    output.push_str(&format!("target language: {SYNTHETIC}\n"));
    output.push_str(&format!("started_at: {}\n", iso8601(started_at)));
    output.push_str(&format!(
        "duration: {}.{:03}s\n",
        duration_ms / 1000,
        duration_ms % 1000
    ));
    for label in [
        "stt provider",
        "stt model",
        "llm provider",
        "llm model",
        "tts provider",
        "tts model",
    ] {
        output.push_str(&format!("{label}: {SYNTHETIC}\n"));
    }
    output.push('\n');
    for event in events {
        let Some(text) = finalized_text(event) else {
            continue;
        };
        output.push_str(&format!(
            "- **{} — You:** {}\n",
            entry_timestamp(started_at, event.at_ms),
            text
        ));
    }
    output
}

fn render_json(
    started_at: SystemTime,
    duration_ms: u64,
    events: &[TimedEvent],
) -> Result<String, String> {
    let finalized: Vec<Value> = events
        .iter()
        .filter_map(|event| {
            let text = finalized_text(event)?;
            Some(json!({
                "at_ms": event.at_ms,
                "speaker": "user",
                "text": text,
                "is_final": true,
            }))
        })
        .collect();
    let value = json!({
        "session": {
            "target_language": SYNTHETIC,
            "started_at": iso8601(started_at),
            "duration_ms": duration_ms,
            "stt_provider": SYNTHETIC,
            "stt_model": SYNTHETIC,
            "llm_provider": SYNTHETIC,
            "llm_model": SYNTHETIC,
            "tts_provider": SYNTHETIC,
            "tts_model": SYNTHETIC,
        },
        "events": finalized,
    });
    let mut output = serde_json::to_string_pretty(&value)
        .map_err(|error| format!("failed to render the JSON export: {error}"))?;
    output.push('\n');
    Ok(output)
}

fn finalized_text(event: &TimedEvent) -> Option<&str> {
    if !event.value["is_final"].as_bool().unwrap_or(false) {
        return None;
    }
    let text = event.value["text"].as_str()?.trim();
    if text.is_empty() { None } else { Some(text) }
}

fn write_atomic(path: &str, bytes: &[u8]) -> Result<(), String> {
    let target = Path::new(path);
    let file_name = target
        .file_name()
        .ok_or_else(|| "path has no file name".to_string())?;
    let parent = target
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    if !parent.is_dir() {
        return Err(format!(
            "output directory {} does not exist",
            parent.display()
        ));
    }
    let temporary = parent.join(format!(
        ".{}.tmp-{}",
        file_name.to_string_lossy(),
        std::process::id()
    ));
    let result = (|| -> std::io::Result<()> {
        let mut file = fs::File::create(&temporary)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temporary, target)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result.map_err(|error| error.to_string())
}

fn iso8601(time: SystemTime) -> String {
    let seconds = epoch_seconds(time);
    let days = seconds.div_euclid(86_400);
    let second_of_day = seconds.rem_euclid(86_400);
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        second_of_day / 3600,
        (second_of_day % 3600) / 60,
        second_of_day % 60
    )
}

fn entry_timestamp(started_at: SystemTime, at_ms: u64) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    let seconds = epoch_seconds(started_at) + (at_ms / 1000) as i64;
    let days = seconds.div_euclid(86_400);
    let second_of_day = seconds.rem_euclid(86_400);
    let (_, month, day) = civil_from_days(days);
    let hour24 = second_of_day / 3600;
    let minute = (second_of_day % 3600) / 60;
    let (hour12, suffix) = match hour24 {
        0 => (12, "AM"),
        1..=11 => (hour24, "AM"),
        12 => (12, "PM"),
        _ => (hour24 - 12, "PM"),
    };
    format!(
        "{} {}, {}:{:02} {}",
        MONTHS[(month - 1) as usize],
        day,
        hour12,
        minute,
        suffix
    )
}

fn epoch_seconds(time: SystemTime) -> i64 {
    match time.duration_since(UNIX_EPOCH) {
        Ok(duration) => duration.as_secs() as i64,
        Err(_) => 0,
    }
}

fn civil_from_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let day_of_era = z - era * 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1_460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let year = year_of_era + era * 400;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let month_prime = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * month_prime + 2) / 5 + 1;
    let month = if month_prime < 10 {
        month_prime + 3
    } else {
        month_prime - 9
    };
    (
        if month <= 2 { year + 1 } else { year },
        month as u32,
        day as u32,
    )
}

fn load_audio(path: &str, budget: usize) -> Result<Vec<u8>, String> {
    if path == "-" {
        let mut raw = Vec::new();
        std::io::stdin()
            .read_to_end(&mut raw)
            .map_err(|error| format!("failed to read raw PCM from stdin: {error}"))?;
        if raw.is_empty() {
            return Err("raw PCM on stdin is empty".to_string());
        }
        if !raw.len().is_multiple_of(2) {
            return Err("raw PCM16 byte count is odd".to_string());
        }
        if raw.len() > budget {
            return Err(format!("raw PCM exceeds the {budget}-byte session budget"));
        }
        return Ok(raw);
    }
    let mut file =
        std::fs::File::open(path).map_err(|error| format!("failed to open {path}: {error}"))?;
    let length = file
        .metadata()
        .map_err(|error| format!("failed to inspect {path}: {error}"))?
        .len();
    if length > (budget + 1_000_000) as u64 {
        return Err(format!(
            "{path} is too large for one bounded session ({budget} audio bytes)"
        ));
    }
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .map_err(|error| format!("failed to read {path}: {error}"))?;
    parse_wav(&bytes)
}

fn parse_wav(bytes: &[u8]) -> Result<Vec<u8>, String> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("not a RIFF/WAVE file".to_string());
    }
    let mut position = 12usize;
    let mut saw_format = false;
    let mut data: Option<&[u8]> = None;
    while position + 8 <= bytes.len() {
        let chunk_id = &bytes[position..position + 4];
        let chunk_size = u32::from_le_bytes([
            bytes[position + 4],
            bytes[position + 5],
            bytes[position + 6],
            bytes[position + 7],
        ]) as usize;
        position += 8;
        if position + chunk_size > bytes.len() {
            return Err("truncated WAV chunk".to_string());
        }
        if chunk_id == b"fmt " {
            if chunk_size < 16 {
                return Err("WAV fmt chunk is too short".to_string());
            }
            let audio_format = u16::from_le_bytes([bytes[position], bytes[position + 1]]);
            let channels = u16::from_le_bytes([bytes[position + 2], bytes[position + 3]]);
            let sample_rate = u32::from_le_bytes([
                bytes[position + 4],
                bytes[position + 5],
                bytes[position + 6],
                bytes[position + 7],
            ]);
            let bits_per_sample = u16::from_le_bytes([bytes[position + 14], bytes[position + 15]]);
            if audio_format != 1 || channels != 1 || sample_rate != 16_000 || bits_per_sample != 16
            {
                return Err("expected a 16 kHz mono PCM16 WAV file".to_string());
            }
            saw_format = true;
        } else if chunk_id == b"data" {
            data = Some(&bytes[position..position + chunk_size]);
        }
        position += chunk_size + chunk_size % 2;
    }
    if !saw_format {
        return Err("WAV file has no fmt chunk".to_string());
    }
    let data = data.ok_or_else(|| "WAV file has no data chunk".to_string())?;
    if data.is_empty() {
        return Err("WAV data chunk is empty".to_string());
    }
    if !data.len().is_multiple_of(2) {
        return Err("WAV data is not aligned to PCM16 samples".to_string());
    }
    Ok(data.to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn iso8601_formats_known_epochs() {
        assert_eq!(iso8601(UNIX_EPOCH), "1970-01-01T00:00:00Z");
        let later = UNIX_EPOCH + Duration::from_secs(1_797_929_555);
        assert_eq!(iso8601(later), "2026-12-22T08:52:35Z");
    }

    #[test]
    fn entry_timestamp_matches_the_web_shape() {
        let start = UNIX_EPOCH + Duration::from_secs(1_797_929_555);
        assert_eq!(entry_timestamp(start, 0), "Dec 22, 8:52 AM");
        assert_eq!(entry_timestamp(start, 75_000), "Dec 22, 8:53 AM");
        assert_eq!(entry_timestamp(start, 4 * 3_600_000), "Dec 22, 12:52 PM");
    }

    #[test]
    fn markdown_export_starts_with_the_transcript_heading() {
        let start = UNIX_EPOCH + Duration::from_secs(1_797_929_555);
        let events = vec![TimedEvent {
            at_ms: 10_000,
            value: json!({"text": "hello", "is_final": true}),
        }];
        let markdown = render_markdown(start, 10_000, &events);
        assert!(markdown.starts_with("# Transcript\n"), "{markdown}");
        assert!(
            markdown.contains("- **Dec 22, 8:52 AM — You:** hello"),
            "{markdown}"
        );
        assert!(
            markdown.contains("target language: synthetic"),
            "{markdown}"
        );
        assert!(markdown.contains("duration: 10.000s"), "{markdown}");
    }
}
