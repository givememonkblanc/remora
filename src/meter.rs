use serde_json::Value;
use std::{collections::HashSet, time::Instant};

#[derive(Default)]
pub struct Meter {
    pub input: Option<u64>,
    pub output: Option<u64>,
    pub first_ms: Option<u64>,
    pub finish: Option<&'static str>,
    pub calls: HashSet<(u64, u64)>,
    pub done: bool,
    pub verification: Option<crate::quality::Output>,
    gemini: bool,
    parsed: bool,
    buffer: Vec<u8>,
}

impl Meter {
    pub fn for_provider(provider: Option<&str>) -> Self {
        Self {
            gemini: provider.is_some_and(|id| id.eq_ignore_ascii_case("gemini")),
            ..Self::default()
        }
    }

    pub fn estimated_cost(&self, model: &crate::config::Model) -> Option<f64> {
        let cost = self.input? as f64 * model.input_micro_usd?
            + self.output? as f64 * model.output_micro_usd?;
        cost.is_finite().then_some(cost)
    }

    pub fn observe(&mut self, data: &Value, start: Instant) -> Result<(), ()> {
        if !data["error"].is_null() {
            return Err(());
        }
        if let Some(check) = &mut self.verification {
            check.observe(data);
        }
        let usage = &data["usage"];
        self.input = usage["prompt_tokens"].as_u64().or(self.input);
        if let Some(mut output) = usage["completion_tokens"].as_u64() {
            // Gemini's OpenAI endpoint can include thinking only in total_tokens.
            if self.gemini
                && let (Some(input), Some(total)) = (
                    usage["prompt_tokens"].as_u64(),
                    usage["total_tokens"].as_u64(),
                )
            {
                output = output.max(total.saturating_sub(input));
            }
            self.output = Some(output);
        }
        for choice in data["choices"].as_array().ok_or(())? {
            self.parsed = true;
            let message = choice.get("delta").unwrap_or(&choice["message"]);
            let calls = message["tool_calls"].as_array();
            if message["content"].as_str().is_some_and(|s| !s.is_empty())
                || calls.is_some_and(|c| !c.is_empty())
            {
                self.first_ms
                    .get_or_insert(start.elapsed().as_millis() as u64);
            }
            for (index, call) in calls.into_iter().flatten().enumerate() {
                self.calls.insert((
                    choice["index"].as_u64().unwrap_or(0),
                    call["index"].as_u64().unwrap_or(index as u64),
                ));
            }
            if let Some(reason) = choice["finish_reason"].as_str() {
                self.finish = Some(match reason {
                    "stop" => "stop",
                    "length" => "length",
                    "tool_calls" => "tool_calls",
                    "function_call" => "function_call",
                    "content_filter" => "content_filter",
                    _ => "other",
                });
            }
        }
        Ok(())
    }
    pub fn result(&self) -> &'static str {
        if !self.parsed {
            "invalid"
        } else if matches!(self.finish, Some("length" | "content_filter")) {
            "truncated"
        } else if self.first_ms.is_none() {
            "empty"
        } else {
            "ok"
        }
    }
    pub fn feed(&mut self, bytes: &[u8], start: Instant) -> Result<(), ()> {
        for part in bytes.split_inclusive(|b| *b == b'\n') {
            if self.buffer.len() + part.len() > 2_000_000 {
                return Err(());
            }
            self.buffer.extend_from_slice(part);
            if part.last() != Some(&b'\n') {
                continue;
            }
            let line = std::mem::take(&mut self.buffer);
            let Some(data) = line.strip_prefix(b"data:") else {
                continue;
            };
            let data = data.trim_ascii();
            if data.is_empty() {
                continue;
            }
            if data == b"[DONE]" {
                self.done = true;
                continue;
            }
            if self.done {
                return Err(());
            }
            self.observe(&serde_json::from_slice(data).map_err(|_| ())?, start)?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn gemini_counts_thinking_once_for_json_and_sse() {
        for (provider, total, expected) in [
            ("Gemini", Some(1109), 508),
            ("gemini", Some(618), 17),
            ("gemini", Some(1), 17),
            ("gemini", None, 17),
            ("openai", Some(1109), 17),
        ] {
            let data = serde_json::json!({"choices": [], "usage": {
                "prompt_tokens": 601, "completion_tokens": 17, "total_tokens": total
            }});
            let mut plain = Meter::for_provider(Some(provider));
            plain.observe(&data, Instant::now()).unwrap();
            let mut stream = Meter::for_provider(Some(provider));
            stream
                .feed(format!("data: {data}\n\n").as_bytes(), Instant::now())
                .unwrap();
            for meter in [plain, stream] {
                assert_eq!((meter.input, meter.output), (Some(601), Some(expected)));
            }
        }
    }

    #[test]
    fn fragmented_sse_counts_each_tool_once() {
        let now = Instant::now();
        let mut meter = Meter::default();
        let data = concat!(
            "data: {\"choices\":[{\"delta\":{\"content\":\"한글\",\"tool_calls\":[{\"index\":0}]}}]}\r\n\r\n",
            "data: {\"choices\":[{\"delta\":{\"tool_calls\":[{\"index\":0}]},\"finish_reason\":\"tool_calls\"}]}\n\n",
            "data: [DONE]\n\n"
        );
        for byte in data.as_bytes() {
            meter.feed(&[*byte], now).unwrap();
        }
        assert!(meter.done);
        assert_eq!(meter.calls.len(), 1);
        assert_eq!(meter.finish, Some("tool_calls"));
        assert_eq!(meter.input, None);
        assert_eq!(meter.result(), "ok");
    }
}
