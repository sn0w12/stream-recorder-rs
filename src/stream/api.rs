use crate::config::Config;
use crate::platform::{
    LiveCheck, PipelineOutcome, PipelineStep, PlatformConfig, extract_json_value,
};
use reqwest::Client;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::time::Duration;
use tokio::time::sleep;

const PLATFORM_REQUEST_TIMEOUT: Duration = Duration::from_secs(30);
const PLATFORM_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Debug, Clone)]
pub struct PipelineDebugLiveCheck {
    pub config: Value,
    pub actual_value: Option<Value>,
    pub matched: bool,
}

#[derive(Debug, Clone)]
pub struct PipelineDebugStep {
    pub step_number: usize,
    pub endpoint_template: String,
    pub resolved_endpoint: String,
    pub response: Value,
    pub live_check: Option<PipelineDebugLiveCheck>,
    pub extracted_vars: HashMap<String, String>,
    pub vars_after_step: HashMap<String, String>,
}

#[derive(Debug, Clone)]
pub struct PipelineDebugReport {
    pub steps: Vec<PipelineDebugStep>,
    pub final_vars: HashMap<String, String>,
    pub offline_at_step: Option<usize>,
}

fn substitute_variables(template: &str, vars: &HashMap<String, String>) -> String {
    let mut resolved = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        resolved.push_str(&rest[..start]);
        let after_start = &rest[start + 1..];
        let Some(end) = after_start.find('}') else {
            resolved.push_str(&rest[start..]);
            return resolved;
        };
        let key = &after_start[..end];
        let original = &rest[start..start + end + 2];
        if let Some(value) = vars.get(key) {
            resolved.push_str(value);
        } else {
            resolved.push_str(original);
        }
        rest = &after_start[end + 1..];
    }
    resolved.push_str(rest);
    resolved
}

fn unresolved_placeholders(template: &str, vars: &HashMap<String, String>) -> Vec<String> {
    let mut missing = Vec::new();
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        let after_start = &rest[start + 1..];
        let Some(end) = after_start.find('}') else {
            break;
        };
        let key = &after_start[..end];
        if !vars.contains_key(key) {
            missing.push(key.to_string());
        }
        rest = &after_start[end + 1..];
    }
    missing
}

enum EndpointResolution {
    Resolved(String),
    MissingExtract,
    Invalid(String),
}

fn resolve_endpoint(
    template: &str,
    vars: &HashMap<String, String>,
    declared_vars: &HashSet<String>,
) -> EndpointResolution {
    let endpoint = substitute_variables(template, vars);
    if !endpoint.contains('{') && !endpoint.contains('}') {
        return EndpointResolution::Resolved(endpoint);
    }
    let missing = unresolved_placeholders(template, vars);
    if !missing.is_empty() && missing.iter().all(|name| declared_vars.contains(name)) {
        return EndpointResolution::MissingExtract;
    }
    EndpointResolution::Invalid(endpoint)
}

/// Renders an extract spec as a template when it contains `{variable}`
/// placeholders. Returns `None` when there are no placeholders or any
/// placeholder still has no value in `vars`.
fn render_extract_template(spec: &str, vars: &HashMap<String, String>) -> Option<String> {
    if !spec.contains('{') {
        return None;
    }
    let rendered = substitute_variables(spec, vars);
    if rendered.contains('{') || rendered.contains('}') {
        return None;
    }
    Some(rendered)
}

/// Resolves an `extract` spec to a value, preferring the JSON path and
/// falling back to template rendering for URLs built from earlier variables.
fn resolve_extract_value(
    spec: &str,
    data: &Value,
    vars: &HashMap<String, String>,
) -> Option<String> {
    extract_json_value(data, spec)
        .and_then(json_value_to_string)
        .or_else(|| render_extract_template(spec, vars))
}

/// Extracts all variables for a step, resolving JSON paths before templates so
/// a template can use values extracted earlier in the same step.
fn extract_step_variables(
    step: &PipelineStep,
    data: &Value,
    vars: &mut HashMap<String, String>,
) -> HashMap<String, String> {
    let mut extracted = HashMap::new();

    for (var_name, spec) in &step.extract {
        if spec.contains('{') {
            continue;
        }
        if let Some(value) = resolve_extract_value(spec, data, vars) {
            vars.insert(var_name.clone(), value.clone());
            extracted.insert(var_name.clone(), value);
        }
    }

    let mut pending: Vec<(&String, &String)> = step
        .extract
        .iter()
        .filter(|(_, spec)| spec.contains('{'))
        .collect();
    while !pending.is_empty() {
        let mut progress = false;
        let mut remaining = Vec::new();
        for (var_name, spec) in pending {
            if let Some(value) = resolve_extract_value(spec, data, vars) {
                vars.insert(var_name.clone(), value.clone());
                extracted.insert(var_name.clone(), value);
                progress = true;
            } else {
                remaining.push((var_name, spec));
            }
        }
        if !progress {
            break;
        }
        pending = remaining;
    }

    extracted
}

/// Builds a `HeaderMap` from the platform's header configuration, performing
/// placeholder substitution from the provided `vars` map (e.g. `token`).
fn build_headers(
    platform: &PlatformConfig,
    vars: &HashMap<String, String>,
) -> reqwest::header::HeaderMap {
    let mut headers = reqwest::header::HeaderMap::new();
    for (key, value) in &platform.headers {
        let value = substitute_variables(value, vars);
        if let (Ok(header_name), Ok(header_value)) = (
            reqwest::header::HeaderName::from_bytes(key.as_bytes()),
            reqwest::header::HeaderValue::from_str(&value),
        ) {
            headers.insert(header_name, header_value);
        }
    }
    headers
}

/// Builds the request URLs for an endpoint. Absolute endpoints are used as-is;
/// relative endpoints are tried on `base_url` first, then each fallback.
fn endpoint_urls(url: &str, platform: &PlatformConfig) -> Vec<String> {
    if url.starts_with("http://") || url.starts_with("https://") {
        return vec![url.to_string()];
    }

    let mut urls = vec![format!("{}{}", platform.base_url, url)];
    if let Some(fallbacks) = &platform.fallback_base_urls {
        urls.extend(fallbacks.iter().map(|base| format!("{}{}", base, url)));
    }
    urls
}

/// Fetch helper for a single resolved URL. When `has_fallback` is set, a
/// failed request is returned immediately so the caller can try the next base
/// URL instead of retrying a blocked host.
async fn fetch_endpoint(
    client: &Client,
    full_url: &str,
    max_retries: usize,
    initial_delay: f64,
    has_fallback: bool,
) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
    let mut retry_count = 0;
    let mut delay = if initial_delay.is_finite() && initial_delay >= 0.0 {
        initial_delay.min(300.0)
    } else {
        1.0
    };
    loop {
        let response_result = client.get(full_url).send().await;
        let response = match response_result {
            Ok(r) => r,
            Err(e) => {
                if has_fallback || retry_count >= max_retries {
                    return Err(e.into());
                }
                retry_count += 1;
                sleep(Duration::from_secs_f64(delay)).await;
                delay = (delay * 2.0).min(300.0);
                continue;
            }
        };
        let status = response.status();
        if status == 429 {
            if has_fallback || retry_count >= max_retries {
                return Err(format!("HTTP 429 on {full_url}").into());
            }
            retry_count += 1;
            let retry_after = response
                .headers()
                .get("retry-after")
                .and_then(|h| h.to_str().ok())
                .and_then(|s| s.trim().parse::<f64>().ok())
                .filter(|seconds| seconds.is_finite() && *seconds >= 0.0)
                .unwrap_or(delay);
            sleep(Duration::from_secs_f64(retry_after.min(300.0))).await;
            delay = (delay * 2.0).min(300.0);
            continue;
        }

        if !status.is_success() {
            let body = response.text().await.unwrap_or_default();
            let trimmed = body.chars().take(500).collect::<String>();
            let retryable =
                status.is_server_error() || status == reqwest::StatusCode::REQUEST_TIMEOUT;
            if has_fallback || !retryable || retry_count >= max_retries {
                return Err(format!("HTTP {status} on {full_url}: {trimmed}").into());
            }
            retry_count += 1;
            sleep(Duration::from_secs_f64(delay)).await;
            delay = (delay * 2.0).min(300.0);
            continue;
        }

        match response.json::<Value>().await {
            Ok(json) => return Ok(json),
            Err(error) => {
                if has_fallback || retry_count >= max_retries {
                    return Err(format!("Invalid JSON from {full_url}: {error}").into());
                }
                retry_count += 1;
                sleep(Duration::from_secs_f64(delay)).await;
                delay = (delay * 2.0).min(300.0);
                continue;
            }
        }
    }
}

/// Generic HTTP GET with retry logic, driven by the provided `PlatformConfig`.
///
/// If `url` starts with `http://` or `https://` it is used as-is; otherwise
/// it is appended to `platform.base_url` and each of
/// `platform.fallback_base_urls`. Respects `Retry-After` headers on 429
/// responses and applies exponential back-off on other errors.
#[allow(dead_code)]
pub async fn fetch_with_platform(
    url: &str,
    platform: &PlatformConfig,
    token: &str,
    max_retries: usize,
    initial_delay: f64,
) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
    let mut vars: HashMap<String, String> = HashMap::new();
    vars.insert("token".to_string(), token.to_string());
    fetch_with_platform_vars(url, platform, &vars, max_retries, initial_delay).await
}

async fn fetch_with_platform_vars(
    url: &str,
    platform: &PlatformConfig,
    vars: &HashMap<String, String>,
    max_retries: usize,
    initial_delay: f64,
) -> Result<Value, Box<dyn std::error::Error + Send + Sync>> {
    let headers = build_headers(platform, vars);
    let client = Client::builder()
        .default_headers(headers)
        .timeout(PLATFORM_REQUEST_TIMEOUT)
        .connect_timeout(PLATFORM_CONNECT_TIMEOUT)
        .build()?;

    let urls = endpoint_urls(url, platform);
    let mut last_error: Option<Box<dyn std::error::Error + Send + Sync>> = None;

    for (index, full_url) in urls.iter().enumerate() {
        let has_fallback = index + 1 < urls.len();
        match fetch_endpoint(&client, full_url, max_retries, initial_delay, has_fallback).await {
            Ok(json) => return Ok(json),
            Err(error) => last_error = Some(error),
        }
    }

    Err(last_error.unwrap_or_else(|| "no endpoint URL to fetch".into()))
}

/// Executes the platform's fetch pipeline for a given username.
///
/// Steps are run in sequence. The variable map starts with `username` and
/// grows with each step's `extract` entries. `{variable}` placeholders in
/// endpoint templates are substituted before each request is made. An endpoint
/// that uses a placeholder no earlier step declares is an error. If a placeholder
/// was declared by an earlier step's `extract` but the response did not provide
/// a value, the stream is reported as [`PipelineOutcome::Offline`].
///
/// If a step's `live_check` condition fails against the response JSON the
/// function returns [`PipelineOutcome::Offline`] immediately. If all steps
/// complete the function returns [`PipelineOutcome::Live`] with the full
/// variable map.
pub async fn run_pipeline(
    username: &str,
    platform: &PlatformConfig,
    token: &str,
) -> Result<PipelineOutcome, Box<dyn std::error::Error + Send + Sync>> {
    let (outcome, _) = run_pipeline_internal(username, platform, token, false).await?;
    Ok(outcome)
}

pub async fn run_pipeline_debug(
    username: &str,
    platform: &PlatformConfig,
    token: &str,
) -> Result<(PipelineOutcome, PipelineDebugReport), Box<dyn std::error::Error + Send + Sync>> {
    let (outcome, report) = run_pipeline_internal(username, platform, token, true).await?;
    Ok((
        outcome,
        report.expect("debug report is always collected in debug mode"),
    ))
}

async fn run_pipeline_internal(
    username: &str,
    platform: &PlatformConfig,
    token: &str,
    collect_debug: bool,
) -> Result<(PipelineOutcome, Option<PipelineDebugReport>), Box<dyn std::error::Error + Send + Sync>>
{
    let mut vars: HashMap<String, String> = HashMap::new();
    vars.insert("username".to_string(), username.to_string());
    if !token.is_empty() {
        vars.insert("token".to_string(), token.to_string());
    }
    let mut debug_steps = Vec::new();
    let mut declared_vars: HashSet<String> = HashSet::new();

    for (index, step) in platform.steps.iter().enumerate() {
        let endpoint = match resolve_endpoint(&step.endpoint, &vars, &declared_vars) {
            EndpointResolution::Resolved(endpoint) => endpoint,
            EndpointResolution::MissingExtract => {
                return Ok((
                    PipelineOutcome::Offline,
                    collect_debug.then_some(PipelineDebugReport {
                        steps: debug_steps,
                        final_vars: vars,
                        offline_at_step: Some(index + 1),
                    }),
                ));
            }
            EndpointResolution::Invalid(endpoint) => {
                return Err(format!(
                    "Step {} endpoint contains an unresolved variable after substitution: {}",
                    index + 1,
                    endpoint
                )
                .into());
            }
        };

        let data = fetch_with_platform_vars(&endpoint, platform, &vars, 5, 1.0).await?;
        let live_check_debug = step
            .live_check
            .as_ref()
            .map(|live_check| PipelineDebugLiveCheck {
                config: serde_json::to_value(live_check).unwrap_or(Value::Null),
                actual_value: live_check_actual_value(live_check, &data),
                matched: live_check.matches(&data),
            });

        // Evaluate the live_check condition if present.
        if let Some(debug) = &live_check_debug
            && !debug.matched
        {
            if collect_debug {
                debug_steps.push(PipelineDebugStep {
                    step_number: index + 1,
                    endpoint_template: step.endpoint.clone(),
                    resolved_endpoint: endpoint,
                    response: data,
                    live_check: live_check_debug,
                    extracted_vars: HashMap::new(),
                    vars_after_step: vars.clone(),
                });
            }
            return Ok((
                PipelineOutcome::Offline,
                collect_debug.then_some(PipelineDebugReport {
                    steps: debug_steps,
                    final_vars: vars,
                    offline_at_step: Some(index + 1),
                }),
            ));
        }

        // Extract variables from the response.
        let extracted_vars = extract_step_variables(step, &data, &mut vars);
        declared_vars.extend(step.extract.keys().cloned());

        if collect_debug {
            debug_steps.push(PipelineDebugStep {
                step_number: index + 1,
                endpoint_template: step.endpoint.clone(),
                resolved_endpoint: endpoint,
                response: data,
                live_check: live_check_debug,
                extracted_vars,
                vars_after_step: vars.clone(),
            });
        }

        if index + 1 < platform.steps.len() {
            let delay = Config::get().get_step_delay();
            if !delay.is_zero() {
                sleep(delay).await;
            }
        }
    }

    Ok((
        PipelineOutcome::Live(vars.clone()),
        collect_debug.then_some(PipelineDebugReport {
            steps: debug_steps,
            final_vars: vars,
            offline_at_step: None,
        }),
    ))
}

/// Converts a JSON value to a `String` for use as a pipeline variable.
///
/// Accepts plain strings and all numeric types. Returns `None` for objects,
/// arrays, booleans, and null (which are not useful as template variables).
fn json_value_to_string(v: &Value) -> Option<String> {
    if let Some(s) = v.as_str() {
        if s.trim().is_empty() {
            return None;
        }
        return Some(s.to_string());
    }
    if v.is_number() {
        return Some(v.to_string());
    }
    None
}

fn live_check_actual_value(live_check: &LiveCheck, response: &Value) -> Option<Value> {
    match live_check {
        LiveCheck::Path(path) => extract_json_value(response, path).cloned(),
        LiveCheck::Condition(condition) => extract_json_value(response, &condition.path).cloned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::platform::PlatformConfig;
    use std::collections::HashMap;

    #[test]
    fn test_build_headers_substitution() {
        let mut headers = HashMap::new();
        headers.insert("Authorization".to_string(), "Bearer {token}".to_string());
        headers.insert("X-User".to_string(), "{username}".to_string());

        let platform = PlatformConfig {
            id: "p1".to_string(),
            name: "P1".to_string(),
            icon: None,
            base_url: "https://example.com/".to_string(),
            fallback_base_urls: None,
            token_name: None,
            headers,
            steps: Vec::new(),
            source_url: None,
            version: "1.0.0".to_string(),
            stream_recorder_version: None,
            title_clean_regex: None,
        };

        let mut vars = HashMap::new();
        vars.insert("token".to_string(), "tok-123".to_string());
        vars.insert("username".to_string(), "alice".to_string());

        let header_map = build_headers(&platform, &vars);
        assert_eq!(
            header_map.get("Authorization").unwrap().to_str().unwrap(),
            "Bearer tok-123"
        );
        assert_eq!(header_map.get("X-User").unwrap().to_str().unwrap(), "alice");
    }

    #[test]
    fn test_build_headers_unknown_placeholder_left_intact() {
        let mut headers = HashMap::new();
        headers.insert("X-Custom".to_string(), "Value {missing}".to_string());

        let platform = PlatformConfig {
            id: "p2".to_string(),
            name: "P2".to_string(),
            icon: None,
            base_url: "https://example.com/".to_string(),
            fallback_base_urls: None,
            token_name: None,
            headers,
            steps: Vec::new(),
            source_url: None,
            version: "1.0.0".to_string(),
            stream_recorder_version: None,
            title_clean_regex: None,
        };

        let vars: HashMap<String, String> = HashMap::new();
        let header_map = build_headers(&platform, &vars);
        assert_eq!(
            header_map.get("X-Custom").unwrap().to_str().unwrap(),
            "Value {missing}"
        );
    }

    #[test]
    fn test_endpoint_urls_uses_base_then_fallbacks() {
        let platform = PlatformConfig {
            id: "p3".to_string(),
            name: "P3".to_string(),
            icon: None,
            base_url: "https://primary.example/api/".to_string(),
            fallback_base_urls: Some(vec![
                "https://mirror.example/api/".to_string(),
                "https://backup.example/api/".to_string(),
            ]),
            token_name: None,
            headers: HashMap::new(),
            steps: Vec::new(),
            source_url: None,
            version: "1.0.0".to_string(),
            stream_recorder_version: None,
            title_clean_regex: None,
        };

        assert_eq!(
            endpoint_urls("streams/123", &platform),
            vec![
                "https://primary.example/api/streams/123",
                "https://mirror.example/api/streams/123",
                "https://backup.example/api/streams/123",
            ]
        );
    }

    #[test]
    fn test_endpoint_urls_keeps_absolute_endpoint() {
        let platform = PlatformConfig {
            id: "p4".to_string(),
            name: "P4".to_string(),
            icon: None,
            base_url: "https://primary.example/api/".to_string(),
            fallback_base_urls: Some(vec!["https://mirror.example/api/".to_string()]),
            token_name: None,
            headers: HashMap::new(),
            steps: Vec::new(),
            source_url: None,
            version: "1.0.0".to_string(),
            stream_recorder_version: None,
            title_clean_regex: None,
        };

        assert_eq!(
            endpoint_urls("https://cdn.example/playlist.m3u8", &platform),
            vec!["https://cdn.example/playlist.m3u8"]
        );
    }

    #[test]
    fn test_resolve_extract_value_prefers_json_path() {
        let data = serde_json::json!({"template_{username}": "from-json"});
        let mut vars = HashMap::new();
        vars.insert("username".to_string(), "alice".to_string());

        assert_eq!(
            resolve_extract_value("template_{username}", &data, &vars),
            Some("from-json".to_string())
        );
    }

    #[test]
    fn test_resolve_extract_value_renders_template_when_path_is_missing() {
        let data = serde_json::json!({"cam": {"streamName": "123"}});
        let mut vars = HashMap::new();
        vars.insert("stream_name".to_string(), "123".to_string());

        assert_eq!(
            resolve_extract_value(
                "https://cdn.example/hls/{stream_name}/master/{stream_name}.m3u8",
                &data,
                &vars
            ),
            Some("https://cdn.example/hls/123/master/123.m3u8".to_string())
        );
    }

    #[test]
    fn test_resolve_extract_value_skips_template_with_unknown_variable() {
        let data = serde_json::json!({});
        let vars: HashMap<String, String> = HashMap::new();

        assert_eq!(
            resolve_extract_value("https://cdn.example/{stream_name}.m3u8", &data, &vars),
            None
        );
    }

    #[test]
    fn test_resolve_extract_value_missing_path_without_placeholder_returns_none() {
        let data = serde_json::json!({});
        let vars: HashMap<String, String> = HashMap::new();

        assert_eq!(
            resolve_extract_value("data.playback_url", &data, &vars),
            None
        );
    }

    #[test]
    fn test_json_value_to_string_rejects_empty_string() {
        assert_eq!(json_value_to_string(&serde_json::json!("")), None);
        assert_eq!(json_value_to_string(&serde_json::json!("   ")), None);
        assert_eq!(
            json_value_to_string(&serde_json::json!("value")),
            Some("value".to_string())
        );
    }

    #[tokio::test]
    async fn test_run_pipeline_rejects_unresolved_endpoint_placeholder() {
        let platform = PlatformConfig {
            id: "p5".to_string(),
            name: "P5".to_string(),
            icon: None,
            base_url: "https://example.com/api/".to_string(),
            fallback_base_urls: None,
            token_name: None,
            headers: HashMap::new(),
            steps: vec![PipelineStep {
                endpoint: "streams/{missing_id}".to_string(),
                live_check: None,
                extract: HashMap::new(),
            }],
            source_url: None,
            version: "1.0.0".to_string(),
            stream_recorder_version: None,
            title_clean_regex: None,
        };

        let error = run_pipeline("alice", &platform, "token")
            .await
            .expect_err("unresolved placeholder should fail before making a request")
            .to_string();
        assert!(error.contains("unresolved variable"), "got: {error}");
        assert!(error.contains("missing_id"), "got: {error}");
    }

    #[test]
    fn test_resolve_endpoint_treats_missing_declared_extract_as_missing() {
        let vars = HashMap::from([("username".to_string(), "Shiranii".to_string())]);
        let declared = HashSet::from(["user_id".to_string()]);

        assert!(matches!(
            resolve_endpoint(
                "streaming/channel/{user_id}?ngsw-bypass=true",
                &vars,
                &declared
            ),
            EndpointResolution::MissingExtract
        ));
    }

    #[test]
    fn test_resolve_endpoint_rejects_undeclared_placeholder() {
        let vars = HashMap::new();
        let declared = HashSet::new();

        assert!(matches!(
            resolve_endpoint("streams/{missing_id}", &vars, &declared),
            EndpointResolution::Invalid(endpoint) if endpoint.contains("missing_id")
        ));
    }

    #[test]
    fn test_resolve_endpoint_substitutes_known_variable() {
        let vars = HashMap::from([("username".to_string(), "Shiranii".to_string())]);
        let declared = HashSet::new();

        assert!(matches!(
            resolve_endpoint("account?usernames={username}", &vars, &declared),
            EndpointResolution::Resolved(endpoint) if endpoint == "account?usernames=Shiranii"
        ));
    }

    #[tokio::test]
    async fn test_run_pipeline_returns_offline_when_extract_missing() {
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind local test server");
        let address = listener.local_addr().expect("read local address");
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept request");
            let mut request = [0u8; 1024];
            let _ = stream.read(&mut request);
            let body = r#"{"success":true,"response":[]}"#;
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            stream
                .write_all(response.as_bytes())
                .expect("write response");
        });

        let mut extract = HashMap::new();
        extract.insert("user_id".to_string(), "response[0].id".to_string());
        let platform = PlatformConfig {
            id: "fansly".to_string(),
            name: "Fansly".to_string(),
            icon: None,
            base_url: format!("http://{address}/"),
            fallback_base_urls: None,
            token_name: None,
            headers: HashMap::new(),
            steps: vec![
                PipelineStep {
                    endpoint: "account?usernames={username}".to_string(),
                    live_check: None,
                    extract,
                },
                PipelineStep {
                    endpoint: "streaming/channel/{user_id}".to_string(),
                    live_check: Some(LiveCheck::Path("response.stream.playbackUrl".to_string())),
                    extract: HashMap::new(),
                },
            ],
            source_url: None,
            version: "1.0.0".to_string(),
            stream_recorder_version: None,
            title_clean_regex: None,
        };

        let outcome = run_pipeline("Shiranii", &platform, "")
            .await
            .expect("missing extracted variable should produce offline state");
        server.join().expect("local test server should exit");

        assert!(matches!(outcome, PipelineOutcome::Offline));
    }

    #[test]
    fn test_extract_step_variables_resolves_templates_after_paths() {
        let mut extract = HashMap::new();
        extract.insert("stream_name".to_string(), "cam.streamName".to_string());
        extract.insert(
            "playback_url".to_string(),
            "https://cdn.example/{stream_name}.m3u8".to_string(),
        );
        let step = PipelineStep {
            endpoint: String::new(),
            live_check: None,
            extract,
        };
        let data = serde_json::json!({"cam": {"streamName": "123"}});
        let mut vars = HashMap::new();

        let extracted = extract_step_variables(&step, &data, &mut vars);

        assert_eq!(
            extracted.get("playback_url").map(String::as_str),
            Some("https://cdn.example/123.m3u8")
        );
        assert_eq!(vars.get("stream_name").map(String::as_str), Some("123"));
    }
}
