//! 픽셀 이미지 → 벡터(SVG, DXF). vtracer로 윤곽선을 따낸다.

use std::fmt::Write as _;
use std::path::Path;

use anyhow::{Result, anyhow};
use vtracer::ir::PathCmd;
use vtracer::{ColorImage, Config, FitMode, PointF64, Preset};

use super::Ctx;
use crate::formats::Format;

/// 큰 사진은 너무 오래 걸리므로 긴 변 2000px로 줄여서 따낸다.
const MAX_SIDE: u32 = 2000;

fn load_color_image(input: &Path, from: Format, ctx: &Ctx) -> Result<ColorImage> {
    let mut img = super::image::load(input, from, ctx)?;
    if img.width().max(img.height()) > MAX_SIDE {
        img = img.resize(MAX_SIDE, MAX_SIDE, image::imageops::FilterType::Lanczos3);
    }
    let rgba = img.to_rgba8();
    let (w, h) = rgba.dimensions();
    let mut ci = ColorImage::new_w_h(w as usize, h as usize);
    ci.pixels = rgba.into_raw();
    Ok(ci)
}

/// 컬러 이미지 → SVG
pub fn to_svg(input: &Path, from: Format, output: &Path, ctx: &Ctx) -> Result<()> {
    let img = load_color_image(input, from, ctx)?;
    (ctx.progress)(0.3);
    let config = Config::from_preset(Preset::Poster);
    let pipeline = config.build().map_err(|e| anyhow!("vtracer 설정 오류: {e:?}"))?;
    let svg = pipeline.to_svg(&img).map_err(|e| anyhow!("벡터 변환 실패: {e:?}"))?;
    std::fs::write(output, svg)?;
    Ok(())
}

/// 흑백으로 윤곽선을 따서 CAD용 DXF(R12) 폴리라인으로 저장한다.
pub fn to_dxf(input: &Path, from: Format, output: &Path, ctx: &Ctx) -> Result<()> {
    let img = load_color_image(input, from, ctx)?;
    (ctx.progress)(0.3);
    let config = Config {
        mode: FitMode::Polygon,
        ..Config::from_preset(Preset::Bw)
    };
    let pipeline = config.build().map_err(|e| anyhow!("vtracer 설정 오류: {e:?}"))?;
    let doc = pipeline.run(&img).map_err(|e| anyhow!("벡터 변환 실패: {e:?}"))?;
    let height = doc.height as f64;

    let mut dxf = String::new();
    // 최소한의 R12 DXF: ENTITIES 섹션만 있어도 대부분의 CAD가 읽는다
    dxf.push_str("0\nSECTION\n2\nHEADER\n9\n$ACADVER\n1\nAC1009\n9\n$INSUNITS\n70\n0\n0\nENDSEC\n");
    dxf.push_str("0\nSECTION\n2\nENTITIES\n");
    for shape in &doc.shapes {
        for sub in &shape.path.subpaths {
            let pts = flatten(&sub.commands);
            if pts.len() < 2 {
                continue;
            }
            dxf.push_str("0\nPOLYLINE\n8\n0\n66\n1\n70\n1\n");
            for p in &pts {
                // 이미지 좌표는 y가 아래로, DXF는 위로 증가한다
                let _ = write!(dxf, "0\nVERTEX\n8\n0\n10\n{:.3}\n20\n{:.3}\n", p.x, height - p.y);
            }
            dxf.push_str("0\nSEQEND\n8\n0\n");
        }
    }
    dxf.push_str("0\nENDSEC\n0\nEOF\n");
    std::fs::write(output, dxf)?;
    Ok(())
}

/// 곡선(3차 베지어)을 짧은 선분들로 펴서 점 목록으로 만든다.
fn flatten(cmds: &[PathCmd]) -> Vec<PointF64> {
    let mut pts: Vec<PointF64> = Vec::new();
    let mut cur = PointF64::new(0.0, 0.0);
    for c in cmds {
        match *c {
            PathCmd::MoveTo(p) | PathCmd::LineTo(p) => {
                pts.push(p);
                cur = p;
            }
            PathCmd::CubicTo(c1, c2, p) => {
                const STEPS: usize = 8;
                for i in 1..=STEPS {
                    let t = i as f64 / STEPS as f64;
                    let u = 1.0 - t;
                    let x = u * u * u * cur.x + 3.0 * u * u * t * c1.x + 3.0 * u * t * t * c2.x + t * t * t * p.x;
                    let y = u * u * u * cur.y + 3.0 * u * u * t * c1.y + 3.0 * u * t * t * c2.y + t * t * t * p.y;
                    pts.push(PointF64::new(x, y));
                }
                cur = p;
            }
            PathCmd::Close => {}
        }
    }
    // 닫힌 도형이므로 마지막 점이 첫 점과 같으면 뺀다 (70=1 플래그가 닫아준다)
    if pts.len() > 2 && pts.first() == pts.last() {
        pts.pop();
    }
    pts
}
