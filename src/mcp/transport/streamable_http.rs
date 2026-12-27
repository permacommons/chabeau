//! Streamable HTTP transport utilities.
//!
//! These helpers read server-sent events.

use futures_util::StreamExt;
use std::time::Duration;

/// A complete event of a stream.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct SseEvent {
    /// Where to continue if the stream ends after this event. Empty if that is no longer
    /// possible.
    pub id: Option<String>,
    /// How long to wait before reconnecting.
    pub retry: Option<Duration>,
    pub data: String,
}

/// Incremental event parser resilient to chunked network boundaries.
#[derive(Default)]
struct SseParser {
    buffer: Vec<u8>,
    event: SseEvent,
}

impl SseParser {
    /// Returns the events that this chunk completes.
    fn push(&mut self, chunk: &[u8]) -> Vec<SseEvent> {
        self.buffer.extend_from_slice(chunk);
        let mut events = Vec::new();
        let mut start = 0;
        while let Some(length) = self.buffer[start..].iter().position(|b| *b == b'\n') {
            let line = String::from_utf8_lossy(&self.buffer[start..start + length]);
            start += length + 1;
            let line = line.strip_suffix('\r').unwrap_or(&line);
            if !line.is_empty() {
                add_line(&mut self.event, line);
            } else if self.event != SseEvent::default() {
                events.push(std::mem::take(&mut self.event));
            }
        }
        self.buffer.drain(..start);
        events
    }

    /// Returns the data of an event that the server didn't complete.
    fn finish(mut self) -> String {
        add_line(&mut self.event, &String::from_utf8_lossy(&self.buffer));
        self.event.data
    }
}

fn add_line(event: &mut SseEvent, line: &str) {
    let (name, value) = line.split_once(':').unwrap_or((line, ""));
    let value = value.trim();
    match name {
        "id" => event.id = Some(value.to_owned()),
        "retry" => event.retry = value.parse().ok().map(Duration::from_millis),
        "data" => {
            if !event.data.is_empty() {
                event.data.push('\n');
            }
            event.data.push_str(value);
        }
        _ => {}
    }
}

/// Returns true when a response content type is `text/event-stream`.
pub fn is_event_stream_content_type(content_type: &str) -> bool {
    content_type
        .split(';')
        .next()
        .map(str::trim)
        .is_some_and(|value| value.eq_ignore_ascii_case("text/event-stream"))
}

/// Passes on events until `handle` returns something or the stream ends.
///
/// Servers may forget to complete the last event, so its data is passed on as well. It has
/// no ID then, as it may be cut off.
pub async fn read_events<T>(
    response: reqwest::Response,
    mut handle: impl FnMut(SseEvent) -> Option<T>,
) -> Result<Option<T>, reqwest::Error> {
    let mut stream = response.bytes_stream();
    let mut parser = SseParser::default();
    while let Some(chunk) = stream.next().await {
        if let Some(result) = parser.push(&chunk?).into_iter().find_map(&mut handle) {
            return Ok(Some(result));
        }
    }
    let data = parser.finish();
    // The rest of a message that was cut off is no message.
    if serde_json::from_str::<serde::de::IgnoredAny>(&data).is_err() {
        return Ok(None);
    }
    Ok(handle(SseEvent {
        data,
        ..SseEvent::default()
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_are_complete_after_an_empty_line() {
        let mut parser = SseParser::default();
        assert!(parser.push(b"id: 1\r\nretry: 50\r\nda").is_empty());
        assert!(parser.push(b"ta: one\r\ndata:two\r\n").is_empty());
        let event = SseEvent {
            id: Some("1".into()),
            retry: Some(Duration::from_millis(50)),
            data: "one\ntwo".into(),
        };
        assert_eq!(parser.push(b"\r\n: comment\n\n\n"), [event]);
        assert!(parser.push(b"id: 2\ndata: cut o").is_empty());
        assert_eq!(parser.finish(), "cut o");
    }

    #[test]
    fn detects_event_stream_content_type() {
        assert!(is_event_stream_content_type(
            "text/event-stream; charset=utf-8"
        ));
        assert!(!is_event_stream_content_type("application/json"));
    }
}
