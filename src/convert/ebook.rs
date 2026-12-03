//! EPUB 읽기·쓰기.
//! EPUB은 사실 ZIP 파일이다. 안에 장(chapter)마다 XHTML 파일이 있고, content.opf가
//! "어떤 순서로 읽는지(spine)"를 알려준다.

use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::Write;
use std::path::{Component, Path, PathBuf};

use anyhow::{Context, Result, bail};

use super::web::escape;

/// 풀어놓은 EPUB 한 권
pub struct Book {
    /// 풀어놓은 폴더
    pub root: PathBuf,
    pub title: String,
    /// 읽는 순서대로 장 파일의 실제 경로
    pub chapters: Vec<PathBuf>,
}

/// EPUB을 `dir`에 풀고 목차 순서를 읽는다.
pub fn unpack(epub: &Path, dir: &Path) -> Result<Book> {
    let mut zip = zip::ZipArchive::new(std::io::BufReader::new(std::fs::File::open(epub)?))
        .context("EPUB(ZIP) 파일을 열 수 없습니다")?;
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i)?;
        let Some(name) = entry.enclosed_name() else { continue }; // ../ 같은 위험한 경로는 무시
        let path = dir.join(name);
        if entry.is_dir() {
            std::fs::create_dir_all(&path)?;
        } else {
            if let Some(p) = path.parent() {
                std::fs::create_dir_all(p)?;
            }
            std::io::copy(&mut entry, &mut std::fs::File::create(&path)?)?;
        }
    }

    // META-INF/container.xml → content.opf 위치
    let container = std::fs::read_to_string(dir.join("META-INF/container.xml"))
        .context("EPUB 안에 META-INF/container.xml이 없습니다")?;
    let doc = roxmltree::Document::parse(&container).context("container.xml을 읽을 수 없습니다")?;
    let opf_rel = doc
        .descendants()
        .find(|n| n.has_tag_name("rootfile"))
        .and_then(|n| n.attribute("full-path"))
        .context("content.opf 위치를 찾을 수 없습니다")?;
    let opf_path = dir.join(super::typeset::html::url_decode(opf_rel));
    let opf_dir = opf_path.parent().unwrap_or(dir).to_path_buf();
    let opf = std::fs::read_to_string(&opf_path).context("content.opf를 읽을 수 없습니다")?;
    let doc = roxmltree::Document::parse(&opf).context("content.opf를 해석할 수 없습니다")?;

    let title = doc
        .descendants()
        .find(|n| n.tag_name().name() == "title")
        .and_then(|n| n.text())
        .unwrap_or("")
        .trim()
        .to_string();
    let manifest: HashMap<&str, &str> = doc
        .descendants()
        .filter(|n| n.has_tag_name("item"))
        .filter_map(|n| Some((n.attribute("id")?, n.attribute("href")?)))
        .collect();
    let chapters: Vec<PathBuf> = doc
        .descendants()
        .filter(|n| n.has_tag_name("itemref"))
        .filter(|n| n.attribute("linear") != Some("no"))
        .filter_map(|n| manifest.get(n.attribute("idref")?))
        .map(|href| opf_dir.join(super::typeset::html::url_decode(href.split('#').next().unwrap_or(href))))
        .filter(|p| p.is_file())
        .collect();
    if chapters.is_empty() {
        bail!("EPUB에 읽을 장(chapter)이 없습니다");
    }
    Ok(Book { root: dir.to_path_buf(), title, chapters })
}

/// 모든 장을 차례로 읽어 하나의 문서로 (장마다 새 쪽에서 시작)
pub fn to_document(book: &Book) -> super::typeset::Document {
    use super::typeset::{Block, Document, html};
    let mut doc = Document { title: book.title.clone(), ..Default::default() };
    let root = std::path::absolute(&book.root).unwrap_or_else(|_| book.root.clone());
    for (i, ch) in book.chapters.iter().enumerate() {
        let Ok(raw) = std::fs::read(ch) else { continue };
        let text = super::doc::decode_text(&raw);
        let dir = ch.parent().unwrap_or(&root).to_path_buf();
        // 그림 주소는 장 파일 기준 상대 경로. 책 폴더 밖으로 나가는 주소는 읽지 않는다
        let resolve = |src: &str| -> Option<Vec<u8>> {
            if src.starts_with("data:") {
                return html::data_url(src);
            }
            if src.contains("://") {
                return None;
            }
            let rel = html::url_decode(src.split(['#', '?']).next().unwrap_or(src));
            let p = std::path::absolute(dir.join(rel)).ok()?;
            let p = normalize(&p);
            if !p.starts_with(&root) {
                return None;
            }
            std::fs::read(p).ok()
        };
        if i > 0 {
            doc.blocks.push(Block::PageBreak);
        }
        html::append(&mut doc, &text, &resolve);
    }
    doc
}

/// "a/b/../c" → "a/c" (실제 파일 시스템을 보지 않고 글자로만)
fn normalize(p: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            c => out.push(c),
        }
    }
    out
}

/// 모든 장의 글자만 뽑는다
pub fn book_text(book: &Book) -> Result<String> {
    let mut text = String::new();
    if !book.title.is_empty() {
        text.push_str(&book.title);
        text.push_str("\n\n");
    }
    for ch in &book.chapters {
        let raw = std::fs::read(ch)?;
        text.push_str(&super::web::html_to_text(&String::from_utf8_lossy(&raw)));
        text.push('\n');
    }
    Ok(text)
}

// ---------------- EPUB 만들기 ----------------

pub enum Content {
    /// 장마다 문단 목록
    Text(Vec<Vec<String>>),
    /// 쪽마다 JPEG 그림 (글자를 뽑을 수 없는 PDF용)
    Pages(Vec<(u32, u32, Vec<u8>)>),
}

/// 최소한의 EPUB 3 파일을 쓴다.
pub fn write_epub(output: &Path, title: &str, content: Content) -> Result<()> {
    let mut zip = zip::ZipWriter::new(std::io::BufWriter::new(std::fs::File::create(output)?));
    let stored = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let deflated = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    // 규칙: 첫 파일은 압축하지 않은 "mimetype"
    zip.start_file("mimetype", stored)?;
    zip.write_all(b"application/epub+zip")?;
    zip.start_file("META-INF/container.xml", deflated)?;
    zip.write_all(br#"<?xml version="1.0" encoding="UTF-8"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
<rootfiles><rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/></rootfiles>
</container>"#)?;

    let t = escape(title);
    let mut manifest = String::new();
    let mut spine = String::new();
    let mut nav = String::new();
    let fixed = matches!(content, Content::Pages(_));
    let xhtml = |head_extra: &str, body: &str| {
        format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE html>\n<html xmlns=\"http://www.w3.org/1999/xhtml\" xmlns:epub=\"http://www.idpf.org/2007/ops\" lang=\"ko\">\n<head><meta charset=\"utf-8\"/><title>{t}</title>{head_extra}</head>\n<body>\n{body}</body></html>\n"
        )
    };
    match content {
        Content::Text(chapters) => {
            for (i, paras) in chapters.iter().enumerate() {
                let id = format!("c{:04}", i + 1);
                let mut body = String::new();
                for p in paras {
                    let _ = writeln!(body, "<p>{}</p>", escape(p));
                }
                zip.start_file(format!("OEBPS/{id}.xhtml"), deflated)?;
                zip.write_all(xhtml("", &body).as_bytes())?;
                let _ = writeln!(manifest, r#"<item id="{id}" href="{id}.xhtml" media-type="application/xhtml+xml"/>"#);
                let _ = writeln!(spine, r#"<itemref idref="{id}"/>"#);
                let _ = writeln!(nav, r#"<li><a href="{id}.xhtml">{}</a></li>"#, i + 1);
            }
        }
        Content::Pages(pages) => {
            for (i, (w, h, jpg)) in pages.iter().enumerate() {
                let id = format!("p{:04}", i + 1);
                zip.start_file(format!("OEBPS/{id}.jpg"), stored)?;
                zip.write_all(jpg)?;
                let head = format!(r#"<meta name="viewport" content="width={w}, height={h}"/><style>body{{margin:0}}img{{width:100%;height:100%}}</style>"#);
                zip.start_file(format!("OEBPS/{id}.xhtml"), deflated)?;
                zip.write_all(xhtml(&head, &format!(r#"<img src="{id}.jpg" alt=""/>"#)).as_bytes())?;
                let _ = writeln!(manifest, r#"<item id="{id}" href="{id}.xhtml" media-type="application/xhtml+xml"/>"#);
                let _ = writeln!(manifest, r#"<item id="{id}i" href="{id}.jpg" media-type="image/jpeg"/>"#);
                let _ = writeln!(spine, r#"<itemref idref="{id}"/>"#);
                let _ = writeln!(nav, r#"<li><a href="{id}.xhtml">{}</a></li>"#, i + 1);
            }
        }
    }
    zip.start_file("OEBPS/nav.xhtml", deflated)?;
    zip.write_all(xhtml("", &format!("<nav epub:type=\"toc\"><h1>{t}</h1><ol>\n{nav}</ol></nav>\n")).as_bytes())?;

    // 고유 식별자: 제목과 시각으로 만든 값
    let id = format!("urn:fconv:{:x}", std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)?.as_nanos());
    let layout = if fixed { r#"<meta property="rendition:layout">pre-paginated</meta>"# } else { "" };
    let opf = format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="bookid" prefix="rendition: http://www.idpf.org/vocab/rendition/#">
<metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
<dc:identifier id="bookid">{id}</dc:identifier>
<dc:title>{t}</dc:title>
<dc:language>ko</dc:language>
<meta property="dcterms:modified">2000-01-01T00:00:00Z</meta>
{layout}
</metadata>
<manifest>
<item id="nav" href="nav.xhtml" media-type="application/xhtml+xml" properties="nav"/>
{manifest}</manifest>
<spine>
{spine}</spine>
</package>
"#
    );
    zip.start_file("OEBPS/content.opf", deflated)?;
    zip.write_all(opf.as_bytes())?;
    zip.finish()?.flush()?;
    Ok(())
}

/// PDF에서 뽑은 쪽별 글자 → 문단 목록. 줄 끝에서 끊긴 문장은 이어 붙인다.
pub fn paragraphs(page: &str) -> Vec<String> {
    let mut paras = Vec::new();
    let mut cur = String::new();
    for line in page.lines().map(str::trim) {
        if line.is_empty() {
            if !cur.is_empty() {
                paras.push(std::mem::take(&mut cur));
            }
            continue;
        }
        if !cur.is_empty() {
            // 영어처럼 띄어쓰는 글이면 공백을, 하이픈으로 끊긴 단어면 그냥 붙인다
            if cur.ends_with('-') {
                cur.pop();
            } else {
                cur.push(' ');
            }
        }
        cur.push_str(line);
    }
    if !cur.is_empty() {
        paras.push(cur);
    }
    paras
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn norm() {
        assert_eq!(normalize(Path::new("C:/a/b/../c/./d.png")), PathBuf::from("C:/a/c/d.png"));
    }

    #[test]
    fn paras() {
        assert_eq!(paragraphs("Hello\nworld\n\nNext-\nline"), vec!["Hello world", "Nextline"]);
    }
}
