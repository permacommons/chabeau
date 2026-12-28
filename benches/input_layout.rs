use chabeau::core::text_wrapping::{TextWrapper, WrapConfig};
use chabeau::ui::input_edit::InputEdit;
use chabeau::ui::text_editor::{TextEditor, Viewport};
use criterion::{criterion_group, criterion_main, BenchmarkId, Criterion};
use std::hint::black_box;

fn bench_input_layout(c: &mut Criterion) {
    let samples = [
        (
            "prose",
            "The quick brown fox jumps over the lazy dog. ".repeat(100),
        ),
        ("long_word", "a".repeat(4_500)),
        ("cjk_and_emoji", "漢字かな👨‍👩‍👧❤️".repeat(300)),
    ];
    let config = WrapConfig::new(75);

    let mut group = c.benchmark_group("input_layout");
    for (name, text) in &samples {
        group.bench_with_input(BenchmarkId::from_parameter(name), text, |b, text| {
            b.iter(|| TextWrapper::cursor_layout(black_box(text), &config))
        });
    }
    group.finish();
}

/// One typed character with the layout for the next frame, and its removal.
fn bench_typing(c: &mut Criterion) {
    let viewport = Viewport { width: 75, page: 5 };
    let mut group = c.benchmark_group("typing");
    for length in [2_000, 100_000] {
        let text = "The quick brown fox jumps over the lazy dog.\n".repeat(length / 45);
        let mut editor = TextEditor::new(text);
        group.bench_function(BenchmarkId::from_parameter(length), |b| {
            b.iter(|| {
                for edit in [InputEdit::Insert('x'), InputEdit::DeleteBack] {
                    editor.apply(edit, viewport);
                    black_box(editor.layout(viewport.width));
                }
            })
        });
    }
    group.finish();
}

criterion_group!(benches, bench_input_layout, bench_typing);
criterion_main!(benches);
