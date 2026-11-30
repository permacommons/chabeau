use chabeau::api::adapters::AdapterKind;
use chabeau::core::chat_stream::{SimpleSseFramer, SseFramer};
use criterion::{criterion_group, criterion_main, Criterion};
use std::hint::black_box;

fn decode_provider_streams(c: &mut Criterion) {
    let openai = include_str!("../src/api/fixtures/openai_stream.jsonl");
    let anthropic = include_str!("../src/api/fixtures/anthropic_stream.jsonl");
    let anthropic_tools = r#"
{"type":"content_block_start","index":0,"content_block":{"type":"tool_use","id":"toolu_1","name":"lookup","input":{}}}
{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"{\"query\":"}}
{"type":"content_block_delta","index":0,"delta":{"type":"input_json_delta","partial_json":"\"test\"}"}}
{"type":"content_block_stop","index":0}
{"type":"message_delta","delta":{"stop_reason":"tool_use"}}
{"type":"message_stop"}"#;
    for (name, kind, fixture) in [
        (
            "decode openai stream events",
            AdapterKind::OpenaiChatCompletions,
            openai,
        ),
        (
            "decode anthropic stream events",
            AdapterKind::AnthropicMessages,
            anthropic,
        ),
        (
            "decode anthropic tool stream events",
            AdapterKind::AnthropicMessages,
            anthropic_tools,
        ),
    ] {
        c.bench_function(name, |b| {
            b.iter(|| {
                let mut decoder = kind.stream_decoder();
                for line in black_box(fixture).lines() {
                    black_box(decoder.decode_event(line));
                }
            })
        });
    }
}

fn frame_sse_events(c: &mut Criterion) {
    let stream = include_str!("../src/api/fixtures/openai_stream.jsonl")
        .lines()
        .map(|line| format!("data: {line}\r\n\r\n"))
        .collect::<String>()
        .repeat(16);
    c.bench_function("frame provider SSE stream", |b| {
        b.iter(|| {
            let mut framer = SimpleSseFramer::new();
            for chunk in black_box(stream.as_bytes()).chunks(64) {
                black_box(framer.push(chunk));
            }
            black_box(framer.finish());
        })
    });
}

criterion_group!(benches, decode_provider_streams, frame_sse_events);
criterion_main!(benches);
