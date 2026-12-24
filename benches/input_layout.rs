use chabeau::core::text_wrapping::{TextWrapper, WrapConfig};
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

criterion_group!(benches, bench_input_layout);
criterion_main!(benches);
