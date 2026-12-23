mod reviews;
mod semantic;
pub(crate) use reviews::Reviews;
pub(crate) use semantic::{Expected, structured_request, verdict};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};

#[derive(Default)]
struct Call {
    id: String,
    name: String,
    args: String,
}

#[derive(Default)]
pub(crate) struct Output {
    text: String,
    calls: BTreeMap<u64, Call>,
    finish: Option<String>,
    refusal: bool,
    invalid: bool,
}

impl Output {
    pub(crate) fn candidate(&self) -> &str {
        &self.text
    }

    pub fn observe(&mut self, data: &Value) {
        let Some(choices) = data["choices"].as_array() else {
            self.invalid = true;
            return;
        };
        // Streaming usage frames contain no choices.
        self.invalid |= choices.len() > 1;
        for choice in choices {
            let delta = choice.get("delta");
            let msg = delta.unwrap_or(&choice["message"]);
            self.refusal |= msg["refusal"].as_str().is_some_and(|s| !s.is_empty())
                || matches!(
                    choice["finish_reason"].as_str(),
                    Some("content_filter" | "safety" | "refusal")
                );
            self.invalid |= self.finish.is_some()
                || (delta.is_some() && !choice["message"].is_null())
                || !msg["function_call"].is_null()
                || choice.get("index").is_some_and(|i| i != 0);
            if let Some(reason) = choice["finish_reason"].as_str() {
                self.finish = Some(reason.to_owned());
            }
            if let Some(text) = msg["content"].as_str() {
                self.text.push_str(text);
            } else if !msg["content"].is_null() {
                self.invalid = true;
            }
            if msg["tool_calls"].is_null() {
                continue;
            }
            let Some(calls) = msg["tool_calls"].as_array() else {
                self.invalid = true;
                continue;
            };
            for (n, chunk) in calls.iter().enumerate() {
                let index = if delta.is_some() {
                    let Some(i) = chunk["index"].as_u64() else {
                        self.invalid = true;
                        continue;
                    };
                    i
                } else {
                    n as u64
                };
                if index >= 128 || chunk.get("type").is_some_and(|v| v != "function") {
                    self.invalid = true;
                    continue;
                }
                let call = self.calls.entry(index).or_default();
                for (part, dest) in [
                    (&chunk["id"], &mut call.id),
                    (&chunk["function"]["name"], &mut call.name),
                    (&chunk["function"]["arguments"], &mut call.args),
                ] {
                    if let Some(s) = part.as_str() {
                        dest.push_str(s)
                    } else if !part.is_null() {
                        self.invalid = true;
                    }
                }
            }
        }
    }

    pub fn verify(&self, req: &Value) -> Result<(), &'static str> {
        // A refusal is not a quality miss. Never retry it through another provider.
        if self.refusal {
            return if self.calls.is_empty() && !self.invalid {
                Ok(())
            } else {
                Err("blocked_response")
            };
        }
        if self.invalid {
            return Err("quality_invalid");
        }
        match self.finish.as_deref() {
            Some("length") => return Err("quality_truncated"),
            Some("stop" | "tool_calls") => {}
            _ => return Err("quality_incomplete"),
        }
        let choice = &req["tool_choice"];
        let forced = choice["function"]["name"].as_str();
        if self.calls.is_empty() {
            if choice == "required"
                || forced.is_some()
                || self.finish.as_deref() == Some("tool_calls")
            {
                return Err("quality_missing_tool");
            }
            if self.text.trim().is_empty() {
                return Err("quality_empty");
            }
            let format = &req["response_format"];
            if matches!(format["type"].as_str(), Some("json_object" | "json_schema")) {
                let value =
                    serde_json::from_str::<Value>(&self.text).map_err(|_| "quality_json")?;
                if (format["type"] == "json_object" && !value.is_object())
                    || (format["type"] == "json_schema"
                        && !matches_schema(&value, &format["json_schema"]["schema"]))
                {
                    return Err("quality_schema");
                }
            }
            return Ok(());
        }
        if choice == "none" || (req["parallel_tool_calls"] == false && self.calls.len() > 1) {
            return Err("quality_tool_policy");
        }
        let mut ids = HashSet::new();
        for (pos, (index, call)) in self.calls.iter().enumerate() {
            if *index != pos as u64
                || call.id.trim().is_empty()
                || !ids.insert(&call.id)
                || call.name.is_empty()
                || forced.is_some_and(|name| name != call.name)
            {
                return Err("quality_tool_policy");
            }
            let tool = req["tools"]
                .as_array()
                .and_then(|list| {
                    list.iter()
                        .find(|t| t["type"] == "function" && t["function"]["name"] == call.name)
                })
                .ok_or("quality_unknown_tool")?;
            let args =
                serde_json::from_str::<Value>(&call.args).map_err(|_| "quality_arguments")?;
            if !args.is_object() || !matches_schema(&args, &tool["function"]["parameters"]) {
                return Err("quality_arguments");
            }
        }
        Ok(())
    }
}

// Validate the common structural subset locally. No resolution of external schema references.
fn matches_schema(v: &Value, s: &Value) -> bool {
    if s == false
        || s.get("const").is_some_and(|c| c != v)
        || s["enum"].as_array().is_some_and(|items| !items.contains(v))
    {
        return false;
    }
    let fits = |kind: &str| match kind {
        "string" => v.is_string(),
        "integer" => v.is_i64() || v.is_u64(),
        "number" => v.is_number(),
        "object" => v.is_object(),
        "array" => v.is_array(),
        "boolean" => v.is_boolean(),
        "null" => v.is_null(),
        _ => false,
    };
    if s["type"].as_str().is_some_and(|k| !fits(k))
        || s["type"]
            .as_array()
            .is_some_and(|ks| !ks.iter().any(|k| k.as_str().is_some_and(fits)))
    {
        return false;
    }
    if let Some(n) = v.as_f64() {
        return !s["minimum"].as_f64().is_some_and(|min| n < min)
            && !s["maximum"].as_f64().is_some_and(|max| n > max);
    }
    if let Some(text) = v.as_str() {
        let len = text.chars().count() as u64;
        return !s["minLength"].as_u64().is_some_and(|min| len < min)
            && !s["maxLength"].as_u64().is_some_and(|max| len > max);
    }
    if let Some(obj) = v.as_object() {
        if s["required"].as_array().is_some_and(|fields| {
            fields
                .iter()
                .any(|f| f.as_str().is_none_or(|k| !obj.contains_key(k)))
        }) {
            return false;
        }
        return obj.iter().all(|(k, x)| {
            let sub = s["properties"].get(k).unwrap_or(&s["additionalProperties"]);
            sub.is_null() || matches_schema(x, sub)
        });
    }
    if let Some(items) = v.as_array() {
        let n = items.len() as u64;
        return !s["minItems"].as_u64().is_some_and(|min| n < min)
            && !s["maxItems"].as_u64().is_some_and(|max| n > max)
            && (s["items"].is_null() || items.iter().all(|x| matches_schema(x, &s["items"])));
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn message(msg: Value, reason: &str) -> Output {
        let mut out = Output::default();
        out.observe(&json!({"choices":[{"message":msg,"finish_reason":reason}]}));
        out
    }

    fn tools() -> Value {
        json!({"tool_choice":"required","tools":[{"type":"function","function":{
            "name":"find","parameters":{"type":"object","required":["ids"],"additionalProperties":false,
            "properties":{"ids":{"type":"array","items":{"type":"integer"}}}}
        }}]})
    }

    #[test]
    fn validates_requested_json_and_refuses_broken_contracts() {
        let req = json!({"response_format":{"type":"json_schema","json_schema":{"schema":{
            "type":"object","required":["state"],"properties":{"state":{"enum":["ok","pending"]}}
        }}}});
        for (text, expected) in [
            ("", Err("quality_empty")),
            ("not json", Err("quality_json")),
            ("{}", Err("quality_schema")),
            (r#"{"state":"maybe"}"#, Err("quality_schema")),
            (r#"{"state":"ok"}"#, Ok(())),
        ] {
            assert_eq!(
                message(json!({"content":text}), "stop").verify(&req),
                expected
            );
        }
        assert_eq!(
            message(json!({"content":"[]"}), "stop")
                .verify(&json!({"response_format":{"type":"json_object"}})),
            Err("quality_schema")
        );
        assert!(
            message(json!({"refusal":"cannot comply"}), "stop")
                .verify(&req)
                .is_ok()
        );
        assert!(message(json!({}), "content_filter").verify(&req).is_ok());
        assert_eq!(
            message(json!({"content":"x"}), "length").verify(&req),
            Err("quality_truncated")
        );
    }

    #[test]
    fn checks_declared_tools_ids_argument_types_and_policy() {
        let req = tools();
        let call = json!({"type":"function","id":"one","function":{"name":"find","arguments":r#"{"ids":[1,2]}"#}});
        let check = |c: &Value, request: &Value| {
            message(json!({"tool_calls":[c]}), "tool_calls").verify(request)
        };
        assert!(check(&call, &req).is_ok());
        assert_eq!(
            message(json!({"content":"done"}), "stop").verify(&req),
            Err("quality_missing_tool")
        );
        for args in [
            "null",
            "{",
            "{}",
            r#"{"ids":[true]}"#,
            r#"{"ids":[],"other":1}"#,
        ] {
            let mut invalid = call.clone();
            invalid["function"]["arguments"] = json!(args);
            assert_eq!(check(&invalid, &req), Err("quality_arguments"));
        }
        let mut other = call.clone();
        other["function"]["name"] = json!("unknown");
        assert_eq!(check(&other, &req), Err("quality_unknown_tool"));
        let mut forbidden = req.clone();
        forbidden["tool_choice"] = json!("none");
        assert_eq!(check(&call, &forbidden), Err("quality_tool_policy"));
        forbidden["tool_choice"] = json!({"type":"function","function":{"name":"different"}});
        assert_eq!(check(&call, &forbidden), Err("quality_tool_policy"));
        assert_eq!(
            message(json!({"tool_calls":[call,call]}), "tool_calls").verify(&req),
            Err("quality_tool_policy")
        );
        assert_eq!(
            message(json!({"tool_calls":[call]}), "content_filter").verify(&req),
            Err("blocked_response")
        );
    }

    #[test]
    fn buffered_stream_reassembles_split_arguments_before_checking() {
        let mut out = Output::default();
        out.observe(&json!({"choices":[{"delta":{"tool_calls":[{"index":0,"type":"function","id":"one","function":{"name":"find","arguments":"{\"ids\":"}}]}}]}));
        assert_eq!(out.verify(&tools()), Err("quality_incomplete"));
        out.observe(&json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"[1]}"}}]},"finish_reason":"tool_calls"}]}));
        out.observe(&json!({"choices":[],"usage":{"prompt_tokens":10,"completion_tokens":2}}));
        assert_eq!(out.verify(&tools()), Ok(()));
    }

    #[test]
    fn only_asserts_constraints_the_caller_actually_supplied() {
        assert!(!matches_schema(&json!(-1), &json!({"minimum":0})));
        assert!(!matches_schema(&json!(5), &json!({"maximum":4})));
        assert!(!matches_schema(&json!([]), &json!({"minItems":1})));
        assert!(matches_schema(&json!("서울"), &json!({"maxLength":2})));
        assert!(!matches_schema(&json!(""), &json!({"minLength":1})));
        let wrong = message(json!({"content":"5"}), "stop");
        let prompt = json!({"messages":[{"role":"user","content":"2 + 2?"}]});
        // Format alone is insufficient. Check the result against the request too.
        assert_eq!(wrong.verify(&prompt), Ok(()));
        assert_eq!(
            wrong.review_request(&prompt, None, false),
            Err("quality_arithmetic")
        );
    }
}
