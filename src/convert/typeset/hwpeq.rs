//! 한글 수식(한글 수식 편집기의 '수식 스크립트') → Typst 수식 코드.
//!
//! 한글 수식은 글로 적는다:  {a+b} over {2c},  sqrt {x},  root {3} of {x},
//! x^2,  a_{ij},  sum from {i=1} to n,  int _0 ^1,  matrix{a & b # c & d},
//! left ( ... right ),  bar x,  rm km,  alpha / ALPHA(대문자 Α),  times, le, inf …
//! 중괄호 { }는 묶음(보이지 않음), ~ 와 ` 는 빈칸, # 은 줄 바꿈, & 는 칸 맞춤이다.
//! 명령어는 대소문자를 가리지 않지만 그리스 문자와 화살표는 대문자가 다른 글자다.

use super::Inline;
use super::math::{delim, quote, symbol, text};

pub fn inline(script: &str) -> Inline {
    Inline::Math { src: to_typst(script), text: plain(script), display: false }
}

/// 조판에 실패했을 때 대신 보여 줄 글자
fn plain(script: &str) -> String {
    script.replace(['{', '}'], "").split_whitespace().collect::<Vec<_>>().join(" ")
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Word(String),
    Num(String),
    /// 한글 등 영문이 아닌 글자
    Text(String),
    Quote(String),
    Sym(String),
    Open,
    Close,
    Sup,
    Sub,
    Row,
    Col,
    Space(&'static str),
}

fn tokenize(s: &str) -> Vec<Tok> {
    let c: Vec<char> = s.chars().collect();
    let mut v = Vec::new();
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        let st = i;
        if ch.is_ascii_alphabetic() {
            while i < c.len() && c[i].is_ascii_alphabetic() {
                i += 1;
            }
            v.push(Tok::Word(c[st..i].iter().collect()));
            continue;
        }
        if ch.is_ascii_digit() {
            while i < c.len() && (c[i].is_ascii_digit() || (c[i] == '.' && c.get(i + 1).is_some_and(|d| d.is_ascii_digit()))) {
                i += 1;
            }
            v.push(Tok::Num(c[st..i].iter().collect()));
            continue;
        }
        if ch.is_alphabetic() {
            while i < c.len() && c[i].is_alphabetic() && !c[i].is_ascii() {
                i += 1;
            }
            v.push(Tok::Text(c[st..i].iter().collect()));
            continue;
        }
        i += 1;
        let two: String = c[st..(st + 2).min(c.len())].iter().collect();
        let three: String = c[st..(st + 3).min(c.len())].iter().collect();
        let t = match ch {
            _ if ch.is_whitespace() => continue,
            '{' => Tok::Open,
            '}' => Tok::Close,
            '^' => Tok::Sup,
            '_' => Tok::Sub,
            '#' => Tok::Row,
            '&' => Tok::Col,
            '~' => Tok::Space("med"),
            '`' => Tok::Space("thin"),
            '"' => {
                let end = c[i..].iter().position(|x| *x == '"').map_or(c.len(), |p| i + p);
                let q: String = c[i..end].iter().collect();
                i = (end + 1).min(c.len());
                Tok::Quote(q)
            }
            _ if three == "<->" => {
                i += 2;
                Tok::Sym("arrow.l.r".into())
            }
            _ if ["->", "<-", "=>", "<=", ">=", "!=", "+-", "-+", "<<", ">>", "=="].contains(&two.as_str()) => {
                i += 1;
                Tok::Sym(
                    match two.as_str() {
                        "->" => "arrow.r",
                        "<-" => "arrow.l",
                        "=>" => "arrow.r.double",
                        "<=" => "lt.eq",
                        ">=" => "gt.eq",
                        "!=" => "eq.not",
                        "+-" => "plus.minus",
                        "-+" => "minus.plus",
                        "<<" => "lt.double",
                        ">>" => "gt.double",
                        _ => "equiv",
                    }
                    .into(),
                )
            }
            '+' | '-' | '=' | '<' | '>' | '!' | '|' | ':' | '.' | '\'' => Tok::Sym(ch.to_string()),
            '−' => Tok::Sym("-".into()),
            _ => Tok::Sym(symbol(ch)),
        };
        v.push(t);
    }
    v
}

pub fn to_typst(script: &str) -> String {
    let mut p = P { t: tokenize(script), i: 0 };
    let mut out = p.seq(&[], false);
    // 짝이 안 맞는 '}' 등으로 멈췄으면 나머지도 이어서
    while p.i < p.t.len() {
        p.i += 1;
        let rest = p.seq(&[], false);
        if !rest.is_empty() {
            out.push(' ');
            out.push_str(&rest);
        }
    }
    if out.trim().is_empty() { "\"\"".into() } else { out }
}

struct P {
    t: Vec<Tok>,
    i: usize,
}

fn lower(w: &str) -> String {
    w.to_ascii_lowercase()
}

const BIG_LIMITS: &[(&str, &str)] = &[
    ("sum", "sum"),
    ("prod", "product"),
    ("coprod", "product.co"),
    ("union", "union.big"),
    ("bigcup", "union.big"),
    ("inter", "inter.big"),
    ("bigcap", "inter.big"),
    ("lim", "lim"),
    ("max", "max"),
    ("min", "min"),
];
const BIG_SIDE: &[(&str, &str)] = &[
    ("int", "integral"),
    ("dint", "integral.double"),
    ("tint", "integral.triple"),
    ("oint", "integral.cont"),
    ("odint", "integral.surf"),
    ("otint", "integral.vol"),
];
const FUNCS: &[&str] = &[
    "sin", "cos", "tan", "cot", "sec", "csc", "arcsin", "arccos", "arctan", "sinh", "cosh", "tanh", "coth", "log", "ln", "lg", "exp",
    "det", "gcd", "mod", "arg", "dim", "ker", "sup", "inf",
];
const GREEK: &[&str] = &[
    "alpha", "beta", "gamma", "delta", "epsilon", "zeta", "eta", "theta", "iota", "kappa", "lambda", "mu", "nu", "xi", "omicron", "pi",
    "rho", "sigma", "tau", "upsilon", "phi", "chi", "psi", "omega",
];

/// 대소문자를 가리는 기호 (화살표: 소문자는 가는 선, 대문자는 두 줄)
fn case_symbol(w: &str) -> Option<&'static str> {
    Some(match w {
        "larrow" => "arrow.l",
        "rarrow" => "arrow.r",
        "lrarrow" => "arrow.l.r",
        "uparrow" => "arrow.t",
        "downarrow" => "arrow.b",
        "LARROW" => "arrow.l.double",
        "RARROW" => "arrow.r.double",
        "LRARROW" => "arrow.l.r.double",
        "UPARROW" => "arrow.t.double",
        "DOWNARROW" => "arrow.b.double",
        _ => return None,
    })
}

fn word_symbol(w: &str) -> Option<&'static str> {
    Some(match w {
        "times" => "times",
        "div" => "div",
        "pm" | "plusminus" => "plus.minus",
        "mp" | "minusplus" => "minus.plus",
        "cdot" => "dot.op",
        "le" | "leq" => "lt.eq",
        "ge" | "geq" => "gt.eq",
        "ne" | "neq" => "eq.not",
        "approx" => "approx",
        "equiv" => "equiv",
        "sim" => "tilde.op",
        "simeq" => "tilde.eq",
        "cong" => "tilde.equiv",
        "prop" | "propto" => "prop",
        "infinity" | "infty" => "infinity",
        "partial" => "diff",
        "nabla" => "nabla",
        "therefore" => "therefore",
        "because" => "because",
        "in" | "member" => "in",
        "notin" => "in.not",
        "ni" | "owns" => "in.rev",
        "subset" => "subset",
        "supset" => "supset",
        "subseteq" => "subset.eq",
        "supseteq" => "supset.eq",
        "cap" => "inter",
        "cup" => "union",
        "forall" => "forall",
        "exist" | "exists" => "exists",
        "emptyset" => "emptyset",
        "angle" => "angle",
        "perp" => "perp",
        "deg" | "degree" => "degree",
        "prime" => "prime",
        "cdots" => "dots.c",
        "ldots" => "dots.h",
        "vdots" => "dots.v",
        "ddots" => "dots.down",
        "star" => "star",
        "bullet" => "bullet",
        "circ" => "compose",
        "oplus" => "plus.circle",
        "ominus" => "minus.circle",
        "otimes" => "times.circle",
        "odot" => "dot.circle",
        "ll" => "lt.double",
        "gg" => "gt.double",
        "aleph" => "aleph",
        "hbar" => "planck.reduce",
        "ell" => "ell",
        "triangle" => "triangle.stroked.t",
        "lbrace" => "\\{",
        "rbrace" => "\\}",
        "langle" => "angle.l",
        "rangle" => "angle.r",
        "vert" => "|",
        "dline" => "bar.v.double",
        "neg" | "not" => "not",
        "wedge" | "and" => "and",
        "vee" | "or" => "or",
        _ => return None,
    })
}

fn accent(w: &str) -> Option<&'static str> {
    Some(match w {
        "bar" | "overline" => "overline",
        "under" | "underline" => "underline",
        "hat" | "widehat" => "hat",
        "vec" | "arrow" => "arrow",
        "dot" => "dot",
        "ddot" => "dot.double",
        "tilde" | "widetilde" => "tilde",
        "check" => "caron",
        "acute" => "acute",
        "grave" => "grave",
        "dyad" => "arrow.l.r",
        _ => return None,
    })
}

impl P {
    fn peek(&self) -> Option<&Tok> {
        self.t.get(self.i)
    }

    fn peek_word(&self) -> Option<String> {
        match self.peek() {
            Some(Tok::Word(w)) => Some(w.clone()),
            _ => None,
        }
    }

    /// 묶음 끝('}'), 멈춤 낱말, (표 안이면) # · & 까지 이어지는 것들
    fn seq(&mut self, stops: &[&str], grid: bool) -> String {
        let mut items: Vec<String> = Vec::new();
        while let Some(t) = self.peek() {
            match t {
                Tok::Close => break,
                Tok::Row | Tok::Col if grid => break,
                Tok::Word(w) if stops.contains(&lower(w).as_str()) => break,
                Tok::Word(w) if matches!(lower(w).as_str(), "over" | "atop" | "choose") => {
                    let kind = lower(w);
                    self.i += 1;
                    let num = items.pop().unwrap_or_else(|| "\"\"".into());
                    let den = self.item(stops).unwrap_or_else(|| "\"\"".into());
                    items.push(match kind.as_str() {
                        "over" => format!("frac({num}, {den})"),
                        "choose" => format!("binom({num}, {den})"),
                        _ => format!("mat(delim: #none, {num}; {den})"),
                    });
                }
                Tok::Row => {
                    self.i += 1;
                    items.push("\\ ".into());
                }
                Tok::Col => {
                    self.i += 1;
                    items.push("&".into());
                }
                _ => {
                    if let Some(x) = self.item(stops) {
                        items.push(x);
                    }
                }
            }
        }
        items.join(" ")
    }

    /// 덩어리 하나와 그 위·아래 첨자
    fn item(&mut self, stops: &[&str]) -> Option<String> {
        let start = self.i;
        let (base, big) = match self.peek() {
            Some(Tok::Sup | Tok::Sub) => ("\"\"".to_string(), Big::No),
            _ => self.atom(stops)?,
        };
        let (mut sub, mut sup) = (None, None);
        loop {
            let w = self.peek_word().map(|w| lower(&w));
            match (self.peek(), w.as_deref()) {
                (Some(Tok::Sup), _) | (_, Some("sup")) => {
                    self.i += 1;
                    sup = Some(self.arg(stops));
                }
                (Some(Tok::Sub), _) | (_, Some("sub")) => {
                    self.i += 1;
                    sub = Some(self.arg(stops));
                }
                (_, Some("from")) if big != Big::No => {
                    self.i += 1;
                    sub = Some(self.arg(&["to"]));
                }
                (_, Some("to")) if big != Big::No => {
                    self.i += 1;
                    sup = Some(self.arg(stops));
                }
                _ => break,
            }
        }
        if self.i == start {
            // 아무것도 못 읽었으면 한 토큰 건너뛴다 (무한 반복 방지)
            self.i += 1;
        }
        if sub.is_none() && sup.is_none() {
            return Some(base);
        }
        let base = if big == Big::Limits { format!("limits({base})") } else { base };
        let mut s = format!("attach({base}");
        if let Some(b) = sub {
            s.push_str(&format!(", b: {b}"));
        }
        if let Some(t) = sup {
            s.push_str(&format!(", t: {t}"));
        }
        s.push(')');
        Some(s)
    }

    /// 함수의 인자 하나: 묶음이면 그 안 전체, 아니면 덩어리 하나
    fn arg(&mut self, stops: &[&str]) -> String {
        let s = match self.peek() {
            Some(Tok::Sup | Tok::Sub) | None => String::new(),
            _ => self.atom(stops).map(|a| a.0).unwrap_or_default(),
        };
        if s.trim().is_empty() { "\"\"".into() } else { s }
    }

    fn group(&mut self, grid: bool) -> String {
        // '{'는 이미 읽음
        let s = self.seq(&[], grid);
        if self.peek() == Some(&Tok::Close) {
            self.i += 1;
        }
        s
    }

    /// 중괄호 안의 행렬: 줄(#)과 칸(&)으로 나눈다
    fn grid(&mut self) -> Vec<Vec<String>> {
        let mut rows = vec![vec![]];
        if self.peek() != Some(&Tok::Open) {
            return rows;
        }
        self.i += 1;
        loop {
            let cell = self.seq(&[], true);
            rows.last_mut().unwrap().push(if cell.trim().is_empty() { "\"\"".into() } else { cell });
            match self.peek() {
                Some(Tok::Col) => self.i += 1,
                Some(Tok::Row) => {
                    self.i += 1;
                    rows.push(vec![]);
                }
                Some(Tok::Close) => {
                    self.i += 1;
                    break;
                }
                _ => break,
            }
        }
        rows
    }

    fn atom(&mut self, stops: &[&str]) -> Option<(String, Big)> {
        let t = self.peek()?.clone();
        self.i += 1;
        let plain = |s: String| Some((s, Big::No));
        match t {
            Tok::Open => {
                let s = self.group(false);
                plain(if s.trim().is_empty() { "\"\"".into() } else { s })
            }
            Tok::Close | Tok::Row | Tok::Col => {
                self.i -= 1;
                None
            }
            Tok::Num(n) => plain(n),
            Tok::Text(s) => plain(quote(&s)),
            Tok::Quote(s) => plain(quote(&s)),
            Tok::Sym(s) => plain(match s.as_str() {
                "|" => "|".into(),
                "'" => "'".into(),
                _ => s,
            }),
            Tok::Space(s) => plain(s.into()),
            Tok::Sup | Tok::Sub => plain("\"\"".into()),
            Tok::Word(w) => self.word(&w, stops),
        }
    }

    fn word(&mut self, w: &str, stops: &[&str]) -> Option<(String, Big)> {
        let l = lower(w);
        let plain = |s: String| Some((s, Big::No));
        if let Some(s) = case_symbol(w) {
            return plain(s.into());
        }
        if GREEK.contains(&l.as_str()) {
            // 모두 대문자면 대문자 그리스 문자
            let up = w.len() > 1 && w.chars().all(|c| c.is_ascii_uppercase());
            return plain(if up { format!("{}{}", &l[..1].to_uppercase(), &l[1..]) } else { l });
        }
        if let Some(rest) = l.strip_prefix("var").filter(|r| ["theta", "phi", "epsilon", "sigma", "pi", "rho", "kappa"].contains(r)) {
            return plain(format!("{rest}.alt"));
        }
        if let Some((_, op)) = BIG_LIMITS.iter().find(|(k, _)| *k == l) {
            return Some((op.to_string(), Big::Limits));
        }
        if let Some((_, op)) = BIG_SIDE.iter().find(|(k, _)| *k == l) {
            return Some((op.to_string(), Big::Side));
        }
        if let Some(acc) = accent(&l) {
            let a = self.arg(stops);
            return plain(format!("{acc}({a})"));
        }
        match l.as_str() {
            "sqrt" => {
                let a = self.arg(stops);
                return plain(format!("sqrt({a})"));
            }
            "root" => {
                let n = self.arg(&["of"]);
                if self.peek_word().is_some_and(|w| lower(&w) == "of") {
                    self.i += 1;
                }
                let x = self.arg(stops);
                return plain(format!("root({n}, {x})"));
            }
            "rm" | "it" | "bold" | "bf" => {
                // 묶음 끝까지 그 글꼴로
                let rest = self.seq(stops, false);
                if rest.trim().is_empty() {
                    return plain(String::new());
                }
                let f = match l.as_str() {
                    "rm" => "upright",
                    "it" => "italic",
                    _ => "bold",
                };
                return plain(format!("{f}({rest})"));
            }
            "matrix" | "pmatrix" | "bmatrix" | "dmatrix" | "pile" | "lpile" | "rpile" => {
                let rows = self.grid();
                let delim = match l.as_str() {
                    "pmatrix" => "\"(\"",
                    "bmatrix" => "\"[\"",
                    "dmatrix" => "\"|\"",
                    _ => "#none",
                };
                let align = match l.as_str() {
                    "lpile" => ", align: left",
                    "rpile" => ", align: right",
                    _ => "",
                };
                let body: Vec<String> = rows.iter().map(|r| r.join(", ")).collect();
                return plain(format!("mat(delim: {delim}{align}, {})", body.join("; ")));
            }
            "cases" => {
                let rows = self.grid();
                let body: Vec<String> = rows.iter().map(|r| r.join(" & ")).collect();
                return plain(format!("cases({})", body.join(", ")));
            }
            "eqalign" => {
                let rows = self.grid();
                let body: Vec<String> = rows.iter().map(|r| r.join(" & ")).collect();
                return plain(body.join(" \\ "));
            }
            "left" => {
                let open = self.delim_tok();
                let inner = self.seq(&["right"], false);
                if self.peek_word().is_some_and(|w| lower(&w) == "right") {
                    self.i += 1;
                }
                let close = self.delim_tok();
                let inner = if inner.trim().is_empty() { "\"\"".to_string() } else { inner };
                return plain(format!("lr({} {inner} {})", open, close));
            }
            "right" => return plain(String::new()),
            "color" => {
                // color {빨강} {내용}: 색은 버리고 내용만
                let _ = self.arg(stops);
                return plain(self.arg(stops));
            }
            "box" | "scale" | "lsub" | "lsup" => return plain(self.arg(stops)),
            _ => {}
        }
        if FUNCS.contains(&l.as_str()) {
            return plain(l);
        }
        if let Some(s) = word_symbol(&l) {
            return plain(s.into());
        }
        // 모르는 낱말: 글자마다 변수 (abc → a b c)
        plain(text(w, false))
    }

    /// left/right 뒤의 괄호 하나
    fn delim_tok(&mut self) -> String {
        let t = self.peek().cloned();
        let s = match t {
            Some(Tok::Sym(s)) => {
                self.i += 1;
                match s.as_str() {
                    "\\(" => "(".to_string(),
                    "\\)" => ")".into(),
                    "\\[" => "[".into(),
                    "\\]" => "]".into(),
                    "." => String::new(),
                    "|" => "|".into(),
                    "<" => "⟨".into(),
                    ">" => "⟩".into(),
                    _ => return s,
                }
            }
            Some(Tok::Open) => {
                // 'left {'는 중괄호 글자
                self.i += 1;
                "{".into()
            }
            Some(Tok::Close) => {
                self.i += 1;
                "}".into()
            }
            Some(Tok::Word(w)) => {
                self.i += 1;
                match lower(&w).as_str() {
                    "lbrace" => "{".into(),
                    "rbrace" => "}".into(),
                    "langle" => "⟨".into(),
                    "rangle" => "⟩".into(),
                    "vert" => "|".into(),
                    "dline" => "‖".into(),
                    "lfloor" => "⌊".into(),
                    "rfloor" => "⌋".into(),
                    "lceil" => "⌈".into(),
                    "rceil" => "⌉".into(),
                    _ => String::new(),
                }
            }
            _ => String::new(),
        };
        delim(&s)
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Big {
    No,
    /// 첨자를 위·아래로 (합·곱·극한)
    Limits,
    /// 첨자를 옆으로 (적분)
    Side,
}

#[cfg(test)]
mod tests {
    use super::super::{Block, Document, Para};

    fn compile(script: &str) -> String {
        let src = super::to_typst(script);
        let mut d = Document::default();
        d.blocks.push(Block::Para(Para { inlines: vec![super::inline(script)], ..Default::default() }));
        super::super::world::compile_pdf(d.to_typst(false), &d.files).unwrap_or_else(|e| panic!("{script} → {src}: {e}"));
        src
    }

    #[test]
    fn scripts() {
        assert_eq!(compile("{a+b} over {2c}"), "frac(a + b, 2 c)");
        assert!(compile("x = {-b +- sqrt {b^2 - 4ac}} over {2a}").contains("sqrt(attach(b, t: 2) - 4 a c)"));
        assert!(compile("sum from {i=1} to n i^2").starts_with("attach(limits(sum), b: i = 1, t: n)"));
        assert!(compile("int _0 ^1 f(x) dx").starts_with("attach(integral, b: 0, t: 1)"));
        assert_eq!(compile("root {3} of {x}"), "root(3, x)");
        compile("lim from {n -> inf} (1 + 1 over n)^n = e");
        compile("matrix{a & b # c & d}");
        compile("pmatrix{1 & 0 # 0 & 1} TIMES bar{x} LEFT ( a over b RIGHT )");
        compile("f(x) = cases{x & x >= 0 # -x & x < 0}");
        compile("rm km/h ~ 속도 ` \"글자\" alpha BETA vec{v} hat{y} sin theta");
        compile("a_{ij}^{k} sub 1 sup 2 , ; : ' {} } {");
        compile("left lbrace x | x in R right rbrace");
        compile("eqalign{a & = b # c & = d}");
    }
}
