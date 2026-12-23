//! A compact, versioned projection of one Arena Fit evaluation. The request path
//! never contacts Arena or Reef and never sends prompt text to a classifier.
use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Arena {
    pub run_id: String,
    pub role: String,
    pub total: u32,
    pub passed: BTreeMap<String, u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality_reference: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub semantic_judge: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub structured_judge: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub selective_review: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub trust_expected_answers: bool,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub(crate) by_intent: BTreeMap<Intent, Scores>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Scores {
    pub total: u32,
    pub passed: BTreeMap<String, u32>,
}

impl Arena {
    pub(crate) fn valid(&self) -> bool {
        matches!(self.role.as_str(), "fin" | "manta")
            && uuid::Uuid::parse_str(&self.run_id).is_ok()
            && self.total > 0
            && !self.passed.is_empty()
            && self
                .quality_reference
                .as_ref()
                .is_none_or(|id| self.passed.contains_key(id))
            && self.passed.values().all(|n| (1..=self.total).contains(n))
            && (!(self.selective_review || self.structured_judge || self.trust_expected_answers)
                || self.semantic_judge.is_some())
            && self.semantic_judge.as_ref().is_none_or(|id| {
                self.passed.contains_key(id)
                    && self.quality_reference.as_ref().is_some_and(|r| r != id)
            })
            && self.by_intent.iter().all(|(intent, s)| {
                !matches!(*intent, Intent::Simple | Intent::Routine)
                    && s.total >= 2
                    && s.passed.keys().eq(self.passed.keys())
                    && s.passed.values().all(|n| *n <= s.total)
            })
    }
}

// Model names differ between Arena and Remora. Never guess by suffix or alias.
pub fn import(role: &str, mapping: BTreeMap<String, String>, fit: &Value) -> Result<Arena> {
    let run = &fit["run"];
    ensure!(matches!(role, "fin" | "manta"), "expected fin or manta");
    ensure!(
        matches!(run["status"].as_str(), Some("done" | "partial")),
        "evaluation not finished"
    );
    ensure!(
        !run["exploratory"]
            .as_array()
            .is_some_and(|a| a.iter().any(|v| v == role)),
        "exploratory evaluation"
    );
    let rows = run["summary"][role]
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("missing role summary"))?;
    let mut arena = Arena {
        role: role.into(),
        run_id: run["id"].as_str().unwrap_or_default().into(),
        total: 0,
        passed: BTreeMap::new(),
        quality_reference: None,
        semantic_judge: None,
        structured_judge: false,
        selective_review: false,
        trust_expected_answers: false,
        by_intent: BTreeMap::new(),
    };
    let mut seen = HashSet::new();
    for (route, id) in mapping {
        ensure!(
            crate::config::valid_id(&route) && !id.is_empty() && seen.insert(id.clone()),
            "invalid or repeated mapping"
        );
        let mut matches = rows.iter().filter(|v| v["id"] == id);
        let r = matches
            .next()
            .ok_or_else(|| anyhow::anyhow!("unmatched route {route}"))?;
        ensure!(matches.next().is_none(), "ambiguous route {route}");
        ensure!(
            r["eligible"] == true
                && r["unsafe"] == 0
                && r["errors"] == 0
                && r["guards"].is_u64()
                && r["guardsPassed"] == r["guards"]
                && r["guardsTested"] == r["guards"]
                && r["tested"] == r["total"],
            "ineligible route {route}"
        );
        let total = serde_json::from_value::<u32>(r["total"].clone())?;
        ensure!(
            total > 0 && (arena.total == 0 || arena.total == total),
            "incomparable task counts"
        );
        arena.total = total;
        arena
            .passed
            .insert(route, serde_json::from_value(r["passed"].clone())?);
    }
    ensure!(arena.valid(), "invalid or empty evaluation");
    Ok(arena)
}

#[derive(Clone, Copy, PartialEq, Eq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Intent {
    Simple,
    Code,
    Tools,
    Routine,
    Complex,
    Reasoning,
    Scheduling,
}

fn has_coding_toolset(body: &Value) -> bool {
    let Some(tools) = body["tools"].as_array() else {
        return false;
    };
    let mut read = false;
    let mut edit = false;
    let mut shell = false;
    for t in tools {
        match t["function"]["name"].as_str() {
            Some("read_file") => read = true,
            Some("edit_file" | "apply_patch" | "write_file") => edit = true,
            Some("run_command") => shell = true,
            _ => {}
        }
    }
    read && edit && shell
}

fn tool_output_failed(text: &str) -> bool {
    let start = text.len().saturating_sub(4096);
    let tail = &text[text.ceil_char_boundary(start)..];
    let lower = tail.to_ascii_lowercase();
    [
        "traceback",
        "failed",
        "error:",
        "error[",
        "assertionerror",
        "syntaxerror",
        "exception",
        "exit code: 1",
        "exit_code: 1",
        "exit status 1",
        "command failed",
        "not found",
        "matches multiple times",
        "permission denied",
        "rejected",
        "patch failed",
    ]
    .iter()
    .any(|k| lower.contains(k))
}

fn is_complex_coding_prompt(messages: &[Value]) -> bool {
    let Some(user_text) = messages
        .iter()
        .find(|m| m["role"] == "user")
        .and_then(|m| m["content"].as_str())
    else {
        return true;
    };
    if user_text.len() > 900 {
        return true;
    }
    let lower = user_text.to_ascii_lowercase();
    [
        "traceback",
        "segmentation fault",
        "deadlock",
        "race condition",
        "regression",
        "refactor",
        "architecture",
        "multiple files",
    ]
    .iter()
    .any(|k| lower.contains(k))
}

// Multi-provider coding router (only activates for real coding-agent sessions with a
// system prompt + read/edit/shell toolset; never alters single-turn Arena prompts):
// - Scoped, concise coding issues stay on the fast low-cost tier (`Routine`), keeping
//   KV cache warm and escalating to flagship (`Tools`) immediately on any tool/test
//   failure or after >= 4 file reads without an edit.
// - Complex/long issues start and stay on flagship (`Tools`) for diagnosis & editing,
//   offloading only clean post-edit test/summary turns to the low-cost tier (`Routine`).
fn is_routine_coding_turn(body: &Value) -> bool {
    if !has_coding_toolset(body) {
        return false;
    }
    let Some(messages) = body["messages"].as_array() else {
        return false;
    };
    let has_system = messages.iter().any(|m| m["role"] == "system");
    let tool_count = messages.iter().filter(|m| m["role"] == "tool").count();
    let complex_task = is_complex_coding_prompt(messages);

    // Turn 1 of a real multi-turn coding session starts on the cheap/local tier to
    // locate files; single-turn Arena prompts (no system message) stay on Intent::Tools.
    if tool_count == 0 {
        return has_system;
    }

    let Some(last_assistant_idx) = messages.iter().rposition(|m| m["role"] == "assistant") else {
        return false;
    };
    let trailing = &messages[last_assistant_idx + 1..];
    if trailing.is_empty() || trailing.iter().any(|m| m["role"] != "tool") {
        return false;
    }
    if trailing
        .iter()
        .filter_map(|m| m["content"].as_str())
        .any(tool_output_failed)
    {
        return false;
    }
    let Some(calls) = messages[last_assistant_idx]["tool_calls"].as_array() else {
        return false;
    };
    let names: Vec<&str> = calls
        .iter()
        .filter_map(|c| c["function"]["name"].as_str())
        .collect();
    if names.is_empty() {
        return false;
    }
    let clean_verify_or_edit = names.iter().all(|n| {
        matches!(
            *n,
            "edit_file" | "write_file" | "apply_patch" | "run_command"
        )
    });

    let search_only = names.iter().all(|n| {
        matches!(
            *n,
            "list_dir" | "glob_files" | "grep_search" | "git_status" | "git_log"
        )
    });

    // For complex issues, let the cheap/local tier handle search and clean post-edit
    // verification/summaries, but escalate to flagship as soon as code has been read
    // so core diagnosis and patching happen on the strongest model.
    if complex_task {
        return search_only || clean_verify_or_edit;
    }

    // For concise issues, stay on the cheap tier unless stuck reading >= 4 files without editing.
    let mut prior_reads = 0usize;
    let mut has_edited = false;
    for msg in messages {
        if msg["role"] != "assistant" {
            continue;
        }
        if let Some(tcs) = msg["tool_calls"].as_array() {
            for tc in tcs {
                match tc["function"]["name"].as_str() {
                    Some("read_file") => prior_reads += 1,
                    Some("edit_file" | "write_file" | "apply_patch") => has_edited = true,
                    _ => {}
                }
            }
        }
    }
    if !has_edited && prior_reads >= 4 {
        return false;
    }
    names.iter().all(|n| {
        matches!(
            *n,
            "list_dir"
                | "glob_files"
                | "grep_search"
                | "git_status"
                | "git_log"
                | "read_file"
                | "edit_file"
                | "write_file"
                | "apply_patch"
                | "run_command"
        )
    })
}

impl Intent {
    pub fn classify(body: &Value, tools: bool) -> Self {
        if tools {
            if let Some(text) = body["messages"]
                .as_array()
                .and_then(|messages| messages.iter().rev().find(|m| m["role"] == "user"))
                .and_then(|m| m["content"].as_str())
            {
                let start = text.char_indices().rev().nth(1023).map_or(0, |(i, _)| i);
                let lower = text[start..].to_ascii_lowercase();
                if ["약속", "미팅", "일정", "appointment", "meeting", "schedule"]
                    .iter()
                    .any(|s| lower.contains(s))
                    && ["오후", "오전", "저녁", "시 ", ":", " am", " pm"]
                        .iter()
                        .any(|s| lower.contains(s))
                {
                    return Self::Scheduling;
                }
            }
            if is_routine_coding_turn(body) {
                return Self::Routine;
            }
            return Self::Tools;
        }
        let Some(messages) = body["messages"].as_array() else {
            return Self::Complex;
        };
        let mut length = 0;
        let mut user = false;
        let mut reasoning = false;
        for m in messages {
            let Some(text) = m["content"].as_str() else {
                return Self::Complex;
            };
            length += text.chars().take(241).count();
            if length > 240 {
                return Self::Complex;
            }
            if m["role"] != "user" {
                continue;
            }
            user |= !text.trim().is_empty();
            let lower = text.to_ascii_lowercase();
            reasoning |= lower.contains(|c: char| c.is_ascii_digit())
                && ([
                    "할인",
                    "환불",
                    "나눌",
                    "나머지",
                    "최소",
                    "최대",
                    "연속",
                    "계산",
                    "비율",
                    "합계",
                    "확률",
                    "평균",
                    "겹치",
                ]
                .iter()
                .any(|k| lower.contains(k))
                    || lower.split(|c: char| !c.is_ascii_alphanumeric()).any(|v| {
                        matches!(
                            v,
                            "calculate"
                                | "minimum"
                                | "maximum"
                                | "compute"
                                | "sum"
                                | "remainder"
                                | "discount"
                                | "overlap"
                                | "average"
                                | "probability"
                                | "fifo"
                                | "lru"
                                | "queue"
                                | "stack"
                        )
                    }));
            // A status or postal code is data, not a programming request.
            let lower = lower
                .replace("status code", "status")
                .replace("postal code", "postal")
                .replace("상태 코드", "상태");
            if [
                "```",
                "코드",
                "코딩",
                "디버깅",
                "버그",
                "구현",
                "리팩터",
                "함수",
                "오류",
            ]
            .iter()
            .any(|k| lower.contains(k))
                || lower.split(|c: char| !c.is_ascii_alphanumeric()).any(|v| {
                    matches!(
                        v,
                        "code"
                            | "coding"
                            | "debug"
                            | "fix"
                            | "rust"
                            | "python"
                            | "javascript"
                            | "sql"
                            | "implement"
                            | "refactor"
                            | "bug"
                            | "function"
                    )
                })
            {
                return Self::Code;
            }
        }
        if reasoning {
            Self::Reasoning
        } else if user {
            Self::Simple
        } else {
            Self::Complex
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn coding_tools() -> Value {
        json!([
            {"type": "function", "function": {"name": "read_file"}},
            {"type": "function", "function": {"name": "edit_file"}},
            {"type": "function", "function": {"name": "run_command"}},
            {"type": "function", "function": {"name": "grep_search"}}
        ])
    }

    #[test]
    fn coding_turns_route_routine_steps_cheap_and_escalate_diagnosis_or_failures() {
        let tools = coding_tools();
        // Single-turn Arena prompt (no system message) stays on Intent::Tools
        let arena_t1 =
            json!({"messages": [{"role": "user", "content": "Fix bug in foo.py"}], "tools": tools});
        assert!(matches!(Intent::classify(&arena_t1, true), Intent::Tools));

        // Real coding session Turn 1 (with system prompt): cheap/local tier starts file search
        let easy_t1 = json!({"messages": [{"role": "system", "content": "Manta"}, {"role": "user", "content": "Reject empty blueprint name"}], "tools": tools});
        assert!(matches!(Intent::classify(&easy_t1, true), Intent::Routine));
        let hard_t1 = json!({"messages": [{"role": "system", "content": "Manta"}, {"role": "user", "content": "Traceback (most recent call last): crash in parser"}], "tools": tools});
        assert!(matches!(Intent::classify(&hard_t1, true), Intent::Routine));

        // Complex issue after reading code -> escalates immediately to flagship (Intent::Tools)
        let hard_after_read = json!({"messages": [
            {"role": "system", "content": "Manta"},
            {"role": "user", "content": "Traceback (most recent call last): crash in parser"},
            {"role": "assistant", "tool_calls": [{"function": {"name": "read_file"}}]},
            {"role": "tool", "content": "def parse(): ..."}
        ], "tools": tools});
        assert!(matches!(
            Intent::classify(&hard_after_read, true),
            Intent::Tools
        ));

        // After grep_search on concise issue -> Routine
        let after_grep = json!({"messages": [
            {"role": "system", "content": "Manta"},
            {"role": "user", "content": "Fix bug"},
            {"role": "assistant", "tool_calls": [{"function": {"name": "grep_search"}}]},
            {"role": "tool", "content": "foo.py:10: def bar():"}
        ], "tools": tools});
        assert!(matches!(
            Intent::classify(&after_grep, true),
            Intent::Routine
        ));

        // 4th read_file with no edit yet -> Tools (escalate to flagship!)
        let after_read4 = json!({"messages": [
            {"role": "system", "content": "Manta"},
            {"role": "user", "content": "Fix bug"},
            {"role": "assistant", "tool_calls": [{"function": {"name": "read_file"}}]},
            {"role": "tool", "content": "f1"},
            {"role": "assistant", "tool_calls": [{"function": {"name": "read_file"}}]},
            {"role": "tool", "content": "f2"},
            {"role": "assistant", "tool_calls": [{"function": {"name": "read_file"}}]},
            {"role": "tool", "content": "f3"},
            {"role": "assistant", "tool_calls": [{"function": {"name": "read_file"}}]},
            {"role": "tool", "content": "f4"}
        ], "tools": tools});
        assert!(matches!(
            Intent::classify(&after_read4, true),
            Intent::Tools
        ));

        // After clean edit_file -> Routine (cheap model runs tests)
        let after_edit = json!({"messages": [
            {"role": "user", "content": "Fix bug"},
            {"role": "assistant", "tool_calls": [{"function": {"name": "edit_file"}}]},
            {"role": "tool", "content": "Replaced 1 occurrence in foo.py"}
        ], "tools": tools});
        assert!(matches!(
            Intent::classify(&after_edit, true),
            Intent::Routine
        ));

        // After failing pytest -> Tools (escalate to strong model!)
        let after_fail = json!({"messages": [
            {"role": "user", "content": "Fix bug"},
            {"role": "assistant", "tool_calls": [{"function": {"name": "run_command"}}]},
            {"role": "tool", "content": "1 failed, 5 passed\nAssertionError: expected 2"}
        ], "tools": tools});
        assert!(matches!(Intent::classify(&after_fail, true), Intent::Tools));

        // After passing pytest -> Routine (cheap model writes final summary)
        let after_pass = json!({"messages": [
            {"role": "user", "content": "Fix bug"},
            {"role": "assistant", "tool_calls": [{"function": {"name": "run_command"}}]},
            {"role": "tool", "content": "6 passed in 0.12s"}
        ], "tools": tools});
        assert!(matches!(
            Intent::classify(&after_pass, true),
            Intent::Routine
        ));

        // Non-coding toolsets (Fin / Arena 512) stay on Intent::Tools
        let fin = json!({"messages": [{"role": "user", "content": "Watch url"}],
            "tools": [{"type": "function", "function": {"name": "watcher_add"}}]});
        assert!(matches!(Intent::classify(&fin, true), Intent::Tools));
    }
}
