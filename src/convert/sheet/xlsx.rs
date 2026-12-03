//! XLSX(엑셀 2007 이후) 읽기·쓰기. DOCX처럼 zip 안의 XML이다.
//!   xl/workbook.xml            시트 목록(이름, 관계 id), 1904 날짜 사용 여부
//!   xl/sharedStrings.xml       글자 칸의 글자들 (칸에는 번호만 적힌다)
//!   xl/styles.xml              표시 형식·글꼴·채우기·테두리 표, 그리고 그 조합(cellXfs). 칸의 s="3"은 cellXfs 3번
//!   xl/theme/theme1.xml        테마 색 (색이 "테마 4번을 40% 밝게"처럼 적히기도 한다)
//!   xl/worksheets/sheet1.xml   열 너비, 행(높이), 칸(<c r="B3" s="2" t="s"><v>0</v></c>), 합친 칸

use std::collections::HashMap;
use std::io::Write;
use std::path::Path;
use std::rc::Rc;

use anyhow::{Context, Result};
use roxmltree::Node;

use super::{Book, Border, CellStyle, PALETTE, SCell, Sheet, Val, base_width_to_pt, digit_px, line_width, numfmt, pt_to_width, width_to_pt};
use crate::convert::typeset::xml::{NodeExt, Package, hex_color};
use crate::convert::typeset::{Align, Style, VAlign};

/// "B3" → (행 2, 열 1)
pub fn parse_ref(r: &str) -> Option<(u32, u32)> {
    let r = r.trim().trim_start_matches('$');
    let split = r.find(|c: char| c.is_ascii_digit())?;
    let (letters, digits) = r.split_at(split);
    let mut col = 0u32;
    for ch in letters.trim_end_matches('$').chars() {
        if !ch.is_ascii_alphabetic() {
            return None;
        }
        col = col * 26 + (ch.to_ascii_uppercase() as u32 - 'A' as u32 + 1);
    }
    let row: u32 = digits.parse().ok()?;
    Some((row.checked_sub(1)?, col.checked_sub(1)?))
}

pub fn col_name(mut c: u32) -> String {
    let mut s = Vec::new();
    loop {
        s.push((b'A' + (c % 26) as u8) as char);
        if c < 26 {
            break;
        }
        c = c / 26 - 1;
    }
    s.iter().rev().collect()
}

// ───────────── 읽기 ─────────────

struct Styles {
    xfs: Vec<Rc<CellStyle>>,
    default_font: Style,
}

/// 테마 색 목록 (엑셀 순서: 밝은1, 어두운1, 밝은2, 어두운2, 강조1~6, 하이퍼링크, 열어 본 하이퍼링크)
fn theme_colors(pkg: &Package) -> Vec<[u8; 3]> {
    let Some(xml) = pkg.text("xl/theme/theme1.xml") else { return Vec::new() };
    let Ok(doc) = roxmltree::Document::parse(&xml) else { return Vec::new() };
    let Some(scheme) = doc.descendants().find(|n| n.has_tag_name_local("clrScheme")) else { return Vec::new() };
    let get = |name: &str| -> [u8; 3] {
        scheme
            .child(name)
            .and_then(|n| n.children().find(|c| c.is_element()))
            .and_then(|c| c.attr("lastClr").or(c.attr("val")))
            .and_then(hex_color)
            .unwrap_or([0, 0, 0])
    };
    ["lt1", "dk1", "lt2", "dk2", "accent1", "accent2", "accent3", "accent4", "accent5", "accent6", "hlink", "folHlink"].iter().map(|n| get(n)).collect()
}

/// 밝게(+)/어둡게(-) 하기: HSL의 밝기만 바꾼다
fn tint(c: [u8; 3], t: f32) -> [u8; 3] {
    if t == 0.0 {
        return c;
    }
    let (h, s, l) = crate::convert::typeset::pptx::rgb_to_hsl(c);
    let l = if t < 0.0 { l * (1.0 + t) } else { l * (1.0 - t) + t };
    crate::convert::typeset::pptx::hsl_to_rgb(h, s, l.clamp(0.0, 1.0))
}

/// <color rgb="FFFF0000"/>, <color theme="4" tint="0.4"/>, <color indexed="10"/>
fn color(n: Node, theme: &[[u8; 3]]) -> Option<[u8; 3]> {
    if n.attr("auto") == Some("1") {
        return None;
    }
    let base = if let Some(rgb) = n.attr("rgb") {
        let h = rgb.trim();
        hex_color(&h[h.len().saturating_sub(6)..])?
    } else if let Some(t) = n.attr("theme") {
        *theme.get(t.parse::<usize>().ok()?)?
    } else if let Some(i) = n.attr("indexed") {
        match i.parse::<usize>().ok()? {
            i @ 0..64 => PALETTE[i],
            _ => return None, // 64 = 글자 기본색, 65 = 바탕 기본색
        }
    } else {
        return None;
    };
    Some(tint(base, n.attr_f("tint").unwrap_or(0.0)))
}

fn read_font(n: Node, theme: &[[u8; 3]]) -> Style {
    let mut s = Style::default();
    for c in n.children().filter(|c| c.is_element()) {
        match c.local() {
            "b" => s.bold = c.on(),
            "i" => s.italic = c.on(),
            "u" => s.underline = c.attr("val") != Some("none"),
            "strike" => s.strike = c.on(),
            "sz" => s.size = c.attr_f("val"),
            "color" => s.color = color(c, theme).filter(|c| *c != [0, 0, 0]),
            "name" | "rFont" => s.font = c.attr("val").map(String::from),
            "vertAlign" => match c.attr("val") {
                Some("superscript") => s.sup = true,
                Some("subscript") => s.sub = true,
                _ => {}
            },
            _ => {}
        }
    }
    s
}

fn read_styles(pkg: &Package, theme: &[[u8; 3]]) -> Styles {
    let mut st = Styles { xfs: Vec::new(), default_font: Style { font: Some("Calibri".into()), size: Some(11.0), ..Default::default() } };
    let Some(xml) = pkg.text("xl/styles.xml") else { return st };
    let Ok(doc) = roxmltree::Document::parse(&xml) else { return st };
    let root = doc.root_element();
    let mut fmts: HashMap<u32, String> = HashMap::new();
    if let Some(nf) = root.child("numFmts") {
        for f in nf.children_named("numFmt") {
            if let (Some(id), Some(code)) = (f.attr("numFmtId").and_then(|v| v.parse().ok()), f.attr("formatCode")) {
                fmts.insert(id, code.to_string());
            }
        }
    }
    let fonts: Vec<Style> = root.child("fonts").map(|f| f.children_named("font").map(|n| read_font(n, theme)).collect()).unwrap_or_default();
    if let Some(f) = fonts.first() {
        st.default_font = Style { font: f.font.clone(), size: f.size, ..Default::default() };
    }
    let fills: Vec<Option<[u8; 3]>> = root
        .child("fills")
        .map(|f| {
            f.children_named("fill")
                .map(|n| {
                    let p = n.child("patternFill")?;
                    match p.attr("patternType") {
                        None | Some("none") => None,
                        // 무늬 채우기는 앞 색으로 어림한다 (gray125 등)
                        Some(_) => p.child("fgColor").and_then(|c| color(c, theme)).or_else(|| p.child("bgColor").and_then(|c| color(c, theme))),
                    }
                    .or_else(|| {
                        // 그라데이션은 첫 색
                        n.child("gradientFill")?.find("color").and_then(|c| color(c, theme))
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let borders: Vec<[Border; 4]> = root
        .child("borders")
        .map(|b| {
            b.children_named("border")
                .map(|n| {
                    let side = |names: &[&str]| -> Border {
                        let e = names.iter().find_map(|nm| n.child(nm))?;
                        let w = line_width(e.attr("style").unwrap_or(""))?;
                        Some((w, e.child("color").and_then(|c| color(c, theme)).unwrap_or([0, 0, 0])))
                    };
                    [side(&["left", "start"]), side(&["right", "end"]), side(&["top"]), side(&["bottom"])]
                })
                .collect()
        })
        .unwrap_or_default();
    if let Some(xfs) = root.child("cellXfs") {
        for x in xfs.children_named("xf") {
            let num = |k: &str| x.attr(k).and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
            let fmt_id = num("numFmtId") as u32;
            let fmt = fmts.get(&fmt_id).cloned().or_else(|| numfmt::builtin(fmt_id).map(String::from)).unwrap_or_default();
            let mut cs = CellStyle {
                font: fonts.get(num("fontId")).cloned().unwrap_or_default(),
                fill: fills.get(num("fillId")).copied().flatten(),
                border: borders.get(num("borderId")).copied().unwrap_or_default(),
                fmt: if fmt == "General" { String::new() } else { fmt },
                ..Default::default()
            };
            if let Some(a) = x.child("alignment") {
                cs.align = match a.attr("horizontal") {
                    Some("left") => Some(Align::Left),
                    Some("center" | "centerContinuous") => Some(Align::Center),
                    Some("right") => Some(Align::Right),
                    Some("justify" | "distributed") => Some(Align::Justify),
                    _ => None,
                };
                cs.valign = match a.attr("vertical") {
                    Some("top") => Some(VAlign::Top),
                    Some("center" | "justify" | "distributed") => Some(VAlign::Middle),
                    _ => None,
                };
                cs.wrap = a.attr("wrapText") == Some("1") || a.attr("wrapText") == Some("true");
            }
            st.xfs.push(Rc::new(cs));
        }
    }
    st
}

/// 공유 글자: 칸 모양이 섞인 글이면 조각들도
fn read_shared(pkg: &Package, theme: &[[u8; 3]]) -> Vec<(String, Option<Vec<(String, Style)>>)> {
    let Some(xml) = pkg.text("xl/sharedStrings.xml") else { return Vec::new() };
    let Ok(doc) = roxmltree::Document::parse(&xml) else { return Vec::new() };
    doc.root_element().children_named("si").map(|si| rich_text(si, theme)).collect()
}

/// <si>나 <is>: <t>글</t> 또는 <r><rPr>…</rPr><t>글</t></r>… (발음 표시 <rPh>는 뺀다)
fn rich_text(n: Node, theme: &[[u8; 3]]) -> (String, Option<Vec<(String, Style)>>) {
    let runs: Vec<(String, Style)> = n
        .children_named("r")
        .map(|r| {
            let t: String = r.children_named("t").filter_map(|t| t.text()).collect();
            (t, r.child("rPr").map(|p| read_font(p, theme)).unwrap_or_default())
        })
        .collect();
    let plain: String = if runs.is_empty() {
        n.children_named("t").filter_map(|t| t.text()).collect()
    } else {
        runs.iter().map(|(t, _)| t.as_str()).collect()
    };
    // 모양이 다른 조각이 있을 때만 조각으로 둔다
    let rich = runs.len() > 1 && runs.iter().any(|(_, s)| *s != Style::default());
    (plain, rich.then_some(runs))
}

pub fn read(input: &Path) -> Result<Book> {
    let pkg = Package::open(input)?;
    let wb_xml = pkg.text("xl/workbook.xml").context("엑셀 파일이 아닙니다 (xl/workbook.xml이 없음)")?;
    let wb = roxmltree::Document::parse(&wb_xml)?;
    let rels = pkg.rels("xl/workbook.xml");
    let theme = theme_colors(&pkg);
    let styles = read_styles(&pkg, &theme);
    let shared = read_shared(&pkg, &theme);
    let date1904 = wb.descendants().find(|n| n.has_tag_name_local("workbookPr")).is_some_and(|n| matches!(n.attr("date1904"), Some("1" | "true")));
    let mut book = Book { date1904, font: styles.default_font.clone(), ..Default::default() };
    for s in wb.descendants().filter(|n| n.has_tag_name_local("sheet")) {
        let name = s.attr("name").unwrap_or("Sheet");
        let Some(rid) = s.attributes().find(|a| a.name() == "id").map(|a| a.value()) else { continue };
        let Some((path, _)) = rels.get(rid) else { continue };
        let Some(xml) = pkg.text(path) else { continue };
        // 차트 시트 등은 worksheet가 아니다
        let Ok(doc) = roxmltree::Document::parse_with_options(&xml, roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() }) else { continue };
        if doc.root_element().local() != "worksheet" {
            continue;
        }
        let mut sh = read_sheet(doc.root_element(), name, &styles, &shared, &theme);
        sh.hidden = matches!(s.attr("state"), Some("hidden" | "veryHidden"));
        book.sheets.push(sh);
    }
    Ok(book)
}

fn read_sheet(root: Node, name: &str, st: &Styles, shared: &[(String, Option<Vec<(String, Style)>>)], theme: &[[u8; 3]]) -> Sheet {
    let mut sh = Sheet::new(name);
    let base = st.default_font.size.unwrap_or(11.0);
    let mdw = digit_px(&st.default_font);
    sh.default_col_w = base_width_to_pt(8.0, mdw);
    // 기본 행 높이는 글자 크기를 따른다 (맑은 고딕 11pt = 16.5pt, Calibri 11pt = 15pt)
    sh.default_row_h = (base * 1.5).max(12.0);
    if let Some(f) = root.child("sheetFormatPr") {
        if let Some(h) = f.attr_f("defaultRowHeight") {
            sh.default_row_h = h;
        }
        if let Some(w) = f.attr_f("defaultColWidth") {
            sh.default_col_w = width_to_pt(w, mdw);
        } else if let Some(b) = f.attr_f("baseColWidth") {
            sh.default_col_w = base_width_to_pt(b, mdw);
        }
    }
    if let Some(cols) = root.child("cols") {
        for c in cols.children_named("col") {
            let (Some(min), Some(max)) = (c.attr("min").and_then(|v| v.parse::<u32>().ok()), c.attr("max").and_then(|v| v.parse::<u32>().ok())) else { continue };
            let hidden = matches!(c.attr("hidden"), Some("1" | "true"));
            let w = c.attr_f("width").map(|w| width_to_pt(w, mdw));
            for k in min.saturating_sub(1)..max.min(16384) {
                if hidden || w == Some(0.0) {
                    sh.hidden_cols.insert(k);
                } else if let Some(w) = w {
                    sh.col_w.insert(k, w);
                }
            }
        }
    }
    let _ = theme;
    if let Some(data) = root.child("sheetData") {
        let mut next_row = 0u32;
        for row in data.children_named("row") {
            let r = row.attr("r").and_then(|v| v.parse::<u32>().ok()).map_or(next_row, |v| v.saturating_sub(1));
            next_row = r + 1;
            if matches!(row.attr("hidden"), Some("1" | "true")) {
                sh.hidden_rows.insert(r);
            }
            if let Some(h) = row.attr_f("ht") {
                sh.row_h.insert(r, h);
            }
            let row_style = row.attr("s").filter(|_| row.attr("customFormat") == Some("1")).and_then(|v| v.parse::<usize>().ok());
            let mut next_col = 0u32;
            for c in row.children_named("c") {
                let (rr, cc) = c.attr("r").and_then(parse_ref).unwrap_or((r, next_col));
                next_col = cc + 1;
                let style = c
                    .attr("s")
                    .and_then(|v| v.parse::<usize>().ok())
                    .or(row_style)
                    .and_then(|i| st.xfs.get(i).cloned())
                    .unwrap_or_default();
                let v = c.child("v").and_then(|v| v.text()).unwrap_or("");
                let mut cell = SCell { style, ..Default::default() };
                match c.attr("t") {
                    Some("s") => {
                        if let Some((t, runs)) = v.trim().parse::<usize>().ok().and_then(|i| shared.get(i)) {
                            cell.val = Val::Str(t.clone());
                            cell.runs = runs.clone();
                        }
                    }
                    Some("inlineStr") => {
                        if let Some(is) = c.child("is") {
                            let (t, runs) = rich_text(is, theme);
                            cell.val = Val::Str(t);
                            cell.runs = runs;
                        }
                    }
                    Some("str") => cell.val = Val::Str(v.to_string()),
                    Some("b") => cell.val = Val::Bool(v.trim() == "1"),
                    Some("e") => cell.val = Val::Err(v.to_string()),
                    Some("d") => cell.val = iso_to_serial(v).map_or(Val::Str(v.to_string()), Val::Num),
                    _ => {
                        if let Ok(n) = v.trim().parse::<f64>() {
                            cell.val = Val::Num(n);
                        }
                    }
                }
                if cell.val == Val::Empty && *cell.style == CellStyle::default() {
                    continue;
                }
                sh.cells.insert((rr, cc), cell);
            }
        }
    }
    if let Some(m) = root.child("mergeCells") {
        for mc in m.children_named("mergeCell") {
            if let Some((a, b)) = mc.attr("ref").and_then(|r| r.split_once(':')) {
                if let (Some(s), Some(e)) = (parse_ref(a), parse_ref(b)) {
                    sh.merges.push([s.0.min(e.0), s.1.min(e.1), s.0.max(e.0), s.1.max(e.1)]);
                }
            }
        }
    }
    if let Some(ps) = root.child("pageSetup") {
        sh.landscape = match ps.attr("orientation") {
            Some("landscape") => Some(true),
            Some("portrait") => Some(false),
            _ => None,
        };
    }
    if let Some(po) = root.child("printOptions") {
        sh.gridlines = matches!(po.attr("gridLines"), Some("1" | "true"));
    }
    sh
}

/// "2025-12-03T10:00:00" → 날짜 일련번호
fn iso_to_serial(s: &str) -> Option<f64> {
    let (date, time) = s.split_once('T').unwrap_or((s, ""));
    let mut p = date.split('-').map(|x| x.parse::<i64>().ok());
    let (y, m, d) = (p.next()??, p.next()??, p.next()??);
    let days = days_from_civil(y, m, d) + 25569;
    let mut frac = 0.0;
    if !time.is_empty() {
        let mut t = time.trim_end_matches('Z').split(':').map(|x| x.parse::<f64>().unwrap_or(0.0));
        frac = (t.next().unwrap_or(0.0) * 3600.0 + t.next().unwrap_or(0.0) * 60.0 + t.next().unwrap_or(0.0)) / 86400.0;
    }
    Some(days as f64 + frac)
}

/// 1970-01-01부터의 날 수 (Howard Hinnant의 공식)
pub fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

// ───────────── 쓰기 ─────────────

fn x(s: &str) -> String {
    s.chars()
        .filter(|c| !matches!(*c as u32, 0..=8 | 11 | 12 | 14..=31))
        .collect::<String>()
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

fn argb(c: [u8; 3]) -> String {
    format!("FF{:02X}{:02X}{:02X}", c[0], c[1], c[2])
}

fn font_xml(s: &Style, base: &Style) -> String {
    let mut f = String::from("<font>");
    if s.bold {
        f.push_str("<b/>");
    }
    if s.italic {
        f.push_str("<i/>");
    }
    if s.strike {
        f.push_str("<strike/>");
    }
    if s.underline {
        f.push_str("<u/>");
    }
    if s.sup {
        f.push_str("<vertAlign val=\"superscript\"/>");
    } else if s.sub {
        f.push_str("<vertAlign val=\"subscript\"/>");
    }
    f.push_str(&format!("<sz val=\"{}\"/>", s.size.or(base.size).unwrap_or(11.0)));
    if let Some(c) = s.color {
        f.push_str(&format!("<color rgb=\"{}\"/>", argb(c)));
    }
    f.push_str(&format!("<name val=\"{}\"/>", x(s.font.as_deref().or(base.font.as_deref()).unwrap_or("Malgun Gothic"))));
    f.push_str("</font>");
    f
}

/// 같은 것은 한 번만 넣고 번호를 돌려주는 목록
struct Table {
    items: Vec<String>,
    index: HashMap<String, usize>,
}

impl Table {
    fn new(first: &[&str]) -> Table {
        let items: Vec<String> = first.iter().map(|s| s.to_string()).collect();
        let index = items.iter().enumerate().map(|(i, s)| (s.clone(), i)).collect();
        Table { items, index }
    }
    fn id(&mut self, s: String) -> usize {
        if let Some(&i) = self.index.get(&s) {
            return i;
        }
        self.items.push(s.clone());
        self.index.insert(s, self.items.len() - 1);
        self.items.len() - 1
    }
}

pub fn write(book: &Book, output: &Path) -> Result<()> {
    let base = &book.font;
    let mdw = digit_px(base);
    let mut fonts = Table::new(&[]);
    fonts.id(font_xml(&Style::default(), base));
    let mut fills = Table::new(&["<fill><patternFill patternType=\"none\"/></fill>", "<fill><patternFill patternType=\"gray125\"/></fill>"]);
    let mut borders = Table::new(&["<border><left/><right/><top/><bottom/><diagonal/></border>"]);
    let mut fmts: Vec<String> = Vec::new();
    let mut xfs = Table::new(&["<xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\" xfId=\"0\"/>"]);
    let mut style_ids: HashMap<*const CellStyle, usize> = HashMap::new();

    let mut xf_of = |cs: &Rc<CellStyle>| -> usize {
        if let Some(&i) = style_ids.get(&Rc::as_ptr(cs)) {
            return i;
        }
        let font = fonts.id(font_xml(&cs.font, base));
        let fill = match cs.fill {
            Some(c) => fills.id(format!("<fill><patternFill patternType=\"solid\"><fgColor rgb=\"{}\"/><bgColor indexed=\"64\"/></patternFill></fill>", argb(c))),
            None => 0,
        };
        let side = |name: &str, b: Border| match b {
            Some((w, c)) => {
                let st = if w <= 0.3 { "hair" } else if w <= 0.75 { "thin" } else if w <= 1.2 { "medium" } else { "thick" };
                format!("<{name} style=\"{st}\"><color rgb=\"{}\"/></{name}>", argb(c))
            }
            None => format!("<{name}/>"),
        };
        let border = if cs.border.iter().all(Option::is_none) {
            0
        } else {
            borders.id(format!(
                "<border>{}{}{}{}<diagonal/></border>",
                side("left", cs.border[0]),
                side("right", cs.border[1]),
                side("top", cs.border[2]),
                side("bottom", cs.border[3])
            ))
        };
        let fmt_id = if cs.fmt.is_empty() || cs.fmt == "General" {
            0
        } else if let Some(id) = (0..=49).find(|&i| numfmt::builtin(i) == Some(cs.fmt.as_str())) {
            id
        } else {
            let pos = fmts.iter().position(|f| *f == cs.fmt).unwrap_or_else(|| {
                fmts.push(cs.fmt.clone());
                fmts.len() - 1
            });
            164 + pos as u32
        };
        let mut xf = format!("<xf numFmtId=\"{fmt_id}\" fontId=\"{font}\" fillId=\"{fill}\" borderId=\"{border}\" xfId=\"0\"");
        if fmt_id != 0 {
            xf.push_str(" applyNumberFormat=\"1\"");
        }
        let h = match cs.align {
            Some(Align::Left) => Some("left"),
            Some(Align::Center) => Some("center"),
            Some(Align::Right) => Some("right"),
            Some(Align::Justify) => Some("justify"),
            None => None,
        };
        let v = match cs.valign {
            Some(VAlign::Top) => Some("top"),
            Some(VAlign::Middle) => Some("center"),
            _ => None,
        };
        if h.is_some() || v.is_some() || cs.wrap {
            xf.push_str(" applyAlignment=\"1\"><alignment");
            if let Some(h) = h {
                xf.push_str(&format!(" horizontal=\"{h}\""));
            }
            if let Some(v) = v {
                xf.push_str(&format!(" vertical=\"{v}\""));
            }
            if cs.wrap {
                xf.push_str(" wrapText=\"1\"");
            }
            xf.push_str("/></xf>");
        } else {
            xf.push_str("/>");
        }
        let id = xfs.id(xf);
        style_ids.insert(Rc::as_ptr(cs), id);
        id
    };

    let mut sheet_xml = Vec::new();
    for sh in &book.sheets {
        let mut s = String::from(
            "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<worksheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\">",
        );
        s.push_str(&format!("<sheetFormatPr defaultColWidth=\"{}\" defaultRowHeight=\"{}\"/>", pt_to_width(sh.default_col_w, mdw), sh.default_row_h));
        let max_col = sh.cells.keys().map(|k| k.1).max().unwrap_or(0).max(sh.col_w.keys().copied().max().unwrap_or(0));
        let mut cols = String::new();
        for c in 0..=max_col {
            let hidden = sh.hidden_cols.contains(&c);
            if let Some(w) = sh.col_w.get(&c).filter(|_| !hidden) {
                cols.push_str(&format!("<col min=\"{0}\" max=\"{0}\" width=\"{1}\" customWidth=\"1\"/>", c + 1, pt_to_width(*w, mdw)));
            } else if hidden {
                cols.push_str(&format!("<col min=\"{0}\" max=\"{0}\" width=\"0\" hidden=\"1\" customWidth=\"1\"/>", c + 1));
            }
        }
        if !cols.is_empty() {
            s.push_str(&format!("<cols>{cols}</cols>"));
        }
        s.push_str("<sheetData>");
        let mut rows: Vec<u32> = sh.cells.keys().map(|k| k.0).chain(sh.row_h.keys().copied()).chain(sh.hidden_rows.iter().copied()).collect();
        rows.sort_unstable();
        rows.dedup();
        for r in rows {
            s.push_str(&format!("<row r=\"{}\"", r + 1));
            if let Some(h) = sh.row_h.get(&r) {
                s.push_str(&format!(" ht=\"{h}\" customHeight=\"1\""));
            }
            if sh.hidden_rows.contains(&r) {
                s.push_str(" hidden=\"1\"");
            }
            s.push('>');
            for ((_, c), cell) in sh.cells.range((r, 0)..=(r, u32::MAX)) {
                let reff = format!("{}{}", col_name(*c), r + 1);
                let st = xf_of(&cell.style);
                let sattr = if st == 0 { String::new() } else { format!(" s=\"{st}\"") };
                match &cell.val {
                    Val::Empty => s.push_str(&format!("<c r=\"{reff}\"{sattr}/>")),
                    Val::Num(n) => s.push_str(&format!("<c r=\"{reff}\"{sattr}><v>{n}</v></c>")),
                    Val::Bool(b) => s.push_str(&format!("<c r=\"{reff}\"{sattr} t=\"b\"><v>{}</v></c>", *b as u8)),
                    Val::Err(e) => s.push_str(&format!("<c r=\"{reff}\"{sattr} t=\"e\"><v>{}</v></c>", x(e))),
                    Val::Str(t) => {
                        s.push_str(&format!("<c r=\"{reff}\"{sattr} t=\"inlineStr\"><is>"));
                        match &cell.runs {
                            Some(runs) => {
                                for (t, rs) in runs {
                                    let f = font_xml(rs, base).replace("<font>", "<rPr>").replace("</font>", "</rPr>").replace("<name ", "<rFont ");
                                    s.push_str(&format!("<r>{f}<t xml:space=\"preserve\">{}</t></r>", x(t)));
                                }
                            }
                            None => s.push_str(&format!("<t xml:space=\"preserve\">{}</t>", x(t))),
                        }
                        s.push_str("</is></c>");
                    }
                }
            }
            s.push_str("</row>");
        }
        s.push_str("</sheetData>");
        if !sh.merges.is_empty() {
            s.push_str(&format!("<mergeCells count=\"{}\">", sh.merges.len()));
            for m in &sh.merges {
                s.push_str(&format!("<mergeCell ref=\"{}{}:{}{}\"/>", col_name(m[1]), m[0] + 1, col_name(m[3]), m[2] + 1));
            }
            s.push_str("</mergeCells>");
        }
        if sh.gridlines {
            s.push_str("<printOptions gridLines=\"1\"/>");
        }
        s.push_str("<pageMargins left=\"0.7\" right=\"0.7\" top=\"0.75\" bottom=\"0.75\" header=\"0.3\" footer=\"0.3\"/>");
        if let Some(l) = sh.landscape {
            s.push_str(&format!("<pageSetup paperSize=\"9\" orientation=\"{}\"/>", if l { "landscape" } else { "portrait" }));
        }
        s.push_str("</worksheet>");
        sheet_xml.push(s);
    }

    let mut styles = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<styleSheet xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\">");
    if !fmts.is_empty() {
        styles.push_str(&format!("<numFmts count=\"{}\">", fmts.len()));
        for (i, f) in fmts.iter().enumerate() {
            styles.push_str(&format!("<numFmt numFmtId=\"{}\" formatCode=\"{}\"/>", 164 + i, x(f)));
        }
        styles.push_str("</numFmts>");
    }
    for (tag, t) in [("fonts", &fonts), ("fills", &fills), ("borders", &borders)] {
        styles.push_str(&format!("<{tag} count=\"{}\">{}</{tag}>", t.items.len(), t.items.concat()));
    }
    styles.push_str("<cellStyleXfs count=\"1\"><xf numFmtId=\"0\" fontId=\"0\" fillId=\"0\" borderId=\"0\"/></cellStyleXfs>");
    styles.push_str(&format!("<cellXfs count=\"{}\">{}</cellXfs>", xfs.items.len(), xfs.items.concat()));
    styles.push_str("<cellStyles count=\"1\"><cellStyle name=\"Normal\" xfId=\"0\" builtinId=\"0\"/></cellStyles></styleSheet>");

    // 시트 이름: 31자, 금지 글자 빼고, 겹치지 않게
    let mut names: Vec<String> = Vec::new();
    for sh in &book.sheets {
        let mut n: String = sh.name.chars().filter(|c| !r"\/?*[]:".contains(*c)).take(31).collect();
        if n.trim().is_empty() {
            n = format!("Sheet{}", names.len() + 1);
        }
        let mut k = 2;
        let orig = n.clone();
        while names.iter().any(|m| m.eq_ignore_ascii_case(&n)) {
            n = format!("{}({k})", orig.chars().take(27).collect::<String>());
            k += 1;
        }
        names.push(n);
    }
    let mut wb = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<workbook xmlns=\"http://schemas.openxmlformats.org/spreadsheetml/2006/main\" xmlns:r=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships\">");
    if book.date1904 {
        wb.push_str("<workbookPr date1904=\"1\"/>");
    }
    wb.push_str("<sheets>");
    for (i, (sh, n)) in book.sheets.iter().zip(&names).enumerate() {
        let state = if sh.hidden { " state=\"hidden\"" } else { "" };
        wb.push_str(&format!("<sheet name=\"{}\" sheetId=\"{}\"{state} r:id=\"rId{}\"/>", x(n), i + 1, i + 1));
    }
    wb.push_str("</sheets></workbook>");
    let mut wb_rels = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\">");
    for i in 0..book.sheets.len() {
        wb_rels.push_str(&format!("<Relationship Id=\"rId{0}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/worksheet\" Target=\"worksheets/sheet{0}.xml\"/>", i + 1));
    }
    wb_rels.push_str(&format!("<Relationship Id=\"rId{}\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/styles\" Target=\"styles.xml\"/></Relationships>", book.sheets.len() + 1));
    let mut ct = String::from("<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"rels\" ContentType=\"application/vnd.openxmlformats-package.relationships+xml\"/><Default Extension=\"xml\" ContentType=\"application/xml\"/><Override PartName=\"/xl/workbook.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.sheet.main+xml\"/><Override PartName=\"/xl/styles.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.styles+xml\"/>");
    for i in 0..book.sheets.len() {
        ct.push_str(&format!("<Override PartName=\"/xl/worksheets/sheet{}.xml\" ContentType=\"application/vnd.openxmlformats-officedocument.spreadsheetml.worksheet+xml\"/>", i + 1));
    }
    ct.push_str("</Types>");
    let root_rels = "<?xml version=\"1.0\" encoding=\"UTF-8\" standalone=\"yes\"?>\n<Relationships xmlns=\"http://schemas.openxmlformats.org/package/2006/relationships\"><Relationship Id=\"rId1\" Type=\"http://schemas.openxmlformats.org/officeDocument/2006/relationships/officeDocument\" Target=\"xl/workbook.xml\"/></Relationships>";

    let mut z = zip::ZipWriter::new(std::io::BufWriter::new(std::fs::File::create(output)?));
    let opt = zip::write::SimpleFileOptions::default().compression_method(zip::CompressionMethod::Deflated);
    let mut put = |name: &str, data: &str| -> Result<()> {
        z.start_file(name, opt)?;
        z.write_all(data.as_bytes())?;
        Ok(())
    };
    put("[Content_Types].xml", &ct)?;
    put("_rels/.rels", root_rels)?;
    put("xl/workbook.xml", &wb)?;
    put("xl/_rels/workbook.xml.rels", &wb_rels)?;
    put("xl/styles.xml", &styles)?;
    for (i, s) in sheet_xml.iter().enumerate() {
        put(&format!("xl/worksheets/sheet{}.xml", i + 1), s)?;
    }
    z.finish()?.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refs() {
        assert_eq!(parse_ref("A1"), Some((0, 0)));
        assert_eq!(parse_ref("AB12"), Some((11, 27)));
        assert_eq!(parse_ref("$C$3"), Some((2, 2)));
        assert_eq!(col_name(0), "A");
        assert_eq!(col_name(27), "AB");
        assert_eq!(col_name(702), "AAA");
        assert_eq!(iso_to_serial("2025-12-03T12:00:00"), Some(45994.5));
    }

    #[test]
    fn write_then_read() {
        let mut sh = Sheet::new("자료");
        let bold = Rc::new(CellStyle {
            font: Style { bold: true, color: Some([255, 0, 0]), ..Default::default() },
            fill: Some([255, 255, 0]),
            border: [Some((0.5, [0, 0, 0])); 4],
            align: Some(Align::Center),
            ..Default::default()
        });
        let date = Rc::new(CellStyle { fmt: "yyyy-mm-dd".into(), ..Default::default() });
        sh.cells.insert((0, 0), SCell { val: Val::Str("제목 & <표>".into()), style: bold, ..Default::default() });
        sh.cells.insert((1, 1), SCell { val: Val::Num(45994.0), style: date, ..Default::default() });
        sh.cells.insert((2, 0), SCell { val: Val::Bool(true), ..Default::default() });
        sh.col_w.insert(0, 120.0);
        sh.row_h.insert(0, 30.0);
        sh.merges.push([0, 0, 0, 2]);
        let book = Book { sheets: vec![sh], date1904: false, font: Style { font: Some("Malgun Gothic".into()), size: Some(11.0), ..Default::default() } };
        let p = std::env::temp_dir().join(format!("fconv-xlsx-{}.xlsx", std::process::id()));
        write(&book, &p).unwrap();
        let back = read(&p).unwrap();
        let _ = std::fs::remove_file(&p);
        let s = &back.sheets[0];
        assert_eq!(s.name, "자료");
        let a1 = &s.cells[&(0, 0)];
        assert_eq!(a1.val, Val::Str("제목 & <표>".into()));
        assert!(a1.style.font.bold && a1.style.fill == Some([255, 255, 0]) && a1.style.align == Some(Align::Center));
        assert_eq!(a1.style.border[3], Some((0.5, [0, 0, 0])));
        assert_eq!(super::super::display(&s.cells[&(1, 1)], false).0, "2025-12-03");
        assert_eq!(s.cells[&(2, 0)].val, Val::Bool(true));
        assert_eq!(s.merges, vec![[0, 0, 0, 2]]);
        assert!((s.col_w[&0] - 120.0).abs() < 1.0, "{}", s.col_w[&0]);
        assert_eq!(s.row_h[&0], 30.0);
    }
}
