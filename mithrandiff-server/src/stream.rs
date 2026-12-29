//! Replies of a model that arrive piece by piece. An endpoint may still answer all at once.
use crate::{Result, TOO_LARGE};
use reqwest::Response;
use serde_json::{Map, Value, json};
use std::time::Duration;
use tokio::time::{Instant, timeout_at};

pub(crate) const TIMEOUT: &str = "model timeout";
const INVALID: &str = "invalid model response";
/// Each token comes with a few hundred bytes around it.
const STREAMED: usize = 64 * 1024 * 1024;
const AT_ONCE: usize = 4 * 1024 * 1024;
/// Tool calls and the like that a stream can work on at the same time.
const OPEN: usize = 100;

/// Read a reply. Each part of a stream moves the deadline, so only a reply that
/// comes all at once must fit in it.
pub(crate) async fn read(
    mut response: Response,
    mut deadline: Instant,
    silence: Duration,
) -> Result<Value> {
    let mut reply = Reply::default();
    let mut left = STREAMED;
    while !reply.over {
        let chunk = timeout_at(deadline, response.chunk()).await;
        let chunk = chunk.map_err(|_| TIMEOUT)?;
        let failed = |error: reqwest::Error| match error.is_timeout() {
            true => TIMEOUT,
            false => "response read failed",
        };
        let Some(chunk) = chunk.map_err(failed)? else {
            break;
        };
        left = left.checked_sub(chunk.len()).ok_or(TOO_LARGE)?;
        if !reply.streamed && reply.bytes.len() + chunk.len() > AT_ONCE {
            return Err(TOO_LARGE);
        }
        if reply.feed(&chunk)? {
            deadline = Instant::now() + silence;
        }
    }
    reply.finish()
}

#[derive(Default)]
struct Reply {
    /// What is not taken in yet: an unfinished line, or all of a reply without a stream.
    bytes: Vec<u8>,
    /// Where that line starts.
    line: usize,
    /// Whether the last line ended with CR, so that LF does not end another one.
    cr: bool,
    /// The lines of an event, which ends at an empty one.
    event: Vec<u8>,
    streamed: bool,
    over: bool,
    message: Map<String, Value>,
    reason: Value,
    usage: Value,
    error: Value,
}

impl Reply {
    /// Whether there was anything from the model, not only signs of life from a proxy.
    fn feed(&mut self, chunk: &[u8]) -> Result<bool> {
        let mut news = false;
        let mut from = self.bytes.len();
        self.bytes.extend_from_slice(chunk);
        while !self.over
            && let Some(n) = self.bytes[from..]
                .iter()
                .position(|b| matches!(b, b'\n' | b'\r'))
        {
            let line = self.bytes[self.line..from + n].to_vec();
            from += n + 1;
            self.line = from;
            let cr = std::mem::replace(&mut self.cr, self.bytes[from - 1] == b'\r');
            if !(cr && line.is_empty() && self.bytes[from - 1] == b'\n') {
                news |= self.take(&line)?;
            }
        }
        // A long line counts before it is complete.
        news |= !data(&self.bytes[self.line..]).is_empty();
        if self.streamed {
            self.bytes.drain(..self.line);
            self.line = 0;
        }
        Ok(news)
    }

    fn take(&mut self, line: &[u8]) -> Result<bool> {
        if line.is_empty() {
            self.end_event()?;
        }
        let data = data(line);
        if data.is_empty() {
            return Ok(false);
        }
        self.streamed = true;
        if data == b"[DONE]" {
            self.end_event()?;
            self.over = true;
        } else {
            self.event.extend_from_slice(data);
            self.event.push(b'\n');
        }
        Ok(true)
    }

    /// Some servers leave out the empty line, so there can be several parts.
    fn end_event(&mut self) -> Result<()> {
        let event = std::mem::take(&mut self.event);
        for part in serde_json::Deserializer::from_slice(&event).into_iter() {
            self.add(part.map_err(|_| INVALID)?);
        }
        Ok(())
    }

    fn add(&mut self, mut part: Value) {
        if !part["error"].is_null() {
            self.error = part["error"].take();
            self.over = true;
            return;
        }
        if part["usage"].is_object() {
            self.usage = part["usage"].take();
        }
        // The part with the usage has no choices.
        if let Some(end) = part.pointer("/choices/0/finish_reason")
            && end.is_string()
        {
            self.reason = end.clone();
        }
        if let Some(Value::Object(delta)) = part.pointer_mut("/choices/0/delta") {
            merge(&mut self.message, std::mem::take(delta));
        }
    }

    /// The reply as an endpoint that does not stream would have sent it.
    fn finish(mut self) -> Result<Value> {
        let last = self.bytes.split_off(self.line);
        if !self.over && !self.take(&last)? && !self.streamed {
            self.bytes.extend(last);
            return serde_json::from_slice(&self.bytes).map_err(|_| INVALID);
        }
        self.end_event()?;
        if !self.error.is_null() {
            return Ok(json!({"error":self.error}));
        }
        if !self.over && self.reason.is_null() {
            return Err("model reply ended early");
        }
        // Only says which parts belong together, and strict endpoints refuse it.
        let calls = self.message.get_mut("tool_calls");
        for call in calls.and_then(Value::as_array_mut).into_iter().flatten() {
            if let Some(call) = call.as_object_mut() {
                call.remove("index");
            }
        }
        let choice = json!({"message":self.message,"finish_reason":self.reason});
        Ok(json!({"choices":[choice],"usage":self.usage}))
    }
}

fn data(line: &[u8]) -> &[u8] {
    let data = line.strip_prefix(b"data:").unwrap_or_default();
    data.trim_ascii()
}

fn merge(whole: &mut Map<String, Value>, part: Map<String, Value>) {
    for (key, new) in part {
        let old = whole.entry(key.as_str()).or_insert(Value::Null);
        match (old, new) {
            (_, Value::Null) => {}
            (Value::Object(old), Value::Object(new)) => merge(old, new),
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
    match (items.iter_mut().rev().take(OPEN).find(same), item) {
        (Some(Value::Object(old)), Value::Object(new)) => merge(old, new),
        (_, item) => items.push(item),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The pieces must not matter, so send all at once and byte by byte.
    fn whole(text: &str) -> Result<Value> {
        let read = |size| {
            let mut reply = Reply::default();
            for chunk in text.as_bytes().chunks(size) {
                if !reply.over {
                    reply.feed(chunk)?;
                }
            }
            reply.finish()
        };
        let reply = read(usize::MAX);
        assert_eq!(reply, read(1));
        reply
    }

    fn stream(parts: &[Value], end: &str) -> Result<Value> {
        let mut text = ": waiting\r\n\r\n".to_owned();
        for part in parts {
            text += &format!("data: {part}\r\n\r\n");
        }
        whole(&(text + end))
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
        assert_eq!(whole(""), Err(INVALID));
        let error = json!({"error":{"code":502}});
        assert_eq!(stream(&[part[0].clone(), error.clone()], ""), Ok(error));
    }

    #[test]
    fn takes_a_reply_that_was_not_streamed() {
        let reply = json!({"choices":[{"message":{"content":"all"}}]});
        assert_eq!(whole(&reply.to_string()), Ok(reply.clone()));
        assert_eq!(whole(&format!("\n{reply:#}\n")), Ok(reply));
        assert_eq!(whole("{"), Err(INVALID));
    }

    #[test]
    fn reads_events_like_the_standard() {
        let part = json!({"choices":[{"delta":{"content":"a b"},"finish_reason":"stop"}]});
        let lines = format!("{part:#}").replace('\n', "\ndata: ");
        for end in ["\n", "\r", "\r\n"] {
            let text = format!("event: x\ndata: {lines}\n\n: hi\n\ndata:\n\ndata:[DONE]\n\n");
            let reply = whole(&text.replace('\n', end)).unwrap();
            assert_eq!(reply["choices"][0]["message"], json!({"content":"a b"}));
        }
        // Without the empty lines in between.
        let two = whole(&format!("data: {part}\ndata: {part}\n")).unwrap();
        assert_eq!(two["choices"][0]["message"]["content"], "a ba b");
    }

    #[test]
    fn only_the_model_makes_news() {
        let mut reply = Reply::default();
        let mut feed = |text: &str| reply.feed(text.as_bytes()).unwrap();
        assert!(!feed(": wait") && !feed("ing\n") && !feed("\ndata:\n\n"));
        assert!(feed(": waiting\n\ndata: {}\n\n") && !feed("\n: waiting\n"));
        assert!(!feed("data: ") && feed("{\"a\":") && feed("1") && feed("}\n: wai"));
        assert!(!feed("ting\n"));
    }
}
