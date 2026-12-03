//! Word 수식(OMML, <m:oMath>)과 MathML(<math>) → Typst 수식 코드.
//! OMML은 수식을 구조로 적는다: <m:f>(분수) <m:num>분자</m:num><m:den>분모</m:den></m:f>,
//! <m:sSup>(위첨자) <m:e>밑</m:e><m:sup>지수</m:sup></m:sSup> …
//! 이것을 Typst 함수로 옮긴다: frac(분자, 분모), attach(밑, t: 지수) …
//!
//! 글자 속 특수문자(, ; ( ) 등)는 모두 역슬래시로 이스케이프하므로,
//! 우리가 만든 함수의 쉼표·괄호와 섞이지 않는다.

use roxmltree::Node;

use super::xml::NodeExt;

/// (Typst 수식 코드, 글자만 뽑은 것)
pub fn omml(n: Node) -> (String, String) {
    let mut src = String::new();
    conv(n, &mut src);
    let text: String = n.descendants().filter(|d| d.has_tag_name_local("t")).filter_map(|d| d.text()).collect();
    (src, text)
}

/// 자식들을 차례로 옮긴 것 (비어 있으면 "")
fn inner(n: Option<Node>) -> String {
    let mut s = String::new();
    if let Some(n) = n {
        for c in n.children().filter(|c| c.is_element()) {
            conv(c, &mut s);
        }
    }
    if s.trim().is_empty() { "\"\"".into() } else { s.trim().to_string() }
}

fn prop<'a>(n: Node<'a, 'a>, pr: &str, key: &str) -> Option<&'a str> {
    n.child(pr)?.child(key)?.attr("val")
}

fn hidden(n: Node, pr: &str, key: &str) -> bool {
    prop(n, pr, key).is_some_and(|v| v == "1" || v == "on" || v == "true")
}

fn conv(n: Node, out: &mut String) {
    let name = n.local();
    if name.ends_with("Pr") {
        return; // 속성 요소
    }
    let e = || inner(n.child("e"));
    let s = match name {
        "r" => {
            let plain = prop(n, "rPr", "sty") == Some("p") || n.child("rPr").and_then(|p| p.child("nor")).is_some();
            let t: String = n.children().filter(|c| c.has_tag_name_local("t")).filter_map(|c| c.text()).collect();
            text(&t, plain)
        }
        "f" => {
            let (num, den) = (inner(n.child("num")), inner(n.child("den")));
            match prop(n, "fPr", "type") {
                Some("noBar") => format!("binom({num}, {den})"),
                _ => format!("frac({num}, {den})"),
            }
        }
        "sSup" => format!("attach({}, t: {})", e(), inner(n.child("sup"))),
        "sSub" => format!("attach({}, b: {})", e(), inner(n.child("sub"))),
        "sSubSup" => format!("attach({}, b: {}, t: {})", e(), inner(n.child("sub")), inner(n.child("sup"))),
        "sPre" => format!("attach({}, bl: {}, tl: {})", e(), inner(n.child("sub")), inner(n.child("sup"))),
        "rad" => {
            let deg = inner(n.child("deg"));
            if hidden(n, "radPr", "degHide") || deg == "\"\"" {
                format!("sqrt({})", e())
            } else {
                format!("root({deg}, {})", e())
            }
        }
        "nary" => {
            let ch = prop(n, "naryPr", "chr").and_then(|c| c.chars().next()).unwrap_or('∫');
            let op = symbol(ch);
            let limits = prop(n, "naryPr", "limLoc") != Some("subSup") && ch != '∫' && !('∫'..='∳').contains(&ch);
            let op = if limits { format!("limits({op})") } else { op };
            let mut a = op.clone();
            let (sub_h, sup_h) = (hidden(n, "naryPr", "subHide"), hidden(n, "naryPr", "supHide"));
            let (sub, sup) = (inner(n.child("sub")), inner(n.child("sup")));
            if !(sub_h || sub == "\"\"") || !(sup_h || sup == "\"\"") {
                a = format!("attach({op}");
                if !(sub_h || sub == "\"\"") {
                    a.push_str(&format!(", b: {sub}"));
                }
                if !(sup_h || sup == "\"\"") {
                    a.push_str(&format!(", t: {sup}"));
                }
                a.push(')');
            }
            format!("{a} {}", e())
        }
        "d" => {
            let beg = prop(n, "dPr", "begChr").map(String::from).unwrap_or_else(|| "(".into());
            let end = prop(n, "dPr", "endChr").map(String::from).unwrap_or_else(|| ")".into());
            let sep = prop(n, "dPr", "sepChr").map(String::from).unwrap_or_else(|| "|".into());
            let parts: Vec<String> = n.children_named("e").map(|x| inner(Some(x))).collect();
            let body = parts.join(&format!(" {} ", delim(&sep)));
            let (b, en) = (delim(&beg), delim(&end));
            if b.is_empty() && en.is_empty() {
                body
            } else {
                format!("lr({b} {body} {en})")
            }
        }
        "func" => format!("{} {}", inner(n.child("fName")), e()),
        "acc" => {
            let ch = prop(n, "accPr", "chr").and_then(|c| c.chars().next()).unwrap_or('\u{302}');
            let f = match ch {
                '\u{300}' | '`' => "grave",
                '\u{301}' | '´' => "acute",
                '\u{303}' | '~' => "tilde",
                '\u{304}' | '\u{305}' | '¯' => "macron",
                '\u{306}' => "breve",
                '\u{307}' | '˙' => "dot",
                '\u{308}' | '¨' => "dot.double",
                '\u{30C}' => "caron",
                '\u{20D7}' | '\u{20D6}' | '→' => "arrow",
                _ => "hat",
            };
            format!("{f}({})", e())
        }
        "bar" => match prop(n, "barPr", "pos") {
            Some("bot") => format!("underline({})", e()),
            _ => format!("overline({})", e()),
        },
        "groupChr" => match prop(n, "groupChrPr", "pos") {
            Some("top") => format!("overbrace({})", e()),
            _ => format!("underbrace({})", e()),
        },
        "limLow" => format!("attach(limits({}), b: {})", e(), inner(n.child("lim"))),
        "limUpp" => format!("attach(limits({}), t: {})", e(), inner(n.child("lim"))),
        "m" => {
            let rows: Vec<String> = n
                .children_named("mr")
                .map(|r| r.children_named("e").map(|x| inner(Some(x))).collect::<Vec<_>>().join(", "))
                .collect();
            if rows.is_empty() {
                String::new()
            } else {
                format!("mat(delim: #none, {})", rows.join("; "))
            }
        }
        "eqArr" => {
            let rows: Vec<String> = n.children_named("e").map(|x| inner(Some(x))).collect();
            rows.join(" \\ ")
        }
        "oMathPara" => {
            let rows: Vec<String> = n.children_named("oMath").map(|x| inner(Some(x))).collect();
            rows.join(" \\ ")
        }
        // 묶음·테두리·빈칸 같은 것은 안의 내용만
        _ => {
            let mut s = String::new();
            for c in n.children().filter(|c| c.is_element()) {
                conv(c, &mut s);
            }
            s
        }
    };
    if !s.is_empty() {
        if !out.is_empty() && !out.ends_with(' ') {
            out.push(' ');
        }
        out.push_str(&s);
    }
}

/// MathML(ODT·LibreOffice 수식, 웹 문서의 <math>) → (Typst 수식 코드, 글자만 뽑은 것).
/// MathML도 구조로 적는다: <mfrac>분자 분모</mfrac>, <msup>밑 지수</msup>, <mi>x</mi>(변수) …
pub fn mathml(n: Node) -> (String, String) {
    let mut src = String::new();
    ml(n, &mut src);
    let text: String = n
        .descendants()
        .filter(|d| matches!(d.local(), "mi" | "mn" | "mo" | "mtext" | "ms") && !in_annotation(*d))
        .filter_map(|d| d.text())
        .collect();
    (src, text)
}

fn in_annotation(n: Node) -> bool {
    n.ancestors().any(|a| matches!(a.local(), "annotation" | "annotation-xml"))
}

/// 요소 하나를 옮긴 것 (비어 있으면 "")
fn ml_one(n: Option<Node>) -> String {
    let mut s = String::new();
    if let Some(n) = n {
        ml(n, &mut s);
    }
    if s.trim().is_empty() { "\"\"".into() } else { s.trim().to_string() }
}

/// 위·아래에 붙는 글자 하나가 꾸밈표(^ ~ → ‾ …)면 그 Typst 함수 이름
fn ml_accent(n: Node, over: bool) -> Option<&'static str> {
    if n.local() != "mo" {
        return None;
    }
    let t = n.text()?.trim();
    let mut cs = t.chars();
    let c = cs.next()?;
    if cs.next().is_some() {
        return None;
    }
    Some(match (c, over) {
        ('^' | 'ˆ' | '\u{302}', true) => "hat",
        ('~' | '˜' | '\u{303}', true) => "tilde",
        ('¯' | '‾' | '_' | '\u{305}' | '\u{304}', true) => "overline",
        ('¯' | '‾' | '_' | '\u{332}', false) => "underline",
        ('→' | '\u{20D7}', true) => "arrow",
        ('˙' | '.' | '\u{307}', true) => "dot",
        ('¨' | '\u{308}', true) => "dot.double",
        ('´' | '\u{301}', true) => "acute",
        ('`' | '\u{300}', true) => "grave",
        ('ˇ' | '\u{30C}', true) => "caron",
        ('˘' | '\u{306}', true) => "breve",
        ('⏞', true) => "overbrace",
        ('⏟', false) => "underbrace",
        _ => return None,
    })
}

fn ml(n: Node, out: &mut String) {
    if !n.is_element() {
        return;
    }
    let kids: Vec<Node> = n.children().filter(|c| c.is_element()).collect();
    let arg = |i: usize| ml_one(kids.get(i).copied());
    let all = || {
        let mut s = String::new();
        for c in &kids {
            ml(*c, &mut s);
        }
        s
    };
    let t = || n.text().map(str::trim).unwrap_or("").to_string();
    let s = match n.local() {
        "annotation" | "annotation-xml" | "none" | "mprescripts" => return,
        // <semantics>는 첫 자식이 수식이고 나머지는 다른 표기(StarMath 등)
        "semantics" => kids.first().map(|k| ml_one(Some(*k))).unwrap_or_default(),
        "mi" => {
            let t = t();
            text(&t, t.chars().count() > 1 || n.attr("mathvariant") == Some("normal"))
        }
        "mn" | "mo" => text(&t(), true),
        "mtext" | "ms" => {
            let t = t();
            if t.is_empty() { String::new() } else { quote(&t) }
        }
        "mspace" => String::new(),
        "mfrac" => {
            if n.attr("linethickness").is_some_and(|l| l.trim_start_matches('0').trim_start_matches('.').is_empty() || l == "0pt") {
                format!("binom({}, {})", arg(0), arg(1))
            } else {
                format!("frac({}, {})", arg(0), arg(1))
            }
        }
        "msup" => format!("attach({}, t: {})", arg(0), arg(1)),
        "msub" => format!("attach({}, b: {})", arg(0), arg(1)),
        "msubsup" => format!("attach({}, b: {}, t: {})", arg(0), arg(1), arg(2)),
        "mover" => match kids.get(1).and_then(|k| ml_accent(*k, true)) {
            Some(f) => format!("{f}({})", arg(0)),
            None => format!("attach(limits({}), t: {})", arg(0), arg(1)),
        },
        "munder" => match kids.get(1).and_then(|k| ml_accent(*k, false)) {
            Some(f) => format!("{f}({})", arg(0)),
            None => format!("attach(limits({}), b: {})", arg(0), arg(1)),
        },
        "munderover" => format!("attach(limits({}), b: {}, t: {})", arg(0), arg(1), arg(2)),
        "msqrt" => {
            let a = all();
            format!("sqrt({})", if a.trim().is_empty() { "\"\"" } else { a.trim() })
        }
        "mroot" => format!("root({}, {})", arg(1), arg(0)),
        "mfenced" => {
            let open = n.attr("open").unwrap_or("(");
            let close = n.attr("close").unwrap_or(")");
            let sep = n.attr("separators").unwrap_or(",").trim().chars().next().map(|c| c.to_string()).unwrap_or_default();
            let parts: Vec<String> = kids.iter().map(|k| ml_one(Some(*k))).collect();
            let joiner = if sep.is_empty() { " ".to_string() } else { format!(" {} ", delim(&sep)) };
            let (b, e) = (delim(open), delim(close));
            format!("lr({b} {} {e})", parts.join(&joiner))
        }
        "mtable" => {
            let rows: Vec<String> = kids
                .iter()
                .filter(|r| matches!(r.local(), "mtr" | "mlabeledtr"))
                .map(|r| {
                    r.children()
                        .filter(|c| c.has_tag_name_local("mtd"))
                        .map(|c| {
                            let mut s = String::new();
                            for x in c.children() {
                                ml(x, &mut s);
                            }
                            if s.trim().is_empty() { "\"\"".to_string() } else { s.trim().to_string() }
                        })
                        .collect::<Vec<_>>()
                        .join(", ")
                })
                .collect();
            if rows.is_empty() { String::new() } else { format!("mat(delim: #none, {})", rows.join("; ")) }
        }
        "mmultiscripts" => {
            // 밑 다음에 (아래, 위) 짝들, <mprescripts/> 뒤는 앞첨자
            let base = arg(0);
            let pre = kids.iter().position(|k| k.local() == "mprescripts");
            let post: Vec<&Node> = kids.iter().skip(1).take(pre.map_or(usize::MAX, |p| p - 1)).collect();
            let (b, t) = (post.first().map(|k| ml_one(Some(**k))), post.get(1).map(|k| ml_one(Some(**k))));
            let mut a = format!("attach({base}");
            if let Some(b) = b.filter(|b| b != "\"\"") {
                a.push_str(&format!(", b: {b}"));
            }
            if let Some(t) = t.filter(|t| t != "\"\"") {
                a.push_str(&format!(", t: {t}"));
            }
            a.push(')');
            a
        }
        // mrow·mstyle·math·menclose·mpadded 등은 안의 내용만
        _ => all(),
    };
    if !s.is_empty() {
        if !out.is_empty() && !out.ends_with(' ') {
            out.push(' ');
        }
        out.push_str(&s);
    }
}

/// 괄호 글자 → lr() 안에 넣을 것
pub(super) fn delim(s: &str) -> String {
    match s {
        "" => String::new(),
        "(" => "\\(".into(),
        ")" => "\\)".into(),
        "[" => "\\[".into(),
        "]" => "\\]".into(),
        "{" => "\\{".into(),
        "}" => "\\}".into(),
        "|" => "|".into(),
        s => s.chars().map(symbol).collect::<Vec<_>>().join(" "),
    }
}

/// 기호 한 글자
pub(super) fn symbol(c: char) -> String {
    if c.is_ascii_alphanumeric() {
        return c.to_string();
    }
    if c.is_ascii() {
        return format!("\\{c}");
    }
    if c.is_alphabetic() && !is_greek(c) {
        return format!("\"{c}\"");
    }
    c.to_string()
}

fn is_greek(c: char) -> bool {
    ('\u{391}'..='\u{3C9}').contains(&c) || ('\u{1D400}'..='\u{1D7FF}').contains(&c)
}

/// 수식 안 글자를 Typst 토큰들로: 글자 하나는 그대로(기울임), 여러 글자는 따옴표로,
/// 특수문자는 이스케이프. 토큰 사이에 빈칸을 넣어 서로 붙어 이름으로 읽히지 않게 한다.
pub(super) fn text(t: &str, plain: bool) -> String {
    let mut toks: Vec<String> = Vec::new();
    let chars: Vec<char> = t.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        if c.is_whitespace() {
            i += 1;
            continue;
        }
        if c.is_alphabetic() {
            let st = i;
            while i < chars.len() && chars[i].is_alphabetic() {
                i += 1;
            }
            let word: String = chars[st..i].iter().collect();
            let letters = word.chars().all(|c| c.is_ascii_alphabetic() || is_greek(c));
            if letters && !plain {
                // 변수 글자들: 하나씩 띄워 쓴다 (붙이면 Typst가 'ac'를 이름 하나로 읽는다)
                toks.extend(word.chars().map(String::from));
            } else {
                // 함수 이름(sin)·한글 등은 똑바른 글자로
                toks.push(format!("upright({})", quote(&word)));
            }
            continue;
        }
        if c.is_ascii_digit() {
            let st = i;
            while i < chars.len() && (chars[i].is_ascii_digit() || (chars[i] == '.' && chars.get(i + 1).is_some_and(|d| d.is_ascii_digit()))) {
                i += 1;
            }
            toks.push(chars[st..i].iter().collect());
            continue;
        }
        i += 1;
        toks.push(match c {
            '+' | '-' | '=' | '!' | '|' | ':' | '.' => c.to_string(),
            '−' => "-".into(),
            c => symbol(c),
        });
    }
    toks.join(" ")
}

pub(super) fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

#[cfg(test)]
mod tests {
    use super::super::{Block, Document, Inline, Para};

    fn compile(xml: &str) -> String {
        let full = format!(r#"<m:oMath xmlns:m="m">{xml}</m:oMath>"#);
        let dom = roxmltree::Document::parse(&full).unwrap();
        let (src, text) = super::omml(dom.root_element());
        let mut d = Document::default();
        d.blocks.push(Block::Para(Para {
            inlines: vec![Inline::Math { src: src.clone(), text, display: true }],
            ..Default::default()
        }));
        // 글자 대체 없이 조판돼야 한다
        super::super::world::compile_pdf(d.to_typst(false), &d.files).unwrap_or_else(|e| panic!("{src}: {e}"));
        src
    }

    #[test]
    fn structures() {
        let r = |t: &str| format!("<m:r><m:t>{t}</m:t></m:r>");
        compile(&format!("<m:f><m:num>{}</m:num><m:den>{}</m:den></m:f>", r("a+b"), r("2c")));
        compile(&format!("<m:sSup><m:e>{}</m:e><m:sup>{}</m:sup></m:sSup>", r("x"), r("2")));
        compile(&format!("<m:rad><m:radPr><m:degHide m:val=\"1\"/></m:radPr><m:deg/><m:e>{}</m:e></m:rad>", r("b^2-4ac")));
        compile(&format!(
            "<m:nary><m:naryPr><m:chr m:val=\"∑\"/></m:naryPr><m:sub>{}</m:sub><m:sup>{}</m:sup><m:e>{}</m:e></m:nary>",
            r("i=1"),
            r("n"),
            r("x_i, (y)")
        ));
        compile(&format!("<m:d><m:e>{}</m:e><m:e>{}</m:e></m:d>", r("a,b"), r("[c]")));
        compile(&format!("<m:func><m:fName><m:r><m:rPr><m:sty m:val=\"p\"/></m:rPr><m:t>sin</m:t></m:r></m:fName><m:e>{}</m:e></m:func>", r("θ")));
        compile(&format!("<m:m><m:mr><m:e>{}</m:e><m:e>{}</m:e></m:mr><m:mr><m:e>{}</m:e><m:e/></m:mr></m:m>", r("1"), r("0"), r("가")));
        compile(&format!("<m:acc><m:e>{}</m:e></m:acc><m:bar><m:e>{}</m:e></m:bar>", r("v"), r("AB")));
        compile(&r("E=mc² #$@\"'~*/^_&amp;;&lt;&gt;{}`"));
    }

    #[test]
    fn mathml() {
        let xml = r#"<math xmlns="http://www.w3.org/1998/Math/MathML" display="block"><semantics><mrow>
<mi>x</mi><mo>=</mo><mfrac><mrow><mo>-</mo><mi>b</mi><mo>±</mo><msqrt><msup><mi>b</mi><mn>2</mn></msup><mo>-</mo><mn>4</mn><mi>a</mi><mi>c</mi></msqrt></mrow><mrow><mn>2</mn><mi>a</mi></mrow></mfrac>
<munderover><mo>∑</mo><mrow><mi>i</mi><mo>=</mo><mn>1</mn></mrow><mi>n</mi></munderover><msub><mi>x</mi><mi>i</mi></msub>
<mover><mi>v</mi><mo>→</mo></mover><mfenced><mi>a</mi><mi>b</mi></mfenced><mroot><mi>y</mi><mn>3</mn></mroot>
<mtable><mtr><mtd><mn>1</mn></mtd><mtd><mn>0</mn></mtd></mtr><mtr><mtd><mn>0</mn></mtd><mtd><mn>1</mn></mtd></mtr></mtable>
<mi>sin</mi><mtext>만약</mtext></mrow><annotation encoding="StarMath 5.0">x = {-b +- sqrt{b^2-4ac}} over {2a}</annotation></semantics></math>"#;
        let dom = roxmltree::Document::parse(xml).unwrap();
        let (src, text) = super::mathml(dom.root_element());
        assert!(src.contains("frac(") && src.contains("sqrt(") && src.contains("arrow(") && !src.contains("StarMath"), "{src}");
        assert!(text.starts_with("x=-b±"), "{text}");
        let mut d = Document::default();
        d.blocks.push(Block::Para(Para { inlines: vec![Inline::Math { src: src.clone(), text, display: true }], ..Default::default() }));
        super::super::world::compile_pdf(d.to_typst(false), &d.files).unwrap_or_else(|e| panic!("{src}: {e}"));
    }
}
