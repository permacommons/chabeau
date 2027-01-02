# Benchmarks

There are six benchmarks, written with [Criterion](https://docs.rs/criterion):

- `input_layout` measures wrapping the text input, including long words and wide or multi-codepoint graphemes, and typing into short and long texts.
- `render_cache` measures cached and uncached rendering, prewrapping, nested Markdown with links, inline images, and streaming updates. The `streaming_history` group varies the number of earlier code examples while keeping the final reply short. The `streaming_code` group appends text to an open Rust block after 20, 100, or 500 completed lines.
- `frame` measures drawing the whole screen, which should take about as long for long chats as for short ones.
- `syntax_highlight` measures loading syntect's bundled syntaxes and highlighting code blocks, including a long block that approximates re-highlighting a large fence while a response streams.
- `api_adapters` measures provider SSE framing and stream-event decoding.
- `sixel` measures image-to-Sixel encoding for inline terminal image display.

Run all of them with `cargo bench --features bench`, or a single one by its name:

```bash
cargo bench --features bench --bench syntax_highlight
```

Reports are written to `target/criterion/`; open `report/index.html` there.

## Adding a benchmark

1. Create a file such as `benches/my_bench.rs`. It can use all modules of the `chabeau` library:

   ```rust
   use chabeau::ui::theme::Theme;
   use criterion::{criterion_group, criterion_main, Criterion};

   fn bench_example(c: &mut Criterion) {
       c.bench_function("example", |b| b.iter(Theme::dark_default));
   }

   criterion_group!(benches, bench_example);
   criterion_main!(benches);
   ```

2. Add it to `Cargo.toml`:

   ```toml
   [[bench]]
   name = "my_bench"
   harness = false
   required-features = ["bench"]
   ```

3. Add it to the list above if it is worth keeping.

Keep benchmarks small and focused on the code that you changed. They should give the same result
each time, so avoid the network and files outside the repository.
