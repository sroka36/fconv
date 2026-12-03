//! 문서 조판: 여러 형식(DOCX·PPTX·HTML·EPUB·MD·RTF…)을 하나의 '문서 모델'로 읽은 뒤
//! Typst(순수 Rust 조판 엔진) 코드로 바꿔 PDF를 만든다. 외부 프로그램을 쓰지 않는다.
//!
//! 흐름:  각 형식 읽기(reader) → Document(이 파일의 구조체) → Typst 코드 → world.rs가 PDF로

pub mod chart;
pub mod docx;
pub mod docx_out;
pub mod html;
pub mod hwp;
pub mod hwpeq;
pub mod hwpx;
pub mod msdoc;
pub mod msppt;
pub mod legacy;
pub mod math;
pub mod odt;
pub mod pptx;
pub mod rtf;
mod world;
pub mod xml;

use std::collections::HashMap;
use std::fmt::Write as _;

use anyhow::Result;

/// 글자 모양
#[derive(Clone, Default, PartialEq, Debug)]
pub struct Style {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    pub mono: bool,
    pub sup: bool,
    pub sub: bool,
    /// 글자 크기(pt)
    pub size: Option<f32>,
    pub color: Option<[u8; 3]>,
    pub highlight: Option<[u8; 3]>,
    pub font: Option<String>,
    pub link: Option<String>,
}

#[derive(Clone, Debug)]
pub enum Inline {
    Text(String, Style),
    /// 줄바꿈(문단은 그대로)
    Break,
    Image(Image),
    /// 쪽 번호 같은 자동 필드
    Field(Field),
    /// 각주 (번호는 Typst가 매기고 내용은 쪽 아래에)
    Note(Vec<Block>),
    /// 수식: Typst 수식 코드, 조판에 실패하면 대신 쓸 글자, 따로 한 줄로 놓는지
    Math { src: String, text: String, display: bool },
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Field {
    /// 지금 쪽 번호
    Page,
    /// 전체 쪽 수
    Pages,
}

/// 머리글·바닥글: 보통 쪽 것과 (있으면) 첫 쪽 것
#[derive(Clone, Debug, Default)]
pub struct HeaderFooter {
    pub default: Vec<Block>,
    pub first: Option<Vec<Block>>,
}

/// 차트 (그 자리에 막대·꺾은선·원 그래프를 직접 그린다)
#[derive(Clone, Debug)]
pub struct Chart {
    pub kind: ChartKind,
    pub title: Option<String>,
    pub categories: Vec<String>,
    pub series: Vec<Series>,
    /// pt
    pub width: f32,
    pub height: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum ChartKind {
    /// 세로 막대
    Column { stacked: bool },
    /// 가로 막대
    Bar { stacked: bool },
    Line,
    Pie,
}

#[derive(Clone, Debug, Default)]
pub struct Series {
    pub name: String,
    pub values: Vec<Option<f64>>,
    pub color: Option<[u8; 3]>,
    /// 원 그래프 조각마다 정한 색
    pub point_colors: Vec<Option<[u8; 3]>>,
}

#[derive(Clone, Debug)]
pub struct Image {
    /// Document::files 안의 이름
    pub file: String,
    /// pt 단위 크기 (없으면 원래 크기, 쪽보다 크면 쪽 폭에 맞춤)
    pub width: Option<f32>,
    pub height: Option<f32>,
}

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum Align {
    #[default]
    Left,
    Center,
    Right,
    Justify,
}

#[derive(Clone, Debug, Default)]
pub struct Para {
    pub inlines: Vec<Inline>,
    pub align: Align,
    /// 왼쪽 들여쓰기(pt)
    pub indent: f32,
}

#[derive(Clone, Debug, Default)]
pub struct Cell {
    pub blocks: Vec<Block>,
    pub colspan: usize,
    pub rowspan: usize,
    pub fill: Option<[u8; 3]>,
    /// 칸마다 정한 테두리 (왼쪽·오른쪽·위·아래: 두께 pt와 색, None = 선 없음). 없으면 표 기본 선
    pub stroke: Option<[Option<(f32, [u8; 3])>; 4]>,
    /// 칸 안 세로 정렬
    pub valign: VAlign,
    /// 칸의 최소 높이(pt), 0이면 내용만큼
    pub min_height: f32,
}

#[derive(Clone, Debug)]
pub enum Block {
    Para(Para),
    Heading(u8, Vec<Inline>),
    List { ordered: bool, items: Vec<Vec<Block>> },
    Table { rows: Vec<Vec<Cell>>, header_rows: usize, widths: Vec<f32> },
    Code(String),
    Quote(Vec<Block>),
    Rule,
    PageBreak,
    /// 슬라이드처럼 위치가 정해진 쪽 하나
    Slide(Slide),
    /// 새 구역: 여기부터 쪽 크기·여백이 바뀐다 (가로 쪽 등)
    Section(PageSetup),
    Chart(Chart),
}

#[derive(Clone, Debug, Default)]
pub struct Slide {
    pub width: f32,
    pub height: f32,
    pub background: Option<[u8; 3]>,
    pub items: Vec<Placed>,
}

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum VAlign {
    #[default]
    Top,
    Middle,
    Bottom,
}

#[derive(Clone, Debug, Default)]
pub enum PlacedContent {
    Text { blocks: Vec<Block>, valign: VAlign, inset: [f32; 4] },
    Image(String),
    #[default]
    Shape,
    /// 선: 상자의 한 꼭짓점에서 맞은편 꼭짓점까지 (뒤집힘에 따라 방향이 다르다)
    Line { flip_h: bool, flip_v: bool },
    Chart(Chart),
}

/// 슬라이드 위의 상자 하나 (pt 단위)
#[derive(Clone, Debug, Default)]
pub struct Placed {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub fill: Option<[u8; 3]>,
    /// 그라데이션 채우기: (색들, 방향 각도) — 있으면 fill 대신
    pub gradient: Option<(Vec<[u8; 3]>, f32)>,
    pub stroke: Option<[u8; 3]>,
    /// 테두리 두께(pt), 0이면 기본
    pub stroke_w: f32,
    pub ellipse: bool,
    /// 모서리 둥글기(pt)
    pub radius: f32,
    /// 시계 방향 회전(도)
    pub rotate: f32,
    pub content: PlacedContent,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PageSetup {
    pub width: f32,
    pub height: f32,
    /// 위·오른쪽·아래·왼쪽 여백
    pub margin: [f32; 4],
}

impl Default for PageSetup {
    fn default() -> Self {
        // A4, 여백 2cm
        PageSetup { width: 595.3, height: 841.9, margin: [56.7; 4] }
    }
}

#[derive(Default)]
pub struct Document {
    pub title: String,
    pub page: PageSetup,
    /// 기본 글자 크기(pt)
    pub base_size: Option<f32>,
    pub base_font: Option<String>,
    pub blocks: Vec<Block>,
    /// 그림 파일들 (이름 → 내용)
    pub files: HashMap<String, Vec<u8>>,
    pub header: Option<HeaderFooter>,
    pub footer: Option<HeaderFooter>,
}

impl Document {
    /// 그림을 넣고 이름을 돌려준다. Typst가 못 읽는 형식(BMP·TIFF 등)은 PNG로,
    /// 옛 Office 그림(EMF·WMF)은 SVG로 바꾼다. 알아볼 수 없는 것은 None.
    pub fn add_image(&mut self, bytes: Vec<u8>) -> Option<String> {
        let (ext, data) = match sniff(&bytes) {
            Some(ext) => (ext, bytes),
            // 옛 Office 그림(WMF·EMF)은 SVG로 옮긴다
            None if crate::convert::metafile::is_metafile(&bytes) => ("svg", crate::convert::metafile::to_svg(&bytes)?.into_bytes()),
            None => {
                let img = image::load_from_memory(&bytes).ok()?;
                let mut png = Vec::new();
                img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).ok()?;
                ("png", png)
            }
        };
        let name = format!("/img/{:04}.{ext}", self.files.len() + 1);
        self.files.insert(name.clone(), data);
        Some(name)
    }

    /// 쪽 안쪽 폭(pt)
    pub fn content_width(&self) -> f32 {
        self.page.width - self.page.margin[1] - self.page.margin[3]
    }

    /// 글자만 (TXT 저장용)
    pub fn to_text(&self) -> String {
        fn inl(out: &mut String, v: &[Inline]) {
            for i in v {
                match i {
                    Inline::Text(t, _) => out.push_str(&t.replace('\u{a0}', " ")),
                    Inline::Break => out.push('\n'),
                    Inline::Image(_) | Inline::Field(_) => {}
                    Inline::Math { text, .. } => out.push_str(text),
                    Inline::Note(b) => {
                        let mut s = String::new();
                        blocks(&mut s, b, 0);
                        let _ = write!(out, " [주: {}]", s.split_whitespace().collect::<Vec<_>>().join(" "));
                    }
                }
            }
        }
        fn blocks(out: &mut String, bs: &[Block], depth: usize) {
            for b in bs {
                match b {
                    Block::Para(p) => {
                        inl(out, &p.inlines);
                        out.push_str("\n\n");
                    }
                    Block::Heading(_, v) => {
                        inl(out, v);
                        out.push_str("\n\n");
                    }
                    Block::List { ordered, items } => {
                        for (n, it) in items.iter().enumerate() {
                            out.push_str(&"  ".repeat(depth));
                            if *ordered {
                                let _ = write!(out, "{}. ", n + 1);
                            } else {
                                out.push_str("- ");
                            }
                            let mut s = String::new();
                            blocks(&mut s, it, depth + 1);
                            out.push_str(s.trim_end());
                            out.push('\n');
                        }
                        out.push('\n');
                    }
                    Block::Table { rows, .. } => {
                        for r in rows {
                            let cells: Vec<String> = r
                                .iter()
                                .map(|c| {
                                    let mut s = String::new();
                                    blocks(&mut s, &c.blocks, 0);
                                    s.split_whitespace().collect::<Vec<_>>().join(" ")
                                })
                                .collect();
                            out.push_str(&cells.join("\t"));
                            out.push('\n');
                        }
                        out.push('\n');
                    }
                    Block::Code(c) => {
                        out.push_str(c);
                        out.push_str("\n\n");
                    }
                    Block::Quote(q) => blocks(out, q, depth),
                    Block::Rule | Block::PageBreak | Block::Section(_) => out.push('\n'),
                    Block::Chart(c) => {
                        if let Some(t) = &c.title {
                            out.push_str(t);
                            out.push('\n');
                        }
                        let _ = writeln!(out, "\t{}", c.categories.join("\t"));
                        for s in &c.series {
                            let vals: Vec<String> = s.values.iter().map(|v| v.map(fmt_num).unwrap_or_default()).collect();
                            let _ = writeln!(out, "{}\t{}", s.name, vals.join("\t"));
                        }
                        out.push('\n');
                    }
                    Block::Slide(s) => {
                        for it in &s.items {
                            if let PlacedContent::Text { blocks: b, .. } = &it.content {
                                blocks(out, b, 0);
                            }
                        }
                        out.push_str("\n\n");
                    }
                }
            }
        }
        let mut out = String::new();
        blocks(&mut out, &self.blocks, 0);
        // 빈 줄이 셋 이상 이어지지 않게
        let mut text = String::new();
        let mut blank = 0;
        for line in out.lines() {
            let line = line.trim_end();
            if line.is_empty() {
                blank += 1;
                if blank > 1 {
                    continue;
                }
            } else {
                blank = 0;
            }
            text.push_str(line);
            text.push('\n');
        }
        text.trim().to_string() + "\n"
    }

    pub fn to_pdf(&self) -> Result<Vec<u8>> {
        let src = self.to_typst(false);
        // 개발용: FCONV_DEBUG_TYPST=파일경로 이면 만든 Typst 원고를 저장
        #[cfg(debug_assertions)]
        if let Some(p) = std::env::var_os("FCONV_DEBUG_TYPST") {
            let _ = std::fs::write(p, &src);
        }
        match world::compile_pdf(src, &self.files) {
            // 수식 번역이 Typst가 못 읽는 코드를 만들었을 수 있다 → 수식을 글자로 바꿔 한 번 더
            Err(e) if self.has_math() => world::compile_pdf(self.to_typst(true), &self.files).map_err(|_| e),
            r => r,
        }
    }

    fn has_math(&self) -> bool {
        fn inl(v: &[Inline]) -> bool {
            v.iter().any(|i| match i {
                Inline::Math { .. } => true,
                Inline::Note(b) => blocks(b),
                _ => false,
            })
        }
        fn blocks(bs: &[Block]) -> bool {
            bs.iter().any(|b| match b {
                Block::Para(p) => inl(&p.inlines),
                Block::Heading(_, v) => inl(v),
                Block::List { items, .. } => items.iter().any(|i| blocks(i)),
                Block::Table { rows, .. } => rows.iter().flatten().any(|c| blocks(&c.blocks)),
                Block::Quote(b) => blocks(b),
                Block::Slide(s) => s.items.iter().any(|p| matches!(&p.content, PlacedContent::Text { blocks: b, .. } if blocks(b))),
                _ => false,
            })
        }
        let hf = |h: &Option<HeaderFooter>| h.as_ref().is_some_and(|h| blocks(&h.default) || h.first.as_deref().is_some_and(blocks));
        blocks(&self.blocks) || hf(&self.header) || hf(&self.footer)
    }

    /// Typst 코드로 바꾼다. 글자는 모두 Typst 문자열("…")로 넣어 특수문자 걱정이 없다.
    /// `plain_math`: 수식을 글자로 넣는다 (수식 조판이 실패했을 때)
    pub fn to_typst(&self, plain_math: bool) -> String {
        let mut w = Writer { out: String::new(), max_w: self.content_width(), plain_math };
        let p = self.page;
        let base_font = self.base_font.as_deref().map(font_name);
        let _ = writeln!(w.out, "#set document(title: {})", q(&self.title));
        let _ = writeln!(w.out, "#set page({})", page_args(&p));
        let _ = writeln!(
            w.out,
            "#set text(font: {}, size: {:.1}pt, lang: \"ko\", hyphenate: false)",
            font_list(base_font.as_deref(), false),
            self.base_size.unwrap_or(10.5)
        );
        w.out.push_str(PREAMBLE);
        // 머리글·바닥글 (첫 쪽이 다르면 쪽 번호를 보고 고른다)
        for (key, hf) in [("header", &self.header), ("footer", &self.footer)] {
            let Some(hf) = hf else { continue };
            let _ = write!(w.out, "#set page({key}: context {{ set text(size: 0.9em); if here().page() == 1 ");
            w.content(hf.first.as_deref().unwrap_or(&hf.default));
            w.out.push_str(" else ");
            w.content(&hf.default);
            w.out.push_str(" })\n");
        }
        for b in &self.blocks {
            match b {
                // 구역은 맨 바깥에서만 쪽 설정을 바꿀 수 있다
                Block::Section(ps) => {
                    let _ = write!(w.out, "#set page({})", page_args(ps));
                    w.max_w = ps.width - ps.margin[1] - ps.margin[3];
                }
                b => w.block(b),
            }
            w.out.push_str("\n\n");
        }
        w.out
    }
}

fn page_args(p: &PageSetup) -> String {
    format!(
        "width: {:.1}pt, height: {:.1}pt, margin: (top: {:.1}pt, right: {:.1}pt, bottom: {:.1}pt, left: {:.1}pt)",
        p.width.max(36.0),
        p.height.max(36.0),
        p.margin[0],
        p.margin[1],
        p.margin[2],
        p.margin[3]
    )
}

/// 차트 눈금·값 글자: 정수면 정수로, 아니면 소수 둘째 자리까지
fn fmt_num(v: f64) -> String {
    if (v - v.round()).abs() < 1e-9 && v.abs() < 1e15 {
        format!("{}", v.round() as i64)
    } else {
        let s = format!("{v:.2}");
        s.trim_end_matches('0').trim_end_matches('.').to_string()
    }
}

/// 공통 모양: 줄 간격, 표·코드·인용·링크 모양
const PREAMBLE: &str = r##"#set par(leading: 0.7em, spacing: 0.9em)
#show raw: set text(font: ("Consolas", "D2Coding", "Malgun Gothic"), size: 0.92em)
#show raw.where(block: true): block.with(fill: luma(245), inset: 8pt, radius: 3pt, width: 100%)
#show link: set text(fill: rgb("#1a5fb4"))
#show heading: set block(above: 1.2em, below: 0.7em)
#set table(stroke: 0.5pt + luma(150), inset: 5pt)
#show math.equation: set text(font: ("Cambria Math", "Segoe UI Symbol", "Malgun Gothic"))
#set list(indent: 0.8em)
#set enum(indent: 0.8em)
"##;

/// 그림 형식을 앞 몇 바이트로 알아낸다 (Typst가 바로 읽을 수 있는 것만)
fn sniff(b: &[u8]) -> Option<&'static str> {
    if b.starts_with(b"\x89PNG") {
        Some("png")
    } else if b.starts_with(&[0xFF, 0xD8]) {
        Some("jpg")
    } else if b.starts_with(b"GIF8") {
        Some("gif")
    } else {
        let head = String::from_utf8_lossy(&b[..b.len().min(512)]).to_ascii_lowercase();
        if head.contains("<svg") { Some("svg") } else { None }
    }
}

/// SVG 글의 width·height(pt) — 우리가 만든 SVG는 pt로 적는다
pub fn svg_size(svg: &[u8]) -> Option<(f32, f32)> {
    let s = std::str::from_utf8(svg).ok()?;
    let head = &s[..s.find('>')?];
    let get = |k: &str| -> Option<f32> {
        let at = head.find(&format!(" {k}=\""))? + k.len() + 3;
        let v = &head[at..at + head[at..].find('"')?];
        crate::convert::typeset::xml::length_pt(v)
    };
    Some((get("width")?, get("height")?))
}

/// 한국어 이름으로 적힌 글꼴을 Windows 글꼴의 영어 이름으로
fn font_name(name: &str) -> String {
    let n = name.trim();
    match n {
        "맑은 고딕" => "Malgun Gothic",
        "함초롬바탕" | "함초롱바탕" | "HCR Batang" => "HCR Batang",
        "함초롬돋움" | "함초롱돋움" | "HCR Dotum" => "HCR Dotum",
        "굴림" | "굴림체" => "Gulim",
        "돋움" | "돋움체" => "Dotum",
        "바탕" | "바탕체" => "Batang",
        "궁서" | "궁서체" => "Gungsuh",
        "나눔고딕" => "NanumGothic",
        "나눔명조" => "NanumMyeongjo",
        "MS 明朝" | "ＭＳ 明朝" => "MS Mincho",
        "MS ゴシック" | "ＭＳ ゴシック" => "MS Gothic",
        "宋体" => "SimSun",
        "微软雅黑" => "Microsoft YaHei",
        _ => n,
    }
    .to_string()
}

/// 글꼴 목록: 원하는 글꼴 → 한글이 있는 기본 글꼴 순으로 (없는 글자는 Typst가 다음 글꼴에서 찾음)
fn font_list(first: Option<&str>, mono: bool) -> String {
    let mut v: Vec<String> = Vec::new();
    // "Times New Roman,함초롬바탕"처럼 여러 개가 올 수 있다 (영문 글꼴, 한글 글꼴)
    let given: Vec<String> =
        first.unwrap_or("").split(',').map(|f| f.trim().trim_matches(['"', '\''])).filter(|f| !f.is_empty()).map(font_name).collect();
    // 영문 글꼴과 한글 글꼴이 따로 정해졌으면 영문 글꼴은 라틴 글자에만 쓴다
    // (Typst의 covers: "latin-in-cjk"는 문장부호만 걸러서 한글은 막지 못한다)
    // (맑은 고딕처럼 한글도 든 영문 글꼴이 한글 글꼴 자리를 빼앗지 않게)
    let latin_only = given.len() >= 2 && given[0] != given[1];
    v.extend(given.iter().cloned());
    // 이 컴퓨터에 없을 수 있는 한글 글꼴은 모양이 비슷한 Windows 글꼴을 뒤에 둔다 (한글 글꼴 것 먼저)
    let alts: Vec<String> = given.iter().rev().filter_map(|f| similar_font(f)).map(String::from).collect();
    v.extend(alts);
    if mono {
        v.extend(["Consolas", "D2Coding"].map(String::from));
    }
    v.extend(["Malgun Gothic", "Segoe UI", "Microsoft YaHei", "MS Gothic", "Segoe UI Symbol", "Segoe UI Emoji"].map(String::from));
    v.dedup();
    let items: Vec<String> = v
        .iter()
        .enumerate()
        .map(|(i, s)| {
            if i == 0 && latin_only {
                // 라틴·그리스·키릴·기호 범위만 (한글 자모 U+1100~, 한글·한자 U+3000~ 는 뒤 글꼴로)
                format!(r#"(name: {}, covers: regex("[\u{{20}}-\u{{10FF}}\u{{1E00}}-\u{{2BFF}}]"))"#, q(s))
            } else {
                q(s)
            }
        })
        .collect();
    format!("({},)", items.join(", "))
}

/// 한글 문서에 자주 나오는 글꼴 → 비슷한 Windows 기본 글꼴 (명조·바탕 계열 / 고딕·돋움 계열)
fn similar_font(name: &str) -> Option<&'static str> {
    let n = name.to_lowercase();
    if ["명조", "바탕", "myeongjo", "batang", "궁서", "필기", "serif"].iter().any(|k| n.contains(k)) && !n.contains("sans") {
        Some("Batang")
    } else if n.contains("돋움") || n.contains("dotum") {
        Some("Dotum")
    } else if n.contains("굴림") || n.contains("gulim") {
        Some("Gulim")
    } else if ["고딕", "gothic", "헤드라인", "견출", "sans"].iter().any(|k| n.contains(k)) {
        Some("Malgun Gothic")
    } else {
        None
    }
}

/// Typst 문자열 리터럴
pub fn q(s: &str) -> String {
    let mut o = String::with_capacity(s.len() + 2);
    o.push('"');
    for c in s.chars() {
        match c {
            '\\' => o.push_str("\\\\"),
            '"' => o.push_str("\\\""),
            '\n' | '\r' => o.push(' '),
            '\t' => o.push_str("    "),
            c if c.is_control() => {}
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

fn rgb(c: [u8; 3]) -> String {
    format!("rgb(\"#{:02x}{:02x}{:02x}\")", c[0], c[1], c[2])
}

/// 링크는 웹 주소·메일만 살린다 (파일·스크립트 주소는 버림)
fn safe_link(url: &str) -> Option<&str> {
    let l = url.trim().to_ascii_lowercase();
    (l.starts_with("http://") || l.starts_with("https://") || l.starts_with("mailto:")).then_some(url.trim())
}

struct Writer {
    out: String,
    /// 지금 자리의 최대 폭(pt) — 그림이 넘치지 않게
    max_w: f32,
    plain_math: bool,
}

impl Writer {
    fn blocks(&mut self, bs: &[Block]) {
        for (i, b) in bs.iter().enumerate() {
            if i > 0 {
                self.out.push_str("\n\n");
            }
            self.block(b);
        }
    }

    /// 블록들을 [ ... ] 내용 묶음으로
    fn content(&mut self, bs: &[Block]) {
        self.out.push('[');
        self.blocks(bs);
        self.out.push(']');
    }

    fn block(&mut self, b: &Block) {
        match b {
            Block::Para(p) => self.para(p),
            Block::Heading(level, inl) => {
                let _ = write!(self.out, "#heading(level: {}, outlined: false)[", (*level).clamp(1, 6));
                self.inlines(inl);
                self.out.push(']');
            }
            Block::List { ordered, items } => {
                self.out.push_str(if *ordered { "#enum(" } else { "#list(" });
                for it in items {
                    self.content(it);
                    self.out.push_str(", ");
                }
                self.out.push(')');
            }
            Block::Table { rows, header_rows, widths } => self.table(rows, *header_rows, widths),
            Block::Code(text) => {
                let _ = write!(self.out, "#raw(block: true, {})", q_raw(text));
            }
            Block::Quote(bs) => {
                self.out.push_str("#block(inset: (left: 10pt, y: 2pt), stroke: (left: 2pt + luma(190)))");
                self.content(bs);
            }
            Block::Rule => self.out.push_str("#line(length: 100%, stroke: 0.5pt + luma(160))"),
            Block::PageBreak => self.out.push_str("#pagebreak(weak: true)"),
            Block::Slide(s) => self.slide(s),
            // 표·목록 안에서는 쪽 설정을 못 바꾸므로 쪽만 나눈다 (맨 바깥은 to_typst가 처리)
            Block::Section(_) => self.out.push_str("#pagebreak(weak: true)"),
            Block::Chart(c) => {
                let w = c.width.min(self.max_w).max(40.0);
                let h = c.height * (w / c.width.max(1.0));
                self.out.push_str("#block(breakable: false)[");
                self.chart(c, w, h);
                self.out.push(']');
            }
        }
    }

    fn para(&mut self, p: &Para) {
        if p.inlines.is_empty() {
            // 빈 문단 = 빈 줄
            self.out.push_str("#v(0.8em)");
            return;
        }
        let mut close = 0;
        // 글자 크기가 정해진 문단은 줄 간격도 그 크기에 맞춘다 (안 그러면 큰 글자 줄이 겹친다)
        // (크기가 안 정해진 글자가 하나라도 있으면 그 글자까지 커지므로 감싸지 않는다)
        let sizes: Vec<Option<f32>> = p
            .inlines
            .iter()
            .filter_map(|i| match i {
                Inline::Text(t, s) if !t.trim().is_empty() => Some(s.size),
                _ => None,
            })
            .collect();
        let size = if sizes.iter().all(Option::is_some) {
            sizes.iter().flatten().copied().fold(None, |m: Option<f32>, s| Some(m.map_or(s, |m| m.max(s))))
        } else {
            None
        };
        if let Some(sz) = size.filter(|z| *z > 1.0 && *z < 400.0) {
            let _ = write!(self.out, "#text(size: {sz:.1}pt)[");
            close += 1;
        }
        if p.indent > 0.5 {
            let _ = write!(self.out, "#pad(left: {:.1}pt)[", p.indent.min(self.max_w * 0.6));
            close += 1;
        }
        match p.align {
            Align::Center => self.out.push_str("#align(center)["),
            Align::Right => self.out.push_str("#align(right)["),
            Align::Justify => self.out.push_str("#par(justify: true)["),
            Align::Left => close -= 1,
        }
        close += 1;
        self.inlines(&p.inlines);
        for _ in 0..close {
            self.out.push(']');
        }
    }

    fn inlines(&mut self, inl: &[Inline]) {
        // 문단 맨 끝의 줄바꿈은 빈 줄을 만들기만 하므로 버린다
        let end = inl.iter().rposition(|i| !matches!(i, Inline::Break)).map_or(0, |p| p + 1);
        for i in &inl[..end] {
            match i {
                Inline::Text(t, s) => self.text(t, s),
                Inline::Break => self.out.push_str("#linebreak()"),
                Inline::Image(img) => {
                    self.out.push_str("#box(");
                    self.image(img);
                    self.out.push(')');
                }
                Inline::Field(Field::Page) => self.out.push_str("#context counter(page).display();"),
                Inline::Field(Field::Pages) => self.out.push_str("#context str(counter(page).final().first());"),
                Inline::Note(bs) => {
                    self.out.push_str("#footnote");
                    let saved = self.max_w;
                    self.content(bs);
                    self.max_w = saved;
                    self.out.push(';');
                }
                Inline::Math { src, text, display } => {
                    if self.plain_math || src.trim().is_empty() {
                        self.text(text, &Style { italic: true, ..Default::default() });
                    } else if *display {
                        let _ = write!(self.out, "$ {} $", src.trim());
                    } else {
                        let _ = write!(self.out, "${}$", src.trim());
                    }
                }
            }
        }
    }

    fn image(&mut self, img: &Image) {
        let _ = write!(self.out, "image({}", q(&img.file));
        match (img.width, img.height) {
            (Some(w), h) if w > 0.0 => {
                let k = (self.max_w / w).min(1.0);
                let _ = write!(self.out, ", width: {:.1}pt", w * k);
                if let Some(h) = h.filter(|h| *h > 0.0) {
                    let _ = write!(self.out, ", height: {:.1}pt, fit: \"stretch\"", h * k);
                }
            }
            _ => {
                let _ = write!(self.out, ", width: auto");
            }
        }
        self.out.push(')');
    }

    fn text(&mut self, t: &str, s: &Style) {
        if t.is_empty() {
            return;
        }
        // 감싸는 함수들: link(underline(strike(super(text(...)))))
        let mut close = 0;
        self.out.push('#');
        let link = s.link.as_deref().and_then(safe_link);
        if let Some(url) = link {
            let _ = write!(self.out, "link({}, ", q(url));
            close += 1;
        }
        if s.underline {
            self.out.push_str("underline(");
            close += 1;
        }
        if s.strike {
            self.out.push_str("strike(");
            close += 1;
        }
        if let Some(h) = s.highlight {
            let _ = write!(self.out, "highlight(fill: {}, ", rgb(h));
            close += 1;
        }
        if s.sup {
            self.out.push_str("super(");
            close += 1;
        } else if s.sub {
            self.out.push_str("sub(");
            close += 1;
        }
        let mut args = String::new();
        if s.bold {
            args.push_str("weight: \"bold\", ");
        }
        if s.italic {
            args.push_str("style: \"italic\", ");
        }
        if let Some(sz) = s.size.filter(|z| *z > 1.0 && *z < 400.0) {
            let _ = write!(args, "size: {sz:.1}pt, ");
        }
        if let Some(c) = s.color {
            let _ = write!(args, "fill: {}, ", rgb(c));
        }
        if s.font.is_some() || s.mono {
            let _ = write!(args, "font: {}, ", font_list(s.font.as_deref(), s.mono));
        }
        if args.is_empty() {
            self.out.push_str(&q(t));
        } else {
            let _ = write!(self.out, "text({args}{})", q(t));
        }
        for _ in 0..close {
            self.out.push(')');
        }
        // 함수 호출 바로 뒤에 글자가 붙어 다음 인자로 읽히지 않게
        self.out.push(';');
        if close == 0 && args.is_empty() {
            // '#"글자"' 뒤의 ';'는 그대로 출력되므로 없앤다
            self.out.pop();
        }
    }

    fn table(&mut self, rows: &[Vec<Cell>], header_rows: usize, widths: &[f32]) {
        let ncols = rows.iter().map(|r| r.iter().map(|c| c.colspan.max(1)).sum::<usize>()).max().unwrap_or(1).max(1);
        if widths.len() == ncols && widths.iter().all(|w| *w > 0.0) {
            let cols: Vec<String> = widths.iter().map(|w| format!("{w:.2}fr")).collect();
            let _ = write!(self.out, "#table(columns: ({},), ", cols.join(", "));
        } else {
            let _ = write!(self.out, "#table(columns: {ncols}, ");
        }
        let saved = self.max_w;
        self.max_w = saved / ncols as f32;
        for (ri, row) in rows.iter().enumerate() {
            let header = ri < header_rows;
            for c in row {
                self.out.push_str("table.cell(");
                if c.colspan > 1 {
                    let _ = write!(self.out, "colspan: {}, ", c.colspan.min(ncols));
                }
                if c.rowspan > 1 {
                    let _ = write!(self.out, "rowspan: {}, ", c.rowspan);
                }
                if let Some(st) = c.stroke {
                    let side = |s: Option<(f32, [u8; 3])>| match s {
                        Some((w, col)) => format!("{:.2}pt + {}", w.max(0.1), rgb(col)),
                        None => "none".into(),
                    };
                    let _ = write!(
                        self.out,
                        "stroke: (left: {}, right: {}, top: {}, bottom: {}), inset: (x: 3pt, y: 2pt), ",
                        side(st[0]),
                        side(st[1]),
                        side(st[2]),
                        side(st[3])
                    );
                }
                if let Some(f) = c.fill {
                    let _ = write!(self.out, "fill: {}, ", rgb(f));
                } else if header {
                    self.out.push_str("fill: luma(238), ");
                }
                match c.valign {
                    VAlign::Top => {}
                    VAlign::Middle => self.out.push_str("align: horizon, "),
                    VAlign::Bottom => self.out.push_str("align: bottom, "),
                }
                self.out.push(')');
                // 최소 높이: 폭 0짜리 상자와 나란히 놓으면 줄 높이가 둘 중 큰 쪽이 된다
                let min_h = c.min_height - if c.stroke.is_some() { 4.0 } else { 10.0 };
                if min_h > 2.0 {
                    let al = match c.valign {
                        VAlign::Top => "top",
                        VAlign::Middle => "horizon",
                        VAlign::Bottom => "bottom",
                    };
                    let _ = write!(self.out, "[#grid(columns: (0pt, 1fr), align: {al}, box(height: {min_h:.1}pt), ");
                }
                if header {
                    self.out.push_str("[#set text(weight: \"bold\"); ");
                    self.blocks(&c.blocks);
                    self.out.push(']');
                } else {
                    self.content(&c.blocks);
                }
                if min_h > 2.0 {
                    self.out.push_str(")]");
                }
                self.out.push_str(", ");
            }
        }
        self.max_w = saved;
        self.out.push(')');
    }

    fn slide(&mut self, s: &Slide) {
        let _ = write!(self.out, "#page(width: {:.1}pt, height: {:.1}pt, margin: 0pt", s.width.max(10.0), s.height.max(10.0));
        if let Some(bg) = s.background {
            let _ = write!(self.out, ", fill: {}", rgb(bg));
        }
        self.out.push_str(")[");
        let saved = self.max_w;
        for it in &s.items {
            let (w, h) = (it.w.max(1.0), it.h.max(1.0));
            let sw = if it.stroke_w > 0.0 { it.stroke_w.min(50.0) } else { 0.75 };
            let _ = write!(self.out, "#place(top + left, dx: {:.1}pt, dy: {:.1}pt, ", it.x, it.y);
            // 회전: 자리는 그대로 두고 가운데를 축으로 돌린다
            let rotated = it.rotate.abs() > 0.1 && it.rotate.is_finite();
            if rotated {
                let _ = write!(self.out, "rotate({:.2}deg, reflow: false, ", it.rotate);
            }
            if let PlacedContent::Line { flip_h, flip_v } = &it.content {
                let (it_w, it_h) = (it.w.max(0.0), it.h.max(0.0));
                let (s0, s1) = if flip_h ^ flip_v { ((0.0, it_h), (it_w, 0.0)) } else { ((0.0, 0.0), (it_w, it_h)) };
                let color = it.stroke.map(rgb).unwrap_or_else(|| "black".into());
                let _ = write!(
                    self.out,
                    "box(width: {:.1}pt, height: {:.1}pt, place(line(start: ({:.1}pt, {:.1}pt), end: ({:.1}pt, {:.1}pt), stroke: {sw:.2}pt + {color})))",
                    it_w.max(0.1),
                    it_h.max(0.1),
                    s0.0,
                    s0.1,
                    s1.0,
                    s1.1
                );
                if rotated {
                    self.out.push(')');
                }
                self.out.push_str(")\n");
                continue;
            }
            let shape = if it.ellipse { "ellipse" } else { "box" };
            let _ = write!(self.out, "{shape}(width: {w:.1}pt, height: {h:.1}pt");
            if let Some((cols, angle)) = it.gradient.as_ref().filter(|g| g.0.len() >= 2) {
                let cs: Vec<String> = cols.iter().map(|c| rgb(*c)).collect();
                let _ = write!(self.out, ", fill: gradient.linear({}, angle: {:.1}deg)", cs.join(", "), angle);
            } else if let Some(f) = it.fill.or(it.gradient.as_ref().and_then(|g| g.0.first().copied())) {
                let _ = write!(self.out, ", fill: {}", rgb(f));
            }
            if let Some(st) = it.stroke {
                let _ = write!(self.out, ", stroke: {sw:.2}pt + {}", rgb(st));
            }
            if it.radius > 0.0 && !it.ellipse {
                let _ = write!(self.out, ", radius: {:.1}pt", it.radius.min(w / 2.0).min(h / 2.0));
            }
            match &it.content {
                PlacedContent::Shape | PlacedContent::Line { .. } => self.out.push(')'),
                PlacedContent::Chart(c) => {
                    self.out.push_str(", ");
                    let mut sub = Writer { out: String::new(), max_w: w, plain_math: self.plain_math };
                    sub.out.push('[');
                    sub.chart(c, w, h);
                    sub.out.push(']');
                    self.out.push_str(&sub.out);
                    self.out.push(')');
                }
                PlacedContent::Image(f) => {
                    let _ = write!(self.out, ", image({}, width: 100%, height: 100%, fit: \"stretch\"))", q(f));
                }
                PlacedContent::Text { blocks, valign, inset } => {
                    let _ = write!(
                        self.out,
                        ", inset: (top: {:.1}pt, right: {:.1}pt, bottom: {:.1}pt, left: {:.1}pt), ",
                        inset[0], inset[1], inset[2], inset[3]
                    );
                    let v = match valign {
                        VAlign::Top => "top",
                        VAlign::Middle => "horizon",
                        VAlign::Bottom => "bottom",
                    };
                    self.max_w = (w - inset[1] - inset[3]).max(10.0);
                    let _ = write!(self.out, "align({v}, block(width: 100%)[#set par(spacing: 0.5em); ");
                    self.blocks(blocks);
                    // ] 내용 끝, ) align 끝, ) box 끝 (place는 아래에서 닫는다)
                    self.out.push_str("]))");
                }
            }
            if rotated {
                self.out.push(')');
            }
            // place( 닫기
            self.out.push_str(")\n");
        }
        self.max_w = saved;
        self.out.push(']');
    }

    /// 차트를 w×h(pt) 상자 안에 직접 그린다. 좌표는 모두 여기서 계산해서 넣는다.
    fn chart(&mut self, c: &Chart, w: f32, h: f32) {
        const PALETTE: [[u8; 3]; 8] = [
            [0x44, 0x72, 0xC4],
            [0xED, 0x7D, 0x31],
            [0xA5, 0xA5, 0xA5],
            [0xFF, 0xC0, 0x00],
            [0x5B, 0x9B, 0xD5],
            [0x70, 0xAD, 0x47],
            [0x26, 0x44, 0x78],
            [0x9E, 0x48, 0x0E],
        ];
        let o = &mut self.out;
        let _ = write!(o, "#box(width: {w:.1}pt, height: {h:.1}pt)[#set text(size: 7pt); ");
        let place = |o: &mut String, x: f32, y: f32, body: &str| {
            let _ = write!(o, "#place(top + left, dx: {x:.1}pt, dy: {y:.1}pt, {body})");
        };
        let mut top = 4.0;
        if let Some(t) = c.title.as_ref().filter(|t| !t.trim().is_empty()) {
            let _ = write!(o, "#place(top + center, dy: 2pt, text(size: 9pt, weight: \"bold\", {}))", q(t));
            top = 18.0;
        }
        let series: Vec<&Series> = c.series.iter().filter(|s| !s.values.is_empty()).collect();
        let ncat = series.iter().map(|s| s.values.len()).max().unwrap_or(0).max(c.categories.len());
        if series.is_empty() || ncat == 0 {
            o.push(']');
            return;
        }
        let color = |i: usize, s: &Series| s.color.unwrap_or(PALETTE[i % PALETTE.len()]);
        let cat = |i: usize| c.categories.get(i).cloned().unwrap_or_else(|| (i + 1).to_string());
        // 범례 (아래쪽 한 줄)
        let legend: Vec<(String, [u8; 3])> = if c.kind == ChartKind::Pie {
            let s = series[0];
            (0..ncat).map(|i| (cat(i), s.point_colors.get(i).copied().flatten().unwrap_or(PALETTE[i % PALETTE.len()]))).collect()
        } else {
            series.iter().enumerate().map(|(i, s)| (s.name.clone(), color(i, s))).collect()
        };
        let mut bottom = 4.0;
        if legend.len() > 1 || c.kind == ChartKind::Pie {
            o.push_str("#place(bottom + center, dy: -2pt)[");
            for (name, col) in &legend {
                let _ = write!(o, "#box(rect(width: 6pt, height: 6pt, fill: {}, stroke: none)) #{} #h(6pt) ", rgb(*col), q(name));
            }
            o.push(']');
            bottom = 16.0;
        }
        if c.kind == ChartKind::Pie {
            let s = series[0];
            let vals: Vec<f64> = (0..ncat).map(|i| s.values.get(i).copied().flatten().unwrap_or(0.0).max(0.0)).collect();
            let total: f64 = vals.iter().sum();
            let r = ((w - 8.0).min(h - top - bottom - 4.0) / 2.0).max(4.0);
            let (cx, cy) = (w / 2.0, top + (h - top - bottom) / 2.0);
            if total > 0.0 {
                let mut a0 = -std::f64::consts::FRAC_PI_2;
                for (i, v) in vals.iter().enumerate() {
                    let a1 = a0 + v / total * std::f64::consts::TAU;
                    if *v > 0.0 {
                        let col = s.point_colors.get(i).copied().flatten().unwrap_or(PALETTE[i % PALETTE.len()]);
                        let steps = (((a1 - a0) / 0.05).ceil() as usize).max(2);
                        let mut pts = vec![format!("({cx:.1}pt, {cy:.1}pt)")];
                        for k in 0..=steps {
                            let a = a0 + (a1 - a0) * k as f64 / steps as f64;
                            let (x, y) = (cx + r * a.cos() as f32, cy + r * a.sin() as f32);
                            pts.push(format!("({x:.1}pt, {y:.1}pt)"));
                        }
                        let _ = write!(o, "#place(top + left, polygon(fill: {}, stroke: 0.75pt + white, {}))", rgb(col), pts.join(", "));
                        // 비율 글자
                        let mid = (a0 + a1) / 2.0;
                        let (lx, ly) = (cx + r * 0.65 * mid.cos() as f32, cy + r * 0.65 * mid.sin() as f32);
                        let pct = format!("{:.0}%", v / total * 100.0);
                        place(o, lx - 12.0, ly - 5.0, &format!("box(width: 24pt, align(center, text(fill: white, weight: \"bold\", {})))", q(&pct)));
                    }
                    a0 = a1;
                }
            }
            o.push(']');
            return;
        }
        // 값 범위 (쌓은 막대는 합계로)
        let stacked = matches!(c.kind, ChartKind::Column { stacked: true } | ChartKind::Bar { stacked: true });
        let (mut lo, mut hi) = (0.0f64, 0.0f64);
        for i in 0..ncat {
            if stacked {
                let (mut p, mut n) = (0.0, 0.0);
                for s in &series {
                    let v = s.values.get(i).copied().flatten().unwrap_or(0.0);
                    if v >= 0.0 { p += v } else { n += v }
                }
                hi = hi.max(p);
                lo = lo.min(n);
            } else {
                for s in &series {
                    if let Some(v) = s.values.get(i).copied().flatten() {
                        hi = hi.max(v);
                        lo = lo.min(v);
                    }
                }
            }
        }
        if hi - lo <= 0.0 {
            hi = lo + 1.0;
        }
        // 보기 좋은 눈금 간격 (1·2·2.5·5 × 10^n)
        let raw = (hi - lo) / 5.0;
        let mag = 10f64.powf(raw.log10().floor());
        let step = [1.0, 2.0, 2.5, 5.0, 10.0].iter().map(|k| k * mag).find(|s| *s >= raw).unwrap_or(10.0 * mag);
        let (lo, hi) = ((lo / step).floor() * step, (hi / step).ceil() * step);
        let ticks: Vec<f64> = (0..=((hi - lo) / step).round() as usize).map(|k| lo + step * k as f64).collect();
        let horizontal = matches!(c.kind, ChartKind::Bar { .. });
        let label_w = if horizontal {
            (c.categories.iter().map(|s| s.chars().count()).max().unwrap_or(2) as f32 * 4.5).clamp(16.0, w * 0.3)
        } else {
            ticks.iter().map(|t| fmt_num(*t).len()).max().unwrap_or(1) as f32 * 4.2 + 6.0
        };
        let (px, py) = (label_w + 4.0, top + 2.0);
        let (pw, ph) = ((w - px - 6.0).max(10.0), (h - py - bottom - if horizontal { 12.0 } else { 12.0 }).max(10.0));
        let span = (hi - lo) as f32;
        // 값 → 좌표 (세로 막대·꺾은선: y, 가로 막대: x)
        let vy = |v: f64| py + ph - ((v - lo) as f32 / span) * ph;
        let vx = |v: f64| px + ((v - lo) as f32 / span) * pw;
        // 눈금선과 값 글자
        for t in &ticks {
            if horizontal {
                let x = vx(*t);
                let _ = write!(o, "#place(top + left, line(start: ({x:.1}pt, {py:.1}pt), end: ({x:.1}pt, {:.1}pt), stroke: 0.4pt + luma(215)))", py + ph);
                place(o, x - 15.0, py + ph + 2.0, &format!("box(width: 30pt, align(center, {}))", q(&fmt_num(*t))));
            } else {
                let y = vy(*t);
                let _ = write!(o, "#place(top + left, line(start: ({px:.1}pt, {y:.1}pt), end: ({:.1}pt, {y:.1}pt), stroke: 0.4pt + luma(215)))", px + pw);
                place(o, 0.0, y - 4.5, &format!("box(width: {:.1}pt, align(right, {}))", label_w, q(&fmt_num(*t))));
            }
        }
        let ns = series.len();
        let gap = if horizontal { ph } else { pw } / ncat as f32;
        // 항목 이름
        for i in 0..ncat {
            let name = cat(i);
            if horizontal {
                let y = py + gap * (i as f32 + 0.5);
                place(o, 0.0, y - 4.5, &format!("box(width: {label_w:.1}pt, align(right, {}))", q(&name)));
            } else {
                let x = px + gap * i as f32;
                place(o, x, py + ph + 2.0, &format!("box(width: {gap:.1}pt, align(center, {}))", q(&name)));
            }
        }
        match c.kind {
            ChartKind::Column { .. } | ChartKind::Bar { .. } => {
                let inner = gap * 0.7;
                let bw = if stacked { inner } else { inner / ns as f32 };
                for i in 0..ncat {
                    let (mut pos, mut neg) = (0.0f64, 0.0f64);
                    for (si, s) in series.iter().enumerate() {
                        let Some(v) = s.values.get(i).copied().flatten() else { continue };
                        let (a, b) = if stacked {
                            if v >= 0.0 {
                                pos += v;
                                (pos - v, pos)
                            } else {
                                neg += v;
                                (neg, neg - v)
                            }
                        } else if v >= 0.0 {
                            (0.0f64.max(lo), v)
                        } else {
                            (v, 0.0f64.min(hi))
                        };
                        let off = gap * i as f32 + gap * 0.15 + if stacked { 0.0 } else { bw * si as f32 };
                        let col = rgb(color(si, s));
                        if horizontal {
                            let (x0, x1) = (vx(a), vx(b));
                            place(o, x0, py + off, &format!("rect(width: {:.1}pt, height: {bw:.1}pt, fill: {col}, stroke: none)", (x1 - x0).max(0.0)));
                        } else {
                            let (y0, y1) = (vy(b), vy(a));
                            place(o, px + off, y0, &format!("rect(width: {bw:.1}pt, height: {:.1}pt, fill: {col}, stroke: none)", (y1 - y0).max(0.0)));
                        }
                    }
                }
            }
            ChartKind::Line => {
                for (si, s) in series.iter().enumerate() {
                    let col = rgb(color(si, s));
                    let pts: Vec<Option<(f32, f32)>> =
                        (0..ncat).map(|i| s.values.get(i).copied().flatten().map(|v| (px + gap * (i as f32 + 0.5), vy(v)))).collect();
                    for pair in pts.windows(2) {
                        if let [Some(a), Some(b)] = pair {
                            let _ = write!(o, "#place(top + left, line(start: ({:.1}pt, {:.1}pt), end: ({:.1}pt, {:.1}pt), stroke: 1.5pt + {col}))", a.0, a.1, b.0, b.1);
                        }
                    }
                    for p in pts.iter().flatten() {
                        place(o, p.0 - 2.0, p.1 - 2.0, &format!("circle(radius: 2pt, fill: {col}, stroke: none)"));
                    }
                }
            }
            ChartKind::Pie => {}
        }
        // 축선
        let _ = write!(o, "#place(top + left, line(start: ({px:.1}pt, {:.1}pt), end: ({:.1}pt, {:.1}pt), stroke: 0.6pt + luma(130)))", py + ph, px + pw, py + ph);
        o.push(']');
    }
}

/// 코드 블록용 문자열: 줄바꿈을 살린다
fn q_raw(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '\\' => o.push_str("\\\\"),
            '"' => o.push_str("\\\""),
            '\n' => o.push_str("\\n"),
            '\t' => o.push_str("    "),
            '\r' => {}
            c if c.is_control() => {}
            c => o.push(c),
        }
    }
    o.push('"');
    o
}

/// 빈 문단을 뺀다 (머리글·바닥글은 빈 문단 하나만 있는 경우가 많다)
pub fn drop_empty(bs: Vec<Block>) -> Vec<Block> {
    bs.into_iter()
        .filter(|b| match b {
            Block::Para(p) => p.inlines.iter().any(|i| match i {
                Inline::Text(t, _) => !t.trim().is_empty(),
                Inline::Break => false,
                _ => true,
            }),
            _ => true,
        })
        .collect()
}

/// 글자만 있는 문단 하나
#[cfg(test)]
pub fn plain(text: impl Into<String>) -> Block {
    Block::Para(Para { inlines: vec![Inline::Text(text.into(), Style::default())], ..Default::default() })
}

/// 일반 글자 → 문서 (빈 줄로 문단을 나누고, 한 줄 바꿈은 줄바꿈으로)
pub fn from_text(text: &str, title: &str) -> Document {
    let mut doc = Document { title: title.into(), ..Default::default() };
    for chunk in text.replace("\r\n", "\n").split("\n\n") {
        let mut inl = Vec::new();
        for (i, line) in chunk.split('\n').enumerate() {
            if i > 0 {
                inl.push(Inline::Break);
            }
            // 앞쪽 공백(들여쓰기)은 줄 바꿈 없는 공백으로 살린다
            let lead = line.len() - line.trim_start_matches([' ', '\t']).len();
            let fixed: String =
                line[..lead].replace('\t', "    ").chars().map(|_| '\u{a0}').collect::<String>() + &line[lead..];
            if !fixed.is_empty() {
                inl.push(Inline::Text(fixed, Style::default()));
            }
        }
        doc.blocks.push(Block::Para(Para { inlines: inl, ..Default::default() }));
    }
    doc
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quoting() {
        assert_eq!(q("a\"b\\c"), "\"a\\\"b\\\\c\"");
    }

    #[test]
    fn styled_text() {
        let mut w = Writer { out: String::new(), max_w: 400.0, plain_math: false };
        w.text("x", &Style { bold: true, link: Some("https://a.b".into()), ..Default::default() });
        assert_eq!(w.out, "#link(\"https://a.b\", text(weight: \"bold\", \"x\"));");
        let mut w = Writer { out: String::new(), max_w: 400.0, plain_math: false };
        w.text("y", &Style::default());
        assert_eq!(w.out, "#\"y\"");
    }

    #[test]
    fn compiles_korean() {
        let mut d = from_text("안녕하세요 \"따옴표\" #해시 [괄호] $달러$\n\n둘째 문단", "t");
        d.blocks.push(Block::Table {
            rows: vec![vec![
                Cell { blocks: vec![plain("가")], colspan: 1, rowspan: 1, fill: None, ..Default::default() },
                Cell { blocks: vec![plain("나")], colspan: 1, rowspan: 1, fill: None, ..Default::default() },
            ]],
            header_rows: 1,
            widths: vec![],
        });
        let pdf = d.to_pdf().unwrap();
        assert!(pdf.starts_with(b"%PDF"));
    }
}
