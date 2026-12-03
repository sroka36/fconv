//! PDF 읽기: 쪽을 그림으로 그리기(hayro, 순수 Rust), 글자 뽑기(pdf-extract)

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, OnceLock};

use anyhow::{Result, anyhow, bail};
use hayro::hayro_interpret::InterpreterSettings;
use hayro::hayro_interpret::font::{FontData, FontQuery};
use hayro::hayro_interpret::hayro_cmap::CidFamily;
use hayro::hayro_syntax::Pdf;
use hayro::vello_cpu::color::palette::css::WHITE;
use hayro::{PixmapSettings, RenderCache, RenderSettings};
use image::{DynamicImage, RgbaImage};

use super::{Ctx, Reserved};
use crate::formats::Format;

/// PDF에 글꼴이 들어있지 않은 한·중·일 글자를 그릴 때 쓸 Windows 글꼴
fn system_font(file: &str) -> Option<FontData> {
    static CACHE: OnceLock<std::sync::Mutex<Vec<(String, Option<Arc<Vec<u8>>>)>>> = OnceLock::new();
    let cache = CACHE.get_or_init(Default::default);
    let mut c = cache.lock().unwrap();
    if let Some((_, d)) = c.iter().find(|(n, _)| n == file) {
        return d.clone().map(|d| d as FontData);
    }
    let dir = std::env::var_os("WINDIR").map(PathBuf::from).unwrap_or_else(|| r"C:\Windows".into());
    let data = std::fs::read(dir.join("Fonts").join(file)).ok().map(Arc::new);
    c.push((file.to_string(), data.clone()));
    data.map(|d| d as FontData)
}

fn settings() -> InterpreterSettings {
    InterpreterSettings {
        font_resolver: Arc::new(|query| match query {
            FontQuery::Standard(s) => Some(s.get_font_data()),
            FontQuery::Fallback(f) => {
                let cjk = f.character_collection.as_ref().and_then(|cc| match cc.family {
                    CidFamily::AdobeKorea1 => system_font("malgun.ttf"),
                    CidFamily::AdobeJapan1 => system_font("msgothic.ttc").or_else(|| system_font("malgun.ttf")),
                    CidFamily::AdobeGB1 | CidFamily::AdobeCNS1 => {
                        system_font("msyh.ttc").or_else(|| system_font("malgun.ttf"))
                    }
                    _ => None,
                });
                cjk.map(|d| (d, 0)).or_else(|| Some(f.pick_standard_font().get_font_data()))
            }
        }),
        ..Default::default()
    }
}

pub fn open(bytes: Vec<u8>) -> Result<Pdf> {
    Pdf::new(bytes).map_err(|e| anyhow!("PDF를 열 수 없습니다 (암호가 걸렸거나 손상된 파일일 수 있음): {e:?}"))
}

/// 각 쪽을 그림으로 그려 `each(쪽 번호, 그림)`에 넘긴다. 쪽 수를 돌려준다.
/// dpi: 150이면 화면용, 300이면 인쇄용 품질
pub fn render_pages(
    pdf: &Pdf,
    dpi: f32,
    ctx: &Ctx,
    progress_range: (f32, f32),
    mut each: impl FnMut(usize, DynamicImage) -> Result<()>,
) -> Result<usize> {
    let pages = pdf.pages();
    let n = pages.len();
    if n == 0 {
        bail!("쪽이 없는 PDF입니다");
    }
    let cache = RenderCache::new();
    let settings = settings();
    let scale = dpi / 72.0;
    for (i, page) in pages.iter().enumerate() {
        if ctx.cancel.load(Ordering::Relaxed) {
            bail!("취소됨");
        }
        // 너무 큰 쪽(포스터 등)은 긴 변이 8000px을 넘지 않게
        let (w, h) = page.render_dimensions();
        let s = scale.min(8000.0 / w.max(h).max(1.0));
        let pix = hayro::render(
            page,
            &cache,
            &settings,
            &RenderSettings::default(),
            &PixmapSettings { x_scale: s, y_scale: s, bg_color: WHITE },
        );
        let (pw, ph) = (pix.width() as u32, pix.height() as u32);
        // 배경이 흰색이라 알파는 모두 255 → '미리 곱한 알파'를 되돌릴 필요가 없다
        let rgba = RgbaImage::from_raw(pw, ph, pix.data_as_u8_slice().to_vec())
            .ok_or_else(|| anyhow!("쪽 그림 크기가 맞지 않습니다"))?;
        each(i, DynamicImage::ImageRgba8(rgba))?;
        let (a, b) = progress_range;
        (ctx.progress)(a + (b - a) * (i + 1) as f32 / n as f32);
    }
    Ok(n)
}

/// PDF 바이트 → 쪽마다 그림 파일. 한 쪽이면 `output` 하나, 여러 쪽이면
/// "문서" 폴더 안에 "문서-01.png", "문서-02.png" … 로 저장하고 그 경로를 돌려준다.
pub fn to_images(bytes: Vec<u8>, output: &Path, to: Format, ctx: &Ctx, progress_from: f32) -> Result<PathBuf> {
    let pdf = open(bytes)?;
    let n = pdf.pages().len();
    // 화질 95 이상이면 인쇄용 300dpi, 아니면 150dpi
    let dpi = if ctx.opts.quality >= 95 { 300.0 } else { 150.0 };
    if n == 1 {
        render_pages(&pdf, dpi, ctx, (progress_from, 1.0), |_, img| super::image::save(&img, output, to, ctx))?;
        return Ok(output.to_path_buf());
    }
    let folder = Reserved::dir_for(output, ctx.opts.overwrite);
    std::fs::create_dir_all(&folder.0)?;
    let stem = output.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let width = n.to_string().len().max(2);
    let result = render_pages(&pdf, dpi, ctx, (progress_from, 1.0), |i, img| {
        let p = folder.0.join(format!("{stem}-{:0width$}.{}", i + 1, to.ext()));
        super::image::save(&img, &p, to, ctx)
    });
    if let Err(e) = result {
        let _ = std::fs::remove_dir_all(&folder.0);
        return Err(e);
    }
    Ok(folder.0.clone())
}

/// 쪽마다 글자를 뽑는다. (스캔한 PDF처럼 글자가 그림이면 빈 문자열이 나온다)
pub fn extract_text(bytes: &[u8]) -> Result<Vec<String>> {
    // pdf-extract는 이상한 PDF에서 panic을 낼 수 있어 따로 잡아둔다
    let b = bytes.to_vec();
    let r = std::thread::spawn(move || pdf_extract::extract_text_from_mem_by_pages(&b))
        .join()
        .map_err(|_| anyhow!("PDF에서 글자를 뽑다가 실패했습니다"))?;
    let pages = r.map_err(|e| anyhow!("PDF에서 글자를 뽑을 수 없습니다: {e}"))?;
    Ok(pages.iter().map(|p| tidy(p)).collect())
}

/// 뽑은 글자가 쪽당 평균 5자도 안 되면 '그림으로 된 PDF'(스캔본)로 본다
pub fn is_mostly_image(pages: &[String]) -> bool {
    let chars: usize = pages.iter().map(|p| p.chars().filter(|c| !c.is_whitespace()).count()).sum();
    chars < 5 * pages.len().max(1)
}

/// 추출기가 끼워 넣는 겹친 공백을 하나로 줄이고 줄 끝 공백을 지운다
pub fn tidy(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for line in text.lines() {
        let mut prev_space = false;
        for c in line.trim().chars() {
            let sp = c == ' ' || c == '\u{a0}';
            if !(sp && prev_space) {
                out.push(if sp { ' ' } else { c });
            }
            prev_space = sp;
        }
        out.push('\n');
    }
    out.trim_matches('\n').to_string()
}
