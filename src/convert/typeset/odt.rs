//! ODT(LibreOffice·한컴오피스 등의 공개 문서 형식) → 문서 모델.
//! zip 안 content.xml에 본문이 있다: <text:h>(제목) <text:p>(문단) <text:span>(글자 모양)
//! <text:list>(목록) <table:table>(표) <draw:frame><draw:image>(그림)

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result};
use roxmltree::Node;

use super::xml::{NodeExt, Package, hex_color, length_pt};
use super::{Align, Block, Cell, Document, Field, HeaderFooter, Image, Inline, PageSetup, Para, Style, drop_empty};

struct Ctx<'a> {
    pkg: &'a Package,
    /// 스타일 이름 → (글자 모양, 문단 정렬, 앞에서 쪽 나눔)
    styles: HashMap<String, (Style, Option<Align>, bool)>,
    /// 목록 스타일 이름 → 번호 목록인지
    list_styles: HashMap<String, bool>,
    /// 쪽 모양 이름(master-page) → 쪽 크기·여백
    masters: HashMap<String, PageSetup>,
    /// 문단 스타일 이름 → 이 문단부터 쓸 쪽 모양 (구역이 바뀌는 곳)
    style_master: HashMap<String, String>,
    cur_master: Option<String>,
    doc: Document,
}

pub fn read(path: &Path, title: &str) -> Result<Document> {
    let pkg = Package::open(path)?;
    let xml = pkg.text("content.xml").context("ODT 본문(content.xml)이 없습니다")?;
    let dom = roxmltree::Document::parse(&xml).context("ODT 본문을 읽을 수 없습니다")?;
    let mut cx = Ctx {
        pkg: &pkg,
        styles: HashMap::new(),
        list_styles: HashMap::new(),
        masters: HashMap::new(),
        style_master: HashMap::new(),
        cur_master: None,
        doc: Document { title: title.into(), ..Default::default() },
    };
    // 공용 스타일(styles.xml) 먼저, 문서 안 자동 스타일(content.xml)이 덮어쓴다
    if let Some(sx) = pkg.text("styles.xml") {
        if let Ok(sd) = roxmltree::Document::parse(&sx) {
            cx.read_styles(sd.root_element());
            cx.read_master(sd.root_element());
        }
    }
    cx.read_styles(dom.root_element());
    let text = dom.root_element().find("text").context("ODT 본문이 비어 있습니다")?;
    let blocks = cx.blocks(text, false);
    cx.doc.blocks = blocks;
    Ok(cx.doc)
}

impl Ctx<'_> {
    /// 쪽 모양(크기·여백)과 머리글·바닥글: <style:master-page>와 그것이 가리키는 <style:page-layout>
    fn read_master(&mut self, root: Node) {
        let masters: Vec<Node> = root.descendants().filter(|n| n.has_tag_name_local("master-page")).collect();
        let Some(master) = masters.iter().find(|m| m.attr("name") == Some("Standard")).or(masters.first()).copied() else {
            return;
        };
        for m in &masters {
            if let (Some(name), Some(p)) = (m.attr("name"), page_layout(root, *m)) {
                self.masters.insert(name.to_string(), p);
            }
        }
        if let Some(p) = page_layout(root, master) {
            self.doc.page = p;
        }
        for (kind, first) in [("header", "header-first"), ("footer", "footer-first")] {
            let Some(n) = master.child(kind) else { continue };
            if n.attr("display") == Some("false") {
                continue;
            }
            let default = drop_empty(self.blocks(n, false));
            let first = master.child(first).map(|f| drop_empty(self.blocks(f, false)));
            if default.is_empty() && first.as_ref().is_none_or(|f| f.is_empty()) {
                continue;
            }
            let hf = Some(HeaderFooter { default, first });
            if kind == "header" {
                self.doc.header = hf;
            } else {
                self.doc.footer = hf;
            }
        }
    }

    fn read_styles(&mut self, root: Node) {
        for st in root.descendants().filter(|n| n.has_tag_name_local("style")) {
            if let (Some(name), Some(m)) = (st.attr("name"), st.attr("master-page-name").filter(|m| !m.is_empty())) {
                self.style_master.insert(name.to_string(), m.to_string());
            }
        }
        for st in root.descendants().filter(|n| n.has_tag_name_local("style")) {
            let Some(name) = st.attr("name") else { continue };
            let parent = st.attr("parent-style-name").and_then(|p| self.styles.get(p)).cloned();
            let (mut s, mut align, mut page_break) = parent.unwrap_or_default();
            if let Some(tp) = st.child("text-properties") {
                if let Some(w) = tp.attr("font-weight") {
                    s.bold = w == "bold" || w.parse::<u32>().is_ok_and(|n| n >= 600);
                }
                if let Some(f) = tp.attr("font-style") {
                    s.italic = f == "italic" || f == "oblique";
                }
                if let Some(u) = tp.attr("text-underline-style") {
                    s.underline = u != "none";
                }
                if let Some(u) = tp.attr("text-line-through-style") {
                    s.strike = u != "none";
                }
                if let Some(c) = tp.attr("color").and_then(hex_color) {
                    s.color = Some(c);
                }
                if let Some(c) = tp.attr("background-color").and_then(hex_color) {
                    s.highlight = Some(c);
                }
                if let Some(z) = tp.attr("font-size").and_then(length_pt) {
                    s.size = Some(z);
                }
                if let Some(f) = tp.attr("font-name").or_else(|| tp.attr("font-family")) {
                    s.font = Some(f.trim_matches('\'').to_string());
                }
                if let Some(p) = tp.attr("text-position") {
                    s.sup = p.starts_with("super") || p.trim_start().starts_with(|c: char| c.is_ascii_digit() && c != '0');
                    s.sub = p.starts_with("sub") || p.trim_start().starts_with('-');
                }
            }
            if let Some(pp) = st.child("paragraph-properties") {
                if let Some(b) = pp.attr("break-before") {
                    page_break = b == "page";
                }
                if let Some(a) = pp.attr("text-align") {
                    align = Some(match a {
                        "center" => Align::Center,
                        "end" | "right" => Align::Right,
                        "justify" => Align::Justify,
                        _ => Align::Left,
                    });
                }
            }
            self.styles.insert(name.to_string(), (s, align, page_break));
        }
        for ls in root.descendants().filter(|n| n.has_tag_name_local("list-style")) {
            let Some(name) = ls.attr("name") else { continue };
            let first = ls.children().find(|c| c.is_element()).map(|c| c.local()).unwrap_or("");
            self.list_styles.insert(name.to_string(), first == "list-level-style-number");
        }
    }

    fn blocks(&mut self, parent: Node, in_list: bool) -> Vec<Block> {
        let mut out = Vec::new();
        for n in parent.children().filter(|n| n.is_element()) {
            // 문단 스타일이 다른 쪽 모양을 가리키면 거기서 새 구역 (가로 방향 쪽 등)
            if let Some(m) = n.attr("style-name").and_then(|s| self.style_master.get(s)).filter(|_| matches!(n.local(), "h" | "p")) {
                if self.cur_master.as_ref() != Some(m) {
                    let page = self.masters.get(m).copied();
                    if let Some(prev) = self.cur_master.replace(m.clone()) {
                        let before = self.masters.get(&prev).copied().unwrap_or(self.doc.page);
                        match page {
                            Some(p) if p != before => out.push(Block::Section(p)),
                            _ => out.push(Block::PageBreak),
                        }
                    } else if let Some(p) = page {
                        // 첫 문단의 쪽 모양 = 문서 전체의 쪽 모양
                        self.doc.page = p;
                    }
                }
            }
            if matches!(n.local(), "h" | "p")
                && n.attr("style-name").and_then(|s| self.styles.get(s)).is_some_and(|s| s.2)
            {
                // 문서 맨 앞이면 Typst가 알아서 무시한다 (weak pagebreak)
                out.push(Block::PageBreak);
            }
            match n.local() {
                "h" => {
                    let level = n.attr_f("outline-level").unwrap_or(1.0).clamp(1.0, 6.0) as u8;
                    let (inl, extra) = self.para_inlines(n);
                    if in_list {
                        out.push(Block::Para(Para { inlines: inl, ..Default::default() }));
                    } else {
                        out.push(Block::Heading(level, inl));
                    }
                    out.extend(extra);
                }
                "p" => {
                    let align = n.attr("style-name").and_then(|s| self.styles.get(s)).and_then(|s| s.1).unwrap_or_default();
                    let (inl, extra) = self.para_inlines(n);
                    out.push(Block::Para(Para { inlines: inl, align, indent: 0.0 }));
                    out.extend(extra);
                }
                "list" => {
                    let ordered = n.attr("style-name").and_then(|s| self.list_styles.get(s)).copied().unwrap_or(false);
                    let items: Vec<Vec<Block>> = n
                        .children()
                        .filter(|c| c.has_tag_name_local("list-item") || c.has_tag_name_local("list-header"))
                        .map(|li| self.blocks(li, true))
                        .collect();
                    if !items.is_empty() {
                        out.push(Block::List { ordered, items });
                    }
                }
                "table" => out.push(self.table(n)),
                "section" | "index-body" | "table-of-content" | "alphabetical-index" | "illustration-index" => {
                    let b = self.blocks(n, in_list);
                    out.extend(b);
                }
                "soft-page-break" => {}
                _ => {}
            }
        }
        out
    }

    fn para_inlines(&mut self, p: Node) -> (Vec<Inline>, Vec<Block>) {
        let base = p.attr("style-name").and_then(|s| self.styles.get(s)).map(|s| s.0.clone()).unwrap_or_default();
        let mut inl = Vec::new();
        let mut extra = Vec::new();
        self.spans(p, &base, &mut inl, &mut extra);
        (inl, extra)
    }

    fn spans(&mut self, parent: Node, st: &Style, inl: &mut Vec<Inline>, extra: &mut Vec<Block>) {
        for n in parent.children() {
            if n.is_text() {
                // ODT에서 연속 공백은 <text:s>로 따로 적으므로 일반 글자의 공백은 하나로
                let t = n.text().unwrap_or("");
                let mut s = String::new();
                let mut prev = false;
                for c in t.chars() {
                    let sp = c.is_whitespace();
                    if !(sp && prev) {
                        s.push(if sp { ' ' } else { c });
                    }
                    prev = sp;
                }
                push(inl, &s, st);
                continue;
            }
            if !n.is_element() {
                continue;
            }
            match n.local() {
                "span" => {
                    let s2 = n.attr("style-name").and_then(|s| self.styles.get(s)).map(|s| merge(st, &s.0)).unwrap_or_else(|| st.clone());
                    self.spans(n, &s2, inl, extra);
                }
                "a" => {
                    let mut s2 = st.clone();
                    s2.link = n.attr("href").map(String::from);
                    self.spans(n, &s2, inl, extra);
                }
                "s" => {
                    let c = n.attr_f("c").unwrap_or(1.0).clamp(1.0, 200.0) as usize;
                    push(inl, &"\u{a0}".repeat(c), st);
                }
                "tab" => push(inl, "\u{a0}\u{a0}\u{a0}\u{a0}", st),
                "line-break" => inl.push(Inline::Break),
                "frame" => self.frame(n, inl, extra),
                "note" => {
                    if let Some(body) = n.child("note-body") {
                        let b = self.blocks(body, false);
                        inl.push(Inline::Note(b));
                    }
                }
                // 안에 적힌 숫자는 저장할 때의 값이라 버리고 조판할 때 다시 센다
                "page-number" => inl.push(Inline::Field(Field::Page)),
                "page-count" => inl.push(Inline::Field(Field::Pages)),
                "bookmark" | "bookmark-start" | "bookmark-end" | "reference-mark" | "soft-page-break" => {}
                _ => self.spans(n, st, inl, extra),
            }
        }
    }

    fn frame(&mut self, f: Node, inl: &mut Vec<Inline>, extra: &mut Vec<Block>) {
        if let Some(tb) = f.child("text-box") {
            let b = self.blocks(tb, false);
            extra.extend(b);
            return;
        }
        // 끼워 넣은 개체(차트·수식): "Object 1/content.xml"을 읽는다
        if let Some(href) = f.child("object").and_then(|o| o.attr("href")) {
            let dir = href.trim_start_matches("./").trim_end_matches('/');
            if let Some(xml) = self.pkg.text(&format!("{dir}/content.xml")) {
                if let Ok(dom) = roxmltree::Document::parse(&xml) {
                    let root = dom.root_element();
                    if let Some(m) = root.descendants().find(|n| n.has_tag_name_local("math")) {
                        let (src, text) = super::math::mathml(m);
                        if !text.trim().is_empty() {
                            // 문단에 이 수식 하나만 있으면 따로 한 줄(가운데) 수식
                            let alone = f.parent().is_some_and(|p| {
                                p.children().filter(|c| c.is_element()).count() == 1
                                    && p.children().filter(|c| c.is_text()).all(|c| c.text().unwrap_or("").trim().is_empty())
                            });
                            inl.push(Inline::Math { src, text, display: alone });
                            return;
                        }
                    }
                    let w = f.attr("width").and_then(length_pt).unwrap_or(400.0);
                    let h = f.attr("height").and_then(length_pt).unwrap_or(250.0);
                    if let Some(c) = super::chart::read_odf(&xml, w, h) {
                        extra.push(Block::Chart(c));
                        return;
                    }
                }
            }
        }
        // 그 밖에는 그림, 또는 개체의 대체 그림(ObjectReplacements/…)
        let Some(href) = f.find("image").and_then(|i| i.attr("href")) else { return };
        let Some(bytes) = self.pkg.get(href).map(|b| b.to_vec()) else { return };
        let Some(file) = self.doc.add_image(bytes) else { return };
        let w = f.attr("width").and_then(length_pt);
        let h = f.attr("height").and_then(length_pt);
        inl.push(Inline::Image(Image { file, width: w, height: h.filter(|_| w.is_some()) }));
    }

    fn table(&mut self, t: Node) -> Block {
        let mut rows = Vec::new();
        let mut header_rows = 0;
        let mut row_nodes: Vec<(Node, bool)> = Vec::new();
        for c in t.children().filter(|c| c.is_element()) {
            match c.local() {
                "table-header-rows" => row_nodes.extend(c.children_named("table-row").map(|r| (r, true))),
                "table-row" => row_nodes.push((c, false)),
                "table-rows" | "table-row-group" => row_nodes.extend(c.children_named("table-row").map(|r| (r, false))),
                _ => {}
            }
        }
        for (tr, head) in row_nodes {
            if head {
                header_rows += 1;
            }
            let mut cells = Vec::new();
            for tc in tr.children_named("table-cell") {
                let n = |k| tc.attr_f(k).unwrap_or(1.0).clamp(1.0, 1000.0) as usize;
                let blocks = self.blocks(tc, false);
                cells.push(Cell { blocks, colspan: n("number-columns-spanned"), rowspan: n("number-rows-spanned"), fill: None, ..Default::default() });
            }
            rows.push(cells);
        }
        Block::Table { rows, header_rows, widths: vec![] }
    }
}

fn merge(base: &Style, over: &Style) -> Style {
    let d = Style::default();
    Style {
        bold: base.bold || over.bold,
        italic: base.italic || over.italic,
        underline: base.underline || over.underline,
        strike: base.strike || over.strike,
        mono: base.mono || over.mono,
        sup: base.sup || over.sup,
        sub: base.sub || over.sub,
        size: over.size.or(base.size),
        color: over.color.or(base.color),
        highlight: over.highlight.or(base.highlight),
        font: over.font.clone().or_else(|| base.font.clone()),
        link: if over.link != d.link { over.link.clone() } else { base.link.clone() },
    }
}

fn push(inl: &mut Vec<Inline>, t: &str, st: &Style) {
    if t.is_empty() {
        return;
    }
    match inl.last_mut() {
        Some(Inline::Text(prev, ps)) if ps == st => prev.push_str(t),
        _ => inl.push(Inline::Text(t.to_string(), st.clone())),
    }
}

/// <style:master-page>가 가리키는 <style:page-layout>의 쪽 크기·여백
fn page_layout(root: Node, master: Node) -> Option<PageSetup> {
    let name = master.attr("page-layout-name")?;
    let pl = root.descendants().find(|n| n.has_tag_name_local("page-layout") && n.attr("name") == Some(name))?;
    let pl = pl.child("page-layout-properties")?;
    let g = |k: &str| pl.attr(k).and_then(length_pt);
    let mut p = PageSetup::default();
    if let (Some(w), Some(h)) = (g("page-width"), g("page-height")) {
        p.width = w;
        p.height = h;
    }
    let all = g("margin");
    p.margin = [
        g("margin-top").or(all).unwrap_or(56.7),
        g("margin-right").or(all).unwrap_or(56.7),
        g("margin-bottom").or(all).unwrap_or(56.7),
        g("margin-left").or(all).unwrap_or(56.7),
    ];
    Some(p)
}
