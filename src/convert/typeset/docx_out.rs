//! 문서 모델(Document) → DOCX(Word) 쓰기. HWP·HWPX·DOC·RTF·ODT 등 어떤 형식으로 읽었든
//! 같은 문서 모델로 모이므로, 이것 하나로 모두 Word 파일로 저장할 수 있다.
//!
//! DOCX는 zip 안의 XML 묶음이다:
//!   [Content_Types].xml        파일마다 종류 알림
//!   _rels/.rels                본문(word/document.xml)이 어디 있는지
//!   word/document.xml          본문: <w:p> 문단 → <w:r> 글자 조각 → <w:t> 글자
//!   word/styles.xml            기본 글꼴·제목 모양 등 스타일
//!   word/numbering.xml         글머리표·번호 목록 모양
//!   word/footnotes.xml         각주 내용
//!   word/header1.xml …         머리글·바닥글
//!   word/media/image1.png …    그림
//!   word/_rels/*.rels          각 XML이 가리키는 그림·링크·머리글 (rId 번호로 찾는다)
//! 단위: 쪽·여백·표 폭은 twip(1pt = 20), 글자 크기는 반 pt, 그림 크기는 EMU(1pt = 12700).

use std::collections::HashMap;
use std::fmt::Write as _;
use std::io::Write as _;
use std::path::Path;

use anyhow::Result;

use super::{Align, Block, Cell, Chart, Document, Field, Image, Inline, PageSetup, PlacedContent, Style, VAlign, safe_link};

const NS: &str = r#"xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main" xmlns:r="http://schemas.openxmlformats.org/officeDocument/2006/relationships" xmlns:wp="http://schemas.openxmlformats.org/drawingml/2006/wordprocessingDrawing" xmlns:a="http://schemas.openxmlformats.org/drawingml/2006/main" xmlns:pic="http://schemas.openxmlformats.org/drawingml/2006/picture""#;
const REL_IMAGE: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships/image";
const REL_LINK: &str = "http://schemas.openxmlformats.org/officeDocument/2006/relationships/hyperlink";

/// pt → twip
fn tw(pt: f32) -> i64 {
    (pt * 20.0).round() as i64
}

fn hex(c: [u8; 3]) -> String {
    format!("{:02X}{:02X}{:02X}", c[0], c[1], c[2])
}

/// XML 특수문자를 바꾸고, XML에 넣을 수 없는 제어 문자는 버린다
fn esc(s: &str) -> String {
    let mut o = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '&' => o.push_str("&amp;"),
            '<' => o.push_str("&lt;"),
            '>' => o.push_str("&gt;"),
            '"' => o.push_str("&quot;"),
            '\t' | '\n' | '\r' => o.push(c),
            c if (c as u32) < 0x20 || c == '\u{FFFE}' || c == '\u{FFFF}' => {}
            c => o.push(c),
        }
    }
    o
}

/// 파일 조각(part)마다 따로 가지는 관계(rels) 목록: 0 본문, 1 각주, 2~5 머리글·바닥글
const PART_DOC: usize = 0;
const PART_NOTES: usize = 1;

/// 문단을 쓸 때 바깥에서 물려받는 것들
#[derive(Clone, Default)]
struct Ctx {
    /// 문단 스타일 (인용 "Quote", 각주 "FootnoteText" 등)
    style: Option<&'static str>,
    /// 목록 번호 (num 번호, 단계) — 항목의 첫 문단에만
    num: Option<(usize, u32)>,
    /// 목록 항목 안의 둘째 문단부터: 번호 없이 들여쓰기만
    indent: f32,
    /// 표 머리 행: 굵게
    bold: bool,
    /// 지금 자리의 폭(pt) — 그림·안쪽 표가 넘치지 않게
    width: f32,
    /// 목록 단계 (안쪽 목록일수록 +1)
    level: u32,
}

struct Writer<'d> {
    doc: &'d Document,
    /// 조각마다의 관계: (종류, 대상, 바깥 주소인지)
    rels: Vec<Vec<(&'static str, String, bool)>>,
    cur: usize,
    /// 조각마다 그림 파일 → rId
    img_rel: Vec<HashMap<String, String>>,
    /// 그림 이름 → (word/media 안 이름, 원래 크기 pt)
    media_of: HashMap<String, Option<(String, f32, f32)>>,
    media: Vec<(String, Vec<u8>)>,
    footnotes: Vec<String>,
    /// 목록 번호 인스턴스: 번호 목록인지, 단계
    nums: Vec<(bool, u32)>,
    pic_id: u32,
    has_first_page: bool,
}

pub fn write(doc: &Document, output: &Path) -> Result<()> {
    let mut w = Writer {
        doc,
        rels: vec![Vec::new(); 6],
        cur: PART_DOC,
        img_rel: vec![HashMap::new(); 6],
        media_of: HashMap::new(),
        media: Vec::new(),
        footnotes: Vec::new(),
        nums: Vec::new(),
        pic_id: 0,
        has_first_page: false,
    };

    // 머리글·바닥글 (2: 머리글, 3: 첫 쪽 머리글, 4: 바닥글, 5: 첫 쪽 바닥글)
    let mut hf_parts: Vec<(usize, &str, String)> = Vec::new();
    let page_w = doc.page.width - doc.page.margin[1] - doc.page.margin[3];
    for (base, kind, hf) in [(2, "header", &doc.header), (4, "footer", &doc.footer)] {
        let Some(hf) = hf else { continue };
        let tag = if kind == "header" { "hdr" } else { "ftr" };
        let style = if kind == "header" { "Header" } else { "Footer" };
        for (k, blocks) in [(0, Some(&hf.default)), (1, hf.first.as_ref())] {
            let Some(blocks) = blocks else { continue };
            w.cur = base + k;
            let ctx = Ctx { style: Some(style), width: page_w, ..Default::default() };
            let mut body = String::new();
            w.blocks(&mut body, blocks, &ctx);
            if !body.ends_with("</w:p>") {
                body.push_str("<w:p/>");
            }
            if k == 1 {
                w.has_first_page = true;
            }
            hf_parts.push((base + k, kind, format!(r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:{tag} {NS}>{body}</w:{tag}>"#)));
        }
    }

    // 본문: 구역이 바뀌면 그 앞 문단에 앞 구역의 쪽 설정(sectPr)을 붙인다
    w.cur = PART_DOC;
    let mut body = String::new();
    let mut page = doc.page;
    let mut started = false;
    for b in &doc.blocks {
        match b {
            Block::Section(ps) => {
                if started {
                    let _ = write!(body, "<w:p><w:pPr>{}</w:pPr></w:p>", w.sect_pr(&page, &hf_parts));
                }
                page = *ps;
            }
            b => {
                started = true;
                let ctx = Ctx { width: page.width - page.margin[1] - page.margin[3], ..Default::default() };
                w.block(&mut body, b, &ctx);
            }
        }
    }
    let final_sect = w.sect_pr(&page, &hf_parts);
    let document = format!(r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:document {NS}><w:body>{body}{final_sect}</w:body></w:document>"#);

    // 본문이 가리키는 고정 관계들
    let mut doc_rels = std::mem::take(&mut w.rels[PART_DOC]);
    let fixed = [
        ("http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles", "styles.xml"),
        ("http://schemas.openxmlformats.org/officeDocument/2006/relationships/numbering", "numbering.xml"),
        ("http://schemas.openxmlformats.org/officeDocument/2006/relationships/settings", "settings.xml"),
        ("http://schemas.openxmlformats.org/officeDocument/2006/relationships/footnotes", "footnotes.xml"),
    ];
    for (k, t) in fixed {
        doc_rels.push((k, t.into(), false));
    }
    for (part, kind, _) in &hf_parts {
        let rel = if *kind == "header" {
            "http://schemas.openxmlformats.org/officeDocument/2006/relationships/header"
        } else {
            "http://schemas.openxmlformats.org/officeDocument/2006/relationships/footer"
        };
        doc_rels.push((rel, format!("{kind}{part}.xml"), false));
    }
    // sect_pr이 쓴 머리글 rId("rIdHF{part}")를 실제 번호로 맞춘다
    let mut document = document;
    for (i, (_, target, _)) in doc_rels.iter().enumerate() {
        for (part, kind, _) in &hf_parts {
            if *target == format!("{kind}{part}.xml") {
                document = document.replace(&format!("\"rIdHF{part}\""), &format!("\"rId{}\"", i + 1));
            }
        }
    }

    // zip으로 묶기
    let mut z = zip::ZipWriter::new(std::io::BufWriter::new(std::fs::File::create(output)?));
    let opt = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    let stored = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
    let put = |z: &mut zip::ZipWriter<_>, name: &str, data: &[u8], compress: bool| -> Result<()> {
        z.start_file(name, if compress { opt } else { stored })?;
        z.write_all(data)?;
        Ok(())
    };

    let mut types = String::from(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Types xmlns="http://schemas.openxmlformats.org/package/2006/content-types"><Default Extension="rels" ContentType="application/vnd.openxmlformats-package.relationships+xml"/><Default Extension="xml" ContentType="application/xml"/><Default Extension="png" ContentType="image/png"/><Default Extension="jpeg" ContentType="image/jpeg"/><Default Extension="gif" ContentType="image/gif"/><Override PartName="/word/document.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.document.main+xml"/><Override PartName="/word/styles.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.styles+xml"/><Override PartName="/word/numbering.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.numbering+xml"/><Override PartName="/word/settings.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.settings+xml"/><Override PartName="/word/footnotes.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.footnotes+xml"/><Override PartName="/docProps/core.xml" ContentType="application/vnd.openxmlformats-package.core-properties+xml"/>"#,
    );
    for (part, kind, _) in &hf_parts {
        let _ = write!(
            types,
            r#"<Override PartName="/word/{kind}{part}.xml" ContentType="application/vnd.openxmlformats-officedocument.wordprocessingml.{kind}+xml"/>"#
        );
    }
    types.push_str("</Types>");
    put(&mut z, "[Content_Types].xml", types.as_bytes(), true)?;
    put(
        &mut z,
        "_rels/.rels",
        br#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships"><Relationship Id="rId1" Type="http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument" Target="word/document.xml"/><Relationship Id="rId2" Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/core-properties" Target="docProps/core.xml"/></Relationships>"#,
        true,
    )?;
    let core = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><cp:coreProperties xmlns:cp="http://schemas.openxmlformats.org/package/2006/metadata/core-properties" xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title>{}</dc:title></cp:coreProperties>"#,
        esc(&doc.title)
    );
    put(&mut z, "docProps/core.xml", core.as_bytes(), true)?;
    put(&mut z, "word/document.xml", document.as_bytes(), true)?;
    put(&mut z, "word/_rels/document.xml.rels", rels_xml(&doc_rels).as_bytes(), true)?;
    put(&mut z, "word/styles.xml", styles_xml(doc).as_bytes(), true)?;
    put(&mut z, "word/numbering.xml", numbering_xml(&w.nums).as_bytes(), true)?;
    put(&mut z, "word/settings.xml", SETTINGS.as_bytes(), true)?;
    let mut notes = String::from(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:footnotes "#,
    );
    let _ = write!(
        notes,
        r#"{NS}><w:footnote w:type="separator" w:id="-1"><w:p><w:pPr><w:spacing w:after="0" w:line="240" w:lineRule="auto"/></w:pPr><w:r><w:separator/></w:r></w:p></w:footnote><w:footnote w:type="continuationSeparator" w:id="0"><w:p><w:pPr><w:spacing w:after="0" w:line="240" w:lineRule="auto"/></w:pPr><w:r><w:continuationSeparator/></w:r></w:p></w:footnote>"#
    );
    for (i, n) in w.footnotes.iter().enumerate() {
        let _ = write!(notes, r#"<w:footnote w:id="{}">{n}</w:footnote>"#, i + 1);
    }
    notes.push_str("</w:footnotes>");
    put(&mut z, "word/footnotes.xml", notes.as_bytes(), true)?;
    if !w.rels[PART_NOTES].is_empty() {
        put(&mut z, "word/_rels/footnotes.xml.rels", rels_xml(&w.rels[PART_NOTES]).as_bytes(), true)?;
    }
    for (part, kind, xml) in &hf_parts {
        put(&mut z, &format!("word/{kind}{part}.xml"), xml.as_bytes(), true)?;
        if !w.rels[*part].is_empty() {
            put(&mut z, &format!("word/_rels/{kind}{part}.xml.rels"), rels_xml(&w.rels[*part]).as_bytes(), true)?;
        }
    }
    for (name, data) in &w.media {
        // 그림은 이미 압축돼 있으므로 다시 압축하지 않는다
        put(&mut z, &format!("word/media/{name}"), data, false)?;
    }
    z.finish()?.flush()?;
    Ok(())
}

fn rels_xml(rels: &[(&str, String, bool)]) -> String {
    let mut s = String::from(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><Relationships xmlns="http://schemas.openxmlformats.org/package/2006/relationships">"#,
    );
    for (i, (kind, target, external)) in rels.iter().enumerate() {
        let _ = write!(
            s,
            r#"<Relationship Id="rId{}" Type="{kind}" Target="{}"{}/>"#,
            i + 1,
            esc(target),
            if *external { r#" TargetMode="External""# } else { "" }
        );
    }
    s.push_str("</Relationships>");
    s
}

impl Writer<'_> {
    fn rel(&mut self, kind: &'static str, target: String, external: bool) -> String {
        let v = &mut self.rels[self.cur];
        v.push((kind, target, external));
        format!("rId{}", v.len())
    }

    /// 쪽 설정: 크기·방향·여백과 머리글·바닥글 연결
    fn sect_pr(&self, p: &PageSetup, hf: &[(usize, &str, String)]) -> String {
        let mut s = String::from("<w:sectPr>");
        for (part, kind, _) in hf {
            let ty = if part % 2 == 0 { "default" } else { "first" };
            let tag = if *kind == "header" { "headerReference" } else { "footerReference" };
            let _ = write!(s, r#"<w:{tag} w:type="{ty}" r:id="rIdHF{part}"/>"#);
        }
        let orient = if p.width > p.height { r#" w:orient="landscape""# } else { "" };
        let _ = write!(
            s,
            r#"<w:pgSz w:w="{}" w:h="{}"{orient}/><w:pgMar w:top="{}" w:right="{}" w:bottom="{}" w:left="{}" w:header="{}" w:footer="{}" w:gutter="0"/>"#,
            tw(p.width.max(36.0)),
            tw(p.height.max(36.0)),
            tw(p.margin[0]),
            tw(p.margin[1]),
            tw(p.margin[2]),
            tw(p.margin[3]),
            tw((p.margin[0] * 0.5).min(42.5)),
            tw((p.margin[2] * 0.5).min(42.5)),
        );
        if self.has_first_page {
            s.push_str("<w:titlePg/>");
        }
        s.push_str("</w:sectPr>");
        s
    }

    fn blocks(&mut self, out: &mut String, bs: &[Block], ctx: &Ctx) {
        for b in bs {
            self.block(out, b, ctx);
        }
    }

    fn block(&mut self, out: &mut String, b: &Block, ctx: &Ctx) {
        match b {
            Block::Para(p) => self.para(out, &p.inlines, p.align, p.indent, ctx, None),
            Block::Heading(level, inl) => self.para(out, inl, Align::Left, 0.0, ctx, Some((*level).clamp(1, 6))),
            Block::List { ordered, items } => self.list(out, *ordered, items, ctx),
            Block::Table { rows, header_rows, widths } => self.table(out, rows, *header_rows, widths, ctx),
            Block::Code(code) => {
                for line in code.split('\n') {
                    let _ = write!(out, r#"<w:p><w:pPr><w:pStyle w:val="Code"/></w:pPr>"#);
                    self.text_runs(out, line.trim_end_matches('\r'), &Style::default(), false);
                    out.push_str("</w:p>");
                }
            }
            Block::Quote(bs) => {
                let inner = Ctx { style: Some("Quote"), ..ctx.clone() };
                self.blocks(out, bs, &inner);
            }
            Block::Rule => out.push_str(
                r#"<w:p><w:pPr><w:pBdr><w:bottom w:val="single" w:sz="6" w:space="1" w:color="A0A0A0"/></w:pBdr></w:pPr></w:p>"#,
            ),
            Block::PageBreak => page_break(out),
            // 구역은 맨 바깥(write)에서 처리한다. 안쪽에서는 무시
            Block::Section(_) => {}
            Block::Chart(c) => self.chart(out, c, ctx),
            // 슬라이드는 쪽 하나에 글·그림을 차례로 놓는다 (위치는 버린다)
            Block::Slide(s) => {
                let mut items: Vec<_> = s.items.iter().collect();
                items.sort_by(|a, b| a.y.total_cmp(&b.y).then(a.x.total_cmp(&b.x)));
                for it in items {
                    match &it.content {
                        PlacedContent::Text { blocks, .. } => self.blocks(out, blocks, ctx),
                        PlacedContent::Image(file) => {
                            let img = Image { file: file.clone(), width: Some(it.w), height: Some(it.h) };
                            self.para(out, &[Inline::Image(img)], Align::Center, 0.0, ctx, None);
                        }
                        PlacedContent::Chart(c) => self.chart(out, c, ctx),
                        _ => {}
                    }
                }
                page_break(out);
            }
        }
    }

    fn list(&mut self, out: &mut String, ordered: bool, items: &[Vec<Block>], ctx: &Ctx) {
        let level = ctx.level.min(8);
        self.nums.push((ordered, level));
        let num = self.nums.len();
        let hang = 21.0 * (level + 1) as f32;
        for item in items {
            let mut first = true;
            for b in item {
                match b {
                    Block::Para(_) | Block::Heading(..) if first => {
                        let c = Ctx { num: Some((num, level)), indent: 0.0, ..ctx.clone() };
                        self.block(out, b, &c);
                        first = false;
                    }
                    Block::List { .. } => {
                        let c = Ctx { level: level + 1, num: None, ..ctx.clone() };
                        self.block(out, b, &c);
                    }
                    _ => {
                        if first {
                            // 항목이 문단으로 시작하지 않으면 번호만 있는 빈 문단을 먼저 둔다
                            let c = Ctx { num: Some((num, level)), ..ctx.clone() };
                            self.para(out, &[], Align::Left, 0.0, &c, None);
                            first = false;
                        }
                        let c = Ctx { num: None, indent: ctx.indent.max(hang), width: ctx.width - hang, ..ctx.clone() };
                        self.block(out, b, &c);
                    }
                }
            }
            if first {
                let c = Ctx { num: Some((num, level)), ..ctx.clone() };
                self.para(out, &[], Align::Left, 0.0, &c, None);
            }
        }
    }

    fn para(&mut self, out: &mut String, inl: &[Inline], align: Align, indent: f32, ctx: &Ctx, heading: Option<u8>) {
        out.push_str("<w:p>");
        let mut ppr = String::new();
        if let Some(h) = heading {
            let _ = write!(ppr, r#"<w:pStyle w:val="Heading{h}"/>"#);
        } else if let Some(s) = ctx.style {
            let _ = write!(ppr, r#"<w:pStyle w:val="{s}"/>"#);
        }
        if let Some((num, lvl)) = ctx.num {
            let _ = write!(ppr, r#"<w:numPr><w:ilvl w:val="{lvl}"/><w:numId w:val="{num}"/></w:numPr>"#);
        }
        // 따로 한 줄을 차지하는 수식만 있는 문단은 가운데로
        let display_math = !inl.is_empty()
            && inl.iter().all(|i| match i {
                Inline::Math { display, .. } => *display,
                Inline::Text(t, _) => t.trim().is_empty(),
                _ => false,
            })
            && inl.iter().any(|i| matches!(i, Inline::Math { .. }));
        let jc = match (align, display_math) {
            (_, true) | (Align::Center, _) => Some("center"),
            (Align::Right, _) => Some("right"),
            (Align::Justify, _) => Some("both"),
            (Align::Left, _) => None,
        };
        let left = indent.max(0.0) + ctx.indent;
        if left > 0.0 && ctx.num.is_none() {
            let _ = write!(ppr, r#"<w:ind w:left="{}"/>"#, tw(left));
        }
        if let Some(j) = jc {
            let _ = write!(ppr, r#"<w:jc w:val="{j}"/>"#);
        }
        if !ppr.is_empty() {
            let _ = write!(out, "<w:pPr>{ppr}</w:pPr>");
        }
        let width = ctx.width - left;
        self.inlines(out, inl, ctx.bold, width);
        out.push_str("</w:p>");
    }

    fn inlines(&mut self, out: &mut String, inl: &[Inline], bold: bool, width: f32) {
        for i in inl {
            match i {
                Inline::Text(t, s) => {
                    let link = s.link.as_deref().and_then(safe_link);
                    if let Some(url) = link {
                        let id = self.rel(REL_LINK, url.to_string(), true);
                        let _ = write!(out, r#"<w:hyperlink r:id="{id}">"#);
                        self.text_runs(out, t, s, bold);
                        out.push_str("</w:hyperlink>");
                    } else {
                        self.text_runs(out, t, s, bold);
                    }
                }
                Inline::Break => out.push_str("<w:r><w:br/></w:r>"),
                Inline::Image(img) => self.image(out, img, width),
                Inline::Field(f) => {
                    let (instr, shown) = match f {
                        Field::Page => ("PAGE", "1"),
                        Field::Pages => ("NUMPAGES", "1"),
                    };
                    let _ = write!(out, r#"<w:fldSimple w:instr=" {instr} "><w:r><w:t>{shown}</w:t></w:r></w:fldSimple>"#);
                }
                Inline::Note(blocks) => {
                    let id = self.footnotes.len() + 1;
                    // 각주 번호 자리를 먼저 잡아 두어야 각주 안의 각주도 번호가 꼬이지 않는다
                    self.footnotes.push(String::new());
                    let saved = self.cur;
                    self.cur = PART_NOTES;
                    let ctx = Ctx { style: Some("FootnoteText"), width: self.doc.content_width(), ..Default::default() };
                    let mut body = String::new();
                    self.blocks(&mut body, blocks, &ctx);
                    self.cur = saved;
                    // 첫 문단 맨 앞에 각주 번호 표시
                    let mark = r#"<w:r><w:rPr><w:rStyle w:val="FootnoteReference"/></w:rPr><w:footnoteRef/></w:r><w:r><w:t xml:space="preserve"> </w:t></w:r>"#;
                    let body = match body.strip_prefix("<w:p><w:pPr>").and_then(|rest| Some((rest, rest.find("</w:pPr>")?))) {
                        Some((rest, e)) => format!("<w:p><w:pPr>{}</w:pPr>{mark}{}", &rest[..e], &rest[e + 8..]),
                        None => format!(r#"<w:p><w:pPr><w:pStyle w:val="FootnoteText"/></w:pPr>{mark}</w:p>{body}"#),
                    };
                    self.footnotes[id - 1] = body;
                    let _ = write!(out, r#"<w:r><w:rPr><w:rStyle w:val="FootnoteReference"/></w:rPr><w:footnoteReference w:id="{id}"/></w:r>"#);
                }
                // 수식은 글자로 (Word 수식(OMML)으로는 옮기지 않는다)
                Inline::Math { text, .. } => {
                    let s = Style { italic: true, font: Some("Cambria Math".into()), ..Default::default() };
                    self.text_runs(out, text, &s, bold);
                }
            }
        }
    }

    /// 글자 하나 조각: 탭과 줄바꿈은 따로 표시한다
    fn text_runs(&mut self, out: &mut String, t: &str, s: &Style, bold: bool) {
        if t.is_empty() {
            return;
        }
        out.push_str("<w:r>");
        let rpr = run_props(s, bold);
        if !rpr.is_empty() {
            let _ = write!(out, "<w:rPr>{rpr}</w:rPr>");
        }
        let mut buf = String::new();
        let flush = |out: &mut String, buf: &mut String| {
            if !buf.is_empty() {
                let _ = write!(out, r#"<w:t xml:space="preserve">{}</w:t>"#, esc(buf));
                buf.clear();
            }
        };
        for c in t.chars() {
            match c {
                '\t' => {
                    flush(out, &mut buf);
                    out.push_str("<w:tab/>");
                }
                '\n' | '\u{2028}' | '\u{000B}' => {
                    flush(out, &mut buf);
                    out.push_str("<w:br/>");
                }
                '\r' => {}
                c => buf.push(c),
            }
        }
        flush(out, &mut buf);
        out.push_str("</w:r>");
    }

    /// 그림 파일을 word/media에 넣고 (이름, 원래 크기 pt)를 돌려준다
    fn media(&mut self, file: &str) -> Option<(String, f32, f32)> {
        if let Some(m) = self.media_of.get(file) {
            return m.clone();
        }
        let doc = self.doc;
        let m = (|| {
            let bytes = doc.files.get(file)?;
            let n = self.media.len() + 1;
            let lower = file.to_ascii_lowercase();
            if lower.ends_with(".svg") {
                // Word의 SVG 지원은 새 버전에만 있으므로 PNG로 그려서 넣는다
                let (w, h) = super::svg_size(bytes).or_else(|| svg_tree_size(bytes))?;
                let img = crate::convert::image::render_svg(bytes, None).ok()?;
                let mut png = Vec::new();
                img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).ok()?;
                let name = format!("image{n}.png");
                self.media.push((name.clone(), png));
                return Some((name, w, h));
            }
            let ext = if bytes.starts_with(b"\x89PNG") {
                "png"
            } else if bytes.starts_with(&[0xFF, 0xD8]) {
                "jpeg"
            } else if bytes.starts_with(b"GIF8") {
                "gif"
            } else {
                return None;
            };
            let (pw, ph) = image::ImageReader::new(std::io::Cursor::new(bytes)).with_guessed_format().ok()?.into_dimensions().ok()?;
            // 내용이 똑같은 그림은 한 번만 넣는다
            let name = match self.media.iter().find(|(_, d)| d == bytes) {
                Some((same, _)) => same.clone(),
                None => {
                    let name = format!("image{n}.{ext}");
                    self.media.push((name.clone(), bytes.clone()));
                    name
                }
            };
            // 화면 기준 96dpi로 본다
            Some((name, pw as f32 * 0.75, ph as f32 * 0.75))
        })();
        self.media_of.insert(file.to_string(), m.clone());
        m
    }

    fn image(&mut self, out: &mut String, img: &Image, max_w: f32) {
        let Some((name, nw, nh)) = self.media(&img.file) else { return };
        let (mut w, mut h) = match (img.width.filter(|v| *v > 0.0), img.height.filter(|v| *v > 0.0)) {
            (Some(w), Some(h)) => (w, h),
            (Some(w), None) => (w, if nw > 0.0 { w * nh / nw } else { w }),
            (None, Some(h)) => (if nh > 0.0 { h * nw / nh } else { h }, h),
            (None, None) => (nw, nh),
        };
        let max_w = max_w.max(36.0);
        if w > max_w {
            h *= max_w / w;
            w = max_w;
        }
        let rid = match self.img_rel[self.cur].get(&name) {
            Some(r) => r.clone(),
            None => {
                let r = self.rel(REL_IMAGE, format!("media/{name}"), false);
                self.img_rel[self.cur].insert(name.clone(), r.clone());
                r
            }
        };
        self.pic_id += 1;
        let id = self.pic_id;
        let (cx, cy) = ((w * 12700.0).round() as i64, (h * 12700.0).round() as i64);
        let _ = write!(
            out,
            r#"<w:r><w:drawing><wp:inline distT="0" distB="0" distL="0" distR="0"><wp:extent cx="{cx}" cy="{cy}"/><wp:docPr id="{id}" name="그림 {id}"/><wp:cNvGraphicFramePr><a:graphicFrameLocks noChangeAspect="1"/></wp:cNvGraphicFramePr><a:graphic><a:graphicData uri="http://schemas.openxmlformats.org/drawingml/2006/picture"><pic:pic><pic:nvPicPr><pic:cNvPr id="{id}" name="{name}"/><pic:cNvPicPr/></pic:nvPicPr><pic:blipFill><a:blip r:embed="{rid}"/><a:stretch><a:fillRect/></a:stretch></pic:blipFill><pic:spPr><a:xfrm><a:off x="0" y="0"/><a:ext cx="{cx}" cy="{cy}"/></a:xfrm><a:prstGeom prst="rect"><a:avLst/></a:prstGeom></pic:spPr></pic:pic></a:graphicData></a:graphic></wp:inline></w:drawing></w:r>"#
        );
    }

    /// 차트는 Word 차트로 옮기지 않고 제목 + 값 표로 남긴다
    fn chart(&mut self, out: &mut String, c: &Chart, ctx: &Ctx) {
        let bold = Style { bold: true, ..Default::default() };
        let title = c.title.clone().unwrap_or_else(|| "차트".into());
        self.para(out, &[Inline::Text(title, bold)], Align::Left, 0.0, ctx, None);
        let cell = |t: String| Cell { blocks: vec![Block::Para(super::Para { inlines: vec![Inline::Text(t, Style::default())], ..Default::default() })], colspan: 1, rowspan: 1, ..Default::default() };
        let mut rows = vec![std::iter::once(cell(String::new())).chain(c.series.iter().map(|s| cell(s.name.clone()))).collect::<Vec<_>>()];
        for (i, cat) in c.categories.iter().enumerate() {
            let mut r = vec![cell(cat.clone())];
            for s in &c.series {
                r.push(cell(s.values.get(i).copied().flatten().map(super::fmt_num).unwrap_or_default()));
            }
            rows.push(r);
        }
        self.table(out, &rows, 1, &[], ctx);
        out.push_str("<w:p/>");
    }

    fn table(&mut self, out: &mut String, rows: &[Vec<Cell>], header_rows: usize, widths: &[f32], ctx: &Ctx) {
        let ncols = rows.iter().map(|r| r.iter().map(|c| c.colspan.max(1)).sum::<usize>()).max().unwrap_or(1).max(1);
        let avail = (ctx.width - ctx.indent).max(72.0);
        let cols: Vec<f32> = if widths.len() == ncols && widths.iter().all(|w| *w > 0.0) {
            let sum: f32 = widths.iter().sum();
            widths.iter().map(|w| avail * w / sum).collect()
        } else {
            vec![avail / ncols as f32; ncols]
        };
        let total: f32 = cols.iter().sum();
        // 표 바로 뒤에 표가 오면 Word가 둘을 하나로 붙여 버리므로 사이에 빈 문단을 둔다
        if out.ends_with("</w:tbl>") {
            out.push_str("<w:p/>");
        }
        let _ = write!(
            out,
            r#"<w:tbl><w:tblPr><w:tblW w:w="{}" w:type="dxa"/>{}<w:tblBorders>"#,
            tw(total),
            if ctx.indent > 0.0 { format!(r#"<w:tblInd w:w="{}" w:type="dxa"/>"#, tw(ctx.indent)) } else { String::new() }
        );
        for side in ["top", "left", "bottom", "right", "insideH", "insideV"] {
            let _ = write!(out, r#"<w:{side} w:val="single" w:sz="4" w:space="0" w:color="969696"/>"#);
        }
        out.push_str(
            r#"</w:tblBorders><w:tblLayout w:type="fixed"/><w:tblCellMar><w:top w:w="40" w:type="dxa"/><w:left w:w="100" w:type="dxa"/><w:bottom w:w="40" w:type="dxa"/><w:right w:w="100" w:type="dxa"/></w:tblCellMar></w:tblPr><w:tblGrid>"#,
        );
        for c in &cols {
            let _ = write!(out, r#"<w:gridCol w:w="{}"/>"#, tw(*c));
        }
        out.push_str("</w:tblGrid>");

        // 위 행에서 아래로 합쳐진 칸: 열 → (남은 행 수, 가로 칸 수, 원래 칸의 테두리·채우기)
        let mut carry: Vec<Option<(usize, usize, &Cell)>> = vec![None; ncols];
        let span_w = |col: usize, span: usize| cols[col.min(ncols - 1)..(col + span).min(ncols)].iter().sum::<f32>();
        for (ri, row) in rows.iter().enumerate() {
            let header = ri < header_rows;
            out.push_str("<w:tr>");
            let min_h = row.iter().filter(|c| c.rowspan <= 1).map(|c| c.min_height).fold(0.0f32, f32::max);
            if header || min_h > 0.0 {
                out.push_str("<w:trPr>");
                if min_h > 0.0 {
                    let _ = write!(out, r#"<w:trHeight w:val="{}" w:hRule="atLeast"/>"#, tw(min_h));
                }
                if header {
                    out.push_str("<w:tblHeader/>");
                }
                out.push_str("</w:trPr>");
            }
            let mut col = 0;
            let mut cells = row.iter().peekable();
            loop {
                // 위에서 이어진 칸 먼저
                if col < ncols
                    && let Some((left, span, origin)) = carry[col]
                {
                    let w = span_w(col, span);
                    out.push_str("<w:tc>");
                    self.cell_props(out, origin, w, span, Some("continue"), false);
                    out.push_str("<w:p/></w:tc>");
                    carry[col] = (left > 1).then_some((left - 1, span, origin));
                    col += span;
                    continue;
                }
                let Some(c) = cells.next() else { break };
                if col >= ncols {
                    break;
                }
                let span = c.colspan.max(1).min(ncols - col);
                let w = span_w(col, span);
                out.push_str("<w:tc>");
                let vmerge = (c.rowspan > 1).then_some("restart");
                self.cell_props(out, c, w, span, vmerge, header);
                let inner = Ctx { width: w - 10.0, bold: header || ctx.bold, num: None, indent: 0.0, style: None, level: 0 };
                let mut body = String::new();
                self.blocks(&mut body, &c.blocks, &inner);
                if !body.ends_with("</w:p>") {
                    body.push_str("<w:p/>");
                }
                no_space_after_last(&mut body);
                out.push_str(&body);
                out.push_str("</w:tc>");
                if c.rowspan > 1 {
                    carry[col] = Some((c.rowspan - 1, span, c));
                }
                col += span;
            }
            // 칸이 모자란 행은 빈칸으로 채워야 Word가 표를 바르게 읽는다
            if col < ncols {
                let w = span_w(col, ncols - col);
                let _ = write!(out, r#"<w:tc><w:tcPr><w:tcW w:w="{}" w:type="dxa"/><w:gridSpan w:val="{}"/></w:tcPr><w:p/></w:tc>"#, tw(w), ncols - col);
            }
            out.push_str("</w:tr>");
        }
        out.push_str("</w:tbl>");
    }

    fn cell_props(&self, out: &mut String, c: &Cell, w: f32, span: usize, vmerge: Option<&str>, header: bool) {
        let _ = write!(out, r#"<w:tcPr><w:tcW w:w="{}" w:type="dxa"/>"#, tw(w));
        if span > 1 {
            let _ = write!(out, r#"<w:gridSpan w:val="{span}"/>"#);
        }
        if let Some(v) = vmerge {
            let _ = write!(out, r#"<w:vMerge w:val="{v}"/>"#);
        }
        if let Some(st) = c.stroke {
            out.push_str("<w:tcBorders>");
            for (k, side) in ["left", "right", "top", "bottom"].iter().enumerate() {
                match st[k] {
                    // 두께 단위는 1/8pt
                    Some((wpt, col)) => {
                        let sz = (wpt * 8.0).round().clamp(2.0, 96.0) as u32;
                        let _ = write!(out, r#"<w:{side} w:val="single" w:sz="{sz}" w:space="0" w:color="{}"/>"#, hex(col));
                    }
                    None => {
                        let _ = write!(out, r#"<w:{side} w:val="nil"/>"#);
                    }
                }
            }
            out.push_str("</w:tcBorders>");
        }
        let fill = c.fill.or(header.then_some([238, 238, 238]));
        if let Some(f) = fill {
            let _ = write!(out, r#"<w:shd w:val="clear" w:color="auto" w:fill="{}"/>"#, hex(f));
        }
        match c.valign {
            VAlign::Top => {}
            VAlign::Middle => out.push_str(r#"<w:vAlign w:val="center"/>"#),
            VAlign::Bottom => out.push_str(r#"<w:vAlign w:val="bottom"/>"#),
        }
        out.push_str("</w:tcPr>");
    }
}

/// 칸의 마지막 문단 아래 간격을 없앤다 (Typst 표처럼 칸 아래가 비지 않게).
/// <w:pPr> 안 순서가 정해져 있어서(pStyle, numPr, spacing, ind, jc) ind·jc 앞에 넣는다
fn no_space_after_last(body: &mut String) {
    const SP: &str = r#"<w:spacing w:after="0"/>"#;
    if body.ends_with("<w:p/>") {
        body.truncate(body.len() - "<w:p/>".len());
        body.push_str(&format!("<w:p><w:pPr>{SP}</w:pPr></w:p>"));
        return;
    }
    let Some(start) = body.rfind("<w:p>") else { return };
    let p = &body[start..];
    if let Some(rest) = p.strip_prefix("<w:p><w:pPr>") {
        let end = rest.find("</w:pPr>").unwrap_or(0);
        let ppr = &rest[..end];
        let at = [ppr.find("<w:ind "), ppr.find("<w:jc ")].into_iter().flatten().min().unwrap_or(end);
        body.insert_str(start + "<w:p><w:pPr>".len() + at, SP);
    } else {
        body.insert_str(start + "<w:p>".len(), &format!("<w:pPr>{SP}</w:pPr>"));
    }
}

const PAGE_BREAK: &str = r#"<w:p><w:r><w:br w:type="page"/></w:r></w:p>"#;

/// 쪽 나눔. Typst의 pagebreak(weak: true)처럼, 쪽 맨 앞(문서 처음·바로 앞이 쪽 나눔·구역 끝)이면 넣지 않는다
fn page_break(out: &mut String) {
    if !(out.is_empty() || out.ends_with(PAGE_BREAK) || out.ends_with("</w:sectPr></w:pPr></w:p>")) {
        out.push_str(PAGE_BREAK);
    }
}

fn svg_tree_size(svg: &[u8]) -> Option<(f32, f32)> {
    let tree = resvg::usvg::Tree::from_data(svg, &resvg::usvg::Options::default()).ok()?;
    Some((tree.size().width() * 0.75, tree.size().height() * 0.75))
}

/// 글자 모양 → <w:rPr> 안쪽
fn run_props(s: &Style, bold: bool) -> String {
    let mut r = String::new();
    if s.link.as_deref().and_then(safe_link).is_some() {
        r.push_str(r#"<w:rStyle w:val="Hyperlink"/>"#);
    }
    let font = if s.mono { Some("Consolas") } else { s.font.as_deref() };
    if let Some(f) = font {
        let f = esc(f);
        let _ = write!(r, r#"<w:rFonts w:ascii="{f}" w:hAnsi="{f}" w:eastAsia="{f}" w:cs="{f}"/>"#);
    }
    if s.bold || bold {
        r.push_str("<w:b/><w:bCs/>");
    }
    if s.italic {
        r.push_str("<w:i/><w:iCs/>");
    }
    if s.strike {
        r.push_str("<w:strike/>");
    }
    if let Some(c) = s.color {
        let _ = write!(r, r#"<w:color w:val="{}"/>"#, hex(c));
    }
    if let Some(sz) = s.size.filter(|v| *v > 0.0) {
        let hp = (sz * 2.0).round().clamp(2.0, 3276.0) as u32;
        let _ = write!(r, r#"<w:sz w:val="{hp}"/><w:szCs w:val="{hp}"/>"#);
    }
    // 순서가 정해져 있다: … sz, u, shd, vertAlign
    if s.underline {
        r.push_str(r#"<w:u w:val="single"/>"#);
    }
    if let Some(h) = s.highlight {
        let _ = write!(r, r#"<w:shd w:val="clear" w:color="auto" w:fill="{}"/>"#, hex(h));
    }
    if s.sup {
        r.push_str(r#"<w:vertAlign w:val="superscript"/>"#);
    } else if s.sub {
        r.push_str(r#"<w:vertAlign w:val="subscript"/>"#);
    }
    r
}

const SETTINGS: &str = r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:settings xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:defaultTabStop w:val="800"/><w:characterSpacingControl w:val="compressPunctuation"/><w:footnotePr><w:footnote w:id="-1"/><w:footnote w:id="0"/></w:footnotePr><w:compat><w:compatSetting w:name="compatibilityMode" w:uri="http://schemas.microsoft.com/office/word" w:val="15"/></w:compat></w:settings>"#;

fn styles_xml(doc: &Document) -> String {
    let base = doc.base_size.unwrap_or(10.5);
    let hp = |pt: f32| (pt * 2.0).round() as u32;
    let font = esc(doc.base_font.as_deref().unwrap_or("맑은 고딕"));
    let mut s = format!(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:styles xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main"><w:docDefaults><w:rPrDefault><w:rPr><w:rFonts w:ascii="{font}" w:hAnsi="{font}" w:eastAsia="{font}" w:cs="{font}"/><w:kern w:val="2"/><w:sz w:val="{0}"/><w:szCs w:val="{0}"/><w:lang w:val="en-US" w:eastAsia="ko-KR" w:bidi="ar-SA"/></w:rPr></w:rPrDefault><w:pPrDefault><w:pPr><w:spacing w:after="{1}" w:line="240" w:lineRule="auto"/><w:jc w:val="left"/></w:pPr></w:pPrDefault></w:docDefaults>"#,
        hp(base),
        tw(base * 0.6),
    );
    s.push_str(r#"<w:style w:type="paragraph" w:default="1" w:styleId="Normal"><w:name w:val="Normal"/><w:qFormat/></w:style>"#);
    s.push_str(r#"<w:style w:type="character" w:default="1" w:styleId="DefaultParagraphFont"><w:name w:val="Default Paragraph Font"/><w:uiPriority w:val="1"/><w:semiHidden/></w:style>"#);
    s.push_str(r#"<w:style w:type="table" w:default="1" w:styleId="TableNormal"><w:name w:val="Normal Table"/><w:semiHidden/><w:tblPr><w:tblInd w:w="0" w:type="dxa"/><w:tblCellMar><w:top w:w="0" w:type="dxa"/><w:left w:w="108" w:type="dxa"/><w:bottom w:w="0" w:type="dxa"/><w:right w:w="108" w:type="dxa"/></w:tblCellMar></w:tblPr></w:style>"#);
    s.push_str(r#"<w:style w:type="numbering" w:default="1" w:styleId="NoList"><w:name w:val="No List"/><w:semiHidden/></w:style>"#);
    // Typst 쪽 모양(제목 1.4em…)과 비슷하게
    for (lvl, k) in [(1, 1.7), (2, 1.45), (3, 1.25), (4, 1.1), (5, 1.0), (6, 1.0)] {
        let _ = write!(
            s,
            r#"<w:style w:type="paragraph" w:styleId="Heading{lvl}"><w:name w:val="heading {lvl}"/><w:basedOn w:val="Normal"/><w:next w:val="Normal"/><w:uiPriority w:val="9"/><w:qFormat/><w:pPr><w:keepNext/><w:spacing w:before="{}" w:after="{}"/><w:outlineLvl w:val="{}"/></w:pPr><w:rPr><w:b/><w:bCs/><w:sz w:val="{}"/><w:szCs w:val="{}"/></w:rPr></w:style>"#,
            tw(base * 1.2),
            tw(base * 0.6),
            lvl - 1,
            hp(base * k),
            hp(base * k)
        );
    }
    let _ = write!(
        s,
        r#"<w:style w:type="paragraph" w:styleId="Quote"><w:name w:val="Quote"/><w:basedOn w:val="Normal"/><w:qFormat/><w:pPr><w:pBdr><w:left w:val="single" w:sz="16" w:space="8" w:color="BEBEBE"/></w:pBdr><w:ind w:left="300"/></w:pPr><w:rPr><w:color w:val="404040"/></w:rPr></w:style><w:style w:type="paragraph" w:styleId="Code"><w:name w:val="Code"/><w:basedOn w:val="Normal"/><w:pPr><w:shd w:val="clear" w:color="auto" w:fill="F5F5F5"/><w:spacing w:after="0" w:line="240" w:lineRule="auto"/></w:pPr><w:rPr><w:rFonts w:ascii="Consolas" w:hAnsi="Consolas" w:eastAsia="{font}" w:cs="Consolas"/><w:sz w:val="{0}"/><w:szCs w:val="{0}"/></w:rPr></w:style><w:style w:type="paragraph" w:styleId="FootnoteText"><w:name w:val="footnote text"/><w:basedOn w:val="Normal"/><w:pPr><w:spacing w:after="0" w:line="240" w:lineRule="auto"/></w:pPr><w:rPr><w:sz w:val="{1}"/><w:szCs w:val="{1}"/></w:rPr></w:style><w:style w:type="character" w:styleId="FootnoteReference"><w:name w:val="footnote reference"/><w:rPr><w:vertAlign w:val="superscript"/></w:rPr></w:style><w:style w:type="character" w:styleId="Hyperlink"><w:name w:val="Hyperlink"/><w:rPr><w:color w:val="1A5FB4"/><w:u w:val="single"/></w:rPr></w:style><w:style w:type="paragraph" w:styleId="Header"><w:name w:val="header"/><w:basedOn w:val="Normal"/><w:pPr><w:spacing w:after="0"/></w:pPr><w:rPr><w:sz w:val="{2}"/><w:szCs w:val="{2}"/></w:rPr></w:style><w:style w:type="paragraph" w:styleId="Footer"><w:name w:val="footer"/><w:basedOn w:val="Normal"/><w:pPr><w:spacing w:after="0"/></w:pPr><w:rPr><w:sz w:val="{2}"/><w:szCs w:val="{2}"/></w:rPr></w:style>"#,
        hp(base * 0.92),
        hp(base * 0.85),
        hp(base * 0.9),
    );
    s.push_str("</w:styles>");
    s
}

/// 목록 모양: 0번 = 글머리표, 1번 = 번호. 목록마다 새 번호 인스턴스를 만들어 1부터 다시 센다
fn numbering_xml(nums: &[(bool, u32)]) -> String {
    let mut s = String::from(
        r#"<?xml version="1.0" encoding="UTF-8" standalone="yes"?><w:numbering xmlns:w="http://schemas.openxmlformats.org/wordprocessingml/2006/main">"#,
    );
    for (id, ordered) in [(0, false), (1, true)] {
        let _ = write!(s, r#"<w:abstractNum w:abstractNumId="{id}"><w:multiLevelType w:val="hybridMultilevel"/>"#);
        for l in 0..9u32 {
            let (fmt, text) = if ordered {
                match l % 3 {
                    0 => ("decimal", format!("%{}.", l + 1)),
                    1 => ("ganada", format!("%{}.", l + 1)),
                    _ => ("lowerRoman", format!("%{}.", l + 1)),
                }
            } else {
                ("bullet", ["•", "◦", "▪"][l as usize % 3].to_string())
            };
            let _ = write!(
                s,
                r#"<w:lvl w:ilvl="{l}"><w:start w:val="1"/><w:numFmt w:val="{fmt}"/><w:lvlText w:val="{text}"/><w:lvlJc w:val="left"/><w:pPr><w:ind w:left="{}" w:hanging="300"/></w:pPr></w:lvl>"#,
                420 * (l + 1)
            );
        }
        s.push_str("</w:abstractNum>");
    }
    for (i, (ordered, _)) in nums.iter().enumerate() {
        let _ = write!(s, r#"<w:num w:numId="{}"><w:abstractNumId w:val="{}"/>"#, i + 1, *ordered as u8);
        for l in 0..9 {
            let _ = write!(s, r#"<w:lvlOverride w:ilvl="{l}"><w:startOverride w:val="1"/></w:lvlOverride>"#);
        }
        s.push_str("</w:num>");
    }
    s.push_str("</w:numbering>");
    s
}

#[cfg(test)]
mod tests {
    use super::super::*;

    #[test]
    fn write_then_read() {
        let mut doc = Document { title: "시험 <문서>".into(), ..Default::default() };
        let mut png = Vec::new();
        image::DynamicImage::new_rgb8(40, 20).write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        let img = doc.add_image(png).unwrap();
        let bold = Style { bold: true, ..Default::default() };
        let link = Style { link: Some("https://example.com/?a=1&b=2".into()), ..Default::default() };
        let cell = |t: &str| Cell { blocks: vec![plain(t)], colspan: 1, rowspan: 1, ..Default::default() };
        doc.header = Some(HeaderFooter { default: vec![Block::Para(Para { inlines: vec![Inline::Field(Field::Page)], ..Default::default() })], first: None });
        doc.blocks = vec![
            Block::Heading(1, vec![Inline::Text("제목".into(), Style::default())]),
            Block::Para(Para {
                inlines: vec![
                    Inline::Text("굵게".into(), bold),
                    Inline::Text(" 링크".into(), link),
                    Inline::Note(vec![plain("각주 내용")]),
                    Inline::Break,
                    Inline::Image(Image { file: img, width: None, height: None }),
                ],
                ..Default::default()
            }),
            Block::List { ordered: true, items: vec![vec![plain("하나")], vec![plain("둘"), Block::List { ordered: false, items: vec![vec![plain("안쪽")]] }]] },
            Block::Table {
                rows: vec![
                    vec![Cell { rowspan: 2, ..cell("세로") }, cell("가"), cell("나")],
                    vec![Cell { colspan: 2, ..cell("가로") }],
                ],
                header_rows: 1,
                widths: vec![1.0, 2.0, 2.0],
            },
            Block::Section(PageSetup { width: 841.9, height: 595.3, margin: [40.0; 4] }),
            Block::Code("fn main() {\n\tprintln!();\n}".into()),
        ];
        let p = std::env::temp_dir().join(format!("fconv-docx-{}.docx", std::process::id()));
        super::write(&doc, &p).unwrap();
        // 모든 XML 조각이 바른 XML인지
        let mut z = zip::ZipArchive::new(std::fs::File::open(&p).unwrap()).unwrap();
        for i in 0..z.len() {
            let mut f = z.by_index(i).unwrap();
            let name = f.name().unwrap().to_string();
            if name.ends_with(".xml") || name.ends_with(".rels") {
                let mut s = String::new();
                std::io::Read::read_to_string(&mut f, &mut s).unwrap();
                roxmltree::Document::parse(&s).unwrap_or_else(|e| panic!("{name}: {e}"));
            }
        }
        let back = docx::read(&p, "t").unwrap();
        let _ = std::fs::remove_file(&p);
        let text = back.to_text();
        for want in ["제목", "굵게", "링크", "각주 내용", "하나", "안쪽", "세로", "가로", "println!();"] {
            assert!(text.contains(want), "{want} 없음:\n{text}");
        }
        assert_eq!(back.files.len(), 1);
        assert!(back.blocks.iter().any(|b| matches!(b, Block::Section(ps) if ps.width > ps.height)));
    }
}
