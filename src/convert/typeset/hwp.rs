//! HWP 5.0(한글 2002 이후의 .hwp) → 문서 모델.
//!
//! 파일은 DOC처럼 'OLE 복합 파일'이고, 안의 부분(stream)들은 대개 deflate로 압축돼 있다.
//!   FileHeader          서명·버전·속성(압축/암호/배포용)
//!   DocInfo             글꼴·글자 모양·문단 모양·테두리/배경·번호 모양 표
//!   BodyText/SectionN   본문 레코드 목록 (구역마다 하나)
//!   BinData/BINxxxx.*   그림 원본
//! 레코드 머리 4바이트 = 종류(10비트) | 깊이(10비트) | 길이(12비트). 깊이로 나무 구조를 만든다.
//! 표·그림·각주 같은 '컨트롤'은 글자 속 특수 문자(8칸짜리) 자리에 놓이고,
//! 그 내용은 문단 아래의 CTRL_HEADER 레코드에 같은 순서로 들어 있다.
//!
//! 글자 모양·문단 모양·번호 매기기·표 조립은 HWPX(hwpx.rs)와 함께 쓴다.

use std::collections::HashMap;
use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result, bail};

use super::{Align, Block, Cell, VAlign, Document, Field, HeaderFooter, Image, Inline, PageSetup, Para, Style, hwpeq};

// ───────────── HWP·HWPX 공통 ─────────────

/// 문단 머리 (번호·글머리표)
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(super) enum Head {
    #[default]
    None,
    /// 개요 번호 (구역에 정해진 번호 모양을 쓴다)
    Outline,
    /// 문단 번호: 번호 모양 id
    Number(usize),
    /// 글머리표: 글머리표 id
    Bullet(usize),
}

#[derive(Clone, Debug, Default)]
pub(super) struct ParaShape {
    pub align: Align,
    /// 왼쪽 여백(pt)
    pub left: f32,
    pub head: Head,
    /// 번호 수준 (0부터)
    pub level: usize,
}

/// 번호 모양: 수준마다 (형식 "^1.", 숫자 모양), 시작 번호
#[derive(Clone, Debug, Default)]
pub(super) struct Numbering {
    pub levels: Vec<(String, u8)>,
    pub start: u32,
}

/// 선 하나: 두께(pt), 색
pub(super) type Line = Option<(f32, [u8; 3])>;

/// 테두리/배경: 배경색과 네 변(왼쪽·오른쪽·위·아래) 선
#[derive(Clone, Debug, Default)]
pub(super) struct BorderFill {
    pub fill: Option<[u8; 3]>,
    pub borders: Option<[Line; 4]>,
}

/// 문서 전체의 모양 표들. 번호는 각 형식의 id를 그대로 위치로 쓴다.
#[derive(Default)]
pub(super) struct Shapes {
    pub chars: Vec<Style>,
    pub paras: Vec<ParaShape>,
    pub fills: Vec<BorderFill>,
    pub numberings: Vec<Numbering>,
    pub bullets: Vec<char>,
    /// 개요 번호에 쓸 번호 모양 id
    pub outline: usize,
    counters: HashMap<usize, [u32; 10]>,
}

impl Shapes {
    pub fn char_style(&self, id: usize) -> Style {
        self.chars.get(id).cloned().unwrap_or_default()
    }

    pub fn para(&self, id: usize) -> ParaShape {
        self.paras.get(id).cloned().unwrap_or_default()
    }

    pub fn fill(&self, id: usize) -> Option<[u8; 3]> {
        self.fills.get(id).and_then(|f| f.fill)
    }

    pub fn borders(&self, id: usize) -> Option<[Line; 4]> {
        self.fills.get(id).and_then(|f| f.borders)
    }

    /// 문단 앞에 붙일 번호·글머리표 글자 (번호는 하나 올린다)
    pub fn label(&mut self, ps: &ParaShape) -> Option<String> {
        match ps.head {
            Head::None => None,
            Head::Bullet(id) => self.bullets.get(id).filter(|c| **c != '\0').map(|c| format!("{c} ")),
            Head::Outline => self.number(self.outline, ps.level),
            Head::Number(id) => self.number(id, ps.level),
        }
    }

    fn number(&mut self, id: usize, level: usize) -> Option<String> {
        let nb = self.numberings.get(id)?.clone();
        let (fmt, _) = nb.levels.get(level)?;
        if fmt.is_empty() {
            return None;
        }
        let c = self.counters.entry(id).or_insert([0; 10]);
        c[level] += 1;
        for d in c.iter_mut().skip(level + 1) {
            *d = 0;
        }
        let c = *c;
        let mut out = String::new();
        let mut it = fmt.chars().peekable();
        while let Some(ch) = it.next() {
            if ch == '^' {
                if let Some(d) = it.peek().and_then(|d| d.to_digit(10)) {
                    it.next();
                    let l = if d == 0 { 9 } else { d as usize - 1 };
                    let n = nb.start.max(1) + c.get(l).copied().unwrap_or(1).max(1) - 1;
                    let shape = nb.levels.get(l).map_or(0, |x| x.1);
                    out.push_str(&number_text(n, shape));
                    continue;
                }
            }
            out.push(ch);
        }
        Some(format!("{out} "))
    }
}

/// 번호를 글자로: 0 숫자, 1 동그라미 숫자, 2·3 로마 숫자, 4·5 영문, 6·7 동그라미 영문,
/// 8 가나다, 9 동그라미 가나다, 10 ㄱㄴㄷ, 11 동그라미 ㄱㄴㄷ, 12 일이삼, 13 一二三, 14 동그라미 一二三
pub(super) fn number_text(n: u32, shape: u8) -> String {
    const GA: &[char] = &['가', '나', '다', '라', '마', '바', '사', '아', '자', '차', '카', '타', '파', '하'];
    const JAMO: &[char] = &['ㄱ', 'ㄴ', 'ㄷ', 'ㄹ', 'ㅁ', 'ㅂ', 'ㅅ', 'ㅇ', 'ㅈ', 'ㅊ', 'ㅋ', 'ㅌ', 'ㅍ', 'ㅎ'];
    const IL: &[&str] = &["일", "이", "삼", "사", "오", "육", "칠", "팔", "구", "십"];
    const HAN: &[&str] = &["一", "二", "三", "四", "五", "六", "七", "八", "九", "十"];
    let k = n.max(1) as usize - 1;
    let cyc = |set: &[char]| set[k % set.len()].to_string();
    let circled = |base: u32, max: usize| {
        if k < max { char::from_u32(base + k as u32).map(String::from) } else { None }
    };
    match shape {
        1 => circled(0x2460, 20).unwrap_or_else(|| n.to_string()),
        2 => roman(n).to_uppercase(),
        3 => roman(n),
        4 => char::from(b'A' + (k % 26) as u8).to_string(),
        5 => char::from(b'a' + (k % 26) as u8).to_string(),
        6 => circled(0x24B6, 26).unwrap_or_else(|| n.to_string()),
        7 => circled(0x24D0, 26).unwrap_or_else(|| n.to_string()),
        8 => cyc(GA),
        9 => circled(0x326E, 14).unwrap_or_else(|| cyc(GA)),
        10 => cyc(JAMO),
        11 => circled(0x3260, 14).unwrap_or_else(|| cyc(JAMO)),
        12 => IL.get(k).map_or_else(|| n.to_string(), |s| s.to_string()),
        13 => HAN.get(k).map_or_else(|| n.to_string(), |s| s.to_string()),
        14 => circled(0x3280, 10).unwrap_or_else(|| n.to_string()),
        _ => n.to_string(),
    }
}

fn roman(mut n: u32) -> String {
    const T: [(u32, &str); 13] = [
        (1000, "m"),
        (900, "cm"),
        (500, "d"),
        (400, "cd"),
        (100, "c"),
        (90, "xc"),
        (50, "l"),
        (40, "xl"),
        (10, "x"),
        (9, "ix"),
        (5, "v"),
        (4, "iv"),
        (1, "i"),
    ];
    let mut s = String::new();
    for (v, r) in T {
        while n >= v {
            s.push_str(r);
            n -= v;
        }
    }
    s
}

/// 표 칸 하나 (자리는 격자 기준)
pub(super) struct RawCell {
    pub col: usize,
    pub row: usize,
    pub colspan: usize,
    pub rowspan: usize,
    /// pt
    pub width: f32,
    pub fill: Option<[u8; 3]>,
    pub stroke: Option<[Line; 4]>,
    pub valign: VAlign,
    /// pt
    pub height: f32,
    pub blocks: Vec<Block>,
}

/// 격자 주소가 적힌 칸들 → 표. 칸 너비는 한 칸짜리 칸에서 열마다 구한다.
pub(super) fn build_table(mut cells: Vec<RawCell>) -> Block {
    cells.sort_by_key(|c| (c.row, c.col));
    let ncols = cells.iter().map(|c| c.col + c.colspan.max(1)).max().unwrap_or(1);
    let nrows = cells.iter().map(|c| c.row + 1).max().unwrap_or(0);
    let mut widths = vec![0f32; ncols];
    for c in cells.iter().filter(|c| c.colspan <= 1) {
        if widths[c.col] <= 0.0 {
            widths[c.col] = c.width;
        }
    }
    // 여러 칸에 걸친 칸으로 모르는 열 너비를 채운다
    for c in cells.iter().filter(|c| c.colspan > 1) {
        let span = c.col..(c.col + c.colspan).min(ncols);
        let known: f32 = widths[span.clone()].iter().sum();
        let unknown: Vec<usize> = span.filter(|i| widths[*i] <= 0.0).collect();
        if !unknown.is_empty() && c.width > known {
            let each = (c.width - known) / unknown.len() as f32;
            for i in unknown {
                widths[i] = each;
            }
        }
    }
    let avg = {
        let k: Vec<f32> = widths.iter().copied().filter(|w| *w > 0.0).collect();
        if k.is_empty() { 1.0 } else { k.iter().sum::<f32>() / k.len() as f32 }
    };
    for w in widths.iter_mut().filter(|w| **w <= 0.0) {
        *w = avg;
    }
    let mut rows: Vec<Vec<Cell>> = (0..nrows).map(|_| Vec::new()).collect();
    for c in cells {
        rows[c.row].push(Cell {
            blocks: c.blocks,
            colspan: c.colspan.max(1),
            rowspan: c.rowspan.max(1),
            fill: c.fill,
            stroke: c.stroke,
            valign: c.valign,
            min_height: c.height,
        });
    }
    Block::Table { rows, header_rows: 0, widths }
}

/// 한글 글꼴 이름이 이 컴퓨터에 없을 때를 위해 비슷한 Windows 글꼴을 뒤에 붙인다
pub(super) fn font_pair(latin: &str, hangul: &str) -> Option<String> {
    let (l, h) = (latin.trim(), hangul.trim());
    match (l.is_empty(), h.is_empty()) {
        (true, true) => None,
        (false, true) => Some(l.to_string()),
        (true, false) => Some(h.to_string()),
        _ if l == h => Some(l.to_string()),
        _ => Some(format!("{l},{h}")),
    }
}

/// 쪽 번호 자리(1 왼쪽 위 … 6 오른쪽 아래, 7~10 바깥·안쪽) → 머리글/바닥글 문단
pub(super) fn page_number_para(pos: u32, dash: Option<char>) -> Option<(bool, Para)> {
    let (top, align) = match pos {
        1 => (true, Align::Left),
        2 | 7 | 9 => (true, Align::Center),
        3 => (true, Align::Right),
        4 => (false, Align::Left),
        5 | 8 | 10 => (false, Align::Center),
        6 => (false, Align::Right),
        _ => return None,
    };
    let mut inlines = Vec::new();
    let d = dash.filter(|c| !c.is_control() && *c != ' ');
    if let Some(d) = d {
        inlines.push(Inline::Text(format!("{d} "), Style::default()));
    }
    inlines.push(Inline::Field(Field::Page));
    if let Some(d) = d {
        inlines.push(Inline::Text(format!(" {d}"), Style::default()));
    }
    Some((top, Para { inlines, align, indent: 0.0 }))
}

/// 쪽 번호를 머리글/바닥글에 붙인다
pub(super) fn attach_page_number(doc: &mut Document, pn: Option<(bool, Para)>) {
    let Some((top, p)) = pn else { return };
    let hf = if top { &mut doc.header } else { &mut doc.footer };
    let hf = hf.get_or_insert_with(HeaderFooter::default);
    hf.default.push(Block::Para(p.clone()));
    if let Some(f) = hf.first.as_mut() {
        f.push(Block::Para(p));
    }
}

/// 같은 모양의 글자는 이어 붙인다
pub(super) fn push_text(inl: &mut Vec<Inline>, t: &str, st: &Style) {
    if t.is_empty() {
        return;
    }
    if let Some(Inline::Text(s, s2)) = inl.last_mut() {
        if s2 == st {
            s.push_str(t);
            return;
        }
    }
    inl.push(Inline::Text(t.to_string(), st.clone()));
}

/// 하이퍼링크 필드 명령 "http\://a.b/c;1;0;0;" → 주소
pub(super) fn link_target(cmd: &str) -> Option<String> {
    let mut url = String::new();
    let mut it = cmd.chars();
    while let Some(c) = it.next() {
        match c {
            '\\' => {
                if let Some(n) = it.next() {
                    url.push(n);
                }
            }
            ';' => break,
            c => url.push(c),
        }
    }
    let url = url.trim().to_string();
    (url.contains("://") || url.starts_with("mailto:")).then_some(url)
}

/// 기본 글자 모양과 같은 크기·글꼴은 지워서(문서 기본값으로 처리) Typst 코드를 줄인다
pub(super) fn strip_base(chars: &mut [Style], base: &Style) {
    for s in chars {
        if s.size == base.size {
            s.size = None;
        }
        if s.font == base.font {
            s.font = None;
        }
    }
}

// ───────────── HWP 5.0 이진 형식 ─────────────

const ID_MAPPINGS: u16 = 0x11;
const BIN_DATA: u16 = 0x12;
const FACE_NAME: u16 = 0x13;
const BORDER_FILL: u16 = 0x14;
const CHAR_SHAPE: u16 = 0x15;
const NUMBERING: u16 = 0x17;
const BULLET: u16 = 0x18;
const PARA_SHAPE: u16 = 0x19;
const STYLE: u16 = 0x1A;
const PARA_HEADER: u16 = 0x42;
const PARA_TEXT: u16 = 0x43;
const PARA_CHAR_SHAPE: u16 = 0x44;
const CTRL_HEADER: u16 = 0x47;
const LIST_HEADER: u16 = 0x48;
const PAGE_DEF: u16 = 0x49;
const SHAPE_COMPONENT: u16 = 0x4C;
const SHAPE_PICTURE: u16 = 0x55;
const EQEDIT: u16 = 0x58;

fn u16_at(b: &[u8], i: usize) -> usize {
    b.get(i..i + 2).map_or(0, |s| u16::from_le_bytes([s[0], s[1]]) as usize)
}
fn u32_at(b: &[u8], i: usize) -> u32 {
    b.get(i..i + 4).map_or(0, |s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}
fn i32_at(b: &[u8], i: usize) -> i32 {
    u32_at(b, i) as i32
}
/// UTF-16 글자 n개
fn wstr(b: &[u8], at: usize, n: usize) -> String {
    let end = (at + n * 2).min(b.len());
    let w: Vec<u16> = b.get(at..end).unwrap_or(&[]).chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
    String::from_utf16_lossy(&w)
}
/// COLORREF(0x00BBGGRR) → RGB, 0xFFFFFFFF 등 '없음'은 None
fn colorref(v: u32) -> Option<[u8; 3]> {
    (v >> 24 == 0).then(|| [v as u8, (v >> 8) as u8, (v >> 16) as u8])
}
/// HWPUNIT(1/7200 인치) → pt
fn pt(v: i64) -> f32 {
    v as f32 / 100.0
}

#[derive(Clone, Copy)]
struct Rec<'a> {
    tag: u16,
    level: u16,
    body: &'a [u8],
}

fn records(d: &[u8]) -> Vec<Rec<'_>> {
    let mut v = Vec::new();
    let mut i = 0;
    while i + 4 <= d.len() {
        let h = u32_at(d, i);
        i += 4;
        let mut size = (h >> 20) as usize;
        if size == 0xFFF {
            size = u32_at(d, i) as usize;
            i += 4;
        }
        let end = (i + size).min(d.len());
        v.push(Rec { tag: (h & 0x3FF) as u16, level: ((h >> 10) & 0x3FF) as u16, body: &d[i..end] });
        i = end;
    }
    v
}

/// i번 레코드와 그 아래 레코드들이 끝나는 위치
fn subtree_end(recs: &[Rec], i: usize) -> usize {
    let lvl = recs[i].level;
    let mut j = i + 1;
    while j < recs.len() && recs[j].level > lvl {
        j += 1;
    }
    j
}

/// LIST_HEADER(at) 뒤에 이어지는 문단 레코드들의 끝
fn list_end(recs: &[Rec], at: usize) -> usize {
    let lvl = recs[at].level;
    let mut j = at + 1;
    while j < recs.len() && (recs[j].level > lvl || (recs[j].level == lvl && recs[j].tag == PARA_HEADER)) {
        j += 1;
    }
    j
}

fn ctrl_id(r: &Rec) -> [u8; 4] {
    u32_at(r.body, 0).to_be_bytes()
}

struct Ctx {
    cf: cfb::CompoundFile<std::fs::File>,
    compressed: bool,
    sh: Shapes,
    /// BIN_DATA 순서대로 (그림 id, 확장자, 압축 방식)
    bins: Vec<(usize, String, u32)>,
    doc: Document,
    page_set: bool,
    page_num: Option<(bool, Para)>,
    /// 열려 있는 필드들 (하이퍼링크면 주소)
    fields: Vec<Option<String>>,
}

pub fn read(path: &Path, title: &str) -> Result<Document> {
    let mut cf = cfb::open(path).context("한글(HWP 5.0) 문서가 아니거나 손상되었습니다 (HWP 3.0 이전 형식은 읽지 못합니다)")?;
    let head = read_stream(&mut cf, "/FileHeader")?;
    if !head.starts_with(b"HWP Document File") {
        bail!("한글(HWP) 문서가 아닙니다");
    }
    let flags = u32_at(&head, 36);
    if flags & 2 != 0 {
        bail!("암호가 걸린 한글 문서는 열 수 없습니다");
    }
    if flags & 4 != 0 {
        bail!("배포용 문서(작성자가 복사·인쇄를 막아 둔 문서)는 변환하지 않습니다");
    }
    let mut cx = Ctx {
        cf,
        compressed: flags & 1 != 0,
        sh: Shapes::default(),
        bins: Vec::new(),
        doc: Document { title: title.into(), ..Default::default() },
        page_set: false,
        page_num: None,
        fields: Vec::new(),
    };
    let info = cx.part("/DocInfo")?;
    cx.doc_info(&info);
    let mut blocks = Vec::new();
    for n in 0.. {
        let name = format!("/BodyText/Section{n}");
        if !cx.cf.exists(&name) {
            break;
        }
        let data = cx.part(&name)?;
        let recs = records(&data);
        cx.paragraphs(&recs, 0, &mut blocks);
    }
    let mut doc = std::mem::take(&mut cx.doc);
    doc.blocks = blocks;
    attach_page_number(&mut doc, cx.page_num.take());
    Ok(doc)
}

fn read_stream(cf: &mut cfb::CompoundFile<std::fs::File>, name: &str) -> Result<Vec<u8>> {
    let mut s = cf.open_stream(name).with_context(|| format!("{name} 부분이 없습니다"))?;
    let mut v = Vec::new();
    s.read_to_end(&mut v)?;
    Ok(v)
}

fn inflate(raw: &[u8]) -> Option<Vec<u8>> {
    let mut v = Vec::new();
    flate2::read::DeflateDecoder::new(raw).take(1 << 30).read_to_end(&mut v).ok()?;
    Some(v)
}

impl Ctx {
    /// 부분 하나 (압축돼 있으면 푼다)
    fn part(&mut self, name: &str) -> Result<Vec<u8>> {
        let raw = read_stream(&mut self.cf, name)?;
        Ok(if self.compressed { inflate(&raw).with_context(|| format!("{name} 압축을 풀 수 없습니다"))? } else { raw })
    }

    fn doc_info(&mut self, data: &[u8]) {
        let recs = records(data);
        let mut counts: Vec<usize> = Vec::new();
        let mut faces: Vec<String> = Vec::new();
        let mut styles_char: Vec<usize> = Vec::new();
        self.sh.fills.push(BorderFill::default()); // 테두리/배경 id는 1부터
        self.sh.numberings.push(Numbering::default());
        self.sh.bullets.push('\0');
        let mut raw_chars: Vec<&[u8]> = Vec::new();
        for r in &recs {
            let b = r.body;
            match r.tag {
                ID_MAPPINGS => counts = (0..b.len() / 4).map(|i| u32_at(b, i * 4) as usize).collect(),
                BIN_DATA => {
                    let attr = u16_at(b, 0) as u32;
                    let id = u16_at(b, 2);
                    let ext = if attr & 0xF == 1 { wstr(b, 6, u16_at(b, 4)) } else { String::new() };
                    self.bins.push((id, ext, (attr >> 4) & 3));
                }
                FACE_NAME => faces.push(wstr(b, 3, u16_at(b, 1))),
                BORDER_FILL => self.sh.fills.push(border_fill(b)),
                CHAR_SHAPE => raw_chars.push(b),
                NUMBERING => self.sh.numberings.push(numbering(b)),
                BULLET => self.sh.bullets.push(char::from_u32(u16_at(b, 12) as u32).unwrap_or('•')),
                PARA_SHAPE => self.sh.paras.push(para_shape(b)),
                STYLE => {
                    let n1 = u16_at(b, 0);
                    let at = 2 + n1 * 2;
                    let n2 = u16_at(b, at);
                    let at = at + 2 + n2 * 2;
                    styles_char.push(u16_at(b, at + 6));
                }
                _ => {}
            }
        }
        // 글꼴은 언어별로 이어져 있다: 한글 n개, 영문 m개, …
        let hangul_n = counts.get(1).copied().unwrap_or(faces.len());
        let face = |lang: usize, id: usize| -> String {
            let off: usize = counts.iter().skip(1).take(lang).sum();
            let n = counts.get(1 + lang).copied().unwrap_or(0);
            if id < n { faces.get(off + id).cloned().unwrap_or_default() } else { String::new() }
        };
        let _ = hangul_n;
        for b in raw_chars {
            let mut s = char_shape(b);
            s.font = font_pair(&face(1, u16_at(b, 2)), &face(0, u16_at(b, 0)));
            self.sh.chars.push(s);
        }
        // '바탕글' 스타일의 글자 모양 = 문서 기본
        let base = styles_char.first().map(|i| self.sh.char_style(*i)).unwrap_or_default();
        self.doc.base_size = base.size;
        self.doc.base_font = base.font.clone();
        strip_base(&mut self.sh.chars, &base);
    }

    /// 문단 목록 (recs 안의 level 깊이 문단들)
    fn paragraphs(&mut self, recs: &[Rec], level: u16, out: &mut Vec<Block>) {
        let mut i = 0;
        while i < recs.len() {
            let end = subtree_end(recs, i);
            if recs[i].tag == PARA_HEADER && recs[i].level == level {
                self.paragraph(&recs[i], &recs[i + 1..end], out);
            }
            i = end;
        }
    }

    fn list(&mut self, recs: &[Rec], level: u16) -> Vec<Block> {
        let mut out = Vec::new();
        self.paragraphs(recs, level, &mut out);
        out
    }

    /// 컨트롤 아래 첫 LIST_HEADER 뒤의 문단들
    fn first_list(&mut self, kids: &[Rec]) -> Vec<Block> {
        match kids.iter().position(|r| r.tag == LIST_HEADER) {
            Some(at) => {
                let end = list_end(kids, at);
                let lvl = kids[at].level;
                self.list(&kids[at + 1..end], lvl)
            }
            None => Vec::new(),
        }
    }

    fn style_at(&self, shapes: &[(usize, usize)], pos: usize) -> Style {
        let id = shapes.iter().take_while(|(p, _)| *p <= pos).last().map_or(0, |s| s.1);
        let mut st = self.sh.char_style(id);
        st.link = self.fields.iter().rev().flatten().next().cloned();
        st
    }

    fn paragraph(&mut self, head: &Rec, kids: &[Rec], out: &mut Vec<Block>) {
        let lvl = head.level + 1;
        let ps = self.sh.para(u16_at(head.body, 8));
        let brk = head.body.get(11).copied().unwrap_or(0);
        let mut text: &[u8] = &[];
        let mut shapes: Vec<(usize, usize)> = Vec::new();
        let mut ctrls: Vec<(usize, usize)> = Vec::new();
        let mut i = 0;
        while i < kids.len() {
            let end = subtree_end(kids, i);
            let r = &kids[i];
            if r.level == lvl {
                match r.tag {
                    PARA_TEXT => text = r.body,
                    PARA_CHAR_SHAPE => {
                        shapes = r.body.chunks_exact(8).map(|c| (u32_at(c, 0) as usize, u32_at(c, 4) as usize)).collect()
                    }
                    CTRL_HEADER => ctrls.push((i, end)),
                    _ => {}
                }
            }
            i = end;
        }
        let new_section = ctrls.iter().any(|(a, _)| &ctrl_id(&kids[*a]) == b"secd");
        if brk & 0x04 != 0 && !new_section && !out.is_empty() {
            out.push(Block::PageBreak);
        }
        let tmpl = Para { inlines: Vec::new(), align: ps.align, indent: ps.left.max(0.0) };
        let mut inl: Vec<Inline> = Vec::new();
        let mut after: Vec<Block> = Vec::new();
        let mut made_block = false;
        let w: Vec<u16> = text.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
        if let Some(label) = self.sh.label(&ps) {
            if !w.is_empty() && w.iter().any(|c| *c >= 32) {
                push_text(&mut inl, &label, &self.style_at(&shapes, 0));
            }
        }
        let mut buf: Vec<u16> = Vec::new();
        let mut cur = self.style_at(&shapes, 0);
        let mut next_ctrl = 0;
        let mut i = 0;
        let flush = |buf: &mut Vec<u16>, inl: &mut Vec<Inline>, st: &Style| {
            if !buf.is_empty() {
                push_text(inl, &String::from_utf16_lossy(buf), st);
                buf.clear();
            }
        };
        while i < w.len() {
            let st = self.style_at(&shapes, i);
            if st != cur {
                flush(&mut buf, &mut inl, &cur);
                cur = st;
            }
            let c = w[i];
            if c >= 32 {
                buf.push(c);
                i += 1;
                continue;
            }
            match c {
                10 => {
                    flush(&mut buf, &mut inl, &cur);
                    inl.push(Inline::Break);
                    i += 1;
                }
                9 => {
                    buf.push(b'\t' as u16);
                    i += 8;
                }
                4 => {
                    // 필드 끝
                    flush(&mut buf, &mut inl, &cur);
                    self.fields.pop();
                    cur = self.style_at(&shapes, i);
                    i += 8;
                }
                5..=8 | 19 | 20 => i += 8,
                24 => {
                    buf.push(b'-' as u16);
                    i += 1;
                }
                30 => {
                    buf.push(0xA0);
                    i += 1;
                }
                31 => {
                    buf.push(b' ' as u16);
                    i += 1;
                }
                1..=3 | 11 | 12 | 14..=18 | 21..=23 => {
                    flush(&mut buf, &mut inl, &cur);
                    if let Some(&(a, e)) = ctrls.get(next_ctrl) {
                        let ctrl = kids[a];
                        let sub = &kids[a + 1..e];
                        if self.control(&ctrl, sub, &mut inl, out, &mut after, &tmpl, &cur) {
                            made_block = true;
                        }
                    }
                    next_ctrl += 1;
                    cur = self.style_at(&shapes, i);
                    i += 8;
                }
                _ => i += 1,
            }
        }
        flush(&mut buf, &mut inl, &cur);
        if !inl.is_empty() || !made_block {
            out.push(Block::Para(Para { inlines: inl, ..tmpl }));
        }
        out.append(&mut after);
    }

    /// 컨트롤 하나. 문단 밖 블록(표 등)을 만들었으면 true
    #[allow(clippy::too_many_arguments)]
    fn control(
        &mut self,
        ctrl: &Rec,
        sub: &[Rec],
        inl: &mut Vec<Inline>,
        out: &mut Vec<Block>,
        after: &mut Vec<Block>,
        tmpl: &Para,
        st: &Style,
    ) -> bool {
        let b = ctrl.body;
        match &ctrl_id(ctrl) {
            b"secd" => {
                self.sh.outline = u16_at(b, 18);
                if let Some(pd) = sub.iter().find(|r| r.tag == PAGE_DEF) {
                    let p = page_def(pd.body);
                    if self.page_set {
                        out.push(Block::Section(p));
                    } else {
                        self.doc.page = p;
                        self.page_set = true;
                    }
                }
                false
            }
            b"tbl " => {
                if !inl.is_empty() {
                    out.push(Block::Para(Para { inlines: std::mem::take(inl), ..tmpl.clone() }));
                }
                let t = self.table(sub, ctrl.level + 1);
                out.push(t);
                true
            }
            b"gso " => {
                self.shape_object(ctrl, sub, inl, after);
                false
            }
            b"eqed" => {
                if let Some(eq) = sub.iter().find(|r| r.tag == EQEDIT) {
                    let script = wstr(eq.body, 6, u16_at(eq.body, 4));
                    inl.push(hwpeq::inline(&script));
                }
                false
            }
            b"fn  " | b"en  " => {
                let blocks = self.first_list(sub);
                inl.push(Inline::Note(blocks));
                false
            }
            b"head" | b"foot" => {
                let kind = u32_at(b, 4) & 3;
                let blocks = self.first_list(sub);
                let has = blocks.iter().any(|b| !matches!(b, Block::Para(p) if p.inlines.is_empty()));
                // 짝수 쪽 전용은 건너뛴다 (첫 쪽은 홀수 쪽)
                if has && kind != 1 {
                    let slot = if &ctrl_id(ctrl) == b"head" { &mut self.doc.header } else { &mut self.doc.footer };
                    if slot.is_none() {
                        *slot = Some(HeaderFooter { default: blocks, first: None });
                    }
                }
                false
            }
            b"atno" => {
                match u32_at(b, 4) & 0xF {
                    0 => inl.push(Inline::Field(Field::Page)),
                    1 | 2 => {} // 각주 번호는 Typst가 매긴다
                    _ => push_text(inl, &u16_at(b, 8).to_string(), st),
                }
                false
            }
            b"pgnp" => {
                if self.page_num.is_none() {
                    let attr = u32_at(b, 4);
                    let dash = char::from_u32(u16_at(b, 14) as u32);
                    self.page_num = page_number_para((attr >> 8) & 0xF, dash);
                }
                false
            }
            b"tcps" => {
                // 글자 겹치기: 겹친 글자들
                let s: String = wstr(b, 6, u16_at(b, 4)).chars().filter(|c| !c.is_control()).collect();
                push_text(inl, &s, st);
                false
            }
            id if id[0] == b'%' => {
                // 필드 시작: 하이퍼링크면 주소를 기억한다
                let link = if id == b"%hlk" { link_target(&wstr(b, 11, u16_at(b, 9))) } else { None };
                self.fields.push(link);
                false
            }
            _ => false,
        }
    }

    fn table(&mut self, kids: &[Rec], lvl: u16) -> Block {
        let mut cells = Vec::new();
        let mut i = 0;
        while i < kids.len() {
            let r = kids[i];
            if r.level == lvl && r.tag == LIST_HEADER {
                let end = list_end(kids, i);
                let b = r.body;
                let blocks = self.list(&kids[i + 1..end], lvl);
                cells.push(RawCell {
                    col: u16_at(b, 8),
                    row: u16_at(b, 10),
                    colspan: u16_at(b, 12).max(1),
                    rowspan: u16_at(b, 14).max(1),
                    width: pt(u32_at(b, 16) as i64),
                    fill: self.sh.fill(u16_at(b, 32)),
                    stroke: self.sh.borders(u16_at(b, 32)),
                    valign: valign_bits(u32_at(b, 4)),
                    height: pt(u32_at(b, 20) as i64),
                    blocks,
                });
                i = end;
            } else {
                i = subtree_end(kids, i);
            }
        }
        build_table(cells)
    }

    /// 그림·도형 묶음: 그림은 글자처럼(또는 문단 뒤에), 글상자 글은 문단 뒤에
    fn shape_object(&mut self, ctrl: &Rec, kids: &[Rec], inl: &mut Vec<Inline>, after: &mut Vec<Block>) {
        let b = ctrl.body;
        let as_char = u32_at(b, 4) & 1 != 0;
        let whole = (pt(u32_at(b, 16) as i64), pt(u32_at(b, 20) as i64));
        let mut pics: Vec<(usize, (f32, f32))> = Vec::new();
        let mut texts: Vec<Block> = Vec::new();
        let mut size = whole;
        let mut i = 0;
        while i < kids.len() {
            let r = kids[i];
            match r.tag {
                SHAPE_COMPONENT => {
                    // 맨 위 도형은 id가 두 번 적혀 있다
                    let off = if r.body.len() >= 8 && r.body[0..4] == r.body[4..8] { 8 } else { 4 };
                    let (w, h) = (u32_at(r.body, off + 20), u32_at(r.body, off + 24));
                    if w > 0 && h > 0 {
                        size = (pt(w as i64), pt(h as i64));
                    }
                    i += 1;
                }
                SHAPE_PICTURE => {
                    pics.push((u16_at(r.body, 71), size));
                    i += 1;
                }
                LIST_HEADER => {
                    let end = list_end(kids, i);
                    let lvl = r.level;
                    texts.extend(self.list(&kids[i + 1..end], lvl));
                    i = end;
                }
                _ => i += 1,
            }
        }
        let single = pics.len() == 1;
        let mut imgs = Vec::new();
        for (bin, sz) in pics {
            let (w, h) = if single && whole.0 > 0.0 { whole } else { sz };
            if let Some(file) = self.bin_image(bin) {
                imgs.push(Inline::Image(Image { file, width: Some(w), height: Some(h) }));
            }
        }
        if as_char {
            inl.extend(imgs);
        } else if !imgs.is_empty() {
            after.push(Block::Para(Para { inlines: imgs, align: Align::Center, indent: 0.0 }));
        }
        after.extend(texts);
    }

    /// BIN_DATA 번호(1부터) → 문서 그림 이름
    fn bin_image(&mut self, n: usize) -> Option<String> {
        let (id, ext, comp) = self.bins.get(n.checked_sub(1)?)?.clone();
        let raw = read_stream(&mut self.cf, &format!("/BinData/BIN{id:04X}.{ext}")).ok()?;
        let packed = comp == 1 || (comp == 0 && self.compressed);
        let data = if packed { inflate(&raw).unwrap_or(raw) } else { raw };
        self.doc.add_image(data)
    }
}

/// 목록 머리 속성의 세로 정렬 (5~6번 비트: 0 위, 1 가운데, 2 아래)
fn valign_bits(attr: u32) -> VAlign {
    match (attr >> 5) & 3 {
        1 => VAlign::Middle,
        2 => VAlign::Bottom,
        _ => VAlign::Top,
    }
}

fn page_def(b: &[u8]) -> PageSetup {
    let v = |i: usize| u32_at(b, i * 4) as i64;
    let (mut w, mut h) = (pt(v(0)), pt(v(1)));
    if u32_at(b, 36) & 1 != 0 && w < h {
        std::mem::swap(&mut w, &mut h);
    }
    // 위·아래 여백은 종이 끝에서 머리말·꼬리말까지, 본문은 그 안쪽에서 시작한다
    PageSetup { width: w, height: h, margin: [pt(v(4) + v(6)), pt(v(3)), pt(v(5) + v(7)), pt(v(2) + v(8))] }
}

/// 선 굵기 번호 → mm
pub(super) const LINE_MM: [f32; 16] = [0.1, 0.12, 0.15, 0.2, 0.25, 0.3, 0.4, 0.5, 0.6, 0.7, 1.0, 1.5, 2.0, 3.0, 4.0, 5.0];

fn border_fill(b: &[u8]) -> BorderFill {
    // 속성(2) + 테두리 4개(종류1·굵기1·색4: 왼쪽·오른쪽·위·아래) + 대각선(6) = 32바이트 뒤에 채우기 정보
    let mut borders = [None; 4];
    for (k, side) in borders.iter_mut().enumerate() {
        let at = 2 + k * 6;
        let kind = b.get(at).copied().unwrap_or(0);
        if kind != 0 {
            let mm = LINE_MM[(b.get(at + 1).copied().unwrap_or(0) as usize).min(15)];
            *side = Some((mm * 72.0 / 25.4, colorref(u32_at(b, at + 2)).unwrap_or([0, 0, 0])));
        }
    }
    let fill = if u32_at(b, 32) & 1 != 0 { colorref(u32_at(b, 36)).filter(|c| *c != [255, 255, 255]) } else { None };
    BorderFill { fill, borders: Some(borders) }
}

fn char_shape(b: &[u8]) -> Style {
    let attr = u32_at(b, 46);
    let shade = u32_at(b, 60);
    Style {
        italic: attr & 1 != 0,
        bold: attr & 2 != 0,
        underline: (attr >> 2) & 3 != 0,
        sup: attr & (1 << 15) != 0,
        sub: attr & (1 << 16) != 0,
        strike: (attr >> 18) & 7 != 0,
        size: Some(i32_at(b, 42) as f32 / 100.0).filter(|s| *s > 0.0),
        color: colorref(u32_at(b, 52)).filter(|c| *c != [0, 0, 0]),
        highlight: colorref(shade).filter(|c| *c != [255, 255, 255]),
        ..Default::default()
    }
}

fn para_shape(b: &[u8]) -> ParaShape {
    let a = u32_at(b, 0);
    let align = match (a >> 2) & 7 {
        1 => Align::Left,
        2 => Align::Right,
        3 => Align::Center,
        _ => Align::Justify,
    };
    let head = match (a >> 23) & 3 {
        1 => Head::Outline,
        2 => Head::Number(u16_at(b, 30)),
        3 => Head::Bullet(u16_at(b, 30)),
        _ => Head::None,
    };
    // 문단 여백은 HWPUNIT의 2배로 적혀 있다
    ParaShape { align, left: i32_at(b, 4) as f32 / 200.0, head, level: ((a >> 25) & 7) as usize }
}

fn numbering(b: &[u8]) -> Numbering {
    let mut levels = Vec::new();
    let mut at = 0;
    for _ in 0..7 {
        if at + 14 > b.len() {
            break;
        }
        let attr = u32_at(b, at);
        let n = u16_at(b, at + 12);
        let fmt = wstr(b, at + 14, n);
        levels.push((fmt, ((attr >> 5) & 0xF) as u8));
        at += 14 + n * 2;
    }
    Numbering { levels, start: u16_at(b, at) as u32 }
}

#[cfg(test)]
mod tests {
    #[test]
    fn numbers() {
        assert_eq!(super::number_text(3, 0), "3");
        assert_eq!(super::number_text(2, 8), "나");
        assert_eq!(super::number_text(1, 1), "①");
        assert_eq!(super::number_text(14, 3), "xiv");
        assert_eq!(super::link_target("http\\://a.b/c;1;0;0;").as_deref(), Some("http://a.b/c"));
    }
}
