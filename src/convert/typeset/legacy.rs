//! 옛 Office 형식(DOC: Word 97–2003, PPT: PowerPoint 97–2003) → 문서 모델.
//! 이 형식들은 'OLE 복합 파일'이라는 작은 파일 시스템 안에 이진 데이터로 저장되어 있고
//! 서식까지 읽는 일은 msdoc.rs(DOC)와 msppt.rs(PPT)가 하고,
//! 여기 있는 것은 그 둘이 실패했을 때(망가진 파일, 아주 옛 버전 등) 쓰는 **글자만** 꺼내는 예비 방법이다.

use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result, bail};

use super::{Block, Document, Inline, Para, PlacedContent, Placed, Slide, Style, VAlign};

fn stream(cf: &mut cfb::CompoundFile<std::fs::File>, name: &str) -> Result<Vec<u8>> {
    let mut s = cf.open_stream(name).with_context(|| format!("{name} 부분이 없습니다"))?;
    let mut v = Vec::new();
    s.read_to_end(&mut v)?;
    Ok(v)
}

fn u16_at(b: &[u8], i: usize) -> Option<usize> {
    Some(u16::from_le_bytes(b.get(i..i + 2)?.try_into().ok()?) as usize)
}
fn u32_at(b: &[u8], i: usize) -> Option<usize> {
    Some(u32::from_le_bytes(b.get(i..i + 4)?.try_into().ok()?) as usize)
}

fn open(path: &Path) -> Result<cfb::CompoundFile<std::fs::File>> {
    cfb::open(path).context("옛 Office 형식(97–2003) 파일이 아니거나 손상되었습니다")
}

// ───────────── DOC ─────────────

/// DOC 본문 글자를 꺼낸다.
/// WordDocument 부분의 머리(FIB)에서 '조각 표(piece table)' 위치를 찾고,
/// 조각마다 8비트 또는 UTF-16 글자를 읽어 이어 붙인다.
pub fn doc_text(path: &Path) -> Result<String> {
    let mut cf = open(path)?;
    let wd = stream(&mut cf, "/WordDocument")?;
    let bad = || anyhow::anyhow!("Word 97–2003 문서 구조를 읽을 수 없습니다");
    if u16_at(&wd, 0) != Some(0xA5EC) {
        bail!("Word 97–2003 문서가 아닙니다");
    }
    let flags = u16_at(&wd, 0x0A).ok_or_else(bad)?;
    if flags & 0x0100 != 0 {
        bail!("암호가 걸린 문서는 열 수 없습니다");
    }
    let table = stream(&mut cf, if flags & 0x0200 != 0 { "/1Table" } else { "/0Table" })?;
    let csw = u16_at(&wd, 32).ok_or_else(bad)?;
    let lw = 34 + csw * 2 + 2; // fibRgLw 시작
    let cslw = u16_at(&wd, 34 + csw * 2).ok_or_else(bad)?;
    let ccp_text = u32_at(&wd, lw + 3 * 4).ok_or_else(bad)?;
    let fc_start = lw + cslw * 4 + 2;
    let fc_clx = u32_at(&wd, fc_start + 33 * 8).ok_or_else(bad)?;
    let lcb_clx = u32_at(&wd, fc_start + 33 * 8 + 4).ok_or_else(bad)?;
    let clx = table.get(fc_clx..fc_clx + lcb_clx).ok_or_else(bad)?;
    // Clx = (Prc)* Pcdt
    let mut pos = 0;
    while clx.get(pos) == Some(&1) {
        pos += 3 + u16_at(clx, pos + 1).ok_or_else(bad)?;
    }
    if clx.get(pos) != Some(&2) {
        return Err(bad());
    }
    let lcb = u32_at(clx, pos + 1).ok_or_else(bad)?;
    let plc = clx.get(pos + 5..pos + 5 + lcb).ok_or_else(bad)?;
    let n = lcb.saturating_sub(4) / 12;
    let mut text = String::new();
    for i in 0..n {
        let cp0 = u32_at(plc, i * 4).ok_or_else(bad)?;
        let cp1 = u32_at(plc, (i + 1) * 4).ok_or_else(bad)?;
        if cp0 >= ccp_text {
            break;
        }
        let len = cp1.min(ccp_text).saturating_sub(cp0);
        let fc_raw = u32_at(plc, (n + 1) * 4 + i * 8 + 2).ok_or_else(bad)?;
        if fc_raw & 0x4000_0000 != 0 {
            let off = (fc_raw & 0x3FFF_FFFF) / 2;
            let bytes = wd.get(off..off + len).ok_or_else(bad)?;
            text.push_str(&encoding_rs::WINDOWS_1252.decode(bytes).0);
        } else {
            let bytes = wd.get(fc_raw..fc_raw + len * 2).ok_or_else(bad)?;
            text.push_str(&encoding_rs::UTF_16LE.decode(bytes).0);
        }
    }
    Ok(text)
}

pub fn read_doc(path: &Path, title: &str) -> Result<Document> {
    match super::msdoc::read(path, title) {
        Ok(d) => return Ok(d),
        // 암호 등 분명한 이유는 그대로 알리고, 구조를 못 읽었으면 글자만이라도 꺼낸다
        Err(e) if e.to_string().contains("암호") => return Err(e),
        Err(_) => {}
    }
    let raw = doc_text(path)?;
    let mut doc = Document { title: title.into(), ..Default::default() };
    let mut para: Vec<Inline> = Vec::new();
    let mut cur = String::new();
    // 필드(목차·쪽번호 등): \x13 지시문 \x14 결과 \x15 → 결과만 남긴다
    let mut field: Vec<bool> = Vec::new(); // true = 지시문 부분
    let mut prev = '\0';
    let end_para = |para: &mut Vec<Inline>, cur: &mut String, blocks: &mut Vec<Block>| {
        if !cur.is_empty() {
            para.push(Inline::Text(std::mem::take(cur), Style::default()));
        }
        blocks.push(Block::Para(Para { inlines: std::mem::take(para), ..Default::default() }));
    };
    for c in raw.chars() {
        match c {
            '\u{13}' => field.push(true),
            '\u{14}' => {
                if let Some(f) = field.last_mut() {
                    *f = false;
                }
            }
            '\u{15}' => {
                field.pop();
            }
            _ if field.iter().any(|f| *f) => {}
            '\r' => end_para(&mut para, &mut cur, &mut doc.blocks),
            '\u{0B}' => {
                if !cur.is_empty() {
                    para.push(Inline::Text(std::mem::take(&mut cur), Style::default()));
                }
                para.push(Inline::Break);
            }
            '\u{0C}' => {
                end_para(&mut para, &mut cur, &mut doc.blocks);
                doc.blocks.push(Block::PageBreak);
            }
            '\u{07}' => {
                // 표: 칸 끝, 두 번 연속이면 줄 끝
                if prev == '\u{07}' {
                    end_para(&mut para, &mut cur, &mut doc.blocks);
                } else {
                    cur.push_str("\u{a0}\u{a0}│\u{a0}\u{a0}");
                }
            }
            '\t' => cur.push_str("\u{a0}\u{a0}\u{a0}\u{a0}"),
            '\u{1E}' => cur.push('‑'),
            c if (c as u32) < 0x20 => {}
            c => cur.push(c),
        }
        prev = c;
    }
    end_para(&mut para, &mut cur, &mut doc.blocks);
    // 맨 끝 빈 문단 정리
    while matches!(doc.blocks.last(), Some(Block::Para(p)) if p.inlines.is_empty()) {
        doc.blocks.pop();
    }
    Ok(doc)
}

// ───────────── PPT ─────────────

#[derive(Default)]
struct SlideText {
    title: Vec<String>,
    body: Vec<String>,
}

const SLIDE_LIST_WITH_TEXT: u16 = 0x0FF0;
const SLIDE_PERSIST_ATOM: u16 = 0x03F3;
const TEXT_HEADER_ATOM: u16 = 0x0F9F;
const TEXT_CHARS_ATOM: u16 = 0x0FA0;
const TEXT_BYTES_ATOM: u16 = 0x0FA8;
const SLIDE_CONTAINER: u16 = 0x03EE;
const DOCUMENT_ATOM: u16 = 0x03E9;

pub(super) struct Rec<'a> {
    pub ty: u16,
    pub instance: u16,
    pub container: bool,
    pub body: &'a [u8],
}

/// OfficeArt·PowerPoint 레코드 목록 (머리 8바이트: 버전·인스턴스, 종류, 길이)
pub(super) fn records(data: &[u8]) -> Vec<Rec<'_>> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 8 <= data.len() {
        let vi = u16::from_le_bytes([data[i], data[i + 1]]);
        let ty = u16::from_le_bytes([data[i + 2], data[i + 3]]);
        let len = u32::from_le_bytes([data[i + 4], data[i + 5], data[i + 6], data[i + 7]]) as usize;
        let end = (i + 8).saturating_add(len).min(data.len());
        out.push(Rec { ty, instance: vi >> 4, container: vi & 0xF == 0xF, body: &data[i + 8..end] });
        i = end;
        if len == 0 && i + 8 > data.len() {
            break;
        }
    }
    out
}

fn atom_text(r: &Rec) -> Option<String> {
    match r.ty {
        TEXT_CHARS_ATOM => Some(encoding_rs::UTF_16LE.decode(r.body).0.into_owned()),
        TEXT_BYTES_ATOM => Some(r.body.iter().map(|b| *b as char).collect()),
        _ => None,
    }
}

/// 묶음 안을 끝까지 뒤져 글자 상자들을 (종류, 글자)로 모은다
fn collect_texts(data: &[u8], depth: usize, kind: &mut u32, out: &mut Vec<(u32, String)>) {
    if depth > 32 {
        return;
    }
    for r in records(data) {
        if r.container {
            collect_texts(r.body, depth + 1, kind, out);
        } else if r.ty == TEXT_HEADER_ATOM {
            *kind = u32_at(r.body, 0).unwrap_or(4) as u32;
        } else if let Some(t) = atom_text(&r) {
            out.push((*kind, t));
            *kind = 4;
        }
    }
}

fn find_all<'a>(data: &'a [u8], ty: u16, depth: usize, out: &mut Vec<Rec<'a>>) {
    if depth > 32 {
        return;
    }
    for r in records(data) {
        if r.ty == ty {
            out.push(Rec { ty: r.ty, instance: r.instance, container: r.container, body: r.body });
        } else if r.container {
            find_all(r.body, ty, depth + 1, out);
        }
    }
}

fn add(st: &mut SlideText, kind: u32, text: String) {
    // 0 제목, 6 가운데 제목 / 그 밖은 본문
    if kind == 0 || kind == 6 { st.title.push(text) } else { st.body.push(text) }
}

pub fn read_ppt(path: &Path, title: &str) -> Result<Document> {
    match super::msppt::read(path, title) {
        Ok(d) => return Ok(d),
        Err(e) if e.to_string().contains("암호") => return Err(e),
        Err(_) => {}
    }
    let mut cf = open(path)?;
    if cf.exists("/EncryptedSummary") {
        bail!("암호가 걸린 프레젠테이션은 열 수 없습니다");
    }
    let data = stream(&mut cf, "/PowerPoint Document")?;
    let (mut w, mut h) = (720.0f32, 540.0f32);
    let mut atoms = Vec::new();
    find_all(&data, DOCUMENT_ATOM, 0, &mut atoms);
    if let Some(a) = atoms.last() {
        if let (Some(x), Some(y)) = (u32_at(a.body, 0), u32_at(a.body, 4)) {
            if x > 0 && y > 0 && x < 100_000 && y < 100_000 {
                (w, h) = (x as f32 / 8.0, y as f32 / 8.0);
            }
        }
    }
    // 1) 슬라이드 목록(SlideListWithText)에 든 자리표시자 글자
    let mut slides: Vec<SlideText> = Vec::new();
    let mut lists = Vec::new();
    find_all(&data, SLIDE_LIST_WITH_TEXT, 0, &mut lists);
    if let Some(list) = lists.iter().rev().find(|l| l.instance == 0) {
        let mut kind = 4;
        for r in records(list.body) {
            match r.ty {
                SLIDE_PERSIST_ATOM => slides.push(SlideText::default()),
                TEXT_HEADER_ATOM => kind = u32_at(r.body, 0).unwrap_or(4) as u32,
                _ => {
                    if let (Some(t), Some(s)) = (atom_text(&r), slides.last_mut()) {
                        add(s, kind, t);
                    }
                }
            }
        }
    }
    // 2) 각 슬라이드 그림 영역 안의 글상자 글자
    let mut containers = Vec::new();
    find_all(&data, SLIDE_CONTAINER, 0, &mut containers);
    // 슬라이드 수가 같으면 순서대로 짝지어 덧붙이고, 목록이 비어 있으면 그림 영역 글자만 쓴다
    let same_count = containers.len() == slides.len();
    let list_empty = slides.is_empty();
    for (i, c) in containers.iter().enumerate() {
        let mut texts = Vec::new();
        collect_texts(c.body, 0, &mut 4, &mut texts);
        let idx = if same_count {
            i
        } else if list_empty {
            slides.push(SlideText::default());
            slides.len() - 1
        } else {
            continue;
        };
        for (k, t) in texts {
            add(&mut slides[idx], k, t);
        }
    }
    if slides.iter().all(|s| s.title.is_empty() && s.body.is_empty()) {
        bail!("프레젠테이션에서 글자를 찾지 못했습니다");
    }
    let mut doc = Document { title: title.into(), ..Default::default() };
    let pad = (w * 0.06).max(18.0);
    for s in slides {
        let mut items = Vec::new();
        let lines = |texts: &[String], size: f32, bold: bool| -> Vec<Block> {
            texts
                .iter()
                .flat_map(|t| t.split(['\r', '\n']).map(str::to_string).collect::<Vec<_>>())
                .map(|line| {
                    let mut inl = Vec::new();
                    for (j, part) in line.split('\u{0B}').enumerate() {
                        if j > 0 {
                            inl.push(Inline::Break);
                        }
                        if !part.is_empty() {
                            inl.push(Inline::Text(part.to_string(), Style { bold, size: Some(size), ..Default::default() }));
                        }
                    }
                    Block::Para(Para { inlines: inl, ..Default::default() })
                })
                .collect()
        };
        let title_h = h * 0.2;
        if !s.title.is_empty() {
            items.push(Placed {
                x: pad,
                y: h * 0.05,
                w: w - pad * 2.0,
                h: title_h,
                content: PlacedContent::Text { blocks: lines(&s.title, (h / 14.0).clamp(18.0, 44.0), true), valign: VAlign::Middle, inset: [4.0; 4] },
                ..Default::default()
            });
        }
        if !s.body.is_empty() {
            let top = if s.title.is_empty() { h * 0.08 } else { h * 0.05 + title_h + 8.0 };
            items.push(Placed {
                x: pad,
                y: top,
                w: w - pad * 2.0,
                h: h - top - h * 0.06,
                content: PlacedContent::Text { blocks: lines(&s.body, (h / 24.0).clamp(12.0, 28.0), false), valign: VAlign::Top, inset: [4.0; 4] },
                ..Default::default()
            });
        }
        doc.blocks.push(Block::Slide(Slide { width: w, height: h, background: None, items }));
    }
    Ok(doc)
}
