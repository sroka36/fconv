//! ODS(LibreOffice·한컴오피스 한셀 등의 OpenDocument 표 계산) 읽기. ODT처럼 zip 안의 XML이다.
//!   content.xml  <table:table name> → <table:table-column> 열 / <table:table-row> 행 → <table:table-cell> 칸
//!   칸에는 값(office:value)과 함께 '보이는 글자'(<text:p>)가 이미 들어 있어서 표시 형식을 따로 계산하지 않아도 된다.
//!   같은 칸·행이 이어지면 number-columns-repeated / number-rows-repeated 로 줄여 적는다
//!   (빈 행 100만 개가 한 줄로 적히기도 하므로 끝의 빈 반복은 펼치지 않는다).
//!   모양은 자동 스타일(<style:style style:family="table-cell">)에 있다.

use std::collections::HashMap;
use std::path::Path;
use std::rc::Rc;

use anyhow::{Context, Result};
use roxmltree::Node;

use super::{Book, Border, CellStyle, SCell, Sheet, Val};
use crate::convert::typeset::xml::{NodeExt, Package, hex_color, length_pt};
use crate::convert::typeset::{Align, Style, VAlign};

#[derive(Default)]
struct Styles {
    cell: HashMap<String, Rc<CellStyle>>,
    col_w: HashMap<String, f32>,
    row_h: HashMap<String, f32>,
    text: HashMap<String, Style>,
    /// 숫자 모양(data style) 이름 → XLSX 표시 형식 코드
    data: HashMap<String, String>,
}

/// <number:*-style> 하나 → XLSX 표시 형식 코드 (그 스타일 자체 부분만)
///   <number:number decimal-places="2" grouping="true"/> → #,##0.00
///   <number:text>%</number:text> → %,  <number:currency-symbol>₩</…> → "₩"
///   날짜·시각 조각(year·month·day·hours…) → yyyy·mm·dd·hh…
fn data_code(n: Node) -> String {
    let long = |c: Node| c.attr("style") == Some("long");
    let mut out = String::new();
    // 글자는 따옴표로 감싼 덩어리로 이어 붙인다 (끝이 '"'면 방금 닫은 덩어리를 다시 연다)
    let lit = |out: &mut String, t: &str| {
        for ch in t.chars() {
            match ch {
                '%' => out.push('%'),
                '"' => {}
                c => {
                    if out.ends_with('"') {
                        out.pop();
                    } else {
                        out.push('"');
                    }
                    out.push(c);
                    out.push('"');
                }
            }
        }
    };
    let text = |c: Node| c.descendants().filter(|d| d.is_text()).filter_map(|d| d.text()).collect::<String>();
    let mut has_number_detail = false;
    for c in n.children().filter(|c| c.is_element()) {
        match c.tag_name().name() {
            "number" => {
                let d: usize = c.attr("decimal-places").and_then(|v| v.parse().ok()).unwrap_or(0);
                has_number_detail |= c.attr("decimal-places").is_some() || c.attr("grouping") == Some("true");
                let min_int: usize = c.attr("min-integer-digits").and_then(|v| v.parse().ok()).unwrap_or(1);
                out.push_str(match (c.attr("grouping") == Some("true"), min_int) {
                    (true, 0) => "#,###",
                    (true, _) => "#,##0",
                    (false, 0) => "#",
                    (false, _) => "0",
                });
                if d > 0 {
                    out.push('.');
                    out.push_str(&"0".repeat(d.min(15)));
                }
            }
            "scientific-number" => {
                has_number_detail = true;
                let d: usize = c.attr("decimal-places").and_then(|v| v.parse().ok()).unwrap_or(2);
                out.push_str("0.");
                out.push_str(&"0".repeat(d.min(15)));
                out.push_str("E+00");
            }
            "fraction" => {
                has_number_detail = true;
                out.push_str("# ?/?");
            }
            "text" => lit(&mut out, &text(c)),
            "currency-symbol" => {
                has_number_detail = true;
                lit(&mut out, &text(c));
            }
            "text-content" => out.push('@'),
            "year" => out.push_str(if long(c) { "yyyy" } else { "yy" }),
            "month" => out.push_str(match (c.attr("textual") == Some("true"), long(c)) {
                (true, true) => "mmmm",
                (true, false) => "mmm",
                (false, true) => "mm",
                (false, false) => "m",
            }),
            "day" => out.push_str(if long(c) { "dd" } else { "d" }),
            "day-of-week" => out.push_str(if long(c) { "aaaa" } else { "aaa" }),
            "hours" => out.push_str(if n.attr("truncate-on-overflow") == Some("false") { "[h]" } else if long(c) { "hh" } else { "h" }),
            "minutes" => out.push_str(if long(c) { "mm" } else { "m" }),
            "seconds" => {
                out.push_str(if long(c) { "ss" } else { "s" });
                let d: usize = c.attr("decimal-places").and_then(|v| v.parse().ok()).unwrap_or(0);
                if d > 0 {
                    out.push('.');
                    out.push_str(&"0".repeat(d.min(3)));
                }
            }
            "am-pm" => out.push_str("AM/PM"),
            "text-properties" => {
                if c.attr("color").and_then(hex_color) == Some([255, 0, 0]) {
                    out.insert_str(0, "[Red]");
                }
            }
            _ => {}
        }
    }
    // LibreOffice의 '표준'(General)은 자릿수 지정 없는 number 하나뿐이다
    if n.tag_name().name() == "number-style" && !has_number_detail && !out.contains('"') {
        return String::new();
    }
    out
}

/// styles.xml·content.xml의 숫자 모양을 모두 모은다. 음수 등을 다른 스타일에 맡기는
/// <style:map style:condition="value()&gt;=0" style:apply-style-name="N1P0"/> 은 "양수;음수"로 합친다.
fn read_data_styles(roots: &[Node], data: &mut HashMap<String, String>) {
    let mut own: HashMap<String, (String, Vec<(String, String)>)> = HashMap::new();
    for root in roots {
        for n in root.descendants().filter(|n| n.is_element() && n.tag_name().name().ends_with("-style") && n.tag_name().namespace().is_some_and(|ns| ns.contains(":datastyle:"))) {
            let Some(name) = n.attr("name") else { continue };
            let maps = n.children().filter(|c| c.has_tag_name_local("map")).filter_map(|m| Some((m.attr("condition")?.to_string(), m.attr("apply-style-name")?.to_string()))).collect();
            own.insert(name.to_string(), (data_code(n), maps));
        }
    }
    for (name, (code, maps)) in &own {
        let get = |k: &str| own.get(k).map(|v| v.0.clone()).unwrap_or_default();
        let mut parts: Vec<String> = Vec::new();
        for (cond, target) in maps {
            let c = cond.trim_start_matches("value()").replace(' ', "");
            let t = get(target);
            // 양수(>0·>=0)·음수(<0) 조건은 XLSX의 "양수;음수;0" 자리 순서와 같다
            if c == ">=0" || c == ">0" || c == "<0" {
                parts.push(t);
            } else if !t.is_empty() {
                parts.push(format!("[{c}]{t}"));
            }
        }
        let full = if parts.is_empty() {
            code.clone()
        } else if parts.iter().all(|p| p.is_empty()) {
            String::new()
        } else {
            // 음수 부분의 '-'는 형식 코드가 직접 붙이므로 그대로 둔다
            parts.push(code.clone());
            parts.join(";")
        };
        data.insert(name.clone(), full);
    }
}

/// "0.06pt solid #000000" → 선
fn border(s: &str) -> Border {
    if s.trim() == "none" || s.trim().is_empty() {
        return None;
    }
    let mut w = 0.5;
    let mut c = [0, 0, 0];
    for part in s.split_whitespace() {
        if let Some(col) = hex_color(part).filter(|_| part.starts_with('#')) {
            c = col;
        } else if let Some(l) = length_pt(part) {
            w = l.max(0.25);
        }
    }
    Some((w, c))
}

fn text_props(n: Node, s: &mut Style) {
    if let Some(w) = n.attr("font-weight") {
        s.bold = w == "bold" || w.parse::<u32>().is_ok_and(|v| v >= 600);
    }
    if let Some(v) = n.attr("font-style") {
        s.italic = v == "italic" || v == "oblique";
    }
    if let Some(v) = n.attr("text-underline-style") {
        s.underline = v != "none";
    }
    if let Some(v) = n.attr("text-line-through-style") {
        s.strike = v != "none";
    }
    if let Some(v) = n.attr("font-size").and_then(length_pt) {
        s.size = Some(v);
    }
    if let Some(v) = n.attr("color").and_then(hex_color) {
        s.color = Some(v).filter(|c| *c != [0, 0, 0]);
    }
    if let Some(v) = n.attr("font-name").or(n.attr("font-family")) {
        s.font = Some(v.trim_matches('\'').to_string());
    }
}

fn read_styles(root: Node, st: &mut Styles, parents: &HashMap<String, CellStyle>) {
    for s in root.descendants().filter(|n| n.has_tag_name_local("style")) {
        let Some(name) = s.attr("name") else { continue };
        match s.attr("family") {
            Some("table-column") => {
                if let Some(w) = s.child("table-column-properties").and_then(|p| p.attr("column-width")).and_then(length_pt) {
                    st.col_w.insert(name.to_string(), w);
                }
            }
            Some("table-row") => {
                if let Some(h) = s.child("table-row-properties").and_then(|p| p.attr("row-height")).and_then(length_pt) {
                    st.row_h.insert(name.to_string(), h);
                }
            }
            Some("text") => {
                let mut t = Style::default();
                if let Some(p) = s.child("text-properties") {
                    text_props(p, &mut t);
                }
                st.text.insert(name.to_string(), t);
            }
            Some("table-cell") => {
                let mut cs = s.attr("parent-style-name").and_then(|p| parents.get(p)).cloned().unwrap_or_default();
                if let Some(code) = s.attr("data-style-name").and_then(|d| st.data.get(d)) {
                    cs.fmt = code.clone();
                }
                if let Some(p) = s.child("table-cell-properties") {
                    if let Some(bg) = p.attr("background-color") {
                        cs.fill = hex_color(bg);
                    }
                    if let Some(b) = p.attr("border") {
                        cs.border = [border(b); 4];
                    }
                    for (k, a) in ["border-left", "border-right", "border-top", "border-bottom"].iter().enumerate() {
                        if let Some(b) = p.attr(a) {
                            cs.border[k] = border(b);
                        }
                    }
                    if let Some(v) = p.attr("vertical-align") {
                        cs.valign = match v {
                            "top" => Some(VAlign::Top),
                            "middle" => Some(VAlign::Middle),
                            _ => None,
                        };
                    }
                    if p.attr("wrap-option") == Some("wrap") {
                        cs.wrap = true;
                    }
                }
                if let Some(p) = s.child("paragraph-properties").and_then(|p| p.attr("text-align")) {
                    cs.align = match p {
                        "center" => Some(Align::Center),
                        "end" | "right" => Some(Align::Right),
                        "start" | "left" => Some(Align::Left),
                        "justify" => Some(Align::Justify),
                        _ => None,
                    };
                }
                if let Some(p) = s.child("text-properties") {
                    text_props(p, &mut cs.font);
                }
                st.cell.insert(name.to_string(), Rc::new(cs));
            }
            _ => {}
        }
    }
}

/// <text:p> 여러 개 → 줄바꿈으로 이은 글과, 모양이 섞였으면 조각들
fn cell_text(cell: Node, st: &Styles) -> (String, Option<Vec<(String, Style)>>) {
    let mut runs: Vec<(String, Style)> = Vec::new();
    fn walk(n: Node, cur: &Style, st: &Styles, runs: &mut Vec<(String, Style)>) {
        for c in n.children() {
            if c.is_text() {
                let t = c.text().unwrap_or("");
                match runs.last_mut() {
                    Some((s, sty)) if sty == cur => s.push_str(t),
                    _ => runs.push((t.to_string(), cur.clone())),
                }
            } else if c.is_element() {
                match c.local() {
                    "s" => {
                        let n = c.attr("c").and_then(|v| v.parse().ok()).unwrap_or(1usize);
                        runs.push((" ".repeat(n), cur.clone()));
                    }
                    "tab" => runs.push(("\t".into(), cur.clone())),
                    "line-break" => runs.push(("\n".into(), cur.clone())),
                    "span" => {
                        let mut s = cur.clone();
                        if let Some(t) = c.attr("style-name").and_then(|n| st.text.get(n)) {
                            let base = Style::default();
                            if t.bold != base.bold { s.bold = t.bold }
                            if t.italic { s.italic = true }
                            if t.underline { s.underline = true }
                            if t.strike { s.strike = true }
                            if t.size.is_some() { s.size = t.size }
                            if t.color.is_some() { s.color = t.color }
                            if t.font.is_some() { s.font = t.font.clone() }
                        }
                        walk(c, &s, st, runs);
                    }
                    "annotation" => {}
                    _ => walk(c, cur, st, runs),
                }
            }
        }
    }
    for (i, p) in cell.children_named("p").enumerate() {
        if i > 0 {
            runs.push(("\n".into(), Style::default()));
        }
        walk(p, &Style::default(), st, &mut runs);
    }
    let plain: String = runs.iter().map(|(t, _)| t.as_str()).collect();
    let rich = runs.iter().any(|(_, s)| *s != Style::default());
    (plain, rich.then_some(runs))
}

pub fn read(input: &Path) -> Result<Book> {
    let pkg = Package::open(input)?;
    let content = pkg.text("content.xml").context("ODS 파일이 아닙니다 (content.xml이 없음)")?;
    let doc = roxmltree::Document::parse_with_options(&content, roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() })?;
    let mut st = Styles::default();
    // 이름 붙은 스타일(styles.xml)을 먼저, 자동 스타일(content.xml)이 그것을 이어받는다
    let mut named: HashMap<String, CellStyle> = HashMap::new();
    let mut font = Style { font: Some("Malgun Gothic".into()), size: Some(10.0), ..Default::default() };
    let styles_xml = pkg.text("styles.xml");
    let sd = styles_xml.as_deref().and_then(|sx| roxmltree::Document::parse(sx).ok());
    let mut roots = vec![doc.root_element()];
    roots.extend(sd.as_ref().map(|d| d.root_element()));
    read_data_styles(&roots, &mut st.data);
    if let Some(sd) = &sd {
        let mut tmp = Styles { data: st.data.clone(), ..Default::default() };
        read_styles(sd.root_element(), &mut tmp, &HashMap::new());
        named = tmp.cell.iter().map(|(k, v)| (k.clone(), (**v).clone())).collect();
        if let Some(d) = named.get("Default") {
            if d.font.font.is_some() {
                font.font = d.font.font.clone();
            }
            if d.font.size.is_some() {
                font.size = d.font.size;
            }
        }
    }
    read_styles(doc.root_element(), &mut st, &named);
    for (k, v) in named {
        st.cell.entry(k).or_insert_with(|| Rc::new(v));
    }
    let mut book = Book { font, ..Default::default() };
    let Some(body) = doc.descendants().find(|n| n.has_tag_name_local("spreadsheet")) else { return Ok(book) };
    for table in body.children_named("table") {
        book.sheets.push(read_table(table, &st));
    }
    Ok(book)
}

fn read_table(table: Node, st: &Styles) -> Sheet {
    let mut sh = Sheet::new(table.attr("name").unwrap_or("Sheet"));
    sh.default_row_h = 12.8;
    sh.default_col_w = 64.0;
    let rep = |n: Node, a: &str| n.attr(a).and_then(|v| v.parse::<u32>().ok()).unwrap_or(1).max(1);
    // 열: 반복이 아주 크면(끝의 빈 열) 1024개에서 멈춘다
    let mut col = 0u32;
    let mut col_default: HashMap<u32, String> = HashMap::new();
    for c in table.descendants().filter(|n| n.has_tag_name_local("table-column")) {
        let n = rep(c, "number-columns-repeated").min(1024);
        let w = c.attr("style-name").and_then(|s| st.col_w.get(s)).copied();
        let hidden = matches!(c.attr("visibility"), Some("collapse" | "filter"));
        for k in col..col + n {
            if hidden {
                sh.hidden_cols.insert(k);
            }
            if let Some(w) = w {
                sh.col_w.insert(k, w);
            }
            if let Some(ds) = c.attr("default-cell-style-name") {
                col_default.insert(k, ds.to_string());
            }
        }
        col += n;
    }
    let mut row = 0u32;
    for r in table.descendants().filter(|n| n.has_tag_name_local("table-row")) {
        let n_rows = rep(r, "number-rows-repeated");
        let cells: Vec<Node> = r.children().filter(|c| c.has_tag_name_local("table-cell") || c.has_tag_name_local("covered-table-cell")).collect();
        let has_content = cells.iter().any(|c| c.has_children() || c.attr("value-type").is_some());
        // 내용 없는 큰 반복(시트 끝까지 이어지는 빈 행)은 건너뛴다
        let n_rows = if has_content { n_rows.min(10_000) } else if n_rows > 100 { 0 } else { n_rows };
        let h = r.attr("style-name").and_then(|s| st.row_h.get(s)).copied();
        let hidden = matches!(r.attr("visibility"), Some("collapse" | "filter"));
        for rr in row..row + n_rows {
            if let Some(h) = h {
                sh.row_h.insert(rr, h);
            }
            if hidden {
                sh.hidden_rows.insert(rr);
            }
            let mut c = 0u32;
            for cell in &cells {
                let n_cols = rep(*cell, "number-columns-repeated");
                let empty = !cell.has_children() && cell.attr("value-type").is_none();
                let style_name = cell.attr("style-name").map(String::from).or_else(|| col_default.get(&c).cloned());
                let style = style_name.as_deref().and_then(|s| st.cell.get(s)).cloned().unwrap_or_default();
                if empty && (n_cols > 64 || *style == CellStyle::default()) {
                    c += n_cols;
                    continue;
                }
                let covered = cell.has_tag_name_local("covered-table-cell");
                let (text, runs) = cell_text(*cell, st);
                let val = match cell.attr("value-type") {
                    Some("float" | "percentage" | "currency") => cell.attr("value").and_then(|v| v.parse().ok()).map_or(Val::Str(text.clone()), Val::Num),
                    Some("date") => cell.attr("date-value").and_then(date_serial).map_or(Val::Str(text.clone()), Val::Num),
                    Some("time") => cell.attr("time-value").and_then(duration_days).map_or(Val::Str(text.clone()), Val::Num),
                    Some("boolean") => Val::Bool(cell.attr("boolean-value") == Some("true")),
                    _ if text.is_empty() => Val::Empty,
                    _ => Val::Str(text.clone()),
                };
                // XLSX로 저장할 때 숫자 모양을 어림해 둔다
                let fmt = match cell.attr("value-type") {
                    Some("percentage") => "0.00%",
                    Some("currency") => "#,##0",
                    Some("date") => "yyyy-mm-dd",
                    Some("time") => "hh:mm:ss",
                    _ => "",
                };
                let style = if !fmt.is_empty() && style.fmt.is_empty() { Rc::new(CellStyle { fmt: fmt.into(), ..(*style).clone() }) } else { style };
                if !covered {
                    let cs = rep(*cell, "number-columns-spanned");
                    let rs = rep(*cell, "number-rows-spanned");
                    if cs > 1 || rs > 1 {
                        sh.merges.push([rr, c, rr + rs - 1, c + cs - 1]);
                    }
                }
                for k in c..c + n_cols.min(1024) {
                    if covered {
                        continue;
                    }
                    let shown = (matches!(val, Val::Num(_)) && !text.is_empty()).then(|| text.clone());
                    sh.cells.insert((rr, k), SCell { val: val.clone(), style: style.clone(), shown, runs: runs.clone() });
                }
                c += n_cols;
            }
        }
        row += n_rows;
    }
    sh
}

/// "2025-12-03" 또는 "2025-12-03T12:00:00" → 날짜 일련번호
fn date_serial(s: &str) -> Option<f64> {
    let (d, t) = s.split_once('T').unwrap_or((s, ""));
    let mut p = d.split('-').map(|x| x.parse::<i64>().ok());
    let days = super::xlsx::days_from_civil(p.next()??, p.next()??, p.next()??) + 25569;
    let frac = if t.is_empty() { 0.0 } else { duration_days(&format!("PT{}H{}M{}S", &t[..2.min(t.len())], t.get(3..5).unwrap_or("0"), t.get(6..).unwrap_or("0")))? };
    Some(days as f64 + frac)
}

/// "PT12H30M00S" → 하루 중 비율
fn duration_days(s: &str) -> Option<f64> {
    let t = s.strip_prefix("PT").or_else(|| s.strip_prefix("-PT"))?;
    let mut total = 0.0;
    let mut num = String::new();
    for ch in t.chars() {
        match ch {
            'H' => total += num.parse::<f64>().ok()? * 3600.0,
            'M' => total += num.parse::<f64>().ok()? * 60.0,
            'S' => total += num.parse::<f64>().ok()?,
            _ => {
                num.push(ch);
                continue;
            }
        }
        num.clear();
    }
    Some(total / 86400.0)
}

#[cfg(test)]
mod tests {
    #[test]
    fn times() {
        assert_eq!(super::duration_days("PT12H00M00S"), Some(0.5));
        assert_eq!(super::date_serial("2025-12-03"), Some(45994.0));
        assert_eq!(super::date_serial("2025-12-03T06:00:00"), Some(45994.25));
    }

    #[test]
    fn data_styles() {
        let x = r##"<r xmlns:number="urn:oasis:names:tc:opendocument:xmlns:datastyle:1.0" xmlns:style="urn:oasis:names:tc:opendocument:xmlns:style:1.0">
<number:number-style style:name="N0"><number:number number:min-integer-digits="1"/></number:number-style>
<number:percentage-style style:name="P0"><number:number number:decimal-places="1" number:min-integer-digits="1"/><number:text>%</number:text></number:percentage-style>
<number:percentage-style style:name="P1"><style:text-properties fo:color="#ff0000" xmlns:fo="urn:oasis:names:tc:opendocument:xmlns:xsl-fo-compatible:1.0"/><number:text>-</number:text><number:number number:decimal-places="1" number:min-integer-digits="1"/><number:text>%</number:text><style:map style:condition="value()&gt;=0" style:apply-style-name="P0"/></number:percentage-style>
<number:date-style style:name="D0"><number:year number:style="long"/><number:text>-</number:text><number:month number:style="long"/><number:text>-</number:text><number:day number:style="long"/></number:date-style>
</r>"##;
        let d = roxmltree::Document::parse(x).unwrap();
        let mut m = std::collections::HashMap::new();
        super::read_data_styles(&[d.root_element()], &mut m);
        assert_eq!(m["N0"], "");
        assert_eq!(m["P1"], r#"0.0%;[Red]"-"0.0%"#);
        assert_eq!(m["D0"], r#"yyyy"-"mm"-"dd"#);
    }
}
