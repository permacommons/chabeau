use chabeau::ui::sixel::encode_image_to_sixel;
use criterion::{criterion_group, criterion_main, Criterion, Throughput};

#[cfg(feature = "bench")]
fn gradient_png(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut bytes, width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("png header");
        let mut pixels = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                pixels.extend_from_slice(&[
                    (x * 255 / width.max(1)) as u8,
                    (y * 255 / height.max(1)) as u8,
                    ((x + y) * 255 / (width + height).max(1)) as u8,
                    255,
                ]);
            }
        }
        writer.write_image_data(&pixels).expect("png data");
    }
    bytes
}

#[cfg(feature = "bench")]
fn bench_sixel(c: &mut Criterion) {
    let png = gradient_png(512, 256);
    let mut group = c.benchmark_group("sixel");
    group.throughput(Throughput::Elements(512 * 256));
    group.bench_function("encode_512x256_to_48x12_cells", |b| {
        b.iter(|| encode_image_to_sixel(&png, 48, 12).expect("sixel"))
    });
    group.finish();
}

#[cfg(not(feature = "bench"))]
fn bench_sixel(_c: &mut Criterion) {}

criterion_group!(benches, bench_sixel);
criterion_main!(benches);
