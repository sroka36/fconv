//! 문서 변환을 한곳에서 나눠 보낸다. 외부 프로그램은 쓰지 않는다.
//! - PDF → 그림 / EPUB / TXT                 : pdf.rs(hayro, pdf-extract), ebook.rs
//! - DOCX·PPTX·ODT·RTF·DOC·PPT·HWP·HWPX·EPUB·HTML·MD·TXT
//!     → 문서 모델(typeset) → PDF(Typst 조판) → 필요하면 쪽마다 그림
//!     → 문서 모델 → DOCX(Word, docx_out.rs)

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;

use anyhow::{Result, bail};

use super::typeset::{self, Document, html};
use super::{Ctx, TempDir, ebook, pdf, web};
use crate::formats::{Category, Format};

pub fn convert(input: &Path, from: Format, output: &Path, to: Format, ctx: &Ctx) -> Result<PathBuf> {
    use Format::*;
    let done = |r: Result<()>| r.map(|_| output.to_path_buf());
    let is_image = to.category() == Category::Image;
    match (from, to) {
        (Md, Html) => done(std::fs::write(output, markdown_page(input)?).map_err(Into::into)),
        (Epub, Txt) => {
            let dir = TempDir::new()?;
            let book = ebook::unpack(input, &dir.0)?;
            done(std::fs::write(output, ebook::book_text(&book)?).map_err(Into::into))
        }
        (Pdf, Txt) => {
            let pages = pdf::extract_text(&std::fs::read(input)?)?;
            if pdf::is_mostly_image(&pages) {
                bail!("이 PDF에는 뽑을 수 있는 글자가 거의 없습니다 (스캔한 문서일 수 있음)");
            }
            done(std::fs::write(output, pages.join("\n\n")).map_err(Into::into))
        }
        (Pdf, Epub) => done(pdf_to_epub(input, output, ctx)),
        (Pdf, _) if is_image => pdf::to_images(std::fs::read(input)?, output, to, ctx, 0.0),
        (_, Txt) => {
            let doc = read_document(input, from)?;
            done(std::fs::write(output, doc.to_text()).map_err(Into::into))
        }
        (_, Docx) => {
            let doc = read_document(input, from)?;
            (ctx.progress)(0.5);
            done(typeset::docx_out::write(&doc, output))
        }
        _ if is_image || to == Pdf => {
            let doc = read_document(input, from)?;
            (ctx.progress)(0.3);
            if ctx.cancel.load(Ordering::Relaxed) {
                bail!("취소됨");
            }
            let bytes = doc.to_pdf()?;
            (ctx.progress)(0.7);
            if to == Pdf {
                std::fs::write(output, bytes)?;
                Ok(output.to_path_buf())
            } else {
                pdf::to_images(bytes, output, to, ctx, 0.7)
            }
        }
        _ => bail!("{} → {} 변환은 지원하지 않습니다", from.name(), to.name()),
    }
}

/// 형식에 맞는 읽기 도구로 문서를 읽는다
fn read_document(input: &Path, from: Format) -> Result<Document> {
    use Format::*;
    let title = stem(input);
    Ok(match from {
        Docx => typeset::docx::read(input, &title)?,
        Odt => typeset::odt::read(input, &title)?,
        Rtf => typeset::rtf::read(&std::fs::read(input)?, &title)?,
        Doc => typeset::legacy::read_doc(input, &title)?,
        Pptx => typeset::pptx::read(input, &title)?,
        Ppt => typeset::legacy::read_ppt(input, &title)?,
        Hwp => typeset::hwp::read(input, &title)?,
        Hwpx => typeset::hwpx::read(input, &title)?,
        Txt => typeset::from_text(&decode_text(&std::fs::read(input)?), &title),
        Epub => {
            let dir = TempDir::new()?;
            let book = ebook::unpack(input, &dir.0)?;
            let mut doc = ebook::to_document(&book);
            if doc.title.is_empty() {
                doc.title = title;
            }
            doc
        }
        Html | Md => {
            let text = decode_text(&std::fs::read(input)?);
            let (body, title) = if from == Md {
                (markdown_body(&text), title)
            } else {
                let t = html::title_of(&text).unwrap_or(title);
                (text, t)
            };
            let mut doc = Document { title, ..Default::default() };
            let dir = std::path::absolute(input)?.parent().map(Path::to_path_buf).unwrap_or_default();
            html::append(&mut doc, &body, &|src| local_resource(&dir, src));
            doc
        }
        _ => bail!("{} 문서는 읽을 수 없습니다", from.name()),
    })
}

/// 문서 속 그림 주소 → 바이트. 인터넷 주소는 받지 않는다 (오프라인·개인정보)
fn local_resource(dir: &Path, src: &str) -> Option<Vec<u8>> {
    let src = src.trim();
    if src.starts_with("data:") {
        return html::data_url(src);
    }
    let path = if let Some(rest) = src.strip_prefix("file:///") {
        PathBuf::from(html::url_decode(rest))
    } else if src.contains("://") || src.starts_with("//") {
        return None;
    } else {
        dir.join(html::url_decode(src.split(['#', '?']).next().unwrap_or(src)))
    };
    // 너무 큰 파일은 그림이 아닐 것이므로 건너뛴다
    let meta = std::fs::metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > 200 << 20 {
        return None;
    }
    std::fs::read(path).ok()
}

fn stem(p: &Path) -> String {
    p.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default()
}

/// PDF → EPUB. 글자를 뽑을 수 있으면 글자 위주의 전자책(글자 크기 조절 가능),
/// 스캔본이면 쪽 그림을 그대로 넣은 고정 배치 전자책을 만든다.
fn pdf_to_epub(input: &Path, output: &Path, ctx: &Ctx) -> Result<()> {
    let bytes = std::fs::read(input)?;
    let title = stem(input);
    let pages = pdf::extract_text(&bytes).unwrap_or_default();
    (ctx.progress)(0.3);
    if !pages.is_empty() && !pdf::is_mostly_image(&pages) {
        // 10쪽씩 묶어서 한 장(chapter)으로
        let chapters: Vec<Vec<String>> = pages
            .chunks(10)
            .map(|c| c.iter().flat_map(|p| ebook::paragraphs(p)).collect())
            .collect();
        return ebook::write_epub(output, &title, ebook::Content::Text(chapters));
    }
    let doc = pdf::open(bytes)?;
    let mut imgs = Vec::new();
    pdf::render_pages(&doc, 110.0, ctx, (0.3, 0.95), |_, img| {
        let rgb = img.to_rgb8();
        let mut jpg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpg, 80).encode_image(&rgb)?;
        imgs.push((rgb.width(), rgb.height(), jpg));
        Ok(())
    })?;
    ebook::write_epub(output, &title, ebook::Content::Pages(imgs))
}

/// 글자 파일을 읽는다: UTF-8(BOM 포함), UTF-16, 아니면 한국어 윈도우 기본(CP949)
pub fn decode_text(b: &[u8]) -> String {
    if let Some(rest) = b.strip_prefix(&[0xEF, 0xBB, 0xBF]) {
        return String::from_utf8_lossy(rest).into_owned();
    }
    if b.starts_with(&[0xFF, 0xFE]) {
        return encoding_rs::UTF_16LE.decode(b).0.into_owned();
    }
    if b.starts_with(&[0xFE, 0xFF]) {
        return encoding_rs::UTF_16BE.decode(b).0.into_owned();
    }
    match std::str::from_utf8(b) {
        Ok(s) => s.to_string(),
        Err(_) => encoding_rs::EUC_KR.decode(b).0.into_owned(),
    }
}

/// 이미지 한 장을 한 쪽짜리 PDF로 만든다. 사진은 JPEG 그대로 PDF 안에 넣는다.
/// WMF·EMF → 그림 크기 그대로인 한 쪽짜리 PDF (선과 글자는 벡터 그대로)
pub fn metafile_to_pdf(input: &Path, output: &Path) -> Result<()> {
    let svg = super::image::metafile_svg(input)?;
    let mut doc = Document { title: stem(input), ..Default::default() };
    let file = doc.add_image(svg.into_bytes()).ok_or_else(|| anyhow::anyhow!("그림을 넣을 수 없습니다"))?;
    let (w, h) = typeset::svg_size(doc.files.get(&file).map(Vec::as_slice).unwrap_or(&[])).unwrap_or((595.0, 842.0));
    doc.page = typeset::PageSetup { width: w.max(10.0), height: h.max(10.0), margin: [0.0; 4] };
    doc.blocks.push(typeset::Block::Para(typeset::Para {
        inlines: vec![typeset::Inline::Image(typeset::Image { file, width: Some(w), height: Some(h) })],
        ..Default::default()
    }));
    std::fs::write(output, doc.to_pdf()?)?;
    Ok(())
}

pub fn image_to_pdf(input: &Path, from: Format, output: &Path, ctx: &Ctx) -> Result<()> {
    let img = super::image::load(input, from, ctx)?;
    let rgb = super::image::flatten_white(&img);
    let (w, h) = rgb.dimensions();
    let mut jpeg = Vec::new();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, ctx.opts.quality.clamp(1, 100))
        .encode_image(&rgb)?;
    // 96dpi 기준: 1px = 0.75pt
    let (pw, ph) = (w as f32 * 0.75, h as f32 * 0.75);
    std::fs::write(output, write_pdf(&jpeg, w, h, pw, ph))?;
    Ok(())
}

fn write_pdf(jpeg: &[u8], w: u32, h: u32, pw: f32, ph: f32) -> Vec<u8> {
    let content = format!("q {pw:.2} 0 0 {ph:.2} 0 0 cm /Im0 Do Q");
    let mut out: Vec<u8> = b"%PDF-1.4\n%\xE2\xE3\xCF\xD3\n".to_vec();
    let mut offsets = Vec::new();
    let mut obj = |out: &mut Vec<u8>, body_head: String, stream: Option<&[u8]>| {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{body_head}", offsets.len()).as_bytes());
        if let Some(s) = stream {
            out.extend_from_slice(b"\nstream\n");
            out.extend_from_slice(s);
            out.extend_from_slice(b"\nendstream");
        }
        out.extend_from_slice(b"\nendobj\n");
    };
    obj(&mut out, "<< /Type /Catalog /Pages 2 0 R >>".into(), None);
    obj(&mut out, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(), None);
    obj(
        &mut out,
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {pw:.2} {ph:.2}] \
             /Resources << /XObject << /Im0 4 0 R >> >> /Contents 5 0 R >>"
        ),
        None,
    );
    obj(
        &mut out,
        format!(
            "<< /Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceRGB \
             /BitsPerComponent 8 /Filter /DCTDecode /Length {} >>",
            jpeg.len()
        ),
        Some(jpeg),
    );
    obj(&mut out, format!("<< /Length {} >>", content.len()), Some(content.as_bytes()));

    let xref = out.len();
    let mut tail = format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len() + 1);
    for o in &offsets {
        let _ = writeln!(tail, "{o:010} 00000 n ");
    }
    let _ = write!(tail, "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", offsets.len() + 1);
    out.extend_from_slice(tail.as_bytes());
    out
}

/// Markdown → HTML 본문 (표·취소선·각주 등 확장 문법 포함)
fn markdown_body(text: &str) -> String {
    use pulldown_cmark::{Options, Parser, html};
    let mut body = String::new();
    html::push_html(&mut body, Parser::new_ext(text, Options::all()));
    body
}

/// Markdown → 바로 열어볼 수 있는 HTML 한 장.
/// 상대 경로 그림이 보이도록 원본 폴더를 <base>로 지정한다.
fn markdown_page(input: &Path) -> Result<String> {
    let text = decode_text(&std::fs::read(input)?);
    let body = markdown_body(&text);
    let title = web::escape(&stem(input));
    let dir = std::path::absolute(input)?.parent().map(|d| d.to_path_buf()).unwrap_or_default();
    let base = web::file_url(&dir.join("x"));
    let base = base.trim_end_matches('x');
    let csp = web::NO_SCRIPT;
    Ok(format!(
        r#"<!DOCTYPE html>
<html lang="ko"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<base href="{base}">
{csp}
<title>{title}</title>
<style>
body{{max-width:46rem;margin:2rem auto;padding:0 1rem;font:16px/1.7 "Malgun Gothic",system-ui,sans-serif;color:#222}}
pre{{background:#f5f5f5;padding:1rem;overflow:auto;border-radius:6px;white-space:pre-wrap}}
code{{font-family:Consolas,monospace}} table{{border-collapse:collapse}}
td,th{{border:1px solid #ccc;padding:.3rem .6rem}} img{{max-width:100%}}
blockquote{{border-left:4px solid #ddd;margin:0;padding-left:1rem;color:#555}}
@media print{{body{{margin:0;max-width:none}}}}
</style></head><body>
{body}</body></html>
"#
    ))
}
