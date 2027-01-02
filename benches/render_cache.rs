use base64::Engine as _;
use chabeau::app::App;
use chabeau::core::image::ImageAttachment;
use chabeau::core::message::{Message, TranscriptRole};
use chabeau::ui::layout::{LayoutConfig, LayoutEngine, TableOverflowPolicy};
use chabeau::ui::scroll::ScrollCalculator;
use chabeau::ui::theme::Theme;
use criterion::{criterion_group, criterion_main, BenchmarkId, Criterion, Throughput};
use std::collections::VecDeque;

fn make_messages(n_pairs: usize, base: &str) -> VecDeque<Message> {
    let mut v = VecDeque::new();
    for i in 0..n_pairs {
        v.push_back(Message::new(
            if i % 2 == 0 {
                TranscriptRole::User
            } else {
                TranscriptRole::Assistant
            },
            base,
        ));
        v.push_back(Message::new(
            if i % 2 == 0 {
                TranscriptRole::Assistant
            } else {
                TranscriptRole::User
            },
            base,
        ));
    }
    v
}

fn redraw_no_cache(
    messages: &VecDeque<Message>,
    theme: &Theme,
    markdown: bool,
    syntax: bool,
    width: u16,
) {
    let built = ScrollCalculator::build_display_lines_with_theme_and_flags_and_width(
        messages, theme, markdown, syntax, None,
    );
    let _pre = ScrollCalculator::prewrap_lines_with_metadata(&built, None, width).0;
}

fn redraw_with_cache(app: &mut App, width: u16) {
    let _ = app.get_prewrapped_lines_cached(width);
}

fn bench_render_cache(c: &mut Criterion) {
    let base = "lorem ipsum dolor sit amet consectetur adipiscing elit sed do eiusmod tempor incididunt ut labore et dolore magna aliqua";
    let theme = Theme::dark_default();
    let markdown = true;
    let syntax = false; // cheaper to keep parsing overhead consistent
    let width_small = 80u16;
    let width_large = 120u16;

    let nested = make_messages(
        100,
        "> **Read [*this* and `that`](https://example.com) first**, then ~~skip~~ this.",
    );
    c.bench_function("nested_markdown", |b| {
        b.iter(|| redraw_no_cache(&nested, &theme, markdown, syntax, width_small))
    });

    for &pairs in &[100usize, 400usize] {
        // ~200 and ~800 messages
        let messages = make_messages(pairs, base);
        let mut app = App::new_bench(theme.clone(), markdown, syntax);
        app.ui.messages = messages.clone();

        let built = ScrollCalculator::build_display_lines_with_theme_and_flags_and_width(
            &messages, &theme, markdown, syntax, None,
        );
        let logical_len = built.len();

        let mut group = c.benchmark_group(format!("render_cache_pairs{}", pairs));
        group.throughput(Throughput::Elements(logical_len as u64));

        group.bench_function(BenchmarkId::new("no_cache", width_small), |b| {
            b.iter(|| redraw_no_cache(&messages, &theme, markdown, syntax, width_small))
        });
        group.bench_function(BenchmarkId::new("with_cache", width_small), |b| {
            b.iter(|| redraw_with_cache(&mut app, width_small))
        });

        // Also test a different width (forces rebuild once, then reuse)
        group.bench_function(BenchmarkId::new("with_cache", width_large), |b| {
            b.iter(|| redraw_with_cache(&mut app, width_large))
        });

        // Streaming-like scenario: incrementally append to last message
        let mut messages_stream = messages.clone();
        if let Some(last) = messages_stream.back_mut() {
            last.content.push_str(" start");
        }
        let mut app_stream = App::new_bench(theme.clone(), markdown, syntax);
        app_stream.ui.messages = messages_stream.clone();

        group.bench_function(BenchmarkId::new("no_cache_stream", width_small), |b| {
            b.iter(|| {
                if let Some(last) = messages_stream.back_mut() {
                    last.content.push('.');
                }
                redraw_no_cache(&messages_stream, &theme, markdown, syntax, width_small)
            })
        });
        group.bench_function(BenchmarkId::new("with_cache_stream", width_small), |b| {
            b.iter(|| {
                if let Some(last) = app_stream.ui.messages.back_mut() {
                    last.content.push('.');
                }
                redraw_with_cache(&mut app_stream, width_small)
            })
        });

        group.finish();
    }
}

/// Change only the final reply so each iteration measures the same amount of new work.
fn bench_streaming_history(c: &mut Criterion) {
    let mut group = c.benchmark_group("streaming_history");
    let example = format!(
        "```rust\n{}```",
        "    let value = result.map(|n| n + 1);\n".repeat(20)
    );
    for pairs in [0, 50, 200] {
        let mut app = App::new_bench(Theme::dark_default(), true, true);
        for _ in 0..pairs {
            app.ui
                .messages
                .push_back(Message::new(TranscriptRole::User, "Explain this example."));
            app.ui
                .messages
                .push_back(Message::new(TranscriptRole::Assistant, example.clone()));
        }
        app.ui
            .messages
            .push_back(Message::new(TranscriptRole::Assistant, "A short reply."));
        redraw_with_cache(&mut app, 120);
        group.bench_function(BenchmarkId::from_parameter(pairs), |b| {
            b.iter(|| {
                let content = &mut app.ui.messages.back_mut().unwrap().content;
                if content.ends_with('.') {
                    content.push('!');
                } else {
                    content.pop();
                }
                redraw_with_cache(&mut app, 120);
            })
        });
    }
    group.finish();
}

fn bench_streaming_code(c: &mut Criterion) {
    let mut group = c.benchmark_group("streaming_code");
    for n in [20, 100, 500] {
        let mut app = App::new_bench(Theme::dark_default(), true, true);
        let body = "    let value = result.map(|n| n + 1);\n".repeat(n);
        let start = format!("```rust\n{body}    // ");
        app.ui
            .messages
            .push_back(Message::new(TranscriptRole::Assistant, start.clone()));
        redraw_with_cache(&mut app, 120);
        group.bench_function(BenchmarkId::from_parameter(n), |b| {
            b.iter(|| {
                let content = &mut app.ui.messages.back_mut().unwrap().content;
                // Cycle through more versions than the whole-block cache can hold.
                if content.len() == start.len() + 128 {
                    content.truncate(start.len());
                }
                content.push('x');
                redraw_with_cache(&mut app, 120);
            })
        });
    }
    group.finish();
}

/// Measures prewrapping alone, on lines that are already laid out.
fn bench_prewrap(c: &mut Criterion) {
    let theme = Theme::dark_default();
    let base = "lorem ipsum dolor sit amet consectetur adipiscing elit sed do eiusmod tempor incididunt ut labore et dolore magna aliqua";
    let width = 80u16;

    let mut group = c.benchmark_group("prewrap");
    for &pairs in &[15usize, 100usize, 400usize] {
        let lines = ScrollCalculator::build_display_lines_with_theme_and_flags_and_width(
            &make_messages(pairs, base),
            &theme,
            true,
            false,
            None,
        );
        group.throughput(Throughput::Elements(lines.len() as u64));
        group.bench_with_input(BenchmarkId::from_parameter(pairs), &lines, |b, lines| {
            b.iter(|| ScrollCalculator::prewrap_lines_with_metadata(lines, None, width))
        });
    }
    group.finish();
}

fn inline_png_attachment(width: u32, height: u32, extra_bytes: usize) -> ImageAttachment {
    let mut bytes = Vec::with_capacity(33 + extra_bytes);
    bytes.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    bytes.extend_from_slice(&13u32.to_be_bytes());
    bytes.extend_from_slice(b"IHDR");
    bytes.extend_from_slice(&width.to_be_bytes());
    bytes.extend_from_slice(&height.to_be_bytes());
    bytes.extend_from_slice(&[8, 6, 0, 0, 0]);
    let mut hasher = crc32fast::Hasher::new();
    hasher.update(&bytes[12..29]);
    bytes.extend_from_slice(&hasher.finalize().to_be_bytes());
    bytes.extend(std::iter::repeat_n(0x5a, extra_bytes));
    ImageAttachment::new("image/png", base64::prelude::BASE64_STANDARD.encode(bytes))
}

fn make_image_messages(pairs: usize, image: &ImageAttachment) -> VecDeque<Message> {
    let mut messages = VecDeque::new();
    for i in 0..pairs {
        messages.push_back(Message::new(
            if i % 2 == 0 {
                TranscriptRole::User
            } else {
                TranscriptRole::Assistant
            },
            "Describe the attached chart.",
        ));
        let mut assistant = Message::new(
            if i % 2 == 0 {
                TranscriptRole::Assistant
            } else {
                TranscriptRole::User
            },
            "Here is the chart followed by a short description of its trend and outliers.",
        );
        assistant.images.push(image.clone());
        messages.push_back(assistant);
    }
    messages
}

fn bench_inline_images(c: &mut Criterion) {
    let theme = Theme::dark_default();
    let attachment = inline_png_attachment(640, 480, 64 * 1024);
    let messages = make_image_messages(20, &attachment);
    let cfg = LayoutConfig {
        width: Some(80),
        markdown_enabled: true,
        syntax_enabled: false,
        table_overflow_policy: TableOverflowPolicy::WrapCells,
        user_display_name: None,
        inline_images: true,
    };

    c.bench_function("inline_image_layout_no_cache", |b| {
        b.iter(|| LayoutEngine::layout_messages(&messages, &theme, &cfg))
    });

    let mut app = App::new_bench(theme.clone(), true, false);
    app.ui.messages = messages.clone();
    app.ui.set_inline_images_enabled(true);
    let _ = app.get_prewrapped_lines_cached(80);
    c.bench_function("inline_image_cached_redraw", |b| {
        b.iter(|| {
            let _ = app.get_prewrapped_lines_cached(80);
        })
    });

    let mut streaming = App::new_bench(theme.clone(), true, false);
    streaming.ui.messages = messages;
    streaming.ui.set_inline_images_enabled(true);
    if let Some(last) = streaming.ui.messages.back_mut() {
        last.images.push(attachment);
    }
    let _ = streaming.get_prewrapped_lines_cached(80);
    c.bench_function("inline_image_cache_stream", |b| {
        b.iter(|| {
            if let Some(last) = streaming.ui.messages.back_mut() {
                last.content.push('.');
            }
            let _ = streaming.get_prewrapped_lines_cached(80);
        })
    });
}

criterion_group!(
    benches,
    bench_render_cache,
    bench_streaming_history,
    bench_streaming_code,
    bench_prewrap,
    bench_inline_images
);
criterion_main!(benches);
