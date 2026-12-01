use tokio::io::AsyncReadExt;
use tokio::process::Child;
use tokio_util::sync::CancellationToken;

use crate::config::ExecutorMode;
use crate::executor::process::kill_process_tree;
use crate::executor::ExecutorOutcome;

const MAX_CAPTURE_BYTES: usize = 64 * 1024;
const MAX_SUMMARY_CHARS: usize = 2_000;

pub async fn run_spawned(
    mut child: Child,
    cancel: CancellationToken,
    mode: ExecutorMode,
    project_name: &str,
    executor_kind: &str,
) -> ExecutorOutcome {
    let stream_to_stdout = mode == ExecutorMode::Stream;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();

    // 构造带项目名的动态日志前缀
    let prefix = format!("[{project_name}][executor] ");
    let out_buf = tokio::spawn(read_limited(stdout, stream_to_stdout, prefix.clone()));
    let err_buf = tokio::spawn(read_limited(stderr, stream_to_stdout, prefix));

    enum Finish {
        Status(std::io::Result<std::process::ExitStatus>),
        Cancelled,
    }

    let finish = tokio::select! {
        _ = cancel.cancelled() => {
            if let Some(pid) = child.id() {
                let _ = kill_process_tree(pid);
            }
            let _ = child.kill().await;
            Finish::Cancelled
        }
        status = child.wait() => Finish::Status(status),
    };

    if matches!(finish, Finish::Cancelled) {
        let _ = child.wait().await;
    }

    let stdout_bytes = out_buf.await.unwrap_or_default();
    let stderr_bytes = err_buf.await.unwrap_or_default();
    let stdout = String::from_utf8_lossy(&stdout_bytes);
    let stderr = String::from_utf8_lossy(&stderr_bytes);
    let stderr = strip_reasoning(&stderr);
    let agy_result = if executor_kind.eq_ignore_ascii_case("antigravity") {
        Some(parse_antigravity_result(&stdout))
    } else {
        None
    };
    let (stdout, cli_error) = match agy_result {
        Some(Ok(response)) => (strip_reasoning(&response), None),
        Some(Err(error)) => (strip_reasoning(&stdout), Some(error)),
        None => (strip_reasoning(&stdout), None),
    };

    match finish {
        Finish::Cancelled => ExecutorOutcome {
            exit_code: None,
            summary: "Executor was cancelled.".into(),
            tests_excerpt: extract_tests_excerpt(&stdout),
            cancelled: true,
            error: None,
        },
        Finish::Status(Ok(status)) => {
            let code = status.code();
            let crashed = code.is_none() && !status.success();
            let summary = if let Some(ref message) = cli_error {
                truncate_chars(message, MAX_SUMMARY_CHARS)
            } else {
                sanitize_summary(&stdout, &stderr, code, crashed)
            };
            let error = if crashed {
                Some("Executor process crashed (no exit code).".into())
            } else if code.unwrap_or(0) != 0 {
                Some(format!("Executor exited with code {}.", code.unwrap_or(-1)))
            } else {
                cli_error
            };
            let exit_code = if error.is_some() && code == Some(0) {
                Some(1)
            } else {
                code
            };
            ExecutorOutcome {
                exit_code,
                summary,
                tests_excerpt: extract_tests_excerpt(&stdout),
                cancelled: false,
                error,
            }
        }
        Finish::Status(Err(err)) => ExecutorOutcome {
            exit_code: None,
            summary: format!("Executor crashed: {err}"),
            tests_excerpt: extract_tests_excerpt(&stdout),
            cancelled: false,
            error: Some(err.to_string()),
        },
    }
}

async fn read_limited<R: tokio::io::AsyncRead + Unpin + Send + 'static>(
    reader: Option<R>,
    stream_to_stdout: bool,
    prefix: String,
) -> Vec<u8> {
    let Some(mut reader) = reader else {
        return Vec::new();
    };
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let mut at_line_start = true;
    loop {
        match reader.read(&mut chunk).await {
            Ok(0) => break,
            Ok(n) => {
                if stream_to_stdout {
                    use std::io::Write;
                    let mut stdout = std::io::stdout();
                    for line in String::from_utf8_lossy(&chunk[..n]).split_inclusive('\n') {
                        let trimmed = line.trim();
                        // 过滤掉代码 diff 行、源码块和多余的空行，避免刷屏
                        let is_noise_diff = trimmed.starts_with("+++")
                            || trimmed.starts_with("---")
                            || trimmed.starts_with("@@")
                            || (trimmed.starts_with('+') && !trimmed.starts_with("++"))
                            || (trimmed.starts_with('-') && !trimmed.starts_with("--"));

                        if !is_noise_diff {
                            if at_line_start && !trimmed.is_empty() {
                                let _ = stdout.write_all(prefix.as_bytes());
                            }
                            let _ = stdout.write_all(line.as_bytes());
                            at_line_start = line.ends_with('\n');
                        }
                    }
                    let _ = std::io::stdout().flush();
                }
                if buf.len() < MAX_CAPTURE_BYTES {
                    let take = n.min(MAX_CAPTURE_BYTES - buf.len());
                    buf.extend_from_slice(&chunk[..take]);
                }
            }
            Err(_) => break,
        }
    }
    buf
}

/// Antigravity's one-shot JSON is authoritative. A zero process exit code
/// without an explicit SUCCESS result and substantive response is not success.
/// Parse the raw stream before the generic JSON/text output normalizer.
pub fn parse_antigravity_result(raw: &str) -> Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Antigravity CLI did not return valid JSON output".to_string());
    }

    let value: serde_json::Value = serde_json::from_str(trimmed)
        .ok()
        .or_else(|| {
            trimmed.lines().rev().find_map(|line| {
                let l = line.trim();
                if l.starts_with('{') && l.ends_with('}') {
                    serde_json::from_str(l).ok()
                } else {
                    None
                }
            })
        })
        .ok_or_else(|| "Antigravity CLI did not return valid JSON output".to_string())?;

    let status = value.get("status").and_then(serde_json::Value::as_str);
    if status != Some("SUCCESS") {
        return Err(format!(
            "Antigravity CLI status was {} (expected SUCCESS)",
            status.unwrap_or("<missing>")
        ));
    }
    let response = value
        .get("response")
        .and_then(serde_json::Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .ok_or_else(|| "Antigravity CLI returned no usable response".to_string())?;
    Ok(response.to_string())
}

pub fn strip_reasoning(text: &str) -> String {
    let mut out = String::new();
    let mut in_think = false;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.contains("<think>") || trimmed.contains("<thinking>") {
            in_think = true;
        }
        if in_think {
            if trimmed.contains("</think>") || trimmed.contains("</thinking>") {
                in_think = false;
            }
            continue;
        }
        if let Ok(value) = serde_json::from_str::<serde_json::Value>(trimmed) {
            if is_reasoning_event(&value) {
                continue;
            }
            if let Some(text) = json_text(&value) {
                if !out.is_empty() {
                    out.push('\n');
                }
                out.push_str(&text);
                continue;
            }
        }
        if trimmed.eq_ignore_ascii_case("thinking")
            || trimmed.starts_with("thinking:")
            || trimmed.starts_with("Reasoning:")
        {
            continue;
        }
        if !out.is_empty() {
            out.push('\n');
        }
        out.push_str(line);
    }
    out
}

fn is_reasoning_event(value: &serde_json::Value) -> bool {
    let ty = value
        .get("type")
        .or_else(|| value.get("kind"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    matches!(
        ty.as_str(),
        "thinking" | "reasoning" | "think" | "internal" | "thought"
    )
}

fn json_text(value: &serde_json::Value) -> Option<String> {
    if let Some(s) = value.get("text").and_then(|v| v.as_str()) {
        return Some(s.to_string());
    }
    if let Some(s) = value.get("response").and_then(|v| v.as_str()) {
        return Some(s.to_string());
    }
    if let Some(s) = value
        .get("part")
        .and_then(|v| v.get("text"))
        .and_then(|v| v.as_str())
    {
        return Some(s.to_string());
    }
    None
}

fn sanitize_summary(stdout: &str, stderr: &str, exit_code: Option<i32>, crashed: bool) -> String {
    if crashed {
        return truncate_chars(
            &format!(
                "OpenCode crashed. {}",
                stderr.trim().lines().next().unwrap_or("")
            ),
            MAX_SUMMARY_CHARS,
        );
    }
    let body = stdout.trim();
    if !body.is_empty() {
        return truncate_chars(body, MAX_SUMMARY_CHARS);
    }
    let err = stderr.trim();
    if !err.is_empty() {
        return truncate_chars(err, MAX_SUMMARY_CHARS);
    }
    match exit_code {
        Some(0) => "OpenCode finished successfully.".into(),
        Some(code) => format!("OpenCode exited with code {code}."),
        None => "OpenCode finished.".into(),
    }
}

pub fn extract_tests_excerpt(stdout: &str) -> Option<String> {
    let mut hits = Vec::new();
    for line in stdout.lines() {
        let l = line.trim();
        let lower = l.to_ascii_lowercase();
        if lower.contains("test result:")
            || lower.contains("passed")
            || lower.contains("failed")
            || lower.contains("cargo test")
            || lower.contains("npm test")
            || lower.contains("pytest")
        {
            hits.push(l.to_string());
        }
        if hits.len() >= 8 {
            break;
        }
    }
    if hits.is_empty() {
        None
    } else {
        Some(hits.join("\n"))
    }
}

fn truncate_chars(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        return s.to_string();
    }
    let mut out: String = s.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod antigravity_json_tests {
    use super::parse_antigravity_result;

    #[test]
    fn accepts_realistic_success_response() {
        let value = r#"{"conversation_id":"test-id","status":"SUCCESS","response":"MythLingua 0.1.4\n","num_turns":1}"#;
        assert_eq!(parse_antigravity_result(value).unwrap(), "MythLingua 0.1.4");
    }

    #[test]
    fn accepts_json_embedded_in_output() {
        let value = "some warning prefix\n{\"status\":\"SUCCESS\",\"response\":\"all done\"}\n";
        assert_eq!(parse_antigravity_result(value).unwrap(), "all done");
    }

    #[test]
    fn rejects_failed_status_even_with_response() {
        let value = r#"{"status":"ERROR","response":"I tried"}"#;
        assert!(parse_antigravity_result(value).is_err());
    }

    #[test]
    fn rejects_empty_response_and_legacy_plaintext() {
        assert!(parse_antigravity_result(r#"{"status":"SUCCESS","response":""}"#).is_err());
        assert!(parse_antigravity_result(r#"{"status":"SUCCESS","response":"   "}"#).is_err());
        assert!(parse_antigravity_result("I will begin cargo test").is_err());
    }

    #[test]
    fn rejects_missing_status_and_malformed_json() {
        assert!(parse_antigravity_result(r#"{"response":"looks fine"}"#).is_err());
        assert!(parse_antigravity_result("{bad json").is_err());
        assert!(parse_antigravity_result("").is_err());
    }
}
