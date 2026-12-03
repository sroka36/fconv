//! RTF(서식 있는 텍스트) → 문서 모델.
//! RTF는 `{\rtf1 {\b 굵게} 보통\par}`처럼 중괄호 묶음과 `\명령어`로 된 글이다.
//! 한글은 `\'b0\'a1`(CP949 바이트)이나 `䐃2?`(유니코드) 꼴로 들어 있다.

use std::collections::HashMap;

use anyhow::{Result, bail};

use super::{Align, Block, Cell, Document, Field, HeaderFooter, Image, Inline, PageSetup, Para, Style, drop_empty};

#[derive(Clone)]
struct State {
    style: Style,
    font: i32,
    /// 이 묶음을 통째로 버릴지 (글꼴표, 머리글 등)
    skip: bool,
    /// \uN 뒤에 건너뛸 대체 글자 수
    uc: usize,
    dest: Dest,
    /// 목록 번호·글머리 기호 묶음(\pntext, \listtext) 안인지
    label: bool,
    /// 표 안 문단인지 (\intbl)
    in_tbl: bool,
}

/// RTF 수식 묶음 이름(앞의 m을 뗀 것) = Word 수식 XML(OMML) 요소 이름
const MATH_ELEMS: &[&str] = &[
    "oMath", "oMathPara", "r", "f", "fPr", "num", "den", "sSup", "sSupPr", "sSub", "sSubPr", "sSubSup", "sSubSupPr", "sup",
    "sub", "e", "d", "dPr", "begChr", "endChr", "sepChr", "nary", "naryPr", "chr", "limLoc", "subHide", "supHide", "rad",
    "radPr", "deg", "degHide", "func", "fName", "funcPr", "acc", "accPr", "bar", "barPr", "pos", "m", "mPr", "mr",
    "groupChr", "groupChrPr", "limLow", "limLowPr", "limUpp", "limUppPr", "lim", "eqArr", "eqArrPr", "box", "borderBox",
    "sPre", "sPrePr", "type", "ctrlPr", "phant",
];

/// 값을 글자로 갖는 속성 요소 ({\mbegChr [} → <m:begChr m:val="["/>)
fn math_value_prop(n: &str) -> bool {
    matches!(n, "begChr" | "endChr" | "sepChr" | "chr" | "limLoc" | "subHide" | "supHide" | "degHide" | "pos" | "type")
}

fn xml_esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

#[derive(Clone, Copy, PartialEq)]
enum Dest {
    Normal,
    FontTable,
    ColorTable,
    Pict,
    /// 필드 명령({\*\fldinst PAGE}) 글자를 모으는 중
    FieldInst,
}

/// 본문 대신 다른 곳(머리글·바닥글·각주)에 쌓는 중인 묶음
#[derive(Clone, Copy, PartialEq)]
enum Side {
    Header,
    HeaderFirst,
    Footer,
    FooterFirst,
    Note,
}

/// 표 만들기: 지금 줄의 칸들, 지금 칸의 블록들, 칸 정의(오른쪽 끝 위치, 가로 병합, 세로 병합)
#[derive(Default)]
struct Table {
    rows: Vec<Vec<RawCell>>,
    row: Vec<RawCell>,
    cell: Vec<Block>,
    /// \cellx 정의들 (오른쪽 끝 twip, 가로 병합 이어짐, 세로 병합 Some(시작?))
    defs: Vec<(i32, bool, Option<bool>)>,
    pending: (bool, Option<bool>),
    header_row: bool,
    header_rows: usize,
}

struct RawCell {
    blocks: Vec<Block>,
    hmerge: bool,
    vmerge: Option<bool>,
    right: i32,
}

pub fn read(data: &[u8], title: &str) -> Result<Document> {
    if !data.starts_with(b"{\\rtf") {
        bail!("RTF 파일이 아닙니다");
    }
    let mut doc = Document { title: title.into(), ..Default::default() };
    let mut p = Parser {
        data,
        i: 0,
        st: State { style: Style::default(), font: -1, skip: false, uc: 1, dest: Dest::Normal, label: false, in_tbl: false },
        stack: Vec::new(),
        bytes: Vec::new(),
        codepage: 1252,
        font_cp: HashMap::new(),
        font_names: HashMap::new(),
        font_entry: (-1, None, String::new()),
        colors: Vec::new(),
        color_cur: [0; 3],
        color_set: false,
        para: Vec::new(),
        align: Align::Left,
        pict: (String::new(), false, None, None),
        blocks: Vec::new(),
        skip_chars: 0,
        table: Table::default(),
        side: None,
        field_inst: String::new(),
        field: None,
        page: PageSetup { width: 612.0, height: 792.0, margin: [72.0, 90.0, 72.0, 90.0] },
        math: None,
        math_stack: Vec::new(),
        math_val: String::new(),
        sec: None,
        sec_pending: false,
        sec_prev: None,
        sec_first: None,
        sec_continuous: false,
    };
    p.run(&mut doc);
    p.flush_para();
    p.flush_table();
    doc.blocks = std::mem::take(&mut p.blocks);
    doc.page = p.sec_first.or(p.sec).unwrap_or(p.page);
    Ok(doc)
}

struct Parser<'a> {
    data: &'a [u8],
    i: usize,
    st: State,
    stack: Vec<State>,
    /// \'hh 로 들어온 바이트들 (모았다가 코드 페이지로 한꺼번에 풀기)
    bytes: Vec<u8>,
    codepage: u32,
    font_cp: HashMap<i32, u32>,
    font_names: HashMap<i32, String>,
    font_entry: (i32, Option<u32>, String),
    colors: Vec<Option<[u8; 3]>>,
    color_cur: [u8; 3],
    color_set: bool,
    para: Vec<Inline>,
    align: Align,
    /// 그림: (16진수 글자, PNG/JPEG인지, 폭, 높이)
    pict: (String, bool, Option<f32>, Option<f32>),
    blocks: Vec<Block>,
    skip_chars: usize,
    table: Table,
    /// 머리글·각주 묶음 안이면: (종류, 그 묶음의 깊이, 본문 블록·문단 보관)
    side: Option<(Side, usize, Vec<Block>, Vec<Inline>, Align, Table)>,
    field_inst: String,
    /// 결과 부분({\fldrslt …})에 쓸 것: 쪽 번호 필드나 링크 주소
    field: Option<FieldUse>,
    page: PageSetup,
    /// 수식을 OMML XML 글로 다시 짜는 중: (XML, {\mmath 묶음 깊이}, 따로 한 줄 수식인지)
    math: Option<(String, usize, bool)>,
    /// 열려 있는 수식 요소들: (OMML 이름, 그 묶음 깊이)
    math_stack: Vec<(&'static str, usize)>,
    /// 값 속성({\mbegChr [})의 글자
    math_val: String,
    /// 지금 구역의 쪽 설정 (\sectd 뒤 \pgwsxn 같은 명령으로 정한다)
    sec: Option<PageSetup>,
    /// \sect가 나와 다음 문단 앞에 구역 나눔을 넣어야 하는지
    sec_pending: bool,
    sec_prev: Option<PageSetup>,
    /// 첫 구역의 쪽 설정 (문서 전체 쪽 크기가 된다)
    sec_first: Option<PageSetup>,
    /// 쪽을 넘기지 않는 구역 나눔(\sbknone)
    sec_continuous: bool,
}

enum FieldUse {
    Auto(Field),
    Link(String),
}

fn decode(bytes: &[u8], cp: u32) -> String {
    let enc = match cp {
        949 => encoding_rs::EUC_KR,
        932 => encoding_rs::SHIFT_JIS,
        936 => encoding_rs::GBK,
        950 => encoding_rs::BIG5,
        1250 => encoding_rs::WINDOWS_1250,
        1251 => encoding_rs::WINDOWS_1251,
        1253 => encoding_rs::WINDOWS_1253,
        1254 => encoding_rs::WINDOWS_1254,
        1255 => encoding_rs::WINDOWS_1255,
        1256 => encoding_rs::WINDOWS_1256,
        1257 => encoding_rs::WINDOWS_1257,
        1258 => encoding_rs::WINDOWS_1258,
        874 => encoding_rs::WINDOWS_874,
        65001 => encoding_rs::UTF_8,
        _ => encoding_rs::WINDOWS_1252,
    };
    enc.decode(bytes).0.into_owned()
}

/// \fcharsetN → 코드 페이지
fn charset_cp(cs: i32) -> Option<u32> {
    Some(match cs {
        0 => 1252,
        128 => 932,
        129 | 130 => 949,
        134 => 936,
        136 => 950,
        161 => 1253,
        162 => 1254,
        177 => 1255,
        178 => 1256,
        186 => 1257,
        204 => 1251,
        222 => 874,
        238 => 1250,
        _ => return None,
    })
}

impl Parser<'_> {
    fn cp(&self) -> u32 {
        self.font_cp.get(&self.st.font).copied().unwrap_or(self.codepage)
    }

    fn flush_bytes(&mut self) {
        if self.bytes.is_empty() {
            return;
        }
        let b = std::mem::take(&mut self.bytes);
        let s = decode(&b, self.cp());
        self.text(&s);
    }

    fn text(&mut self, s: &str) {
        if s.is_empty() {
            return;
        }
        match self.st.dest {
            Dest::FontTable => {
                // {\*\panose …} 같은 곁가지 묶음의 글자는 이름이 아니다
                if self.st.skip {
                    return;
                }
                // 글꼴 이름은 ';'로 끝난다
                for ch in s.chars() {
                    if ch == ';' {
                        self.commit_font();
                    } else {
                        self.font_entry.2.push(ch);
                    }
                }
                return;
            }
            Dest::Pict => {
                // {\*\picprop …} 같은 곁가지 묶음의 글자는 그림 데이터가 아니다
                if !self.st.skip {
                    self.pict.0.push_str(s);
                }
                return;
            }
            Dest::FieldInst => {
                self.field_inst.push_str(s);
                return;
            }
            Dest::ColorTable => {
                if s.contains(';') {
                    self.colors.push(self.color_set.then_some(self.color_cur));
                    self.color_cur = [0; 3];
                    self.color_set = false;
                }
                return;
            }
            Dest::Normal => {}
        }
        if self.st.skip {
            return;
        }
        if let Some((buf, _, _)) = &mut self.math {
            match self.math_stack.last().map(|m| m.0) {
                Some("r") => {
                    buf.push_str("<m:t>");
                    buf.push_str(&xml_esc(s));
                    buf.push_str("</m:t>");
                }
                Some(n) if math_value_prop(n) => self.math_val.push_str(s),
                _ => {}
            }
            return;
        }
        // 글머리 기호는 Wingdings·Symbol 글꼴의 글자라 그대로 쓰면 엉뚱한 글자가 된다
        let sym = self.st.label
            && self.st.style.font.as_deref().is_some_and(|f| f.contains("Wingdings") || f.contains("Symbol"));
        let mapped: String;
        let s = if sym {
            mapped = s.chars().map(|c| if c.is_whitespace() || c == '\u{a0}' { c } else { '•' }).collect();
            mapped.as_str()
        } else {
            s
        };
        let mut st = self.st.style.clone();
        if sym {
            // 기호 글꼴을 그대로 두면 공백까지 엉뚱한 모양(·)으로 찍힌다
            st.font = None;
        }
        match self.para.last_mut() {
            Some(Inline::Text(prev, ps)) if *ps == st => prev.push_str(s),
            _ => self.para.push(Inline::Text(s.to_string(), st)),
        }
    }

    fn flush_para(&mut self) {
        self.flush_bytes();
        let inl = std::mem::take(&mut self.para);
        let b = Block::Para(Para { inlines: inl, align: self.align, indent: 0.0 });
        if self.sec_pending && self.side.is_none() {
            self.sec_pending = false;
            self.flush_table();
            let next = self.sec.unwrap_or(self.page);
            if Some(next) != self.sec_prev {
                self.blocks.push(Block::Section(next));
            } else if !self.sec_continuous {
                self.blocks.push(Block::PageBreak);
            }
        }
        if self.st.in_tbl {
            self.table.cell.push(b);
        } else {
            self.flush_table();
            self.blocks.push(b);
        }
    }

    /// \cell: 지금 칸을 닫는다
    fn end_cell(&mut self) {
        self.flush_bytes();
        if !self.para.is_empty() || self.table.cell.is_empty() {
            let inl = std::mem::take(&mut self.para);
            self.table.cell.push(Block::Para(Para { inlines: inl, align: self.align, indent: 0.0 }));
        }
        let t = &mut self.table;
        let col = t.row.len();
        let def = t.defs.get(col).copied().unwrap_or((0, false, None));
        t.row.push(RawCell { blocks: std::mem::take(&mut t.cell), hmerge: def.1, vmerge: def.2, right: def.0 });
    }

    /// \row: 지금 줄을 표에 넣는다
    fn end_row(&mut self) {
        if !self.para.is_empty() {
            self.end_cell();
        }
        let t = &mut self.table;
        if t.row.is_empty() {
            return;
        }
        if t.header_row && t.header_rows == t.rows.len() {
            t.header_rows += 1;
        }
        let row = std::mem::take(&mut t.row);
        t.rows.push(row);
    }

    /// 모은 표를 블록으로 내보낸다 (가로·세로 병합을 colspan·rowspan으로)
    fn flush_table(&mut self) {
        if !self.table.row.is_empty() {
            self.end_row();
        }
        let t = std::mem::take(&mut self.table);
        if t.rows.is_empty() {
            return;
        }
        // 열 경계: 모든 줄의 칸 오른쪽 끝 위치를 모은 것. 가로로 합친 칸은 넓은 칸 하나로 적혀
        // 있으므로(경계 두 개에 걸침), 칸이 어느 경계부터 어느 경계까지 덮는지로 열 번호와 colspan을 정한다.
        let positioned = t.rows.iter().flatten().all(|c| c.right > 0);
        let mut bounds: Vec<i32> = if positioned { t.rows.iter().flatten().map(|c| c.right).collect() } else { Vec::new() };
        bounds.sort_unstable();
        // 거의 같은 위치(1pt 미만 차이)는 한 경계로
        bounds.dedup_by(|b, a| *b - *a < 20);
        let span = |left: i32, right: i32, idx: usize| -> (usize, usize) {
            if bounds.is_empty() {
                return (idx, 1);
            }
            let start = bounds.iter().position(|b| *b > left + 10).unwrap_or(bounds.len() - 1);
            let end = bounds.iter().position(|b| *b >= right - 10).unwrap_or(bounds.len() - 1).max(start);
            (start, end - start + 1)
        };
        // 줄마다 (시작 열, 덮는 열 수)
        let placed: Vec<Vec<(usize, usize)>> = t
            .rows
            .iter()
            .map(|raw| {
                let mut left = 0;
                raw.iter()
                    .enumerate()
                    .map(|(i, c)| {
                        let p = span(left, c.right, i);
                        left = c.right;
                        p
                    })
                    .collect()
            })
            .collect();
        let mut widths = Vec::new();
        let mut prev = 0;
        for b in &bounds {
            widths.push((*b - prev) as f32);
            prev = *b;
        }
        let mut rows: Vec<Vec<Cell>> = Vec::new();
        for (r, raw) in t.rows.iter().enumerate() {
            let mut out: Vec<Cell> = Vec::new();
            for (i, c) in raw.iter().enumerate() {
                let (col, cols) = placed[r][i];
                if c.vmerge == Some(false) {
                    continue;
                }
                if c.hmerge {
                    if let Some(last) = out.last_mut() {
                        last.colspan += cols;
                        continue;
                    }
                }
                let mut rowspan = 1;
                if c.vmerge == Some(true) {
                    for (below, pos) in t.rows.iter().zip(&placed).skip(r + 1) {
                        let continues = below.iter().zip(pos).any(|(x, p)| p.0 == col && x.vmerge == Some(false));
                        if continues {
                            rowspan += 1;
                        } else {
                            break;
                        }
                    }
                }
                out.push(Cell { blocks: c.blocks.clone(), colspan: cols, rowspan, fill: None, ..Default::default() });
            }
            rows.push(out);
        }
        let ncols = placed.iter().map(|r| r.last().map_or(0, |p| p.0 + p.1)).max().unwrap_or(0);
        if widths.len() != ncols {
            widths.clear();
        }
        self.blocks.push(Block::Table { rows, header_rows: t.header_rows, widths });
    }

    /// 머리글·각주 같은 묶음 시작: 본문을 보관하고 빈 곳에 쌓기 시작
    fn begin_side(&mut self, kind: Side) {
        if self.side.is_some() {
            self.st.skip = true;
            return;
        }
        self.flush_bytes();
        let saved = (
            kind,
            self.stack.len(),
            std::mem::take(&mut self.blocks),
            std::mem::take(&mut self.para),
            self.align,
            std::mem::take(&mut self.table),
        );
        self.side = Some(saved);
        self.st.in_tbl = false;
    }

    /// 머리글·각주 묶음이 닫힐 때: 모은 것을 제자리에 두고 본문을 되돌린다
    fn end_side(&mut self, doc: &mut Document) {
        let Some((kind, _, blocks, para, align, table)) = self.side.take() else { return };
        self.st.in_tbl = false;
        if !self.para.is_empty() {
            self.flush_para();
        }
        self.flush_table();
        let content = std::mem::replace(&mut self.blocks, blocks);
        self.para = para;
        self.align = align;
        self.table = table;
        let content = drop_empty(content);
        match kind {
            Side::Note => self.para.push(Inline::Note(content)),
            _ if content.is_empty() => {}
            Side::Header | Side::HeaderFirst => {
                let h = doc.header.get_or_insert_with(HeaderFooter::default);
                if kind == Side::Header { h.default = content } else { h.first = Some(content) }
            }
            Side::Footer | Side::FooterFirst => {
                let h = doc.footer.get_or_insert_with(HeaderFooter::default);
                if kind == Side::Footer { h.default = content } else { h.first = Some(content) }
            }
        }
    }

    fn run(&mut self, doc: &mut Document) {
        let d = self.data;
        while self.i < d.len() {
            let c = d[self.i];
            match c {
                b'{' => {
                    self.flush_bytes();
                    self.stack.push(self.st.clone());
                    self.i += 1;
                }
                b'}' => {
                    self.flush_bytes();
                    self.end_group(doc);
                    if let Some(s) = self.stack.pop() {
                        self.st = s;
                    }
                    self.i += 1;
                }
                b'\\' => self.control(),
                b'\r' | b'\n' => self.i += 1,
                _ => {
                    if self.skip_chars > 0 {
                        self.skip_chars -= 1;
                        self.i += 1;
                        continue;
                    }
                    // 일반 글자: 다음 특수문자까지 한꺼번에
                    let start = self.i;
                    while self.i < d.len() && !matches!(d[self.i], b'{' | b'}' | b'\\' | b'\r' | b'\n') {
                        self.i += 1;
                    }
                    self.bytes.extend_from_slice(&d[start..self.i]);
                }
            }
        }
    }

    fn commit_font(&mut self) {
        let (id, cp, name) = std::mem::replace(&mut self.font_entry, (-1, None, String::new()));
        if id >= 0 {
            if let Some(cp) = cp {
                self.font_cp.insert(id, cp);
            }
            let name = name.trim().to_string();
            if !name.is_empty() {
                self.font_names.insert(id, name);
            }
        }
    }

    /// {\mmath …} 묶음이 닫힐 때: 모은 OMML 글을 읽어 수식으로
    fn end_math(&mut self) {
        let Some((buf, _, _)) = self.math.take() else { return };
        self.math_stack.clear();
        let xml = format!("<root xmlns:m=\"http://schemas.openxmlformats.org/officeDocument/2006/math\">{buf}</root>");
        let Ok(dom) = roxmltree::Document::parse(&xml) else { return };
        let Some(n) = dom.root_element().first_element_child() else { return };
        let (src, text) = super::math::omml(n);
        if !text.trim().is_empty() {
            self.para.push(Inline::Math { src, text, display: n.tag_name().name() == "oMathPara" });
        }
    }

    fn end_group(&mut self, doc: &mut Document) {
        let parent_dest = self.stack.last().map(|s| s.dest);
        // 이 묶음에서 연 수식 요소들을 닫는다
        while let Some(&(name, depth)) = self.math_stack.last() {
            if depth != self.stack.len() {
                break;
            }
            self.math_stack.pop();
            let val = std::mem::take(&mut self.math_val);
            if let Some((buf, _, _)) = &mut self.math {
                if math_value_prop(name) {
                    buf.push_str(&format!("<m:{name} m:val=\"{}\"/>", xml_esc(val.trim())));
                } else {
                    buf.push_str(&format!("</m:{name}>"));
                }
            }
        }
        if self.math.as_ref().is_some_and(|m| m.1 == self.stack.len()) {
            self.end_math();
        }
        // 머리글·각주 묶음이 닫힌다 (묶음을 연 '{'의 깊이와 같을 때)
        if self.side.as_ref().is_some_and(|s| s.1 == self.stack.len()) {
            self.end_side(doc);
        }
        match self.st.dest {
            Dest::FieldInst if parent_dest != Some(Dest::FieldInst) => {
                let inst = std::mem::take(&mut self.field_inst);
                let t = inst.trim();
                let word = t.split_whitespace().next().unwrap_or("").to_ascii_uppercase();
                self.field = match word.as_str() {
                    "PAGE" => Some(FieldUse::Auto(Field::Page)),
                    "NUMPAGES" | "SECTIONPAGES" => Some(FieldUse::Auto(Field::Pages)),
                    "HYPERLINK" => t.split('"').nth(1).filter(|u| !u.is_empty()).map(|u| FieldUse::Link(u.to_string())),
                    _ => None,
                };
            }
            // 곁가지 묶음({\*\panose …})이 닫힐 때는 아직 글꼴 항목이 끝난 게 아니다
            Dest::FontTable if !self.st.skip => self.commit_font(),
            Dest::Pict if parent_dest != Some(Dest::Pict) => {
                let (hex, ok, w, h) = std::mem::replace(&mut self.pict, (String::new(), false, None, None));
                if ok {
                    let bytes: Vec<u8> = hex
                        .as_bytes()
                        .chunks(2)
                        .filter_map(|p| std::str::from_utf8(p).ok().and_then(|s| u8::from_str_radix(s, 16).ok()))
                        .collect();
                    if let Some(file) = doc.add_image(bytes) {
                        self.para.push(Inline::Image(Image { file, width: w, height: h.filter(|_| w.is_some()) }));
                    }
                }
            }
            _ => {}
        }
    }

    fn control(&mut self) {
        let d = self.data;
        self.i += 1;
        let Some(&c) = d.get(self.i) else { return };
        if !c.is_ascii_alphabetic() {
            self.i += 1;
            match c {
                b'\'' => {
                    let h = d.get(self.i..self.i + 2).and_then(|h| std::str::from_utf8(h).ok()).and_then(|h| u8::from_str_radix(h, 16).ok());
                    self.i += 2;
                    if self.skip_chars > 0 {
                        self.skip_chars -= 1;
                    } else if let Some(b) = h {
                        self.bytes.push(b);
                    }
                }
                b'*' => self.st.skip = true,
                b'~' => {
                    self.flush_bytes();
                    self.text("\u{a0}")
                }
                b'_' => {
                    self.flush_bytes();
                    self.text("‑")
                }
                b'-' => {}
                b'\\' | b'{' | b'}' => self.bytes.push(c),
                b'\n' | b'\r' => {
                    self.flush_bytes();
                    self.flush_para()
                }
                _ => {}
            }
            return;
        }
        let ws = self.i;
        while self.i < d.len() && d[self.i].is_ascii_alphabetic() {
            self.i += 1;
        }
        let word = std::str::from_utf8(&d[ws..self.i]).unwrap_or("").to_string();
        let ns = self.i;
        if self.i < d.len() && d[self.i] == b'-' {
            self.i += 1;
        }
        while self.i < d.len() && d[self.i].is_ascii_digit() {
            self.i += 1;
        }
        let param: Option<i32> = std::str::from_utf8(&d[ns..self.i]).ok().and_then(|s| s.parse().ok());
        if self.i < d.len() && d[self.i] == b' ' {
            self.i += 1;
        }
        self.command(&word, param);
    }

    fn command(&mut self, w: &str, p: Option<i32>) {
        let on = p != Some(0);
        if self.st.skip && matches!(w, "par" | "sect" | "page" | "line" | "tab" | "cell" | "row") {
            return;
        }
        // 글자 바이트를 먼저 풀어둔다 (모양이 바뀌기 전에)
        if !matches!(w, "u") {
            self.flush_bytes();
        }
        if self.math.is_some() && !matches!(w, "u" | "uc" | "f") {
            // 수식 안: \m요소 이름이면 그 요소를 연다 (\mr → <m:r>), 나머지 명령(글꼴 등)은 무시
            if let Some(&name) = w.strip_prefix('m').and_then(|n| MATH_ELEMS.iter().find(|e| **e == n)) {
                self.st.skip = false;
                if !math_value_prop(name) {
                    if let Some((buf, _, _)) = &mut self.math {
                        buf.push_str(&format!("<m:{name}>"));
                    }
                }
                self.math_val.clear();
                self.math_stack.push((name, self.stack.len()));
            }
            return;
        }
        match w {
            "mmath" if self.math.is_none() && !self.st.skip => self.math = Some((String::new(), self.stack.len(), false)),
            "ansicpg" => self.codepage = p.unwrap_or(1252).max(0) as u32,
            "fonttbl" => self.st.dest = Dest::FontTable,
            "colortbl" => self.st.dest = Dest::ColorTable,
            "pict" => {
                self.st.dest = Dest::Pict;
                self.st.skip = false;
            }
            "pngblip" | "jpegblip" | "emfblip" | "wmetafile" => self.pict.1 = true,
            "picwgoal" => self.pict.2 = p.map(|v| v as f32 / 20.0),
            "pichgoal" => self.pict.3 = p.map(|v| v as f32 / 20.0),
            "red" | "green" | "blue" if self.st.dest == Dest::ColorTable => {
                let v = p.unwrap_or(0).clamp(0, 255) as u8;
                let k = match w {
                    "red" => 0,
                    "green" => 1,
                    _ => 2,
                };
                self.color_cur[k] = v;
                self.color_set = true;
            }
            "f" if self.st.dest == Dest::FontTable => {
                if self.font_entry.0 >= 0 {
                    self.commit_font();
                }
                self.font_entry.0 = p.unwrap_or(0)
            }
            "fcharset" if self.st.dest == Dest::FontTable => self.font_entry.1 = charset_cp(p.unwrap_or(0)),
            "cpg" if self.st.dest == Dest::FontTable => self.font_entry.1 = p.map(|v| v as u32),
            "f" => {
                self.st.font = p.unwrap_or(0);
                self.st.style.font = self.font_names.get(&self.st.font).cloned();
            }
            // 버릴 묶음들
            "header" | "headerr" => self.begin_side(Side::Header),
            "headerf" => self.begin_side(Side::HeaderFirst),
            "footer" | "footerr" => self.begin_side(Side::Footer),
            "footerf" => self.begin_side(Side::FooterFirst),
            "footnote" => self.begin_side(Side::Note),
            "fldinst" => {
                self.st.dest = Dest::FieldInst;
                self.st.skip = false;
                self.field_inst.clear();
            }
            "fldrslt" => match self.field.take() {
                Some(FieldUse::Auto(f)) => {
                    self.para.push(Inline::Field(f));
                    self.st.skip = true;
                }
                Some(FieldUse::Link(u)) => self.st.style.link = Some(u),
                None => {}
            },
            "chftn" => {}
            // 끼워 넣은 개체(엑셀 차트 등)는 내용 대신 보이는 그림({\result …})을 쓴다
            "result" => self.st.skip = false,
            "paperw" => self.page.width = p.unwrap_or(12240) as f32 / 20.0,
            "paperh" => self.page.height = p.unwrap_or(15840) as f32 / 20.0,
            "margt" => self.page.margin[0] = (p.unwrap_or(1440) as f32 / 20.0).clamp(0.0, 200.0),
            "margr" => self.page.margin[1] = (p.unwrap_or(1800) as f32 / 20.0).clamp(0.0, 200.0),
            "margb" => self.page.margin[2] = (p.unwrap_or(1440) as f32 / 20.0).clamp(0.0, 200.0),
            "margl" => self.page.margin[3] = (p.unwrap_or(1800) as f32 / 20.0).clamp(0.0, 200.0),
            // 표
            "trowd" => {
                self.table.defs.clear();
                self.table.pending = (false, None);
                self.table.header_row = false;
            }
            "trhdr" => self.table.header_row = true,
            "clmgf" => {}
            "clmrg" => self.table.pending.0 = true,
            "clvmgf" => self.table.pending.1 = Some(true),
            "clvmrg" => self.table.pending.1 = Some(false),
            "cellx" => {
                let (h, v) = std::mem::take(&mut self.table.pending);
                self.table.defs.push((p.unwrap_or(0), h, v));
            }
            "intbl" => self.st.in_tbl = true,
            "nestcell" => self.text("\u{a0}│\u{a0}"),
            "nestrow" => self.para.push(Inline::Break),
            "stylesheet" | "info" | "headerl" | "footerl" | "annotation" | "themedata" | "colorschememapping" | "latentstyles"
            | "datastore" | "xmlnstbl" | "listtable" | "listoverridetable" | "rsidtbl" | "generator"
            | "pntxta" | "pntxtb" | "object" | "nonshppict" | "bkmkstart" | "bkmkend" | "filetbl" | "revtbl"
            | "mmathPr" | "wgrffmtfilter" => self.st.skip = true,
            "pntext" | "listtext" => self.st.label = true,
            "par" => self.flush_para(),
            "sect" => {
                self.flush_para();
                let cur = self.sec.unwrap_or(self.page);
                self.sec_first.get_or_insert(cur);
                self.sec_prev = Some(cur);
                self.sec_pending = true;
            }
            "sectd" => {
                self.sec = Some(self.page);
                self.sec_continuous = false;
            }
            "sbknone" => self.sec_continuous = true,
            "pgwsxn" | "pghsxn" | "margtsxn" | "margrsxn" | "margbsxn" | "marglsxn" => {
                let s = self.sec.get_or_insert(self.page);
                let v = p.unwrap_or(0) as f32 / 20.0;
                match w {
                    "pgwsxn" if v > 36.0 => s.width = v,
                    "pghsxn" if v > 36.0 => s.height = v,
                    "margtsxn" => s.margin[0] = v.clamp(0.0, 200.0),
                    "margrsxn" => s.margin[1] = v.clamp(0.0, 200.0),
                    "margbsxn" => s.margin[2] = v.clamp(0.0, 200.0),
                    "marglsxn" => s.margin[3] = v.clamp(0.0, 200.0),
                    _ => {}
                }
            }
            "page" => {
                self.flush_para();
                self.blocks.push(Block::PageBreak);
            }
            "line" => {
                if !self.st.skip {
                    self.para.push(Inline::Break)
                }
            }
            "tab" => self.text("\u{a0}\u{a0}\u{a0}\u{a0}"),
            "cell" => self.end_cell(),
            "row" => self.end_row(),
            "emdash" => self.text("—"),
            "endash" => self.text("–"),
            "bullet" => self.text("•"),
            "lquote" => self.text("‘"),
            "rquote" => self.text("’"),
            "ldblquote" => self.text("“"),
            "rdblquote" => self.text("”"),
            "u" => {
                self.flush_bytes();
                if let Some(v) = p {
                    let v = if v < 0 { v + 65536 } else { v } as u32;
                    if let Some(ch) = char::from_u32(v) {
                        self.text(&ch.to_string());
                    }
                }
                self.skip_chars = self.st.uc;
            }
            "uc" => self.st.uc = p.unwrap_or(1).max(0) as usize,
            "pard" => {
                self.align = Align::Left;
                self.st.in_tbl = false;
            }
            "ql" => self.align = Align::Left,
            "qc" => self.align = Align::Center,
            "qr" => self.align = Align::Right,
            "qj" => self.align = Align::Justify,
            "plain" => {
                self.st.style = Style::default();
            }
            "b" => self.st.style.bold = on,
            "i" => self.st.style.italic = on,
            "ul" | "uld" | "uldb" | "ulw" => self.st.style.underline = on,
            "ulnone" => self.st.style.underline = false,
            "strike" | "striked" => self.st.style.strike = on,
            "super" => self.st.style.sup = on,
            "sub" => self.st.style.sub = on,
            "nosupersub" => {
                self.st.style.sup = false;
                self.st.style.sub = false;
            }
            "fs" => self.st.style.size = p.map(|v| v as f32 / 2.0).filter(|v| *v > 1.0),
            "cf" => {
                self.st.style.color = p.and_then(|i| self.colors.get(i.max(0) as usize).copied().flatten());
            }
            "highlight" | "chcbpat" => {
                self.st.style.highlight = p.filter(|i| *i > 0).and_then(|i| self.colors.get(i as usize).copied().flatten());
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn texts(d: &Document) -> Vec<String> {
        d.blocks
            .iter()
            .filter_map(|b| match b {
                Block::Para(p) => Some(
                    p.inlines
                        .iter()
                        .map(|i| match i {
                            Inline::Text(t, _) => t.as_str(),
                            _ => "",
                        })
                        .collect(),
                ),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn korean_and_bold() {
        let rtf = b"{\\rtf1\\ansi\\ansicpg949{\\fonttbl{\\f0\\fcharset129 \\'b8\\'bc\\'c0\\'ba \\'b0\\'ed\\'b5\\'f1;}}{\\colortbl;\\red255\\green0\\blue0;}\
\\f0\\fs22 \\'c7\\'d1\\'b1\\'db {\\b\\cf1 bold}\\par \\u44032?\\par}";
        let d = read(rtf, "t").unwrap();
        let t = texts(&d);
        assert_eq!(t[0], "한글 bold");
        assert_eq!(t[1], "가");
        let Block::Para(p) = &d.blocks[0] else { panic!() };
        assert!(matches!(&p.inlines[1], Inline::Text(_, s) if s.bold && s.color == Some([255, 0, 0])));
    }

    /// {\pict\wmetafile8 …} 옛 그림도 SVG로 바꿔 넣는다
    #[test]
    fn wmf_picture() {
        let mut v: Vec<u8> = vec![1, 0, 9, 0, 0, 3];
        v.extend_from_slice(&[0; 12]);
        for (func, params) in [(0x020Bu16, vec![0i16, 0]), (0x020C, vec![100, 200]), (0x041B, vec![90, 190, 10, 10]), (0x0000, vec![])] {
            v.extend_from_slice(&((3 + params.len()) as u32).to_le_bytes());
            v.extend_from_slice(&func.to_le_bytes());
            for p in params {
                v.extend_from_slice(&p.to_le_bytes());
            }
        }
        let hex: String = v.iter().map(|b| format!("{b:02x}")).collect();
        let rtf = format!(r"{{\rtf1\ansi {{\pict\wmetafile8\picwgoal2000\pichgoal1000 {hex}}}\par}}");
        let d = read(rtf.as_bytes(), "t").unwrap();
        let Block::Para(p) = &d.blocks[0] else { panic!() };
        let Some(Inline::Image(img)) = p.inlines.first() else { panic!("{:?}", p.inlines.len()) };
        assert!(img.file.ends_with(".svg") && img.width == Some(100.0));
    }
}
