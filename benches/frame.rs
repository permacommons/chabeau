use chabeau::app::App;
use chabeau::chat_loop::draw_frame;
use chabeau::core::message::{Message, TranscriptRole};
use chabeau::ui::theme::Theme;
use criterion::{criterion_group, criterion_main, BenchmarkId, Criterion};
use ratatui::{backend::TestBackend, Terminal};

fn bench_frame(c: &mut Criterion) {
    let text = "Lorem ipsum **dolor** sit amet, `consectetur` adipiscing elit sed do. ".repeat(9);
    let mut group = c.benchmark_group("frame");
    for messages in [10usize, 300, 3000] {
        let mut app = App::new_bench(Theme::dark_default(), true, false);
        for index in 0..messages {
            let role = if index % 2 == 0 {
                TranscriptRole::User
            } else {
                TranscriptRole::Assistant
            };
            app.ui.messages.push_back(Message::new(role, text.clone()));
        }
        app.ui.scroll_to_bottom_view(40, 120);
        let mut terminal = Terminal::new(TestBackend::new(120, 50)).unwrap();
        group.bench_function(BenchmarkId::new("messages", messages), |b| {
            b.iter(|| {
                terminal.draw(|f| draw_frame(f, &mut app)).unwrap();
            })
        });
    }
    group.finish();
}

criterion_group!(benches, bench_frame);
criterion_main!(benches);
