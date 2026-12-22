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
use glotcap::{DEFAULT_MAX_SECONDS, MAX_SECONDS_CEILING, max_bytes_for_seconds};
use glotcap_server::{AppState, Config, tool};
use serde_json::{Value, json};
use std::io::Read;
use std::process::ExitCode;
use std::time::Duration;

const FORMAT: &str = "pcm_s16le_16000_mono";
const MAX_APPEND_BYTES: usize = 3200;
const MAX_SECONDS_ENV: &str = "GLOTCAP_MAX_SECONDS";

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
        Some(("practice", sub_matches)) => match sub_matches.get_one::<String>("file") {
            Some(file) => run_practice(&state, file, budget).await,
            None => Err("practice requires a FILE argument".to_string()),
        },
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

async fn run_practice(state: &AppState, file: &str, budget: usize) -> Result<Value, String> {
    let audio = load_audio(file, budget)?;
    let started = tool(state, "start_session", json!({ "format": FORMAT }))
        .await
        .map_err(|error| format!("start_session failed: {error}"))?;
    let session_id = started["session_id"]
        .as_str()
        .ok_or("start_session returned no session_id")?
        .to_string();
    let mut after: u32 = 0;
    let mut events: Vec<Value> = Vec::new();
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
        // The session retains only `Config::default().events` (128) events.
        // Drain after every accepted chunk so the tracked cursor never falls
        // behind that window on inputs longer than roughly 12.8 s.
        read_page(state, &session_id, &mut after, &mut events).await?;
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
        status = read_page(state, &session_id, &mut after, &mut events).await?;
        if !is_terminal(&status) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }
    let transcript = events
        .iter()
        .rev()
        .find_map(|event| event["text"].as_str())
        .map(str::to_string);
    Ok(json!({
        "mode": "SYNTHETIC",
        "session_id": session_id,
        "status": status,
        "transcript": transcript,
        "events": events,
    }))
}

async fn read_page(
    state: &AppState,
    session_id: &str,
    after: &mut u32,
    events: &mut Vec<Value>,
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
            events.push(event.clone());
        }
    }
    Ok(page["status"].as_str().unwrap_or("").to_string())
}

fn is_terminal(status: &str) -> bool {
    matches!(status, "completed" | "failed" | "cancelled")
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
