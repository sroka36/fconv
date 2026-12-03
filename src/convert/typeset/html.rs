//! HTML(그리고 EPUB의 XHTML, Markdown을 바꾼 HTML) → 문서 모델.
//! 브라우저처럼 CSS를 다 해석하지는 않고, 제목·문단·목록·표·그림·굵게/기울임 같은
//! '구조'를 살린다. 닫는 태그가 빠진 엉성한 HTML도 받아준다.
//! CSS는 <style>·<link rel=stylesheet>의 단순한 규칙(태그·.클래스·#아이디)과 style 속성에서
//! 글자색·굵기·기울임·밑줄·크기·배경색·정렬만 읽는다.

use super::{Align, Block, Cell, Document, Image, Inline, Para, Style};
use crate::convert::typeset::xml::{hex_color, length_pt};

/// 그림 주소(src) → 그림 바이트. 읽는 쪽(파일 폴더, EPUB)마다 다르게 넘긴다.
pub type Resolver<'a> = dyn Fn(&str) -> Option<Vec<u8>> + 'a;

// ───────────── 1. 토큰 나누기 ─────────────

#[derive(Debug, PartialEq)]
enum Tok {
    Open(String, Vec<(String, String)>, bool),
    Close(String),
    Text(String),
}

fn tokenize(html: &str) -> Vec<Tok> {
    let mut out = Vec::new();
    let b = html.as_bytes();
    let mut i = 0;
    let mut text_start = 0;
    let mut raw_until: Option<String> = None;
    while i < b.len() {
        if b[i] != b'<' {
            i += 1;
            continue;
        }
        // <script>, <style> 안은 태그로 보지 않고 닫는 태그까지 건너뛴다
        if let Some(name) = &raw_until {
            let close = format!("</{name}");
            if html[i..].len() >= close.len() && html[i..i + close.len()].eq_ignore_ascii_case(&close) {
                raw_until = None;
            } else {
                i += 1;
                continue;
            }
        }
        if i > text_start {
            out.push(Tok::Text(decode_entities(&html[text_start..i])));
        }
        if html[i..].starts_with("<!--") {
            i = html[i..].find("-->").map(|e| i + e + 3).unwrap_or(b.len());
            text_start = i;
            continue;
        }
        if html[i..].starts_with("<![CDATA[") {
            let end = html[i..].find("]]>").map(|e| i + e).unwrap_or(b.len());
            out.push(Tok::Text(html[i + 9..end].to_string()));
            i = (end + 3).min(b.len());
            text_start = i;
            continue;
        }
        if b.get(i + 1).is_some_and(|c| *c == b'!' || *c == b'?') {
            i = html[i..].find('>').map(|e| i + e + 1).unwrap_or(b.len());
            text_start = i;
            continue;
        }
        let closing = b.get(i + 1) == Some(&b'/');
        let name_start = i + 1 + closing as usize;
        let name_end = html[name_start..]
            .find(|c: char| c.is_whitespace() || c == '>' || c == '/')
            .map(|e| name_start + e)
            .unwrap_or(b.len());
        let name = html[name_start..name_end].to_ascii_lowercase();
        let name = name.rsplit(':').next().unwrap_or("").to_string(); // xhtml:p → p
        if name.is_empty() || !name.as_bytes()[0].is_ascii_alphabetic() {
            // '<' 다음이 태그가 아니면 그냥 글자
            i += 1;
            continue;
        }
        // 속성 읽기 (따옴표 안의 '>'는 태그 끝이 아니다)
        let mut j = name_end;
        let mut attrs = Vec::new();
        let mut self_close = false;
        loop {
            while j < b.len() && b[j].is_ascii_whitespace() {
                j += 1;
            }
            if j >= b.len() {
                break;
            }
            if b[j] == b'>' {
                j += 1;
                break;
            }
            if b[j] == b'/' {
                self_close = true;
                j += 1;
                continue;
            }
            let ks = j;
            while j < b.len() && !b[j].is_ascii_whitespace() && b[j] != b'=' && b[j] != b'>' && b[j] != b'/' {
                j += 1;
            }
            let key = html[ks..j].to_ascii_lowercase();
            let key = key.rsplit(':').next().unwrap_or("").to_string();
            while j < b.len() && b[j].is_ascii_whitespace() {
                j += 1;
            }
            let mut val = String::new();
            if j < b.len() && b[j] == b'=' {
                j += 1;
                while j < b.len() && b[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j < b.len() && (b[j] == b'"' || b[j] == b'\'') {
                    let qc = b[j];
                    let vs = j + 1;
                    j = html[vs..].find(qc as char).map(|e| vs + e).unwrap_or(b.len());
                    val = decode_entities(&html[vs..j]);
                    j = (j + 1).min(b.len());
                } else {
                    let vs = j;
                    while j < b.len() && !b[j].is_ascii_whitespace() && b[j] != b'>' {
                        j += 1;
                    }
                    val = decode_entities(&html[vs..j]);
                }
            }
            if !key.is_empty() {
                attrs.push((key, val));
            }
        }
        if closing {
            out.push(Tok::Close(name));
        } else {
            if matches!(name.as_str(), "script" | "style" | "textarea" | "title") && !self_close {
                raw_until = Some(name.clone());
            }
            out.push(Tok::Open(name, attrs, self_close));
        }
        i = j;
        text_start = i;
    }
    if text_start < b.len() && raw_until.is_none() {
        out.push(Tok::Text(decode_entities(&html[text_start..])));
    }
    out
}

pub fn decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some(p) = rest.find('&') {
        out.push_str(&rest[..p]);
        rest = &rest[p..];
        let end = rest[1..].find(|c: char| c == ';' || c == '&' || c.is_whitespace()).map(|e| e + 1);
        let decoded = end.filter(|e| rest.as_bytes().get(*e) == Some(&b';') && *e <= 12).and_then(|e| {
            let ent = &rest[1..e];
            let c = match ent {
                "amp" => '&',
                "lt" => '<',
                "gt" => '>',
                "quot" => '"',
                "apos" => '\'',
                "nbsp" => '\u{a0}',
                "mdash" => '—',
                "ndash" => '–',
                "hellip" => '…',
                "lsquo" => '‘',
                "rsquo" => '’',
                "ldquo" => '“',
                "rdquo" => '”',
                "middot" => '·',
                "bull" => '•',
                "copy" => '©',
                "reg" => '®',
                "trade" => '™',
                "laquo" => '«',
                "raquo" => '»',
                "times" => '×',
                "divide" => '÷',
                "deg" => '°',
                "larr" => '←',
                "rarr" => '→',
                "uarr" => '↑',
                "darr" => '↓',
                _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                    u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32)?
                }
                _ if ent.starts_with('#') => ent[1..].parse().ok().and_then(char::from_u32)?,
                _ => return None,
            };
            Some((c, e + 1))
        });
        match decoded {
            Some((c, len)) => {
                out.push(c);
                rest = &rest[len..];
            }
            None => {
                out.push('&');
                rest = &rest[1..];
            }
        }
    }
    out.push_str(rest);
    out
}

// ───────────── 2. 문서 모델 만들기 ─────────────

enum Frame {
    Root(Vec<Block>),
    Quote(Vec<Block>),
    List { ordered: bool, items: Vec<Vec<Block>> },
    Item(Vec<Block>),
    Table { rows: Vec<Vec<Cell>>, header_rows: usize },
    Row(Vec<Cell>, bool),
    Cell(Cell),
}

impl Frame {
    fn blocks(&mut self) -> Option<&mut Vec<Block>> {
        match self {
            Frame::Root(b) | Frame::Quote(b) | Frame::Item(b) => Some(b),
            Frame::Cell(c) => Some(&mut c.blocks),
            _ => None,
        }
    }
}

struct Builder<'r, 'd> {
    doc: &'d mut Document,
    resolve: &'r Resolver<'r>,
    stack: Vec<Frame>,
    /// 열린 글자 모양 태그들 (태그 이름, 그 안의 모양)
    styles: Vec<(String, Style)>,
    para: Vec<Inline>,
    heading: Option<u8>,
    align: Align,
    pre: Option<String>,
    skip: usize,
    css: Vec<Rule>,
}

// ───────────── CSS (단순 규칙만) ─────────────

/// 선택자 하나: 태그·클래스·아이디의 조합 (p.note, .title, #intro, h1)
#[derive(Debug, Default)]
struct Sel {
    tag: Option<String>,
    classes: Vec<String>,
    id: Option<String>,
}

#[derive(Debug)]
struct Rule {
    sels: Vec<Sel>,
    decls: String,
}

/// CSS 글 → 규칙들. 자손 선택자(div p)·가상 클래스(:hover)·@media 등은 건너뛴다.
fn parse_css(css: &str, out: &mut Vec<Rule>) {
    // 주석 지우기
    let mut text = String::with_capacity(css.len());
    let mut rest = css;
    while let Some(p) = rest.find("/*") {
        text.push_str(&rest[..p]);
        rest = rest[p + 2..].find("*/").map(|e| &rest[p + 2 + e + 2..]).unwrap_or("");
    }
    text.push_str(rest);
    let b = text.as_bytes();
    let mut i = 0;
    while i < b.len() {
        let Some(open) = text[i..].find('{').map(|o| i + o) else { break };
        let head = text[i..open].trim();
        // 짝이 맞는 '}' 찾기 (@media { … { } } 처럼 겹칠 수 있다)
        let mut depth = 0;
        let mut j = open;
        while j < b.len() {
            match b[j] {
                b'{' => depth += 1,
                b'}' => {
                    depth -= 1;
                    if depth == 0 {
                        break;
                    }
                }
                _ => {}
            }
            j += 1;
        }
        let body = &text[open + 1..j.min(b.len())];
        i = j + 1;
        if head.starts_with('@') || body.contains('{') {
            continue;
        }
        let sels: Vec<Sel> = head.split(',').filter_map(|s| parse_sel(s.trim())).collect();
        if !sels.is_empty() {
            out.push(Rule { sels, decls: body.trim().to_string() });
        }
        if out.len() > 5000 {
            break;
        }
    }
}

fn parse_sel(s: &str) -> Option<Sel> {
    if s.is_empty() || s.contains(|c: char| c.is_whitespace() || matches!(c, '>' | '+' | '~' | ':' | '[' | '*')) {
        return None;
    }
    let mut sel = Sel::default();
    let mut cur = String::new();
    let mut kind = 't';
    let push = |kind: char, cur: &mut String, sel: &mut Sel| {
        if !cur.is_empty() {
            let v = std::mem::take(cur);
            match kind {
                '.' => sel.classes.push(v),
                '#' => sel.id = Some(v),
                _ => sel.tag = Some(v.to_ascii_lowercase()),
            }
        }
    };
    for c in s.chars() {
        if c == '.' || c == '#' {
            push(kind, &mut cur, &mut sel);
            kind = c;
        } else {
            cur.push(c);
        }
    }
    push(kind, &mut cur, &mut sel);
    Some(sel)
}

impl Sel {
    fn matches(&self, name: &str, classes: &[&str], id: Option<&str>) -> bool {
        self.tag.as_deref().is_none_or(|t| t == name)
            && self.classes.iter().all(|c| classes.contains(&c.as_str()))
            && self.id.as_deref().is_none_or(|i| Some(i) == id)
            && (self.tag.is_some() || !self.classes.is_empty() || self.id.is_some())
    }
}

/// 글자 모양에 영향을 주는 CSS 속성이 있는지
fn has_text_props(attrs: &[(String, String)]) -> bool {
    ["color", "font-weight", "font-style", "text-decoration", "font-size", "background-color"]
        .iter()
        .any(|p| style_prop(attrs, p).is_some())
}

/// CSS 글자 크기 → pt (em·%·rem은 지금 크기 기준)
fn css_size(v: &str, cur: f32) -> Option<f32> {
    let v = v.trim();
    let num = |s: &str| s.trim().parse::<f32>().ok();
    if let Some(n) = v.strip_suffix("rem") {
        return num(n).map(|x| x * 10.5);
    }
    if let Some(n) = v.strip_suffix("em") {
        return num(n).map(|x| x * cur);
    }
    if let Some(n) = v.strip_suffix('%') {
        return num(n).map(|x| x / 100.0 * cur);
    }
    Some(match v {
        "xx-small" => 7.0,
        "x-small" => 7.5,
        "small" => 9.0,
        "medium" => 10.5,
        "large" => 13.5,
        "x-large" => 18.0,
        "xx-large" => 24.0,
        "smaller" => cur * 0.83,
        "larger" => cur * 1.2,
        _ => return length_pt(v),
    })
    .filter(|z| *z > 1.0 && *z < 400.0)
}

impl Builder<'_, '_> {
    /// 이 요소에 맞는 CSS 규칙들을 style 속성 앞에 붙인다 (style 속성이 이긴다)
    fn with_css(&self, name: &str, attrs: &[(String, String)]) -> Vec<(String, String)> {
        let mut attrs = attrs.to_vec();
        if self.css.is_empty() {
            return attrs;
        }
        let class = attrs.iter().find(|(k, _)| k == "class").map(|(_, v)| v.clone()).unwrap_or_default();
        let classes: Vec<&str> = class.split_whitespace().collect();
        let id = attrs.iter().find(|(k, _)| k == "id").map(|(_, v)| v.clone());
        let mut decls = String::new();
        // 구체성 낮은 것부터: 태그 규칙 → 클래스 규칙 → 아이디 규칙
        for pass in 0..3 {
            for r in &self.css {
                if r.sels.iter().any(|s| {
                    let level = if s.id.is_some() { 2 } else if !s.classes.is_empty() { 1 } else { 0 };
                    level == pass && s.matches(name, &classes, id.as_deref())
                }) {
                    decls.push_str(&r.decls);
                    decls.push(';');
                }
            }
        }
        if decls.is_empty() {
            return attrs;
        }
        match attrs.iter_mut().find(|(k, _)| k == "style") {
            Some((_, v)) => *v = format!("{decls}{v}"),
            None => attrs.push(("style".into(), decls)),
        }
        attrs
    }

    fn style(&self) -> Style {
        self.styles.last().map(|s| s.1.clone()).unwrap_or_default()
    }

    /// 글자를 넣을 곳이 표·목록 바로 안이면 칸·항목을 자동으로 만든다
    fn ensure_sink(&mut self) {
        loop {
            match self.stack.last() {
                Some(Frame::List { .. }) => self.stack.push(Frame::Item(Vec::new())),
                Some(Frame::Table { .. }) => self.stack.push(Frame::Row(Vec::new(), false)),
                Some(Frame::Row(..)) => {
                    self.stack.push(Frame::Cell(Cell { blocks: vec![], colspan: 1, rowspan: 1, fill: None, ..Default::default() }))
                }
                _ => return,
            }
        }
    }

    fn sink(&mut self) -> &mut Vec<Block> {
        self.ensure_sink();
        self.stack.last_mut().and_then(|f| f.blocks()).expect("block sink")
    }

    fn push_block(&mut self, b: Block) {
        self.flush();
        self.sink().push(b);
    }

    /// 모아둔 글자를 문단(또는 제목)으로 내보낸다
    fn flush(&mut self) {
        // 앞뒤 공백 정리
        while let Some(Inline::Text(t, _)) = self.para.last_mut() {
            let trimmed = t.trim_end_matches([' ', '\n', '\t']).len();
            t.truncate(trimmed);
            if t.is_empty() {
                self.para.pop();
            } else {
                break;
            }
        }
        if self.para.iter().all(|i| matches!(i, Inline::Break)) {
            self.para.clear();
            return;
        }
        let inl = std::mem::take(&mut self.para);
        let b = match self.heading {
            Some(l) => Block::Heading(l, inl),
            None => Block::Para(Para { inlines: inl, align: self.align, indent: 0.0 }),
        };
        self.sink().push(b);
    }

    /// MathML 글 → 수식 (읽을 수 없으면 글자만)
    fn math(&mut self, xml: &str, display: bool) {
        let parsed = roxmltree::Document::parse(xml).ok().map(|d| super::math::mathml(d.root_element()));
        match parsed {
            Some((src, text)) if !text.trim().is_empty() => {
                if display {
                    self.flush();
                }
                self.ensure_sink();
                self.para.push(Inline::Math { src, text, display });
                if display {
                    self.flush();
                }
            }
            _ => {}
        }
    }

    fn text(&mut self, t: &str) {
        if self.skip > 0 {
            return;
        }
        if let Some(pre) = &mut self.pre {
            pre.push_str(t);
            return;
        }
        // 공백 여러 개는 하나로 (브라우저와 같게)
        let mut s = String::with_capacity(t.len());
        let mut prev_space = self.para.last().map_or(true, |i| match i {
            Inline::Text(x, _) => x.ends_with(' '),
            _ => true,
        });
        for c in t.chars() {
            if c.is_whitespace() && c != '\u{a0}' {
                if !prev_space {
                    s.push(' ');
                }
                prev_space = true;
            } else {
                s.push(c);
                prev_space = false;
            }
        }
        if s.is_empty() {
            return;
        }
        if self.para.is_empty() && s.trim().is_empty() {
            return;
        }
        self.ensure_sink();
        let st = self.style();
        match self.para.last_mut() {
            Some(Inline::Text(prev, ps)) if *ps == st => prev.push_str(&s),
            _ => self.para.push(Inline::Text(s, st)),
        }
    }

    fn close_frame(&mut self) {
        self.flush();
        let Some(f) = self.stack.pop() else { return };
        if self.stack.is_empty() {
            self.stack.push(f);
            return;
        }
        match f {
            Frame::Root(_) => {}
            Frame::Quote(b) => self.sink().push(Block::Quote(b)),
            Frame::List { ordered, items } => {
                if !items.is_empty() {
                    self.sink().push(Block::List { ordered, items })
                }
            }
            Frame::Item(b) => match self.stack.last_mut() {
                Some(Frame::List { items, .. }) => items.push(b),
                _ => self.sink().extend(b),
            },
            Frame::Table { rows, header_rows } => {
                if !rows.is_empty() {
                    self.sink().push(Block::Table { rows, header_rows, widths: vec![] })
                }
            }
            Frame::Row(cells, header) => {
                if let Some(Frame::Table { rows, header_rows }) = self.stack.last_mut() {
                    if header && *header_rows == rows.len() {
                        *header_rows += 1;
                    }
                    if !cells.is_empty() {
                        rows.push(cells);
                    }
                }
            }
            Frame::Cell(c) => {
                // <th>의 굵은 글씨는 칸이 닫히면 끝난다 (</th>가 빠져도)
                self.pop_style("th");
                match self.stack.last_mut() {
                Some(Frame::Row(cells, _)) => cells.push(c),
                _ => self.sink().extend(c.blocks),
                }
            }
        }
    }

    /// `pred`에 맞는 틀이 열려 있으면 거기까지 닫는다
    fn close_until(&mut self, pred: impl Fn(&Frame) -> bool, stop: impl Fn(&Frame) -> bool) -> bool {
        let Some(pos) = self.stack.iter().rposition(|f| pred(f) || stop(f)) else { return false };
        if !pred(&self.stack[pos]) || pos == 0 {
            return false;
        }
        while self.stack.len() > pos {
            self.close_frame();
        }
        true
    }

    fn open(&mut self, name: &str, attrs: &[(String, String)], self_close: bool) {
        let css_attrs = self.with_css(name, attrs);
        let attrs = css_attrs.as_slice();
        let attr = |k: &str| attrs.iter().find(|(n, _)| n == k).map(|(_, v)| v.as_str());
        if name == "body" {
            // </head>가 빠진 HTML에서도 본문은 읽는다
            self.skip = 0;
        }
        if self.skip > 0 {
            if !self_close && is_skipped(name) {
                self.skip += 1;
            }
            return;
        }
        if is_skipped(name) {
            if !self_close {
                self.skip = 1;
            }
            return;
        }
        let is_list = |f: &Frame| matches!(f, Frame::List { .. });
        let is_table = |f: &Frame| matches!(f, Frame::Table { .. });
        match name {
            "br" => {
                self.ensure_sink();
                self.para.push(Inline::Break);
            }
            "hr" => self.push_block(Block::Rule),
            "img" | "image" => {
                let src = attr("src").or_else(|| attr("href")).unwrap_or("");
                let img = (self.resolve)(src).and_then(|b| self.doc.add_image(b));
                if let Some(file) = img {
                    let w = attr("width").and_then(|w| w.trim_end_matches("px").parse::<f32>().ok()).map(|w| w * 0.75);
                    let h = attr("height").and_then(|w| w.trim_end_matches("px").parse::<f32>().ok()).map(|w| w * 0.75);
                    self.ensure_sink();
                    self.para.push(Inline::Image(Image { file, width: w, height: h.filter(|_| w.is_some()) }));
                } else if let Some(alt) = attr("alt").filter(|a| !a.trim().is_empty()) {
                    self.text(&format!("[{alt}]"));
                }
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.flush();
                self.heading = Some(name.as_bytes()[1] - b'0');
                self.align = align_of(attrs);
                self.block_style(name, attrs);
            }
            "p" | "div" | "section" | "article" | "header" | "footer" | "main" | "aside" | "nav" | "figure"
            | "figcaption" | "dt" | "dd" | "address" | "center" | "caption" | "body" => {
                self.flush();
                self.align = if name == "center" { Align::Center } else { align_of(attrs) };
                self.block_style(name, attrs);
            }
            "pre" => {
                self.flush();
                self.pre = Some(String::new());
            }
            "blockquote" => {
                self.flush();
                self.stack.push(Frame::Quote(Vec::new()));
            }
            "ul" | "ol" | "dl" | "menu" => {
                self.flush();
                self.ensure_sink();
                self.stack.push(Frame::List { ordered: name == "ol", items: Vec::new() });
            }
            "li" => {
                // 앞 항목이 안 닫혔으면 닫는다
                self.close_until(|f| matches!(f, Frame::Item(_)), is_list);
                if !matches!(self.stack.last(), Some(Frame::List { .. })) {
                    self.flush();
                    self.stack.push(Frame::List { ordered: false, items: Vec::new() });
                }
                self.stack.push(Frame::Item(Vec::new()));
            }
            "table" => {
                self.flush();
                self.ensure_sink();
                self.stack.push(Frame::Table { rows: Vec::new(), header_rows: 0 });
            }
            "tr" => {
                self.close_until(|f| matches!(f, Frame::Row(..)), is_table);
                if !matches!(self.stack.last(), Some(Frame::Table { .. })) {
                    self.flush();
                    self.ensure_sink();
                    self.stack.push(Frame::Table { rows: Vec::new(), header_rows: 0 });
                }
                let in_head = attrs.iter().any(|(k, v)| k == "data-fconv-head" && v == "1");
                self.stack.push(Frame::Row(Vec::new(), in_head));
            }
            "td" | "th" => {
                self.close_until(|f| matches!(f, Frame::Cell(_)), |f| is_table(f) || matches!(f, Frame::Row(..)));
                if !matches!(self.stack.last(), Some(Frame::Row(..))) {
                    self.flush();
                    self.ensure_sink();
                    if !matches!(self.stack.last(), Some(Frame::Row(..))) {
                        self.stack.push(Frame::Row(Vec::new(), false));
                    }
                }
                if name == "th" {
                    if let Some(Frame::Row(cells, h)) = self.stack.last_mut() {
                        if cells.is_empty() {
                            *h = true;
                        }
                    }
                }
                let n = |k: &str| attr(k).and_then(|v| v.trim().parse::<usize>().ok()).unwrap_or(1).clamp(1, 1000);
                let fill = style_prop(attrs, "background-color")
                    .or_else(|| style_prop(attrs, "background"))
                    .and_then(|c| css_color(&c))
                    .or_else(|| attr("bgcolor").and_then(css_color));
                self.stack.push(Frame::Cell(Cell { blocks: vec![], colspan: n("colspan"), rowspan: n("rowspan"), fill, ..Default::default() }));
                if name == "th" {
                    self.push_style(name, |s| s.bold = true);
                }
            }
            _ => {
                if let Some(f) = inline_style(name, attrs) {
                    self.push_style(name, f);
                    if self_close {
                        self.pop_style(name);
                    }
                }
            }
        }
    }

    /// 문단 같은 블록 요소의 CSS 글자 모양 (안의 글자가 물려받는다)
    fn block_style(&mut self, name: &str, attrs: &[(String, String)]) {
        if has_text_props(attrs) {
            if let Some(f) = inline_style("span", attrs) {
                self.push_style(name, f);
            }
        }
    }

    fn push_style(&mut self, name: &str, f: impl FnOnce(&mut Style)) {
        let mut s = self.style();
        f(&mut s);
        self.styles.push((name.to_string(), s));
    }

    fn pop_style(&mut self, name: &str) {
        if let Some(p) = self.styles.iter().rposition(|(n, _)| n == name) {
            self.styles.truncate(p);
        }
    }

    fn close(&mut self, name: &str) {
        if self.skip > 0 {
            if is_skipped(name) {
                self.skip -= 1;
            }
            return;
        }
        match name {
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                self.flush();
                self.heading = None;
                self.align = Align::Left;
                self.pop_style(name);
            }
            "p" | "div" | "section" | "article" | "header" | "footer" | "main" | "aside" | "nav" | "figure"
            | "figcaption" | "dt" | "dd" | "address" | "center" | "caption" => {
                self.flush();
                self.align = Align::Left;
                self.pop_style(name);
            }
            "pre" => {
                if let Some(code) = self.pre.take() {
                    let code = code.strip_prefix('\n').unwrap_or(&code).trim_end().to_string();
                    self.push_block(Block::Code(code));
                }
            }
            "blockquote" => {
                self.close_until(|f| matches!(f, Frame::Quote(_)), |_| false);
            }
            "ul" | "ol" | "dl" | "menu" => {
                self.close_until(|f| matches!(f, Frame::List { .. }), |f| matches!(f, Frame::Table { .. }));
            }
            "li" => {
                self.close_until(|f| matches!(f, Frame::Item(_)), |f| matches!(f, Frame::List { .. }));
            }
            "table" => {
                self.close_until(|f| matches!(f, Frame::Table { .. }), |_| false);
            }
            "tr" => {
                self.close_until(|f| matches!(f, Frame::Row(..)), |f| matches!(f, Frame::Table { .. }));
            }
            "td" | "th" => {
                self.close_until(|f| matches!(f, Frame::Cell(_)), |f| matches!(f, Frame::Row(..)));
            }
            _ => self.pop_style(name),
        }
    }
}

fn is_skipped(name: &str) -> bool {
    matches!(
        name,
        "script" | "style" | "head" | "title" | "noscript" | "template" | "svg" | "math" | "iframe" | "object"
            | "select" | "textarea" | "button" | "nav-skip"
    )
}

/// style="a: b; c: d"에서 속성 하나
fn style_prop(attrs: &[(String, String)], prop: &str) -> Option<String> {
    let style = attrs.iter().find(|(k, _)| k == "style")?.1.as_str();
    // 뒤에 적힌 것이 이긴다 (CSS 규칙 뒤에 style 속성을 붙여 두었다)
    style.split(';').rev().find_map(|decl| {
        let (k, v) = decl.split_once(':')?;
        (k.trim().eq_ignore_ascii_case(prop)).then(|| v.trim().trim_end_matches("!important").trim().to_ascii_lowercase())
    })
}

fn align_of(attrs: &[(String, String)]) -> Align {
    let v = style_prop(attrs, "text-align")
        .or_else(|| attrs.iter().find(|(k, _)| k == "align").map(|(_, v)| v.to_ascii_lowercase()));
    match v.as_deref() {
        Some("center") => Align::Center,
        Some("right") | Some("end") => Align::Right,
        Some("justify") => Align::Justify,
        _ => Align::Left,
    }
}

fn css_color(v: &str) -> Option<[u8; 3]> {
    let v = v.trim().to_ascii_lowercase();
    if let Some(h) = v.strip_prefix('#') {
        if h.len() == 3 {
            let e: String = h.chars().flat_map(|c| [c, c]).collect();
            return hex_color(&e);
        }
        return hex_color(h);
    }
    if let Some(inner) = v.strip_prefix("rgb(").or_else(|| v.strip_prefix("rgba(")) {
        let n: Vec<u8> =
            inner.trim_end_matches(')').split(',').take(3).filter_map(|x| x.trim().parse::<f32>().ok()).map(|x| x as u8).collect();
        return (n.len() == 3).then(|| [n[0], n[1], n[2]]);
    }
    Some(match v.as_str() {
        "black" => [0, 0, 0],
        "white" => [255, 255, 255],
        "red" => [255, 0, 0],
        "green" => [0, 128, 0],
        "blue" => [0, 0, 255],
        "gray" | "grey" => [128, 128, 128],
        "silver" => [192, 192, 192],
        "yellow" => [255, 255, 0],
        "orange" => [255, 165, 0],
        "purple" => [128, 0, 128],
        "navy" => [0, 0, 128],
        "teal" => [0, 128, 128],
        "maroon" => [128, 0, 0],
        _ => return None,
    })
}

/// 글자 모양을 바꾸는 태그면 그 바꾸는 방법을 돌려준다
fn inline_style(name: &str, attrs: &[(String, String)]) -> Option<Box<dyn FnOnce(&mut Style)>> {
    let href = attrs.iter().find(|(k, _)| k == "href").map(|(_, v)| v.clone());
    let color = style_prop(attrs, "color").and_then(|c| css_color(&c));
    let weight = style_prop(attrs, "font-weight");
    let fstyle = style_prop(attrs, "font-style");
    let deco = style_prop(attrs, "text-decoration").or_else(|| style_prop(attrs, "text-decoration-line"));
    let size = style_prop(attrs, "font-size");
    let bg = style_prop(attrs, "background-color").and_then(|c| css_color(&c));
    let family = attrs.iter().find(|(k, _)| k == "style").and_then(|(_, st)| {
        // 글꼴 이름은 대소문자를 살려야 해서 style_prop(소문자로 바꿈)을 쓰지 않는다
        st.split(';').rev().find_map(|d| {
            let (k, v) = d.split_once(':')?;
            k.trim().eq_ignore_ascii_case("font-family").then(|| v.trim().to_string())
        })
    });
    let generic = move |s: &mut Style| {
        if let Some(c) = color {
            s.color = Some(c);
        }
        if let Some(w) = &weight {
            s.bold = w == "bold" || w == "bolder" || w.parse::<u32>().is_ok_and(|n| n >= 600);
        }
        if let Some(f) = &family {
            // 첫 글꼴 이름만 (serif 같은 일반 이름은 버린다)
            let first = f.split(',').next().unwrap_or("").trim().trim_matches(['"', '\'']).to_string();
            if !first.is_empty() && !matches!(first.as_str(), "serif" | "sans-serif" | "monospace" | "inherit" | "initial" | "cursive" | "fantasy" | "system-ui") {
                s.font = Some(first);
            }
        }
        if let Some(f) = &fstyle {
            s.italic = f == "italic" || f == "oblique";
        }
        if let Some(d) = &deco {
            s.underline |= d.contains("underline");
            s.strike |= d.contains("line-through");
        }
        if let Some(z) = size.as_deref().and_then(|v| css_size(v, s.size.unwrap_or(10.5))) {
            s.size = Some(z);
        }
        if let Some(b) = bg {
            s.highlight = Some(b);
        }
    };
    let f: Box<dyn FnOnce(&mut Style)> = match name {
        "b" | "strong" => Box::new(move |s| {
            s.bold = true;
            generic(s)
        }),
        "i" | "em" | "cite" | "dfn" | "var" => Box::new(move |s| {
            s.italic = true;
            generic(s)
        }),
        "u" | "ins" => Box::new(move |s| {
            s.underline = true;
            generic(s)
        }),
        "s" | "strike" | "del" => Box::new(move |s| {
            s.strike = true;
            generic(s)
        }),
        "code" | "kbd" | "tt" | "samp" => Box::new(move |s| {
            s.mono = true;
            generic(s)
        }),
        "sup" => Box::new(move |s| {
            s.sup = true;
            generic(s)
        }),
        "sub" => Box::new(move |s| {
            s.sub = true;
            generic(s)
        }),
        "mark" => Box::new(move |s| {
            s.highlight = Some([255, 240, 120]);
            generic(s)
        }),
        "a" => Box::new(move |s| {
            if href.is_some() {
                s.link = href;
            }
            generic(s)
        }),
        "small" => Box::new(move |s| {
            s.size = Some(s.size.unwrap_or(10.5) * 0.85);
            generic(s)
        }),
        "big" => Box::new(move |s| {
            s.size = Some(s.size.unwrap_or(10.5) * 1.2);
            generic(s)
        }),
        "span" | "font" | "label" | "abbr" | "q" | "time" | "bdi" | "bdo" => {
            let fcolor = attrs.iter().find(|(k, _)| k == "color").and_then(|(_, v)| css_color(v));
            Box::new(move |s| {
                if let Some(c) = fcolor {
                    s.color = Some(c);
                }
                generic(s)
            })
        }
        _ => return None,
    };
    Some(f)
}

/// HTML 문자열을 문서에 덧붙인다 (EPUB은 장마다 불러서 이어 붙인다)
pub fn append(doc: &mut Document, html: &str, resolve: &Resolver) {
    let mut b = Builder {
        doc,
        resolve,
        stack: vec![Frame::Root(Vec::new())],
        styles: Vec::new(),
        para: Vec::new(),
        heading: None,
        align: Align::Left,
        pre: None,
        skip: 0,
        css: Vec::new(),
    };
    let toks = tokenize(html);
    // CSS 먼저 모은다: <style> 안 글과 <link rel="stylesheet" href="…">
    let mut in_style = false;
    let mut css = String::new();
    for t in &toks {
        match t {
            Tok::Open(n, _, sc) if n == "style" => in_style = !sc,
            Tok::Close(n) if n == "style" => in_style = false,
            Tok::Text(x) if in_style => css.push_str(x),
            Tok::Open(n, a, _) if n == "link" => {
                let get = |k: &str| a.iter().find(|(x, _)| x == k).map(|(_, v)| v.as_str());
                if get("rel").is_some_and(|r| r.to_ascii_lowercase().contains("stylesheet")) {
                    if let Some(bytes) = get("href").and_then(|h| (b.resolve)(h)) {
                        if bytes.len() < 2_000_000 {
                            css.push_str(&String::from_utf8_lossy(&bytes));
                            css.push('\n');
                        }
                    }
                }
            }
            _ => {}
        }
    }
    parse_css(&css, &mut b.css);
    // <thead> 안의 줄은 머리글 줄로 표시해 둔다
    let mut in_head = false;
    let mut it = toks.into_iter();
    while let Some(t) = it.next() {
        match t {
            // <math>…</math>: 토큰들을 XML로 다시 엮어 MathML로 읽는다
            Tok::Open(name, attrs, false) if name == "math" && b.skip == 0 => {
                let mut xml = String::new();
                xml_tag(&mut xml, &name, &attrs, false);
                let mut depth = 1;
                for t in it.by_ref() {
                    match t {
                        Tok::Open(n, a, sc) => {
                            xml_tag(&mut xml, &n, &a, sc);
                            depth += usize::from(!sc && n == "math");
                        }
                        Tok::Close(n) => {
                            xml.push_str(&format!("</{n}>"));
                            if n == "math" {
                                depth -= 1;
                                if depth == 0 {
                                    break;
                                }
                            }
                        }
                        Tok::Text(x) => xml.push_str(&xml_escape(&x)),
                    }
                }
                b.math(&xml, attrs.iter().any(|(k, v)| k == "display" && v == "block"));
            }
            Tok::Open(name, mut attrs, sc) => {
                if name == "thead" {
                    in_head = true;
                    continue;
                }
                if name == "tr" && in_head {
                    attrs.push(("data-fconv-head".into(), "1".into()));
                }
                b.open(&name, &attrs, sc);
                if sc && !matches!(name.as_str(), "br" | "hr" | "img" | "image") {
                    b.close(&name);
                }
            }
            Tok::Close(name) => {
                if name == "thead" {
                    in_head = false;
                    continue;
                }
                b.close(&name);
            }
            Tok::Text(s) => b.text(&s),
        }
    }
    if let Some(code) = b.pre.take() {
        b.push_block(Block::Code(code));
    }
    while b.stack.len() > 1 {
        b.close_frame();
    }
    b.flush();
    let Some(Frame::Root(blocks)) = b.stack.pop() else { return };
    b.doc.blocks.extend(blocks);
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn xml_tag(out: &mut String, name: &str, attrs: &[(String, String)], self_close: bool) {
    out.push('<');
    out.push_str(name);
    for (k, v) in attrs {
        // 이름에 이상한 글자가 있는 속성은 버린다 (XML로 못 읽게 되므로)
        if !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':')) && !k.contains("xmlns") {
            out.push_str(&format!(" {k}=\"{}\"", xml_escape(v)));
        }
    }
    out.push_str(if self_close { "/>" } else { ">" });
}

/// 웹 문서의 <title>
pub fn title_of(html: &str) -> Option<String> {
    let lower = html.to_ascii_lowercase();
    let s = lower.find("<title")?;
    let s = s + lower[s..].find('>')? + 1;
    let e = s + lower[s..].find("</title")?;
    let t = decode_entities(html[s..e].trim());
    (!t.is_empty()).then_some(t)
}

/// data:image/png;base64,... 주소 → 바이트
pub fn data_url(src: &str) -> Option<Vec<u8>> {
    let rest = src.strip_prefix("data:")?;
    let (meta, data) = rest.split_once(',')?;
    if !meta.ends_with(";base64") {
        return Some(decode_entities(data).into_bytes());
    }
    let mut out = Vec::with_capacity(data.len() * 3 / 4);
    let mut acc = 0u32;
    let mut bits = 0;
    for c in data.bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => continue,
        } as u32;
        acc = (acc << 6) | v;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

/// %20 같은 주소 인코딩 풀기
pub fn url_decode(s: &str) -> String {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' && i + 2 < b.len() {
            let hex = std::str::from_utf8(&b[i + 1..i + 3]).ok();
            if let Some(v) = hex.and_then(|h| u8::from_str_radix(h, 16).ok()) {
                out.push(v);
                i += 3;
                continue;
            }
        }
        out.push(b[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(html: &str) -> Vec<Block> {
        let mut d = Document::default();
        append(&mut d, html, &|_| None);
        d.blocks
    }

    #[test]
    fn structure() {
        let b = parse(
            "<html><head><title>T</title><style>p{color:red}</style></head><body>\
             <h1>제목</h1><p>가 <b>굵게</b> &amp; <i>기울임</i></p>\
             <ul><li>하나<li>둘</ul><table><tr><th>A<th>B<tr><td>1<td>2</table><p>끝",
        );
        assert!(matches!(&b[0], Block::Heading(1, _)));
        assert!(matches!(&b[1], Block::Para(p) if p.inlines.len() == 4));
        assert!(matches!(&b[2], Block::List { items, .. } if items.len() == 2));
        assert!(matches!(&b[3], Block::Table { rows, header_rows: 1, .. } if rows.len() == 2 && rows[1].len() == 2));
        assert!(matches!(&b[4], Block::Para(_)));
        assert_eq!(b.len(), 5);
    }

    #[test]
    fn css_rules() {
        let b = parse(
            "<style>/* x */ .red, h2 { color: #f00 } p.big { font-size: 2em; text-align: center } \
             div p { color: blue } @media print { p { color: green } }</style>\
             <h2>제목</h2><p class=\"big\">큰 <span class=\"red\">빨강</span></p><p style=\"color: #00f\">파랑</p>",
        );
        assert!(matches!(&b[0], Block::Heading(2, v) if matches!(&v[0], Inline::Text(_, s) if s.color == Some([255, 0, 0]))));
        let Block::Para(p) = &b[1] else { panic!() };
        assert_eq!(p.align, Align::Center);
        assert!(matches!(&p.inlines[0], Inline::Text(_, s) if s.size == Some(21.0) && s.color.is_none()));
        assert!(matches!(&p.inlines[1], Inline::Text(_, s) if s.color == Some([255, 0, 0])));
        assert!(matches!(&b[2], Block::Para(p) if matches!(&p.inlines[0], Inline::Text(_, s) if s.color == Some([0, 0, 255]))));
    }

    #[test]
    fn mathml_inline() {
        let b = parse("<p>근: <math display=\"block\"><mfrac><mi>a</mi><mn>2</mn></mfrac></math> 끝</p>");
        let has_math = b.iter().any(|x| matches!(x, Block::Para(p) if p.inlines.iter().any(|i| matches!(i, Inline::Math { display: true, .. }))));
        assert!(has_math, "{b:?}");
    }

    #[test]
    fn script_ignored() {
        let b = parse("<p>a<script>if (a < b) { x() }</script>b</p>");
        assert!(matches!(&b[0], Block::Para(p) if matches!(&p.inlines[0], Inline::Text(t, _) if t == "ab")));
    }

    #[test]
    fn entities_and_data() {
        assert_eq!(decode_entities("a&lt;b&#44;&#x41;&unknown;"), "a<b,A&unknown;");
        assert_eq!(data_url("data:text/plain;base64,QUJD").unwrap(), b"ABC");
        assert_eq!(url_decode("a%20b%ED%95%9C"), "a b한");
    }
}
