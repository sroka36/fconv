//! 래스터 이미지 변환: 읽기(image/resvg/ffmpeg) → 쓰기(image/ffmpeg)

use std::ffi::OsString;
use std::fs::File;
use std::io::BufWriter;
use std::path::Path;

use anyhow::{Context, Result, bail};
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader, RgbImage, RgbaImage};

use super::{Ctx, TempFile};
use crate::ffmpeg;
use crate::formats::Format;

pub fn convert(input: &Path, from: Format, output: &Path, to: Format, ctx: &Ctx) -> Result<()> {
    let img = load(input, from, ctx)?;
    (ctx.progress)(0.5);
    save(&img, output, to, ctx)
}

/// 어떤 이미지(벡터 포함)든 픽셀 이미지로 읽어온다.
pub fn load(input: &Path, from: Format, ctx: &Ctx) -> Result<DynamicImage> {
    match from {
        Format::Svg => render_svg(&std::fs::read(input)?, input.parent()),
        Format::Wmf | Format::Emf => render_svg(metafile_svg(input)?.as_bytes(), None),
        // AVIF·HEIC는 ffmpeg로 PNG로 풀어서 읽는다 (무거운 디코더를 넣지 않기 위해)
        Format::Avif | Format::Heic => {
            let tmp = TempFile::new("png");
            let args: Vec<OsString> = vec![
                "-i".into(),
                input.into(),
                "-frames:v".into(),
                "1".into(),
                "-update".into(),
                "1".into(),
                tmp.0.clone().into(),
            ];
            ffmpeg::run(&args, &|_| {}, ctx.cancel)?;
            open_raster(&tmp.0)
        }
        _ => open_raster(input),
    }
}

/// 파일 내용으로 형식을 판별해서 읽고, 사진의 EXIF 회전 정보를 반영한다.
fn open_raster(path: &Path) -> Result<DynamicImage> {
    let reader = ImageReader::open(path)?.with_guessed_format()?;
    let mut decoder = reader.into_decoder().context("이미지를 열 수 없습니다")?;
    let orientation = decoder.orientation().ok();
    let mut img = DynamicImage::from_decoder(decoder).context("이미지를 해독할 수 없습니다")?;
    if let Some(o) = orientation {
        img.apply_orientation(o);
    }
    Ok(img)
}

/// WMF·EMF 파일 → SVG 글 (압축된 .emz·.wmz도)
pub fn metafile_svg(input: &Path) -> Result<String> {
    let mut data = std::fs::read(input)?;
    if data.starts_with(&[0x1F, 0x8B]) {
        let mut v = Vec::new();
        std::io::Read::read_to_end(&mut std::io::Read::take(flate2::read::GzDecoder::new(&data[..]), 256 << 20), &mut v)?;
        data = v;
    }
    super::metafile::to_svg(&data).context("WMF·EMF 그림을 해석할 수 없습니다 (그리기 명령이 없거나 손상됨)")
}

/// SVG를 그린다. 아이콘처럼 아주 작은 그림은 긴 변이 512px이 되도록 키운다.
pub(crate) fn render_svg(data: &[u8], dir: Option<&Path>) -> Result<DynamicImage> {
    use resvg::{tiny_skia, usvg};
    let mut opt = usvg::Options { resources_dir: dir.map(Path::to_path_buf), ..Default::default() };
    opt.fontdb_mut().load_system_fonts();
    let tree = usvg::Tree::from_data(data, &opt).context("SVG를 해석할 수 없습니다")?;
    let size = tree.size();
    let longest = size.width().max(size.height());
    let scale = if longest < 512.0 { 512.0 / longest } else { 1.0 };
    let w = (size.width() * scale).ceil().max(1.0) as u32;
    let h = (size.height() * scale).ceil().max(1.0) as u32;
    let mut pixmap = tiny_skia::Pixmap::new(w, h).context("SVG 크기가 너무 큽니다")?;
    resvg::render(&tree, tiny_skia::Transform::from_scale(scale, scale), &mut pixmap.as_mut());
    // tiny-skia는 '미리 곱한 알파'를 쓰므로 보통 RGBA로 되돌린다
    let mut rgba = pixmap.take();
    for px in rgba.chunks_exact_mut(4) {
        let a = px[3] as u32;
        if a > 0 && a < 255 {
            for c in &mut px[..3] {
                *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
            }
        }
    }
    Ok(DynamicImage::ImageRgba8(RgbaImage::from_raw(w, h, rgba).unwrap()))
}

/// 투명한 부분을 흰 배경 위에 합성한다 (JPG처럼 투명도가 없는 형식용).
pub fn flatten_white(img: &DynamicImage) -> RgbImage {
    if !img.color().has_alpha() {
        return img.to_rgb8();
    }
    let rgba = img.to_rgba8();
    let mut out = RgbImage::new(rgba.width(), rgba.height());
    for (o, p) in out.pixels_mut().zip(rgba.pixels()) {
        let a = p[3] as u32;
        for c in 0..3 {
            o[c] = ((p[c] as u32 * a + 255 * (255 - a) + 127) / 255) as u8;
        }
    }
    out
}

pub fn save(img: &DynamicImage, output: &Path, to: Format, ctx: &Ctx) -> Result<()> {
    let q = ctx.opts.quality.clamp(1, 100);
    match to {
        Format::Jpg => {
            let rgb = flatten_white(img);
            let mut w = BufWriter::new(File::create(output)?);
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut w, q).encode_image(&rgb)?;
        }
        Format::Png => img.save_with_format(output, ImageFormat::Png)?,
        Format::Bmp => img.save_with_format(output, ImageFormat::Bmp)?,
        Format::Tiff => img.save_with_format(output, ImageFormat::Tiff)?,
        Format::Tga => DynamicImage::ImageRgba8(img.to_rgba8()).save_with_format(output, ImageFormat::Tga)?,
        Format::Gif => DynamicImage::ImageRgba8(img.to_rgba8()).save_with_format(output, ImageFormat::Gif)?,
        Format::Ico => {
            // ICO는 한 변이 최대 256px인 정사각형: 비율을 지키며 줄이고 남는 곳은 투명하게
            let fit = if img.width() > 256 || img.height() > 256 {
                img.resize(256, 256, image::imageops::FilterType::Lanczos3)
            } else {
                img.clone()
            };
            let side = fit.width().max(fit.height());
            let mut canvas = RgbaImage::new(side, side);
            let x = ((side - fit.width()) / 2) as i64;
            let y = ((side - fit.height()) / 2) as i64;
            image::imageops::overlay(&mut canvas, &fit.to_rgba8(), x, y);
            DynamicImage::ImageRgba8(canvas).save_with_format(output, ImageFormat::Ico)?;
        }
        Format::Webp => {
            if q >= 100 || !ffmpeg::available() {
                // 무손실 WebP는 순수 Rust 인코더로 충분
                let rgba = img.to_rgba8();
                let w = BufWriter::new(File::create(output)?);
                image::codecs::webp::WebPEncoder::new_lossless(w).encode(
                    &rgba,
                    rgba.width(),
                    rgba.height(),
                    image::ExtendedColorType::Rgba8,
                )?;
            } else {
                via_ffmpeg(img, output, &["-c:v", "libwebp", "-quality", &q.to_string()], ctx)?;
            }
        }
        Format::Avif => {
            // 화질 100 → crf 18, 85 → 27, 50 → 48 (숫자가 작을수록 고화질)
            let crf = ((100 - q as i32) as f32 * 0.6 + 18.0).round().clamp(0.0, 63.0) as i32;
            via_ffmpeg(
                img,
                output,
                &[
                    "-c:v", "libaom-av1", "-still-picture", "1", "-crf", &crf.to_string(),
                    "-cpu-used", "6", "-pix_fmt", "yuv420p", "-f", "avif",
                ],
                ctx,
            )?;
        }
        _ => bail!("{}로 저장할 수 없습니다", to.name()),
    }
    Ok(())
}

/// 임시 PNG를 만든 뒤 ffmpeg로 인코딩한다 (손실 WebP, AVIF).
fn via_ffmpeg(img: &DynamicImage, output: &Path, codec: &[&str], ctx: &Ctx) -> Result<()> {
    let tmp = TempFile::new("png");
    img.save_with_format(&tmp.0, ImageFormat::Png)?;
    let mut args: Vec<OsString> = vec!["-i".into(), tmp.0.clone().into(), "-frames:v".into(), "1".into()];
    args.extend(codec.iter().map(OsString::from));
    args.push(output.into());
    ffmpeg::run(&args, &|_| {}, ctx.cancel)
}
