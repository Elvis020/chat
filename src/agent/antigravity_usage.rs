//! Reads Antigravity's Gemini account quota through its CLI.
//!
//! `fetch` is deliberately blocking: callers run it on the application's
//! background executor so the CLI's credential and network work never blocks UI.
use super::AgentSpec;
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::{process::Stdio, time::Duration};
use tokio::io::{AsyncRead, AsyncReadExt};
use tokio::process::Command;

const MINIMUM_VERSION: (u64, u64, u64) = (1, 1, 11);
const CONCURRENT_STARTUP_BUG_START: (u64, u64, u64) = (1, 5, 17);
const CONCURRENT_STARTUP_BUG_END: (u64, u64, u64) = (1, 5, 23);
const COMMAND_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_OUTPUT_BYTES: usize = 1024 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub struct Group {
    pub name: String,
    pub buckets: Vec<Bucket>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Bucket {
    /// Antigravity's raw window name, such as `5h` or `weekly`.
    pub window: String,
    pub remaining_fraction: Option<f64>,
    pub reset_time: Option<DateTime<Utc>>,
    pub disabled: bool,
}

/// Fetch the baseline Gemini Models quota group.
pub(crate) fn fetch(spec: &AgentSpec) -> Result<Group, String> {
    let version = cli_version(spec)?;

    if version < MINIMUM_VERSION {
        return Err(format!(
            "Antigravity CLI {} is too old for quota reporting; update to 1.1.11 or newer.",
            display_version(version)
        ));
    }

    if (CONCURRENT_STARTUP_BUG_START..=CONCURRENT_STARTUP_BUG_END).contains(&version) {
        return Err(format!(
            "Antigravity CLI {} has a quota-command startup bug; update to 1.5.24 or newer.",
            display_version(version)
        ));
    }

    let usage_args = if version < (1, 5, 22) {
        &["-p", "/usage", "--output-format", "json"][..]
    } else {
        &["usage", "--json"][..]
    };
    run(spec, usage_args).and_then(|output| parse_gemini_group(&output))
}

fn cli_version(spec: &AgentSpec) -> Result<(u64, u64, u64), String> {
    let output = run(spec, &["--version"])?;
    parse_version(&output).ok_or_else(|| {
        format!(
            "Couldn't read Antigravity CLI version from `{}`.",
            output.trim()
        )
    })
}

fn run(spec: &AgentSpec, args: &[&str]) -> Result<String, String> {
    run_with_timeout(spec, args, COMMAND_TIMEOUT)
}

fn run_with_timeout(spec: &AgentSpec, args: &[&str], timeout: Duration) -> Result<String, String> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| format!("Couldn't start Antigravity CLI runtime: {error}"))?
        .block_on(run_async(spec, args, timeout))
}

async fn run_async(spec: &AgentSpec, args: &[&str], timeout: Duration) -> Result<String, String> {
    let shell_path = super::shell_path();
    let program = super::resolve_program(&spec.command, shell_path.as_deref())
        .ok_or_else(|| super::missing_program_message(&spec.command, shell_path.as_deref()))?;
    let mut child = Command::new(program)
        .args(args)
        .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|error| format!("Couldn't run Antigravity CLI: {error}"))?;
    let stdout = child.stdout.take().expect("stdout was piped");
    let stderr = child.stderr.take().expect("stderr was piped");
    let completed = tokio::time::timeout(timeout, async {
        let (status, stdout, stderr) = tokio::try_join!(
            async {
                child
                    .wait()
                    .await
                    .map_err(|error| format!("Couldn't read Antigravity CLI status: {error}"))
            },
            read_limited(stdout, "standard output"),
            read_limited(stderr, "standard error"),
        )?;
        Ok::<_, String>((status, stdout, stderr))
    })
    .await;

    match completed {
        Ok(Ok((status, stdout, stderr))) => {
            output_text(status.success(), &stdout, &stderr, status.to_string())
        }
        Ok(Err(error)) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            Err(error)
        }
        Err(_) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            Err(format!(
                "Antigravity CLI timed out after {}.",
                duration_label(timeout)
            ))
        }
    }
}

fn duration_label(duration: Duration) -> String {
    if duration.as_secs() > 0 {
        format!("{} seconds", duration.as_secs())
    } else {
        format!("{} milliseconds", duration.as_millis())
    }
}

async fn read_limited<R: AsyncRead + Unpin>(
    mut reader: R,
    stream: &str,
) -> Result<Vec<u8>, String> {
    let mut output = Vec::new();
    let mut chunk = [0; 8192];
    loop {
        let read = reader
            .read(&mut chunk)
            .await
            .map_err(|error| format!("Couldn't read Antigravity CLI {stream}: {error}"))?;
        if read == 0 {
            return Ok(output);
        }
        if output.len() + read > MAX_OUTPUT_BYTES {
            return Err(format!(
                "Antigravity CLI {stream} exceeded the 1 MiB output limit."
            ));
        }
        output.extend_from_slice(&chunk[..read]);
    }
}

fn output_text(
    success: bool,
    stdout: &[u8],
    stderr: &[u8],
    status: String,
) -> Result<String, String> {
    let stdout = String::from_utf8_lossy(stdout).trim().to_string();
    if success {
        return Ok(stdout);
    }

    let stderr = String::from_utf8_lossy(stderr).trim().to_string();
    let message = if stderr.is_empty() { stdout } else { stderr };
    Err(if message.is_empty() {
        format!("Antigravity CLI exited with {status}.")
    } else {
        format!("Antigravity CLI: {message}")
    })
}

fn parse_version(output: &str) -> Option<(u64, u64, u64)> {
    let mut parts = output.trim().trim_start_matches('v').split('.');
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next()?.parse().ok()?;
    let patch = parts.next()?.split_whitespace().next()?.parse().ok()?;
    Some((major, minor, patch))
}

fn display_version((major, minor, patch): (u64, u64, u64)) -> String {
    format!("{major}.{minor}.{patch}")
}

fn command_data(output: &str, command: &str) -> Result<Value, String> {
    let document: Value = serde_json::from_str(output)
        .map_err(|error| format!("Antigravity CLI returned invalid JSON: {error}"))?;

    if document.get("status").and_then(Value::as_str) != Some("SUCCESS") {
        let message = document
            .get("response")
            .and_then(Value::as_str)
            .filter(|message| !message.trim().is_empty())
            .unwrap_or("request failed without an explanation");
        return Err(format!("Antigravity CLI: {message}"));
    }

    let result = document
        .pointer("/command/data")
        .ok_or_else(|| format!("Antigravity CLI did not return {command} data."))?;
    let name = document.pointer("/command/name").and_then(Value::as_str);
    if name != Some(command) {
        return Err(format!(
            "Antigravity CLI returned unexpected command data for {command}."
        ));
    }
    Ok(result.clone())
}

fn parse_gemini_group(output: &str) -> Result<Group, String> {
    let data = command_data(output, "usage")?;
    let groups = data
        .get("groups")
        .and_then(Value::as_array)
        .ok_or_else(|| "Antigravity CLI did not return quota groups.".to_string())?;

    let gemini = groups
        .iter()
        .find(|group| has_gemini_bucket(group))
        .or_else(|| {
            groups.iter().find(|group| {
                group.get("name").and_then(Value::as_str) == Some("Gemini Models")
            })
        })
        .ok_or_else(|| {
            "Antigravity CLI did not report the Gemini Models quota group; update Antigravity CLI and refresh.".to_string()
        })?;
    let name = required_string(gemini, "name", "quota group")?;
    let buckets = gemini
        .get("buckets")
        .and_then(Value::as_array)
        .ok_or_else(|| format!("Antigravity quota group `{name}` has no buckets."))?
        .iter()
        .map(parse_bucket)
        .collect::<Result<Vec<_>, _>>()?;
    Ok(Group { name, buckets })
}

fn has_gemini_bucket(group: &Value) -> bool {
    group
        .get("buckets")
        .and_then(Value::as_array)
        .is_some_and(|buckets| {
            buckets.iter().any(|bucket| {
                matches!(
                    bucket.get("id").and_then(Value::as_str),
                    Some("gemini-5h" | "gemini-weekly")
                )
            })
        })
}

fn parse_bucket(bucket: &Value) -> Result<Bucket, String> {
    let window = required_string(bucket, "window", "quota bucket")?;
    let reset_time = bucket
        .get("reset_time")
        .and_then(Value::as_str)
        .map(|value| {
            DateTime::parse_from_rfc3339(value)
                .map(|time| time.with_timezone(&Utc))
                .map_err(|error| {
                    format!(
                        "Antigravity quota bucket `{window}` has an invalid reset time: {error}"
                    )
                })
        })
        .transpose()?;
    Ok(Bucket {
        window,
        remaining_fraction: bucket.get("remaining_fraction").and_then(Value::as_f64),
        reset_time,
        disabled: bucket
            .get("disabled")
            .and_then(Value::as_bool)
            .unwrap_or(false),
    })
}

fn required_string(value: &Value, field: &str, subject: &str) -> Result<String, String> {
    value
        .get(field)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| format!("Antigravity {subject} has no {field}."))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::fs::PermissionsExt,
        path::{Path, PathBuf},
        time::{Instant, SystemTime, UNIX_EPOCH},
    };

    const USAGE: &str = r#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[{"name":"Gemini Models","buckets":[{"id":"gemini-weekly","window":"weekly","remaining_fraction":0.25,"reset_time":"2026-12-08T06:03:49Z"},{"id":"gemini-5h","window":"5h","disabled":true,"remaining_fraction":1}]}]}}}"#;

    #[test]
    fn parses_usage_groups_and_disabled_buckets() {
        let group = parse_gemini_group(USAGE).unwrap();
        assert_eq!(group.name, "Gemini Models");
        assert_eq!(group.buckets[0].window, "weekly");
        assert_eq!(group.buckets[0].remaining_fraction, Some(0.25));
        assert!(group.buckets[0].reset_time.is_some());
        assert!(group.buckets[1].disabled);
    }

    #[test]
    fn selects_canonical_gemini_buckets_without_using_partner_groups() {
        let usage = r#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[{"name":"Claude and GPT models","buckets":[{"id":"3p-weekly","window":"weekly","remaining_fraction":0}]},{"name":"Legacy name","buckets":[{"id":"gemini-5h","window":"5h","remaining_fraction":0.5}]}]}}}"#;
        let group = parse_gemini_group(usage).unwrap();
        assert_eq!(group.name, "Legacy name");
        assert_eq!(group.buckets.len(), 1);

        let partner_only = r#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[{"name":"Claude and GPT models","buckets":[{"id":"3p-weekly","window":"weekly","remaining_fraction":0}]}]}}}"#;
        assert!(
            matches!(parse_gemini_group(partner_only), Err(error) if error.contains("Gemini Models"))
        );

        let legacy_fixture = r#"{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[{"name":"Claude and GPT models","buckets":[{"id":"3p-weekly","window":"weekly"}]},{"name":"Gemini Models","buckets":[{"window":"weekly"}]}]}}}"#;
        assert_eq!(
            parse_gemini_group(legacy_fixture).unwrap().name,
            "Gemini Models"
        );
    }

    #[test]
    fn detects_version_boundaries() {
        assert_eq!(parse_version("1.5.16"), Some((1, 5, 16)));
        assert_eq!(parse_version("v1.5.25\n"), Some((1, 5, 25)));
        assert!(CONCURRENT_STARTUP_BUG_START <= (1, 5, 17));
        assert!((1, 5, 23) <= CONCURRENT_STARTUP_BUG_END);
        assert!((1, 5, 24) > CONCURRENT_STARTUP_BUG_END);
    }

    #[test]
    fn fetch_uses_legacy_usage_json_without_querying_credits() {
        let script = test_cli(
            r#"
[ "$AGY_CLI_DISABLE_AUTO_UPDATE" = true ] || exit 10
read input || true
[ -z "$input" ] || exit 11
case "$1" in
  --version) printf '1.5.16\n' ;;
  -p)
    [ "$3" = --output-format ] && [ "$4" = json ] || exit 2
    case "$2" in
      /usage) printf '%s\n' '{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[{"name":"Gemini Models","buckets":[]}]}}}' ;;
      *) exit 3 ;;
    esac
    ;;
  *) exit 4 ;;
esac
"#,
        );
        let report = fetch(&AgentSpec {
            name: "Antigravity".into(),
            command: script.to_string_lossy().into_owned(),
            args: vec!["acp".into()],
        });

        assert_eq!(report.unwrap().name, "Gemini Models");
        assert_eq!(
            test_cli_calls(&script),
            vec!["--version", "-p /usage --output-format json"]
        );
        let _ = fs::remove_file(script);
    }

    #[test]
    fn unsupported_version_does_not_run_quota_commands() {
        let script = test_cli(
            r#"
[ "$AGY_CLI_DISABLE_AUTO_UPDATE" = true ] || exit 10
case "$1" in
  --version) printf '1.5.20\n' ;;
  *) exit 99 ;;
esac
"#,
        );
        let report = fetch(&AgentSpec {
            name: "Antigravity".into(),
            command: script.to_string_lossy().into_owned(),
            args: vec!["acp".into()],
        });

        assert!(matches!(report, Err(error) if error.contains("1.5.24")));
        assert_eq!(test_cli_calls(&script), vec!["--version"]);
        let _ = fs::remove_file(script);
    }

    #[test]
    fn modern_cli_uses_the_usage_subcommand_json_form_without_credits() {
        let script = test_cli(
            r#"
case "$1" in
  --version) printf '1.5.25\n' ;;
  usage)
    [ "$2" = --json ] || exit 2
    printf '%s\n' '{"status":"SUCCESS","command":{"name":"usage","data":{"groups":[{"name":"Gemini Models","buckets":[]}]}}}'
    ;;
  *) exit 4 ;;
esac
"#,
        );
        let report = fetch(&AgentSpec {
            name: "Antigravity".into(),
            command: script.to_string_lossy().into_owned(),
            args: vec!["acp".into()],
        });

        assert_eq!(report.unwrap().name, "Gemini Models");
        assert_eq!(test_cli_calls(&script), vec!["--version", "usage --json"]);
        let _ = fs::remove_file(script);
    }

    #[test]
    fn timeout_reaps_the_cli_without_waiting_for_its_output() {
        let script = test_cli("exec sleep 60");
        let spec = AgentSpec {
            name: "Antigravity".into(),
            command: script.to_string_lossy().into_owned(),
            args: vec!["acp".into()],
        };

        let started = Instant::now();
        let error =
            run_with_timeout(&spec, &["usage", "--json"], Duration::from_millis(20)).unwrap_err();

        assert!(started.elapsed() < Duration::from_secs(1));
        assert_eq!(error, "Antigravity CLI timed out after 20 milliseconds.");
        let _ = fs::remove_file(script);
    }

    fn test_cli(body: &str) -> PathBuf {
        let unique = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        let path = std::env::temp_dir().join(format!("chat-antigravity-usage-{unique}.sh"));
        fs::write(
            &path,
            format!("#!/bin/sh\nprintf '%s\\n' \"$*\" >> \"$0.calls\"\n{body}"),
        )
        .unwrap();
        let mut permissions = fs::metadata(&path).unwrap().permissions();
        permissions.set_mode(0o700);
        fs::set_permissions(&path, permissions).unwrap();
        path
    }

    fn test_cli_calls(script: &Path) -> Vec<String> {
        fs::read_to_string(format!("{}.calls", script.display()))
            .unwrap()
            .lines()
            .map(str::to_owned)
            .collect()
    }
}
