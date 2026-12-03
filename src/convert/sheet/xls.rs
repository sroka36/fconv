//! XLS(엑셀 97–2003, 'BIFF8') 읽기.
//!
//! DOC처럼 OLE 복합 파일이고, 안의 'Workbook' 부분이 레코드의 줄이다. 레코드 = 종류(2) + 길이(2) + 내용.
//!   앞부분(통합 문서 전체): 글꼴(FONT), 표시 형식(FORMAT), 칸 모양(XF), 색표(PALETTE),
//!                         시트 목록(BOUNDSHEET: 이름과 시트가 시작하는 위치), 공유 글자(SST)
//!   시트마다: 행(ROW), 열 너비(COLINFO), 합친 칸(MERGEDCELLS), 칸 값(LABELSST·NUMBER·RK·MULRK·FORMULA …)
//! 레코드는 8224바이트를 넘으면 CONTINUE 레코드로 이어진다. 공유 글자는 글자 중간에서 잘릴 수 있고,
//! 이어지는 부분 맨 앞에 '1바이트 글자인지 2바이트 글자인지' 표시가 새로 붙는다.

use std::io::Read;
use std::path::Path;
use std::rc::Rc;

use anyhow::{Context, Result, bail};

use super::{Book, Border, CellStyle, PALETTE, SCell, Sheet, Val, base_width_to_pt, digit_px, numfmt, width_to_pt};
use crate::convert::typeset::{Align, Style, VAlign};

fn u16_at(b: &[u8], i: usize) -> u16 {
    b.get(i..i + 2).map_or(0, |s| u16::from_le_bytes([s[0], s[1]]))
}
fn u32_at(b: &[u8], i: usize) -> u32 {
    b.get(i..i + 4).map_or(0, |s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}
fn f64_at(b: &[u8], i: usize) -> f64 {
    b.get(i..i + 8).map_or(0.0, |s| f64::from_le_bytes(s.try_into().unwrap()))
}

struct Rec<'a> {
    ty: u16,
    data: &'a [u8],
    /// 이 레코드에 이어지는 CONTINUE 레코드들
    cont: Vec<&'a [u8]>,
}

/// 레코드 목록 (CONTINUE는 앞 레코드에 붙인다)
fn records(b: &[u8], start: usize) -> Vec<(usize, Rec<'_>)> {
    let mut out: Vec<(usize, Rec)> = Vec::new();
    let mut i = start;
    while i + 4 <= b.len() {
        let ty = u16_at(b, i);
        let len = u16_at(b, i + 2) as usize;
        let data = &b[i + 4..(i + 4 + len).min(b.len())];
        if ty == 0x003C
            && let Some((_, last)) = out.last_mut()
        {
            last.cont.push(data);
        } else {
            out.push((i, Rec { ty, data, cont: Vec::new() }));
        }
        i += 4 + len;
        if ty == 0x000A && start != 0 {
            break; // 시트 하나만 읽을 때는 EOF에서 멈춘다
        }
    }
    out
}

/// CONTINUE로 나뉜 글자들을 읽는 도구
struct Frag<'a> {
    parts: Vec<&'a [u8]>,
    part: usize,
    pos: usize,
}

impl<'a> Frag<'a> {
    fn new(first: &'a [u8], cont: &[&'a [u8]]) -> Frag<'a> {
        let mut parts = vec![first];
        parts.extend_from_slice(cont);
        Frag { parts, part: 0, pos: 0 }
    }
    fn left(&self) -> usize {
        self.parts.get(self.part).map_or(0, |p| p.len().saturating_sub(self.pos))
    }
    fn next_part(&mut self) -> bool {
        if self.part + 1 < self.parts.len() {
            self.part += 1;
            self.pos = 0;
            true
        } else {
            false
        }
    }
    fn byte(&mut self) -> Option<u8> {
        while self.left() == 0 {
            if !self.next_part() {
                return None;
            }
        }
        let v = self.parts[self.part][self.pos];
        self.pos += 1;
        Some(v)
    }
    fn u16(&mut self) -> Option<u16> {
        Some(u16::from_le_bytes([self.byte()?, self.byte()?]))
    }
    fn u32(&mut self) -> Option<u32> {
        Some(u32::from_le_bytes([self.byte()?, self.byte()?, self.byte()?, self.byte()?]))
    }
    fn skip(&mut self, mut n: usize) {
        while n > 0 {
            if self.left() == 0 && !self.next_part() {
                return;
            }
            let k = n.min(self.left());
            self.pos += k;
            n -= k;
        }
    }
    /// XLUnicodeRichExtendedString: 글자 수(2) 표시(1) [조각 수(2)] [발음 정보 길이(4)] 글자 [조각] [발음 정보]
    fn string(&mut self) -> Option<String> {
        let cch = self.u16()? as usize;
        let flags = self.byte()?;
        let runs = if flags & 0x08 != 0 { self.u16()? as usize } else { 0 };
        let ext = if flags & 0x04 != 0 { self.u32()? as usize } else { 0 };
        let mut wide = flags & 0x01 != 0;
        let mut units: Vec<u16> = Vec::with_capacity(cch);
        while units.len() < cch {
            if self.left() == 0 {
                // 글자 중간에서 CONTINUE로 넘어가면 새 부분 맨 앞에 넓이 표시가 다시 온다
                if !self.next_part() {
                    break;
                }
                wide = self.parts[self.part].first().is_some_and(|f| f & 1 != 0);
                self.pos = 1;
                continue;
            }
            if wide {
                units.push(self.u16()?);
            } else {
                units.push(self.byte()? as u16);
            }
        }
        self.skip(runs * 4 + ext);
        Some(String::from_utf16_lossy(&units))
    }
}

/// 레코드 안의 짧은 글자: 글자 수(크기 n바이트) + 표시(1) + 글자
fn short_string(b: &[u8], at: usize, len_bytes: usize) -> String {
    let cch = if len_bytes == 1 { b.get(at).copied().unwrap_or(0) as usize } else { u16_at(b, at) as usize };
    let flags = b.get(at + len_bytes).copied().unwrap_or(0);
    let s = at + len_bytes + 1;
    if flags & 1 != 0 {
        let units: Vec<u16> = (0..cch).map(|k| u16_at(b, s + 2 * k)).collect();
        String::from_utf16_lossy(&units)
    } else {
        b.get(s..(s + cch).min(b.len())).map(|x| x.iter().map(|&c| c as char).collect()).unwrap_or_default()
    }
}

/// RK: 4바이트에 줄여 담은 숫자
fn rk(v: u32) -> f64 {
    let n = if v & 2 != 0 { ((v as i32) >> 2) as f64 } else { f64::from_bits(((v & 0xFFFF_FFFC) as u64) << 32) };
    if v & 1 != 0 { n / 100.0 } else { n }
}

fn error_text(code: u8) -> &'static str {
    match code {
        0x00 => "#NULL!",
        0x07 => "#DIV/0!",
        0x0F => "#VALUE!",
        0x17 => "#REF!",
        0x1D => "#NAME?",
        0x24 => "#NUM!",
        0x2A => "#N/A",
        _ => "#ERR",
    }
}

struct Globals {
    fonts: Vec<Style>,
    formats: std::collections::HashMap<u16, String>,
    xfs: Vec<Rc<CellStyle>>,
    sst: Vec<String>,
    date1904: bool,
    /// (이름, 시작 위치, 숨김)
    sheets: Vec<(String, usize, bool)>,
}

pub fn read(input: &Path) -> Result<Book> {
    let mut cf = cfb::open(input).context("XLS 파일을 열 수 없습니다")?;
    let name = ["Workbook", "Book", "WORKBOOK", "BOOK"].into_iter().find(|n| cf.exists(n)).context("엑셀 97–2003 파일이 아닙니다")?;
    if name.eq_ignore_ascii_case("book") {
        bail!("엑셀 5.0/95 형식(BIFF5)은 지원하지 않습니다. 엑셀에서 새 형식으로 저장해 주세요");
    }
    let mut buf = Vec::new();
    cf.open_stream(name)?.read_to_end(&mut buf)?;
    let recs = records(&buf, 0);
    let mut g = Globals { fonts: Vec::new(), formats: Default::default(), xfs: Vec::new(), sst: Vec::new(), date1904: false, sheets: Vec::new() };
    let mut palette = PALETTE;
    let mut raw_xfs: Vec<Vec<u8>> = Vec::new();
    let mut font_colors: Vec<usize> = Vec::new();
    for (_, r) in &recs {
        let d = r.data;
        match r.ty {
            0x002F => bail!("암호가 걸린 XLS 파일은 열 수 없습니다"),
            0x0022 => g.date1904 = u16_at(d, 0) == 1,
            0x0031 => {
                let mut s = Style::default();
                s.size = Some(u16_at(d, 0) as f32 / 20.0);
                let opts = u16_at(d, 2);
                s.italic = opts & 0x02 != 0;
                s.strike = opts & 0x08 != 0;
                let color = u16_at(d, 4) as usize;
                s.bold = u16_at(d, 6) >= 600;
                match u16_at(d, 8) {
                    1 => s.sup = true,
                    2 => s.sub = true,
                    _ => {}
                }
                s.underline = d.get(10).is_some_and(|&u| u != 0);
                s.font = Some(short_string(d, 14, 1));
                // 색은 색표(PALETTE)를 다 읽은 뒤에 정한다
                font_colors.push(color);
                g.fonts.push(s);
            }
            0x041E => {
                g.formats.insert(u16_at(d, 0), short_string(d, 2, 2));
            }
            0x00E0 => raw_xfs.push(d.to_vec()),
            0x0092 => {
                let n = u16_at(d, 0) as usize;
                for k in 0..n.min(56) {
                    let at = 2 + k * 4;
                    if let Some(c) = d.get(at..at + 3) {
                        palette[8 + k] = [c[0], c[1], c[2]];
                    }
                }
            }
            0x0085 => {
                let pos = u32_at(d, 0) as usize;
                let hidden = d.get(4).is_some_and(|&h| h & 3 != 0);
                let kind = d.get(5).copied().unwrap_or(0);
                if kind == 0 {
                    g.sheets.push((short_string(d, 6, 1), pos, hidden));
                }
            }
            0x00FC => {
                let mut f = Frag::new(d, &r.cont);
                let unique = u32_at(d, 4) as usize;
                f.skip(8);
                for _ in 0..unique {
                    match f.string() {
                        Some(s) => g.sst.push(s),
                        None => break,
                    }
                }
            }
            0x000A => break,
            _ => {}
        }
    }
    let color = |i: usize| -> Option<[u8; 3]> {
        match i {
            0..64 => Some(palette[i]),
            _ => None,
        }
    };
    // 글꼴 색 번호 → 색 (검정·자동은 없음으로)
    for (f, &ci) in g.fonts.iter_mut().zip(&font_colors) {
        f.color = color(ci).filter(|c| *c != [0, 0, 0]);
    }
    let font_of = |i: usize| -> Style {
        // 글꼴 번호 4는 없는 번호라 4 이상은 하나씩 당긴다
        let k = if i >= 4 { i - 1 } else { i };
        g.fonts.get(k).cloned().unwrap_or_default()
    };
    let line = |style: u32, col: u32| -> Border {
        let w = match style {
            0 => return None,
            7 => 0.25,
            1 | 3 | 4 | 9 | 11 => 0.5,
            2 | 8 | 10 | 12 | 13 => 1.0,
            5 | 6 => 1.5,
            _ => 0.5,
        };
        Some((w, color(col as usize).unwrap_or([0, 0, 0])))
    };
    for d in &raw_xfs {
        let ifmt = u16_at(d, 2);
        let fmt = g.formats.get(&ifmt).cloned().or_else(|| numfmt::builtin(ifmt as u32).map(String::from)).unwrap_or_default();
        let al = d.get(6).copied().unwrap_or(0);
        let b1 = u32_at(d, 10);
        let b2 = u32_at(d, 14);
        let fills = u16_at(d, 18) as u32;
        let pattern = b2 >> 26;
        let cs = CellStyle {
            font: font_of(u16_at(d, 0) as usize),
            fill: if pattern == 0 { None } else { color((fills & 0x7F) as usize) },
            border: [
                line(b1 & 0xF, (b1 >> 16) & 0x7F),
                line((b1 >> 4) & 0xF, (b1 >> 23) & 0x7F),
                line((b1 >> 8) & 0xF, b2 & 0x7F),
                line((b1 >> 12) & 0xF, (b2 >> 7) & 0x7F),
            ],
            align: match al & 7 {
                1 => Some(Align::Left),
                2 | 6 => Some(Align::Center),
                3 => Some(Align::Right),
                5 | 7 => Some(Align::Justify),
                _ => None,
            },
            valign: match (al >> 4) & 7 {
                0 => Some(VAlign::Top),
                1 | 3 | 4 => Some(VAlign::Middle),
                _ => None,
            },
            wrap: al & 0x08 != 0,
            fmt: if fmt == "General" { String::new() } else { fmt },
        };
        g.xfs.push(Rc::new(cs));
    }
    let base = font_of(0);
    let mut book = Book { date1904: g.date1904, font: Style { font: base.font.clone(), size: base.size, ..Default::default() }, ..Default::default() };
    for (name, pos, hidden) in &g.sheets {
        let mut sh = read_sheet(&buf, *pos, name, &g, digit_px(&base));
        sh.hidden = *hidden;
        sh.default_row_h = sh.default_row_h.max(base.size.unwrap_or(10.0) * 1.3);
        book.sheets.push(sh);
    }
    Ok(book)
}

fn read_sheet(buf: &[u8], pos: usize, name: &str, g: &Globals, mdw: f32) -> Sheet {
    let mut sh = Sheet::new(name);
    sh.default_col_w = base_width_to_pt(8.0, mdw);
    sh.default_row_h = 12.75;
    let style = |ixfe: u16| g.xfs.get(ixfe as usize).cloned().unwrap_or_default();
    let put = |sh: &mut Sheet, r: u16, c: u16, ixfe: u16, val: Val| {
        let style = style(ixfe);
        if val == Val::Empty && *style == CellStyle::default() {
            return;
        }
        sh.cells.insert((r as u32, c as u32), SCell { val, style, ..Default::default() });
    };
    let mut pending_formula: Option<(u16, u16, u16)> = None;
    for (_, rec) in records(buf, pos) {
        let d = rec.data;
        let (r, c, x) = (u16_at(d, 0), u16_at(d, 2), u16_at(d, 4));
        match rec.ty {
            0x0055 => sh.default_col_w = base_width_to_pt(u16_at(d, 0) as f32, mdw),
            0x0225 => sh.default_row_h = u16_at(d, 2) as f32 / 20.0,
            0x007D => {
                let (first, last, w, flags) = (u16_at(d, 0), u16_at(d, 2), u16_at(d, 4), u16_at(d, 8));
                for k in first..=last.min(255) {
                    if flags & 1 != 0 || w == 0 {
                        sh.hidden_cols.insert(k as u32);
                    } else {
                        sh.col_w.insert(k as u32, width_to_pt(w as f32 / 256.0, mdw));
                    }
                }
            }
            0x0208 => {
                let h = u16_at(d, 6);
                let flags = u32_at(d, 12);
                if flags & 0x20 != 0 {
                    sh.hidden_rows.insert(r as u32);
                }
                if h & 0x8000 == 0 {
                    sh.row_h.insert(r as u32, (h & 0x7FFF) as f32 / 20.0);
                }
            }
            0x00E5 => {
                let n = u16_at(d, 0) as usize;
                for k in 0..n {
                    let at = 2 + k * 8;
                    if at + 8 > d.len() {
                        break;
                    }
                    sh.merges.push([u16_at(d, at) as u32, u16_at(d, at + 4) as u32, u16_at(d, at + 2) as u32, u16_at(d, at + 6) as u32]);
                }
            }
            0x00FD => {
                let s = g.sst.get(u32_at(d, 6) as usize).cloned().unwrap_or_default();
                put(&mut sh, r, c, x, Val::Str(s));
            }
            0x0204 | 0x00D6 => put(&mut sh, r, c, x, Val::Str(short_string(d, 6, 2))),
            0x0203 => put(&mut sh, r, c, x, Val::Num(f64_at(d, 6))),
            0x027E => put(&mut sh, r, c, x, Val::Num(rk(u32_at(d, 6)))),
            0x00BD => {
                let n = (d.len().saturating_sub(6)) / 6;
                for k in 0..n {
                    let at = 4 + k * 6;
                    put(&mut sh, r, c + k as u16, u16_at(d, at), Val::Num(rk(u32_at(d, at + 2))));
                }
            }
            0x0205 => {
                let v = d.get(6).copied().unwrap_or(0);
                let val = if d.get(7) == Some(&1) { Val::Err(error_text(v).into()) } else { Val::Bool(v != 0) };
                put(&mut sh, r, c, x, val);
            }
            0x0201 => put(&mut sh, r, c, x, Val::Empty),
            0x00BE => {
                let n = (d.len().saturating_sub(6)) / 2;
                for k in 0..n {
                    put(&mut sh, r, c + k as u16, u16_at(d, 4 + k * 2), Val::Empty);
                }
            }
            0x0006 => {
                // 수식: 계산된 값만 쓴다. 결과가 글자면 다음 STRING 레코드에 있다
                let res = &d[6.min(d.len())..14.min(d.len())];
                if res.len() == 8 && res[6] == 0xFF && res[7] == 0xFF {
                    match res[0] {
                        0 => pending_formula = Some((r, c, x)),
                        1 => put(&mut sh, r, c, x, Val::Bool(res[2] != 0)),
                        2 => put(&mut sh, r, c, x, Val::Err(error_text(res[2]).into())),
                        _ => put(&mut sh, r, c, x, Val::Str(String::new())),
                    }
                } else {
                    put(&mut sh, r, c, x, Val::Num(f64_at(d, 6)));
                }
            }
            0x0207 => {
                if let Some((r, c, x)) = pending_formula.take() {
                    let mut f = Frag::new(d, &rec.cont);
                    let s = f.string().unwrap_or_default();
                    put(&mut sh, r, c, x, Val::Str(s));
                }
            }
            0x002B => sh.gridlines = u16_at(d, 0) == 1,
            0x00A1 => {
                let flags = u16_at(d, 10);
                if flags & 0x04 == 0 {
                    sh.landscape = Some(flags & 0x02 == 0);
                }
            }
            _ => {}
        }
    }
    sh
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rk_numbers() {
        assert_eq!(rk((123 << 2) | 2), 123.0);
        assert_eq!(rk((12345 << 2) | 3), 123.45);
        assert_eq!(rk((1.5f64.to_bits() >> 32) as u32), 1.5);
    }

    #[test]
    fn sst_across_continue() {
        // "가나다" (2바이트 글자) 중 "가나"가 첫 부분, "다"는 CONTINUE에 1바이트 표시 + 글자로
        let mut first = vec![3, 0, 1];
        first.extend_from_slice(&[0x00, 0xAC, 0x98, 0xB0]);
        let second = [1u8, 0xE4, 0xB2];
        let mut f = Frag::new(&first, &[&second]);
        assert_eq!(f.string().unwrap(), "가나다");
        // 1바이트 글자로 바뀌는 경우
        let first = [4u8, 0, 0, b'a', b'b'];
        let second = [0u8, b'c', b'd'];
        let mut f = Frag::new(&first, &[&second]);
        assert_eq!(f.string().unwrap(), "abcd");
    }
}
