//! Office 차트(word/charts/chart1.xml, ppt/charts/chart1.xml)와 ODF 차트(ODT 안 Object 1/content.xml) → 차트 모델.
//! 차트 XML에는 원래 엑셀 표를 가리키는 주소와 함께 '마지막으로 계산된 값'(numCache·strCache)이
//! 들어 있어서, 엑셀 없이도 그 값으로 그래프를 다시 그릴 수 있다.

use roxmltree::Node;

use super::xml::{NodeExt, hex_color};
use super::{Chart, ChartKind, Series};

/// 색 요소(srgbClr·schemeClr…) → RGB. 문서마다 테마가 달라 읽는 쪽이 넘긴다.
pub type ColorFn<'a> = dyn Fn(Node) -> Option<[u8; 3]> + 'a;

/// 기본 색풀이: srgbClr과 강조색(accent1~6)만
pub fn basic_color(c: Node) -> Option<[u8; 3]> {
    const ACCENT: [[u8; 3]; 6] =
        [[0x44, 0x72, 0xC4], [0xED, 0x7D, 0x31], [0xA5, 0xA5, 0xA5], [0xFF, 0xC0, 0x00], [0x5B, 0x9B, 0xD5], [0x70, 0xAD, 0x47]];
    match c.local() {
        "srgbClr" => hex_color(c.attr("val")?),
        "sysClr" => hex_color(c.attr("lastClr")?),
        "schemeClr" => {
            let v = c.attr("val")?;
            let n: usize = v.strip_prefix("accent")?.parse().ok()?;
            ACCENT.get(n.checked_sub(1)?).copied()
        }
        _ => None,
    }
}

pub fn read(xml: &str, color: &ColorFn, width: f32, height: f32) -> Option<Chart> {
    let dom = roxmltree::Document::parse(xml).ok()?;
    let chart = dom.root_element().child("chart")?;
    let plot = chart.child("plotArea")?;
    // 그림 영역 안의 첫 번째 그래프 종류를 쓴다 (막대+꺾은선 혼합이면 막대)
    let g = plot.children().find(|n| n.is_element() && n.local().ends_with("Chart"))?;
    let grouping = g.child("grouping").and_then(|x| x.attr("val")).unwrap_or("clustered");
    let stacked = grouping.contains("tacked");
    let kind = match g.local() {
        "barChart" | "bar3DChart" => {
            if g.child("barDir").and_then(|d| d.attr("val")) == Some("bar") {
                ChartKind::Bar { stacked }
            } else {
                ChartKind::Column { stacked }
            }
        }
        "pieChart" | "pie3DChart" | "doughnutChart" | "ofPieChart" => ChartKind::Pie,
        _ => ChartKind::Line, // 꺾은선·영역·분산형·방사형 등은 꺾은선으로
    };
    // 제목: 직접 쓴 글(rich 안의 a:t) 또는 셀을 가리키는 값(c:v)
    let title = chart.child("title").map(|t| {
        let tag = if t.find("rich").is_some() { "t" } else { "v" };
        t.descendants().filter(|d| d.has_tag_name_local(tag)).filter_map(|d| d.text()).collect::<String>()
    });
    let auto_deleted = chart.child("autoTitleDeleted").is_some_and(|a| a.attr("val") == Some("1"));
    let mut categories: Vec<String> = Vec::new();
    let mut series = Vec::new();
    for ser in g.children_named("ser") {
        let name = ser
            .child("tx")
            .map(|t| t.descendants().filter(|d| d.has_tag_name_local("v") || d.has_tag_name_local("t")).filter_map(|d| d.text()).collect::<String>())
            .unwrap_or_default();
        let values = ser.child("val").or_else(|| ser.child("yVal")).map(cache_values).unwrap_or_default();
        if categories.is_empty() {
            if let Some(cat) = ser.child("cat").or_else(|| ser.child("xVal")) {
                categories = cache_strings(cat);
            }
        }
        let col = fill(ser).and_then(|f| f.children().find(|x| x.is_element())).and_then(color);
        let mut point_colors = Vec::new();
        for dpt in ser.children_named("dPt") {
            let idx = dpt.child("idx").and_then(|i| i.attr_f("val")).unwrap_or(0.0) as usize;
            if idx < 1000 {
                if point_colors.len() <= idx {
                    point_colors.resize(idx + 1, None);
                }
                point_colors[idx] = fill(dpt).and_then(|f| f.children().find(|x| x.is_element())).and_then(color);
            }
        }
        series.push(Series { name, values, color: col, point_colors });
    }
    if series.is_empty() {
        return None;
    }
    // 제목이 따로 없고 계열이 하나면 그 이름이 제목 (PowerPoint·Word가 그렇게 보여 준다)
    let title = match title.filter(|t| !t.trim().is_empty()) {
        Some(t) => Some(t),
        None if !auto_deleted && series.len() == 1 && chart.child("title").is_some() => Some(series[0].name.clone()),
        None => None,
    };
    Some(Chart { kind, title, categories, series, width, height })
}

/// ODF 차트(ODT·ODP 안의 "Object 1/content.xml") → 차트 모델.
/// 값은 차트 안에 든 작은 표(<table:table>, 'local-table')에 있다:
/// 첫 줄 = 계열 이름, 첫 칸 = 항목 이름. 각 계열(<chart:series>)은 그 표의 어느 칸을 쓰는지 주소로 가리킨다.
pub fn read_odf(xml: &str, width: f32, height: f32) -> Option<Chart> {
    let dom = roxmltree::Document::parse(xml).ok()?;
    let root = dom.root_element();
    let chart = root.descendants().find(|n| n.has_tag_name_local("chart") && n.attr("class").is_some())?;
    let style = |name: Option<&str>| {
        let name = name?;
        root.descendants().find(|s| s.has_tag_name_local("style") && s.attr("name") == Some(name))
    };
    let plot = chart.child("plot-area")?;
    let pprops = style(plot.attr("style-name")).and_then(|s| s.child("chart-properties"));
    let pp = |k: &str| pprops.and_then(|p| p.attr(k));
    let stacked = pp("stacked") == Some("true") || pp("percentage") == Some("true");
    let class = chart.attr("class").unwrap_or("");
    let class = class.rsplit(':').next().unwrap_or(class);
    let kind = match class {
        // chart:vertical="true"면 막대가 가로로 눕는다
        "bar" if pp("vertical") == Some("true") => ChartKind::Bar { stacked },
        "bar" => ChartKind::Column { stacked },
        "circle" | "ring" => ChartKind::Pie,
        _ => ChartKind::Line,
    };
    let title = chart
        .child("title")
        .map(|t| t.descendants().filter(|d| d.is_text()).filter_map(|d| d.text()).collect::<String>())
        .filter(|t| !t.trim().is_empty());

    // 안의 표 → 칸들 (숫자, 글자)
    let mut grid: Vec<Vec<(Option<f64>, String)>> = Vec::new();
    if let Some(table) = chart.find("table") {
        for row in table.descendants().filter(|r| r.has_tag_name_local("table-row")).take(10_000) {
            let mut cells = Vec::new();
            for c in row.children().filter(|c| c.has_tag_name_local("table-cell") || c.has_tag_name_local("covered-table-cell")) {
                let rep = c.attr_f("number-columns-repeated").unwrap_or(1.0).clamp(1.0, 1000.0) as usize;
                let v = c.attr("value").and_then(|v| v.parse::<f64>().ok()).filter(|v| v.is_finite());
                let t: String = c.descendants().filter(|d| d.is_text()).filter_map(|d| d.text()).collect();
                for _ in 0..rep {
                    cells.push((v, t.clone()));
                }
            }
            grid.push(cells);
        }
    }
    let cell = |r: usize, c: usize| grid.get(r).and_then(|row| row.get(c));
    let props = |n: Node| style(n.attr("style-name")).and_then(|s| s.child("graphic-properties"));
    let line_like = matches!(kind, ChartKind::Line);
    let color_of = |n: Node| {
        let g = props(n)?;
        let k = if line_like { "stroke-color" } else { "fill-color" };
        g.attr(k).or_else(|| g.attr("fill-color")).and_then(hex_color)
    };

    let mut categories = Vec::new();
    let mut series = Vec::new();
    for (i, s) in plot.children_named("series").enumerate() {
        let range = s.attr("values-cell-range-address").and_then(parse_range);
        let ((c0, r0), (c1, r1)) = range.unwrap_or(((i + 1, 1), (i + 1, grid.len().saturating_sub(1).max(1))));
        let (values, cats): (Vec<Option<f64>>, Vec<String>) = if c0 == c1 {
            // 세로로 놓인 계열: 같은 열의 여러 줄, 항목 이름은 첫 열
            (r0..=r1.min(r0 + 10_000)).map(|r| (cell(r, c0).and_then(|x| x.0), cell(r, 0).map(|x| x.1.clone()).unwrap_or_default())).unzip()
        } else {
            // 가로로 놓인 계열: 같은 줄의 여러 열, 항목 이름은 첫 줄
            (c0..=c1.min(c0 + 10_000)).map(|c| (cell(r0, c).and_then(|x| x.0), cell(0, c).map(|x| x.1.clone()).unwrap_or_default())).unzip()
        };
        if categories.is_empty() {
            categories = cats;
        }
        let name = s
            .attr("label-cell-address")
            .and_then(parse_range)
            .and_then(|((c, r), _)| cell(r, c).map(|x| x.1.clone()))
            .unwrap_or_default();
        let mut point_colors = Vec::new();
        for dp in s.children_named("data-point") {
            let rep = dp.attr_f("repeated").unwrap_or(1.0).clamp(1.0, 1000.0) as usize;
            let col = color_of(dp);
            for _ in 0..rep {
                if point_colors.len() < 10_000 {
                    point_colors.push(col);
                }
            }
        }
        if point_colors.iter().all(|c| c.is_none()) {
            point_colors.clear();
        }
        series.push(Series { name, values, color: color_of(s), point_colors });
    }
    if series.is_empty() || series.iter().all(|s| s.values.iter().all(|v| v.is_none())) {
        return None;
    }
    Some(Chart { kind, title, categories, series, width, height })
}

/// "local-table.$B$2:.$B$5" → ((열 1, 줄 1), (열 1, 줄 4)) — 0부터 센다
fn parse_range(s: &str) -> Option<((usize, usize), (usize, usize))> {
    let s = s.split_whitespace().next()?;
    let mut parts = s.split(':');
    let a = parse_cell(parts.next()?)?;
    let b = parts.next().and_then(parse_cell).unwrap_or(a);
    Some((a, b))
}

fn parse_cell(s: &str) -> Option<(usize, usize)> {
    let s = s.rsplit('.').next()?.replace('$', "");
    let letters: String = s.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
    let digits: String = s.chars().skip(letters.len()).collect();
    let col = letters.to_ascii_uppercase().bytes().try_fold(0usize, |a, b| a.checked_mul(26)?.checked_add((b - b'A' + 1) as usize))?;
    let row: usize = digits.parse().ok()?;
    Some((col.checked_sub(1)?, row.checked_sub(1)?))
}

/// 계열·점의 채우기 색 요소 (spPr/solidFill, 꺾은선이면 spPr/ln/solidFill)
fn fill<'a, 'i>(n: Node<'a, 'i>) -> Option<Node<'a, 'i>> {
    let p = n.child("spPr")?;
    p.child("solidFill").or_else(|| p.child("ln").and_then(|l| l.child("solidFill")))
}

/// <c:val> 같은 곳의 숫자 캐시: <c:pt idx="2"><c:v>5</c:v></c:pt>
fn cache_values(n: Node) -> Vec<Option<f64>> {
    let Some(cache) = n.find("numCache").or_else(|| n.find("numLit")) else { return Vec::new() };
    let count = cache.child("ptCount").and_then(|c| c.attr_f("val")).unwrap_or(0.0) as usize;
    let mut out = vec![None; count.min(10_000)];
    for pt in cache.children_named("pt") {
        let idx = pt.attr_f("idx").unwrap_or(0.0) as usize;
        if idx >= 10_000 {
            continue;
        }
        if out.len() <= idx {
            out.resize(idx + 1, None);
        }
        out[idx] = pt.child("v").and_then(|v| v.text()).and_then(|t| t.trim().parse::<f64>().ok()).filter(|v| v.is_finite());
    }
    out
}

fn cache_strings(n: Node) -> Vec<String> {
    let Some(cache) = n.find("strCache").or_else(|| n.find("numCache")).or_else(|| n.find("strLit")) else {
        return Vec::new();
    };
    let count = cache.child("ptCount").and_then(|c| c.attr_f("val")).unwrap_or(0.0) as usize;
    let mut out = vec![String::new(); count.min(10_000)];
    for pt in cache.children_named("pt") {
        let idx = pt.attr_f("idx").unwrap_or(0.0) as usize;
        if idx >= 10_000 {
            continue;
        }
        if out.len() <= idx {
            out.resize(idx + 1, String::new());
        }
        out[idx] = pt.child("v").and_then(|v| v.text()).unwrap_or("").to_string();
    }
    out
}

#[cfg(test)]
mod tests {
    #[test]
    fn bar_chart() {
        let xml = r#"<c:chartSpace xmlns:c="c" xmlns:a="a"><c:chart><c:plotArea><c:barChart><c:barDir val="col"/><c:grouping val="clustered"/>
<c:ser><c:tx><c:strRef><c:strCache><c:pt idx="0"><c:v>매출</c:v></c:pt></c:strCache></c:strRef></c:tx>
<c:cat><c:strRef><c:strCache><c:ptCount val="2"/><c:pt idx="0"><c:v>1월</c:v></c:pt><c:pt idx="1"><c:v>2월</c:v></c:pt></c:strCache></c:strRef></c:cat>
<c:val><c:numRef><c:numCache><c:ptCount val="2"/><c:pt idx="0"><c:v>3</c:v></c:pt><c:pt idx="1"><c:v>5.5</c:v></c:pt></c:numCache></c:numRef></c:val></c:ser>
</c:barChart></c:plotArea></c:chart></c:chartSpace>"#;
        let c = super::read(xml, &super::basic_color, 300.0, 200.0).unwrap();
        assert_eq!(c.categories, ["1월", "2월"]);
        assert_eq!(c.series[0].values, [Some(3.0), Some(5.5)]);
        assert_eq!(c.series[0].name, "매출");
        let mut d = super::super::Document::default();
        d.blocks.push(super::super::Block::Chart(c));
        assert!(d.to_pdf().unwrap().starts_with(b"%PDF"));
    }

    #[test]
    fn odf_chart() {
        let xml = r##"<office:document-content xmlns:office="o" xmlns:chart="c" xmlns:table="t" xmlns:text="x" xmlns:style="s" xmlns:draw="d">
<office:automatic-styles><style:style style:name="ch3"><style:chart-properties chart:vertical="false"/></style:style>
<style:style style:name="ch4"><style:graphic-properties draw:fill-color="#4472c4"/></style:style></office:automatic-styles>
<office:body><office:chart><chart:chart chart:class="chart:bar"><chart:title><text:p>매출</text:p></chart:title>
<chart:plot-area chart:style-name="ch3"><chart:series chart:style-name="ch4" chart:values-cell-range-address="local-table.$C$2:.$C$3" chart:label-cell-address="local-table.$C$1"/></chart:plot-area>
<table:table table:name="local-table"><table:table-header-rows><table:table-row><table:table-cell/><table:table-cell><text:p>A</text:p></table:table-cell><table:table-cell><text:p>B</text:p></table:table-cell></table:table-row></table:table-header-rows>
<table:table-rows><table:table-row><table:table-cell><text:p>1월</text:p></table:table-cell><table:table-cell table:number-columns-repeated="2" office:value="7"/></table:table-row>
<table:table-row><table:table-cell><text:p>2월</text:p></table:table-cell><table:table-cell office:value="1"/><table:table-cell office:value="2.5"/></table:table-row></table:table-rows></table:table>
</chart:chart></office:chart></office:body></office:document-content>"##;
        let c = super::read_odf(xml, 300.0, 200.0).unwrap();
        assert_eq!(c.title.as_deref(), Some("매출"));
        assert_eq!(c.categories, ["1월", "2월"]);
        assert_eq!(c.series[0].name, "B");
        assert_eq!(c.series[0].values, [Some(7.0), Some(2.5)]);
        assert_eq!(c.series[0].color, Some([0x44, 0x72, 0xC4]));
        assert!(matches!(c.kind, super::ChartKind::Column { stacked: false }));
    }
}
