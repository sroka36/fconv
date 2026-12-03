//! DOCX(Word 2007 이후) → 문서 모델.
//! DOCX는 zip이고 본문은 word/document.xml에 있다:
//!   <w:p>(문단) 안에 <w:r>(같은 모양의 글자 묶음) 안에 <w:t>(글자)
//!   <w:tbl>(표) 안에 <w:tr>(줄) 안에 <w:tc>(칸)
//! 머리글·바닥글(header1.xml…)·각주(footnotes.xml)·수식(<m:oMath>)·차트(charts/chart1.xml)도 읽는다.
//! 글상자는 위치 대신 그 문단 뒤에 이어서 놓는다.

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result};
use roxmltree::Node;

use super::xml::{NodeExt, Package, hex_color};
use super::{Align, Block, Cell, Document, Field, HeaderFooter, Image, Inline, PageSetup, Para, Style};

const TWIP: f32 = 1.0 / 20.0; // 1 twip = 1/20 pt
const EMU: f32 = 1.0 / 12700.0; // 1 EMU = 1/12700 pt

struct StyleInfo {
    heading: Option<u8>,
    run: Style,
    align: Option<Align>,
}

struct Ctx<'a> {
    pkg: &'a Package,
    rels: HashMap<String, (String, bool)>,
    styles: HashMap<String, StyleInfo>,
    /// (numId, 단계) → 번호 목록인지
    numbering: HashMap<(String, u32), bool>,
    doc: Document,
    width: f32,
    /// 각주·미주: ("f"/"e", 번호) → 내용
    notes: HashMap<(char, String), Vec<Block>>,
    /// 열려 있는 복합 필드들 (<w:fldChar begin> … <w:fldChar end>)
    fields: Vec<Fld>,
    /// 구역들의 (쪽 설정, 시작 방식) — 문단 안 sectPr 순서대로, 마지막은 본문 끝 sectPr
    sections: Vec<(PageSetup, String)>,
    section_i: usize,
}

/// 복합 필드 하나: 명령(instrText)을 모은 뒤, 결과 부분을 보여 줄지 정한다
struct Fld {
    instr: String,
    /// separate를 지나 결과 부분인지
    result: bool,
    /// 결과 글자를 버리는지 (쪽 번호처럼 우리가 직접 넣는 경우)
    hide: bool,
    link: Option<String>,
}

pub fn read(path: &Path, title: &str) -> Result<Document> {
    let pkg = Package::open(path)?;
    let xml = pkg.text("word/document.xml").context("Word 문서 본문(word/document.xml)이 없습니다")?;
    let dom = roxmltree::Document::parse(&xml).context("Word 문서 본문을 읽을 수 없습니다")?;
    let mut cx = Ctx {
        pkg: &pkg,
        rels: pkg.rels("word/document.xml"),
        styles: HashMap::new(),
        numbering: read_numbering(&pkg),
        doc: Document { title: title.into(), ..Default::default() },
        width: 0.0,
        notes: HashMap::new(),
        fields: Vec::new(),
        sections: Vec::new(),
        section_i: 0,
    };
    read_styles(&mut cx);
    let body = dom.root_element().child("body").context("본문이 비어 있습니다")?;
    // 구역: 각 구역의 설정은 그 구역 '마지막' 문단의 pPr/sectPr에 있고, 마지막 구역은 body/sectPr
    let mut sect_nodes: Vec<Node> =
        body.children_named("p").filter_map(|p| p.child("pPr").and_then(|x| x.child("sectPr"))).collect();
    if let Some(s) = body.child("sectPr") {
        sect_nodes.push(s);
    }
    cx.sections = sect_nodes
        .iter()
        .map(|s| (page_setup(*s), s.child("type").and_then(|t| t.attr("val")).unwrap_or("nextPage").to_string()))
        .collect();
    if let Some((p, _)) = cx.sections.first() {
        cx.doc.page = *p;
    }
    cx.width = cx.doc.content_width();
    cx.read_notes("word/footnotes.xml", 'f');
    cx.read_notes("word/endnotes.xml", 'e');
    // 머리글·바닥글: 처음으로 머리글을 정한 구역의 것을 문서 전체에 쓴다
    for kind in ["header", "footer"] {
        let refs: &str = if kind == "header" { "headerReference" } else { "footerReference" };
        let Some(sect) = sect_nodes.iter().find(|s| s.children_named(refs).next().is_some()) else { continue };
        let title_pg = sect.child("titlePg").is_some_and(|t| t.on());
        let get = |ty: &str| {
            sect.children_named(refs)
                .find(|r| r.attr("type").unwrap_or("default") == ty)
                .and_then(|r| r.attributes().find(|a| a.name() == "id" && a.namespace().is_some()).map(|a| a.value().to_string()))
        };
        let (def, first) = (get("default"), if title_pg { get("first") } else { None });
        let default = super::drop_empty(def.map(|id| cx.part_blocks(&id)).unwrap_or_default());
        let first = first.map(|id| super::drop_empty(cx.part_blocks(&id)));
        let hf = HeaderFooter { default, first };
        if !hf.default.is_empty() || hf.first.as_ref().is_some_and(|f| !f.is_empty()) {
            if kind == "header" {
                cx.doc.header = Some(hf);
            } else {
                cx.doc.footer = Some(hf);
            }
        }
    }
    let blocks = cx.blocks(body);
    cx.doc.blocks = blocks;
    Ok(cx.doc)
}

fn page_setup(sect: Node) -> PageSetup {
    let mut p = PageSetup::default();
    if let Some(sz) = sect.child("pgSz") {
        if let (Some(w), Some(h)) = (sz.attr_f("w"), sz.attr_f("h")) {
            p.width = w * TWIP;
            p.height = h * TWIP;
        }
    }
    if let Some(m) = sect.child("pgMar") {
        let g = |k| m.attr_f(k).map(|v| (v * TWIP).clamp(0.0, 200.0));
        p.margin = [
            g("top").unwrap_or(72.0),
            g("right").unwrap_or(72.0),
            g("bottom").unwrap_or(72.0),
            g("left").unwrap_or(72.0),
        ];
    }
    p
}

/// <w:rPr> → 글자 모양 (바탕 모양 위에 덧씌움)
fn run_props(rpr: Option<Node>, base: &Style) -> Style {
    let mut s = base.clone();
    let Some(rpr) = rpr else { return s };
    for c in rpr.children().filter(|c| c.is_element()) {
        match c.local() {
            "b" => s.bold = c.on(),
            "i" => s.italic = c.on(),
            "u" => s.underline = c.attr("val").is_none_or(|v| v != "none"),
            "strike" | "dstrike" => s.strike = c.on(),
            "vertAlign" => {
                s.sup = c.attr("val") == Some("superscript");
                s.sub = c.attr("val") == Some("subscript");
            }
            "sz" => {
                if let Some(v) = c.attr_f("val") {
                    s.size = Some(v / 2.0);
                }
            }
            "color" => {
                if let Some(col) = c.attr("val").and_then(hex_color) {
                    s.color = Some(col);
                }
            }
            "highlight" => {
                s.highlight = match c.attr("val") {
                    Some("yellow") => Some([255, 255, 0]),
                    Some("green") => Some([0, 255, 0]),
                    Some("cyan") => Some([0, 255, 255]),
                    Some("magenta") => Some([255, 0, 255]),
                    Some("lightGray") => Some([211, 211, 211]),
                    Some("none") | None => None,
                    _ => Some([255, 255, 0]),
                }
            }
            "shd" => {
                if let Some(col) = c.attr("fill").and_then(hex_color).filter(|c| *c != [255, 255, 255]) {
                    s.highlight = Some(col);
                }
            }
            "rFonts" => {
                // 한글은 eastAsia 글꼴, 영문은 ascii 글꼴. 한 가지만 고를 수 있어 영문 글꼴을 우선하고
                // 한글은 Typst가 다음 글꼴(맑은 고딕 등)에서 찾는다
                let f = c.attr("ascii").or_else(|| c.attr("hAnsi")).or_else(|| c.attr("eastAsia"));
                if let Some(f) = f {
                    s.font = Some(f.to_string());
                }
            }
            _ => {}
        }
    }
    s
}

fn align_of(ppr: Option<Node>) -> Option<Align> {
    Some(match ppr?.child("jc")?.attr("val")? {
        "center" => Align::Center,
        "right" | "end" => Align::Right,
        "both" | "distribute" => Align::Justify,
        _ => Align::Left,
    })
}

fn read_styles(cx: &mut Ctx) {
    let Some(xml) = cx.pkg.text("word/styles.xml") else { return };
    let Ok(dom) = roxmltree::Document::parse(&xml) else { return };
    let root = dom.root_element();
    // 문서 기본 글자 크기·글꼴
    if let Some(rpr) = root.child("docDefaults").and_then(|d| d.find("rPr")) {
        let s = run_props(Some(rpr), &Style::default());
        cx.doc.base_size = s.size;
        cx.doc.base_font = s.font;
    }
    // 스타일은 다른 스타일을 물려받는다(basedOn). 순서가 섞여 있을 수 있어 두 번 읽는다.
    let nodes: Vec<Node> = root.children_named("style").filter(|s| s.attr("type") == Some("paragraph") || s.attr("type") == Some("character")).collect();
    for _ in 0..2 {
        for st in &nodes {
            let Some(id) = st.attr("styleId") else { continue };
            let name = st.child("name").and_then(|n| n.attr("val")).unwrap_or("").to_ascii_lowercase();
            let parent = st.child("basedOn").and_then(|b| b.attr("val"));
            let (pbase, ph, pa) = parent
                .and_then(|p| cx.styles.get(p))
                .map(|p| (p.run.clone(), p.heading, p.align))
                .unwrap_or_default();
            let ppr = st.child("pPr");
            let mut heading = ppr
                .and_then(|p| p.child("outlineLvl"))
                .and_then(|o| o.attr_f("val"))
                .map(|v| (v as u8).saturating_add(1).min(6));
            if heading.is_none() {
                heading = if let Some(n) = name.strip_prefix("heading ") {
                    n.trim().parse::<u8>().ok().map(|v| v.clamp(1, 6))
                } else if name == "title" {
                    Some(1)
                } else {
                    ph
                };
            }
            let run = run_props(st.child("rPr"), &pbase);
            cx.styles.insert(id.to_string(), StyleInfo { heading, run, align: align_of(ppr).or(pa) });
        }
    }
}

fn read_numbering(pkg: &Package) -> HashMap<(String, u32), bool> {
    let mut out = HashMap::new();
    let Some(xml) = pkg.text("word/numbering.xml") else { return out };
    let Ok(dom) = roxmltree::Document::parse(&xml) else { return out };
    let root = dom.root_element();
    let mut abs: HashMap<&str, HashMap<u32, bool>> = HashMap::new();
    for a in root.children_named("abstractNum") {
        let Some(id) = a.attr("abstractNumId") else { continue };
        let mut lv = HashMap::new();
        for l in a.children_named("lvl") {
            let il = l.attr_f("ilvl").unwrap_or(0.0) as u32;
            let fmt = l.child("numFmt").and_then(|f| f.attr("val")).unwrap_or("bullet");
            lv.insert(il, !matches!(fmt, "bullet" | "none"));
        }
        abs.insert(id, lv);
    }
    for n in root.children_named("num") {
        let (Some(id), Some(aid)) = (n.attr("numId"), n.child("abstractNumId").and_then(|a| a.attr("val"))) else {
            continue;
        };
        if let Some(lv) = abs.get(aid) {
            for (il, ordered) in lv {
                out.insert((id.to_string(), *il), *ordered);
            }
        }
    }
    out
}

/// 목록 항목을 모았다가 단계(ilvl)에 맞게 중첩 목록으로 만든다
struct ListItem {
    /// 목록 번호(numId): 바뀌면 다른 목록
    id: String,
    level: u32,
    ordered: bool,
    blocks: Vec<Block>,
}

fn build_lists(items: Vec<ListItem>) -> Vec<Block> {
    fn build(items: &[ListItem], level: u32) -> (Block, usize) {
        let ordered = items[0].ordered;
        let mut out: Vec<Vec<Block>> = Vec::new();
        let mut i = 0;
        while i < items.len() {
            let it = &items[i];
            if it.level < level {
                break;
            }
            if it.level > level {
                let (nested, used) = build(&items[i..], it.level);
                match out.last_mut() {
                    Some(last) => last.push(nested),
                    None => out.push(vec![nested]),
                }
                i += used;
                continue;
            }
            out.push(it.blocks.clone());
            i += 1;
        }
        (Block::List { ordered, items: out }, i)
    }
    let mut res = Vec::new();
    let mut i = 0;
    while i < items.len() {
        let lvl = items[i..].iter().map(|x| x.level).min().unwrap_or(0).min(items[i].level);
        let (b, used) = build(&items[i..], lvl);
        res.push(b);
        i += used.max(1);
    }
    res
}

impl Ctx<'_> {
    /// 다른 XML 부분(머리글 등)을 읽는다. 그 부분의 그림 연결표(rels)로 잠시 바꿔 끼운다.
    fn with_part<T>(&mut self, path: &str, f: impl FnOnce(&mut Self, Node) -> T) -> Option<T> {
        let xml = self.pkg.text(path)?;
        let dom = roxmltree::Document::parse(&xml).ok()?;
        let saved = std::mem::replace(&mut self.rels, self.pkg.rels(path));
        let saved_fields = std::mem::take(&mut self.fields);
        let r = f(self, dom.root_element());
        self.rels = saved;
        self.fields = saved_fields;
        Some(r)
    }

    /// 본문 rels의 번호(rId)가 가리키는 부분(머리글·바닥글)의 블록들
    fn part_blocks(&mut self, rid: &str) -> Vec<Block> {
        let Some((path, false)) = self.rels.get(rid).cloned() else { return Vec::new() };
        self.with_part(&path, |cx, root| cx.blocks(root)).unwrap_or_default()
    }

    fn read_notes(&mut self, path: &str, kind: char) {
        let notes = self.with_part(path, |cx, root| {
            let mut out = Vec::new();
            for n in root.children().filter(|n| n.is_element()) {
                // 구분선(separator) 같은 것은 각주가 아니다
                if n.attr("type").is_some_and(|t| t != "normal") {
                    continue;
                }
                let Some(id) = n.attr("id") else { continue };
                let b = cx.blocks(n);
                out.push((id.to_string(), b));
            }
            out
        });
        for (id, b) in notes.unwrap_or_default() {
            self.notes.insert((kind, id), b);
        }
    }

    fn blocks(&mut self, parent: Node) -> Vec<Block> {
        let mut out = Vec::new();
        let mut list: Vec<ListItem> = Vec::new();
        let flush_list = |out: &mut Vec<Block>, list: &mut Vec<ListItem>| {
            if !list.is_empty() {
                out.extend(build_lists(std::mem::take(list)));
            }
        };
        for n in parent.children().filter(|n| n.is_element()) {
            match n.local() {
                "p" => {
                    let ppr = n.child("pPr");
                    let num = ppr.and_then(|p| p.child("numPr"));
                    let (blocks, page_break) = self.paragraph(n);
                    match num.and_then(|np| Some((np.child("numId")?.attr("val")?, np.child("ilvl").and_then(|l| l.attr_f("val")).unwrap_or(0.0) as u32))) {
                        Some((id, lvl)) if id != "0" => {
                            let ordered = self.numbering.get(&(id.to_string(), lvl)).copied().unwrap_or(false);
                            let blocks: Vec<Block> = blocks
                                .into_iter()
                                .map(|b| match b {
                                    // 목록 안에서는 제목 대신 문단으로
                                    Block::Heading(_, inl) => Block::Para(Para { inlines: inl, ..Default::default() }),
                                    Block::Para(mut p) => {
                                        p.indent = 0.0;
                                        Block::Para(p)
                                    }
                                    b => b,
                                })
                                .collect();
                            if list.last().is_some_and(|l| l.id != id) {
                                flush_list(&mut out, &mut list);
                            }
                            list.push(ListItem { id: id.to_string(), level: lvl.min(8), ordered, blocks });
                        }
                        _ => {
                            flush_list(&mut out, &mut list);
                            out.extend(blocks);
                        }
                    }
                    if page_break {
                        flush_list(&mut out, &mut list);
                        out.push(Block::PageBreak);
                    }
                    // 구역 끝: 다음 구역의 쪽 설정으로 바꾼다
                    if ppr.and_then(|p| p.child("sectPr")).is_some() {
                        flush_list(&mut out, &mut list);
                        let cur = self.sections.get(self.section_i).map(|s| s.0);
                        self.section_i += 1;
                        if let Some((next, ty)) = self.sections.get(self.section_i).cloned() {
                            if Some(next) != cur {
                                out.push(Block::Section(next));
                                self.width = next.width - next.margin[1] - next.margin[3];
                            } else if ty != "continuous" {
                                out.push(Block::PageBreak);
                            }
                        }
                    }
                }
                "tbl" => {
                    flush_list(&mut out, &mut list);
                    out.push(self.table(n));
                }
                "sdt" => {
                    flush_list(&mut out, &mut list);
                    if let Some(c) = n.child("sdtContent") {
                        let b = self.blocks(c);
                        out.extend(b);
                    }
                }
                "customXml" | "ins" | "smartTag" => {
                    flush_list(&mut out, &mut list);
                    let b = self.blocks(n);
                    out.extend(b);
                }
                _ => {}
            }
        }
        flush_list(&mut out, &mut list);
        out
    }

    /// 문단 하나 → 블록들 (글상자 안 글은 뒤에 따로 붙는다). 두 번째 값: 뒤에 쪽 나눔이 있는지
    fn paragraph(&mut self, p: Node) -> (Vec<Block>, bool) {
        let ppr = p.child("pPr");
        let sty = ppr.and_then(|x| x.child("pStyle")).and_then(|s| s.attr("val")).and_then(|id| self.styles.get(id));
        let heading = ppr
            .and_then(|x| x.child("outlineLvl"))
            .and_then(|o| o.attr_f("val"))
            .map(|v| (v as u8).saturating_add(1).min(6))
            .filter(|l| *l <= 6)
            .or(sty.and_then(|s| s.heading));
        let base = sty.map(|s| s.run.clone()).unwrap_or_default();
        let align = align_of(ppr).or(sty.and_then(|s| s.align)).unwrap_or_default();
        let indent = ppr
            .and_then(|x| x.child("ind"))
            .and_then(|i| i.attr_f("left").or_else(|| i.attr_f("start")))
            .map(|v| v * TWIP)
            .unwrap_or(0.0);
        let page_before = ppr.and_then(|x| x.child("pageBreakBefore")).is_some_and(|n| n.on());
        let mut inl = Vec::new();
        let mut extra = Vec::new();
        let mut page_break = false;
        self.runs(p, &base, None, &mut inl, &mut extra, &mut page_break);
        let mut out = Vec::new();
        if page_before {
            out.push(Block::PageBreak);
        }
        // 제목 스타일의 크기·굵기는 Typst 제목 모양을 쓴다
        let b = match heading {
            Some(l) if !inl.is_empty() => {
                for i in &mut inl {
                    if let Inline::Text(_, s) = i {
                        s.size = None;
                        s.bold = false;
                    }
                }
                Block::Heading(l, inl)
            }
            _ => Block::Para(Para { inlines: inl, align, indent }),
        };
        out.push(b);
        out.extend(extra);
        (out, page_break)
    }

    fn runs(
        &mut self,
        parent: Node,
        base: &Style,
        link: Option<&str>,
        inl: &mut Vec<Inline>,
        extra: &mut Vec<Block>,
        page_break: &mut bool,
    ) {
        for n in parent.children().filter(|n| n.is_element()) {
            match n.local() {
                "r" => {
                    let rstyle = n
                        .child("rPr")
                        .and_then(|r| r.child("rStyle"))
                        .and_then(|s| s.attr("val"))
                        .and_then(|id| self.styles.get(id))
                        .map(|s| s.run.clone());
                    let mut st = run_props(n.child("rPr"), rstyle.as_ref().unwrap_or(base));
                    if let Some(l) = link {
                        st.link = Some(l.to_string());
                    }
                    for c in n.children().filter(|c| c.is_element()) {
                        // 복합 필드: begin → 명령 → separate → 보이는 결과 → end
                        match c.local() {
                            "fldChar" => {
                                match c.attr("fldCharType") {
                                    Some("begin") => {
                                        self.fields.push(Fld { instr: String::new(), result: false, hide: false, link: None })
                                    }
                                    Some("separate") => {
                                        if let Some(f) = self.fields.last_mut() {
                                            f.result = true;
                                            match field_kind(&f.instr) {
                                                FieldKind::Auto(k) => {
                                                    f.hide = true;
                                                    inl.push(Inline::Field(k));
                                                }
                                                FieldKind::Link(url) => f.link = Some(url),
                                                FieldKind::Other => {}
                                            }
                                        }
                                    }
                                    Some("end") => {
                                        // 결과 부분 없이 끝난 쪽 번호 필드도 있다
                                        if let Some(f) = self.fields.pop() {
                                            if !f.result {
                                                if let FieldKind::Auto(k) = field_kind(&f.instr) {
                                                    inl.push(Inline::Field(k));
                                                }
                                            }
                                        }
                                    }
                                    _ => {}
                                }
                                continue;
                            }
                            "instrText" => {
                                if let Some(f) = self.fields.last_mut().filter(|f| !f.result) {
                                    f.instr.push_str(c.text().unwrap_or(""));
                                }
                                continue;
                            }
                            _ => {}
                        }
                        // 필드 명령 부분이거나 숨기는 결과면 글자를 버린다
                        if self.fields.iter().any(|f| !f.result || f.hide) {
                            continue;
                        }
                        let mut st = st.clone();
                        if let Some(l) = self.fields.iter().rev().find_map(|f| f.link.clone()) {
                            st.link = Some(l);
                        }
                        let st = &st;
                        match c.local() {
                            "footnoteReference" | "endnoteReference" => {
                                let kind = if c.local().starts_with('f') { 'f' } else { 'e' };
                                if let Some(b) = c.attr("id").and_then(|id| self.notes.get(&(kind, id.to_string()))) {
                                    inl.push(Inline::Note(b.clone()));
                                }
                            }
                            "t" => push_text(inl, c.text().unwrap_or(""), st),
                            "tab" | "ptab" => push_text(inl, "\u{a0}\u{a0}\u{a0}\u{a0}", &st),
                            "noBreakHyphen" => push_text(inl, "‑", &st),
                            "br" => {
                                if c.attr("type") == Some("page") {
                                    *page_break = true;
                                } else {
                                    inl.push(Inline::Break);
                                }
                            }
                            "cr" => inl.push(Inline::Break),
                            "sym" => {
                                if let Some(ch) =
                                    c.attr("char").and_then(|h| u32::from_str_radix(h, 16).ok()).and_then(char::from_u32)
                                {
                                    push_text(inl, &ch.to_string(), &st);
                                }
                            }
                            "drawing" | "pict" | "object" => self.drawing(c, inl, extra),
                            "AlternateContent" => {
                                // 새 형식(Choice)과 옛 형식(Fallback) 중 하나만
                                if let Some(ch) = c.child("Choice").or_else(|| c.child("Fallback")) {
                                    self.drawing(ch, inl, extra);
                                }
                            }
                            _ => {}
                        }
                    }
                }
                "hyperlink" => {
                    let target = n
                        .attr("id")
                        .and_then(|id| self.rels.get(id))
                        .filter(|(_, ext)| *ext)
                        .map(|(t, _)| t.clone());
                    self.runs(n, base, target.as_deref().or(link), inl, extra, page_break);
                }
                "fldSimple" => match field_kind(n.attr("instr").unwrap_or("")) {
                    FieldKind::Auto(k) => inl.push(Inline::Field(k)),
                    FieldKind::Link(url) => self.runs(n, base, Some(&url), inl, extra, page_break),
                    FieldKind::Other => self.runs(n, base, link, inl, extra, page_break),
                },
                "ins" | "smartTag" | "customXml" | "sdt" | "sdtContent" | "dir" | "bdo" => {
                    self.runs(n, base, link, inl, extra, page_break)
                }
                "oMath" | "oMathPara" => {
                    let (src, text) = super::math::omml(n);
                    // 문단에 수식만 있으면(oMathPara) 따로 한 줄 가운데에
                    inl.push(Inline::Math { src, text, display: n.local() == "oMathPara" });
                }
                _ => {}
            }
        }
    }

    /// 그림(<w:drawing>)과 글상자 글, 차트
    fn drawing(&mut self, d: Node, inl: &mut Vec<Inline>, extra: &mut Vec<Block>) {
        // 글상자 안 문단들
        if let Some(tx) = d.find("txbxContent") {
            let b = self.blocks(tx);
            extra.extend(b);
        }
        let ext = d.find("extent");
        let size = ext.and_then(|e| Some((e.attr_f("cx")? * EMU, e.attr_f("cy")? * EMU)));
        // 차트: <c:chart r:id="rId5"/> → word/charts/chart1.xml
        if let Some(cref) = d.descendants().find(|n| n.has_tag_name_local("chart") && n.attributes().any(|a| a.name() == "id")) {
            let rid = cref.attributes().find(|a| a.name() == "id").map(|a| a.value()).unwrap_or("");
            if let Some((path, false)) = self.rels.get(rid).cloned() {
                let (w, h) = size.unwrap_or((self.width, self.width * 0.6));
                if let Some(c) = self.pkg.text(&path).and_then(|x| super::chart::read(&x, &super::chart::basic_color, w, h)) {
                    extra.push(Block::Chart(c));
                }
            }
            return;
        }
        let blip = d
            .descendants()
            .find(|n| n.has_tag_name_local("blip") || n.has_tag_name_local("imagedata"))
            .and_then(|b| b.attr("embed").or_else(|| b.attr("id")));
        let Some(rid) = blip else { return };
        let Some((target, false)) = self.rels.get(rid).cloned() else { return };
        let Some(bytes) = self.pkg.get(&target).map(|b| b.to_vec()) else { return };
        let Some(file) = self.doc.add_image(bytes) else { return };
        let (w, h) = match size {
            Some((w, h)) => (Some(w), Some(h)),
            None => (None, None),
        };
        let w = w.map(|w| w.min(self.width));
        inl.push(Inline::Image(Image { file, width: w, height: h.filter(|_| w.is_some()) }));
    }

    fn table(&mut self, t: Node) -> Block {
        let widths: Vec<f32> =
            t.child("tblGrid").map(|g| g.children_named("gridCol").filter_map(|c| c.attr_f("w")).collect()).unwrap_or_default();
        // 세로 병합(vMerge)을 rowspan으로 바꾸려면 칸의 '열 위치'를 알아야 한다
        struct Raw {
            cell: Cell,
            col: usize,
            merge: Option<bool>, // Some(true)=시작, Some(false)=이어짐
        }
        let mut grid: Vec<Vec<Raw>> = Vec::new();
        let mut header_rows = 0;
        for (ri, tr) in t.children_named("tr").enumerate() {
            let is_header = tr.child("trPr").and_then(|p| p.child("tblHeader")).is_some_and(|h| h.on());
            if is_header && header_rows == ri {
                header_rows += 1;
            }
            let mut col = 0;
            let mut row = Vec::new();
            let cells: Vec<Node> = tr
                .children()
                .filter(|c| c.has_tag_name_local("tc") || c.has_tag_name_local("sdt"))
                .flat_map(|c| if c.local() == "sdt" { c.find("tc").into_iter().collect::<Vec<_>>() } else { vec![c] })
                .collect();
            for tc in cells {
                let pr = tc.child("tcPr");
                let span = pr.and_then(|p| p.child("gridSpan")).and_then(|g| g.attr_f("val")).unwrap_or(1.0).max(1.0) as usize;
                let merge = pr.and_then(|p| p.child("vMerge")).map(|m| m.attr("val") == Some("restart"));
                let fill = pr
                    .and_then(|p| p.child("shd"))
                    .and_then(|s| s.attr("fill"))
                    .and_then(hex_color)
                    .filter(|c| *c != [255, 255, 255]);
                let saved = self.width;
                self.width = saved / widths.len().max(1) as f32 * span as f32;
                let blocks = self.blocks(tc);
                self.width = saved;
                row.push(Raw { cell: Cell { blocks, colspan: span, rowspan: 1, fill, ..Default::default() }, col, merge });
                col += span;
            }
            grid.push(row);
        }
        // rowspan 계산: '시작' 칸 아래로 같은 열의 '이어짐' 칸 수를 센다
        let mut rows: Vec<Vec<Cell>> = Vec::new();
        for r in 0..grid.len() {
            let mut out = Vec::new();
            for i in 0..grid[r].len() {
                let raw = &grid[r][i];
                if raw.merge == Some(false) {
                    continue;
                }
                let mut cell = raw.cell.clone();
                if raw.merge == Some(true) {
                    let col = raw.col;
                    let mut n = 1;
                    for below in grid.iter().skip(r + 1) {
                        if below.iter().any(|x| x.col == col && x.merge == Some(false)) {
                            n += 1;
                        } else {
                            break;
                        }
                    }
                    cell.rowspan = n;
                }
                out.push(cell);
            }
            rows.push(out);
        }
        Block::Table { rows, header_rows, widths }
    }
}

enum FieldKind {
    /// 쪽 번호처럼 조판할 때 정해지는 값
    Auto(Field),
    Link(String),
    Other,
}

/// 필드 명령(" PAGE \* MERGEFORMAT ", " HYPERLINK "https://…" ")의 종류
fn field_kind(instr: &str) -> FieldKind {
    let t = instr.trim();
    let word = t.split_whitespace().next().unwrap_or("").to_ascii_uppercase();
    match word.as_str() {
        "PAGE" => FieldKind::Auto(Field::Page),
        "NUMPAGES" | "SECTIONPAGES" => FieldKind::Auto(Field::Pages),
        "HYPERLINK" => {
            let rest = &t[9.min(t.len())..];
            match rest.split('"').nth(1) {
                Some(url) if !url.is_empty() => FieldKind::Link(url.to_string()),
                _ => FieldKind::Other,
            }
        }
        _ => FieldKind::Other,
    }
}

/// 같은 모양이면 앞 글자에 이어 붙인다
fn push_text(inl: &mut Vec<Inline>, t: &str, st: &Style) {
    if t.is_empty() {
        return;
    }
    match inl.last_mut() {
        Some(Inline::Text(prev, ps)) if ps == st => prev.push_str(t),
        _ => inl.push(Inline::Text(t.to_string(), st.clone())),
    }
}
