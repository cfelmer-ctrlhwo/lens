//! codex.rs - Lens adapter for Codex CLI session logs.
//!
//! Parses `~/.codex/sessions/**/*.{jsonl,json}` into agent-activity.v1 events.

use crate::adapters::claude_code::{Adapter, ParseResult};
use crate::agent_activity::{AgentActivityEvent, CostSource, EventStatus, EventType};
use crate::event_id::derive_event_id;
use crate::pricing::PricingTable;
use crate::project_resolver::ProjectResolver;
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::collections::HashSet;
use std::path::Path;
use std::sync::{Arc, RwLock};

const SUMMARY_TRUNCATE_CHARS: usize = 300;

/// Codex CLI session adapter.
///
/// Holds its `ProjectResolver` and `PricingTable` behind `Arc<RwLock<>>` so
/// the YAML hot-reload watcher (lib.rs) can swap them at runtime. `parse()`
/// snapshots both via `clone()` at entry — locks are released before parsing
/// begins, so the watcher's write lock never blocks file ingestion.
pub struct CodexAdapter {
    project_resolver: Arc<RwLock<ProjectResolver>>,
    pricing: Arc<RwLock<PricingTable>>,
}

impl CodexAdapter {
    /// Construct with owned values. Wraps each in its own `Arc<RwLock<>>`.
    /// Use this in tests or when no sharing is needed.
    pub fn new(project_resolver: ProjectResolver, pricing: PricingTable) -> Self {
        Self {
            project_resolver: Arc::new(RwLock::new(project_resolver)),
            pricing: Arc::new(RwLock::new(pricing)),
        }
    }

    /// Construct from pre-shared `Arc<RwLock<>>` handles. Use this in
    /// production so both adapters AND the watcher share the same instances.
    pub fn with_shared(
        project_resolver: Arc<RwLock<ProjectResolver>>,
        pricing: Arc<RwLock<PricingTable>>,
    ) -> Self {
        Self { project_resolver, pricing }
    }

    fn resolver_snapshot(&self) -> ProjectResolver {
        self.project_resolver
            .read()
            .expect("project_resolver lock poisoned")
            .clone()
    }

    fn pricing_snapshot(&self) -> PricingTable {
        self.pricing
            .read()
            .expect("pricing lock poisoned")
            .clone()
    }
}

impl Adapter for CodexAdapter {
    fn tool_name(&self) -> &'static str {
        "codex-cli"
    }

    fn handles_path(&self, source_path: &Path) -> bool {
        source_path
            .to_string_lossy()
            .contains("/.codex/sessions/")
    }

    fn parse(&self, source_path: &Path) -> Vec<ParseResult> {
        let raw = match std::fs::read_to_string(source_path) {
            Ok(s) => s,
            Err(e) => {
                return vec![ParseResult::Fatal {
                    source_path: source_path.to_path_buf(),
                    reason: format!("IO error reading source: {}", e),
                }];
            }
        };

        let mut warnings = Vec::new();
        let entries = match parse_entries(source_path, &raw, &mut warnings) {
            Ok(entries) => entries,
            Err(reason) => {
                return vec![ParseResult::Fatal {
                    source_path: source_path.to_path_buf(),
                    reason,
                }];
            }
        };

        if entries.is_empty() {
            return vec![ParseResult::Fatal {
                source_path: source_path.to_path_buf(),
                reason: "No parseable entries in Codex session file".into(),
            }];
        }

        let session_id = match source_path.file_stem().and_then(|s| s.to_str()) {
            Some(s) if !s.is_empty() => s.to_string(),
            _ => {
                return vec![ParseResult::Fatal {
                    source_path: source_path.to_path_buf(),
                    reason: "Cannot derive session_id from filename".into(),
                }];
            }
        };

        vec![self.aggregate(&entries, &session_id, source_path, warnings)]
    }
}

impl CodexAdapter {
    fn aggregate(
        &self,
        entries: &[Value],
        session_id: &str,
        source_path: &Path,
        mut warnings: Vec<String>,
    ) -> ParseResult {
        let mut timestamps = Vec::new();
        for entry in entries {
            if let Some(ts) = entry_timestamp(entry) {
                if let Ok(dt) = parse_iso_timestamp(ts) {
                    timestamps.push(dt);
                }
            }
        }

        if timestamps.is_empty() {
            return ParseResult::Fatal {
                source_path: source_path.to_path_buf(),
                reason: "No parseable timestamps in any entry".into(),
            };
        }
        let started_at = *timestamps.iter().min().unwrap();
        let ended_at = *timestamps.iter().max().unwrap();

        let cwd = entries.iter().find_map(|entry| {
            payload(entry)
                .and_then(|p| p.get("cwd"))
                .and_then(|c| c.as_str())
                .filter(|s| !s.is_empty())
                .map(String::from)
        });
        // Snapshot resolver ONCE; lock released immediately.
        let resolver = self.resolver_snapshot();
        let project = Some(
            cwd.as_deref()
                .map(|c| resolver.resolve(c))
                .unwrap_or_else(|| resolver.fallback().to_string()),
        );

        let model = entries.iter().find_map(|entry| {
            let p = payload(entry)?;
            p.get("model")
                .and_then(|m| m.as_str())
                .or_else(|| p.get("config")?.get("model")?.as_str())
                .filter(|s| !s.is_empty())
                .map(String::from)
        });

        // Token extraction — two Codex formats supported:
        //
        // MODERN (Codex >= ~0.110): `event_msg` entries with payload.type ==
        // "token_count" carry the cumulative session totals at
        // payload.info.total_token_usage.{input_tokens, output_tokens}. Multiple
        // token_count entries appear per session — the LAST one is the final
        // cumulative total. Do NOT sum them (that would double-count).
        //
        // LEGACY (older Codex): per-assistant-message payload.usage.{input_tokens,
        // output_tokens}. Summed across all assistant entries, deduped by
        // payload.id.
        //
        // Strategy: scan for modern token_count entries first. If found, use the
        // LAST (highest cumulative) value. Otherwise fall back to legacy summing.
        let mut modern_tokens_in: u64 = 0;
        let mut modern_tokens_out: u64 = 0;
        let mut found_modern = false;
        for entry in entries {
            let p = match payload(entry) {
                Some(p) => p,
                None => continue,
            };
            if p.get("type").and_then(|t| t.as_str()) != Some("token_count") {
                continue;
            }
            let Some(total) = p.get("info").and_then(|i| i.get("total_token_usage")) else {
                continue;
            };
            let ti = total
                .get("input_tokens")
                .and_then(|n| n.as_u64())
                .unwrap_or(0);
            let to = total
                .get("output_tokens")
                .and_then(|n| n.as_u64())
                .unwrap_or(0);
            // Overwrite (cumulative), not add. The last token_count event in
            // the session carries the final total.
            modern_tokens_in = ti;
            modern_tokens_out = to;
            if ti > 0 || to > 0 {
                found_modern = true;
            }
        }

        let (tokens_in, tokens_out) = if found_modern {
            (modern_tokens_in, modern_tokens_out)
        } else {
            // Legacy format: per-assistant-message payload.usage, deduped by id.
            let mut seen_payload_ids: HashSet<String> = HashSet::new();
            let mut legacy_in: u64 = 0;
            let mut legacy_out: u64 = 0;
            for entry in entries {
                let p = match payload(entry) {
                    Some(p) => p,
                    None => continue,
                };
                if !p.get("usage").is_some_and(|u| u.is_object()) {
                    continue;
                }
                if let Some(id) = p.get("id").and_then(|i| i.as_str()).filter(|s| !s.is_empty()) {
                    if !seen_payload_ids.insert(id.to_string()) {
                        continue;
                    }
                }
                if let Some(usage) = p.get("usage") {
                    legacy_in += usage
                        .get("input_tokens")
                        .and_then(|t| t.as_u64())
                        .unwrap_or(0);
                    legacy_out += usage
                        .get("output_tokens")
                        .and_then(|t| t.as_u64())
                        .unwrap_or(0);
                }
            }
            (legacy_in, legacy_out)
        };

        let first_prompt = entries
            .iter()
            .find_map(|entry| {
                let p = payload(entry)?;
                if p.get("role").and_then(|r| r.as_str()) == Some("user") {
                    extract_text(p).map(|s| truncate(&s, SUMMARY_TRUNCATE_CHARS))
                } else {
                    None
                }
            });

        let error_message = entries.iter().find_map(|entry| {
            let p = payload(entry)?;
            payload_error_text(p)
        });
        let has_error_event = entries.iter().any(|entry| {
            payload(entry)
                .and_then(|p| p.get("event_type"))
                .and_then(|e| e.as_str())
                == Some("error")
        });
        let status = if error_message.is_some() || has_error_event {
            EventStatus::Failure
        } else {
            EventStatus::Success
        };
        let event_type = match status {
            EventStatus::Failure => EventType::SessionFailed,
            _ => EventType::SessionCompleted,
        };

        let pricing = self.pricing_snapshot();
        let (cost, cost_source) = match (&model, tokens_in, tokens_out) {
            (Some(m), ti, to) if ti > 0 || to > 0 => (
                pricing.lookup_cost(infer_provider(m), m, ti, to),
                Some(CostSource::LogParse),
            ),
            (None, _, _) => {
                warnings.push("Cost not computed: no model identified in any Codex entry".into());
                (None, Some(CostSource::None))
            }
            _ => {
                warnings.push("Cost not computed: zero tokens reported".into());
                (None, Some(CostSource::None))
            }
        };

        let event_id = derive_event_id("codex-cli", session_id, started_at);
        let tokens_total = if tokens_in + tokens_out > 0 {
            Some(tokens_in + tokens_out)
        } else {
            None
        };

        let mut extra = serde_json::Map::new();
        extra.insert(
            "gen_ai.conversation.id".into(),
            Value::String(session_id.to_string()),
        );
        extra.insert("gen_ai.system".into(), Value::String("openai".into()));
        if let Some(m) = &model {
            extra.insert("gen_ai.request.model".into(), Value::String(m.clone()));
        }
        if tokens_in > 0 {
            extra.insert(
                "gen_ai.usage.input_tokens".into(),
                Value::Number(tokens_in.into()),
            );
        }
        if tokens_out > 0 {
            extra.insert(
                "gen_ai.usage.output_tokens".into(),
                Value::Number(tokens_out.into()),
            );
        }

        // Provenance: extract Codex session_meta to surface where the session
        // came from. Codex CLI tags each session with one of:
        //   - "Codex Desktop" / source=vscode  → direct user interaction
        //   - "codex_vscode"                   → VS Code extension
        //   - "codex_exec"   / source=exec     → spawned via `codex exec` shell
        //                                         command (typically by Claude
        //                                         Code or scripts, but could be
        //                                         any parent process)
        // We expose the raw originator so the UI can render "codex-cli (via
        // claude-code)" annotations and keep dual-charge cost accounting clear:
        // when Claude Code orchestrates Codex, BOTH the Claude session and the
        // Codex session are real API charges and both belong on the timeline.
        if let Some((originator, source, cli_version)) = extract_session_meta(entries) {
            extra.insert("codex.originator".into(), Value::String(originator.clone()));
            if let Some(s) = source {
                extra.insert("codex.source".into(), Value::String(s));
            }
            if let Some(v) = cli_version {
                extra.insert("codex.cli_version".into(), Value::String(v));
            }
            // Mark shell-spawned sessions so the UI can render the "via X"
            // annotation without re-parsing originator semantics every render.
            if originator == "codex_exec" {
                extra.insert("codex.spawned_via_shell".into(), Value::Bool(true));
            }
        }

        let event = AgentActivityEvent {
            schema_version: "0.1.1".into(),
            event_id,
            tool: "codex-cli".into(),
            tool_version: None,
            event_type,
            started_at,
            ended_at: Some(ended_at),
            status,
            session_id: Some(session_id.to_string()),
            project,
            cwd,
            model,
            provider: Some("openai".into()),
            tokens_in: if tokens_in > 0 { Some(tokens_in) } else { None },
            tokens_out: if tokens_out > 0 { Some(tokens_out) } else { None },
            tokens_total,
            cost_usd_estimated: cost,
            cost_source,
            artifacts: None,
            error_message,
            summary: first_prompt,
            tags: None,
            raw_ref: Some(source_path.display().to_string()),
            extra: Some(Value::Object(extra)),
        };

        if warnings.is_empty() {
            ParseResult::Ok(event)
        } else {
            ParseResult::Recoverable { event, warnings }
        }
    }
}

fn parse_entries(
    source_path: &Path,
    raw: &str,
    warnings: &mut Vec<String>,
) -> Result<Vec<Value>, String> {
    if raw.trim().is_empty() {
        return Ok(Vec::new());
    }

    match source_path.extension().and_then(|e| e.to_str()) {
        Some("jsonl") => Ok(parse_jsonl_with_recovery(raw)),
        Some("json") => parse_json_file(raw, warnings),
        Some(other) => Err(format!("Unsupported Codex session extension: {}", other)),
        None => Err("Unsupported Codex session file without extension".into()),
    }
}

fn parse_json_file(raw: &str, warnings: &mut Vec<String>) -> Result<Vec<Value>, String> {
    let root = serde_json::from_str::<Value>(raw)
        .map_err(|e| format!("JSON parse error in Codex session file: {}", e))?;
    match root {
        Value::Object(mut obj) => match obj.remove("entries") {
            Some(Value::Array(entries)) => Ok(entries),
            Some(other) => {
                warnings.push(format!(
                    "Expected JSON .entries to be an array, got {}",
                    value_kind(&other)
                ));
                Ok(vec![Value::Object(obj)])
            }
            None => {
                warnings.push("JSON session did not contain entries array; treating root as one entry".into());
                Ok(vec![Value::Object(obj)])
            }
        },
        Value::Array(entries) => Ok(entries),
        other => {
            warnings.push(format!(
                "Unexpected JSON session root {}; treating root as one entry",
                value_kind(&other)
            ));
            Ok(vec![other])
        }
    }
}

fn parse_jsonl_with_recovery(raw: &str) -> Vec<Value> {
    let mut entries = Vec::new();
    for line in raw.lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        match serde_json::from_str::<Value>(line) {
            Ok(value) => entries.push(value),
            Err(_) => {
                let cleaned: String = line
                    .chars()
                    .filter(|c| !is_problematic_control(*c))
                    .collect();
                if let Ok(value) = serde_json::from_str::<Value>(&cleaned) {
                    entries.push(value);
                }
            }
        }
    }
    entries
}

fn is_problematic_control(c: char) -> bool {
    matches!(c as u32, 0x00..=0x08 | 0x0B | 0x0C | 0x0E..=0x1F)
}

/// Find the session_meta entry (Codex always emits one as the first record)
/// and pull out (originator, source, cli_version). Returns None if the file
/// has no session_meta entry — older Codex CLI versions may omit it, in which
/// case the event lands without provenance tags (degraded but not broken).
fn extract_session_meta(entries: &[Value]) -> Option<(String, Option<String>, Option<String>)> {
    for entry in entries {
        if entry.get("type").and_then(|t| t.as_str()) == Some("session_meta") {
            let p = entry.get("payload")?;
            let originator = p.get("originator").and_then(|v| v.as_str())?.to_string();
            let source = p.get("source").and_then(|v| v.as_str()).map(String::from);
            let cli_version = p
                .get("cli_version")
                .and_then(|v| v.as_str())
                .map(String::from);
            return Some((originator, source, cli_version));
        }
    }
    None
}

fn entry_timestamp(entry: &Value) -> Option<&str> {
    entry
        .get("timestamp")
        .and_then(|t| t.as_str())
        .or_else(|| payload(entry)?.get("timestamp")?.as_str())
}

fn payload(entry: &Value) -> Option<&Value> {
    entry.get("payload").or(Some(entry))
}

fn parse_iso_timestamp(s: &str) -> Result<DateTime<Utc>, chrono::ParseError> {
    DateTime::parse_from_rfc3339(s).map(|d| d.with_timezone(&Utc))
}

fn extract_text(value: &Value) -> Option<String> {
    for key in ["content", "text", "prompt"] {
        if let Some(text) = value.get(key).and_then(value_to_text) {
            return Some(text);
        }
    }
    value.get("message").and_then(value_to_text)
}

fn value_to_text(value: &Value) -> Option<String> {
    match value {
        Value::String(s) => Some(s.trim().to_string()).filter(|s| !s.is_empty()),
        Value::Array(arr) => arr.iter().find_map(|item| {
            item.get("text")
                .and_then(|t| t.as_str())
                .or_else(|| item.get("content").and_then(|t| t.as_str()))
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        }),
        Value::Object(obj) => obj
            .get("content")
            .and_then(value_to_text)
            .or_else(|| obj.get("text").and_then(value_to_text)),
        _ => None,
    }
}

fn payload_error_text(payload: &Value) -> Option<String> {
    payload
        .get("error")
        .and_then(value_to_text)
        .or_else(|| {
            if payload.get("event_type").and_then(|e| e.as_str()) == Some("error") {
                extract_text(payload)
            } else {
                None
            }
        })
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max).collect();
        out.push_str("...");
        out
    }
}

/// Infer the pricing provider from the model name.
///
/// Codex CLI can run models from multiple providers (OpenAI, Anthropic, etc.)
/// but the session log only records the model name, not the provider. We match
/// on well-known prefixes so `pricing.lookup_cost` hits the right provider row.
fn infer_provider(model: &str) -> &'static str {
    if model.starts_with("claude") {
        "anthropic"
    } else if model.starts_with("gpt") {
        "openai"
    } else if model.starts_with('o')
        && model.as_bytes().get(1).is_some_and(|b| b.is_ascii_digit())
    {
        // o3, o4-mini, etc.
        "openai"
    } else {
        "openai" // Codex CLI is OpenAI-first; safest fallback
    }
}

fn value_kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "boolean",
        Value::Number(_) => "number",
        Value::String(_) => "string",
        Value::Array(_) => "array",
        Value::Object(_) => "object",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_activity::{EventStatus, EventType};
    use std::path::{Path, PathBuf};

    fn test_adapter() -> CodexAdapter {
        CodexAdapter::new(ProjectResolver::empty(), PricingTable::empty())
    }

    fn write_fixture(dir: &tempfile::TempDir, name: &str, contents: &str) -> PathBuf {
        let path = dir.path().join(name);
        std::fs::write(&path, contents).unwrap();
        path
    }

    fn event_from(result: &ParseResult) -> &crate::agent_activity::AgentActivityEvent {
        match result {
            ParseResult::Ok(event) | ParseResult::Recoverable { event, .. } => event,
            r => panic!("expected event result, got: {:?}", r),
        }
    }

    fn valid_jsonl() -> String {
        [
            r#"{"timestamp":"2026-05-14T17:00:00Z","payload":{"id":"init","cwd":"/Users/clay/Projects/lens","model":"gpt-5.1-codex","event_type":"session_init"}}"#,
            r#"{"timestamp":"2026-05-14T17:00:03Z","payload":{"id":"u1","role":"user","content":"implement codex ingestion"}}"#,
            r#"{"timestamp":"2026-05-14T17:00:10Z","payload":{"id":"a1","role":"assistant","usage":{"input_tokens":1000,"output_tokens":250}}}"#,
            r#"{"timestamp":"2026-05-14T17:00:20Z","payload":{"id":"a2","role":"assistant","usage":{"input_tokens":500,"output_tokens":100}}}"#,
        ]
        .join("\n")
    }

    #[test]
    fn fatal_on_io_error() {
        let adapter = test_adapter();
        let results = adapter.parse(Path::new("/nonexistent/codex-session.jsonl"));
        assert_eq!(results.len(), 1);
        assert!(matches!(&results[0], ParseResult::Fatal { reason, .. } if reason.contains("IO error")));
    }

    #[test]
    fn fatal_on_empty_file() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_fixture(&dir, "empty.jsonl", "");
        let results = test_adapter().parse(&path);
        assert!(matches!(&results[0], ParseResult::Fatal { reason, .. } if reason.contains("No parseable entries")));
    }

    #[test]
    fn fatal_on_all_unparseable() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_fixture(&dir, "garbage.jsonl", "not json\nstill not json\n");
        let results = test_adapter().parse(&path);
        assert!(matches!(&results[0], ParseResult::Fatal { reason, .. } if reason.contains("No parseable entries")));
    }

    #[test]
    fn ok_on_valid_jsonl_fixture() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_fixture(&dir, "session-abc.jsonl", &valid_jsonl());
        let results = test_adapter().parse(&path);
        let event = event_from(&results[0]);
        assert_eq!(event.tool, "codex-cli");
        assert_eq!(event.session_id.as_deref(), Some("session-abc"));
        assert_eq!(event.status, EventStatus::Success);
        assert_eq!(event.event_type, EventType::SessionCompleted);
        assert_eq!(event.cwd.as_deref(), Some("/Users/clay/Projects/lens"));
        assert_eq!(event.project.as_deref(), Some("Uncategorized"));
        assert_eq!(event.model.as_deref(), Some("gpt-5.1-codex"));
        assert_eq!(event.provider.as_deref(), Some("openai"));
        assert_eq!(event.tokens_in, Some(1500));
        assert_eq!(event.tokens_out, Some(350));
        assert_eq!(event.tokens_total, Some(1850));
        assert_eq!(event.summary.as_deref(), Some("implement codex ingestion"));
        assert_eq!(
            event.extra.as_ref().and_then(|e| e.get("gen_ai.system")).and_then(|v| v.as_str()),
            Some("openai")
        );
        assert_eq!(
            event
                .extra
                .as_ref()
                .and_then(|e| e.get("gen_ai.request.model"))
                .and_then(|v| v.as_str()),
            Some("gpt-5.1-codex")
        );
    }

    #[test]
    fn ok_on_valid_single_json_fixture() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_fixture(
            &dir,
            "session-json.json",
            r#"{"entries":[
                {"timestamp":"2026-05-14T18:00:00Z","payload":{"id":"init","config":{"model":"gpt-5.1-codex"}}},
                {"timestamp":"2026-05-14T18:00:02Z","payload":{"id":"u1","role":"user","text":"summarize this repo"}},
                {"timestamp":"2026-05-14T18:00:04Z","payload":{"id":"a1","usage":{"input_tokens":25,"output_tokens":75}}}
            ]}"#,
        );
        let results = test_adapter().parse(&path);
        let event = event_from(&results[0]);
        assert_eq!(event.session_id.as_deref(), Some("session-json"));
        assert_eq!(event.model.as_deref(), Some("gpt-5.1-codex"));
        assert_eq!(event.tokens_in, Some(25));
        assert_eq!(event.tokens_out, Some(75));
        assert_eq!(event.summary.as_deref(), Some("summarize this repo"));
    }

    #[test]
    fn dedupe_by_payload_id() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_fixture(
            &dir,
            "dedupe.jsonl",
            &[
                r#"{"timestamp":"2026-05-14T17:00:00Z","payload":{"id":"u1","role":"user","content":"hi"}}"#,
                r#"{"timestamp":"2026-05-14T17:00:01Z","payload":{"id":"same","model":"gpt-5.1-codex","usage":{"input_tokens":10,"output_tokens":20}}}"#,
                r#"{"timestamp":"2026-05-14T17:00:02Z","payload":{"id":"same","model":"gpt-5.1-codex","usage":{"input_tokens":10,"output_tokens":20}}}"#,
            ]
            .join("\n"),
        );
        let results = test_adapter().parse(&path);
        let event = event_from(&results[0]);
        assert_eq!(event.tokens_in, Some(10));
        assert_eq!(event.tokens_out, Some(20));
    }

    #[test]
    fn cwd_extracted_from_nested_payload_not_top_level() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_fixture(
            &dir,
            "cwd.jsonl",
            r#"{"timestamp":"2026-05-14T17:00:00Z","cwd":"/wrong","payload":{"id":"u1","role":"user","cwd":"/right","content":"hi"}}"#,
        );
        let results = test_adapter().parse(&path);
        let event = event_from(&results[0]);
        assert_eq!(event.cwd.as_deref(), Some("/right"));
    }

    #[test]
    fn missing_cwd_still_produces_uncategorized_event() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_fixture(
            &dir,
            "missing-cwd.jsonl",
            r#"{"timestamp":"2026-05-14T17:00:00Z","payload":{"id":"u1","role":"user","content":"hi"}}"#,
        );
        let results = test_adapter().parse(&path);
        let event = event_from(&results[0]);
        assert_eq!(event.cwd, None);
        assert_eq!(event.project.as_deref(), Some("Uncategorized"));
    }

    #[test]
    fn status_failure_when_payload_error_present() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_fixture(
            &dir,
            "error.jsonl",
            &[
                r#"{"timestamp":"2026-05-14T17:00:00Z","payload":{"id":"u1","role":"user","content":"hi"}}"#,
                r#"{"timestamp":"2026-05-14T17:00:01Z","payload":{"id":"e1","error":"rate limit"}}"#,
            ]
            .join("\n"),
        );
        let results = test_adapter().parse(&path);
        let event = event_from(&results[0]);
        assert_eq!(event.status, EventStatus::Failure);
        assert_eq!(event.event_type, EventType::SessionFailed);
        assert_eq!(event.error_message.as_deref(), Some("rate limit"));
    }

    #[test]
    fn status_failure_when_payload_event_type_error() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_fixture(
            &dir,
            "event-type-error.jsonl",
            r#"{"timestamp":"2026-05-14T17:00:00Z","payload":{"id":"e1","event_type":"error","message":"boom"}}"#,
        );
        let results = test_adapter().parse(&path);
        let event = event_from(&results[0]);
        assert_eq!(event.status, EventStatus::Failure);
        assert_eq!(event.error_message.as_deref(), Some("boom"));
    }

    #[test]
    fn idempotent_event_id() {
        let dir = tempfile::tempdir().unwrap();
        let path = write_fixture(&dir, "same-id.jsonl", &valid_jsonl());
        let adapter = test_adapter();
        let first = adapter.parse(&path);
        let second = adapter.parse(&path);
        assert_eq!(event_from(&first[0]).event_id, event_from(&second[0]).event_id);
    }

    #[test]
    fn session_meta_codex_desktop_is_tagged_as_direct() {
        // A session_meta with originator=Codex Desktop should land originator
        // tags in extra and NOT set spawned_via_shell.
        let dir = tempfile::tempdir().unwrap();
        let path = write_fixture(
            &dir,
            "desktop.jsonl",
            &[
                r#"{"timestamp":"2026-05-16T20:47:46Z","type":"session_meta","payload":{"id":"019e","originator":"Codex Desktop","source":"vscode","cli_version":"0.131.0-alpha.9","cwd":"/Users/cfelmer/Documents/Playground"}}"#,
                r#"{"timestamp":"2026-05-16T20:47:50Z","payload":{"id":"u1","role":"user","content":"hello"}}"#,
                r#"{"timestamp":"2026-05-16T20:48:00Z","payload":{"id":"a1","role":"assistant","model":"gpt-5-codex","usage":{"input_tokens":10,"output_tokens":20}}}"#,
            ]
            .join("\n"),
        );
        let results = test_adapter().parse(&path);
        let event = event_from(&results[0]);
        let extra = event.extra.as_ref().expect("extra must be present");
        assert_eq!(
            extra.get("codex.originator").and_then(|v| v.as_str()),
            Some("Codex Desktop")
        );
        assert_eq!(
            extra.get("codex.source").and_then(|v| v.as_str()),
            Some("vscode")
        );
        assert_eq!(
            extra.get("codex.cli_version").and_then(|v| v.as_str()),
            Some("0.131.0-alpha.9")
        );
        assert!(
            extra.get("codex.spawned_via_shell").is_none(),
            "Desktop sessions must NOT be flagged as shell-spawned"
        );
    }

    #[test]
    fn session_meta_codex_exec_is_flagged_as_shell_spawned() {
        // originator=codex_exec means this session was started via `codex exec`
        // (typically by Claude Code or a script). Lens flags it so the UI can
        // annotate "via claude-code" / show dual-charge cost without losing
        // the underlying Codex API charge.
        let dir = tempfile::tempdir().unwrap();
        let path = write_fixture(
            &dir,
            "exec.jsonl",
            &[
                r#"{"timestamp":"2026-05-14T16:24:00Z","type":"session_meta","payload":{"id":"abc","originator":"codex_exec","source":"exec","cli_version":"0.125.0","cwd":"/Users/cfelmer/Projects/lens"}}"#,
                r#"{"timestamp":"2026-05-14T16:24:01Z","payload":{"id":"u1","role":"user","content":"review the codex adapter"}}"#,
                r#"{"timestamp":"2026-05-14T16:24:05Z","payload":{"id":"a1","role":"assistant","model":"gpt-5-codex","usage":{"input_tokens":50,"output_tokens":150}}}"#,
            ]
            .join("\n"),
        );
        let results = test_adapter().parse(&path);
        let event = event_from(&results[0]);
        let extra = event.extra.as_ref().expect("extra must be present");
        assert_eq!(
            extra.get("codex.originator").and_then(|v| v.as_str()),
            Some("codex_exec")
        );
        assert_eq!(
            extra.get("codex.spawned_via_shell").and_then(|v| v.as_bool()),
            Some(true),
            "codex_exec sessions MUST be flagged as shell-spawned"
        );
    }

    #[test]
    fn modern_codex_token_count_event_extracts_cumulative_totals() {
        // Modern Codex (>= ~0.110) emits multiple token_count events with
        // cumulative totals at payload.info.total_token_usage. We must take
        // the LAST value (highest), not sum them.
        let dir = tempfile::tempdir().unwrap();
        let path = write_fixture(
            &dir,
            "modern.jsonl",
            &[
                r#"{"timestamp":"2026-05-16T20:47:46Z","type":"session_meta","payload":{"id":"s","originator":"codex_exec","cli_version":"0.131.0","cwd":"/x"}}"#,
                // Intermediate token_count: 100 in / 50 out
                r#"{"timestamp":"2026-05-16T20:47:50Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":100,"output_tokens":50,"total_tokens":150}}}}"#,
                // Final cumulative: 500 in / 200 out — this is what we should record
                r#"{"timestamp":"2026-05-16T20:48:10Z","type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":{"input_tokens":500,"output_tokens":200,"total_tokens":700}}}}"#,
                // A user message so summary lookup works
                r#"{"timestamp":"2026-05-16T20:47:48Z","payload":{"role":"user","content":"test"}}"#,
                // An assistant message with model so cost lookup happens
                r#"{"timestamp":"2026-05-16T20:48:00Z","payload":{"id":"a1","role":"assistant","model":"gpt-5.4"}}"#,
            ]
            .join("\n"),
        );
        let results = test_adapter().parse(&path);
        let event = event_from(&results[0]);
        assert_eq!(event.tokens_in, Some(500), "must take LAST cumulative, not sum");
        assert_eq!(event.tokens_out, Some(200));
        assert_eq!(event.tokens_total, Some(700));
        assert_eq!(event.model.as_deref(), Some("gpt-5.4"));
    }

    #[test]
    fn legacy_codex_per_message_usage_still_works() {
        // Older Codex (legacy format) had per-assistant-message payload.usage.
        // The valid_jsonl() fixture uses this format. Confirm it still sums
        // correctly across assistant entries, deduped by id.
        let dir = tempfile::tempdir().unwrap();
        let path = write_fixture(&dir, "legacy.jsonl", &valid_jsonl());
        let results = test_adapter().parse(&path);
        let event = event_from(&results[0]);
        // valid_jsonl has a1 (1000+250) and a2 (500+100) = 1500+350
        assert_eq!(event.tokens_in, Some(1500));
        assert_eq!(event.tokens_out, Some(350));
    }

    #[test]
    fn missing_session_meta_does_not_panic_or_corrupt_event() {
        // Older Codex versions may omit session_meta. The event should still
        // ingest cleanly without provenance tags.
        let dir = tempfile::tempdir().unwrap();
        let path = write_fixture(&dir, "no-meta.jsonl", &valid_jsonl());
        let results = test_adapter().parse(&path);
        let event = event_from(&results[0]);
        let extra = event.extra.as_ref().expect("extra must still be present");
        assert!(
            extra.get("codex.originator").is_none(),
            "missing session_meta = no originator tag (expected)"
        );
        assert!(
            extra.get("codex.spawned_via_shell").is_none(),
            "missing session_meta = no shell-spawned flag"
        );
        // But the gen_ai.* tags MUST still be there
        assert!(extra.get("gen_ai.system").is_some());
    }

    #[test]
    fn infer_provider_claude_models() {
        assert_eq!(infer_provider("claude-sonnet-4-6"), "anthropic");
        assert_eq!(infer_provider("claude-3-opus"), "anthropic");
        assert_eq!(infer_provider("claude-haiku-4-5"), "anthropic");
    }

    #[test]
    fn infer_provider_gpt_models() {
        assert_eq!(infer_provider("gpt-4o"), "openai");
        assert_eq!(infer_provider("gpt-5.1-codex"), "openai");
    }

    #[test]
    fn infer_provider_o_series_models() {
        assert_eq!(infer_provider("o3"), "openai");
        assert_eq!(infer_provider("o4-mini"), "openai");
    }

    #[test]
    fn infer_provider_fallback() {
        assert_eq!(infer_provider("some-unknown-model"), "openai");
        assert_eq!(infer_provider("mistral-large"), "openai");
    }
}
