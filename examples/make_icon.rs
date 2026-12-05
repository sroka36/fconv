//! assets/icon.svg 를 여러 크기로 그려서 exe 아이콘(assets/icon.ico)과 창 아이콘(assets/icon-256.png)을 만든다.
//! 그림을 바꾼 뒤에만 한 번 실행하면 된다:  cargo run --example make_icon
//! 인자로 PNG 경로를 주면 크기별 미리보기 한 장도 저장한다.
use image::codecs::ico::{IcoEncoder, IcoFrame};
use image::{ExtendedColorType, Rgba, RgbaImage};
use resvg::{tiny_skia, usvg};

/// Windows가 탐색기·작업 표시줄·바탕 화면에서 쓰는 크기들
const SIZES: [u32; 9] = [16, 20, 24, 32, 40, 48, 64, 128, 256];

fn render(tree: &usvg::Tree, size: u32) -> RgbaImage {
    let scale = size as f32 / tree.size().width();
    let mut pixmap = tiny_skia::Pixmap::new(size, size).unwrap();
    resvg::render(tree, tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    // tiny-skia는 '미리 곱한 알파'라서 보통 RGBA로 되돌린다
    let mut px = pixmap.take();
    for p in px.chunks_exact_mut(4) {
        let a = p[3] as u32;
        if a > 0 && a < 255 {
            for c in &mut p[..3] {
                *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
    RgbaImage::from_raw(size, size, px).unwrap()
}

fn main() {
    let load = |path: &str| {
        let svg = std::fs::read(path).unwrap_or_else(|_| panic!("{path} 없음"));
        usvg::Tree::from_data(&svg, &usvg::Options::default()).expect("SVG 해석 실패")
    };
    let big = load("assets/icon.svg");
    // 16~24px은 선을 굵게 다시 그린 그림을 쓴다 (그냥 줄이면 화살표가 뭉개진다)
    let small = load("assets/icon-small.svg");
    let images: Vec<RgbaImage> = SIZES.iter().map(|&s| render(if s <= 24 { &small } else { &big }, s)).collect();

    // ICO: 크기마다 PNG로 담는다 (Windows Vista 이후 모두 읽을 수 있음)
    let frames: Vec<IcoFrame> = images
        .iter()
        .map(|img| IcoFrame::as_png(img.as_raw(), img.width(), img.height(), ExtendedColorType::Rgba8).unwrap())
        .collect();
    let f = std::fs::File::create("assets/icon.ico").unwrap();
    IcoEncoder::new(f).encode_images(&frames).unwrap();
    images.last().unwrap().save("assets/icon-256.png").unwrap();
    println!("assets/icon.ico, assets/icon-256.png 저장");

    // 미리보기: 밝은 바탕과 어두운 바탕에 크기별로 나란히
    if let Some(out) = std::env::args().nth(1) {
        let w: u32 = SIZES.iter().map(|s| s + 16).sum::<u32>() + 16;
        let mut sheet = RgbaImage::new(w, 2 * (256 + 32));
        for (row, bg) in [Rgba([243, 243, 243, 255]), Rgba([32, 32, 32, 255])].into_iter().enumerate() {
            for y in 0..(256 + 32) {
                for x in 0..w {
                    sheet.put_pixel(x, row as u32 * (256 + 32) + y, bg);
                }
            }
            let mut x = 16;
            for img in &images {
                let y = row as u32 * (256 + 32) + 16;
                image::imageops::overlay(&mut sheet, img, x as i64, y as i64);
                x += img.width() + 16;
            }
        }
        sheet.save(out).unwrap();
    }
}
