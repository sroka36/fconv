//! 표 계산(스프레드시트): XLSX · XLS · ODS · CSV 읽기, 그리고
//! PDF·그림(조판) · CSV · HTML · XLSX로 내보내기.
//!
//! 형식마다 읽는 방법은 다르지만 모두 같은 모양(`Book` → `Sheet` → 칸 `SCell`)으로 모은다.
//! 칸에는 '값'(숫자·글자·참거짓·오류)과 '모양'(글꼴·채우기·테두리·정렬·표시 형식)이 따로 있다.
//! 화면에 보이는 글자는 값 + 표시 형식으로 만든다(numfmt.rs). 예: 45994 + "yyyy-mm-dd" → 2025-12-03
//!
//! 수식은 계산하지 않는다. 파일에 저장돼 있는 '마지막으로 계산된 값'을 쓴다.

pub mod numfmt;
mod ods;
mod xls;
mod xlsx;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::rc::Rc;

use anyhow::{Result, bail};

use super::typeset::{Align, Block, Cell, Document, Inline, PageSetup, Para, Style, VAlign};
use super::{Ctx, Reserved, pdf};
use crate::formats::{Category, Format};

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Val {
    #[default]
    Empty,
    Num(f64),
    Str(String),
    Bool(bool),
    Err(String),
}

/// 선 하나: 두께(pt)와 색
pub type Border = Option<(f32, [u8; 3])>;

/// 칸 모양
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CellStyle {
    pub font: Style,
    pub fill: Option<[u8; 3]>,
    /// 왼쪽·오른쪽·위·아래
    pub border: [Border; 4],
    /// None = '일반'(숫자는 오른쪽, 글자는 왼쪽)
    pub align: Option<Align>,
    /// None = 아래 (엑셀 기본)
    pub valign: Option<VAlign>,
    pub wrap: bool,
    /// 표시 형식 ("" = 일반)
    pub fmt: String,
}

#[derive(Clone, Debug, Default)]
pub struct SCell {
    pub val: Val,
    pub style: Rc<CellStyle>,
    /// 파일에 이미 '보이는 글자'가 들어 있으면 (ODS, CSV) 그걸 그대로 쓴다
    pub shown: Option<String>,
    /// 칸 안에서 글자마다 모양이 다른 글 (굵은 단어 등)
    pub runs: Option<Vec<(String, Style)>>,
}

impl SCell {
    fn is_blank(&self) -> bool {
        self.val == Val::Empty && self.shown.as_deref().is_none_or(str::is_empty) && self.runs.is_none()
    }
    fn has_look(&self) -> bool {
        self.style.fill.is_some() || self.style.border.iter().any(Option::is_some)
    }
}

#[derive(Clone, Debug)]
pub struct Sheet {
    pub name: String,
    /// (행, 열) → 칸. 0부터 센다
    pub cells: BTreeMap<(u32, u32), SCell>,
    /// 열 너비(pt)
    pub col_w: HashMap<u32, f32>,
    pub default_col_w: f32,
    /// 행 높이(pt)
    pub row_h: HashMap<u32, f32>,
    pub default_row_h: f32,
    pub hidden_rows: HashSet<u32>,
    pub hidden_cols: HashSet<u32>,
    /// 합친 칸: (첫 행, 첫 열, 끝 행, 끝 열)
    pub merges: Vec<[u32; 4]>,
    pub landscape: Option<bool>,
    /// 눈금선 인쇄
    pub gridlines: bool,
    pub hidden: bool,
}

impl Sheet {
    pub fn new(name: &str) -> Sheet {
        Sheet {
            name: name.to_string(),
            cells: BTreeMap::new(),
            col_w: HashMap::new(),
            default_col_w: 48.0,
            row_h: HashMap::new(),
            default_row_h: 16.5,
            hidden_rows: HashSet::new(),
            hidden_cols: HashSet::new(),
            merges: Vec::new(),
            landscape: None,
            gridlines: false,
            hidden: false,
        }
    }
}

#[derive(Debug, Default)]
pub struct Book {
    pub sheets: Vec<Sheet>,
    pub date1904: bool,
    /// 통합 문서의 기본 글꼴
    pub font: Style,
}

/// 엑셀 열 너비의 단위: 통합 문서 기본 글꼴의 '숫자 한 글자 폭'(픽셀, 96dpi).
/// Calibri 11pt = 7픽셀, 맑은 고딕 11pt = 8픽셀이라 같은 '너비 10'도 글꼴마다 실제 폭이 다르다.
pub fn digit_px(font: &Style) -> f32 {
    let px = font.size.unwrap_or(11.0) * 96.0 / 72.0;
    let name = font.font.as_deref().unwrap_or("").to_lowercase();
    // 숫자 '0'의 폭(글자 크기 대비)
    let em = if ["calibri", "cambria", "candara", "corbel", "consolas"].iter().any(|f| name.contains(f)) { 0.507 } else { 0.55 };
    (px * em).round().max(4.0)
}

/// 파일에 적힌 열 너비(여백까지 친 글자 수) → pt
pub fn width_to_pt(w: f32, mdw: f32) -> f32 {
    (w * mdw).trunc().max(0.0) * 0.75
}

/// 기본 열 너비(여백 없는 글자 수, 보통 8) → pt. 엑셀은 8을 '8.43글자 + 여백 5픽셀'로 그린다
pub fn base_width_to_pt(chars: f32, mdw: f32) -> f32 {
    ((chars + 0.43) * mdw + 5.0).trunc() * 0.75
}

/// pt → 파일에 적을 열 너비
pub fn pt_to_width(pt: f32, mdw: f32) -> f32 {
    (pt / 0.75 / mdw * 256.0).round() / 256.0
}

/// 엑셀 97 기본 색표 (색 번호 → RGB). 0~7은 고정, 8~63은 파일이 바꿀 수 있다
pub const PALETTE: [[u8; 3]; 64] = {
    const fn c(v: u32) -> [u8; 3] {
        [(v >> 16) as u8, (v >> 8) as u8, v as u8]
    }
    [
        c(0x000000), c(0xFFFFFF), c(0xFF0000), c(0x00FF00), c(0x0000FF), c(0xFFFF00), c(0xFF00FF), c(0x00FFFF),
        c(0x000000), c(0xFFFFFF), c(0xFF0000), c(0x00FF00), c(0x0000FF), c(0xFFFF00), c(0xFF00FF), c(0x00FFFF),
        c(0x800000), c(0x008000), c(0x000080), c(0x808000), c(0x800080), c(0x008080), c(0xC0C0C0), c(0x808080),
        c(0x9999FF), c(0x993366), c(0xFFFFCC), c(0xCCFFFF), c(0x660066), c(0xFF8080), c(0x0066CC), c(0xCCCCFF),
        c(0x000080), c(0xFF00FF), c(0xFFFF00), c(0x00FFFF), c(0x800080), c(0x800000), c(0x008080), c(0x0000FF),
        c(0x00CCFF), c(0xCCFFFF), c(0xCCFFCC), c(0xFFFF99), c(0x99CCFF), c(0xFF99CC), c(0xCC99FF), c(0xFFCC99),
        c(0x3366FF), c(0x33CCCC), c(0x99CC00), c(0xFFCC00), c(0xFF9900), c(0xFF6600), c(0x666699), c(0x969696),
        c(0x003366), c(0x339966), c(0x003300), c(0x333300), c(0x993300), c(0x993366), c(0x333399), c(0x333333),
    ]
};

/// 엑셀 선 모양 이름 → 두께(pt)
pub fn line_width(style: &str) -> Option<f32> {
    Some(match style {
        "" | "none" => return None,
        "hair" => 0.25,
        "thin" | "dotted" | "dashed" | "dashDot" | "dashDotDot" => 0.5,
        "medium" | "mediumDashed" | "mediumDashDot" | "mediumDashDotDot" | "slantDashDot" => 1.0,
        "thick" => 1.5,
        "double" => 1.5,
        _ => 0.5,
    })
}

// ───────────── 보이는 글자 ─────────────

/// 칸의 보이는 글자와 (표시 형식이 정한) 글자 색
pub fn display(c: &SCell, date1904: bool) -> (String, Option<[u8; 3]>) {
    if let Some(s) = &c.shown {
        return (s.clone(), None);
    }
    if let Some(r) = &c.runs {
        return (r.iter().map(|(t, _)| t.as_str()).collect(), None);
    }
    let fmt = if c.style.fmt.is_empty() { "General" } else { c.style.fmt.as_str() };
    match &c.val {
        Val::Empty => (String::new(), None),
        Val::Num(v) => numfmt::format_number(*v, fmt, date1904),
        Val::Str(s) => (numfmt::format_text(s, fmt), None),
        Val::Bool(b) => (if *b { "TRUE" } else { "FALSE" }.into(), None),
        Val::Err(e) => (e.clone(), None),
    }
}

/// 엑셀 '일반' 정렬: 숫자는 오른쪽, 참거짓·오류는 가운데, 글자는 왼쪽
fn auto_align(c: &SCell) -> Align {
    if let Some(a) = c.style.align {
        return a;
    }
    match &c.val {
        Val::Num(_) => Align::Right,
        Val::Bool(_) | Val::Err(_) => Align::Center,
        _ => Align::Left,
    }
}

/// 글자 폭 어림 (pt): 한글·한자는 글자 크기만큼, 나머지는 절반 조금 넘게
fn text_width(s: &str, size: f32) -> f32 {
    s.lines()
        .map(|l| l.chars().map(|c| if (c as u32) >= 0x1100 { size } else { size * 0.55 }).sum::<f32>())
        .fold(0.0, f32::max)
}

// ───────────── 쪽에 놓을 표 만들기 ─────────────

/// 화면(인쇄)에 놓을 칸 하나
struct LCell {
    colspan: usize,
    rowspan: usize,
    text: String,
    color: Option<[u8; 3]>,
    cell: Option<SCell>,
    border: [Border; 4],
}

/// 쪽에 놓을 모양: 보이는 열·너비, 행마다 (높이, 칸들)
struct Layout {
    widths: Vec<f32>,
    rows: Vec<(f32, Vec<LCell>)>,
}

/// 내용이 있는 범위(값이 있거나 채우기·테두리가 있는 칸)
fn used_range(sh: &Sheet) -> Option<(u32, u32, u32, u32)> {
    let mut r = (u32::MAX, u32::MAX, 0, 0);
    let mut any = false;
    for (&(row, col), c) in &sh.cells {
        if c.is_blank() && !c.has_look() {
            continue;
        }
        any = true;
        r = (r.0.min(row), r.1.min(col), r.2.max(row), r.3.max(col));
    }
    if !any {
        return None;
    }
    for m in &sh.merges {
        if sh.cells.get(&(m[0], m[1])).is_some_and(|c| !c.is_blank() || c.has_look()) {
            r = (r.0.min(m[0]), r.1.min(m[1]), r.2.max(m[2]), r.3.max(m[3]));
        }
    }
    Some(r)
}

fn layout(sh: &Sheet, date1904: bool, base_size: f32) -> Option<Layout> {
    let (r0, c0, r1, c1) = used_range(sh)?;
    let cols: Vec<u32> = (c0..=c1).filter(|c| !sh.hidden_cols.contains(c)).collect();
    let rows: Vec<u32> = (r0..=r1).filter(|r| !sh.hidden_rows.contains(r)).collect();
    if cols.is_empty() || rows.is_empty() {
        return None;
    }
    let width = |c: u32| sh.col_w.get(&c).copied().unwrap_or(sh.default_col_w).max(1.0);
    let col_pos: HashMap<u32, usize> = cols.iter().enumerate().map(|(i, c)| (*c, i)).collect();
    // 합친 칸: 왼쪽 위 칸 → 범위, 가려진 칸들
    let mut merge_at: HashMap<(u32, u32), [u32; 4]> = HashMap::new();
    let mut covered: HashSet<(u32, u32)> = HashSet::new();
    for m in &sh.merges {
        merge_at.insert((m[0], m[1]), *m);
        for r in m[0]..=m[2].min(r1) {
            for c in m[1]..=m[3].min(c1) {
                if (r, c) != (m[0], m[1]) {
                    covered.insert((r, c));
                }
            }
        }
    }
    let blank = |r: u32, c: u32| sh.cells.get(&(r, c)).is_none_or(|x| x.is_blank() && !x.has_look());
    // 테두리: 칸 자신의 선이 없으면 이웃 칸의 맞닿은 선을 쓴다 (엑셀은 한쪽에만 적어 두기도 한다)
    let side = |r: u32, c: u32, k: usize| sh.cells.get(&(r, c)).and_then(|x| x.style.border[k]);
    let next_col = |c: u32, d: i32| -> Option<u32> {
        let i = *col_pos.get(&c)? as i32 + d;
        cols.get(usize::try_from(i).ok()?).copied()
    };
    let row_idx: HashMap<u32, usize> = rows.iter().enumerate().map(|(i, r)| (*r, i)).collect();
    let next_row = |r: u32, d: i32| -> Option<u32> {
        let i = *row_idx.get(&r)? as i32 + d;
        rows.get(usize::try_from(i).ok()?).copied()
    };
    let grid = if sh.gridlines { Some((0.25, [191, 191, 191])) } else { None };

    let mut out_rows = Vec::new();
    for &r in &rows {
        let h = sh.row_h.get(&r).copied().unwrap_or(sh.default_row_h);
        let mut line = Vec::new();
        let mut skip_until: Option<u32> = None;
        for &c in &cols {
            if covered.contains(&(r, c)) || skip_until.is_some_and(|s| c <= s) {
                continue;
            }
            let cell = sh.cells.get(&(r, c));
            let (mut colspan, mut rowspan) = (1usize, 1usize);
            let (mut last_r, mut last_c) = (r, c);
            if let Some(m) = merge_at.get(&(r, c)) {
                colspan = cols.iter().filter(|x| (m[1]..=m[3]).contains(x)).count().max(1);
                rowspan = rows.iter().filter(|x| (m[0]..=m[2]).contains(x)).count().max(1);
                last_r = m[2].min(r1);
                last_c = m[3].min(c1);
            }
            let (text, color) = cell.map(|x| display(x, date1904)).unwrap_or_default();
            // 줄바꿈하지 않는 왼쪽 정렬 글은 오른쪽 빈 칸으로 넘쳐 보인다 → 그 칸들과 합친다
            if let Some(x) = cell
                && colspan == 1
                && !x.style.wrap
                && auto_align(x) == Align::Left
                && !text.contains('\n')
            {
                let size = x.style.font.size.unwrap_or(base_size);
                let need = text_width(&text, size) + 6.0;
                let mut have = width(c);
                let mut cur = c;
                while have < need {
                    let Some(n) = next_col(cur, 1) else { break };
                    if !blank(r, n) || covered.contains(&(r, n)) || merge_at.contains_key(&(r, n)) {
                        break;
                    }
                    have += width(n);
                    colspan += 1;
                    cur = n;
                }
                if cur != c {
                    skip_until = Some(cur);
                    last_c = cur;
                }
            }
            let mut border = [
                side(r, c, 0).or_else(|| next_col(c, -1).and_then(|p| side(r, p, 1))),
                side(r, last_c, 1).or_else(|| next_col(last_c, 1).and_then(|n| side(r, n, 0))),
                side(r, c, 2).or_else(|| next_row(r, -1).and_then(|p| side(p, c, 3))),
                side(last_r, c, 3).or_else(|| next_row(last_r, 1).and_then(|n| side(n, c, 2))),
            ];
            if grid.is_some() {
                for b in &mut border {
                    if b.is_none() {
                        *b = grid;
                    }
                }
            }
            line.push(LCell { colspan, rowspan, text, color, cell: cell.cloned(), border });
        }
        out_rows.push((h, line));
    }
    Some(Layout { widths: cols.iter().map(|&c| width(c)).collect(), rows: out_rows })
}

/// 칸 글자 → 문단 안의 글 조각 (줄바꿈은 Break로)
fn inlines(text: &str, style: &Style) -> Vec<Inline> {
    let mut v = Vec::new();
    for (i, line) in text.split('\n').enumerate() {
        if i > 0 {
            v.push(Inline::Break);
        }
        if !line.is_empty() {
            v.push(Inline::Text(line.to_string(), style.clone()));
        }
    }
    v
}

/// 기본 글꼴과 같은 크기·글꼴은 지워서 Typst 코드를 줄인다
fn trim_style(mut s: Style, base: &Style) -> Style {
    if s.font == base.font {
        s.font = None;
    }
    if s.size == base.size {
        s.size = None;
    }
    s
}

/// 통합 문서 → 조판할 문서 (시트마다 새 쪽, 시트 폭에 맞춰 세로/가로 쪽)
pub fn to_document(book: &Book, title: &str) -> Result<Document> {
    let mut doc = Document { title: title.to_string(), ..Default::default() };
    doc.base_font = book.font.font.clone();
    doc.base_size = Some(book.font.size.unwrap_or(11.0));
    let base_size = doc.base_size.unwrap_or(11.0);
    let sheets: Vec<(&Sheet, Layout)> =
        book.sheets.iter().filter(|s| !s.hidden).filter_map(|s| layout(s, book.date1904, base_size).map(|l| (s, l))).collect();
    if sheets.is_empty() {
        bail!("내용이 있는 시트가 없습니다");
    }
    let many = sheets.len() > 1;
    for (k, (sh, lay)) in sheets.iter().enumerate() {
        // 엑셀 기본 여백: 좌우 0.7인치, 위아래 0.75인치
        let (side, tb) = (50.4, 54.0);
        let total: f32 = lay.widths.iter().sum();
        let landscape = sh.landscape.unwrap_or(total > 595.3 - 2.0 * side);
        let (w, h) = if landscape { (841.9, 595.3) } else { (595.3, 841.9) };
        // 시트가 쪽보다 좁으면 오른쪽 여백을 늘려 원래 너비 그대로 둔다
        let right = if total < w - 2.0 * side { w - side - total } else { side };
        let page = PageSetup { width: w, height: h, margin: [tb, right, tb, side] };
        if k == 0 {
            doc.page = page;
        } else {
            doc.blocks.push(Block::Section(page));
        }
        if many {
            doc.blocks.push(Block::Para(Para {
                inlines: vec![Inline::Text(sh.name.clone(), Style { bold: true, size: Some(9.0), color: Some([110, 110, 110]), ..Default::default() })],
                ..Default::default()
            }));
        }
        let mut rows = Vec::new();
        for (h, line) in &lay.rows {
            let mut out = Vec::new();
            for lc in line {
                let (style, align, valign, fill) = match &lc.cell {
                    Some(x) => (trim_style(x.style.font.clone(), &book.font), auto_align(x), x.style.valign.unwrap_or(VAlign::Bottom), x.style.fill),
                    None => (Style::default(), Align::Left, VAlign::Bottom, None),
                };
                let mut ins = Vec::new();
                match lc.cell.as_ref().and_then(|x| x.runs.as_ref()) {
                    Some(runs) => {
                        for (t, s) in runs {
                            ins.extend(inlines(t, &trim_style(s.clone(), &book.font)));
                        }
                    }
                    None => {
                        let mut s = style.clone();
                        if lc.color.is_some() {
                            s.color = lc.color;
                        }
                        ins = inlines(&lc.text, &s);
                    }
                }
                out.push(Cell {
                    blocks: vec![Block::Para(Para { inlines: ins, align, indent: 0.0 })],
                    colspan: lc.colspan,
                    rowspan: lc.rowspan,
                    fill,
                    stroke: Some(lc.border),
                    valign,
                    min_height: if lc.rowspan == 1 { *h } else { 0.0 },
                });
            }
            rows.push(out);
        }
        doc.blocks.push(Block::Table { rows, header_rows: 0, widths: lay.widths.clone() });
    }
    Ok(doc)
}

// ───────────── CSV · HTML 쓰기 ─────────────

/// 시트 → CSV 글 (보이는 글자 그대로, A1부터)
fn sheet_csv(sh: &Sheet, date1904: bool) -> String {
    let Some((_, _, r1, c1)) = used_range(sh) else { return String::new() };
    let mut s = String::new();
    for r in 0..=r1 {
        let mut fields = Vec::new();
        for c in 0..=c1 {
            let t = sh.cells.get(&(r, c)).map(|x| display(x, date1904).0).unwrap_or_default();
            if t.contains([',', '"', '\n', '\r']) {
                fields.push(format!("\"{}\"", t.replace('"', "\"\"")));
            } else {
                fields.push(t);
            }
        }
        // 줄 끝의 빈 칸은 엑셀처럼 남겨 둔다 (열 수가 줄마다 같아야 다른 프로그램이 읽기 쉽다)
        s.push_str(&fields.join(","));
        s.push_str("\r\n");
    }
    s
}

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn css_color(c: [u8; 3]) -> String {
    format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

fn css_font(s: &Style) -> String {
    let mut css = String::new();
    if s.bold {
        css.push_str("font-weight:bold;");
    }
    if s.italic {
        css.push_str("font-style:italic;");
    }
    match (s.underline, s.strike) {
        (true, true) => css.push_str("text-decoration:underline line-through;"),
        (true, false) => css.push_str("text-decoration:underline;"),
        (false, true) => css.push_str("text-decoration:line-through;"),
        _ => {}
    }
    if let Some(z) = s.size {
        css.push_str(&format!("font-size:{z}pt;"));
    }
    if let Some(c) = s.color {
        css.push_str(&format!("color:{};", css_color(c)));
    }
    if let Some(f) = &s.font {
        css.push_str(&format!("font-family:'{}';", f.replace('\'', "")));
    }
    css
}

fn book_html(book: &Book, title: &str) -> String {
    let base = book.font.size.unwrap_or(11.0);
    let mut h = format!(
        "<!DOCTYPE html>\n<html lang=\"ko\"><head><meta charset=\"utf-8\"><title>{}</title>\n<style>\n\
         body{{font-family:'{}',sans-serif;font-size:{base}pt;margin:24px}}\n\
         table{{border-collapse:collapse;table-layout:fixed;margin-bottom:32px}}\n\
         td{{padding:1px 4px;overflow:hidden;white-space:nowrap;vertical-align:bottom}}\n\
         h2{{font-size:13pt;color:#555}}\n</style></head><body>\n",
        esc(title),
        esc(book.font.font.as_deref().unwrap_or("Malgun Gothic"))
    );
    let many = book.sheets.iter().filter(|s| !s.hidden).count() > 1;
    for sh in book.sheets.iter().filter(|s| !s.hidden) {
        let Some(lay) = layout(sh, book.date1904, base) else { continue };
        if many {
            h.push_str(&format!("<h2>{}</h2>\n", esc(&sh.name)));
        }
        h.push_str("<table>\n<colgroup>");
        for w in &lay.widths {
            h.push_str(&format!("<col style=\"width:{w:.1}pt\">"));
        }
        h.push_str("</colgroup>\n");
        for (rh, line) in &lay.rows {
            h.push_str(&format!("<tr style=\"height:{rh:.1}pt\">"));
            for lc in line {
                let mut css = String::new();
                let mut body = String::new();
                if let Some(x) = &lc.cell {
                    css.push_str(&css_font(&trim_style(x.style.font.clone(), &book.font)));
                    match auto_align(x) {
                        Align::Left => {}
                        Align::Center => css.push_str("text-align:center;"),
                        Align::Right => css.push_str("text-align:right;"),
                        Align::Justify => css.push_str("text-align:justify;"),
                    }
                    match x.style.valign {
                        Some(VAlign::Top) => css.push_str("vertical-align:top;"),
                        Some(VAlign::Middle) => css.push_str("vertical-align:middle;"),
                        _ => {}
                    }
                    if x.style.wrap {
                        css.push_str("white-space:pre-wrap;");
                    }
                    if let Some(f) = x.style.fill {
                        css.push_str(&format!("background:{};", css_color(f)));
                    }
                    match &x.runs {
                        Some(runs) => {
                            for (t, s) in runs {
                                body.push_str(&format!("<span style=\"{}\">{}</span>", css_font(&trim_style(s.clone(), &book.font)), esc(t).replace('\n', "<br>")));
                            }
                        }
                        None => body = esc(&lc.text).replace('\n', "<br>"),
                    }
                    if let Some(c) = lc.color {
                        css.push_str(&format!("color:{};", css_color(c)));
                    }
                }
                for (k, name) in ["left", "right", "top", "bottom"].iter().enumerate() {
                    if let Some((w, c)) = lc.border[k] {
                        css.push_str(&format!("border-{name}:{:.2}pt solid {};", w.max(0.5), css_color(c)));
                    }
                }
                h.push_str("<td");
                if lc.colspan > 1 {
                    h.push_str(&format!(" colspan=\"{}\"", lc.colspan));
                }
                if lc.rowspan > 1 {
                    h.push_str(&format!(" rowspan=\"{}\"", lc.rowspan));
                }
                if !css.is_empty() {
                    h.push_str(&format!(" style=\"{css}\""));
                }
                h.push('>');
                h.push_str(&body);
                h.push_str("</td>");
            }
            h.push_str("</tr>\n");
        }
        h.push_str("</table>\n");
    }
    h.push_str("</body></html>\n");
    h
}

// ───────────── CSV 읽기 ─────────────

/// 구분 문자 고르기: 따옴표 밖에서 첫 몇 줄에 가장 고르게 많이 나오는 것
fn sniff_delim(text: &str, tsv: bool) -> char {
    if tsv {
        return '\t';
    }
    let lines: Vec<&str> = text.lines().take(10).collect();
    let mut best = (',', 0usize);
    for d in [',', '\t', ';', '|'] {
        let counts: Vec<usize> = lines
            .iter()
            .map(|l| {
                let mut q = false;
                l.chars().filter(|&c| {
                    if c == '"' {
                        q = !q;
                    }
                    !q && c == d
                }).count()
            })
            .collect();
        let min = counts.iter().copied().min().unwrap_or(0);
        if min > best.1 {
            best = (d, min);
        }
    }
    best.0
}

fn parse_csv(text: &str, delim: char) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    let mut row = Vec::new();
    let mut field = String::new();
    let mut quoted = false;
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if quoted {
            if c == '"' {
                if chars.peek() == Some(&'"') {
                    field.push('"');
                    chars.next();
                } else {
                    quoted = false;
                }
            } else {
                field.push(c);
            }
        } else if c == '"' && field.is_empty() {
            quoted = true;
        } else if c == delim {
            row.push(std::mem::take(&mut field));
        } else if c == '\n' || c == '\r' {
            if c == '\r' && chars.peek() == Some(&'\n') {
                chars.next();
            }
            row.push(std::mem::take(&mut field));
            rows.push(std::mem::take(&mut row));
        } else {
            field.push(c);
        }
    }
    if !field.is_empty() || !row.is_empty() {
        row.push(field);
        rows.push(row);
    }
    rows
}

/// "1234", "-0.5", "1e3" 같은 숫자. 앞자리 0("007")이나 전화번호는 글자로 둔다
fn csv_number(s: &str) -> Option<f64> {
    let t = s.trim();
    if t.is_empty() || t.len() > 15 {
        return None;
    }
    let digits = t.trim_start_matches('-');
    if digits.len() > 1 && digits.starts_with('0') && !digits.starts_with("0.") {
        return None;
    }
    if !t.chars().all(|c| c.is_ascii_digit() || matches!(c, '-' | '.' | 'e' | 'E' | '+')) {
        return None;
    }
    t.parse().ok()
}

fn read_csv(input: &Path) -> Result<Book> {
    let text = super::doc::decode_text(&std::fs::read(input)?);
    let tsv = input.extension().is_some_and(|e| e.eq_ignore_ascii_case("tsv") || e.eq_ignore_ascii_case("tab"));
    let delim = sniff_delim(&text, tsv);
    let rows = parse_csv(&text, delim);
    let name = input.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let mut sh = Sheet::new(&name);
    sh.gridlines = true;
    let mut widths: HashMap<u32, f32> = HashMap::new();
    for (r, row) in rows.iter().enumerate() {
        for (c, f) in row.iter().enumerate() {
            if f.is_empty() {
                continue;
            }
            let val = match csv_number(f) {
                Some(n) => Val::Num(n),
                None => Val::Str(f.clone()),
            };
            let w = widths.entry(c as u32).or_default();
            *w = w.max(text_width(f, 11.0) + 8.0);
            sh.cells.insert((r as u32, c as u32), SCell { shown: matches!(val, Val::Num(_)).then(|| f.clone()), val, ..Default::default() });
        }
    }
    sh.col_w = widths.into_iter().map(|(c, w)| (c, w.clamp(30.0, 300.0))).collect();
    Ok(Book { sheets: vec![sh], date1904: false, font: Style { font: Some("Malgun Gothic".into()), size: Some(10.0), ..Default::default() } })
}

// ───────────── 진입점 ─────────────

pub fn read_book(input: &Path, from: Format) -> Result<Book> {
    match from {
        Format::Xlsx => xlsx::read(input),
        Format::Xls => xls::read(input),
        Format::Ods => ods::read(input),
        Format::Csv => read_csv(input),
        _ => bail!("표 계산 형식이 아닙니다"),
    }
}

pub fn convert(input: &Path, from: Format, output: &Path, to: Format, ctx: &Ctx) -> Result<PathBuf> {
    let title = input.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
    let book = read_book(input, from)?;
    (ctx.progress)(0.3);
    match to {
        Format::Xlsx => {
            xlsx::write(&book, output)?;
            Ok(output.to_path_buf())
        }
        Format::Html => {
            std::fs::write(output, book_html(&book, &title))?;
            Ok(output.to_path_buf())
        }
        Format::Csv => {
            let sheets: Vec<&Sheet> = book.sheets.iter().filter(|s| !s.hidden && used_range(s).is_some()).collect();
            if sheets.is_empty() {
                bail!("내용이 있는 시트가 없습니다");
            }
            // 엑셀이 한글을 알아보도록 BOM을 붙인다
            let bytes = |s: &Sheet| [&[0xEF, 0xBB, 0xBF][..], sheet_csv(s, book.date1904).as_bytes()].concat();
            if sheets.len() == 1 {
                std::fs::write(output, bytes(sheets[0]))?;
                return Ok(output.to_path_buf());
            }
            // 시트가 여럿이면 폴더 하나에 시트마다 CSV 하나
            let dir = Reserved::dir_for(output, ctx.opts.overwrite);
            std::fs::create_dir_all(&dir.0)?;
            for s in sheets {
                let safe: String = s.name.chars().map(|c| if r#"\/:*?"<>|"#.contains(c) { '_' } else { c }).collect();
                std::fs::write(dir.0.join(format!("{title}-{safe}.csv")), bytes(s))?;
            }
            Ok(dir.0.clone())
        }
        _ if to == Format::Pdf || to.category() == Category::Image => {
            let doc = to_document(&book, &title)?;
            if ctx.cancel.load(std::sync::atomic::Ordering::Relaxed) {
                bail!("취소됨");
            }
            let bytes = doc.to_pdf()?;
            (ctx.progress)(0.7);
            if to == Format::Pdf {
                std::fs::write(output, bytes)?;
                Ok(output.to_path_buf())
            } else {
                pdf::to_images(bytes, output, to, ctx, 0.7)
            }
        }
        _ => bail!("{} → {} 변환은 지원하지 않습니다", from.name(), to.name()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_parse_and_layout() {
        let rows = parse_csv("이름,값\r\n\"a, b\",\"1\"\"2\"\n,3\n", ',');
        assert_eq!(rows, vec![vec!["이름", "값"], vec!["a, b", "1\"2"], vec!["", "3"]]);
        assert_eq!(sniff_delim("a;b;c\n1;2;3\n", false), ';');
        assert_eq!(csv_number("007"), None);
        assert_eq!(csv_number("-1.5"), Some(-1.5));

        let mut sh = Sheet::new("s");
        let st = Rc::new(CellStyle { border: [None, Some((0.5, [0, 0, 0])), None, None], ..Default::default() });
        sh.cells.insert((0, 0), SCell { val: Val::Str("아주 긴 제목 글자입니다".into()), ..Default::default() });
        sh.cells.insert((1, 0), SCell { val: Val::Num(1234.5), style: Rc::new(CellStyle { fmt: "#,##0.0".into(), ..Default::default() }), ..Default::default() });
        sh.cells.insert((1, 1), SCell { val: Val::Bool(true), style: st, ..Default::default() });
        sh.cells.insert((1, 2), SCell { val: Val::Str("x".into()), ..Default::default() });
        let lay = layout(&sh, false, 11.0).unwrap();
        // 긴 제목은 오른쪽 빈 칸 두 개로 넘친다
        assert_eq!(lay.rows[0].1.len(), 1);
        assert_eq!(lay.rows[0].1[0].colspan, 3);
        assert_eq!(lay.rows[1].1[0].text, "1,234.5");
        // (1,2)의 왼쪽 선은 (1,1)의 오른쪽 선에서 가져온다
        assert!(lay.rows[1].1[2].border[0].is_some());
        assert_eq!(sheet_csv(&sh, false), "아주 긴 제목 글자입니다,,\r\n\"1,234.5\",TRUE,x\r\n");
    }
}
