# Benchmarks (Criterion 0.7)

This repository ships six benches:

- `input_layout` measures wrapping the text input, including long words and wide or multi-codepoint graphemes, and typing into short and long texts.
- `render_cache` validates the cached prewrapped rendering path, prewrapping on its own, and inline image layout, cached redraw, and streaming updates.
- `frame` measures drawing the whole screen, which should take about as long for long chats as for short ones.
- `syntax_highlight` measures loading syntect's bundled syntaxes and highlighting code blocks, including a long block that approximates re-highlighting a large fence while a response streams.
- `api_adapters` measures provider SSE framing and stream-event decoding.
- `sixel` measures image-to-Sixel encoding for inline terminal image display.

Run one with `cargo bench --features bench --bench syntax_highlight`. Use this scaffold to add your own when validating performance-sensitive changes.

## Steps

1) Ensure Criterion is available (already in `Cargo.toml`):

```
[dev-dependencies]
criterion = "0.7"
```

2) If you need to import internal modules (e.g., for UI/scroll perf): temporarily add a `src/lib.rs` that re-exports the modules you need, for example:

```
// src/lib.rs (temporary for benches)
pub mod api;
pub mod auth;
pub mod commands;
pub mod core;
pub mod ui;
pub mod utils;
```

3) Create a bench file under `benches/`, e.g., `benches/my_bench.rs`:

```
use criterion::{criterion_group, criterion_main, Criterion};

// Example: import internal items via the temporary lib target
// use chabeau::ui::scroll::ScrollCalculator;

fn bench_example(c: &mut Criterion) {
    c.bench_function("example", |b| {
        b.iter(|| {
            // put benchmarked code here
        })
    });
}

criterion_group!(benches, bench_example);
criterion_main!(benches);
```

4) Run benches (includes `render_cache`):

```
cargo bench --features bench
```

5) Reports are written under `target/criterion/` (open `report/index.html`).

6) The library target (`src/lib.rs`) is checked in so benches can import internal modules.

## Notes

- Prefer small, focused benches that isolate the hot paths you changed.
- Keep benches deterministic (avoid network or filesystem outside the workspace).
- If benches are useful long-term, consider checking them in and updating README accordingly.
