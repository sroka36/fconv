//! Word 97–2003(.doc) 이진 형식 → 문서 모델 (서식까지)
//!
//! 길잡이:
//! - 'WordDocument' 부분 맨 앞의 FIB(파일 정보 블록)에 다른 표들이 어디 있는지 적혀 있다.
//! - 글자는 '조각 표(piece table)'로 이어 붙인다. 글자 번호를 CP, 파일 안 위치를 FC라 부른다.
//! - 서식은 'sprm'이라는 작은 명령(2바이트 번호 + 값)의 목록(grpprl)으로 저장된다.
//!   - 글자 서식(CHPX)·문단 서식(PAPX)은 512바이트 'FKP' 쪽들에 FC 구간별로 있다.
//!   - 스타일(STSH)도 같은 sprm 목록을 갖고, 바탕 스타일을 이어받는다.
//! - 표는 '칸 끝 표시(0x07)'와 '줄 끝 문단(TTP)'으로 나뉘고, 칸 너비·테두리는 줄 끝 문단 서식에 있다.
//! - 각주·머리글은 본문 뒤에 이어진 별도 글자 구간(이야기, story)이다.

use std::collections::HashMap;
use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result, bail};

use super::hwp::{Line, RawCell, build_table, font_pair, number_text, push_text};
use super::legacy::records;
use super::{Align, Block, Document, Field, HeaderFooter, Image, Inline, PageSetup, Para, Style, VAlign};

fn u8_at(b: &[u8], i: usize) -> usize {
    b.get(i).copied().unwrap_or(0) as usize
}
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

fn stream(cf: &mut cfb::CompoundFile<std::fs::File>, name: &str) -> Result<Vec<u8>> {
    let mut s = cf.open_stream(name).with_context(|| format!("{name} 부분이 없습니다"))?;
    let mut v = Vec::new();
    s.read_to_end(&mut v)?;
    Ok(v)
}

// ───────────── sprm ─────────────

/// grpprl(서식 명령 목록)을 (sprm 번호, 값 바이트)로 나눈다.
/// sprm 번호 위 3비트가 값 길이를 알려 준다 (6 = 길이 바이트가 앞에 붙는 가변 길이).
fn sprms(g: &[u8]) -> Vec<(u16, &[u8])> {
    let mut out = Vec::new();
    let mut i = 0;
    while i + 2 <= g.len() {
        let sprm = u16_at(g, i) as u16;
        i += 2;
        let (start, len) = match sprm >> 13 {
            0 | 1 => (i, 1),
            2 | 4 | 5 => (i, 2),
            3 => (i, 4),
            7 => (i, 3),
            // 표 정의(sprmTDefTable)만 길이가 2바이트(값+1)
            _ if sprm == 0xD608 => (i + 2, u16_at(g, i).saturating_sub(1)),
            _ => (i + 1, u8_at(g, i)),
        };
        if start > g.len() {
            break;
        }
        out.push((sprm, &g[start..(start + len).min(g.len())]));
        i = start + len;
    }
    out
}

fn toggle(cur: bool, v: usize) -> bool {
    match v {
        0 => false,
        1 => true,
        0x81 => !cur,
        _ => cur, // 0x80 = 스타일 그대로
    }
}

/// 옛 16색 번호 → 색 (0 = 자동)
fn ico(i: usize) -> Option<[u8; 3]> {
    const T: [[u8; 3]; 17] = [
        [0, 0, 0],
        [0, 0, 0],
        [0, 0, 255],
        [0, 255, 255],
        [0, 255, 0],
        [255, 0, 255],
        [255, 0, 0],
        [255, 255, 0],
        [255, 255, 255],
        [0, 0, 128],
        [0, 128, 128],
        [0, 128, 0],
        [128, 0, 128],
        [128, 0, 0],
        [128, 128, 0],
        [128, 128, 128],
        [192, 192, 192],
    ];
    if i == 0 { None } else { T.get(i).copied() }
}

/// COLORREF (r, g, b, 자동 표시). 넷째 바이트가 0xFF면 '자동'
fn colorref(b: &[u8]) -> Option<[u8; 3]> {
    if b.len() < 4 || b[3] == 0xFF { None } else { Some([b[0], b[1], b[2]]) }
}

/// 음영: 앞색·뒷색·무늬(비율) → 칠할 색
fn shade(fore: Option<[u8; 3]>, back: Option<[u8; 3]>, ipat: usize) -> Option<[u8; 3]> {
    const PCT: [f32; 12] = [0.05, 0.1, 0.2, 0.25, 0.3, 0.4, 0.5, 0.6, 0.7, 0.75, 0.8, 0.9];
    match ipat {
        0 => back,
        1 => Some(fore.unwrap_or([0, 0, 0])),
        2..=13 => {
            let p = PCT[ipat - 2];
            let (f, b) = (fore.unwrap_or([0, 0, 0]), back.unwrap_or([255, 255, 255]));
            Some(std::array::from_fn(|k| (f[k] as f32 * p + b[k] as f32 * (1.0 - p)).round() as u8))
        }
        _ => None,
    }
}

/// Shd (10바이트: 앞색, 뒷색, 무늬)
fn shd(b: &[u8]) -> Option<[u8; 3]> {
    if b.len() < 10 {
        return None;
    }
    shade(colorref(&b[0..4]), colorref(&b[4..8]), u16_at(b, 8))
}

/// Shd80 (2바이트: 앞색 5비트, 뒷색 5비트, 무늬 6비트)
fn shd80(v: usize) -> Option<[u8; 3]> {
    shade(ico(v & 0x1F), ico((v >> 5) & 0x1F), v >> 10)
}

/// 테두리 BRC80 (4바이트) → Some(None) = 선 없음, None = 정하지 않음
fn brc80(b: &[u8]) -> Option<Line> {
    if b.len() < 4 || b == [0, 0, 0, 0] {
        return None;
    }
    if b == [0xFF; 4] || b[1] == 0 || b[1] == 0xFF {
        return Some(None);
    }
    Some(Some(((b[0] as f32 / 8.0).max(0.25), ico(b[2] as usize).unwrap_or([0, 0, 0]))))
}

/// 테두리 BRC (8바이트: 색 4, 두께 1, 종류 1, ...)
fn brc(b: &[u8]) -> Option<Line> {
    if b.len() < 8 || b.iter().all(|x| *x == 0) {
        return None;
    }
    if b[..4] == [0xFF; 4] && b[4] == 0xFF || b[5] == 0 || b[5] == 0xFF {
        return Some(None);
    }
    Some(Some(((b[4] as f32 / 8.0).max(0.25), colorref(&b[0..4]).unwrap_or([0, 0, 0]))))
}

// ───────────── 글자·문단·표 속성 ─────────────

#[derive(Clone, Default)]
struct Chp {
    bold: bool,
    italic: bool,
    strike: bool,
    underline: bool,
    caps: bool,
    vanish: bool,
    hps: usize,
    color: Option<[u8; 3]>,
    highlight: Option<[u8; 3]>,
    ftc: [usize; 2],
    iss: usize,
    spec: bool,
    pic: Option<usize>,
    data: bool,
    symbol: Option<(usize, usize)>,
}

impl Chp {
    fn apply(&mut self, g: &[u8]) {
        for (s, o) in sprms(g) {
            let b = u8_at(o, 0);
            match s {
                0x0835 => self.bold = toggle(self.bold, b),
                0x0836 => self.italic = toggle(self.italic, b),
                0x0837 | 0x2A53 => self.strike = toggle(self.strike, b),
                0x083A | 0x083B => self.caps = toggle(self.caps, b),
                0x083C => self.vanish = toggle(self.vanish, b),
                0x2A3E => self.underline = b != 0,
                0x4A43 => self.hps = u16_at(o, 0),
                0x2A48 => self.iss = b,
                0x2A42 => self.color = ico(b),
                0x6870 => self.color = colorref(o),
                0x2A0C => self.highlight = ico(b),
                0x4866 => self.highlight = shd80(u16_at(o, 0)),
                0xCA71 => self.highlight = shd(o),
                0x4A4F => self.ftc[0] = u16_at(o, 0),
                0x4A50 => self.ftc[1] = u16_at(o, 0),
                0x0855 => self.spec = b != 0,
                0x6A03 => self.pic = Some(u32_at(o, 0)),
                0x0806 => self.data = b != 0,
                0x6A09 => self.symbol = Some((u16_at(o, 0), u16_at(o, 2))),
                _ => {}
            }
        }
    }
}

/// 표 칸 하나의 속성 (TC)
#[derive(Clone, Default)]
struct Tc {
    hmerge: usize,
    vmerge: usize,
    valign: usize,
    /// 위·왼쪽·아래·오른쪽
    brc: [Option<Line>; 4],
    shade: Option<[u8; 3]>,
}

/// 표 줄 하나의 속성 (TAP): 줄 끝 문단에 붙어 있다
#[derive(Clone, Default)]
struct Tap {
    /// 칸 경계 x 좌표(twip), 칸 수 + 1개
    centers: Vec<i32>,
    tc: Vec<Tc>,
    /// 표 전체 테두리: 위·왼쪽·아래·오른쪽·안쪽 가로·안쪽 세로
    borders: [Option<Line>; 6],
    header: bool,
    height: i32,
}

impl Tap {
    fn tc_mut(&mut self, i: usize) -> &mut Tc {
        if self.tc.len() <= i {
            self.tc.resize(i + 1, Tc::default());
        }
        &mut self.tc[i]
    }

    fn def_table(&mut self, o: &[u8]) {
        let n = u8_at(o, 0);
        self.centers = (0..=n).map(|i| i16_at(o, 1 + i * 2)).collect();
        let base = 1 + (n + 1) * 2;
        let count = (o.len().saturating_sub(base) / 20).min(n);
        self.tc = (0..n)
            .map(|i| {
                if i >= count {
                    return Tc::default();
                }
                let p = base + i * 20;
                let grf = u16_at(o, p);
                let b = |k: usize| brc80(o.get(p + 4 + k * 4..p + 8 + k * 4).unwrap_or(&[]));
                Tc { hmerge: grf & 3, vmerge: (grf >> 5) & 3, valign: (grf >> 7) & 3, brc: [b(0), b(1), b(2), b(3)], shade: None }
            })
            .collect();
    }

    /// 칸 범위에 테두리를 덮어쓴다 (bordersToApply: 1 위, 2 왼쪽, 4 아래, 8 오른쪽)
    fn set_brc(&mut self, o: &[u8], line: Option<Line>) {
        let (first, lim, which) = (u8_at(o, 0), u8_at(o, 1), u8_at(o, 2));
        let Some(line) = line else { return };
        for i in first..lim.min(64) {
            let tc = self.tc_mut(i);
            for k in 0..4 {
                if which & (1 << k) != 0 {
                    tc.brc[k] = Some(line);
                }
            }
        }
    }
}

#[derive(Clone)]
struct Pap {
    istd: usize,
    jc: usize,
    left: i32,
    first: i32,
    in_table: bool,
    ttp: bool,
    inner_ttp: bool,
    itap: i32,
    ilfo: i32,
    ilvl: usize,
    break_before: bool,
    tap: Tap,
}

impl Default for Pap {
    fn default() -> Self {
        Pap {
            istd: 0,
            jc: 0,
            left: 0,
            first: 0,
            in_table: false,
            ttp: false,
            inner_ttp: false,
            itap: 0,
            ilfo: 0,
            ilvl: 0,
            break_before: false,
            tap: Tap::default(),
        }
    }
}

impl Pap {
    /// 표 깊이 (0 = 표 밖)
    fn depth(&self) -> i32 {
        if self.itap > 0 {
            self.itap
        } else if self.in_table {
            1
        } else {
            0
        }
    }

    fn apply(&mut self, g: &[u8], data: &[u8], deep: bool) {
        for (s, o) in sprms(g) {
            let b = u8_at(o, 0);
            match s {
                0x2403 | 0x2461 => self.jc = b,
                0x840F | 0x845E => self.left = i16_at(o, 0),
                0x8411 | 0x8460 => self.first = i16_at(o, 0),
                0x2416 => self.in_table = b != 0,
                0x2417 => self.ttp = b != 0,
                0x6649 => self.itap = i32_at(o, 0),
                0x664A => self.itap += i32_at(o, 0),
                0x244C => self.inner_ttp = b != 0,
                0x460B => self.ilfo = i16_at(o, 0),
                0x260A => self.ilvl = b,
                0x2407 => self.break_before = b != 0,
                // 틀(frame) 가로 위치: -4 가운데, -8 오른쪽 (쪽 번호 틀 등)
                0x8418 => match i16_at(o, 0) {
                    -4 => self.jc = 1,
                    -8 => self.jc = 2,
                    _ => {}
                },
                // 아주 큰 문단 서식은 Data 부분에 따로 있다
                0x6646 if !deep => {
                    let at = u32_at(o, 0);
                    let n = u16_at(data, at);
                    if let Some(g2) = data.get(at + 2..at + 2 + n) {
                        self.apply(g2, data, true);
                    }
                }
                // ── 표 ──
                0xD608 => self.tap.def_table(o),
                0x3404 => self.tap.header = b != 0,
                0x9407 => self.tap.height = i16_at(o, 0),
                0xD605 => {
                    for k in 0..6 {
                        self.tap.borders[k] = brc80(o.get(k * 4..k * 4 + 4).unwrap_or(&[]));
                    }
                }
                0xD613 => {
                    for k in 0..6 {
                        if let Some(l) = brc(o.get(k * 8..k * 8 + 8).unwrap_or(&[])) {
                            self.tap.borders[k] = Some(l);
                        }
                    }
                }
                0xD620 => {
                    let l = brc80(o.get(3..7).unwrap_or(&[]));
                    self.tap.set_brc(o, l);
                }
                0xD62F => {
                    let l = brc(o.get(3..11).unwrap_or(&[]));
                    self.tap.set_brc(o, l);
                }
                0xD609 => {
                    for i in 0..o.len() / 2 {
                        self.tap.tc_mut(i).shade = shd80(u16_at(o, i * 2));
                    }
                }
                0xD612 | 0xD670 | 0xD616 | 0xD671 | 0xD60C | 0xD672 => {
                    let off = match s {
                        0xD616 | 0xD671 => 22,
                        0xD60C | 0xD672 => 44,
                        _ => 0,
                    };
                    for i in 0..o.len() / 10 {
                        self.tap.tc_mut(off + i).shade = shd(&o[i * 10..i * 10 + 10]);
                    }
                }
                0xD62C => {
                    for i in u8_at(o, 0)..u8_at(o, 1).min(64) {
                        self.tap.tc_mut(i).valign = u8_at(o, 2);
                    }
                }
                _ => {}
            }
        }
    }
}

// ───────────── 스타일·글꼴·목록 ─────────────

#[derive(Default, Clone)]
struct StyleDef {
    sti: usize,
    stk: usize,
    base: usize,
    papx: Vec<u8>,
    chpx: Vec<u8>,
}

/// 스타일 표: 바탕 스타일 사슬을 따라 서식 명령을 이어 붙여 둔다
fn read_styles(b: &[u8]) -> (Vec<StyleDef>, [usize; 2]) {
    let cb = u16_at(b, 0);
    let st = b.get(2..2 + cb).unwrap_or(&[]);
    let cstd = u16_at(st, 0);
    let cb_base = u16_at(st, 2).max(10);
    let ftc = [u16_at(st, 12), u16_at(st, 14)];
    let mut defs = Vec::new();
    let mut p = 2 + cb;
    for _ in 0..cstd.min(4096) {
        let n = u16_at(b, p);
        let std = b.get(p + 2..p + 2 + n).unwrap_or(&[]);
        p += 2 + n;
        if std.len() < 10 {
            defs.push(StyleDef { base: 0xFFF, ..Default::default() });
            continue;
        }
        let mut d = StyleDef {
            sti: u16_at(std, 0) & 0x0FFF,
            stk: u16_at(std, 2) & 0xF,
            base: u16_at(std, 2) >> 4,
            ..Default::default()
        };
        let cupx = u16_at(std, 4) & 0xF;
        let cch = u16_at(std, cb_base);
        let mut q = cb_base + 2 + cch * 2 + 2;
        q += q & 1;
        let mut upx = Vec::new();
        for _ in 0..cupx {
            let len = u16_at(std, q);
            upx.push(std.get(q + 2..q + 2 + len).unwrap_or(&[]).to_vec());
            q += 2 + len + (len & 1);
        }
        match d.stk {
            1 => {
                d.papx = upx.first().and_then(|u| u.get(2..)).unwrap_or(&[]).to_vec();
                d.chpx = upx.get(1).cloned().unwrap_or_default();
            }
            2 => d.chpx = upx.first().cloned().unwrap_or_default(),
            3 => {
                d.papx = upx.get(1).and_then(|u| u.get(2..)).unwrap_or(&[]).to_vec();
                d.chpx = upx.get(2).cloned().unwrap_or_default();
            }
            _ => {}
        }
        defs.push(d);
    }
    // 바탕 스타일 사슬 펼치기 (바탕 것이 먼저 오게)
    let raw = defs.clone();
    for (i, d) in defs.iter_mut().enumerate() {
        let (mut pap, mut chp) = (Vec::new(), Vec::new());
        let mut chain = vec![i];
        let mut cur = raw[i].base;
        while cur < raw.len() && chain.len() < 16 && !chain.contains(&cur) {
            chain.push(cur);
            cur = raw[cur].base;
        }
        for k in chain.iter().rev() {
            pap.extend_from_slice(&raw[*k].papx);
            chp.extend_from_slice(&raw[*k].chpx);
        }
        d.papx = pap;
        d.chpx = chp;
    }
    (defs, ftc)
}

/// 글꼴 표 (SttbfFfn): 글꼴 번호 → 이름
fn read_fonts(b: &[u8]) -> Vec<String> {
    let (n, mut p) = if u16_at(b, 0) == 0xFFFF { (u16_at(b, 2), 6) } else { (u16_at(b, 0), 4) };
    let mut out = Vec::new();
    for _ in 0..n.min(4096) {
        let len = u8_at(b, p);
        let ffn = b.get(p + 1..p + 1 + len).unwrap_or(&[]);
        p += 1 + len;
        let name: Vec<u16> = ffn.get(39..).unwrap_or(&[]).chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).take_while(|c| *c != 0).collect();
        out.push(String::from_utf16_lossy(&name));
    }
    out
}

#[derive(Clone, Default)]
struct Lvl {
    start: i64,
    nfc: usize,
    follow: usize,
    papx: Vec<u8>,
    chpx: Vec<u8>,
    xst: Vec<u16>,
}

/// 목록 정의(PlfLst)와 목록 사용처(PlfLfo)
fn read_lists(lst: &[u8], lfo: &[u8]) -> (HashMap<i32, Vec<Lvl>>, Vec<i32>) {
    let n = u16_at(lst, 0).min(4096);
    let heads: Vec<(i32, bool)> = (0..n).map(|i| (i32_at(lst, 2 + i * 28), u8_at(lst, 2 + i * 28 + 26) & 1 != 0)).collect();
    let mut p = 2 + n * 28;
    let mut lists = HashMap::new();
    for (lsid, simple) in heads {
        let mut lvls = Vec::new();
        for _ in 0..if simple { 1 } else { 9 } {
            let (cb_chp, cb_pap) = (u8_at(lst, p + 24), u8_at(lst, p + 25));
            let mut l = Lvl {
                start: i32_at(lst, p) as i64,
                nfc: u8_at(lst, p + 4),
                follow: u8_at(lst, p + 15),
                ..Default::default()
            };
            let mut q = p + 28;
            l.papx = lst.get(q..q + cb_pap).unwrap_or(&[]).to_vec();
            q += cb_pap;
            l.chpx = lst.get(q..q + cb_chp).unwrap_or(&[]).to_vec();
            q += cb_chp;
            let cch = u16_at(lst, q);
            l.xst = (0..cch).map(|k| u16_at(lst, q + 2 + k * 2) as u16).collect();
            p = q + 2 + cch * 2;
            lvls.push(l);
        }
        lists.insert(lsid, lvls);
    }
    let m = u32_at(lfo, 0).min(65536);
    let lfos = (0..m).map(|i| i32_at(lfo, 4 + i * 16)).collect();
    (lists, lfos)
}

/// 글머리 기호: Symbol·Wingdings 글꼴 자리(F0xx)를 보통 글자로
fn bullet(u: u16) -> char {
    match u {
        0xF0B7 | 0xF09F | 0xF06C => '•',
        0xF0A7 | 0xF06E => '▪',
        0xF0D8 => '➢',
        0xF0FC => '✓',
        0xF075 => '◆',
        0xF076 => '❖',
        0xF0A8 | 0xF071 => '□',
        0xF000..=0xF0FF => '•',
        _ => char::from_u32(u as u32).unwrap_or('•'),
    }
}

/// 번호 모양(nfc) → 번호 글자
fn nfc_text(n: i64, nfc: usize) -> String {
    let n = n.max(0) as u32;
    match nfc {
        1 => number_text(n, 2),
        2 => number_text(n, 3),
        3 => number_text(n, 4),
        4 => number_text(n, 5),
        18 | 41 => number_text(n, 1),
        22 => format!("{n:02}"),
        24 => number_text(n, 8),
        25 => number_text(n, 10),
        23 | 0xFF => String::new(),
        _ => n.to_string(),
    }
}

// ───────────── OfficeArt 그림(BLIP) ─────────────

/// BLIP 레코드 → 그림 파일 바이트 (EMF·WMF는 압축을 풀어서)
pub(super) fn blip_bytes(ty: u16, inst: u16, body: &[u8]) -> Option<Vec<u8>> {
    let uid = if inst & 1 == 1 { 32 } else { 16 };
    match ty {
        // EMF·WMF·PICT: 머리 34바이트 뒤에 (대개 zlib으로 압축된) 자료
        0xF01A | 0xF01B => {
            let h = body.get(uid..uid + 34)?;
            let raw = body.get(uid + 34..)?;
            if h[32] == 0 {
                let mut v = Vec::new();
                flate2::read::ZlibDecoder::new(raw).take(1 << 28).read_to_end(&mut v).ok()?;
                Some(v)
            } else {
                Some(raw.to_vec())
            }
        }
        0xF01D | 0xF02A | 0xF01E | 0xF029 => Some(body.get(uid + 1..)?.to_vec()),
        // DIB: BMP 파일 머리를 붙인다
        0xF01F => {
            let dib = body.get(uid + 1..)?;
            let hs = u32_at(dib, 0);
            let bits = u16_at(dib, 14);
            let clr = u32_at(dib, 32);
            let pal = if clr > 0 { clr } else if bits <= 8 { 1 << bits } else { 0 };
            let off = 14 + hs + pal * 4 + if u32_at(dib, 16) == 3 && hs == 40 { 12 } else { 0 };
            let mut v = Vec::with_capacity(dib.len() + 14);
            v.extend_from_slice(b"BM");
            v.extend_from_slice(&((dib.len() + 14) as u32).to_le_bytes());
            v.extend_from_slice(&[0; 4]);
            v.extend_from_slice(&(off as u32).to_le_bytes());
            v.extend_from_slice(dib);
            Some(v)
        }
        _ => None,
    }
}

/// FBSE(그림 창고 항목) 안에 BLIP이 들어 있으면 꺼낸다
pub(super) fn fbse_inline(body: &[u8]) -> Option<Vec<u8>> {
    let name = u8_at(body, 33);
    let rest = body.get(36 + name..)?;
    let r = records(rest).into_iter().next()?;
    blip_bytes(r.ty, r.instance, r.body)
}

// ───────────── 읽기 ─────────────

struct Piece {
    /// 조각에 붙은 서식 묶음 번호(Prm)
    prm: usize,
}

/// FKP 구간: (FC 시작, FC 끝, WordDocument 안 서식 위치, 길이)
type Run = (usize, usize, usize, usize);

fn find_run(runs: &[Run], fc: usize) -> Option<usize> {
    let i = runs.partition_point(|r| r.0 <= fc);
    (i > 0 && fc < runs[i - 1].1).then(|| i - 1)
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Main,
    Note,
    Other,
}

struct Fld {
    instr: String,
    sep: bool,
    hide: bool,
    link: Option<String>,
}

struct Sect {
    page: PageSetup,
    bkc: usize,
    title_page: bool,
}

#[derive(Default)]
struct Acc {
    out: Vec<Block>,
    rows: Vec<(Vec<Vec<Block>>, Tap)>,
    row: Vec<Vec<Block>>,
    cell: Vec<Block>,
}

impl Acc {
    fn push(&mut self, b: Block, in_table: bool) {
        if in_table {
            self.cell.push(b);
        } else {
            self.flush();
            self.out.push(b);
        }
    }
    fn end_cell(&mut self) {
        let c = std::mem::take(&mut self.cell);
        self.row.push(c);
    }
    fn end_row(&mut self, tap: Tap) {
        if !self.cell.is_empty() {
            self.end_cell();
        }
        let r = std::mem::take(&mut self.row);
        self.rows.push((r, tap));
    }
    fn flush(&mut self) {
        if !self.cell.is_empty() || !self.row.is_empty() {
            self.end_row(Tap::default());
        }
        if !self.rows.is_empty() {
            let rows = std::mem::take(&mut self.rows);
            self.out.push(table_block(rows));
        }
    }
}

struct Ctx {
    wd: Vec<u8>,
    data: Vec<u8>,
    text: Vec<u16>,
    fcs: Vec<usize>,
    piece_of: Vec<u32>,
    pieces: Vec<Piece>,
    prcs: Vec<Vec<u8>>,
    chpx: Vec<Run>,
    papx: Vec<Run>,
    styles: Vec<StyleDef>,
    def_ftc: [usize; 2],
    fonts: Vec<String>,
    lists: HashMap<i32, Vec<Lvl>>,
    lfos: Vec<i32>,
    counters: HashMap<i32, [i64; 9]>,
    ccp: [usize; 8],
    fnd: (Vec<usize>, Vec<usize>),
    hdd: Vec<usize>,
    edn: (Vec<usize>, Vec<usize>),
    sect_cps: Vec<usize>,
    sects: Vec<Sect>,
    spa: HashMap<usize, (usize, f32, f32)>,
    shape_pib: HashMap<usize, usize>,
    bstore: Vec<Option<Vec<u8>>>,
    chp_cache: HashMap<(usize, usize, usize), Chp>,
    base: Style,
    doc: Document,
}

pub fn read(path: &Path, title: &str) -> Result<Document> {
    let mut cf = cfb::open(path).context("옛 Office 형식(97–2003) 파일이 아니거나 손상되었습니다")?;
    let wd = stream(&mut cf, "/WordDocument")?;
    if u16_at(&wd, 0) != 0xA5EC {
        bail!("Word 97–2003 문서가 아닙니다");
    }
    if u16_at(&wd, 2) < 0xC1 {
        bail!("Word 6.0/95 이전 형식은 지원하지 않습니다");
    }
    let flags = u16_at(&wd, 0x0A);
    if flags & 0x0100 != 0 {
        bail!("암호가 걸린 문서는 열 수 없습니다");
    }
    let table = stream(&mut cf, if flags & 0x0200 != 0 { "/1Table" } else { "/0Table" })?;
    let data = stream(&mut cf, "/Data").unwrap_or_default();

    // FIB: 글자 수들(ccp)과 표들의 위치(fc, lcb)
    let csw = u16_at(&wd, 32);
    let lw = 34 + csw * 2 + 2;
    let cslw = u16_at(&wd, 34 + csw * 2);
    let ccp: [usize; 8] = std::array::from_fn(|k| u32_at(&wd, lw + (3 + k) * 4));
    let fc_base = lw + cslw * 4;
    let n_fc = u16_at(&wd, fc_base);
    let part = |i: usize| -> &[u8] {
        if i >= n_fc {
            return &[];
        }
        let (fc, lcb) = (u32_at(&wd, fc_base + 2 + i * 8), u32_at(&wd, fc_base + 2 + i * 8 + 4));
        if lcb == 0 { &[] } else { table.get(fc..fc + lcb).unwrap_or(&[]) }
    };

    // 조각 표 (Clx = 서식 묶음들 + 조각 목록)
    let clx = part(33);
    let mut prcs = Vec::new();
    let mut p = 0;
    while u8_at(clx, p) == 1 {
        let n = i16_at(clx, p + 1).max(0) as usize;
        prcs.push(clx.get(p + 3..p + 3 + n).unwrap_or(&[]).to_vec());
        p += 3 + n;
    }
    if u8_at(clx, p) != 2 {
        bail!("Word 97–2003 문서 구조를 읽을 수 없습니다");
    }
    let lcb = u32_at(clx, p + 1);
    let plc = clx.get(p + 5..p + 5 + lcb).context("조각 표가 잘렸습니다")?;
    let np = lcb.saturating_sub(4) / 12;
    let (mut text, mut fcs, mut piece_of, mut pieces) = (Vec::new(), Vec::new(), Vec::new(), Vec::new());
    for i in 0..np {
        let (cp0, cp1) = (u32_at(plc, i * 4), u32_at(plc, (i + 1) * 4));
        let pcd = (np + 1) * 4 + i * 8;
        let raw = u32_at(plc, pcd + 2);
        let compressed = raw & 0x4000_0000 != 0;
        let fc = if compressed { (raw & 0x3FFF_FFFF) / 2 } else { raw };
        let len = cp1.saturating_sub(cp0).min(wd.len());
        if text.len() != cp0 {
            text.resize(cp0, 0x0D);
            fcs.resize(cp0, 0);
            piece_of.resize(cp0, 0);
        }
        for k in 0..len {
            let (ch, at) = if compressed {
                let b = u8_at(&wd, fc + k) as u8;
                let c = encoding_rs::WINDOWS_1252.decode_without_bom_handling(&[b]).0.chars().next().unwrap_or('?');
                (c as u32 as u16, fc + k)
            } else {
                (u16_at(&wd, fc + k * 2) as u16, fc + k * 2)
            };
            text.push(ch);
            fcs.push(at);
            piece_of.push(pieces.len() as u32);
        }
        pieces.push(Piece { prm: u16_at(plc, pcd + 6) });
    }

    // 글자·문단 서식 구간 (FKP 쪽들)
    let fkp_runs = |plcf: &[u8], para: bool| -> Vec<Run> {
        let n = plcf.len().saturating_sub(4) / 8;
        let mut runs = Vec::new();
        for i in 0..n {
            let pn = u32_at(plcf, (n + 1) * 4 + i * 4) & 0x3F_FFFF;
            let Some(page) = wd.get(pn * 512..pn * 512 + 512) else { continue };
            let cnt = page[511] as usize;
            for k in 0..cnt {
                let (f0, f1) = (u32_at(page, k * 4), u32_at(page, (k + 1) * 4));
                if para {
                    let off = u8_at(page, (cnt + 1) * 4 + k * 13) * 2;
                    if off == 0 {
                        runs.push((f0, f1, 0, 0));
                        continue;
                    }
                    let cb = u8_at(page, off);
                    let (start, len) = if cb == 0 { (off + 2, u8_at(page, off + 1) * 2) } else { (off + 1, cb * 2 - 1) };
                    runs.push((f0, f1, pn * 512 + start, len.min(512 - start.min(512))));
                } else {
                    let off = u8_at(page, (cnt + 1) * 4 + k) * 2;
                    if off == 0 {
                        runs.push((f0, f1, 0, 0));
                    } else {
                        let cb = u8_at(page, off);
                        runs.push((f0, f1, pn * 512 + off + 1, cb.min(511 - off)));
                    }
                }
            }
        }
        runs.sort_by_key(|r| r.0);
        runs
    };
    let chpx = fkp_runs(part(12), false);
    let papx = fkp_runs(part(13), true);

    let (styles, def_ftc) = read_styles(part(1));
    let fonts = read_fonts(part(15));
    // 목록 수준(LVL)들은 PlfLst 길이 밖, 바로 뒤에 이어진다
    let lst_tail = {
        let fc = if 73 < n_fc { u32_at(&wd, fc_base + 2 + 73 * 8) } else { 0 };
        if part(73).is_empty() { &[][..] } else { table.get(fc..).unwrap_or(&[]) }
    };
    let (lists, lfos) = read_lists(lst_tail, part(74));

    // 각주·미주: 참조 위치(CP)들과 내용 구간들
    let cps = |b: &[u8], data_size: usize| -> Vec<usize> {
        let n = if data_size == 0 { b.len() / 4 } else { b.len().saturating_sub(4) / (4 + data_size) + 1 };
        (0..n).map(|i| u32_at(b, i * 4)).collect()
    };
    let fnd = (cps(part(2), 2), cps(part(3), 0));
    let edn = (cps(part(46), 2), cps(part(47), 0));
    let hdd = cps(part(11), 0);

    // 구역
    let sed = part(6);
    let ns = sed.len().saturating_sub(4) / 16;
    let mut sect_cps = Vec::new();
    let mut sects = Vec::new();
    for i in 0..ns {
        sect_cps.push(u32_at(sed, i * 4));
        let fcx = u32_at(sed, (ns + 1) * 4 + i * 12 + 2);
        let g = if fcx == 0xFFFF_FFFF {
            &[][..]
        } else {
            let n = u16_at(&wd, fcx);
            wd.get(fcx + 2..fcx + 2 + n).unwrap_or(&[])
        };
        sects.push(section(g));
    }
    sect_cps.push(u32_at(sed, ns * 4));

    // 떠 있는 그림: 위치 표(PlcSpaMom) + 그림 창고(OfficeArt)
    let spa_b = part(40);
    let nspa = spa_b.len().saturating_sub(4) / 30;
    let mut spa = HashMap::new();
    for i in 0..nspa {
        let at = (nspa + 1) * 4 + i * 26;
        let w = (i32_at(spa_b, at + 12) - i32_at(spa_b, at + 4)) as f32 / 20.0;
        let h = (i32_at(spa_b, at + 16) - i32_at(spa_b, at + 8)) as f32 / 20.0;
        spa.insert(u32_at(spa_b, i * 4), (u32_at(spa_b, at), w, h));
    }
    let mut shape_pib = HashMap::new();
    let mut bstore = Vec::new();
    office_art(part(50), &wd, &mut shape_pib, &mut bstore);

    let mut cx = Ctx {
        wd,
        data,
        text,
        fcs,
        piece_of,
        pieces,
        prcs,
        chpx,
        papx,
        styles,
        def_ftc,
        fonts,
        lists,
        lfos,
        counters: HashMap::new(),
        ccp,
        fnd,
        hdd,
        edn,
        sect_cps,
        sects,
        spa,
        shape_pib,
        bstore,
        chp_cache: HashMap::new(),
        base: Style::default(),
        doc: Document { title: title.into(), ..Default::default() },
    };

    // 바탕 글자 모양 = '보통' 스타일
    let normal = cx.style_chp(0);
    cx.doc.base_size = Some(normal.hps as f32 / 2.0);
    cx.doc.base_font = cx.font_of(&normal);
    cx.base = Style { size: cx.doc.base_size, font: cx.doc.base_font.clone(), ..Default::default() };
    if let Some(s) = cx.sects.first() {
        cx.doc.page = s.page;
    }

    cx.headers();
    let blocks = cx.story(0, ccp[0], Kind::Main);
    cx.doc.blocks = blocks;
    while matches!(cx.doc.blocks.last(), Some(Block::Para(p)) if p.inlines.is_empty()) {
        cx.doc.blocks.pop();
    }
    Ok(cx.doc)
}

/// 구역 서식 (쪽 크기·여백·나눔 방식)
fn section(g: &[u8]) -> Sect {
    let (mut xa, mut ya, mut l, mut r, mut t, mut b) = (12240i32, 15840i32, 1800i32, 1800i32, 1440i32, 1440i32);
    let (mut bkc, mut title_page) = (2, false);
    for (s, o) in sprms(g) {
        match s {
            0xB01F => xa = u16_at(o, 0) as i32,
            0xB020 => ya = u16_at(o, 0) as i32,
            0xB021 => l = u16_at(o, 0) as i32,
            0xB022 => r = u16_at(o, 0) as i32,
            0x9023 => t = i16_at(o, 0),
            0x9024 => b = i16_at(o, 0),
            0x3009 => bkc = u8_at(o, 0),
            0x300A => title_page = u8_at(o, 0) != 0,
            _ => {}
        }
    }
    let pt = |v: i32| v.abs() as f32 / 20.0;
    Sect { page: PageSetup { width: pt(xa), height: pt(ya), margin: [pt(t), pt(r), pt(b), pt(l)] }, bkc, title_page }
}

/// OfficeArt 묶음: 그림 창고(BStore)의 그림들과 도형 번호 → 그림 번호
fn office_art(d: &[u8], wd: &[u8], pib: &mut HashMap<usize, usize>, store: &mut Vec<Option<Vec<u8>>>) {
    fn walk(d: &[u8], wd: &[u8], depth: usize, pib: &mut HashMap<usize, usize>, store: &mut Vec<Option<Vec<u8>>>) {
        if depth > 16 {
            return;
        }
        for r in records(d) {
            match r.ty {
                0xF007 => {
                    let img = fbse_inline(r.body).or_else(|| {
                        let at = u32_at(r.body, 28);
                        let rec = records(wd.get(at..)?).into_iter().next()?;
                        blip_bytes(rec.ty, rec.instance, rec.body)
                    });
                    store.push(img);
                }
                0xF004 => {
                    let (mut id, mut p) = (None, None);
                    for k in records(r.body) {
                        match k.ty {
                            0xF00A => id = Some(u32_at(k.body, 0)),
                            0xF00B => {
                                for j in 0..k.instance as usize {
                                    if u16_at(k.body, j * 6) & 0x3FFF == 0x0104 {
                                        p = Some(u32_at(k.body, j * 6 + 2));
                                    }
                                }
                            }
                            _ => {}
                        }
                    }
                    if let (Some(id), Some(p)) = (id, p) {
                        pib.insert(id, p);
                    }
                    walk(r.body, wd, depth + 1, pib, store);
                }
                _ if r.container => walk(r.body, wd, depth + 1, pib, store),
                _ => {}
            }
        }
    }
    // 첫 묶음(DggContainer) 뒤로는 '그림판 표시 1바이트 + DgContainer'가 이어진다
    let first = records(d).into_iter().next();
    let Some(first) = first else { return };
    walk(first.body, wd, 0, pib, store);
    let mut p = 8 + first.body.len();
    while p + 9 <= d.len() {
        p += 1;
        let Some(r) = records(&d[p..]).into_iter().next() else { break };
        let len = 8 + r.body.len();
        walk(r.body, wd, 0, pib, store);
        p += len;
    }
}

impl Ctx {
    fn prm_grpprl(&self, piece: usize) -> &[u8] {
        let prm = self.pieces.get(piece).map_or(0, |p| p.prm);
        if prm & 1 == 1 { self.prcs.get(prm >> 1).map_or(&[], |v| v.as_slice()) } else { &[] }
    }

    fn style_chp(&self, istd: usize) -> Chp {
        let mut c = Chp { hps: 20, ftc: self.def_ftc, ..Default::default() };
        if let Some(s) = self.styles.get(istd) {
            c.apply(&s.chpx);
        }
        c
    }

    fn font_of(&self, c: &Chp) -> Option<String> {
        let f = |i: usize| self.fonts.get(i).map_or("", |s| s.as_str());
        font_pair(f(c.ftc[0]), f(c.ftc[1]))
    }

    /// 글자 하나(cp)의 글자 모양
    fn chp_at(&mut self, cp: usize, istd: usize) -> Chp {
        let piece = self.piece_of.get(cp).copied().unwrap_or(0) as usize;
        let fc = self.fcs.get(cp).copied().unwrap_or(0);
        let run = find_run(&self.chpx, fc);
        let key = (run.unwrap_or(usize::MAX), piece, istd);
        if let Some(c) = self.chp_cache.get(&key) {
            return c.clone();
        }
        let mut c = self.style_chp(istd);
        let g = run.map_or(&[][..], |r| {
            let (_, _, at, len) = self.chpx[r];
            self.wd.get(at..at + len).unwrap_or(&[])
        });
        // 글자 스타일이 있으면 먼저
        if let Some((_, o)) = sprms(g).into_iter().find(|(s, _)| *s == 0x4A30) {
            if let Some(s) = self.styles.get(u16_at(o, 0)) {
                c.apply(&s.chpx);
            }
        }
        c.apply(g);
        c.apply(self.prm_grpprl(piece));
        self.chp_cache.insert(key, c.clone());
        c
    }

    /// 문단 끝 표시 글자(cp)로 문단 모양을 구한다
    fn pap_at(&self, cp: usize) -> Pap {
        let fc = self.fcs.get(cp).copied().unwrap_or(0);
        let (istd, g) = match find_run(&self.papx, fc) {
            Some(r) if self.papx[r].3 >= 2 => {
                let (_, _, at, len) = self.papx[r];
                let b = self.wd.get(at..at + len).unwrap_or(&[]);
                (u16_at(b, 0), b.get(2..).unwrap_or(&[]))
            }
            _ => (0, &[][..]),
        };
        let piece = self.piece_of.get(cp).copied().unwrap_or(0) as usize;
        let prm = self.prm_grpprl(piece);
        let mut pap = Pap::default();
        if let Some(s) = self.styles.get(istd) {
            pap.apply(&s.papx, &self.data, false);
        }
        // 목록 수준의 들여쓰기는 스타일 다음, 직접 서식 앞
        let mut probe = pap.clone();
        probe.apply(g, &self.data, false);
        probe.apply(prm, &self.data, false);
        if let Some(l) = self.lvl(probe.ilfo, probe.ilvl) {
            pap.apply(&l.papx, &self.data, false);
        }
        pap.apply(g, &self.data, false);
        pap.apply(prm, &self.data, false);
        pap.istd = istd;
        pap
    }

    fn lvl(&self, ilfo: i32, ilvl: usize) -> Option<&Lvl> {
        if ilfo <= 0 {
            return None;
        }
        let lsid = self.lfos.get(ilfo as usize - 1)?;
        let lvls = self.lists.get(lsid)?;
        lvls.get(ilvl.min(lvls.len().saturating_sub(1)))
    }

    /// 목록 번호 글자 (번호를 하나 올린다)
    fn label(&mut self, ilfo: i32, ilvl: usize) -> Option<String> {
        let lsid = *self.lfos.get((ilfo as usize).checked_sub(1)?)?;
        let lvls = self.lists.get(&lsid)?.clone();
        if lvls.is_empty() {
            return None;
        }
        let l = ilvl.min(lvls.len() - 1);
        let cnt = self.counters.entry(lsid).or_insert([-1; 9]);
        cnt[l] = if cnt[l] < 0 { lvls[l].start } else { cnt[l] + 1 };
        for c in cnt.iter_mut().skip(l + 1) {
            *c = -1;
        }
        let cnt = *cnt;
        let mut s = String::new();
        for u in &lvls[l].xst {
            if (*u as usize) < 9 {
                let k = (*u as usize).min(lvls.len() - 1);
                let n = if cnt[k] < 0 { lvls[k].start } else { cnt[k] };
                s.push_str(&nfc_text(n, lvls[k].nfc));
            } else if lvls[l].nfc == 23 {
                s.push(bullet(*u));
            } else {
                s.push(char::from_u32(*u as u32).unwrap_or(' '));
            }
        }
        if s.trim().is_empty() {
            return None;
        }
        match lvls[l].follow {
            2 => {}
            1 => s.push(' '),
            _ => s.push_str("\u{a0} "),
        }
        Some(s)
    }

    fn style_of(&self, c: &Chp, link: Option<String>) -> Style {
        let size = Some(c.hps as f32 / 2.0).filter(|s| *s > 0.0 && Some(*s) != self.base.size);
        let font = self.font_of(c).filter(|f| Some(f) != self.base.font.as_ref());
        Style {
            bold: c.bold,
            italic: c.italic,
            underline: c.underline || link.is_some(),
            strike: c.strike,
            sup: c.iss == 1,
            sub: c.iss == 2,
            size,
            color: c.color.or(link.as_ref().map(|_| [0x05, 0x63, 0xC1])),
            highlight: c.highlight,
            font,
            link,
            ..Default::default()
        }
    }

    /// 글 속 그림 (Data 부분의 PICF + OfficeArt)
    fn picture(&mut self, at: usize) -> Option<Inline> {
        let d = &self.data;
        let lcb = u32_at(d, at);
        let cbh = u16_at(d, at + 4);
        let mm = i16_at(d, at + 6);
        let (gx, gy) = (i16_at(d, at + 28) as f32, i16_at(d, at + 30) as f32);
        let (mx, my) = (u16_at(d, at + 32), u16_at(d, at + 34));
        let sx = if mx == 0 { 1.0 } else { mx as f32 / 1000.0 };
        let sy = if my == 0 { 1.0 } else { my as f32 / 1000.0 };
        let (w, h) = (gx * sx / 20.0, gy * sy / 20.0);
        let mut p = at + cbh;
        if mm == 0x66 {
            p += 1 + u8_at(d, p);
        }
        let end = (at + lcb).min(d.len());
        let body = d.get(p..end)?;
        let bytes = if mm < 0x64 {
            Some(body.to_vec())
        } else {
            records(body).into_iter().find_map(|r| match r.ty {
                0xF007 => fbse_inline(r.body),
                0xF018..=0xF117 => blip_bytes(r.ty, r.instance, r.body),
                _ => None,
            })
        }?;
        let file = self.doc.add_image(bytes)?;
        let ok = |v: f32| (v > 0.5 && v < 5000.0).then_some(v);
        Some(Inline::Image(Image { file, width: ok(w), height: ok(h) }))
    }

    /// 떠 있는 그림 (글 속 위치 표시 0x08)
    fn floating(&mut self, cp: usize) -> Option<Block> {
        let (spid, w, h) = *self.spa.get(&cp)?;
        let pib = *self.shape_pib.get(&spid)?;
        let bytes = self.bstore.get(pib.checked_sub(1)?)?.clone()?;
        let file = self.doc.add_image(bytes)?;
        let ok = |v: f32| (v > 0.5 && v < 5000.0).then_some(v);
        Some(Block::Para(Para { inlines: vec![Inline::Image(Image { file, width: ok(w), height: ok(h) })], align: Align::Center, indent: 0.0 }))
    }

    /// 머리글·바닥글 (첫 구역의 것)
    fn headers(&mut self) {
        let base = self.ccp[0] + self.ccp[1];
        // 이야기 순서: 각주 구분선 6개, 그다음 구역마다 짝수·홀수 머리글, 짝수·홀수 바닥글, 첫 쪽 머리글·바닥글
        let hdd = self.hdd.clone();
        let story = |cx: &mut Ctx, i: usize| -> Option<Vec<Block>> {
            let (a, b) = (*hdd.get(i)?, *hdd.get(i + 1)?);
            if b <= a + 1 {
                return None;
            }
            let bl = cx.story(base + a, base + b, Kind::Other);
            let empty = bl.iter().all(|b| matches!(b, Block::Para(p) if p.inlines.iter().all(|i| matches!(i, Inline::Text(t, _) if t.trim().is_empty()))));
            (!empty).then_some(bl)
        };
        let title = self.sects.first().is_some_and(|s| s.title_page);
        let (h, f) = (story(self, 7), story(self, 9));
        let (hf, ff) = if title { (story(self, 10), story(self, 11)) } else { (None, None) };
        if h.is_some() || hf.is_some() {
            self.doc.header = Some(HeaderFooter { default: h.unwrap_or_default(), first: hf.or(if title { Some(Vec::new()) } else { None }) });
        }
        if f.is_some() || ff.is_some() {
            self.doc.footer = Some(HeaderFooter { default: f.unwrap_or_default(), first: ff.or(if title { Some(Vec::new()) } else { None }) });
        }
    }

    fn is_term(&self, cp: usize) -> bool {
        match self.text.get(cp) {
            Some(0x0D) | Some(0x07) => true,
            Some(0x0C) => self.sect_cps.contains(&(cp + 1)),
            None => true,
            _ => false,
        }
    }

    /// 글자 구간 하나(본문·각주·머리글)를 블록들로
    fn story(&mut self, start: usize, end: usize, kind: Kind) -> Vec<Block> {
        let end = end.min(self.text.len());
        let mut acc = Acc::default();
        let mut fields: Vec<Fld> = Vec::new();
        let mut next_sec = 1;
        let mut cp = start;
        while cp < end {
            if kind == Kind::Main {
                while next_sec < self.sects.len() && self.sect_cps[next_sec] <= cp {
                    let (prev, cur) = (self.sects[next_sec - 1].page, &self.sects[next_sec]);
                    acc.flush();
                    if cur.page != prev {
                        acc.out.push(Block::Section(cur.page));
                    } else if cur.bkc != 0 {
                        acc.out.push(Block::PageBreak);
                    }
                    next_sec += 1;
                }
            }
            let mut mark = cp;
            while mark < end && !self.is_term(mark) {
                mark += 1;
            }
            let mark_cp = mark.min(end - 1);
            let pap = self.pap_at(mark_cp);
            let depth = pap.depth();
            let in_tab = depth >= 1;
            if pap.break_before && !in_tab && kind == Kind::Main {
                acc.push(Block::PageBreak, false);
            }
            let mut inl: Vec<Inline> = Vec::new();
            let mut after: Vec<Block> = Vec::new();
            for c in cp..mark.min(end) {
                if self.text[c] == 0x0C && !fields.iter().any(|f| !f.sep) {
                    if !in_tab && kind == Kind::Main {
                        let part = std::mem::take(&mut inl);
                        let b = self.para_block(part, &pap, false);
                        acc.push(b, false);
                        acc.push(Block::PageBreak, false);
                    }
                    continue;
                }
                self.put_char(c, pap.istd, kind, &mut fields, &mut inl, &mut after);
            }
            let term = self.text.get(mark_cp).copied().unwrap_or(0x0D);
            let row_end = in_tab && if depth <= 1 { pap.ttp } else { pap.inner_ttp };
            if row_end {
                if depth <= 1 {
                    acc.end_row(pap.tap.clone());
                }
            } else {
                let b = self.para_block(inl, &pap, in_tab);
                acc.push(b, in_tab);
                for a in after {
                    acc.push(a, in_tab);
                }
                if in_tab && term == 0x07 && depth <= 1 {
                    acc.end_cell();
                }
            }
            cp = mark + 1;
        }
        acc.flush();
        acc.out
    }

    fn para_block(&mut self, mut inl: Vec<Inline>, pap: &Pap, in_tab: bool) -> Block {
        if let Some(l) = if pap.ilfo > 0 { self.label(pap.ilfo, pap.ilvl) } else { None } {
            let st = inl
                .iter()
                .find_map(|i| if let Inline::Text(_, s) = i { Some(Style { link: None, underline: false, ..s.clone() }) } else { None })
                .unwrap_or_default();
            inl.insert(0, Inline::Text(l, st));
        }
        let sti = self.styles.get(pap.istd).map_or(0, |s| s.sti);
        if (1..=9).contains(&sti) && !in_tab && !inl.is_empty() {
            return Block::Heading(sti as u8, inl);
        }
        let align = match pap.jc {
            1 => Align::Center,
            2 => Align::Right,
            3..=5 => Align::Justify,
            _ => Align::Left,
        };
        let left = if pap.ilfo > 0 { pap.left + pap.first.min(0) } else { pap.left };
        Block::Para(Para { inlines: inl, align, indent: left.max(0) as f32 / 20.0 })
    }

    fn put_char(&mut self, cp: usize, istd: usize, kind: Kind, fields: &mut Vec<Fld>, inl: &mut Vec<Inline>, after: &mut Vec<Block>) {
        let ch = self.text[cp];
        match ch {
            0x13 => {
                fields.push(Fld { instr: String::new(), sep: false, hide: false, link: None });
                return;
            }
            0x14 => {
                if let Some(f) = fields.last_mut() {
                    f.sep = true;
                    let ins = f.instr.trim().to_string();
                    let word = ins.split_whitespace().next().unwrap_or("").to_uppercase();
                    match word.as_str() {
                        "HYPERLINK" => f.link = hyperlink(&ins),
                        "PAGE" => {
                            inl.push(Inline::Field(Field::Page));
                            f.hide = true;
                        }
                        "NUMPAGES" | "SECTIONPAGES" => {
                            inl.push(Inline::Field(Field::Pages));
                            f.hide = true;
                        }
                        _ => {}
                    }
                }
                return;
            }
            0x15 => {
                fields.pop();
                return;
            }
            _ => {}
        }
        if let Some(top) = fields.last_mut() {
            if !top.sep {
                if let Some(c) = char::from_u32(ch as u32) {
                    top.instr.push(c);
                }
                return;
            }
        }
        if fields.iter().any(|f| !f.sep || f.hide) {
            return;
        }
        let chp = self.chp_at(cp, istd);
        let link = fields.iter().rev().find_map(|f| f.link.clone());
        if chp.spec {
            match ch {
                0x01 if !chp.data => {
                    if let Some(img) = chp.pic.and_then(|at| self.picture(at)) {
                        inl.push(img);
                    }
                }
                0x02 if kind == Kind::Main => {
                    let base_f = self.ccp[0];
                    let base_e = self.ccp[0] + self.ccp[1] + self.ccp[2] + self.ccp[3] + self.ccp[4];
                    let note = |(r, t): &(Vec<usize>, Vec<usize>), base: usize| {
                        let k = r.iter().position(|x| *x == cp)?;
                        Some((base + *t.get(k)?, base + *t.get(k + 1)?))
                    };
                    if let Some((a, b)) = note(&self.fnd, base_f).or_else(|| note(&self.edn, base_e)) {
                        let mut bl = self.story(a, b, Kind::Note);
                        while matches!(bl.last(), Some(Block::Para(p)) if p.inlines.is_empty()) {
                            bl.pop();
                        }
                        inl.push(Inline::Note(bl));
                    }
                }
                0x08 => {
                    if let Some(b) = self.floating(cp) {
                        after.push(b);
                    }
                }
                0x28 => {
                    if let Some((_, c)) = chp.symbol {
                        let st = self.style_of(&chp, link);
                        push_text(inl, &bullet(c as u16).to_string(), &Style { font: None, ..st });
                    }
                }
                _ => {}
            }
            return;
        }
        if chp.vanish {
            return;
        }
        let st = self.style_of(&chp, link);
        match ch {
            0x09 => push_text(inl, "\u{a0}\u{a0}\u{a0}\u{a0}", &st),
            0x0B => inl.push(Inline::Break),
            0x1E => push_text(inl, "\u{2011}", &st),
            0x1F => {}
            c if c < 0x20 => {}
            _ => {
                let mut s = String::from_utf16_lossy(&[ch]);
                if chp.caps {
                    s = s.to_uppercase();
                }
                push_text(inl, &s, &st);
            }
        }
    }
}

/// HYPERLINK "주소" → 주소 (\l 책갈피만 있으면 없음)
fn hyperlink(ins: &str) -> Option<String> {
    let rest = ins.trim_start()[9..].trim();
    if rest.starts_with("\\l") {
        return None;
    }
    let url = if let Some(r) = rest.strip_prefix('"') { r.split('"').next()? } else { rest.split_whitespace().next()? };
    (!url.is_empty()).then(|| url.to_string())
}

/// 표 줄들 → 표 블록: 칸 경계 x 좌표를 모아 격자를 만들고, 합친 칸을 처리한다
fn table_block(rows: Vec<(Vec<Vec<Block>>, Tap)>) -> Block {
    let mut xs: Vec<i32> = Vec::new();
    for (cells, tap) in &rows {
        let n = cells.len();
        xs.extend(tap.centers.iter().take(n + 1));
    }
    xs.sort();
    xs.dedup_by(|a, b| (*a - *b).abs() <= 20);
    if xs.len() < 2 {
        xs = vec![0, 2880];
    }
    let col_of = |x: i32| xs.iter().position(|v| (v - x).abs() <= 20).unwrap_or(0);
    let nrows = rows.len();
    let header_rows = rows.iter().take_while(|(_, t)| t.header).count();
    let mut out: Vec<RawCell> = Vec::new();
    for (r, (cells, tap)) in rows.into_iter().enumerate() {
        let ncell = cells.len();
        let mut prev: Option<usize> = None;
        for (i, blocks) in cells.into_iter().enumerate() {
            let (l, rr) = match (tap.centers.get(i), tap.centers.get(i + 1)) {
                (Some(a), Some(b)) => (*a, *b),
                _ => {
                    let last = tap.centers.last().copied().unwrap_or(0);
                    (last + (i as i32 - tap.centers.len() as i32 + 1) * 1440, last + (i as i32 - tap.centers.len() as i32 + 2) * 1440)
                }
            };
            let tc = tap.tc.get(i).cloned().unwrap_or_default();
            let (c0, c1) = (col_of(l), col_of(rr).max(col_of(l) + 1));
            // 옛 방식 가로 합침: 앞 칸에 붙인다
            if tc.hmerge >= 2 {
                if let Some(p) = prev {
                    let pc = &mut out[p];
                    pc.colspan = c1.saturating_sub(pc.col).max(1);
                    pc.width += (rr - l) as f32 / 20.0;
                    continue;
                }
            }
            // 세로 합침: 위 칸의 줄 수를 늘린다
            if tc.vmerge == 1 || tc.vmerge == 2 {
                if let Some(up) = out.iter_mut().rev().find(|c| c.col == c0 && c.row + c.rowspan == r) {
                    up.rowspan += 1;
                    continue;
                }
            }
            let ncols = xs.len() - 1;
            let edge = |k: usize| -> Line {
                // 위·왼쪽·아래·오른쪽 → 표 기본 테두리 번호
                let def = match k {
                    0 => if r == 0 { 0 } else { 4 },
                    1 => if c0 == 0 { 1 } else { 5 },
                    2 => if r + 1 == nrows { 2 } else { 4 },
                    _ => if c1 >= ncols || i + 1 == ncell { 3 } else { 5 },
                };
                tc.brc[k].or(tap.borders[def]).flatten()
            };
            out.push(RawCell {
                col: c0,
                row: r,
                colspan: c1 - c0,
                rowspan: 1,
                width: (rr - l).max(1) as f32 / 20.0,
                fill: tc.shade,
                stroke: Some([edge(1), edge(3), edge(0), edge(2)]),
                valign: match tc.valign {
                    1 => VAlign::Middle,
                    2 => VAlign::Bottom,
                    _ => VAlign::Top,
                },
                height: tap.height.unsigned_abs() as f32 / 20.0,
                blocks: drop_trailing_empty(blocks),
            });
            prev = Some(out.len() - 1);
        }
    }
    let mut t = build_table(out);
    if let Block::Table { header_rows: h, .. } = &mut t {
        *h = header_rows;
    }
    t
}

fn drop_trailing_empty(mut b: Vec<Block>) -> Vec<Block> {
    while b.len() > 1 && matches!(b.last(), Some(Block::Para(p)) if p.inlines.is_empty()) {
        b.pop();
    }
    b
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sprm_lengths() {
        // 굵게(1바이트), 글자 크기(2바이트), 색(4바이트), 가변 길이(길이 2 + 값)
        let g = [0x35, 0x08, 0x01, 0x43, 0x4A, 0x18, 0x00, 0x70, 0x68, 0x11, 0x22, 0x33, 0x00, 0x71, 0xCA, 0x02, 0xAA, 0xBB];
        let v = sprms(&g);
        assert_eq!(v.len(), 4);
        assert_eq!(v[1], (0x4A43, &[0x18, 0x00][..]));
        assert_eq!(v[3], (0xCA71, &[0xAA, 0xBB][..]));
        let mut c = Chp::default();
        c.apply(&g[..13]);
        assert!(c.bold);
        assert_eq!(c.hps, 24);
        assert_eq!(c.color, Some([0x11, 0x22, 0x33]));
        // 표 정의: 길이가 2바이트(값 + 1)
        let t = [0x08, 0xD6, 0x06, 0x00, 0x02, 0x00, 0x00, 0x10, 0x00, 0x35, 0x08, 0x00];
        let v = sprms(&t);
        assert_eq!(v[0].0, 0xD608);
        assert_eq!(v[0].1.len(), 5);
        assert_eq!(v[1].0, 0x0835);
    }

    #[test]
    fn fields_and_numbers() {
        assert_eq!(hyperlink(r#"HYPERLINK "https://a.b/c" \o "tip""#).as_deref(), Some("https://a.b/c"));
        assert_eq!(hyperlink(r#"HYPERLINK \l "_Toc1""#), None);
        assert_eq!(nfc_text(3, 0), "3");
        assert_eq!(nfc_text(4, 1), "IV");
        assert_eq!(nfc_text(2, 24), "나");
        assert_eq!(bullet(0xF0B7), '•');
        assert_eq!(shade(Some([0, 0, 0]), Some([255, 255, 255]), 8), Some([128, 128, 128]));
    }
}
