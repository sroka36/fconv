//! WMF·EMF(Windows 그리기 명령 목록 그림) → SVG.
//!
//! 이 두 형식은 그림을 점(픽셀)으로 저장하지 않고 "펜을 고른다, 선을 긋는다, 글자를 쓴다"
//! 같은 Windows GDI 명령을 차례로 적어 둔다. 옛 Office 문서의 수식·차트·클립아트가 이 형식이다.
//! 명령을 하나씩 따라가며 같은 모양의 SVG 요소(<path>, <text>, <image>)로 옮긴다.
//!
//! - WMF: 16비트 시절 형식. 레코드 = 길이(2바이트 단위) + 명령 번호 + 인자들
//! - EMF: 32비트 형식. 레코드 = 종류 + 길이(바이트) + 인자들. 좌표 변환(world transform)도 있다.
//!   (요즘 Office는 EMF+ 명령을 주석 안에 함께 넣지만, 같은 그림을 보통 GDI 명령으로도 적어 둔다)
//! 잘라내기(clip), 래스터 연산(ROP) 같은 드문 기능은 무시한다.

use std::collections::HashMap;
use std::fmt::Write as _;

/// WMF·EMF인가?
pub fn is_metafile(b: &[u8]) -> bool {
    is_emf(b) || is_wmf(b)
}

fn is_emf(b: &[u8]) -> bool {
    b.len() > 88 && u32_at(b, 0) == 1 && &b[40..44] == b" EMF"
}

fn is_wmf(b: &[u8]) -> bool {
    b.len() > 18 && (u32_at(b, 0) == 0x9AC6_CDD7 || (u16_at(b, 0) <= 2 && u16_at(b, 2) == 9))
}

/// WMF·EMF 바이트 → SVG 글. 알아볼 수 없으면 None
pub fn to_svg(b: &[u8]) -> Option<String> {
    let svg = if is_emf(b) { emf(b)? } else if is_wmf(b) { wmf(b)? } else { return None };
    (!svg.body.is_empty()).then(|| svg.finish())
}

fn u16_at(b: &[u8], i: usize) -> u16 {
    b.get(i..i + 2).map_or(0, |s| u16::from_le_bytes([s[0], s[1]]))
}
fn i16_at(b: &[u8], i: usize) -> i16 {
    u16_at(b, i) as i16
}
fn u32_at(b: &[u8], i: usize) -> u32 {
    b.get(i..i + 4).map_or(0, |s| u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}
fn i32_at(b: &[u8], i: usize) -> i32 {
    u32_at(b, i) as i32
}
fn f32_at(b: &[u8], i: usize) -> f32 {
    f32::from_bits(u32_at(b, i))
}

type Rgb = [u8; 3];

fn colorref(v: u32) -> Rgb {
    [v as u8, (v >> 8) as u8, (v >> 16) as u8]
}

fn hex(c: Rgb) -> String {
    format!("#{:02x}{:02x}{:02x}", c[0], c[1], c[2])
}

fn esc(s: &str) -> String {
    s.chars()
        .filter(|c| !c.is_control())
        .map(|c| match c {
            '&' => "&amp;".to_string(),
            '<' => "&lt;".to_string(),
            '>' => "&gt;".to_string(),
            '"' => "&quot;".to_string(),
            c => c.to_string(),
        })
        .collect()
}

#[derive(Clone, Debug)]
struct Pen {
    color: Rgb,
    /// 논리 단위 두께 (0이면 1장치 픽셀)
    width: f64,
    style: u32,
}

#[derive(Clone, Debug)]
struct Brush {
    color: Rgb,
    /// false = 빈 붓
    solid: bool,
}

#[derive(Clone, Debug)]
struct Font {
    /// 논리 단위 높이 (음수 = 글자 높이, 양수 = 줄 높이)
    height: f64,
    weight: i32,
    italic: bool,
    underline: bool,
    strike: bool,
    /// 10분의 1도
    escapement: f64,
    face: String,
}

#[derive(Clone, Debug)]
enum Obj {
    Pen(Pen),
    Brush(Brush),
    Font(Font),
    Other,
}

/// 좌표계와 그리기 상태 (SaveDC/RestoreDC로 쌓인다)
#[derive(Clone, Debug)]
struct State {
    pen: Pen,
    brush: Brush,
    font: Font,
    text_color: Rgb,
    text_align: u32,
    winding: bool,
    map_mode: u32,
    win_org: (f64, f64),
    win_ext: (f64, f64),
    vp_org: (f64, f64),
    vp_ext: (f64, f64),
    /// 세계 변환 [m11, m12, m21, m22, dx, dy]
    xf: [f64; 6],
    cur: (f64, f64),
}

impl Default for State {
    fn default() -> Self {
        State {
            pen: Pen { color: [0, 0, 0], width: 0.0, style: 0 },
            brush: Brush { color: [255, 255, 255], solid: true },
            font: Font { height: 12.0, weight: 400, italic: false, underline: false, strike: false, escapement: 0.0, face: String::new() },
            text_color: [0, 0, 0],
            text_align: 0,
            winding: false,
            map_mode: 1,
            win_org: (0.0, 0.0),
            win_ext: (1.0, 1.0),
            vp_org: (0.0, 0.0),
            vp_ext: (1.0, 1.0),
            xf: [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
            cur: (0.0, 0.0),
        }
    }
}

struct Svg {
    /// 출력 좌표 범위 (x, y, 폭, 높이)
    view: (f64, f64, f64, f64),
    /// 실제 크기(pt)
    size: (f64, f64),
    body: String,
    st: State,
    stack: Vec<State>,
    objs: HashMap<u32, Obj>,
    /// 경로 기록 중이면 그 내용
    path: Option<String>,
    /// 장치 픽셀 하나의 출력 단위 크기
    px: f64,
    /// EMF의 고정 단위 지도 방식에서 1논리 단위가 몇 장치 픽셀인지
    dev_per_mm: (f64, f64),
}

impl Svg {
    fn new() -> Svg {
        Svg {
            view: (0.0, 0.0, 1.0, 1.0),
            size: (72.0, 72.0),
            body: String::new(),
            st: State::default(),
            stack: Vec::new(),
            objs: HashMap::new(),
            path: None,
            px: 1.0,
            dev_per_mm: (3.78, 3.78),
        }
    }

    fn finish(&self) -> String {
        let (x, y, w, h) = self.view;
        format!(
            "<svg xmlns=\"http://www.w3.org/2000/svg\" xmlns:xlink=\"http://www.w3.org/1999/xlink\" width=\"{:.2}pt\" height=\"{:.2}pt\" viewBox=\"{x:.2} {y:.2} {:.2} {:.2}\" overflow=\"hidden\">{}</svg>",
            self.size.0.max(1.0),
            self.size.1.max(1.0),
            w.abs().max(1e-3),
            h.abs().max(1e-3),
            self.body
        )
    }

    /// 논리 좌표 → 출력 좌표
    fn pt(&self, x: f64, y: f64) -> (f64, f64) {
        let s = &self.st;
        let m = s.xf;
        let (x, y) = (x * m[0] + y * m[2] + m[4], x * m[1] + y * m[3] + m[5]);
        match s.map_mode {
            // 고정 단위: 0.1mm, 0.01mm, 0.01인치, 0.001인치, 1/1440인치 — y가 위로 자란다
            2..=6 => {
                let mm = match s.map_mode {
                    2 => 0.1,
                    3 => 0.01,
                    4 => 0.254,
                    5 => 0.0254,
                    _ => 25.4 / 1440.0,
                };
                (
                    (x - s.win_org.0) * mm * self.dev_per_mm.0 + s.vp_org.0,
                    -(y - s.win_org.1) * mm * self.dev_per_mm.1 + s.vp_org.1,
                )
            }
            7 | 8 => {
                let (sx, sy) = self.scale();
                ((x - s.win_org.0) * sx + s.vp_org.0, (y - s.win_org.1) * sy + s.vp_org.1)
            }
            _ => (x - s.win_org.0 + s.vp_org.0, y - s.win_org.1 + s.vp_org.1),
        }
    }

    fn scale(&self) -> (f64, f64) {
        let s = &self.st;
        match s.map_mode {
            7 | 8 => {
                let sx = if s.win_ext.0 != 0.0 { s.vp_ext.0 / s.win_ext.0 } else { 1.0 };
                let sy = if s.win_ext.1 != 0.0 { s.vp_ext.1 / s.win_ext.1 } else { 1.0 };
                if s.map_mode == 7 {
                    // 같은 비율: 작은 쪽에 맞춘다
                    let k = sx.abs().min(sy.abs());
                    (k * sx.signum(), k * sy.signum())
                } else {
                    (sx, sy)
                }
            }
            2..=6 => (self.dev_per_mm.0, -self.dev_per_mm.1),
            _ => (1.0, 1.0),
        }
    }

    /// 논리 단위 길이 → 출력 길이
    fn len(&self, v: f64) -> f64 {
        let m = self.st.xf;
        let k = (m[0] * m[3] - m[1] * m[2]).abs().sqrt().max(1e-9);
        let (sx, sy) = self.scale();
        let mm = match self.st.map_mode {
            2 => 0.1,
            3 => 0.01,
            4 => 0.254,
            5 => 0.0254,
            6 => 25.4 / 1440.0,
            _ => 1.0,
        };
        v.abs() * k * ((sx.abs() + sy.abs()) / 2.0) * mm
    }

    fn stroke_attr(&self) -> String {
        let p = &self.st.pen;
        if p.style & 0xF == 5 {
            return "stroke=\"none\"".into();
        }
        let w = if p.width <= 0.0 { self.px } else { self.len(p.width).max(self.px * 0.5) };
        let dash = match p.style & 0xF {
            1 => format!(" stroke-dasharray=\"{:.2} {:.2}\"", w * 3.0, w),
            2 => format!(" stroke-dasharray=\"{:.2} {:.2}\"", w, w),
            3 => format!(" stroke-dasharray=\"{:.2} {:.2} {:.2} {:.2}\"", w * 3.0, w, w, w),
            4 => format!(" stroke-dasharray=\"{:.2} {:.2} {:.2} {:.2} {:.2} {:.2}\"", w * 3.0, w, w, w, w, w),
            _ => String::new(),
        };
        // 끝·이음 모양: 둥글게(0)가 기본, 평평(0x200)·각진(0x100)
        let cap = match p.style & 0xF00 {
            0x100 => "square",
            0x200 => "butt",
            _ => "round",
        };
        let join = match p.style & 0xF000 {
            0x1000 => "bevel",
            0x2000 => "miter",
            _ => "round",
        };
        format!("stroke=\"{}\" stroke-width=\"{w:.2}\" stroke-linecap=\"{cap}\" stroke-linejoin=\"{join}\"{dash}", hex(p.color))
    }

    fn fill_attr(&self) -> String {
        let b = &self.st.brush;
        let rule = if self.st.winding { "" } else { " fill-rule=\"evenodd\"" };
        if b.solid { format!("fill=\"{}\"{rule}", hex(b.color)) } else { "fill=\"none\"".into() }
    }

    /// 도형 하나: 경로 기록 중이면 경로에 더하고, 아니면 바로 그린다
    fn shape(&mut self, d: &str, fill: bool, stroke: bool) {
        if let Some(p) = self.path.as_mut() {
            p.push_str(d);
            return;
        }
        let f = if fill { self.fill_attr() } else { "fill=\"none\"".into() };
        let s = if stroke { self.stroke_attr() } else { "stroke=\"none\"".into() };
        let _ = write!(self.body, "<path d=\"{d}\" {f} {s}/>");
    }

    fn poly_d(&self, pts: &[(f64, f64)], close: bool) -> String {
        let mut d = String::new();
        for (i, (x, y)) in pts.iter().enumerate() {
            let (x, y) = self.pt(*x, *y);
            let _ = write!(d, "{}{x:.2} {y:.2} ", if i == 0 { "M" } else { "L" });
        }
        if close {
            d.push('Z');
        }
        d
    }

    fn polygon(&mut self, pts: &[(f64, f64)]) {
        if pts.len() >= 2 {
            let d = self.poly_d(pts, true);
            self.shape(&d, true, true);
        }
    }

    fn polyline(&mut self, pts: &[(f64, f64)]) {
        if pts.len() >= 2 {
            let d = self.poly_d(pts, false);
            self.shape(&d, false, true);
        }
    }

    fn bezier(&mut self, pts: &[(f64, f64)], from_cur: bool) {
        let mut d = String::new();
        let mut all: Vec<(f64, f64)> = Vec::new();
        if from_cur {
            all.push(self.st.cur);
        }
        all.extend_from_slice(pts);
        if all.len() < 4 {
            return;
        }
        let (x, y) = self.pt(all[0].0, all[0].1);
        let _ = write!(d, "M{x:.2} {y:.2} ");
        for c in all[1..].chunks(3) {
            if c.len() == 3 {
                let p: Vec<(f64, f64)> = c.iter().map(|p| self.pt(p.0, p.1)).collect();
                let _ = write!(d, "C{:.2} {:.2} {:.2} {:.2} {:.2} {:.2} ", p[0].0, p[0].1, p[1].0, p[1].1, p[2].0, p[2].1);
            }
        }
        if let Some(last) = all.last() {
            self.st.cur = *last;
        }
        self.shape(&d, false, true);
    }

    fn rect(&mut self, l: f64, t: f64, r: f64, b: f64, rx: f64, ry: f64) {
        let (x1, y1) = self.pt(l, t);
        let (x2, y2) = self.pt(r, b);
        let (x, y, w, h) = (x1.min(x2), y1.min(y2), (x2 - x1).abs(), (y2 - y1).abs());
        if rx > 0.0 || ry > 0.0 {
            let (rx, ry) = (self.len(rx / 2.0).min(w / 2.0), self.len(ry / 2.0).min(h / 2.0));
            let d = format!(
                "M{:.2} {y:.2} H{:.2} A{rx:.2} {ry:.2} 0 0 1 {:.2} {:.2} V{:.2} A{rx:.2} {ry:.2} 0 0 1 {:.2} {:.2} H{:.2} A{rx:.2} {ry:.2} 0 0 1 {x:.2} {:.2} V{:.2} A{rx:.2} {ry:.2} 0 0 1 {:.2} {y:.2} Z",
                x + rx,
                x + w - rx,
                x + w,
                y + ry,
                y + h - ry,
                x + w - rx,
                y + h,
                x + rx,
                y + h - ry,
                y + ry,
                x + rx
            );
            self.shape(&d, true, true);
        } else {
            let d = format!("M{x:.2} {y:.2} H{:.2} V{:.2} H{x:.2} Z", x + w, y + h);
            self.shape(&d, true, true);
        }
    }

    fn ellipse(&mut self, l: f64, t: f64, r: f64, b: f64) {
        let (x1, y1) = self.pt(l, t);
        let (x2, y2) = self.pt(r, b);
        let (cx, cy, rx, ry) = ((x1 + x2) / 2.0, (y1 + y2) / 2.0, (x2 - x1).abs() / 2.0, (y2 - y1).abs() / 2.0);
        let d = format!(
            "M{:.2} {cy:.2} A{rx:.2} {ry:.2} 0 1 0 {:.2} {cy:.2} A{rx:.2} {ry:.2} 0 1 0 {:.2} {cy:.2} Z",
            cx - rx,
            cx + rx,
            cx - rx
        );
        self.shape(&d, true, true);
    }

    /// 호·부채꼴·활꼴: 상자(l,t,r,b) 안 타원에서 (sx,sy) 방향부터 (ex,ey) 방향까지 반시계로
    #[allow(clippy::too_many_arguments)]
    fn arc(&mut self, l: f64, t: f64, r: f64, b: f64, sx: f64, sy: f64, ex: f64, ey: f64, kind: u8) {
        let (x1, y1) = self.pt(l, t);
        let (x2, y2) = self.pt(r, b);
        let (cx, cy, rx, ry) = ((x1 + x2) / 2.0, (y1 + y2) / 2.0, (x2 - x1).abs() / 2.0, (y2 - y1).abs() / 2.0);
        if rx <= 0.0 || ry <= 0.0 {
            return;
        }
        let (sx, sy) = self.pt(sx, sy);
        let (ex, ey) = self.pt(ex, ey);
        let a1 = (sy - cy).atan2(sx - cx);
        let a2 = (ey - cy).atan2(ex - cx);
        let on = |a: f64| (cx + rx * a.cos(), cy + ry * a.sin());
        let (p1, p2) = (on(a1), on(a2));
        // 화면 좌표(y 아래)에서 반시계 = 각도가 줄어드는 쪽
        let mut sweep = a1 - a2;
        while sweep <= 0.0 {
            sweep += std::f64::consts::TAU;
        }
        let large = if sweep > std::f64::consts::PI { 1 } else { 0 };
        let mut d = format!("M{:.2} {:.2} A{rx:.2} {ry:.2} 0 {large} 0 {:.2} {:.2}", p1.0, p1.1, p2.0, p2.1);
        match kind {
            1 => {
                let _ = write!(d, " L{cx:.2} {cy:.2} Z");
            }
            2 => d.push_str(" Z"),
            _ => {}
        }
        self.shape(&d, kind != 0, true);
    }

    #[allow(clippy::too_many_arguments)]
    fn text(&mut self, x: f64, y: f64, s: &str, dx: Option<&[f64]>) {
        let s = s.trim_end_matches('\0');
        if s.trim().is_empty() {
            return;
        }
        let f = self.st.font.clone();
        let (px, py) = if self.st.text_align & 1 != 0 { self.pt(self.st.cur.0, self.st.cur.1) } else { self.pt(x, y) };
        let mut size = self.len(f.height);
        if f.height > 0.0 {
            size *= 0.82; // 줄 높이 → 글자 높이 (대략)
        }
        if size <= 0.0 {
            size = self.px * 12.0;
        }
        let anchor = match self.st.text_align & 6 {
            6 => "middle",
            2 => "end",
            _ => "start",
        };
        let baseline = match self.st.text_align & 24 {
            24 => "alphabetic",
            8 => "text-after-edge",
            _ => "text-before-edge",
        };
        let mut attrs = format!(
            "x=\"{px:.2}\" y=\"{py:.2}\" font-size=\"{size:.2}\" fill=\"{}\" text-anchor=\"{anchor}\" dominant-baseline=\"{baseline}\"",
            hex(self.st.text_color)
        );
        if !f.face.is_empty() {
            let _ = write!(attrs, " font-family=\"{}\"", esc(&f.face));
        }
        if f.weight >= 600 {
            attrs.push_str(" font-weight=\"bold\"");
        }
        if f.italic {
            attrs.push_str(" font-style=\"italic\"");
        }
        if f.underline || f.strike {
            let _ = write!(attrs, " text-decoration=\"{}\"", if f.underline { "underline" } else { "line-through" });
        }
        let rot = -f.escapement / 10.0 * self.scale().1.signum();
        if rot.abs() > 0.01 {
            let _ = write!(attrs, " transform=\"rotate({rot:.2} {px:.2} {py:.2})\"");
        }
        // 글자 간격 목록이 있으면 글자마다 x를 정한다 (수식 기호 배치에 중요)
        if let Some(dx) = dx.filter(|d| d.len() >= s.chars().count() && s.chars().count() > 1 && anchor == "start") {
            let mut xs = Vec::new();
            let mut acc = 0.0;
            for d in dx.iter().take(s.chars().count()) {
                xs.push(format!("{:.2}", px + acc));
                acc += self.len(*d) * self.scale().0.signum();
            }
            attrs = attrs.replacen(&format!("x=\"{px:.2}\""), &format!("x=\"{}\"", xs.join(" ")), 1);
        }
        let _ = write!(self.body, "<text {attrs} xml:space=\"preserve\">{}</text>", esc(s));
    }

    /// DIB(장치 독립 비트맵) → (l,t)-(r,b) 상자에 그림
    fn image(&mut self, bmi: &[u8], bits: &[u8], l: f64, t: f64, w: f64, h: f64) {
        let Some(png) = dib_png(bmi, bits) else { return };
        let (x1, y1) = self.pt(l, t);
        let (x2, y2) = self.pt(l + w, t + h);
        let (x, y, w, h) = (x1.min(x2), y1.min(y2), (x2 - x1).abs(), (y2 - y1).abs());
        if w <= 0.0 || h <= 0.0 {
            return;
        }
        let _ = write!(
            self.body,
            "<image x=\"{x:.2}\" y=\"{y:.2}\" width=\"{w:.2}\" height=\"{h:.2}\" preserveAspectRatio=\"none\" xlink:href=\"data:image/png;base64,{}\"/>",
            base64(&png)
        );
    }

    fn select(&mut self, h: u32) {
        if h & 0x8000_0000 != 0 {
            // 기본 제공 개체
            match h & 0xFF {
                0 => self.st.brush = Brush { color: [255, 255, 255], solid: true },
                1 => self.st.brush = Brush { color: [192, 192, 192], solid: true },
                2 => self.st.brush = Brush { color: [128, 128, 128], solid: true },
                3 => self.st.brush = Brush { color: [64, 64, 64], solid: true },
                4 => self.st.brush = Brush { color: [0, 0, 0], solid: true },
                5 => self.st.brush = Brush { color: [0, 0, 0], solid: false },
                6 => self.st.pen = Pen { color: [255, 255, 255], width: 0.0, style: 0 },
                7 => self.st.pen = Pen { color: [0, 0, 0], width: 0.0, style: 0 },
                8 => self.st.pen = Pen { color: [0, 0, 0], width: 0.0, style: 5 },
                _ => {}
            }
            return;
        }
        match self.objs.get(&h) {
            Some(Obj::Pen(p)) => self.st.pen = p.clone(),
            Some(Obj::Brush(b)) => self.st.brush = b.clone(),
            Some(Obj::Font(f)) => self.st.font = f.clone(),
            _ => {}
        }
    }

    fn path_end(&mut self, fill: bool, stroke: bool) {
        if let Some(d) = self.path.take() {
            if !d.is_empty() {
                self.shape(&d, fill, stroke);
            }
        }
    }
}

fn logfont(b: &[u8], at: usize, wide: bool) -> Font {
    let face = if wide {
        let w: Vec<u16> = (0..32).map(|i| u16_at(b, at + 28 + i * 2)).take_while(|c| *c != 0).collect();
        String::from_utf16_lossy(&w)
    } else {
        let s: Vec<u8> = b.get(at + 18..).unwrap_or(&[]).iter().take(32).copied().take_while(|c| *c != 0).collect();
        decode_ansi(&s)
    };
    let (h, esc_, w8, it, ul, so) = if wide {
        (i32_at(b, at) as f64, i32_at(b, at + 8) as f64, i32_at(b, at + 16), b.get(at + 20), b.get(at + 21), b.get(at + 22))
    } else {
        (i16_at(b, at) as f64, i16_at(b, at + 4) as f64, i16_at(b, at + 8) as i32, b.get(at + 10), b.get(at + 11), b.get(at + 12))
    };
    Font {
        height: h,
        weight: w8,
        italic: it.is_some_and(|v| *v != 0),
        underline: ul.is_some_and(|v| *v != 0),
        strike: so.is_some_and(|v| *v != 0),
        escapement: esc_,
        face,
    }
}

/// 8비트 글자 (한국어 Windows 기본 코드 페이지 CP949로 본다)
fn decode_ansi(s: &[u8]) -> String {
    if s.iter().all(|c| c.is_ascii()) {
        return String::from_utf8_lossy(s).into_owned();
    }
    let (t, _, bad) = encoding_rs::EUC_KR.decode(s);
    if bad { s.iter().map(|c| *c as char).collect() } else { t.into_owned() }
}

// ───────────── EMF ─────────────

fn emf(b: &[u8]) -> Option<Svg> {
    let mut g = Svg::new();
    let bounds = (i32_at(b, 8) as f64, i32_at(b, 12) as f64, i32_at(b, 16) as f64, i32_at(b, 20) as f64);
    let frame = (i32_at(b, 24) as f64, i32_at(b, 28) as f64, i32_at(b, 32) as f64, i32_at(b, 36) as f64);
    let dev = (i32_at(b, 72) as f64, i32_at(b, 76) as f64);
    let mm = (i32_at(b, 80) as f64, i32_at(b, 84) as f64);
    if dev.0 > 0.0 && mm.0 > 0.0 && dev.1 > 0.0 && mm.1 > 0.0 {
        g.dev_per_mm = (dev.0 / mm.0, dev.1 / mm.1);
    }
    // 보이는 범위: 프레임(0.01mm)을 장치 픽셀로, 없으면 bounds
    let fw = frame.2 - frame.0;
    let fh = frame.3 - frame.1;
    if fw > 0.0 && fh > 0.0 {
        let k = (g.dev_per_mm.0 / 100.0, g.dev_per_mm.1 / 100.0);
        g.view = (frame.0 * k.0, frame.1 * k.1, fw * k.0, fh * k.1);
        g.size = (fw / 100.0 / 25.4 * 72.0, fh / 100.0 / 25.4 * 72.0);
    } else {
        g.view = (bounds.0, bounds.1, bounds.2 - bounds.0 + 1.0, bounds.3 - bounds.1 + 1.0);
        g.size = (g.view.2 / g.dev_per_mm.0 / 25.4 * 72.0, g.view.3 / g.dev_per_mm.1 / 25.4 * 72.0);
    }
    g.px = (g.view.2 / g.size.0.max(1.0) * 0.75).max(1e-3); // 0.75pt 정도
    let mut i = 0usize;
    let mut guard = 0;
    while i + 8 <= b.len() && guard < 2_000_000 {
        guard += 1;
        let ty = u32_at(b, i);
        let size = u32_at(b, i + 4) as usize;
        if size < 8 || i + size > b.len() {
            break;
        }
        let r = &b[i..i + size];
        i += size;
        let p = |k: usize| i32_at(r, 8 + k * 4) as f64;
        match ty {
            14 => break, // EOF
            2..=6 | 85..=89 => {
                // POLY*: bounds(16) count 점들 (16비트 판은 점이 짧다)
                let small = ty >= 85;
                let n = u32_at(r, 24) as usize;
                let pts = points(r, 28, n, small);
                match ty {
                    3 | 86 => g.polygon(&pts),
                    4 | 87 => g.polyline(&pts),
                    2 | 85 => g.bezier(&pts, false),
                    5 | 88 => g.bezier(&pts, true),
                    _ => {
                        // POLYLINETO: 지금 위치에서 시작
                        let mut all = vec![g.st.cur];
                        all.extend_from_slice(&pts);
                        if let Some(l) = pts.last() {
                            g.st.cur = *l;
                        }
                        if g.path.is_some() {
                            let d: String = pts
                                .iter()
                                .map(|q| {
                                    let (x, y) = g.pt(q.0, q.1);
                                    format!("L{x:.2} {y:.2} ")
                                })
                                .collect();
                            g.shape(&d, false, true);
                        } else {
                            g.polyline(&all);
                        }
                    }
                }
            }
            7 | 8 | 90 | 91 => {
                // POLYPOLY*: bounds(16) 묶음 수, 전체 점 수, 묶음마다 점 수, 점들
                let small = ty >= 90;
                let groups = u32_at(r, 24) as usize;
                let total = u32_at(r, 28) as usize;
                let counts: Vec<usize> = (0..groups.min(100_000)).map(|k| u32_at(r, 32 + k * 4) as usize).collect();
                let all = points(r, 32 + groups * 4, total, small);
                let mut at = 0;
                let close = ty == 8 || ty == 91;
                let mut d = String::new();
                for c in counts {
                    if at + c > all.len() {
                        break;
                    }
                    d.push_str(&g.poly_d(&all[at..at + c], close));
                    at += c;
                }
                g.shape(&d, close, true);
            }
            9 => g.st.win_ext = (p(0), p(1)),
            10 => g.st.win_org = (p(0), p(1)),
            11 => g.st.vp_ext = (p(0), p(1)),
            12 => g.st.vp_org = (p(0), p(1)),
            17 => g.st.map_mode = u32_at(r, 8),
            19 => g.st.winding = u32_at(r, 8) == 2,
            22 => g.st.text_align = u32_at(r, 8),
            24 => g.st.text_color = colorref(u32_at(r, 8)),
            27 => g.st.cur = (p(0), p(1)),
            33 => g.stack.push(g.st.clone()),
            34 => {
                // RESTOREDC: 음수 = 몇 단계 위
                let n = i32_at(r, 8);
                let k = if n < 0 { (-n) as usize } else { 1 };
                for _ in 0..k {
                    if let Some(s) = g.stack.pop() {
                        g.st = s;
                    }
                }
            }
            35 => g.st.xf = xform(r, 8),
            36 => {
                let m = xform(r, 8);
                match u32_at(r, 32) {
                    1 => g.st.xf = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0],
                    2 => g.st.xf = mul(m, g.st.xf),
                    3 => g.st.xf = mul(g.st.xf, m),
                    4 => g.st.xf = m,
                    _ => {}
                }
            }
            37 => g.select(u32_at(r, 8)),
            38 => {
                let pen = Pen { style: u32_at(r, 12), width: i32_at(r, 16) as f64, color: colorref(u32_at(r, 24)) };
                g.objs.insert(u32_at(r, 8), Obj::Pen(pen));
            }
            95 => {
                // EXTCREATEPEN: ih, offBmi, cbBmi, offBits, cbBits, LOGPENEX(style, width, brushStyle, color)
                let pen = Pen { style: u32_at(r, 28), width: u32_at(r, 32) as f64, color: colorref(u32_at(r, 40)) };
                let pen = if u32_at(r, 36) == 1 { Pen { style: 5, ..pen } } else { pen };
                g.objs.insert(u32_at(r, 8), Obj::Pen(pen));
            }
            39 => {
                let style = u32_at(r, 12);
                let brush = Brush { solid: style != 1, color: colorref(u32_at(r, 16)) };
                g.objs.insert(u32_at(r, 8), Obj::Brush(brush));
            }
            93 | 94 => {
                // 무늬 붓: 대충 회색으로
                g.objs.insert(u32_at(r, 8), Obj::Brush(Brush { solid: true, color: [160, 160, 160] }));
            }
            82 => {
                let f = logfont(r, 12, true);
                g.objs.insert(u32_at(r, 8), Obj::Font(f));
            }
            40 => {
                g.objs.remove(&u32_at(r, 8));
            }
            42 => g.ellipse(p(0), p(1), p(2), p(3)),
            43 => g.rect(p(0), p(1), p(2), p(3), 0.0, 0.0),
            44 => g.rect(p(0), p(1), p(2), p(3), p(4), p(5)),
            45 | 46 | 47 | 55 => {
                let kind = match ty {
                    47 => 1,
                    46 => 2,
                    _ => 0,
                };
                g.arc(p(0), p(1), p(2), p(3), p(4), p(5), p(6), p(7), kind);
                if ty == 55 {
                    g.st.cur = (p(6), p(7));
                }
            }
            54 => {
                let (x0, y0) = g.st.cur;
                let to = (p(0), p(1));
                if g.path.is_some() {
                    let (x, y) = g.pt(to.0, to.1);
                    g.shape(&format!("L{x:.2} {y:.2} "), false, true);
                } else {
                    g.polyline(&[(x0, y0), to]);
                }
                g.st.cur = to;
            }
            59 => g.path = Some(String::new()),
            60 => {} // ENDPATH: 경로는 FILL/STROKE가 쓴다
            61 => {
                if let Some(d) = g.path.as_mut() {
                    d.push_str("Z ");
                }
            }
            62 => g.path_end(true, false),
            63 => g.path_end(true, true),
            64 => g.path_end(false, true),
            67 | 68 => g.path = None, // 잘라내기 경로·경로 버리기
            83 | 84 => {
                // EXTTEXTOUT: bounds(16) mode(4) scale(8) EMRTEXT
                let x = i32_at(r, 36) as f64;
                let y = i32_at(r, 40) as f64;
                let n = u32_at(r, 44) as usize;
                let off = u32_at(r, 48) as usize;
                let off_dx = u32_at(r, 72) as usize;
                let s = if ty == 84 {
                    let w: Vec<u16> = (0..n).map(|k| u16_at(r, off + k * 2)).collect();
                    String::from_utf16_lossy(&w)
                } else {
                    decode_ansi(r.get(off..(off + n).min(r.len())).unwrap_or(&[]))
                };
                let dx: Vec<f64> = if off_dx > 0 && off_dx + n * 4 <= r.len() {
                    (0..n).map(|k| i32_at(r, off_dx + k * 4) as f64).collect()
                } else {
                    Vec::new()
                };
                g.text(x, y, &s, (!dx.is_empty()).then_some(dx.as_slice()));
            }
            81 => {
                // STRETCHDIBITS
                let (xd, yd) = (p(2), p(3));
                let (ob, cb, obits, cbits) = (u32_at(r, 48) as usize, u32_at(r, 52) as usize, u32_at(r, 56) as usize, u32_at(r, 60) as usize);
                let (wd, hd) = (i32_at(r, 72) as f64, i32_at(r, 76) as f64);
                if let (Some(bmi), Some(bits)) = (r.get(ob..ob + cb), r.get(obits..obits + cbits)) {
                    g.image(bmi, bits, xd, yd, wd, hd);
                }
            }
            76 | 77 => {
                // BITBLT / STRETCHBLT: bounds, xDest, yDest, cxDest, cyDest, rop, xSrc, ySrc, xform(24), bk, usage, offBmi, cbBmi, offBits, cbBits
                let (xd, yd, wd, hd) = (p(4), p(5), p(6), p(7));
                let (ob, cb, obits, cbits) = (u32_at(r, 84) as usize, u32_at(r, 88) as usize, u32_at(r, 92) as usize, u32_at(r, 96) as usize);
                if cb == 0 {
                    // 비트맵 없이 붓으로 칠하기
                    if g.st.brush.solid {
                        let d = {
                            let (x1, y1) = g.pt(xd, yd);
                            let (x2, y2) = g.pt(xd + wd, yd + hd);
                            format!("M{x1:.2} {y1:.2} H{x2:.2} V{y2:.2} H{x1:.2} Z")
                        };
                        g.shape(&d, true, false);
                    }
                } else if let (Some(bmi), Some(bits)) = (r.get(ob..ob + cb), r.get(obits..obits + cbits)) {
                    g.image(bmi, bits, xd, yd, wd, hd);
                }
            }
            80 => {
                // SETDIBITSTODEVICE: bounds, xDest, yDest, xSrc, ySrc, cxSrc, cySrc, offBmi, cbBmi, offBits, cbBits
                let (xd, yd) = (p(4), p(5));
                let (wd, hd) = (p(8), p(9));
                let (ob, cb, obits, cbits) = (u32_at(r, 48) as usize, u32_at(r, 52) as usize, u32_at(r, 56) as usize, u32_at(r, 60) as usize);
                if let (Some(bmi), Some(bits)) = (r.get(ob..ob + cb), r.get(obits..obits + cbits)) {
                    g.image(bmi, bits, xd, yd, wd, hd);
                }
            }
            _ => {}
        }
    }
    Some(g)
}

fn points(r: &[u8], at: usize, n: usize, small: bool) -> Vec<(f64, f64)> {
    let n = n.min(r.len() / if small { 4 } else { 8 });
    (0..n)
        .map(|k| {
            if small {
                (i16_at(r, at + k * 4) as f64, i16_at(r, at + k * 4 + 2) as f64)
            } else {
                (i32_at(r, at + k * 8) as f64, i32_at(r, at + k * 8 + 4) as f64)
            }
        })
        .collect()
}

fn xform(r: &[u8], at: usize) -> [f64; 6] {
    let mut m = [0.0; 6];
    for (k, v) in m.iter_mut().enumerate() {
        *v = f32_at(r, at + k * 4) as f64;
    }
    m
}

/// 변환 곱: a 다음 b
fn mul(a: [f64; 6], b: [f64; 6]) -> [f64; 6] {
    [
        a[0] * b[0] + a[1] * b[2],
        a[0] * b[1] + a[1] * b[3],
        a[2] * b[0] + a[3] * b[2],
        a[2] * b[1] + a[3] * b[3],
        a[4] * b[0] + a[5] * b[2] + b[4],
        a[4] * b[1] + a[5] * b[3] + b[5],
    ]
}

// ───────────── WMF ─────────────

fn wmf(b: &[u8]) -> Option<Svg> {
    let mut g = Svg::new();
    let mut at = 0;
    let mut bbox = None;
    let mut inch = 1440.0;
    if u32_at(b, 0) == 0x9AC6_CDD7 {
        let (l, t, r, bt) = (i16_at(b, 6) as f64, i16_at(b, 8) as f64, i16_at(b, 10) as f64, i16_at(b, 12) as f64);
        inch = (u16_at(b, 14) as f64).max(1.0);
        bbox = Some((l, t, r, bt));
        at = 22;
    }
    let header_words = u16_at(b, at + 2) as usize;
    let mut i = at + header_words.max(9) * 2;
    // WMF는 논리 좌표 = 출력 좌표로 두고, 창(window) 범위를 보이는 범위로 쓴다
    g.st.map_mode = 1;
    let mut window: Option<(f64, f64, f64, f64)> = None;
    let mut org = (0.0, 0.0);
    // 개체 번호: 빈 자리 중 가장 작은 번호를 쓴다
    let mut slots: Vec<bool> = Vec::new();
    let take_slot = |slots: &mut Vec<bool>| -> u32 {
        if let Some(k) = slots.iter().position(|u| !*u) {
            slots[k] = true;
            k as u32
        } else {
            slots.push(true);
            (slots.len() - 1) as u32
        }
    };
    let mut guard = 0;
    while i + 6 <= b.len() && guard < 2_000_000 {
        guard += 1;
        let words = u32_at(b, i) as usize;
        let func = u16_at(b, i + 4);
        if words < 3 || i + words * 2 > b.len() {
            break;
        }
        let r = &b[i + 6..i + words * 2];
        i += words * 2;
        let w = |k: usize| i16_at(r, k * 2) as f64;
        match func {
            0x0000 => break,
            0x020B => {
                org = (w(1), w(0));
                if let Some(win) = window.as_mut() {
                    win.0 = org.0;
                    win.1 = org.1;
                }
            }
            0x020C => window = Some((org.0, org.1, w(1), w(0))),
            0x0103 => {} // 지도 방식: WMF는 창 범위로 처리
            0x0106 => g.st.winding = w(0) as i32 == 2,
            0x0209 => g.st.text_color = colorref(u32_at(r, 0)),
            0x012E => g.st.text_align = u16_at(r, 0) as u32,
            0x02FA => {
                let k = take_slot(&mut slots);
                let pen = Pen { style: u16_at(r, 0) as u32, width: w(1), color: colorref(u32_at(r, 6)) };
                g.objs.insert(k, Obj::Pen(pen));
            }
            0x02FC => {
                let k = take_slot(&mut slots);
                let style = u16_at(r, 0);
                g.objs.insert(k, Obj::Brush(Brush { solid: style != 1, color: colorref(u32_at(r, 2)) }));
            }
            0x02FB => {
                let k = take_slot(&mut slots);
                g.objs.insert(k, Obj::Font(logfont(r, 0, false)));
            }
            0x00F7 | 0x0142 | 0x06FF | 0x01F9 => {
                let k = take_slot(&mut slots);
                let o = if func == 0x0142 { Obj::Brush(Brush { solid: true, color: [160, 160, 160] }) } else { Obj::Other };
                g.objs.insert(k, o);
            }
            0x012D => g.select(u16_at(r, 0) as u32),
            0x01F0 => {
                let k = u16_at(r, 0) as usize;
                g.objs.remove(&(k as u32));
                if let Some(s) = slots.get_mut(k) {
                    *s = false;
                }
            }
            0x001E => g.stack.push(g.st.clone()),
            0x0127 => {
                if let Some(s) = g.stack.pop() {
                    g.st = s;
                }
            }
            0x0214 => g.st.cur = (w(1), w(0)),
            0x0213 => {
                let to = (w(1), w(0));
                let from = g.st.cur;
                g.polyline(&[from, to]);
                g.st.cur = to;
            }
            0x0324 | 0x0325 => {
                let n = u16_at(r, 0) as usize;
                let pts: Vec<(f64, f64)> = (0..n).map(|k| (w(1 + k * 2), w(2 + k * 2))).collect();
                if func == 0x0324 { g.polygon(&pts) } else { g.polyline(&pts) }
            }
            0x0538 => {
                let n = u16_at(r, 0) as usize;
                let counts: Vec<usize> = (0..n).map(|k| u16_at(r, 2 + k * 2) as usize).collect();
                let mut k = 1 + n;
                let mut d = String::new();
                for c in counts {
                    let pts: Vec<(f64, f64)> = (0..c).map(|j| (w(k + j * 2), w(k + j * 2 + 1))).collect();
                    k += c * 2;
                    d.push_str(&g.poly_d(&pts, true));
                }
                g.shape(&d, true, true);
            }
            0x041B => g.rect(w(3), w(2), w(1), w(0), 0.0, 0.0),
            0x061C => g.rect(w(5), w(4), w(3), w(2), w(1), w(0)),
            0x0418 => g.ellipse(w(3), w(2), w(1), w(0)),
            0x0817 | 0x081A | 0x0830 => {
                let kind = match func {
                    0x081A => 1,
                    0x0830 => 2,
                    _ => 0,
                };
                g.arc(w(7), w(6), w(5), w(4), w(3), w(2), w(1), w(0), kind);
            }
            0x0521 => {
                let n = u16_at(r, 0) as usize;
                let s = decode_ansi(r.get(2..2 + n).unwrap_or(&[]));
                let k = 2 + n.div_ceil(2) * 2;
                g.text(i16_at(r, k + 2) as f64, i16_at(r, k) as f64, &s, None);
            }
            0x0A32 => {
                let (y, x) = (w(0), w(1));
                let n = u16_at(r, 4) as usize;
                let opts = u16_at(r, 6);
                let mut k = 8;
                if opts & 0x0006 != 0 {
                    k += 8; // 자르기 상자
                }
                let s = decode_ansi(r.get(k..k + n).unwrap_or(&[]));
                let dk = k + n.div_ceil(2) * 2;
                let dx: Vec<f64> = if dk + n * 2 <= r.len() { (0..n).map(|j| i16_at(r, dk + j * 2) as f64).collect() } else { Vec::new() };
                g.text(x, y, &s, (!dx.is_empty() && s.is_ascii()).then_some(dx.as_slice()));
            }
            0x0B41 | 0x0F43 | 0x0940 => {
                // DIBSTRETCHBLT(rop, sh, sw, sy, sx, dh, dw, dy, dx, DIB)
                // STRETCHDIB(rop, usage, sh, sw, sy, sx, dh, dw, dy, dx, DIB)
                // DIBBITBLT(rop, sy, sx, h, w, dy, dx, DIB)
                let (skip, dh, dw, dy, dx) = match func {
                    0x0F43 => (11, w(6), w(7), w(8), w(9)),
                    0x0B41 => (10, w(5), w(6), w(7), w(8)),
                    _ => (8, w(3), w(4), w(5), w(6)),
                };
                if let Some(dib) = r.get(skip * 2..) {
                    if dib.len() > 40 {
                        let hs = u32_at(dib, 0) as usize;
                        let bmi_len = hs + palette_len(dib);
                        if let (Some(bmi), Some(bits)) = (dib.get(..bmi_len), dib.get(bmi_len..)) {
                            g.image(bmi, bits, dx, dy, dw, dh);
                        }
                    }
                }
            }
            _ => {}
        }
    }
    let (x, y, ww, hh) = match (window, bbox) {
        (Some(win), _) if win.2 != 0.0 && win.3 != 0.0 => win,
        (_, Some((l, t, r, bt))) => (l, t, r - l, bt - t),
        _ => return None,
    };
    // 창 크기가 음수면 뒤집힌 좌표: 출력을 뒤집어 맞춘다
    let (vx, vw) = if ww < 0.0 { (x + ww, -ww) } else { (x, ww) };
    let (vy, vh) = if hh < 0.0 { (y + hh, -hh) } else { (y, hh) };
    if ww < 0.0 || hh < 0.0 {
        let sx = if ww < 0.0 { -1.0 } else { 1.0 };
        let sy = if hh < 0.0 { -1.0 } else { 1.0 };
        g.body = format!(
            "<g transform=\"translate({:.2} {:.2}) scale({sx} {sy})\">{}</g>",
            if ww < 0.0 { 2.0 * x + ww } else { 0.0 },
            if hh < 0.0 { 2.0 * y + hh } else { 0.0 },
            g.body
        );
    }
    g.view = (vx, vy, vw, vh);
    g.size = match bbox {
        Some((l, t, r, bt)) => (((r - l).abs() / inch * 72.0), ((bt - t).abs() / inch * 72.0)),
        None => (vw / 1440.0 * 72.0 * 15.0, vh / 1440.0 * 72.0 * 15.0),
    };
    // 너무 크거나 작으면 보기 좋은 크기로
    let longest = g.size.0.max(g.size.1);
    if !(4.0..=2000.0).contains(&longest) {
        let k = 300.0 / longest.max(1e-6);
        g.size = (g.size.0 * k, g.size.1 * k);
    }
    g.px = (vw / g.size.0.max(1.0) * 0.75).max(1e-3);
    Some(g)
}

/// BITMAPINFOHEADER 뒤 색표 길이
fn palette_len(bmi: &[u8]) -> usize {
    let hs = u32_at(bmi, 0) as usize;
    if hs == 12 {
        let bits = u16_at(bmi, 10);
        return if bits <= 8 { 3 << bits } else { 0 };
    }
    let bits = u16_at(bmi, 14);
    let compression = u32_at(bmi, 16);
    let used = u32_at(bmi, 32) as usize;
    let n = if used > 0 { used } else if bits <= 8 { 1 << bits } else { 0 };
    let masks = if compression == 3 && hs == 40 { 12 } else { 0 };
    n * 4 + masks
}

/// DIB(머리 + 색표 + 점 데이터) → PNG
fn dib_png(bmi: &[u8], bits: &[u8]) -> Option<Vec<u8>> {
    let hs = u32_at(bmi, 0) as usize;
    if hs < 12 || bmi.len() < hs {
        return None;
    }
    // BMP 파일 머리(14바이트)를 붙이면 그대로 BMP 파일이다
    let pal = palette_len(bmi).min(bmi.len() - hs);
    let off = 14 + hs + pal;
    let total = 14 + bmi.len() + bits.len();
    let mut f = Vec::with_capacity(total);
    f.extend_from_slice(b"BM");
    f.extend_from_slice(&(total as u32).to_le_bytes());
    f.extend_from_slice(&[0, 0, 0, 0]);
    f.extend_from_slice(&(off as u32).to_le_bytes());
    f.extend_from_slice(&bmi[..hs + pal]);
    f.extend_from_slice(bits);
    let img = image::load_from_memory_with_format(&f, image::ImageFormat::Bmp).ok()?;
    let mut png = Vec::new();
    img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).ok()?;
    Some(png)
}

fn base64(b: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(b.len().div_ceil(3) * 4);
    for c in b.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        s.push(T[(n >> 18) as usize & 63] as char);
        s.push(T[(n >> 12) as usize & 63] as char);
        s.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        s.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    s
}

#[cfg(test)]
mod tests {
    /// 손으로 만든 작은 WMF: 창 설정, 펜·붓, 사각형, 글자
    #[test]
    fn small_wmf() {
        let mut v: Vec<u8> = Vec::new();
        let rec = |v: &mut Vec<u8>, func: u16, params: &[i16]| {
            v.extend_from_slice(&((3 + params.len()) as u32).to_le_bytes());
            v.extend_from_slice(&func.to_le_bytes());
            for p in params {
                v.extend_from_slice(&p.to_le_bytes());
            }
        };
        // META_HEADER
        v.extend_from_slice(&[1, 0, 9, 0, 0, 3]);
        v.extend_from_slice(&[0; 12]);
        rec(&mut v, 0x020B, &[0, 0]);
        rec(&mut v, 0x020C, &[100, 200]);
        rec(&mut v, 0x02FC, &[0, 0x00FF, 0x0000, 0]); // 빨간 붓
        rec(&mut v, 0x012D, &[0]);
        rec(&mut v, 0x041B, &[90, 190, 10, 10]);
        rec(&mut v, 0x0521, &[2, i16::from_le_bytes(*b"Hi"), 50, 20]);
        rec(&mut v, 0x0000, &[]);
        let svg = super::to_svg(&v).unwrap();
        assert!(svg.contains("fill=\"#ff0000\"") && svg.contains(">Hi</text>") && svg.contains("viewBox=\"0.00 0.00 200.00 100.00\""), "{svg}");
        // Typst(usvg)가 읽을 수 있어야 한다
        roxmltree::Document::parse(&svg).unwrap();
    }

    #[test]
    fn b64() {
        assert_eq!(super::base64(b"ABCD"), "QUJDRA==");
    }
}
