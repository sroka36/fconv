//! PPTX(PowerPoint 2007 이후) → 슬라이드 쪽들.
//!
//! PPTX도 zip 안의 XML이다. 슬라이드 하나는 세 겹으로 되어 있다:
//!   마스터(전체 디자인) → 레이아웃(제목+본문 같은 틀) → 슬라이드(실제 내용)
//! 슬라이드의 '자리표시자'(제목·본문 칸)는 위치·글자 크기를 적지 않고 레이아웃·마스터에서
//! 물려받는 경우가 많아서, 그 사슬을 따라 올라가며 값을 찾는다.
//! 지원: 글상자·도형(사각형/타원)·그림·표·묶음·배경색/배경그림·테마 색
//! 차트(값 캐시로 다시 그림)·SmartArt(PowerPoint가 그려 둔 도형)·선·회전·그라데이션·표 스타일도 옮긴다.
//! 미지원: 애니메이션, 3D 효과, 그림자

use std::collections::HashMap;
use std::path::Path;

use anyhow::{Context, Result, bail};
use roxmltree::Node;

use super::xml::{NodeExt, Package, hex_color};
use super::{Align, Block, Cell, Document, Inline, Para, PlacedContent, Placed, Slide, Style, VAlign};

const EMU: f32 = 1.0 / 12700.0;

type Rels = HashMap<String, (String, bool)>;

struct Theme {
    colors: HashMap<String, [u8; 3]>,
    major: Option<String>,
    minor: Option<String>,
}

/// 좌표 변환: pt = a + b × EMU값 (묶음 도형 안쪽 좌표 때문에 필요)
#[derive(Clone, Copy)]
struct Xf {
    ax: f32,
    bx: f32,
    ay: f32,
    by: f32,
}

impl Xf {
    fn base() -> Xf {
        Xf { ax: 0.0, bx: EMU, ay: 0.0, by: EMU }
    }
    fn rect(&self, off: (f32, f32), ext: (f32, f32)) -> (f32, f32, f32, f32) {
        (self.ax + self.bx * off.0, self.ay + self.by * off.1, self.bx * ext.0, self.by * ext.1)
    }
}

/// 자리표시자를 찾을 때 쓰는 위 단계들
struct Layers<'a> {
    layout: Option<Node<'a, 'a>>,
    master: Option<Node<'a, 'a>>,
    tx_styles: Option<Node<'a, 'a>>,
    default_style: Option<Node<'a, 'a>>,
    /// 슬라이드 자신인지 (아니면 자리표시자는 그리지 않는다)
    is_slide: bool,
}

struct Ctx<'p> {
    pkg: &'p Package,
    doc: Document,
    theme: Theme,
    clr_map: HashMap<String, String>,
}

pub fn read(path: &Path, title: &str) -> Result<Document> {
    let pkg = Package::open(path)?;
    let pres_xml = pkg.text("ppt/presentation.xml").context("PowerPoint 문서(ppt/presentation.xml)가 없습니다")?;
    let pres = roxmltree::Document::parse(&pres_xml).context("PowerPoint 문서를 읽을 수 없습니다")?;
    let root = pres.root_element();
    let pres_rels = pkg.rels("ppt/presentation.xml");
    let (w, h) = root
        .child("sldSz")
        .and_then(|s| Some((s.attr_f("cx")? * EMU, s.attr_f("cy")? * EMU)))
        .unwrap_or((960.0, 540.0));
    let default_style = root.child("defaultTextStyle");
    let slide_paths: Vec<String> = root
        .child("sldIdLst")
        .map(|l| {
            l.children_named("sldId")
                // r:id (이름공간 있는 id) — 그냥 id는 숫자 번호라 다르다
                .filter_map(|s| s.attributes().find(|a| a.name() == "id" && a.namespace().is_some()).map(|a| a.value()))
                .filter_map(|rid| pres_rels.get(rid).map(|(t, _)| t.clone()))
                .collect()
        })
        .unwrap_or_default();
    if slide_paths.is_empty() {
        bail!("슬라이드가 없는 프레젠테이션입니다");
    }
    let mut cx = Ctx {
        pkg: &pkg,
        doc: Document { title: title.into(), ..Default::default() },
        theme: Theme { colors: HashMap::new(), major: None, minor: None },
        clr_map: HashMap::new(),
    };
    let mut theme_loaded = false;
    for sp in &slide_paths {
        let Some(sx) = pkg.text(sp) else { continue };
        let Ok(sdom) = roxmltree::Document::parse(&sx) else { continue };
        let sroot = sdom.root_element();
        if sroot.attr("show") == Some("0") {
            continue; // 숨긴 슬라이드
        }
        let srels = pkg.rels(sp);
        let layout_path = srels.values().find(|(t, e)| !e && t.contains("slideLayout")).map(|(t, _)| t.clone());
        let lx = layout_path.as_deref().and_then(|p| pkg.text(p)).unwrap_or_default();
        let ldom = roxmltree::Document::parse(&lx).ok();
        let lrels = layout_path.as_deref().map(|p| pkg.rels(p)).unwrap_or_default();
        let master_path = lrels.values().find(|(t, e)| !e && t.contains("slideMaster")).map(|(t, _)| t.clone());
        let mx = master_path.as_deref().and_then(|p| pkg.text(p)).unwrap_or_default();
        let mdom = roxmltree::Document::parse(&mx).ok();
        let mrels = master_path.as_deref().map(|p| pkg.rels(p)).unwrap_or_default();
        let lroot = ldom.as_ref().map(|d| d.root_element());
        let mroot = mdom.as_ref().map(|d| d.root_element());
        if !theme_loaded {
            if let Some(tp) = mrels.values().find(|(t, e)| !e && t.contains("theme")).map(|(t, _)| t.clone()) {
                cx.load_theme(&tp);
            }
            if let Some(cm) = mroot.and_then(|m| m.child("clrMap")) {
                for a in cm.attributes() {
                    cx.clr_map.insert(a.name().to_string(), a.value().to_string());
                }
            }
            theme_loaded = true;
        }
        let (stree, ltree, mtree) = (sp_tree(Some(sroot)), sp_tree(lroot), sp_tree(mroot));
        let mut items = Vec::new();
        // 배경: 슬라이드 → 레이아웃 → 마스터 순으로 처음 정해진 것
        let mut background = None;
        for (root, rels) in [(Some(sroot), &srels), (lroot, &lrels), (mroot, &mrels)] {
            if let Some(bg) = root.and_then(|r| r.child("cSld")).and_then(|c| c.child("bg")) {
                match cx.background(bg, rels) {
                    Some(Bg::Color(c)) => background = Some(c),
                    Some(Bg::Image(f)) => items.push(Placed {
                        x: 0.0,
                        y: 0.0,
                        w,
                        h,
                        content: PlacedContent::Image(f),
                        ..Default::default()
                    }),
                    None => continue,
                }
                break;
            }
        }
        let show_master = sroot.attr("showMasterSp") != Some("0");
        let layout_shows_master = lroot.is_none_or(|l| l.attr("showMasterSp") != Some("0"));
        let tx_styles = mroot.and_then(|m| m.child("txStyles"));
        let up = |is_slide| Layers { layout: ltree, master: mtree, tx_styles, default_style, is_slide };
        if show_master && layout_shows_master {
            if let Some(t) = mtree {
                cx.shapes(t, &mrels, Xf::base(), &up(false), &mut items);
            }
        }
        if show_master {
            if let Some(t) = ltree {
                cx.shapes(t, &lrels, Xf::base(), &up(false), &mut items);
            }
        }
        if let Some(t) = stree {
            cx.shapes(t, &srels, Xf::base(), &up(true), &mut items);
        }
        cx.doc.blocks.push(Block::Slide(Slide { width: w, height: h, background: background.or(Some([255, 255, 255])), items }));
    }
    if cx.doc.blocks.is_empty() {
        bail!("보이는 슬라이드가 없습니다");
    }
    Ok(cx.doc)
}

fn sp_tree<'a>(n: Option<Node<'a, 'a>>) -> Option<Node<'a, 'a>> {
    n?.child("cSld")?.child("spTree")
}

enum Bg {
    Color([u8; 3]),
    Image(String),
}

/// 자리표시자 종류를 비교하기 쉽게: 제목류 / 본문류 / 그 밖
fn ph_kind(ty: &str) -> &str {
    match ty {
        "title" | "ctrTitle" => "title",
        "body" | "subTitle" | "obj" | "" => "body",
        t => t,
    }
}

/// 도형의 자리표시자 정보 (종류, 번호)
fn ph_of<'a>(sp: Node<'a, 'a>) -> Option<(&'a str, Option<&'a str>)> {
    let nv = sp.children().find(|c| c.local().starts_with("nv"))?;
    let ph = nv.child("nvPr")?.child("ph")?;
    Some((ph.attr("type").unwrap_or("obj"), ph.attr("idx")))
}

/// 위 단계(레이아웃·마스터)에서 짝이 되는 자리표시자 도형 찾기
fn find_ph<'a>(tree: Node<'a, 'a>, ty: &str, idx: Option<&str>, by_idx: bool) -> Option<Node<'a, 'a>> {
    let cands: Vec<Node> = tree.descendants().filter(|n| matches!(n.local(), "sp" | "pic")).collect();
    if by_idx {
        if let Some(i) = idx {
            if let Some(n) = cands.iter().find(|n| ph_of(**n).is_some_and(|(_, j)| j == Some(i))) {
                return Some(*n);
            }
        }
    }
    let k = ph_kind(ty);
    cands.into_iter().find(|n| ph_of(*n).is_some_and(|(t, _)| ph_kind(t) == k))
}

fn xfrm_of<'a>(sp: Node<'a, 'a>) -> Option<Node<'a, 'a>> {
    sp.children()
        .find(|c| c.local() == "spPr" || c.local() == "grpSpPr")
        .and_then(|p| p.child("xfrm"))
        .or_else(|| sp.child("xfrm"))
}

fn off_ext(x: Node) -> Option<((f32, f32), (f32, f32))> {
    let off = x.child("off")?;
    let ext = x.child("ext")?;
    Some(((off.attr_f("x")?, off.attr_f("y")?), (ext.attr_f("cx")?, ext.attr_f("cy")?)))
}

// ── 색 계산 ──

pub(crate) fn rgb_to_hsl(c: [u8; 3]) -> (f32, f32, f32) {
    let [r, g, b] = c.map(|v| v as f32 / 255.0);
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let l = (max + min) / 2.0;
    if (max - min).abs() < 1e-6 {
        return (0.0, 0.0, l);
    }
    let d = max - min;
    let s = if l > 0.5 { d / (2.0 - max - min) } else { d / (max + min) };
    let h = if max == r {
        (g - b) / d + if g < b { 6.0 } else { 0.0 }
    } else if max == g {
        (b - r) / d + 2.0
    } else {
        (r - g) / d + 4.0
    } / 6.0;
    (h, s, l)
}

pub(crate) fn hsl_to_rgb(h: f32, s: f32, l: f32) -> [u8; 3] {
    if s <= 0.0 {
        let v = (l * 255.0).round().clamp(0.0, 255.0) as u8;
        return [v, v, v];
    }
    let q = if l < 0.5 { l * (1.0 + s) } else { l + s - l * s };
    let p = 2.0 * l - q;
    let f = |mut t: f32| {
        if t < 0.0 {
            t += 1.0;
        }
        if t > 1.0 {
            t -= 1.0;
        }
        let v = if t < 1.0 / 6.0 {
            p + (q - p) * 6.0 * t
        } else if t < 0.5 {
            q
        } else if t < 2.0 / 3.0 {
            p + (q - p) * (2.0 / 3.0 - t) * 6.0
        } else {
            p
        };
        (v * 255.0).round().clamp(0.0, 255.0) as u8
    };
    [f(h + 1.0 / 3.0), f(h), f(h - 1.0 / 3.0)]
}

impl Ctx<'_> {
    fn load_theme(&mut self, path: &str) {
        let Some(x) = self.pkg.text(path) else { return };
        let Ok(d) = roxmltree::Document::parse(&x) else { return };
        if let Some(cs) = d.root_element().find("clrScheme") {
            for c in cs.children().filter(|c| c.is_element()) {
                let v = c.children().find(|x| x.is_element()).and_then(|x| match x.local() {
                    "srgbClr" => x.attr("val").and_then(hex_color),
                    "sysClr" => x.attr("lastClr").and_then(hex_color),
                    _ => None,
                });
                if let Some(v) = v {
                    self.theme.colors.insert(c.local().to_string(), v);
                }
            }
        }
        if let Some(fs) = d.root_element().find("fontScheme") {
            let f = |n: &str| fs.child(n).and_then(|m| m.child("latin")).and_then(|l| l.attr("typeface")).map(String::from);
            self.theme.major = f("majorFont");
            self.theme.minor = f("minorFont");
        }
    }

    /// 색 요소 하나(srgbClr·schemeClr…)와 그 안의 밝기 조절 → RGB
    fn color(&self, c: Node) -> Option<[u8; 3]> {
        let mut rgb = match c.local() {
            "srgbClr" => hex_color(c.attr("val")?)?,
            "sysClr" => hex_color(c.attr("lastClr").unwrap_or("000000"))?,
            "schemeClr" => {
                let v = c.attr("val")?;
                let key = self.clr_map.get(v).map(String::as_str).unwrap_or(match v {
                    "tx1" => "dk1",
                    "bg1" => "lt1",
                    "tx2" => "dk2",
                    "bg2" => "lt2",
                    v => v,
                });
                *self.theme.colors.get(key).or_else(|| self.theme.colors.get(v))?
            }
            "prstClr" => match c.attr("val")? {
                "white" => [255, 255, 255],
                "black" => [0, 0, 0],
                "red" => [255, 0, 0],
                "green" => [0, 128, 0],
                "blue" => [0, 0, 255],
                "yellow" => [255, 255, 0],
                "gray" | "grey" => [128, 128, 128],
                _ => return None,
            },
            "scrgbClr" => {
                let p = |k| c.attr_f(k).map(|v| (v / 100000.0 * 255.0).clamp(0.0, 255.0) as u8);
                [p("r")?, p("g")?, p("b")?]
            }
            _ => return None,
        };
        for m in c.children().filter(|m| m.is_element()) {
            let v = m.attr_f("val").unwrap_or(100000.0) / 100000.0;
            match m.local() {
                "lumMod" | "lumOff" => {
                    let (h, s, l) = rgb_to_hsl(rgb);
                    let l = if m.local() == "lumMod" { l * v } else { l + v };
                    rgb = hsl_to_rgb(h, s, l.clamp(0.0, 1.0));
                }
                "tint" => rgb = rgb.map(|x| (x as f32 * v + 255.0 * (1.0 - v)).round() as u8),
                "shade" => rgb = rgb.map(|x| (x as f32 * v).round() as u8),
                _ => {}
            }
        }
        Some(rgb)
    }

    /// solidFill·gradFill 같은 '채우기' 요소를 가진 부모에서 색 하나
    fn fill_color(&self, parent: Node) -> Option<Option<[u8; 3]>> {
        for c in parent.children().filter(|c| c.is_element()) {
            match c.local() {
                "noFill" => return Some(None),
                "solidFill" => return Some(c.children().find(|x| x.is_element()).and_then(|x| self.color(x))),
                "gradFill" => {
                    let first = c.find("gs").and_then(|g| g.children().find(|x| x.is_element()));
                    return Some(first.and_then(|x| self.color(x)));
                }
                "pattFill" => return Some(c.child("fgClr").and_then(|f| f.children().find(|x| x.is_element())).and_then(|x| self.color(x))),
                _ => {}
            }
        }
        None
    }

    fn image(&mut self, rels: &Rels, rid: &str) -> Option<String> {
        let (target, ext) = rels.get(rid)?;
        if *ext {
            return None;
        }
        let bytes = self.pkg.get(target)?.to_vec();
        self.doc.add_image(bytes)
    }

    fn background(&mut self, bg: Node, rels: &Rels) -> Option<Bg> {
        if let Some(pr) = bg.child("bgPr") {
            if let Some(blip) = pr.child("blipFill").and_then(|b| b.child("blip")).and_then(|b| b.attr("embed")) {
                return self.image(rels, blip).map(Bg::Image);
            }
            return self.fill_color(pr).flatten().map(Bg::Color);
        }
        let r = bg.child("bgRef")?;
        r.children().find(|x| x.is_element()).and_then(|x| self.color(x)).map(Bg::Color)
    }

    fn shapes<'a>(&mut self, tree: Node<'a, 'a>, rels: &Rels, xf: Xf, up: &Layers<'a>, out: &mut Vec<Placed>) {
        for n in tree.children().filter(|n| n.is_element()) {
            match n.local() {
                "sp" | "cxnSp" => self.shape(n, rels, xf, up, out),
                "pic" => self.picture(n, rels, xf, up, out),
                "graphicFrame" => self.frame(n, rels, xf, up, out),
                "grpSp" => {
                    let Some(x) = n.child("grpSpPr").and_then(|p| p.child("xfrm")) else {
                        self.shapes(n, rels, xf, up, out);
                        continue;
                    };
                    let (Some((off, ext)), Some(choff), Some(chext)) = (
                        off_ext(x),
                        x.child("chOff").and_then(|c| Some((c.attr_f("x")?, c.attr_f("y")?))),
                        x.child("chExt").and_then(|c| Some((c.attr_f("cx")?, c.attr_f("cy")?))),
                    ) else {
                        self.shapes(n, rels, xf, up, out);
                        continue;
                    };
                    let sx = if chext.0 > 0.0 { ext.0 / chext.0 } else { 1.0 };
                    let sy = if chext.1 > 0.0 { ext.1 / chext.1 } else { 1.0 };
                    // 안쪽 좌표 c → 바깥 좌표 off + (c - chOff) × s → pt
                    let inner = Xf {
                        ax: xf.ax + xf.bx * (off.0 - choff.0 * sx),
                        bx: xf.bx * sx,
                        ay: xf.ay + xf.by * (off.1 - choff.1 * sy),
                        by: xf.by * sy,
                    };
                    self.shapes(n, rels, inner, up, out);
                }
                "AlternateContent" => {
                    if let Some(c) = n.child("Choice").or_else(|| n.child("Fallback")) {
                        self.shapes(c, rels, xf, up, out);
                    }
                }
                _ => {}
            }
        }
    }

    /// 자리표시자면 위 단계에서 짝 도형들을 찾아 둔다 (레이아웃 것, 마스터 것)
    fn inherited<'a>(&self, sp: Node<'a, 'a>, up: &Layers<'a>) -> (Option<Node<'a, 'a>>, Option<Node<'a, 'a>>, Option<&'a str>) {
        match ph_of(sp) {
            Some((ty, idx)) => {
                let l = up.layout.and_then(|t| find_ph(t, ty, idx, true));
                let lty = l.and_then(ph_of).map(|p| p.0).unwrap_or(ty);
                let m = up.master.and_then(|t| find_ph(t, lty, None, false));
                (l, m, Some(lty))
            }
            None => (None, None, None),
        }
    }

    fn rect<'a>(&self, sp: Node<'a, 'a>, inh: &[Option<Node<'a, 'a>>], xf: Xf) -> Option<(f32, f32, f32, f32)> {
        let x = xfrm_of(sp).and_then(off_ext).or_else(|| inh.iter().flatten().find_map(|n| xfrm_of(*n).and_then(off_ext)))?;
        Some(xf.rect(x.0, x.1))
    }

    fn shape<'a>(&mut self, sp: Node<'a, 'a>, rels: &Rels, xf: Xf, up: &Layers<'a>, out: &mut Vec<Placed>) {
        let ph = ph_of(sp);
        if ph.is_some() && !up.is_slide {
            return;
        }
        let (l, m, ty) = self.inherited(sp, up);
        let Some((x, y, w, h)) = self.rect(sp, &[l, m], xf) else { return };
        let sppr = sp.child("spPr");
        let style = sp.child("style");
        // 채우기: 도형에 적힌 것 → 테마 기본 모양(style)
        let fill = sppr.and_then(|p| self.fill_color(p)).unwrap_or_else(|| {
            style
                .and_then(|s| s.child("fillRef"))
                .filter(|r| r.attr_f("idx").unwrap_or(0.0) > 0.0)
                .and_then(|r| r.children().find(|x| x.is_element()))
                .and_then(|c| self.color(c))
        });
        let stroke = sppr.and_then(|p| p.child("ln")).and_then(|ln| self.fill_color(ln)).unwrap_or_else(|| {
            style
                .and_then(|s| s.child("lnRef"))
                .filter(|r| r.attr_f("idx").unwrap_or(0.0) > 0.0)
                .and_then(|r| r.children().find(|x| x.is_element()))
                .and_then(|c| self.color(c))
        });
        let geom = sppr.and_then(|p| p.child("prstGeom")).and_then(|g| g.attr("prst")).unwrap_or("rect");
        let xfrm = xfrm_of(sp);
        let rotate = xfrm.and_then(|x| x.attr_f("rot")).map(|r| r / 60000.0).unwrap_or(0.0);
        let flip = |k| xfrm.and_then(|x| x.attr(k)).is_some_and(|v| v == "1" || v == "true");
        let stroke_w = sppr.and_then(|p| p.child("ln")).and_then(|l| l.attr_f("w")).map(|v| v * EMU).unwrap_or(0.0);
        // 선·연결선: 상자의 대각선으로 그린다
        if sp.local() == "cxnSp" || geom == "line" || geom.contains("Connector") {
            let no_line = sppr.and_then(|p| p.child("ln")).is_some_and(|l| l.child("noFill").is_some());
            if !no_line {
                out.push(Placed {
                    x,
                    y,
                    w,
                    h,
                    stroke: stroke.or(Some([0, 0, 0])),
                    stroke_w: stroke_w.max(0.75),
                    rotate,
                    content: PlacedContent::Line { flip_h: flip("flipH"), flip_v: flip("flipV") },
                    ..Default::default()
                });
            }
            return;
        }
        let ellipse = geom == "ellipse";
        let radius = if geom == "roundRect" { w.min(h) * 0.1667 } else { 0.0 };
        let gradient = sppr.and_then(|p| self.gradient(p));
        // 그림으로 채운 도형
        if let Some(rid) = sppr.and_then(|p| p.child("blipFill")).and_then(|b| b.child("blip")).and_then(|b| b.attr("embed")) {
            if let Some(f) = self.image(rels, rid) {
                out.push(Placed { x, y, w, h, rotate, content: PlacedContent::Image(f), ..Default::default() });
            }
        }
        let font_color = style
            .and_then(|s| s.child("fontRef"))
            .and_then(|r| r.children().find(|x| x.is_element()))
            .and_then(|c| self.color(c));
        let content = match sp.child("txBody") {
            Some(tx) if tx.descendants().any(|d| d.has_tag_name_local("t") && d.text().is_some_and(|t| !t.trim().is_empty())) => {
                let kind = ty.map(ph_kind).unwrap_or("other");
                let category = match kind {
                    "title" => "titleStyle",
                    "body" => "bodyStyle",
                    _ => "otherStyle",
                };
                // 글자 모양 사슬: 도형 → 레이아웃 짝 → 마스터 짝 → 마스터 기본 → 문서 기본
                let mut chain: Vec<Node> = Vec::new();
                for n in [Some(sp), l, m].into_iter().flatten() {
                    if let Some(ls) = n.child("txBody").and_then(|t| t.child("lstStyle")) {
                        chain.push(ls);
                    }
                }
                if ph.is_some() {
                    if let Some(s) = up.tx_styles.and_then(|t| t.child(category)) {
                        chain.push(s);
                    }
                } else if let Some(s) = up.tx_styles.and_then(|t| t.child("otherStyle")) {
                    chain.push(s);
                }
                if let Some(d) = up.default_style {
                    chain.push(d);
                }
                // 본문 칸 속성(세로 정렬, 안쪽 여백, 글자 자동 축소)
                let bprs: Vec<Node> = [Some(sp), l, m].into_iter().flatten().filter_map(|n| n.child("txBody")?.child("bodyPr")).collect();
                let battr = |k: &str| bprs.iter().find_map(|b| b.attr(k));
                let valign = match battr("anchor") {
                    Some("ctr") => VAlign::Middle,
                    Some("b") => VAlign::Bottom,
                    _ => VAlign::Top,
                };
                let ins = |k: &str, d: f32| battr(k).and_then(|v| v.parse::<f32>().ok()).map(|v| v * EMU).unwrap_or(d);
                let inset = [ins("tIns", 3.6), ins("rIns", 7.2), ins("bIns", 3.6), ins("lIns", 7.2)];
                let scale = bprs
                    .first()
                    .and_then(|b| b.child("normAutofit"))
                    .and_then(|a| a.attr_f("fontScale"))
                    .map(|v| v / 100000.0)
                    .unwrap_or(1.0);
                let blocks = self.paragraphs(tx, &chain, scale, font_color, rels);
                PlacedContent::Text { blocks, valign, inset }
            }
            _ => {
                if fill.is_none() && stroke.is_none() && gradient.is_none() {
                    return;
                }
                PlacedContent::Shape
            }
        };
        // 글상자는 글자까지 돌아가면 읽기 어려워도 원본과 같게 돌린다
        out.push(Placed { x, y, w, h, fill, gradient, stroke, stroke_w, ellipse, radius, rotate, content });
    }

    /// 그라데이션 채우기 → (색들, Typst 각도)
    fn gradient(&self, parent: Node) -> Option<(Vec<[u8; 3]>, f32)> {
        let g = parent.child("gradFill")?;
        let mut stops: Vec<(f32, [u8; 3])> = g
            .child("gsLst")?
            .children_named("gs")
            .filter_map(|s| Some((s.attr_f("pos").unwrap_or(0.0), self.color(s.children().find(|x| x.is_element())?)?)))
            .collect();
        stops.sort_by(|a, b| a.0.total_cmp(&b.0));
        if stops.len() < 2 {
            return None;
        }
        // DrawingML 각도는 1/60000도, 0 = 왼쪽→오른쪽, 시계 방향 (Typst와 같다)
        let angle = g.child("lin").and_then(|l| l.attr_f("ang")).map(|a| a / 60000.0).unwrap_or(90.0);
        Some((stops.into_iter().map(|s| s.1).collect(), angle))
    }

    fn picture<'a>(&mut self, pic: Node<'a, 'a>, rels: &Rels, xf: Xf, up: &Layers<'a>, out: &mut Vec<Placed>) {
        if ph_of(pic).is_some() && !up.is_slide {
            return;
        }
        let (l, m, _) = self.inherited(pic, up);
        let Some((x, y, w, h)) = self.rect(pic, &[l, m], xf) else { return };
        let Some(rid) = pic.child("blipFill").and_then(|b| b.child("blip")).and_then(|b| b.attr("embed")) else { return };
        let rotate = xfrm_of(pic).and_then(|x| x.attr_f("rot")).map(|r| r / 60000.0).unwrap_or(0.0);
        if let Some(f) = self.image(rels, rid) {
            out.push(Placed { x, y, w, h, rotate, content: PlacedContent::Image(f), ..Default::default() });
        }
    }

    /// 그래픽 틀: 표·차트·SmartArt·OLE 개체(미리보기 그림)
    fn frame<'a>(&mut self, gf: Node<'a, 'a>, rels: &Rels, xf: Xf, up: &Layers<'a>, out: &mut Vec<Placed>) {
        let Some((off, ext)) = gf.child("xfrm").and_then(off_ext) else { return };
        let (x, y, w, h) = xf.rect(off, ext);
        let rid_of = |n: Node| n.attributes().find(|a| a.name() == "id" && a.namespace().is_some()).map(|a| a.value().to_string());
        // 차트
        if let Some(c) = gf.descendants().find(|n| n.has_tag_name_local("chart")) {
            let path = rid_of(c).and_then(|id| rels.get(&id).filter(|r| !r.1).map(|r| r.0.clone()));
            if let Some(xml) = path.and_then(|p| self.pkg.text(&p)) {
                let color = |n: Node| self.color(n);
                if let Some(chart) = super::chart::read(&xml, &color, w, h) {
                    out.push(Placed { x, y, w, h, content: PlacedContent::Chart(chart), ..Default::default() });
                }
            }
            return;
        }
        // SmartArt: PowerPoint가 그려 둔 도형 묶음(diagrams/drawingN.xml)을 그대로 쓴다
        if let Some(ids) = gf.descendants().find(|n| n.has_tag_name_local("relIds")) {
            let dm = ids.attributes().find(|a| a.name() == "dm").and_then(|a| rels.get(a.value())).map(|r| r.0.clone());
            // 데이터 부분이 그림 부분의 번호를 알려 준다 (dsp:dataModelExt relId)
            let drawing = dm
                .and_then(|p| self.pkg.text(&p))
                .and_then(|x| {
                    let d = roxmltree::Document::parse(&x).ok()?;
                    let rel = d.descendants().find(|n| n.has_tag_name_local("dataModelExt"))?.attr("relId")?.to_string();
                    rels.get(&rel).map(|r| r.0.clone())
                })
                .or_else(|| {
                    let mut v: Vec<&String> = rels.values().filter(|r| r.0.contains("diagrams/drawing")).map(|r| &r.0).collect();
                    v.sort();
                    (v.len() == 1).then(|| v[0].clone())
                });
            if let Some(path) = drawing {
                if let Some(x) = self.pkg.text(&path) {
                    if let Ok(d) = roxmltree::Document::parse(&x) {
                        let drels = self.pkg.rels(&path);
                        if let Some(tree) = d.root_element().child("spTree") {
                            // 그림 속 좌표는 틀의 왼쪽 위 기준
                            let inner = Xf { ax: xf.ax + xf.bx * off.0, bx: xf.bx, ay: xf.ay + xf.by * off.1, by: xf.by };
                            let lay = Layers { layout: None, master: None, tx_styles: None, default_style: None, is_slide: true };
                            self.shapes(tree, &drels, inner, &lay, out);
                        }
                    }
                }
            }
            return;
        }
        // OLE 개체(엑셀 표 붙여넣기 등): 미리보기 그림
        if let Some(pic) = gf.descendants().find(|n| n.has_tag_name_local("pic")) {
            if let Some(rid) = pic.descendants().find(|n| n.has_tag_name_local("blip")).and_then(|b| b.attr("embed")) {
                if let Some(f) = self.image(rels, rid) {
                    out.push(Placed { x, y, w, h, content: PlacedContent::Image(f), ..Default::default() });
                }
            }
            let _ = up;
            return;
        }
        let Some(tbl) = gf.find("tbl") else { return };
        let widths: Vec<f32> = tbl.child("tblGrid").map(|g| g.children_named("gridCol").filter_map(|c| c.attr_f("w")).collect()).unwrap_or_default();
        let tpr = tbl.child("tblPr");
        let flag = |k| tpr.is_some_and(|p| p.attr(k) == Some("1") || p.attr(k) == Some("true"));
        let (first_row, band_row, last_row) = (flag("firstRow"), flag("bandRow"), flag("lastRow"));
        // 표 스타일(ppt/tableStyles.xml)에서 부분별(전체·첫 줄·줄무늬…) 칸 색과 글자 모양
        let style_id = tpr.and_then(|p| p.child("tableStyleId")).and_then(|s| s.text()).map(|s| s.trim().to_string());
        let ts_xml = self.pkg.text("ppt/tableStyles.xml").unwrap_or_default();
        let ts_dom = roxmltree::Document::parse(&ts_xml).ok();
        let tstyle = ts_dom.as_ref().and_then(|d| {
            let root = d.root_element();
            let id = style_id.clone().or_else(|| root.attr("def").map(String::from))?;
            root.children_named("tblStyle").find(|s| s.attr("styleId") == Some(id.as_str()))
        });
        let part = |name: &str| tstyle.and_then(|s| s.child(name));
        let part_fill = |p: Option<Node>| p.and_then(|p| p.child("tcStyle")).and_then(|t| t.child("fill")).and_then(|f| self.fill_color(f)).flatten();
        let part_text = |p: Option<Node>| -> (Option<[u8; 3]>, bool) {
            let tx = p.and_then(|p| p.child("tcTxStyle"));
            let color = tx.and_then(|t| t.children().find(|c| c.is_element() && c.local().ends_with("Clr"))).and_then(|c| self.color(c));
            (color, tx.is_some_and(|t| t.attr("b") == Some("on")))
        };
        let nrows = tbl.children_named("tr").count();
        let mut rows = Vec::new();
        for (ri, tr) in tbl.children_named("tr").enumerate() {
            let mut cells = Vec::new();
            // 이 줄에 해당하는 스타일 부분 (첫 줄 > 마지막 줄 > 줄무늬 > 전체)
            let body_i = ri.saturating_sub(first_row as usize);
            let which = if first_row && ri == 0 {
                "firstRow"
            } else if last_row && ri + 1 == nrows {
                "lastRow"
            } else if band_row && body_i % 2 == 0 {
                "band1H"
            } else {
                "wholeTbl"
            };
            let (pfill, (pcolor, pbold)) = (part_fill(part(which)).or_else(|| part_fill(part("wholeTbl"))), {
                let (c, b) = part_text(part(which));
                (c.or(part_text(part("wholeTbl")).0), b)
            });
            for tc in tr.children_named("tc") {
                if tc.attr("hMerge") == Some("1") || tc.attr("vMerge") == Some("1") {
                    continue;
                }
                let n = |k| tc.attr_f(k).unwrap_or(1.0).clamp(1.0, 1000.0) as usize;
                let mut blocks = tc.child("txBody").map(|t| self.paragraphs(t, &[], 1.0, pcolor, rels)).unwrap_or_default();
                if pbold {
                    set_bold(&mut blocks);
                }
                let fill = tc.child("tcPr").and_then(|p| self.fill_color(p)).unwrap_or(pfill);
                cells.push(Cell { blocks, colspan: n("gridSpan"), rowspan: n("rowSpan"), fill, ..Default::default() });
            }
            rows.push(cells);
        }
        let table = Block::Table { rows, header_rows: first_row as usize, widths };
        out.push(Placed {
            x,
            y,
            w,
            h,
            content: PlacedContent::Text { blocks: vec![table], valign: VAlign::Top, inset: [0.0; 4] },
            ..Default::default()
        });
    }

    /// 글자 속성(rPr / defRPr)을 모양에 덧씌운다
    fn apply_rpr(&self, s: &mut Style, r: Node, scale: f32, rels: &Rels) {
        if let Some(sz) = r.attr_f("sz") {
            s.size = Some(sz / 100.0 * scale);
        }
        if let Some(b) = r.attr("b") {
            s.bold = b == "1" || b == "true";
        }
        if let Some(i) = r.attr("i") {
            s.italic = i == "1" || i == "true";
        }
        if let Some(u) = r.attr("u") {
            s.underline = u != "none";
        }
        if let Some(st) = r.attr("strike") {
            s.strike = st != "noStrike";
        }
        if let Some(b) = r.attr_f("baseline") {
            s.sup = b > 0.0;
            s.sub = b < 0.0;
        }
        if let Some(c) = self.fill_color(r) {
            s.color = c;
        }
        if let Some(c) = r.child("highlight").and_then(|h| h.children().find(|x| x.is_element())).and_then(|x| self.color(x)) {
            s.highlight = Some(c);
        }
        if let Some(tf) = r.child("latin").and_then(|l| l.attr("typeface")) {
            s.font = match tf {
                "+mj-lt" => self.theme.major.clone(),
                "+mn-lt" => self.theme.minor.clone(),
                t if t.starts_with('+') => None,
                t => Some(t.to_string()),
            };
        }
        if let Some(rid) = r.child("hlinkClick").and_then(|h| h.attr("id")) {
            if let Some((t, true)) = rels.get(rid) {
                s.link = Some(t.clone());
            }
        }
    }

    fn paragraphs(&self, tx: Node, chain: &[Node], scale: f32, font_color: Option<[u8; 3]>, rels: &Rels) -> Vec<Block> {
        let mut out = Vec::new();
        let mut counters = [0u32; 9];
        for p in tx.children_named("p") {
            let ppr = p.child("pPr");
            let lvl = ppr.and_then(|x| x.attr_f("lvl")).unwrap_or(0.0).clamp(0.0, 8.0) as usize;
            let tag = format!("lvl{}pPr", lvl + 1);
            let levels: Vec<Node> = ppr.into_iter().chain(chain.iter().filter_map(|c| c.child(&tag))).collect();
            let align = match levels.iter().find_map(|l| l.attr("algn")) {
                Some("ctr") => Align::Center,
                Some("r") => Align::Right,
                Some("just") | Some("dist") => Align::Justify,
                _ => Align::Left,
            };
            let indent = levels.iter().find_map(|l| l.attr_f("marL")).map(|v| v * EMU).unwrap_or(0.0);
            // 기본 글자 모양: 사슬의 아래(먼 것)부터 차례로 덧씌운다
            let mut base = Style { color: font_color, size: Some(18.0 * scale), ..Default::default() };
            for l in levels.iter().rev() {
                if let Some(d) = l.child("defRPr") {
                    self.apply_rpr(&mut base, d, scale, rels);
                }
            }
            // 테마 도형 모양(style)의 글자색은 기본 글자 모양보다 앞선다 (파란 도형 위 흰 글자 등)
            if font_color.is_some() {
                base.color = font_color;
            }
            let mut inl = Vec::new();
            for r in p.children().filter(|c| c.is_element()) {
                match r.local() {
                    "r" | "fld" => {
                        let mut s = base.clone();
                        if let Some(rp) = r.child("rPr") {
                            self.apply_rpr(&mut s, rp, scale, rels);
                        }
                        let t: String = r.children_named("t").filter_map(|t| t.text()).collect();
                        if !t.is_empty() {
                            match inl.last_mut() {
                                Some(Inline::Text(prev, ps)) if *ps == s => prev.push_str(&t),
                                _ => inl.push(Inline::Text(t, s)),
                            }
                        }
                    }
                    "br" => inl.push(Inline::Break),
                    _ => {}
                }
            }
            if inl.is_empty() {
                // 빈 줄: 그 줄 글자 크기만큼 띄운다
                let size = p.child("endParaRPr").and_then(|e| e.attr_f("sz")).map(|v| v / 100.0 * scale).or(base.size);
                inl.push(Inline::Text("\u{a0}".into(), Style { size, ..Default::default() }));
                counters[lvl] = 0;
                out.push(Block::Para(Para { inlines: inl, align, indent: 0.0 }));
                continue;
            }
            // 글머리 기호
            let bullet = levels.iter().find_map(|l| {
                if l.child("buNone").is_some() {
                    Some(None)
                } else if let Some(c) = l.child("buChar") {
                    let font = l.child("buFont").and_then(|f| f.attr("typeface")).unwrap_or("");
                    let ch = c.attr("char").unwrap_or("•");
                    // Wingdings 같은 기호 글꼴의 글자는 다른 글꼴에선 엉뚱한 글자라 •로 바꾼다
                    let ch = if font.contains("Wingdings") || font.contains("Symbol") || font.contains("Webdings") { "•" } else { ch };
                    Some(Some(ch.to_string()))
                } else if let Some(a) = l.child("buAutoNum") {
                    let start = a.attr_f("startAt").unwrap_or(1.0) as u32;
                    let ty = a.attr("type").unwrap_or("arabicPeriod");
                    counters[lvl] += 1;
                    let n = start + counters[lvl] - 1;
                    let label = if ty.starts_with("alphaLc") {
                        ((b'a' + ((n - 1) % 26) as u8) as char).to_string()
                    } else if ty.starts_with("alphaUc") {
                        ((b'A' + ((n - 1) % 26) as u8) as char).to_string()
                    } else if ty.starts_with("circleNum") {
                        char::from_u32(0x2460 + n.clamp(1, 20) - 1).unwrap_or('•').to_string()
                    } else {
                        n.to_string()
                    };
                    let sep = if ty.ends_with("ParenR") { ")" } else if ty.ends_with("ParenBoth") { ")" } else { "." };
                    let pre = if ty.ends_with("ParenBoth") { "(" } else { "" };
                    Some(Some(format!("{pre}{label}{sep}")))
                } else {
                    None
                }
            });
            if !matches!(bullet, Some(Some(ref b)) if b.ends_with(['.', ')'])) {
                for c in counters.iter_mut().skip(lvl) {
                    *c = 0;
                }
            }
            if let Some(Some(b)) = bullet {
                let mut bs = base.clone();
                bs.link = None;
                inl.insert(0, Inline::Text(format!("{b}\u{a0}"), bs));
            }
            out.push(Block::Para(Para { inlines: inl, align, indent }));
        }
        out
    }
}

fn set_bold(bs: &mut [Block]) {
    for b in bs {
        if let Block::Para(p) = b {
            for i in &mut p.inlines {
                if let Inline::Text(_, s) = i {
                    s.bold = true;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn hsl_roundtrip() {
        let c = [200, 100, 50];
        let (h, s, l) = super::rgb_to_hsl(c);
        let back = super::hsl_to_rgb(h, s, l);
        assert!(c.iter().zip(back).all(|(a, b)| (*a as i32 - b as i32).abs() <= 1));
    }
}
