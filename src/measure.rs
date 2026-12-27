//! Our own count of the text in a request and a reply.

use std::collections::HashMap;

use serde_json::Value;

use crate::tokens;

pub struct Count {
    pub chars: i64,
    pub tokens: i64,
    tokenizer: fn(&str) -> i64,
}

impl Count {
    fn new(tokenizer: fn(&str) -> i64) -> Count {
        Count {
            chars: 0,
            tokens: 0,
            tokenizer,
        }
    }

    pub fn add(&mut self, text: &str) {
        self.chars += text.chars().count() as i64;
        self.tokens += (self.tokenizer)(text);
    }

    /// Adds a text, or a list of parts of which some are text.
    fn add_parts(&mut self, content: &Value) {
        self.add(text(content));
        for part in list(content) {
            self.add(text(&part["text"]));
        }
    }
}

/// What a request holds.
pub struct Sent {
    pub count: Count,
    /// The reply that this request continues. The server still has everything
    /// up to there, so the request holds only what comes after it.
    pub previous: Option<String>,
}

/// Counts the text in a request from Claude Code or Codex.
/// It leaves out images, files and hidden thinking, which are not text.
pub fn request(body: &[u8]) -> Option<Sent> {
    let body: Value = serde_json::from_slice(body).ok()?;
    if body["input"].is_array() {
        Some(codex_request(&body))
    } else {
        claude_request(&body)
    }
}

/// Counts a request to OpenAI's `/responses`.
fn codex_request(body: &Value) -> Sent {
    let mut count = Count::new(tokens::count_openai);
    let previous = body["previous_response_id"].as_str().map(String::from);
    // As with Claude, a later call only repeats these.
    if previous.is_none() {
        count.add(text(&body["instructions"]));
        for tool in list(&body["tools"]) {
            count.add(&tool.to_string());
        }
    }
    for item in list(&body["input"]) {
        count.add_parts(&item["content"]);
        // A tool call, and what the tool returned.
        count.add(text(&item["name"]));
        count.add(text(&item["arguments"]));
        count.add(text(&item["input"]));
        count.add_parts(&item["output"]);
        for tool in list(&item["tools"]) {
            count.add(&tool.to_string());
        }
    }
    Sent { count, previous }
}

/// Counts a request to Anthropic's `/v1/messages`.
fn claude_request(body: &Value) -> Option<Sent> {
    let mut count = Count::new(tokens::count);
    // A later call can repeat the tools and the system text. The server
    // counted them before, so they add nothing.
    let previous = body["thread"]["previous_message_id"].as_str();
    // Tools that Claude sees only after it looks them up.
    let mut deferred = HashMap::new();
    for tool in list(&body["tools"]) {
        let mut tool = tool.clone();
        tool.as_object_mut()?.remove("cache_control");
        if tool["defer_loading"] == true {
            deferred.insert(tool["name"].clone(), tool);
        } else if previous.is_none() {
            count.add(&tool.to_string());
        }
    }
    if previous.is_none() {
        add_content(&mut count, &mut deferred, &body["system"]);
    }
    for message in body["messages"].as_array()? {
        add_content(&mut count, &mut deferred, &message["content"]);
    }
    let previous = previous.map(String::from);
    Some(Sent { count, previous })
}

fn add_content(
    count: &mut Count,
    deferred: &mut HashMap<Value, Value>,
    content: &Value,
) {
    if let Some(text) = content.as_str() {
        count.add(text);
    }
    for block in list(content) {
        match block["type"].as_str() {
            Some("text") => count.add(text(&block["text"])),
            Some("thinking") => count.add(text(&block["thinking"])),
            Some("tool_result") => {
                add_content(count, deferred, &block["content"]);
            }
            Some("tool_use") => {
                count.add(text(&block["name"]));
                count.add(&block["input"].to_string());
            }
            Some("tool_reference") => {
                if let Some(tool) = deferred.remove(&block["tool_name"]) {
                    count.add(&tool.to_string());
                }
            }
            _ => {}
        }
    }
}

fn list(value: &Value) -> &[Value] {
    value.as_array().map_or(&[], Vec::as_slice)
}

fn text(value: &Value) -> &str {
    value.as_str().unwrap_or("")
}

/// The usage that the server reports, in Anthropic's words.
#[derive(Default)]
pub struct Usage {
    /// Neither read from nor written to the cache.
    pub input: i64,
    pub cache_write: i64,
    pub cache_read: i64,
    pub output: i64,
    pub thinking: i64,
}

impl Usage {
    /// Later numbers replace earlier ones, because each one is a total.
    fn update(&mut self, usage: &Value) {
        let set = |total: &mut i64, value: &Value| {
            *total = value.as_i64().unwrap_or(*total);
        };
        let details = &usage["output_tokens_details"];
        set(&mut self.input, &usage["input_tokens"]);
        set(&mut self.cache_write, &usage["cache_creation_input_tokens"]);
        set(&mut self.cache_read, &usage["cache_read_input_tokens"]);
        set(&mut self.output, &usage["output_tokens"]);
        set(&mut self.thinking, &details["thinking_tokens"]);
    }

    fn from_openai(usage: &Value) -> Usage {
        let number = |value: &Value| value.as_i64().unwrap_or(0);
        let details = &usage["input_tokens_details"];
        Usage {
            input: number(&usage["input_tokens"]),
            cache_write: number(&details["cache_write_tokens"]),
            cache_read: number(&details["cached_tokens"]),
            output: number(&usage["output_tokens"]),
            thinking: number(
                &usage["output_tokens_details"]["reasoning_tokens"],
            ),
        }
        .without_cache_in_input()
    }

    /// OpenAI's input includes the cached tokens, and Anthropic's does not.
    pub fn without_cache_in_input(mut self) -> Usage {
        self.input -= self.cache_write + self.cache_read;
        self
    }
}

/// Reads a reply as it passes through, either streamed or in one piece.
#[derive(Default)]
pub struct Reply {
    pub id: Option<String>,
    pub model: Option<String>,
    pub usage: Usage,
    /// The server said that the reply is finished.
    pub complete: bool,
    streamed: bool,
    unread: Vec<u8>,
    visible: String,
    from_openai: bool,
}

impl Reply {
    pub fn new(streamed: bool) -> Reply {
        Reply {
            streamed,
            ..Reply::default()
        }
    }

    pub fn read(&mut self, bytes: &[u8]) {
        self.unread.extend_from_slice(bytes);
        if !self.streamed {
            return;
        }
        let Some(end) = self.unread.iter().rposition(|&b| b == b'\n') else {
            return;
        };
        let rest = self.unread.split_off(end + 1);
        let lines = std::mem::replace(&mut self.unread, rest);
        for line in lines.split(|&b| b == b'\n') {
            if let Some(event) = line.strip_prefix(b"data:") {
                self.event(event);
            }
        }
    }

    /// Our own count of the text that arrived, without thinking.
    pub fn finish(&mut self) -> Count {
        if !self.streamed {
            let body = std::mem::take(&mut self.unread);
            self.event(&body);
        }
        let mut count = Count::new(if self.from_openai {
            tokens::count_openai
        } else {
            tokens::count
        });
        count.add(&self.visible);
        count
    }

    pub fn event(&mut self, json: &[u8]) {
        let Ok(event) = serde_json::from_slice::<Value>(json) else {
            return;
        };
        match event["type"].as_str() {
            Some("message") => {
                self.start(&event);
                self.complete = true;
            }
            Some("message_start") => self.start(&event["message"]),
            Some("content_block_start") => self.block(&event["content_block"]),
            Some("content_block_delta") => {
                let delta = &event["delta"];
                self.visible += text(&delta["text"]);
                self.visible += text(&delta["partial_json"]);
            }
            Some("message_delta") => self.usage.update(&event["usage"]),
            Some("message_stop") => self.complete = true,
            // From here on, OpenAI's events.
            Some("response.created") => {
                let response = &event["response"];
                self.id = response["id"].as_str().map(String::from);
                self.model = response["model"].as_str().map(String::from);
                self.from_openai = true;
            }
            Some("response.output_item.added") => {
                self.visible += text(&event["item"]["name"]);
            }
            Some(
                "response.output_text.delta"
                | "response.function_call_arguments.delta"
                | "response.custom_tool_call_input.delta",
            ) => self.visible += text(&event["delta"]),
            // An incomplete reply reached a limit, but its usage is right.
            Some("response.completed" | "response.incomplete") => {
                let usage = &event["response"]["usage"];
                self.usage = Usage::from_openai(usage);
                // Without usage, the zeros are not the server's numbers.
                self.complete = usage.is_object();
            }
            _ => {}
        }
    }

    fn start(&mut self, message: &Value) {
        self.id = message["id"].as_str().map(String::from);
        self.model = message["model"].as_str().map(String::from);
        self.usage.update(&message["usage"]);
        for block in list(&message["content"]) {
            self.block(block);
        }
    }

    fn block(&mut self, block: &Value) {
        self.visible += text(&block["text"]);
        self.visible += text(&block["name"]);
        // A streamed tool call starts with an empty input.
        if block["input"]
            .as_object()
            .is_some_and(|input| !input.is_empty())
        {
            self.visible += &block["input"].to_string();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::check::PROMPT;
    use serde_json::json;

    fn count(text: &str) -> (i64, i64) {
        let mut count = Count::new(tokens::count);
        count.add(text);
        (count.chars, count.tokens)
    }

    #[test]
    fn our_tokens_equal_what_the_server_counted() {
        assert_eq!(count(""), (0, 0));
        // From the daily check on 2026-12-27, with Opus 5.6 and Sonnet 5.6.
        for (text, chars, tokens) in [
            (include_str!("texts/english.txt"), 883, 286),
            (include_str!("texts/code.txt"), 931, 394),
            (include_str!("texts/vietnamese.txt"), 665, 408),
        ] {
            // The server ignores spaces and line breaks at the end.
            let all = count(format!("{PROMPT}{text}").trim_end());
            let fixed = count(PROMPT.trim_end());
            assert_eq!(text.chars().count(), chars);
            assert_eq!(all.1 - fixed.1, tokens);
        }
    }

    #[test]
    fn every_text_in_a_request_is_counted_once() {
        let body = json!({
            "system": [{"type": "text", "text": "abc"}],
            "tools": [
                {"name": "a", "cache_control": {"type": "ephemeral"}},
                {"name": "b", "defer_loading": true},
            ],
            "messages": [
                {"role": "user", "content": "hello"},
                {"role": "user", "content": [{"type": "image"}]},
                {"role": "assistant", "content": [
                    {"type": "tool_use", "name": "Read", "input": {"p": 1}},
                ]},
                {"role": "user", "content": [
                    {"type": "tool_result", "content": [
                        {"type": "text", "text": "xin chào"},
                    ]},
                ]},
            ],
        });
        let chars = request(body.to_string().as_bytes()).unwrap().count.chars;
        assert_eq!(chars, 3 + r#"{"name":"a"}"#.len() as i64 + 5 + 11 + 8);
        assert!(request(b"not json").is_none());
    }

    #[test]
    fn tools_that_are_sent_again_add_nothing() {
        let body = json!({
            "thread": {"previous_message_id": "m1"},
            "system": "sent again",
            "tools": [{"name": "a"}, {"name": "b", "defer_loading": true}],
            "messages": [{"role": "user", "content": [
                {"type": "tool_result", "content": [
                    {"type": "tool_reference", "tool_name": "b"},
                ]},
            ]}],
        });
        let sent = request(body.to_string().as_bytes()).unwrap();
        let found = r#"{"name":"b","defer_loading":true}"#;
        assert_eq!(sent.count.chars, found.len() as i64);
    }

    #[test]
    fn every_text_in_a_codex_request_is_counted_once() {
        let mut body = json!({
            "instructions": "abc",
            "tools": [{"name": "a"}],
            "input": [
                {"type": "additional_tools", "tools": [{"name": "b"}]},
                {"type": "message", "role": "user", "content": [
                    {"type": "input_text", "text": "xin chào"},
                    {"type": "input_image", "image_url": "hidden"},
                ]},
                {"type": "reasoning", "encrypted_content": "hidden"},
                {"type": "function_call", "name": "f", "arguments": "{}"},
                {"type": "function_call_output", "output": "hello"},
                {"type": "custom_tool_call", "name": "g", "input": "ls"},
                {"type": "custom_tool_call_output", "output": [
                    {"type": "input_text", "text": "file"},
                ]},
            ],
        });
        let tool = r#"{"name":"a"}"#.len() as i64;
        let count = |body: &Value| {
            let sent = request(body.to_string().as_bytes()).unwrap();
            (sent.count.chars, sent.previous)
        };
        let new = tool + 8 + 1 + 2 + 5 + 1 + 2 + 4;
        assert_eq!(count(&body), (3 + tool + new, None));
        body["previous_response_id"] = "r1".into();
        assert_eq!(count(&body), (new, Some("r1".into())));
    }

    #[test]
    fn a_codex_reply_without_usage_is_not_complete() {
        for (usage, complete) in
            [(json!(null), false), (json!({"input_tokens": 1}), true)]
        {
            let mut reply = Reply::new(true);
            let event = json!({"type": "response.incomplete",
                "response": {"usage": usage}});
            reply.event(event.to_string().as_bytes());
            assert_eq!(reply.complete, complete);
        }
    }

    #[test]
    fn a_streamed_reply_can_be_split_anywhere() {
        let text = [
            r#"{"type":"message_start","message":{"id":"m1","model":"m",
                "usage":{"input_tokens":3,"output_tokens":1}}}"#,
            r#"{"type":"content_block_start","content_block":
                {"type":"tool_use","name":"Read","input":{}}}"#,
            r#"{"type":"content_block_delta","delta":{"partial_json":"{}"}}"#,
            r#"{"type":"message_delta","usage":{"output_tokens":42}}"#,
            r#"{"type":"message_stop"}"#,
        ]
        .map(|e| format!("event: x\r\ndata: {}\r\n\r\n", e.replace('\n', "")))
        .concat();
        for size in [1, 7, text.len()] {
            let mut reply = Reply::new(true);
            text.as_bytes().chunks(size).for_each(|c| reply.read(c));
            assert_eq!(reply.finish().chars, 6);
            assert_eq!((reply.usage.input, reply.usage.output), (3, 42));
            assert!(reply.complete && reply.id.as_deref() == Some("m1"));
        }
    }
}
