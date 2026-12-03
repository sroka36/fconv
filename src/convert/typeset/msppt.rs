//! PowerPoint 97–2003(.ppt) 이진 형식 → 슬라이드 (도형 위치·글자 모양·그림까지)
//!
//! 길잡이:
//! - 'Current User' 부분이 마지막 편집 기록(UserEditAtom) 위치를 알려 준다.
//!   편집 기록마다 '보관 목록(persist directory)': 보관 번호 → 'PowerPoint Document' 안 위치.
//! - 문서 묶음(DocumentContainer)에 슬라이드 목록·글꼴 목록·그림 창고가 있다.
//! - 슬라이드마다 그림판(OfficeArt 도형 트리)이 있고, 도형은 위치(앵커)·속성(OPT)·글자 상자를 갖는다.
//! - 글자 모양은 StyleTextPropAtom(문단 구간 + 글자 구간)과 마스터의 기본 글자 모양을 겹쳐 정한다.
//! - 위치 단위는 1/576인치(= 1/8pt), 도형 속성의 길이는 EMU(1/12700pt).

use std::collections::HashMap;
use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result, bail};

use super::hwp::font_pair;
use super::legacy::{Rec, records};
use super::msdoc::{blip_bytes, fbse_inline};
use super::{Align, Block, Document, Inline, Para, Placed, PlacedContent, Slide, Style, VAlign};

fn u16_at(b: &[u8], i: usize) -> usize {
    b.get(i..i + 2).map_or(0, |s| u16::from_le_bytes([s[0], s[1]]) as usize)
}
fn i16_at(b: &[u8], i: usize) -> i32 {
    u16_at(b, i) as u16 as i16 as i32
}
fn u32_at(b: &[u8], i: usize) -> usize {
    b.get(i..i + 4).map_or(0, |s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]) as usize)
}
fn i32_at(b: &[u8], i: usize) -> i32 {
    u32_at(b, i) as u32 as i32
}

/// 위치 at의 레코드 하나
fn rec_at(d: &[u8], at: usize) -> Option<Rec<'_>> {
    let h = d.get(at..at + 8)?;
    let vi = u16::from_le_bytes([h[0], h[1]]);
    let len = u32::from_le_bytes([h[4], h[5], h[6], h[7]]) as usize;
    let end = (at + 8).saturating_add(len).min(d.len());
    Some(Rec { ty: u16::from_le_bytes([h[2], h[3]]), instance: vi >> 4, container: vi & 0xF == 0xF, body: &d[at + 8..end] })
}

fn child<'a>(recs: &'a [Rec<'a>], ty: u16) -> Option<&'a Rec<'a>> {
    recs.iter().find(|r| r.ty == ty)
}

fn stream(cf: &mut cfb::CompoundFile<std::fs::File>, name: &str) -> Option<Vec<u8>> {
    let mut s = cf.open_stream(name).ok()?;
    let mut v = Vec::new();
    s.read_to_end(&mut v).ok()?;
    Some(v)
}

// ───────────── 글자·문단 모양 ─────────────

#[derive(Clone, Default, Debug)]
struct Cf {
    bold: Option<bool>,
    italic: Option<bool>,
    underline: Option<bool>,
    font: Option<usize>,
    ea_font: Option<usize>,
    size: Option<f32>,
    /// ColorIndexStruct 원래 값 (슬라이드 색 구성표로 나중에 푼다)
    color: Option<u32>,
    pos: Option<i32>,
}

impl Cf {
    fn over(&mut self, o: &Cf) {
        macro_rules! take {
            ($($f:ident),*) => { $( if o.$f.is_some() { self.$f = o.$f; } )* };
        }
        take!(bold, italic, underline, font, ea_font, size, color, pos);
    }
}

#[derive(Clone, Default, Debug)]
struct Pf {
    bullet: Option<bool>,
    bullet_char: Option<u16>,
    bullet_font: Option<usize>,
    align: Option<usize>,
    left: Option<i32>,
    indent: Option<i32>,
}

impl Pf {
    fn over(&mut self, o: &Pf) {
        macro_rules! take {
            ($($f:ident),*) => { $( if o.$f.is_some() { self.$f = o.$f; } )* };
        }
        take!(bullet, bullet_char, bullet_font, align, left, indent);
    }
}

/// TextPFException: 표시(mask) 비트가 켜진 값만 차례로 들어 있다. (값, 읽은 길이)
fn parse_pf(b: &[u8], at: usize) -> (Pf, usize) {
    let m = u32_at(b, at);
    let mut p = at + 4;
    let mut pf = Pf::default();
    let has = |bit: u32| m & (1 << bit) != 0;
    if m & 0xF != 0 {
        let f = u16_at(b, p);
        if has(0) {
            pf.bullet = Some(f & 1 != 0);
        }
        p += 2;
    }
    if has(7) {
        pf.bullet_char = Some(u16_at(b, p) as u16);
        p += 2;
    }
    if has(4) {
        pf.bullet_font = Some(u16_at(b, p));
        p += 2;
    }
    if has(6) {
        p += 2;
    }
    if has(5) {
        p += 4;
    }
    if has(11) {
        pf.align = Some(u16_at(b, p));
        p += 2;
    }
    for bit in [12, 13, 14] {
        if has(bit) {
            p += 2;
        }
    }
    if has(8) {
        pf.left = Some(i16_at(b, p));
        p += 2;
    }
    if has(10) {
        pf.indent = Some(i16_at(b, p));
        p += 2;
    }
    if has(15) {
        p += 2;
    }
    if has(20) {
        let n = u16_at(b, p);
        p += 2 + n * 4;
    }
    if has(16) {
        p += 2;
    }
    if m & (7 << 17) != 0 {
        p += 2;
    }
    if has(21) {
        p += 2;
    }
    (pf, p - at)
}

/// TextCFException
fn parse_cf(b: &[u8], at: usize) -> (Cf, usize) {
    let m = u32_at(b, at);
    let mut p = at + 4;
    let mut cf = Cf::default();
    let has = |bit: u32| m & (1 << bit) != 0;
    // 굵게·기울임·밑줄·그림자 등 글꼴 꾸밈 묶음
    if m & 0x3EB7 != 0 {
        let s = u16_at(b, p);
        if has(0) {
            cf.bold = Some(s & 1 != 0);
        }
        if has(1) {
            cf.italic = Some(s & 2 != 0);
        }
        if has(2) {
            cf.underline = Some(s & 4 != 0);
        }
        p += 2;
    }
    if has(16) {
        cf.font = Some(u16_at(b, p));
        p += 2;
    }
    if has(21) {
        cf.ea_font = Some(u16_at(b, p));
        p += 2;
    }
    if has(22) {
        p += 2;
    }
    if has(23) {
        p += 2;
    }
    if has(17) {
        cf.size = Some(u16_at(b, p) as f32);
        p += 2;
    }
    if has(18) {
        cf.color = Some(u32_at(b, p) as u32);
        p += 4;
    }
    if has(19) {
        cf.pos = Some(i16_at(b, p));
        p += 2;
    }
    if has(20) {
        p += 4;
    }
    // PowerPoint 2002 이후의 동아시아 글꼴 번호
    if has(24) {
        cf.ea_font = Some(u16_at(b, p));
        p += 2;
    }
    if has(25) {
        p += 2;
    }
    if has(26) {
        p += 4;
    }
    (cf, p - at)
}

/// 마스터의 기본 글자 모양 (TextMasterStyleAtom): 수준(0~4)마다 문단·글자 모양
fn master_style(r: &Rec) -> Vec<(Pf, Cf)> {
    let b = r.body;
    let n = u16_at(b, 0).min(5);
    let mut p = 2;
    let mut out = Vec::new();
    for _ in 0..n {
        if r.instance >= 5 {
            p += 2;
        }
        let (pf, a) = parse_pf(b, p);
        p += a;
        let (cf, c) = parse_cf(b, p);
        p += c;
        out.push((pf, cf));
    }
    out
}

/// StyleTextPropAtom → 문단 구간들(글자 수, 수준, 모양)과 글자 구간들(글자 수, 모양)
fn style_runs(b: &[u8], n: usize) -> (Vec<(usize, usize, Pf)>, Vec<(usize, Cf)>) {
    let (mut pfs, mut cfs) = (Vec::new(), Vec::new());
    let mut p = 0;
    let mut left = n + 1;
    while left > 0 && p + 6 <= b.len() {
        let cnt = u32_at(b, p).max(1);
        let lvl = u16_at(b, p + 4);
        let (pf, a) = parse_pf(b, p + 6);
        pfs.push((cnt, lvl, pf));
        p += 6 + a;
        left = left.saturating_sub(cnt);
    }
    let mut left = n + 1;
    while left > 0 && p + 4 <= b.len() {
        let cnt = u32_at(b, p).max(1);
        let (cf, a) = parse_cf(b, p + 4);
        cfs.push((cnt, cf));
        p += 4 + a;
        left = left.saturating_sub(cnt);
    }
    (pfs, cfs)
}

/// 글자 상자 하나: 종류(제목·본문 …), 글자, 서식 바이트
#[derive(Clone, Default)]
struct TextItem {
    ty: usize,
    text: Vec<u16>,
    style: Vec<u8>,
}

fn text_items(recs: &[Rec]) -> Vec<TextItem> {
    let mut out: Vec<TextItem> = Vec::new();
    for r in recs {
        match r.ty {
            0x0F9F => out.push(TextItem { ty: u32_at(r.body, 0), ..Default::default() }),
            0x0FA0 => {
                if let Some(t) = out.last_mut() {
                    t.text = r.body.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
                }
            }
            0x0FA8 => {
                if let Some(t) = out.last_mut() {
                    t.text = r.body.iter().map(|b| *b as u16).collect();
                }
            }
            0x0FA1 => {
                if let Some(t) = out.last_mut() {
                    t.style = r.body.to_vec();
                }
            }
            _ => {}
        }
    }
    out
}

// ───────────── 도형 속성 ─────────────

/// OPT 속성 목록 → 번호 → 값
fn props(recs: &[Rec]) -> HashMap<u16, u32> {
    let mut m = HashMap::new();
    for r in recs.iter().filter(|r| r.ty == 0xF00B || r.ty == 0xF122) {
        for j in 0..r.instance as usize {
            let id = (u16_at(r.body, j * 6) & 0x3FFF) as u16;
            let v = u32_at(r.body, j * 6 + 2) as u32;
            // 불 속성 묶음(번호 끝이 0x3F)은 '정했음' 비트가 켜진 값만 덮어쓴다 (보조 OPT가 뒤에 와도 안전하게)
            if id & 0x3F == 0x3F {
                let mask = (v & 0xFFFF_0000) | (v >> 16);
                let old = m.get(&id).copied().unwrap_or(0);
                m.insert(id, (old & !mask) | (v & mask));
            } else {
                m.insert(id, v);
            }
        }
    }
    m
}

/// 불(bool) 속성 묶음: 값 비트와 '정했음' 비트(+16)
fn flag(p: &HashMap<u16, u32>, id: u16, bit: u32) -> Option<bool> {
    let v = *p.get(&id)?;
    (v & (1 << (bit + 16)) != 0).then_some(v & (1 << bit) != 0)
}

/// 도형 그룹 좌표 → 슬라이드 좌표(pt)
#[derive(Clone, Copy)]
struct Xf {
    ox: f32,
    oy: f32,
    gl: f32,
    gt: f32,
    sx: f32,
    sy: f32,
}

impl Xf {
    fn top() -> Self {
        Xf { ox: 0.0, oy: 0.0, gl: 0.0, gt: 0.0, sx: 1.0 / 8.0, sy: 1.0 / 8.0 }
    }
    fn map(&self, l: f32, t: f32, r: f32, b: f32) -> (f32, f32, f32, f32) {
        let x = self.ox + (l - self.gl) * self.sx;
        let y = self.oy + (t - self.gt) * self.sy;
        (x, y, (r - l) * self.sx, (b - t) * self.sy)
    }
}

/// 도형 앵커: ClientAnchor(슬라이드 단위) 또는 ChildAnchor(그룹 좌표)
fn anchor(recs: &[Rec], xf: &Xf) -> Option<(f32, f32, f32, f32)> {
    if let Some(a) = child(recs, 0xF00F) {
        let b = a.body;
        return Some(xf.map(i32_at(b, 0) as f32, i32_at(b, 4) as f32, i32_at(b, 8) as f32, i32_at(b, 12) as f32));
    }
    let a = child(recs, 0xF010)?;
    let b = a.body;
    let (t, l, r, bt) = if b.len() >= 16 {
        (i32_at(b, 0), i32_at(b, 4), i32_at(b, 8), i32_at(b, 12))
    } else {
        (i16_at(b, 0), i16_at(b, 2), i16_at(b, 4), i16_at(b, 6))
    };
    Some(Xf::top().map(l as f32, t as f32, r as f32, bt as f32))
}

// ───────────── 읽기 ─────────────

struct Master<'a> {
    recs: Vec<Rec<'a>>,
    styles: HashMap<usize, Vec<(Pf, Cf)>>,
    scheme: [[u8; 3]; 8],
}

struct Ctx {
    persist: HashMap<usize, usize>,
    fonts: Vec<String>,
    bstore: Vec<Option<Vec<u8>>>,
    doc: Document,
}

pub fn read(path: &Path, title: &str) -> Result<Document> {
    let mut cf = cfb::open(path).context("옛 Office 형식(97–2003) 파일이 아니거나 손상되었습니다")?;
    if cf.exists("/EncryptedSummary") {
        bail!("암호가 걸린 프레젠테이션은 열 수 없습니다");
    }
    let data = stream(&mut cf, "/PowerPoint Document").context("PowerPoint Document 부분이 없습니다")?;
    let cur = stream(&mut cf, "/Current User").context("Current User 부분이 없습니다")?;
    let pics = stream(&mut cf, "/Pictures").unwrap_or_default();

    // 편집 기록을 거꾸로 따라가며 보관 목록을 모은다 (새 기록이 앞선다)
    let mut persist = HashMap::new();
    let mut off = u32_at(&cur, 16);
    let mut doc_ref = None;
    for _ in 0..256 {
        let Some(ue) = rec_at(&data, off).filter(|r| r.ty == 0x0FF5) else { break };
        doc_ref.get_or_insert(u32_at(ue.body, 16));
        if let Some(dir) = rec_at(&data, u32_at(ue.body, 12)).filter(|r| r.ty == 0x1772) {
            let b = dir.body;
            let mut p = 0;
            while p + 4 <= b.len() {
                let v = u32_at(b, p);
                let (id, n) = (v & 0xF_FFFF, v >> 20);
                for k in 0..n {
                    persist.entry(id + k).or_insert(u32_at(b, p + 4 + k * 4));
                }
                p += 4 + n * 4;
            }
        }
        let last = u32_at(ue.body, 8);
        if last == 0 || last == off {
            break;
        }
        off = last;
    }
    let doc_off = doc_ref.and_then(|r| persist.get(&r).copied()).context("문서 묶음을 찾지 못했습니다")?;
    let docr = rec_at(&data, doc_off).filter(|r| r.ty == 0x03E8).context("문서 묶음을 찾지 못했습니다")?;
    let doc_recs = records(docr.body);

    let (mut w, mut h) = (720.0f32, 540.0f32);
    if let Some(a) = child(&doc_recs, 0x03E9) {
        let (x, y) = (i32_at(a.body, 0), i32_at(a.body, 4));
        if x > 0 && y > 0 && x < 100_000 && y < 100_000 {
            (w, h) = (x as f32 / 8.0, y as f32 / 8.0);
        }
    }
    // 글꼴 목록
    let mut fonts = Vec::new();
    if let Some(env) = child(&doc_recs, 0x03F2) {
        for fc in records(env.body).iter().filter(|r| r.ty == 0x07D5) {
            for fe in records(fc.body).iter().filter(|r| r.ty == 0x0FB7) {
                let name: Vec<u16> = fe.body.get(..64).unwrap_or(&[]).chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|c| *c != 0).collect();
                fonts.push(String::from_utf16_lossy(&name));
            }
        }
    }
    // 그림 창고 (Pictures 부분 안 위치)
    let mut bstore = Vec::new();
    if let Some(g) = child(&doc_recs, 0x040B) {
        fn find_bstore(d: &[u8], depth: usize, pics: &[u8], out: &mut Vec<Option<Vec<u8>>>) {
            for r in records(d) {
                if r.ty == 0xF007 {
                    let img = fbse_inline(r.body).or_else(|| {
                        let rec = rec_at(pics, u32_at(r.body, 28))?;
                        blip_bytes(rec.ty, rec.instance, rec.body)
                    });
                    out.push(img);
                } else if r.container && depth < 8 {
                    find_bstore(r.body, depth + 1, pics, out);
                }
            }
        }
        find_bstore(g.body, 0, &pics, &mut bstore);
    }

    let mut cx = Ctx { persist, fonts, bstore, doc: Document { title: title.into(), ..Default::default() } };

    // 마스터들: 슬라이드 번호(slideId) → 묶음
    let lists: Vec<&Rec> = doc_recs.iter().filter(|r| r.ty == 0x0FF0).collect();
    let mut masters: HashMap<usize, Master> = HashMap::new();
    let mut first_master = None;
    if let Some(ml) = lists.iter().find(|l| l.instance == 1) {
        for sp in records(ml.body).iter().filter(|r| r.ty == 0x03F3) {
            let Some(r) = cx.persist.get(&u32_at(sp.body, 0)).and_then(|o| rec_at(&data, *o)) else { continue };
            let recs = records(r.body);
            let mut styles = HashMap::new();
            for s in recs.iter().filter(|r| r.ty == 0x0FA3) {
                styles.insert(s.instance as usize, master_style(s));
            }
            let scheme = scheme_of(&recs).unwrap_or([[255; 3], [0; 3], [128; 3], [0; 3], [255; 3], [0x4F, 0x81, 0xBD], [0, 0, 255], [128, 0, 128]]);
            let id = u32_at(sp.body, 12);
            first_master.get_or_insert(id);
            masters.insert(id, Master { recs, styles, scheme });
        }
    }

    // 슬라이드들 (목록 순서대로) + 목록 안의 자리표시자 글자
    let Some(sl) = lists.iter().find(|l| l.instance == 0) else { bail!("슬라이드 목록이 없습니다") };
    let sl_recs = records(sl.body);
    let mut groups: Vec<(usize, Vec<Rec>)> = Vec::new();
    for r in sl_recs {
        if r.ty == 0x03F3 {
            groups.push((u32_at(r.body, 0), Vec::new()));
        } else if let Some(g) = groups.last_mut() {
            g.1.push(r);
        }
    }
    for (pid, trecs) in &groups {
        let texts = text_items(trecs);
        let Some(sr) = cx.persist.get(pid).and_then(|o| rec_at(&data, *o)).filter(|r| r.ty == 0x03EE) else { continue };
        let recs = records(sr.body);
        let atom = child(&recs, 0x03EF).map(|a| a.body).unwrap_or(&[]);
        let master_id = u32_at(atom, 12);
        let flags = u16_at(atom, 20);
        // 제목 마스터는 다시 본 마스터를 가리킨다
        let direct = masters.get(&master_id).or_else(|| first_master.and_then(|f| masters.get(&f)));
        let main = direct
            .and_then(|m| child(&m.recs, 0x03EF).map(|a| u32_at(a.body, 12)))
            .and_then(|id| masters.get(&id))
            .filter(|m| !m.styles.is_empty())
            .or(direct);
        let empty = HashMap::new();
        let styles = main.map_or(&empty, |m| &m.styles);
        let scheme = if flags & 2 == 0 { scheme_of(&recs) } else { None }.or(direct.map(|m| m.scheme)).unwrap_or([[255; 3], [0; 3], [128; 3], [0; 3], [255; 3], [0x4F, 0x81, 0xBD], [0, 0, 255], [128, 0, 128]]);

        let mut items = Vec::new();
        let mut background = None;
        // 배경: 슬라이드 것 또는 마스터 것
        let bg_src = if flags & 4 != 0 { direct.map(|m| m.recs.as_slice()) } else { Some(recs.as_slice()) };
        if let Some(src) = bg_src {
            cx.background(src, &scheme, w, h, &mut background, &mut items);
        }
        // 마스터의 장식 도형 (자리표시자 제외)
        if flags & 1 != 0 {
            if let Some(m) = direct {
                if let Some(dg) = drawing(&m.recs) {
                    cx.group(&dg, Xf::top(), &[], styles, &scheme, true, &mut items);
                }
            }
        }
        if let Some(dg) = drawing(&recs) {
            cx.group(&dg, Xf::top(), &texts, styles, &scheme, false, &mut items);
        }
        cx.doc.blocks.push(Block::Slide(Slide { width: w, height: h, background, items }));
    }
    if cx.doc.blocks.is_empty() {
        bail!("슬라이드를 찾지 못했습니다");
    }
    Ok(cx.doc)
}

fn scheme_of(recs: &[Rec]) -> Option<[[u8; 3]; 8]> {
    let s = recs.iter().find(|r| r.ty == 0x07F0 && r.instance == 1).or_else(|| child(recs, 0x07F0))?;
    Some(std::array::from_fn(|k| [s.body.get(k * 4).copied().unwrap_or(0), s.body.get(k * 4 + 1).copied().unwrap_or(0), s.body.get(k * 4 + 2).copied().unwrap_or(0)]))
}

/// 슬라이드의 그림판(DgContainer) 자식들
fn drawing<'a>(recs: &[Rec<'a>]) -> Option<Vec<Rec<'a>>> {
    let pp = recs.iter().find(|r| r.ty == 0x040C)?;
    let dg = records(pp.body).into_iter().find(|r| r.ty == 0xF002)?;
    Some(records(dg.body))
}

/// OfficeArtCOLORREF → 색 (구성표 번호면 구성표에서)
fn art_color(v: u32, scheme: &[[u8; 3]; 8]) -> Option<[u8; 3]> {
    let [r, g, b, f] = v.to_le_bytes();
    if f & 0x08 != 0 {
        return scheme.get(r as usize).copied();
    }
    if f & 0x10 != 0 {
        return None;
    }
    Some([r, g, b])
}

/// 글자 색(ColorIndexStruct)
fn text_color(v: u32, scheme: &[[u8; 3]; 8]) -> Option<[u8; 3]> {
    let [r, g, b, i] = v.to_le_bytes();
    match i {
        0xFE => Some([r, g, b]),
        0..=7 => scheme.get(i as usize).copied(),
        _ => None,
    }
}

impl Ctx {
    fn picture(&mut self, pib: u32) -> Option<String> {
        let bytes = self.bstore.get((pib as usize).checked_sub(1)?)?.clone()?;
        self.doc.add_image(bytes)
    }

    fn background(&mut self, recs: &[Rec], scheme: &[[u8; 3]; 8], w: f32, h: f32, bg: &mut Option<[u8; 3]>, items: &mut Vec<Placed>) {
        let Some(dg) = drawing(recs) else { return };
        let Some(sp) = dg.iter().find(|r| r.ty == 0xF004) else { return };
        let kids = records(sp.body);
        let p = props(&kids);
        let fill = p.get(&0x0181).and_then(|v| art_color(*v, scheme)).unwrap_or([255; 3]);
        match p.get(&0x0180).copied().unwrap_or(0) {
            2 | 3 => {
                if let Some(f) = p.get(&0x0186).and_then(|pib| self.picture(*pib)) {
                    items.push(Placed { x: 0.0, y: 0.0, w, h, content: PlacedContent::Image(f), ..Default::default() });
                    return;
                }
                *bg = Some(fill);
            }
            4..=8 => {
                let back = p.get(&0x0183).and_then(|v| art_color(*v, scheme)).unwrap_or([255; 3]);
                items.push(Placed { x: 0.0, y: 0.0, w, h, gradient: Some((vec![fill, back], 90.0)), content: PlacedContent::Shape, ..Default::default() });
            }
            _ => *bg = Some(fill),
        }
    }

    /// 그룹 하나: 첫 도형이 그룹 자신(좌표계), 나머지가 자식
    #[allow(clippy::too_many_arguments)]
    fn group(&mut self, recs: &[Rec], xf: Xf, texts: &[TextItem], styles: &HashMap<usize, Vec<(Pf, Cf)>>, scheme: &[[u8; 3]; 8], master: bool, out: &mut Vec<Placed>) {
        for r in recs {
            match r.ty {
                0xF003 => {
                    let kids = records(r.body);
                    let mut inner = xf;
                    if let Some(first) = kids.iter().find(|k| k.ty == 0xF004) {
                        let fr = records(first.body);
                        let is_top = child(&fr, 0xF00A).is_some_and(|f| u32_at(f.body, 4) & 0x4 != 0);
                        if !is_top {
                            if let (Some(g), Some((x, y, w, h))) = (child(&fr, 0xF009), anchor(&fr, &xf)) {
                                let (gl, gt, gr, gb) = (i32_at(g.body, 0) as f32, i32_at(g.body, 4) as f32, i32_at(g.body, 8) as f32, i32_at(g.body, 12) as f32);
                                let (gw, gh) = ((gr - gl).max(1.0), (gb - gt).max(1.0));
                                inner = Xf { ox: x, oy: y, gl, gt, sx: w / gw, sy: h / gh };
                            }
                        }
                    }
                    let rest: Vec<Rec> = kids.into_iter().skip_while(|k| k.ty != 0xF004).skip(1).collect();
                    self.group(&rest, inner, texts, styles, scheme, master, out);
                }
                0xF004 => {
                    if let Some(p) = self.shape(r, &xf, texts, styles, scheme, master) {
                        out.push(p);
                    }
                }
                _ => {}
            }
        }
    }

    fn shape(&mut self, sp: &Rec, xf: &Xf, texts: &[TextItem], styles: &HashMap<usize, Vec<(Pf, Cf)>>, scheme: &[[u8; 3]; 8], master: bool) -> Option<Placed> {
        let kids = records(sp.body);
        let fsp = child(&kids, 0xF00A)?;
        let kind = fsp.instance;
        let fl = u32_at(fsp.body, 4);
        // 그룹 자신·최상위·지운 도형·배경은 그리지 않는다
        if fl & (0x1 | 0x4 | 0x8 | 0x400) != 0 {
            return None;
        }
        let (x, y, w, h) = anchor(&kids, xf)?;
        let p = props(&kids);
        // 마스터 자리표시자(제목·본문 틀, 날짜·번호)는 빼고 장식만
        let placeholder = child(&kids, 0xF011).is_some_and(|cd| records(cd.body).iter().any(|r| r.ty == 0x0BC3));
        if master && placeholder {
            return None;
        }
        let filled = flag(&p, 0x01BF, 4);
        let lined = flag(&p, 0x01FF, 3);
        let auto = matches!(kind, 1..=200) && kind != 75 && kind != 20 && kind != 32;
        let fill_c = p.get(&0x0181).and_then(|v| art_color(*v, scheme));
        let fill = match filled {
            Some(false) => None,
            Some(true) => Some(fill_c.unwrap_or([255; 3])),
            None if auto && !placeholder => Some(fill_c.unwrap_or([255; 3])),
            None => None,
        };
        let gradient = match p.get(&0x0180) {
            Some(4..=8) if fill.is_some() => {
                let back = p.get(&0x0183).and_then(|v| art_color(*v, scheme)).unwrap_or([255; 3]);
                let ang = p.get(&0x018B).map_or(90.0, |a| (*a as i32) as f32 / 65536.0);
                Some((vec![fill.unwrap_or([255; 3]), back], ang.rem_euclid(360.0)))
            }
            _ => None,
        };
        let line_kind = matches!(kind, 20 | 32..=40);
        let stroke = match lined {
            Some(false) => None,
            Some(true) => Some(p.get(&0x01C0).and_then(|v| art_color(*v, scheme)).unwrap_or([0; 3])),
            None if (auto || line_kind) && !placeholder && kind != 202 => Some(p.get(&0x01C0).and_then(|v| art_color(*v, scheme)).unwrap_or([0; 3])),
            None => None,
        };
        let stroke_w = p.get(&0x01CB).map_or(0.75, |v| *v as f32 / 12700.0);
        let rotate = p.get(&0x0004).map_or(0.0, |v| (*v as i32) as f32 / 65536.0);
        let ellipse = kind == 3;
        let radius = if kind == 2 { w.min(h) * p.get(&0x0147).map_or(3600.0, |v| *v as f32) / 21600.0 } else { 0.0 };

        let content = if let Some(f) = p.get(&0x0104).and_then(|pib| self.picture(*pib)) {
            PlacedContent::Image(f)
        } else if line_kind {
            PlacedContent::Line { flip_h: fl & 0x40 != 0, flip_v: fl & 0x80 != 0 }
        } else if let Some(item) = self.shape_text(&kids, texts) {
            let blocks = self.text_blocks(&item, styles, scheme);
            let emu = |id: u16, d: f32| p.get(&id).map_or(d, |v| *v as f32 / 12700.0);
            let inset = [emu(0x0082, 3.6), emu(0x0083, 7.2), emu(0x0084, 3.6), emu(0x0081, 7.2)];
            let valign = match p.get(&0x0087).copied().unwrap_or(0) {
                1 | 4 | 7 => VAlign::Middle,
                2 | 5 | 8 => VAlign::Bottom,
                _ => VAlign::Top,
            };
            if blocks.is_empty() { PlacedContent::Shape } else { PlacedContent::Text { blocks, valign, inset } }
        } else {
            PlacedContent::Shape
        };
        if matches!(content, PlacedContent::Shape) && fill.is_none() && stroke.is_none() {
            return None;
        }
        Some(Placed {
            x,
            y,
            w,
            h,
            fill: if gradient.is_some() { None } else { fill },
            gradient,
            stroke,
            stroke_w: if stroke.is_some() { stroke_w } else { 0.0 },
            ellipse,
            radius,
            rotate,
            content,
        })
    }

    /// 도형의 글자: 글자 상자 안에 직접 있거나, 슬라이드 목록의 글자를 번호로 가리킨다
    fn shape_text(&self, kids: &[Rec], texts: &[TextItem]) -> Option<TextItem> {
        let tb = child(kids, 0xF00D)?;
        let recs = records(tb.body);
        if let Some(r) = child(&recs, 0x0F9E) {
            return texts.get(u32_at(r.body, 0)).cloned();
        }
        let items = text_items(&recs);
        items.into_iter().find(|t| !t.text.is_empty())
    }

    fn text_blocks(&self, item: &TextItem, styles: &HashMap<usize, Vec<(Pf, Cf)>>, scheme: &[[u8; 3]; 8]) -> Vec<Block> {
        let n = item.text.len();
        let (pfs, cfs) = style_runs(&item.style, n);
        // 종류별 기본 크기와 바탕 종류 (가운데 제목 → 제목, 가운데 본문·반 본문 → 본문)
        let base_ty = match item.ty {
            6 => 0,
            5 | 7 | 8 => 1,
            t => t,
        };
        let level_style = |lvl: usize| -> (Pf, Cf) {
            let mut pf = Pf::default();
            let mut cf = Cf { size: Some(if base_ty == 0 { 44.0 } else if base_ty == 1 { [32.0, 28.0, 24.0, 20.0, 20.0][lvl.min(4)] } else { 18.0 }), ..Default::default() };
            // 아래 수준이 정하지 않은 값은 위 수준 것을 쓴다
            for t in [base_ty, item.ty] {
                if let Some(l) = styles.get(&t) {
                    for v in l.iter().take(lvl + 1) {
                        pf.over(&v.0);
                        cf.over(&v.1);
                    }
                }
            }
            (pf, cf)
        };
        let run_at = |runs: &[(usize, Cf)], pos: usize| -> Cf {
            let mut acc = 0;
            for (c, cf) in runs {
                acc += c;
                if pos < acc {
                    return cf.clone();
                }
            }
            Cf::default()
        };
        let pf_at = |pos: usize| -> (usize, Pf) {
            let mut acc = 0;
            for (c, l, pf) in &pfs {
                acc += c;
                if pos < acc {
                    return (*l, pf.clone());
                }
            }
            (0, Pf::default())
        };
        let font = |i: Option<usize>| i.and_then(|i| self.fonts.get(i)).map_or("", |s| s.as_str());
        let mut out = Vec::new();
        let mut start = 0;
        while start <= n {
            let end = item.text[start..].iter().position(|c| *c == 0x0D).map_or(n, |k| start + k);
            let (lvl, run_pf) = pf_at(start);
            let (mut pf, base_cf) = level_style(lvl);
            pf.over(&run_pf);
            let mut inl: Vec<Inline> = Vec::new();
            let mut first_style = None;
            let mut size_hint = base_cf.size;
            for i in start..end {
                let mut cf = base_cf.clone();
                cf.over(&run_at(&cfs, i));
                size_hint = cf.size.or(size_hint);
                let st = Style {
                    bold: cf.bold.unwrap_or(false),
                    italic: cf.italic.unwrap_or(false),
                    underline: cf.underline.unwrap_or(false),
                    size: cf.size,
                    color: cf.color.and_then(|c| text_color(c, scheme)).or(Some(scheme[1])),
                    font: font_pair(font(cf.font), font(cf.ea_font)),
                    sup: cf.pos.is_some_and(|p| p > 0),
                    sub: cf.pos.is_some_and(|p| p < 0),
                    ..Default::default()
                };
                if first_style.is_none() {
                    first_style = Some(st.clone());
                }
                let c = item.text[i];
                if c == 0x0B {
                    inl.push(Inline::Break);
                    continue;
                }
                let s = match c {
                    0x09 => "\u{a0}\u{a0}\u{a0}\u{a0}".to_string(),
                    c if c < 0x20 => continue,
                    _ => String::from_utf16_lossy(&[c]),
                };
                match inl.last_mut() {
                    Some(Inline::Text(t, ps)) if *ps == st => t.push_str(&s),
                    _ => inl.push(Inline::Text(s, st)),
                }
            }
            let align = match pf.align.unwrap_or(0) {
                1 => Align::Center,
                2 => Align::Right,
                3 | 4 => Align::Justify,
                _ => Align::Left,
            };
            if inl.is_empty() {
                inl.push(Inline::Text("\u{a0}".into(), Style { size: size_hint, ..Default::default() }));
                out.push(Block::Para(Para { inlines: inl, align, indent: 0.0 }));
            } else {
                if pf.bullet == Some(true) {
                    let bf = font(pf.bullet_font);
                    let ch = pf.bullet_char.filter(|c| *c >= 0x20).map_or('•', |c| {
                        if bf.contains("Wingdings") || bf.contains("Symbol") || c >= 0xF000 { '•' } else { char::from_u32(c as u32).unwrap_or('•') }
                    });
                    let mut bs = first_style.clone().unwrap_or_default();
                    bs.underline = false;
                    inl.insert(0, Inline::Text(format!("{ch}\u{a0}"), bs));
                }
                let indent = pf.left.or(pf.indent).map_or(lvl as f32 * 27.0, |v| v.max(0) as f32 / 8.0);
                out.push(Block::Para(Para { inlines: inl, align, indent }));
            }
            if end >= n {
                break;
            }
            start = end + 1;
        }
        // 맨 끝 빈 줄 정리
        while out.len() > 1 && matches!(out.last(), Some(Block::Para(p)) if matches!(p.inlines.as_slice(), [Inline::Text(t, _)] if t == "\u{a0}")) {
            out.pop();
        }
        if out.len() == 1 && matches!(&out[0], Block::Para(p) if matches!(p.inlines.as_slice(), [Inline::Text(t, _)] if t == "\u{a0}")) {
            out.clear();
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exceptions() {
        // 글자: 굵게 + 글꼴 1번 + 크기 20 + 색(구성표 3번), 그 뒤 다음 구간이 바로 이어진다
        let mut b = Vec::new();
        b.extend_from_slice(&(1u32 | 1 << 16 | 1 << 17 | 1 << 18).to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&1u16.to_le_bytes());
        b.extend_from_slice(&20u16.to_le_bytes());
        b.extend_from_slice(&[0, 0, 0, 3]);
        let (cf, n) = parse_cf(&b, 0);
        assert_eq!(n, b.len());
        assert_eq!((cf.bold, cf.font, cf.size), (Some(true), Some(1), Some(20.0)));
        assert_eq!(text_color(cf.color.unwrap(), &[[9; 3]; 8]), Some([9; 3]));
        // 문단: 글머리 있음 + 가운데 정렬 + 왼쪽 여백
        let mut p = Vec::new();
        p.extend_from_slice(&(1u32 | 1 << 11 | 1 << 8).to_le_bytes());
        p.extend_from_slice(&1u16.to_le_bytes());
        p.extend_from_slice(&1u16.to_le_bytes());
        p.extend_from_slice(&216u16.to_le_bytes());
        let (pf, n) = parse_pf(&p, 0);
        assert_eq!(n, p.len());
        assert_eq!((pf.bullet, pf.align, pf.left), (Some(true), Some(1), Some(216)));
    }

    #[test]
    fn bool_props_merge() {
        // 보조 OPT의 다른 비트가 '선 없음'을 덮어쓰지 않아야 한다
        let mut d = Vec::new();
        let opt = |out: &mut Vec<u8>, ty: u16, v: u32| {
            out.extend_from_slice(&((1u16 << 4) | 3).to_le_bytes());
            out.extend_from_slice(&ty.to_le_bytes());
            out.extend_from_slice(&6u32.to_le_bytes());
            out.extend_from_slice(&0x01FFu16.to_le_bytes());
            out.extend_from_slice(&v.to_le_bytes());
        };
        opt(&mut d, 0xF00B, 0x0008_0000);
        opt(&mut d, 0xF122, 0x0040_0000);
        let p = props(&records(&d));
        assert_eq!(flag(&p, 0x01FF, 3), Some(false));
    }
}
