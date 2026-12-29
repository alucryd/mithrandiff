//! Replies of a model that arrive piece by piece. An endpoint may still answer all at once.
use crate::{Result, TOO_LARGE};
use reqwest::Response;
use serde_json::{Map, Value, json};
use std::time::Duration;
use tokio::time::{Instant, timeout_at};

pub(crate) const TIMEOUT: &str = "model timeout";
const INVALID: &str = "invalid model response";
/// Each token comes with a few hundred bytes around it.
// shortcut: a reply is held in memory until it ends, join it while it arrives if
// replies get much longer than 100,000 tokens.
pub(crate) const LARGEST: usize = 64 * 1024 * 1024;

/// Read a body that may take any time, but is never silent for longer than `silence`.
pub(crate) async fn read(
    mut response: Response,
    limit: usize,
    silence: Duration,
) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut deadline = Instant::now() + silence;
    loop {
        let chunk = timeout_at(deadline, response.chunk()).await;
        let chunk = chunk.map_err(|_| TIMEOUT)?;
        let Some(chunk) = chunk.map_err(|_| "response read failed")? else {
            return Ok(bytes);
        };
        if chunk.len() > limit - bytes.len() {
            return Err(TOO_LARGE);
        }
        // A comment keeps the connection open, but says nothing about the model.
        if !chunk.starts_with(b":") {
            deadline = Instant::now() + silence;
        }
        bytes.extend_from_slice(&chunk);
        // Some servers leave the connection open. JSON has no raw line breaks in text.
        if bytes.trim_ascii_end().ends_with(b"\ndata: [DONE]") {
            return Ok(bytes);
        }
    }
}

/// The reply as an endpoint that does not stream would have sent it.
pub(crate) fn whole(bytes: &[u8]) -> Result<Value> {
    if bytes.trim_ascii_start().starts_with(b"{") {
        return serde_json::from_slice(bytes).map_err(|_| INVALID);
    }
    let mut message = json!({"role":"assistant","content":null});
    let (mut usage, mut reason, mut done) = (Value::Null, Value::Null, false);
    for line in bytes.split(|b| *b == b'\n') {
        let Some(data) = line.strip_prefix(b"data:") else {
            continue;
        };
        let data = data.trim_ascii();
        if data == b"[DONE]" {
            done = true;
            break;
        }
        let mut part: Value = serde_json::from_slice(data).map_err(|_| INVALID)?;
        if !part["error"].is_null() {
            return Ok(part);
        }
        if part["usage"].is_object() {
            usage = part["usage"].take();
        }
        // The part with the usage has no choices.
        if let Some(end) = part.pointer("/choices/0/finish_reason")
            && end.is_string()
        {
            reason = end.clone();
        }
        if let Some(Value::Object(delta)) = part.pointer_mut("/choices/0/delta") {
            merge(&mut message, std::mem::take(delta));
        }
    }
    if !done && reason.is_null() {
        return Err("model reply ended early");
    }
    // Only says which parts belong together, and strict endpoints refuse it.
    let calls = message.get_mut("tool_calls").and_then(Value::as_array_mut);
    for call in calls.into_iter().flatten() {
        if let Some(call) = call.as_object_mut() {
            call.remove("index");
        }
    }
    Ok(json!({"choices":[{"message":message,"finish_reason":reason}],"usage":usage}))
}

fn merge(whole: &mut Value, part: Map<String, Value>) {
    for (key, new) in part {
        let old = &mut whole[&key];
        match (old, new) {
            (_, Value::Null) => {}
            (old @ Value::Object(_), Value::Object(new)) => merge(old, new),
            (old @ (Value::Null | Value::Array(_)), Value::Array(new)) => {
                if old.is_null() {
                    *old = json!([]);
                }
                for item in new {
                    add(old.as_array_mut().unwrap(), item);
                }
            }
            (Value::String(old), Value::String(new)) => match key.as_str() {
                "content" | "reasoning" | "reasoning_content" | "arguments" | "text"
                | "summary" | "data" => old.push_str(&new),
                // Some servers repeat names and IDs, or leave them empty later.
                _ if new.is_empty() => {}
                _ => *old = new,
            },
            (old, new) => *old = new,
        }
    }
}

/// Continue the item with the same index and type, or start one.
fn add(items: &mut Vec<Value>, item: Value) {
    let same = |old: &&mut Value| {
        let (index, kind) = (&item["index"], &item["type"]);
        !index.is_null() && old["index"] == *index && (kind.is_null() || old["type"] == *kind)
    };
    match (items.iter_mut().find(same), item) {
        (Some(old @ Value::Object(_)), Value::Object(new)) => merge(old, new),
        (_, item) => items.push(item),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream(parts: &[Value], end: &str) -> Result<Value> {
        let mut text = ": waiting\r\n\r\n".to_owned();
        for part in parts {
            text += &format!("data: {part}\r\n\r\n");
        }
        whole((text + end).as_bytes())
    }

    fn delta(delta: Value) -> Value {
        json!({"choices":[{"index":0,"delta":delta,"finish_reason":null}],"usage":null})
    }

    #[test]
    fn joins_text_reasoning_and_calls() {
        let call = |index: u8, id: Value, name: Value, arguments: &str| {
            delta(json!({"tool_calls":[{"index":index,"id":id,
                "function":{"name":name,"arguments":arguments}}]}))
        };
        let thought = |text: &str| json!({"type":"reasoning.text","index":0,"text":text});
        let parts = [
            delta(json!({"role":"assistant","content":""})),
            delta(json!({"reasoning":"Hm","reasoning_details":[thought("Hm")]})),
            delta(json!({"reasoning":"m","reasoning_details":[thought("m")]})),
            delta(json!({"reasoning_details":[
                {"type":"reasoning.text","index":0,"signature":"s"},
                {"type":"reasoning.encrypted","index":0,"data":"e"}]})),
            delta(json!({"content":"dé"})),
            delta(json!({"content":"jà"})),
            call(0, json!("a"), json!("read_file"), "{\"path\""),
            call(1, json!("b"), json!("search"), "{}"),
            // The same name again, then none.
            call(0, json!("a"), json!("read_file"), ":"),
            call(0, json!(""), Value::Null, "1}"),
            json!({"choices":[{"delta":{},"finish_reason":"tool_calls"}]}),
            json!({"choices":[],"usage":{"prompt_tokens":3}}),
        ];
        let call = |id: &str, name: &str, arguments: &str| {
            json!({"id":id,
            "function":{"name":name,"arguments":arguments}})
        };
        let expected = json!({
            "choices":[{"finish_reason":"tool_calls","message":{
                "role":"assistant","content":"déjà","reasoning":"Hmm",
                "reasoning_details":[
                    {"type":"reasoning.text","index":0,"text":"Hmm","signature":"s"},
                    {"type":"reasoning.encrypted","index":0,"data":"e"}],
                "tool_calls":[call("a", "read_file", "{\"path\":1}"), call("b", "search", "{}")],
            }}],
            "usage":{"prompt_tokens":3},
        });
        assert_eq!(stream(&parts, "data: [DONE]\n\n").unwrap(), expected);
        // The reason to stop is enough.
        assert_eq!(stream(&parts, "").unwrap(), expected);
    }

    #[test]
    fn calls_without_an_index_stay_apart() {
        let call = |id: &str| json!({"id":id,"function":{"name":"search","arguments":"{}"}});
        let parts = [
            delta(json!({"tool_calls":[call("a")]})),
            delta(json!({"tool_calls":[call("b")]})),
        ];
        let reply = stream(&parts, "data: [DONE]").unwrap();
        let calls = &reply["choices"][0]["message"]["tool_calls"];
        assert_eq!(*calls, json!([call("a"), call("b")]));
    }

    #[test]
    fn a_broken_stream_is_no_reply() {
        let part = [delta(json!({"content":"half"}))];
        assert_eq!(stream(&part, ""), Err("model reply ended early"));
        assert_eq!(stream(&part, "data: {\"cho"), Err(INVALID));
        for odd in [
            json!(5),
            json!([1]),
            json!({"choices":[2]}),
            json!({"choices":"x"}),
        ] {
            assert_eq!(stream(&[odd], ""), Err("model reply ended early"));
        }
        assert_eq!(whole(b""), Err("model reply ended early"));
        let error = json!({"error":{"code":502}});
        assert_eq!(stream(&[part[0].clone(), error.clone()], ""), Ok(error));
    }

    #[test]
    fn takes_a_reply_that_was_not_streamed() {
        let reply = json!({"choices":[{"message":{"content":"all"}}]});
        assert_eq!(whole(reply.to_string().as_bytes()), Ok(reply));
        assert_eq!(whole(b"{"), Err(INVALID));
    }
}
