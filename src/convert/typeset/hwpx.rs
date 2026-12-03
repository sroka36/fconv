//! HWPX(한글의 XML 형식, 국가 표준 KS X 6101 'OWPML') → 문서 모델.
//!
//! DOCX처럼 zip 안의 XML이다.
//!   Contents/content.hpf     목록(그림 파일 id → 경로, 구역 순서)
//!   Contents/header.xml      글꼴·글자 모양(charPr)·문단 모양(paraPr)·테두리/배경·번호 모양
//!   Contents/section0.xml …  본문: <hp:p> 문단 → <hp:run> 같은 모양 글자 묶음 → <hp:t> 글자,
//!                            <hp:tbl> 표, <hp:pic> 그림, <hp:equation> 수식, <hp:ctrl> 머리말·각주 …
//! 값의 뜻(단위 HWPUNIT = 1/7200 인치, 번호 모양 등)은 HWP 5.0과 같아서 hwp.rs의 도구를 같이 쓴다.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result};
use roxmltree::Node;

use super::hwp::{
    BorderFill, Head, Numbering, ParaShape, RawCell, Shapes, attach_page_number, build_table, font_pair, link_target, page_number_para, push_text,
    strip_base,
};
use super::xml::{NodeExt, Package, hex_color};
use super::{Align, Block, Document, VAlign, Field, HeaderFooter, Image, Inline, PageSetup, Para, Style, chart, hwpeq};

pub fn read(path: &Path, title: &str) -> Result<Document> {
    let pkg = Package::open(path)?;
    // 목록: id → 경로, 구역 순서
    let hpf = pkg.text("Contents/content.hpf").unwrap_or_default();
    let mut items: HashMap<String, String> = HashMap::new();
    let mut spine: Vec<String> = Vec::new();
    if let Ok(dom) = roxmltree::Document::parse(&hpf) {
        for n in dom.descendants() {
            match n.local() {
                "item" => {
                    if let (Some(id), Some(href)) = (n.attr("id"), n.attr("href")) {
                        items.insert(id.to_string(), href.to_string());
                    }
                }
                "itemref" => {
                    if let Some(id) = n.attr("idref") {
                        spine.push(id.to_string());
                    }
                }
                _ => {}
            }
        }
    }
    let mut sections: Vec<String> =
        spine.iter().filter_map(|id| items.get(id)).filter(|h| h.to_ascii_lowercase().contains("section")).cloned().collect();
    if sections.is_empty() {
        sections = (0..).map(|i| format!("Contents/section{i}.xml")).take_while(|p| pkg.get(p).is_some()).collect();
    }
    anyhow::ensure!(!sections.is_empty(), "HWPX 문서에서 본문을 찾을 수 없습니다");

    let mut cx = Ctx {
        pkg: &pkg,
        items,
        sh: Shapes::default(),
        doc: Document { title: title.into(), ..Default::default() },
        page_set: false,
        page_num: None,
        link: None,
    };
    let header = pkg.text("Contents/header.xml").context("HWPX 문서의 header.xml이 없습니다")?;
    cx.header(&header);
    let mut blocks = Vec::new();
    for s in &sections {
        let Some(xml) = pkg.text(s) else { continue };
        let dom = roxmltree::Document::parse(&xml).with_context(|| format!("{s}를 읽을 수 없습니다"))?;
        cx.paragraphs(dom.root_element(), &mut blocks);
    }
    let mut doc = std::mem::take(&mut cx.doc);
    doc.blocks = blocks;
    attach_page_number(&mut doc, cx.page_num.take());
    Ok(doc)
}

struct Ctx<'p> {
    pkg: &'p Package,
    items: HashMap<String, String>,
    sh: Shapes,
    doc: Document,
    page_set: bool,
    page_num: Option<(bool, Para)>,
    link: Option<String>,
}

fn id_of(n: Node) -> Option<usize> {
    n.attr("id")?.parse().ok()
}

fn put<T: Default>(v: &mut Vec<T>, id: usize, x: T) {
    if id > 100_000 {
        return;
    }
    if v.len() <= id {
        v.resize_with(id + 1, T::default);
    }
    v[id] = x;
}

/// "#FF0000" → RGB, "none"이나 흰색은 None
fn color(s: Option<&str>) -> Option<[u8; 3]> {
    hex_color(s?).filter(|c| *c != [255, 255, 255])
}

fn num_format(s: &str) -> u8 {
    match s {
        "CIRCLED_DIGIT" => 1,
        "ROMAN_CAPITAL" => 2,
        "ROMAN_SMALL" => 3,
        "LATIN_CAPITAL" => 4,
        "LATIN_SMALL" => 5,
        "CIRCLED_LATIN_CAPITAL" => 6,
        "CIRCLED_LATIN_SMALL" => 7,
        "HANGUL_SYLLABLE" => 8,
        "CIRCLED_HANGUL_SYLLABLE" => 9,
        "HANGUL_JAMO" => 10,
        "CIRCLED_HANGUL_JAMO" => 11,
        "HANGUL_PHONETIC" => 12,
        "IDEOGRAPH" => 13,
        "CIRCLED_IDEOGRAPH" => 14,
        _ => 0,
    }
}

/// HWPUNIT 값 → pt
fn hu(n: Node, attr: &str) -> f32 {
    n.attr_f(attr).unwrap_or(0.0) / 100.0
}

impl Ctx<'_> {
    fn header(&mut self, xml: &str) {
        let Ok(dom) = roxmltree::Document::parse(xml) else { return };
        let mut fonts: HashMap<String, HashMap<String, String>> = HashMap::new();
        for ff in dom.descendants().filter(|n| n.has_tag_name_local("fontface")) {
            let lang = ff.attr("lang").unwrap_or("").to_string();
            for f in ff.children_named("font") {
                if let (Some(id), Some(face)) = (f.attr("id"), f.attr("face")) {
                    fonts.entry(lang.clone()).or_default().insert(id.to_string(), face.to_string());
                }
            }
        }
        let face = |lang: &str, id: Option<&str>| -> String {
            id.and_then(|i| fonts.get(lang)?.get(i)).cloned().unwrap_or_default()
        };
        for n in dom.descendants() {
            match n.local() {
                "borderFill" => {
                    let Some(id) = id_of(n) else { continue };
                    let fill = n.find("winBrush").and_then(|b| color(b.attr("faceColor")));
                    let side = |k: &str| {
                        let s = n.child(k)?;
                        if matches!(s.attr("type"), None | Some("NONE")) {
                            return None;
                        }
                        let w = s.attr("width").and_then(super::xml::length_pt).unwrap_or(0.4);
                        Some((w, hex_color(s.attr("color").unwrap_or("")).unwrap_or([0, 0, 0])))
                    };
                    let borders = Some([side("leftBorder"), side("rightBorder"), side("topBorder"), side("bottomBorder")]);
                    put(&mut self.sh.fills, id, BorderFill { fill, borders });
                }
                "charPr" => {
                    let Some(id) = id_of(n) else { continue };
                    let fr = n.child("fontRef");
                    let font = font_pair(&face("LATIN", fr.and_then(|f| f.attr("latin"))), &face("HANGUL", fr.and_then(|f| f.attr("hangul"))));
                    let st = Style {
                        bold: n.child("bold").is_some(),
                        italic: n.child("italic").is_some(),
                        underline: n.child("underline").and_then(|u| u.attr("type")).is_some_and(|t| t != "NONE"),
                        strike: n.child("strikeout").and_then(|u| u.attr("shape")).is_some_and(|t| t != "NONE" && t != "3D"),
                        sup: n.child("supscript").is_some(),
                        sub: n.child("subscript").is_some(),
                        size: n.attr_f("height").map(|h| h / 100.0).filter(|h| *h > 0.0),
                        color: hex_color(n.attr("textColor").unwrap_or("")).filter(|c| *c != [0, 0, 0]),
                        highlight: color(n.attr("shadeColor")),
                        font,
                        ..Default::default()
                    };
                    put(&mut self.sh.chars, id, st);
                }
                "paraPr" => {
                    let Some(id) = id_of(n) else { continue };
                    let align = match n.child("align").and_then(|a| a.attr("horizontal")).unwrap_or("") {
                        "LEFT" => Align::Left,
                        "RIGHT" => Align::Right,
                        "CENTER" => Align::Center,
                        _ => Align::Justify,
                    };
                    let (head, level) = match n.child("heading") {
                        Some(h) => {
                            let r = h.attr("idRef").and_then(|v| v.parse().ok()).unwrap_or(0);
                            let level = h.attr("level").and_then(|v| v.parse().ok()).unwrap_or(0);
                            let head = match h.attr("type").unwrap_or("") {
                                "OUTLINE" => Head::Outline,
                                "NUMBER" => Head::Number(r),
                                "BULLET" => Head::Bullet(r),
                                _ => Head::None,
                            };
                            (head, level)
                        }
                        None => (Head::None, 0),
                    };
                    // 여백은 <hp:switch> 안에 두 벌 있을 수 있다: 아무거나 첫 번째
                    let left = n.find("margin").and_then(|m| m.child("left")).and_then(|l| l.attr_f("value")).unwrap_or(0.0) / 200.0;
                    put(&mut self.sh.paras, id, ParaShape { align, left, head, level });
                }
                "numbering" => {
                    let Some(id) = id_of(n) else { continue };
                    let levels = n
                        .children_named("paraHead")
                        .map(|h| (h.text().unwrap_or("").to_string(), num_format(h.attr("numFormat").unwrap_or(""))))
                        .collect();
                    let start = n.children_named("paraHead").next().and_then(|h| h.attr("start")?.parse().ok()).unwrap_or(1);
                    put(&mut self.sh.numberings, id, Numbering { levels, start });
                }
                "bullet" => {
                    let Some(id) = id_of(n) else { continue };
                    let c = n.attr("char").and_then(|c| c.chars().next()).unwrap_or('•');
                    if self.sh.bullets.len() <= id {
                        self.sh.bullets.resize(id + 1, '\0');
                    }
                    self.sh.bullets[id] = c;
                }
                _ => {}
            }
        }
        // 0번 스타일('바탕글')의 글자 모양 = 문서 기본
        let base_id = dom
            .descendants()
            .find(|n| n.has_tag_name_local("style") && n.attr("id") == Some("0"))
            .and_then(|s| s.attr("charPrIDRef")?.parse().ok())
            .unwrap_or(0);
        let base = self.sh.char_style(base_id);
        self.doc.base_size = base.size;
        self.doc.base_font = base.font.clone();
        strip_base(&mut self.sh.chars, &base);
    }

    fn paragraphs(&mut self, parent: Node, out: &mut Vec<Block>) {
        for p in parent.children_named("p") {
            self.paragraph(p, out);
        }
    }

    /// <hp:subList> 안의 문단들
    fn sub_list(&mut self, n: Node) -> Vec<Block> {
        let mut out = Vec::new();
        if let Some(s) = n.find("subList") {
            self.paragraphs(s, &mut out);
        }
        out
    }

    fn style(&self, run: Node) -> Style {
        let id = run.attr("charPrIDRef").and_then(|v| v.parse().ok()).unwrap_or(0);
        let mut st = self.sh.char_style(id);
        st.link = self.link.clone();
        st
    }

    fn paragraph(&mut self, p: Node, out: &mut Vec<Block>) {
        let ps = self.sh.para(p.attr("paraPrIDRef").and_then(|v| v.parse().ok()).unwrap_or(0));
        let new_section = p.descendants().any(|d| d.has_tag_name_local("secPr")) && self.page_set;
        if p.attr("pageBreak") == Some("1") && !new_section && !out.is_empty() {
            out.push(Block::PageBreak);
        }
        let tmpl = Para { inlines: Vec::new(), align: ps.align, indent: ps.left.max(0.0) };
        let mut inl: Vec<Inline> = Vec::new();
        let mut after: Vec<Block> = Vec::new();
        let mut made_block = false;
        let has_text = p.descendants().any(|d| d.has_tag_name_local("t") && d.descendants().any(|t| t.is_text() && !t.text().unwrap_or("").is_empty()));
        if has_text {
            if let Some(label) = self.sh.label(&ps) {
                let first = p.children_named("run").next().map(|r| self.style(r)).unwrap_or_default();
                push_text(&mut inl, &label, &first);
            }
        }
        for run in p.children_named("run") {
            for c in run.children().filter(|c| c.is_element()) {
                let st = self.style(run);
                match c.local() {
                    "t" => self.text(c, &st, &mut inl),
                    "secPr" => self.section(c, out),
                    "ctrl" => self.ctrl(c, &st, &mut inl),
                    "tbl" => {
                        if !inl.is_empty() {
                            out.push(Block::Para(Para { inlines: std::mem::take(&mut inl), ..tmpl.clone() }));
                        }
                        let t = self.table(c);
                        out.push(t);
                        made_block = true;
                    }
                    "equation" => {
                        let script = c.child("script").and_then(|s| s.text()).unwrap_or("");
                        inl.push(hwpeq::inline(script));
                    }
                    "compose" => {
                        let s: String = c.attr("composeText").unwrap_or("").chars().filter(|c| !c.is_control()).collect();
                        push_text(&mut inl, &s, &st);
                    }
                    "dutmal" => {
                        if let Some(t) = c.child("mainText").and_then(|m| m.text()) {
                            push_text(&mut inl, t, &st);
                        }
                    }
                    "chart" => {
                        let (w, h) = size_of(c);
                        let path = c.attr("chartIDRef").map(|r| self.items.get(r).cloned().unwrap_or_else(|| r.to_string()));
                        if let Some(ch) = path.and_then(|p| self.pkg.text(&p)).and_then(|x| chart::read(&x, &chart::basic_color, w, h)) {
                            if !inl.is_empty() {
                                out.push(Block::Para(Para { inlines: std::mem::take(&mut inl), ..tmpl.clone() }));
                            }
                            out.push(Block::Chart(ch));
                            made_block = true;
                        }
                    }
                    "pic" | "rect" | "ellipse" | "polygon" | "curve" | "arc" | "line" | "container" | "textart" | "ole" => {
                        self.shape(c, &mut inl, &mut after);
                    }
                    _ => {}
                }
            }
        }
        if !inl.is_empty() || !made_block {
            out.push(Block::Para(Para { inlines: inl, ..tmpl }));
        }
        out.append(&mut after);
    }

    fn text(&mut self, t: Node, st: &Style, inl: &mut Vec<Inline>) {
        for c in t.children() {
            if c.is_text() {
                push_text(inl, c.text().unwrap_or(""), st);
                continue;
            }
            match c.local() {
                "tab" => push_text(inl, "\t", st),
                "lineBreak" => inl.push(Inline::Break),
                "nbSpace" => push_text(inl, "\u{a0}", st),
                "fwSpace" => push_text(inl, " ", st),
                "hyphen" => push_text(inl, "-", st),
                // 형광펜 안의 글자 등
                _ => self.text(c, st, inl),
            }
        }
    }

    fn section(&mut self, sec: Node, out: &mut Vec<Block>) {
        if let Some(o) = sec.attr("outlineShapeIDRef").and_then(|v| v.parse().ok()) {
            self.sh.outline = o;
        }
        let Some(pp) = sec.child("pagePr") else { return };
        let (mut w, mut h) = (hu(pp, "width"), hu(pp, "height"));
        // landscape="NARROWLY"가 가로 방향
        if pp.attr("landscape") == Some("NARROWLY") && w < h {
            std::mem::swap(&mut w, &mut h);
        }
        let m = pp.child("margin");
        let g = |k: &str| m.map_or(0.0, |m| hu(m, k));
        let page = PageSetup { width: w, height: h, margin: [g("top") + g("header"), g("right"), g("bottom") + g("footer"), g("left") + g("gutter")] };
        if page.width < 10.0 || page.height < 10.0 {
            return;
        }
        if self.page_set {
            out.push(Block::Section(page));
        } else {
            self.doc.page = page;
            self.page_set = true;
        }
    }

    fn ctrl(&mut self, ctrl: Node, st: &Style, inl: &mut Vec<Inline>) {
        for c in ctrl.children().filter(|c| c.is_element()) {
            match c.local() {
                "header" | "footer" => {
                    let blocks = self.sub_list(c);
                    let has = blocks.iter().any(|b| !matches!(b, Block::Para(p) if p.inlines.is_empty()));
                    if has && c.attr("applyPageType") != Some("EVEN") {
                        let slot = if c.local() == "header" { &mut self.doc.header } else { &mut self.doc.footer };
                        if slot.is_none() {
                            *slot = Some(HeaderFooter { default: blocks, first: None });
                        }
                    }
                }
                "footNote" | "endNote" => {
                    let blocks = self.sub_list(c);
                    inl.push(Inline::Note(blocks));
                }
                "autoNum" => match c.attr("numType").unwrap_or("") {
                    "PAGE" => inl.push(Inline::Field(Field::Page)),
                    "TOTAL_PAGE" => inl.push(Inline::Field(Field::Pages)),
                    _ => {}
                },
                "pageNum" => {
                    if self.page_num.is_none() {
                        let pos = match c.attr("pos").unwrap_or("") {
                            "TOP_LEFT" => 1,
                            "TOP_CENTER" => 2,
                            "TOP_RIGHT" => 3,
                            "BOTTOM_LEFT" => 4,
                            "BOTTOM_CENTER" => 5,
                            "BOTTOM_RIGHT" => 6,
                            "OUTSIDE_TOP" | "INSIDE_TOP" => 7,
                            "OUTSIDE_BOTTOM" | "INSIDE_BOTTOM" => 8,
                            _ => 0,
                        };
                        let dash = c.attr("sideChar").and_then(|s| s.chars().next());
                        self.page_num = page_number_para(pos, dash);
                    }
                }
                "fieldBegin" => {
                    if c.attr("type") == Some("HYPERLINK") {
                        let cmd = c
                            .descendants()
                            .filter(|d| d.has_tag_name_local("stringParam"))
                            .find(|d| matches!(d.attr("name"), Some("Command" | "Path")))
                            .and_then(|d| d.text())
                            .unwrap_or("");
                        self.link = link_target(cmd);
                    }
                }
                "fieldEnd" => self.link = None,
                _ => {
                    let _ = st;
                }
            }
        }
    }

    fn table(&mut self, tbl: Node) -> Block {
        let mut cells = Vec::new();
        for tr in tbl.children_named("tr") {
            for tc in tr.children_named("tc") {
                let addr = tc.child("cellAddr");
                let span = tc.child("cellSpan");
                let num = |n: Option<Node>, k: &str| n.and_then(|n| n.attr(k)?.parse::<usize>().ok());
                let blocks = self.sub_list(tc);
                cells.push(RawCell {
                    col: num(addr, "colAddr").unwrap_or(0),
                    row: num(addr, "rowAddr").unwrap_or(0),
                    colspan: num(span, "colSpan").unwrap_or(1).max(1),
                    rowspan: num(span, "rowSpan").unwrap_or(1).max(1),
                    width: tc.child("cellSz").map_or(0.0, |s| hu(s, "width")),
                    fill: self.sh.fill(tc.attr("borderFillIDRef").and_then(|v| v.parse().ok()).unwrap_or(0)),
                    stroke: self.sh.borders(tc.attr("borderFillIDRef").and_then(|v| v.parse().ok()).unwrap_or(0)),
                    valign: match tc.child("subList").and_then(|s| s.attr("vertAlign")) {
                        Some("CENTER") => VAlign::Middle,
                        Some("BOTTOM") => VAlign::Bottom,
                        _ => VAlign::Top,
                    },
                    height: tc.child("cellSz").map_or(0.0, |s| hu(s, "height")),
                    blocks,
                });
            }
        }
        build_table(cells)
    }

    /// 그림·도형: 그림은 글자처럼(아니면 문단 뒤에 가운데로), 글상자 글은 문단 뒤에
    fn shape(&mut self, n: Node, inl: &mut Vec<Inline>, after: &mut Vec<Block>) {
        let as_char = n.child("pos").and_then(|p| p.attr("treatAsChar")) == Some("1");
        let mut imgs = Vec::new();
        for pic in n.descendants().filter(|d| d.has_tag_name_local("pic")) {
            let Some(bin) = pic.find("img").and_then(|i| i.attr("binaryItemIDRef")) else { continue };
            let path = self.items.get(bin).cloned().unwrap_or_else(|| format!("BinData/{bin}"));
            let Some(bytes) = self.pkg.get(&path).map(<[u8]>::to_vec) else { continue };
            let (w, h) = size_of(pic);
            if let Some(file) = self.doc.add_image(bytes) {
                imgs.push(Inline::Image(Image { file, width: (w > 0.0).then_some(w), height: (h > 0.0).then_some(h) }));
            }
        }
        if as_char {
            inl.extend(imgs);
        } else if !imgs.is_empty() {
            after.push(Block::Para(Para { inlines: imgs, align: Align::Center, indent: 0.0 }));
        }
        for dt in n.descendants().filter(|d| d.has_tag_name_local("drawText")) {
            let blocks = self.sub_list(dt);
            after.extend(blocks);
        }
    }
}

/// 개체 크기(pt): <hp:sz width height> 또는 <hp:curSz>
fn size_of(n: Node) -> (f32, f32) {
    let s = n.child("sz").filter(|s| s.attr_f("width").unwrap_or(0.0) > 0.0).or_else(|| n.child("curSz"));
    s.map_or((0.0, 0.0), |s| (hu(s, "width"), hu(s, "height")))
}

#[cfg(test)]
mod tests {
    use std::io::Write;

    /// 손으로 만든 작은 HWPX: 글자 모양, 번호, 표(합친 칸), 각주, 수식, 쪽 번호
    #[test]
    fn small_hwpx() {
        let header = r##"<hh:head xmlns:hh="h" xmlns:hc="c" xmlns:hp="p"><hh:refList>
<hh:fontfaces><hh:fontface lang="HANGUL"><hh:font id="0" face="함초롬바탕"/></hh:fontface><hh:fontface lang="LATIN"><hh:font id="0" face="함초롬바탕"/></hh:fontface></hh:fontfaces>
<hh:borderFills><hh:borderFill id="1"/><hh:borderFill id="2"><hc:fillBrush><hc:winBrush faceColor="#FFFF00"/></hc:fillBrush></hh:borderFill></hh:borderFills>
<hh:charProperties><hh:charPr id="0" height="1000" textColor="#000000" shadeColor="none"><hh:fontRef hangul="0" latin="0"/></hh:charPr>
<hh:charPr id="1" height="1600" textColor="#FF0000"><hh:fontRef hangul="0" latin="0"/><hh:bold/></hh:charPr></hh:charProperties>
<hh:paraProperties><hh:paraPr id="0"><hh:align horizontal="JUSTIFY"/><hh:heading type="NONE" idRef="0" level="0"/></hh:paraPr>
<hh:paraPr id="1"><hh:align horizontal="CENTER"/><hh:heading type="OUTLINE" idRef="0" level="1"/></hh:paraPr></hh:paraProperties>
<hh:numberings><hh:numbering id="1" start="0"><hh:paraHead level="1" numFormat="DIGIT">^1.</hh:paraHead><hh:paraHead level="2" numFormat="HANGUL_SYLLABLE">^2.</hh:paraHead></hh:numbering></hh:numberings>
</hh:refList><hh:styles><hh:style id="0" charPrIDRef="0"/></hh:styles></hh:head>"##;
        let section = r##"<hs:sec xmlns:hs="s" xmlns:hp="p" xmlns:hc="c">
<hp:p paraPrIDRef="0"><hp:run charPrIDRef="0"><hp:secPr outlineShapeIDRef="1"><hp:pagePr landscape="WIDELY" width="59528" height="84186"><hp:margin header="4252" footer="4252" left="8504" right="8504" top="5668" bottom="4252"/></hp:pagePr></hp:secPr>
<hp:ctrl><hp:pageNum pos="BOTTOM_CENTER" formatType="DIGIT" sideChar="-"/></hp:ctrl></hp:run><hp:run charPrIDRef="1"><hp:t>제목<hp:tab/>글자</hp:t></hp:run></hp:p>
<hp:p paraPrIDRef="1"><hp:run charPrIDRef="0"><hp:t>개요 둘째 수준</hp:t><hp:ctrl><hp:footNote><hp:subList><hp:p><hp:run><hp:t>각주 내용</hp:t></hp:run></hp:p></hp:subList></hp:footNote></hp:ctrl></hp:run></hp:p>
<hp:p><hp:run><hp:equation><hp:script>{a+b} over 2</hp:script></hp:equation></hp:run></hp:p>
<hp:p><hp:run><hp:tbl rowCnt="2" colCnt="2"><hp:tr><hp:tc borderFillIDRef="2"><hp:subList><hp:p><hp:run><hp:t>A</hp:t></hp:run></hp:p></hp:subList><hp:cellAddr colAddr="0" rowAddr="0"/><hp:cellSpan colSpan="2" rowSpan="1"/><hp:cellSz width="20000" height="1000"/></hp:tc></hp:tr>
<hp:tr><hp:tc><hp:subList><hp:p><hp:run><hp:t>B</hp:t></hp:run></hp:p></hp:subList><hp:cellAddr colAddr="0" rowAddr="1"/><hp:cellSpan colSpan="1" rowSpan="1"/><hp:cellSz width="5000" height="1000"/></hp:tc>
<hp:tc><hp:subList><hp:p><hp:run><hp:t>C</hp:t></hp:run></hp:p></hp:subList><hp:cellAddr colAddr="1" rowAddr="1"/><hp:cellSpan colSpan="1" rowSpan="1"/><hp:cellSz width="15000" height="1000"/></hp:tc></hp:tr></hp:tbl></hp:run></hp:p>
</hs:sec>"##;
        let dir = std::env::temp_dir().join(format!("fconv-hwpx-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("t.hwpx");
        {
            let f = std::fs::File::create(&path).unwrap();
            let mut z = zip::ZipWriter::new(f);
            let o = zip::write::SimpleFileOptions::default();
            z.start_file("mimetype", o).unwrap();
            z.write_all(b"application/hwp+zip").unwrap();
            z.start_file("Contents/header.xml", o).unwrap();
            z.write_all(header.as_bytes()).unwrap();
            z.start_file("Contents/section0.xml", o).unwrap();
            z.write_all(section.as_bytes()).unwrap();
            z.finish().unwrap();
        }
        let doc = super::read(&path, "t").unwrap();
        let _ = std::fs::remove_dir_all(&dir);
        let typ = doc.to_typst(false);
        assert!(typ.contains("가. "), "{typ}");
        assert!(typ.contains("#footnote"), "{typ}");
        assert!(typ.contains("frac(a + b, 2)"), "{typ}");
        assert!(typ.contains("colspan: 2") && typ.contains("rgb(\"#ffff00\")"), "{typ}");
        assert!(doc.footer.is_some() && (doc.page.margin[0] - 99.2).abs() < 0.1);
        doc.to_pdf().unwrap();
    }
}
