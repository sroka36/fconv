//! 엑셀 '표시 형식'(number format) 흉내: 1234.5 + "#,##0.00" → "1,234.50"
//!
//! 형식 글은 `;`로 최대 네 칸: 양수;음수;0;글자. 칸 안에는
//! - 숫자 자리: `0`(빈 자리도 0), `#`(빈 자리는 없음), `?`(빈 자리는 빈칸), 소수점 `.`, 천 단위 `,`, 백분율 `%`, 지수 `E+`
//! - 날짜·시각: `yyyy` `mm` `dd` `h` `mm`(분) `ss` `AM/PM`, 경과 시간 `[h]`, 한국어 요일 `aaa`
//! - 글자 그대로: `"원"`, `\-`, `_)`(괄호 폭만큼 빈칸), `*`(채우기, 무시)
//! - 색: `[Red]` `[파랑]`, 통화·언어: `[$₩-412]`
//!
//! 날짜는 '1900년 1월 0일부터 지난 날 수'로 저장된다(1900년이 윤년이라고 잘못 센 엑셀의 버그까지 따른다).

/// 숫자 하나를 형식에 맞춰 글자로. 형식에 색이 있으면 색도 돌려준다
pub fn format_number(v: f64, code: &str, date1904: bool) -> (String, Option<[u8; 3]>) {
    if !v.is_finite() {
        return ("#NUM!".into(), None);
    }
    let secs = sections(code);
    // 조건 칸([>=100] 등)은 드물어서, 조건이 붙어 있으면 앞에서부터 조건을 따져 고른다
    let (sec, val, neg_sign) = pick(&secs, v);
    let (sec, color) = strip_color(sec);
    if sec.trim().eq_ignore_ascii_case("general") || sec.trim().is_empty() && secs.len() == 1 {
        let s = general(val);
        return (if neg_sign { format!("-{s}") } else { s }, color);
    }
    let toks = tokenize(sec);
    let s = if is_date(&toks) {
        format_date(v, &toks, date1904)
    } else {
        let body = format_digits(val, &toks);
        if neg_sign { format!("-{body}") } else { body }
    };
    (s, color)
}

/// 글자 칸: 넷째 칸(또는 @가 있는 칸)이 있으면 그 모양으로
pub fn format_text(s: &str, code: &str) -> String {
    let secs = sections(code);
    let sec = match secs.len() {
        4 => secs[3],
        _ => match secs.iter().find(|x| x.contains('@')) {
            Some(x) => x,
            None => return s.to_string(),
        },
    };
    let (sec, _) = strip_color(sec);
    let mut out = String::new();
    for t in tokenize(sec) {
        match t {
            Tok::Lit(l) => out.push_str(&l),
            Tok::At => out.push_str(s),
            _ => {}
        }
    }
    out
}

/// 형식이 날짜·시각인가
#[cfg(test)]
fn is_date_format(code: &str) -> bool {
    let secs = sections(code);
    secs.first().is_some_and(|s| is_date(&tokenize(strip_color(s).0)))
}

/// 엑셀 내장 형식 번호 → 형식 글 (한국어 엑셀 기준)
pub fn builtin(id: u32) -> Option<&'static str> {
    Some(match id {
        0 => "General",
        1 => "0",
        2 => "0.00",
        3 => "#,##0",
        4 => "#,##0.00",
        5 => "\"₩\"#,##0;\\-\"₩\"#,##0",
        6 => "\"₩\"#,##0;[Red]\\-\"₩\"#,##0",
        7 => "\"₩\"#,##0.00;\\-\"₩\"#,##0.00",
        8 => "\"₩\"#,##0.00;[Red]\\-\"₩\"#,##0.00",
        9 => "0%",
        10 => "0.00%",
        11 => "0.00E+00",
        12 => "# ?/?",
        13 => "# ??/??",
        14 => "yyyy-mm-dd",
        15 => "d-mmm-yy",
        16 => "d-mmm",
        17 => "mmm-yy",
        18 => "h:mm AM/PM",
        19 => "h:mm:ss AM/PM",
        20 => "h:mm",
        21 => "h:mm:ss",
        22 => "yyyy-mm-dd h:mm",
        27 | 36 | 50 | 57 => "yyyy\"년\" m\"월\"",
        28 | 51 | 58 => "m\"월\" d\"일\"",
        29 | 52 => "yyyy-mm-dd",
        30 | 53 => "mm-dd-yy",
        31 | 54 => "yyyy\"년\" m\"월\" d\"일\"",
        32 | 55 => "h\"시\" mm\"분\"",
        33 | 56 => "h\"시\" mm\"분\" ss\"초\"",
        34 => "yyyy-mm-dd",
        35 => "yyyy-mm-dd",
        37 => "#,##0 ;(#,##0)",
        38 => "#,##0 ;[Red](#,##0)",
        39 => "#,##0.00;(#,##0.00)",
        40 => "#,##0.00;[Red](#,##0.00)",
        41 => "_-* #,##0_-;-* #,##0_-;_-* \"-\"_-;_-@_-",
        42 => "_-\"₩\"* #,##0_-;-\"₩\"* #,##0_-;_-\"₩\"* \"-\"_-;_-@_-",
        43 => "_-* #,##0.00_-;-* #,##0.00_-;_-* \"-\"??_-;_-@_-",
        44 => "_-\"₩\"* #,##0.00_-;-\"₩\"* #,##0.00_-;_-\"₩\"* \"-\"??_-;_-@_-",
        45 => "mm:ss",
        46 => "[h]:mm:ss",
        47 => "mm:ss.0",
        48 => "##0.0E+0",
        49 => "@",
        _ => return None,
    })
}

/// `;`로 칸 나누기 (따옴표·대괄호 안의 `;`는 빼고)
fn sections(code: &str) -> Vec<&str> {
    let mut out = Vec::new();
    let (mut start, mut quote, mut bracket, mut esc) = (0, false, false, false);
    for (i, c) in code.char_indices() {
        if esc {
            esc = false;
            continue;
        }
        match c {
            '\\' if !quote => esc = true,
            '"' => quote = !quote,
            '[' if !quote => bracket = true,
            ']' if !quote => bracket = false,
            ';' if !quote && !bracket => {
                out.push(&code[start..i]);
                start = i + 1;
            }
            _ => {}
        }
    }
    out.push(&code[start..]);
    out
}

/// 값에 맞는 칸 고르기 → (칸, 쓸 값, 앞에 '-'를 붙일지)
fn pick<'a>(secs: &[&'a str], v: f64) -> (&'a str, f64, bool) {
    // [>100] 같은 조건이 있으면 조건으로
    let cond = |s: &str| -> Option<bool> {
        let i = s.find("[")?;
        let inner = &s[i + 1..i + s[i..].find(']')?];
        let (op, num) = ["<=", ">=", "<>", "<", ">", "="].iter().find_map(|op| inner.strip_prefix(op).map(|n| (*op, n)))?;
        let n: f64 = num.trim().parse().ok()?;
        Some(match op {
            "<=" => v <= n,
            ">=" => v >= n,
            "<>" => v != n,
            "<" => v < n,
            ">" => v > n,
            _ => v == n,
        })
    };
    if secs.iter().any(|s| cond(s).is_some()) {
        for s in secs {
            match cond(s) {
                Some(true) => return (s, v.abs(), v < 0.0 && !s.contains('-')),
                Some(false) => {}
                None => return (s, v.abs(), false),
            }
        }
        return (secs[0], v, false);
    }
    match secs.len() {
        1 => (secs[0], v.abs(), v < 0.0),
        2 => if v < 0.0 { (secs[1], -v, false) } else { (secs[0], v, false) },
        _ => {
            if v < 0.0 {
                (secs[1], -v, false)
            } else if v == 0.0 {
                (secs[2], v, false)
            } else {
                (secs[0], v, false)
            }
        }
    }
}

/// [Red] [색3] 같은 색 표시를 떼어 낸다
fn strip_color(sec: &str) -> (&str, Option<[u8; 3]>) {
    let t = sec.trim_start();
    if let Some(rest) = t.strip_prefix('[') {
        if let Some(end) = rest.find(']') {
            let name = rest[..end].to_ascii_lowercase();
            let c = match name.as_str() {
                "black" | "검정" => Some([0, 0, 0]),
                "red" | "빨강" => Some([255, 0, 0]),
                "green" | "녹색" => Some([0, 128, 0]),
                "blue" | "파랑" => Some([0, 0, 255]),
                "yellow" | "노랑" => Some([255, 255, 0]),
                "magenta" | "자홍" => Some([255, 0, 255]),
                "cyan" | "청록" => Some([0, 255, 255]),
                "white" | "흰색" => Some([255, 255, 255]),
                _ => None,
            };
            if c.is_some() {
                let (s, _) = strip_color(&rest[end + 1..]);
                return (s, c);
            }
        }
    }
    (sec, None)
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Lit(String),
    /// 숫자 자리 0 # ?
    Digit(char),
    Dot,
    Comma,
    Percent,
    /// E+ / E-
    Exp(bool),
    At,
    /// 날짜·시각 조각 (소문자로): "yyyy" "m" "mm" "d" "h" "s" "ampm" "[h]" …
    Date(String),
}

fn tokenize(sec: &str) -> Vec<Tok> {
    let ch: Vec<char> = sec.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    let lit = |out: &mut Vec<Tok>, s: &str| match out.last_mut() {
        Some(Tok::Lit(l)) => l.push_str(s),
        _ => out.push(Tok::Lit(s.to_string())),
    };
    while i < ch.len() {
        let c = ch[i];
        let lower = c.to_ascii_lowercase();
        match c {
            '"' => {
                let end = ch[i + 1..].iter().position(|&x| x == '"').map_or(ch.len(), |p| i + 1 + p);
                lit(&mut out, &ch[i + 1..end].iter().collect::<String>());
                i = end + 1;
            }
            '\\' => {
                if let Some(n) = ch.get(i + 1) {
                    lit(&mut out, &n.to_string());
                }
                i += 2;
            }
            '_' => {
                lit(&mut out, " ");
                i += 2;
            }
            '*' => i += 2,
            '[' => {
                let end = ch[i..].iter().position(|&x| x == ']').map_or(ch.len(), |p| i + p);
                let inner: String = ch[i + 1..end].iter().collect();
                let low = inner.to_ascii_lowercase();
                if low.chars().all(|c| matches!(c, 'h' | 'm' | 's')) && !low.is_empty() {
                    out.push(Tok::Date(format!("[{low}]")));
                } else if let Some(cur) = inner.strip_prefix('$') {
                    // [$₩-412] → ₩
                    let sym = cur.split('-').next().unwrap_or("");
                    lit(&mut out, sym);
                }
                i = end + 1;
            }
            '0' | '#' | '?' => {
                out.push(Tok::Digit(c));
                i += 1;
            }
            '.' => {
                // 초 뒤의 .0 은 1/10초
                if matches!(out.last(), Some(Tok::Date(d)) if d.starts_with('s')) || matches!(out.last(), Some(Tok::Date(d)) if d.starts_with("[s")) {
                    let n = ch[i + 1..].iter().take_while(|&&x| x == '0').count();
                    out.push(Tok::Date(format!(".{}", "0".repeat(n))));
                    i += 1 + n;
                } else {
                    out.push(Tok::Dot);
                    i += 1;
                }
            }
            ',' => {
                out.push(Tok::Comma);
                i += 1;
            }
            '%' => {
                out.push(Tok::Percent);
                i += 1;
            }
            'E' | 'e' if matches!(ch.get(i + 1), Some('+' | '-')) => {
                out.push(Tok::Exp(ch[i + 1] == '+'));
                i += 2;
            }
            '@' => {
                out.push(Tok::At);
                i += 1;
            }
            _ if "ymdhsabg".contains(lower) => {
                let rest: String = ch[i..].iter().collect::<String>().to_ascii_lowercase();
                if rest.starts_with("am/pm") {
                    out.push(Tok::Date("ampm".into()));
                    i += 5;
                } else if rest.starts_with("a/p") {
                    out.push(Tok::Date("ap".into()));
                    i += 3;
                } else if lower == 'a' || lower == 'b' || lower == 'g' {
                    let n = ch[i..].iter().take_while(|x| x.to_ascii_lowercase() == lower).count();
                    if lower == 'a' && n >= 3 {
                        out.push(Tok::Date("a".repeat(n)));
                    } else {
                        lit(&mut out, &ch[i..i + n].iter().collect::<String>());
                    }
                    i += n;
                } else {
                    let n = ch[i..].iter().take_while(|x| x.to_ascii_lowercase() == lower).count();
                    out.push(Tok::Date(lower.to_string().repeat(n)));
                    i += n;
                }
            }
            _ => {
                lit(&mut out, &c.to_string());
                i += 1;
            }
        }
    }
    // m이 분인지 달인지: 앞에 h가 있거나 뒤에 s가 오면 분
    let n = out.len();
    for k in 0..n {
        if let Tok::Date(d) = &out[k]
            && (d == "m" || d == "mm")
        {
            let prev_h = out[..k].iter().rev().find_map(|t| if let Tok::Date(x) = t { Some(x.starts_with('h') || x.starts_with("[h")) } else { None }) == Some(true);
            let next_s = out[k + 1..].iter().find_map(|t| if let Tok::Date(x) = t { Some(x.starts_with('s') || x.starts_with("[s")) } else { None }) == Some(true);
            if prev_h || next_s {
                out[k] = Tok::Date(if d == "m" { "n".into() } else { "nn".into() });
            }
        }
    }
    out
}

fn is_date(toks: &[Tok]) -> bool {
    toks.iter().any(|t| matches!(t, Tok::Date(_)))
}

/// 엑셀 '일반' 형식: 정수는 그대로, 소수는 유효숫자 11자리까지, 아주 크거나 작으면 지수
pub fn general(v: f64) -> String {
    if v == 0.0 {
        return "0".into();
    }
    let a = v.abs();
    if (1e-9..1e11).contains(&a) {
        // 전체 자릿수가 11을 넘지 않게
        let int_digits = if a >= 1.0 { a.log10().floor() as i32 + 1 } else { 1 };
        let decimals = (10 - int_digits).max(0) as usize;
        let s = format!("{:.decimals$}", round_half_up(v, decimals));
        let s = if s.contains('.') { s.trim_end_matches('0').trim_end_matches('.').to_string() } else { s };
        if s != "0" && s != "-0" {
            return s;
        }
    }
    let s = format!("{v:.5E}");
    // 1.23457E11 → 1.23457E+11, 1.00000E-12 → 1E-12
    let (m, e) = s.split_once('E').unwrap_or((&s, "0"));
    let m = if m.contains('.') { m.trim_end_matches('0').trim_end_matches('.') } else { m };
    let e: i32 = e.parse().unwrap_or(0);
    format!("{m}E{}{:02}", if e < 0 { '-' } else { '+' }, e.abs())
}

/// 엑셀처럼 0.5는 0에서 먼 쪽으로 올린다 (Rust의 format!은 짝수 쪽으로 반올림)
fn round_half_up(v: f64, decimals: usize) -> f64 {
    let p = 10f64.powi(decimals.min(15) as i32);
    let r = (v * p).round() / p;
    if r.is_finite() { r } else { v }
}

/// 숫자 자리 형식
fn format_digits(mut v: f64, toks: &[Tok]) -> String {
    let first = toks.iter().position(|t| matches!(t, Tok::Digit(_) | Tok::Dot));
    let Some(first) = first else {
        // 숫자 자리가 없는 형식("-" 등): 글자만
        let mut s: String = toks.iter().filter_map(|t| if let Tok::Lit(l) = t { Some(l.as_str()) } else { None }).collect();
        if toks.contains(&Tok::Percent) {
            s.push('%');
        }
        return s;
    };
    let last = toks.iter().rposition(|t| matches!(t, Tok::Digit(_) | Tok::Dot | Tok::Comma | Tok::Exp(_))).unwrap_or(first);
    let body = &toks[first..=last];
    let percents = toks.iter().filter(|t| **t == Tok::Percent).count();
    v *= 100f64.powi(percents as i32);
    let dot = body.iter().position(|t| *t == Tok::Dot);
    let exp = body.iter().position(|t| matches!(t, Tok::Exp(_)));
    let int_part = &body[..dot.or(exp).unwrap_or(body.len())];
    let frac_part: &[Tok] = match dot {
        Some(d) => &body[d + 1..exp.unwrap_or(body.len())],
        None => &[],
    };
    // 숫자 자리 뒤에 붙은 , 는 1000으로 나누기
    let mut trailing_commas = 0;
    for t in int_part.iter().rev() {
        match t {
            Tok::Comma => trailing_commas += 1,
            _ => break,
        }
    }
    if dot.is_none() && exp.is_none() {
        v /= 1000f64.powi(trailing_commas);
    }
    let group = int_part[..int_part.len() - if dot.is_none() { trailing_commas as usize } else { 0 }].contains(&Tok::Comma);
    let min_int = int_part.iter().filter(|t| **t == Tok::Digit('0')).count();
    let qmarks_int = int_part.iter().filter(|t| **t == Tok::Digit('?')).count();
    let max_frac = frac_part.iter().filter(|t| matches!(t, Tok::Digit(_))).count();
    let min_frac = frac_part.iter().filter(|t| matches!(t, Tok::Digit('0'))).count();

    let mut number = if let Some(e) = exp {
        // 지수 형식: 가수 정수 자리 수만큼 맞춘다
        let plus = matches!(body[e], Tok::Exp(true));
        let exp_digits = body[e + 1..].iter().filter(|t| matches!(t, Tok::Digit(_))).count().max(1);
        let int_digits = min_int.max(1) as i32;
        let (mut mant, mut ex) = if v == 0.0 { (0.0, 0) } else {
            let ex = v.abs().log10().floor() as i32 - (int_digits - 1);
            (v / 10f64.powi(ex), ex)
        };
        let rounded = round_half_up(mant, max_frac);
        if rounded.abs() >= 10f64.powi(int_digits) {
            mant = rounded / 10.0;
            ex += 1;
        }
        let m = format!("{:.max_frac$}", round_half_up(mant, max_frac));
        let sign = if ex < 0 { "-" } else if plus { "+" } else { "" };
        format!("{m}E{sign}{:0exp_digits$}", ex.abs())
    } else {
        let s = format!("{:.max_frac$}", round_half_up(v, max_frac));
        let (ip, fp) = s.split_once('.').unwrap_or((&s, ""));
        let mut ip = ip.trim_start_matches('0').to_string();
        while ip.len() < min_int {
            ip.insert(0, '0');
        }
        if group && ip.len() > 3 {
            let b = ip.as_bytes();
            let mut g = String::new();
            for (k, ch) in b.iter().enumerate() {
                if k > 0 && (b.len() - k) % 3 == 0 {
                    g.push(',');
                }
                g.push(*ch as char);
            }
            ip = g;
        }
        let mut fp = fp.to_string();
        while fp.len() > min_frac && fp.ends_with('0') {
            fp.pop();
        }
        if ip.is_empty() && qmarks_int > 0 {
            ip = " ".repeat(qmarks_int);
        }
        if dot.is_some() {
            format!("{ip}.{fp}")
        } else {
            ip
        }
    };
    if number.is_empty() {
        number = String::new();
    }
    // 숫자 자리 사이의 글자("000-0000" 같은 것)는 숫자 뒤가 아니라 그 자리에 둬야 하지만 드물어서 뒤로 모은다
    let mut out = String::new();
    for t in &toks[..first] {
        if let Tok::Lit(l) = t {
            out.push_str(l);
        }
    }
    out.push_str(&number);
    for t in &body[..] {
        if let Tok::Lit(l) = t {
            out.push_str(l);
        }
    }
    for t in &toks[last + 1..] {
        match t {
            Tok::Lit(l) => out.push_str(l),
            Tok::Percent => out.push('%'),
            _ => {}
        }
    }
    if toks[..first].contains(&Tok::Percent) {
        out.insert(0, '%');
    }
    out
}

/// 날짜 일련번호 → (년, 월, 일, 요일 0=일요일)
fn civil(serial: i64, date1904: bool) -> (i64, u32, u32, u32) {
    let days = if date1904 {
        serial + 1461
    } else if serial < 60 {
        serial
    } else if serial == 60 {
        // 엑셀이 있다고 믿는 1900-02-29
        return (1900, 2, 29, 4);
    } else {
        serial - 1
    };
    // 1899-12-31이 0
    let unix = days - 25568; // 1970-01-01까지의 날 수
    let z = unix + 719468; // Hinnant 공식
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    let y = yoe + era * 400 + if m <= 2 { 1 } else { 0 };
    let wd = (unix + 4).rem_euclid(7) as u32; // 1970-01-01은 목요일(4)
    (y, m, d, wd)
}

fn format_date(v: f64, toks: &[Tok], date1904: bool) -> String {
    const MON: [&str; 12] = ["January", "February", "March", "April", "May", "June", "July", "August", "September", "October", "November", "December"];
    const DAY: [&str; 7] = ["Sunday", "Monday", "Tuesday", "Wednesday", "Thursday", "Friday", "Saturday"];
    const KDAY: [&str; 7] = ["일", "월", "화", "수", "목", "금", "토"];
    let has_ampm = toks.iter().any(|t| matches!(t, Tok::Date(d) if d == "ampm" || d == "ap"));
    let frac_digits = toks.iter().find_map(|t| if let Tok::Date(d) = t { d.strip_prefix('.').map(|z| z.len()) } else { None }).unwrap_or(0);
    // 반올림: 표시할 가장 작은 단위에 맞춰
    let unit = 86400.0 * 10f64.powi(frac_digits as i32);
    let total = (v * unit).round() / unit;
    let day = total.floor() as i64;
    let secs_f = (total - day as f64) * 86400.0;
    let secs = secs_f.floor() as i64;
    let sub = secs_f - secs as f64;
    let (y, mo, d, wd) = civil(day, date1904);
    let (h, mi, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    let total_secs = (v * 86400.0).round() as i64;
    let mut out = String::new();
    for t in toks {
        match t {
            Tok::Lit(l) => out.push_str(l),
            Tok::Digit(c) => out.push(*c),
            Tok::Dot => out.push('.'),
            Tok::Comma => out.push(','),
            Tok::Percent => out.push('%'),
            Tok::At | Tok::Exp(_) => {}
            Tok::Date(k) => {
                let piece = match k.as_str() {
                    "yy" | "y" => format!("{:02}", y % 100),
                    k if k.starts_with('y') => format!("{y:04}"),
                    "m" => mo.to_string(),
                    "mm" => format!("{mo:02}"),
                    "mmm" => MON[(mo - 1) as usize][..3].to_string(),
                    "mmmmm" => MON[(mo - 1) as usize][..1].to_string(),
                    k if k.starts_with("mmmm") => MON[(mo - 1) as usize].to_string(),
                    "d" => d.to_string(),
                    "dd" => format!("{d:02}"),
                    "ddd" => DAY[wd as usize][..3].to_string(),
                    k if k.starts_with("dddd") => DAY[wd as usize].to_string(),
                    "aaa" => KDAY[wd as usize].to_string(),
                    k if k.starts_with("aaaa") => format!("{}요일", KDAY[wd as usize]),
                    "h" | "hh" => {
                        let hv = if has_ampm { (h + 11) % 12 + 1 } else { h };
                        if k == "hh" { format!("{hv:02}") } else { hv.to_string() }
                    }
                    "n" => mi.to_string(),
                    "nn" => format!("{mi:02}"),
                    "s" => s.to_string(),
                    "ss" => format!("{s:02}"),
                    "ampm" => if h < 12 { "AM" } else { "PM" }.to_string(),
                    "ap" => if h < 12 { "A" } else { "P" }.to_string(),
                    "[h]" | "[hh]" => (total_secs / 3600).to_string(),
                    "[m]" | "[mm]" => {
                        let m = total_secs / 60;
                        if k == "[mm]" { format!("{m:02}") } else { m.to_string() }
                    }
                    "[s]" | "[ss]" => total_secs.to_string(),
                    k if k.starts_with('.') => {
                        let n = k.len() - 1;
                        let f = format!("{sub:.n$}");
                        f.trim_start_matches('0').to_string()
                    }
                    other => other.to_string(),
                };
                out.push_str(&piece);
            }
        }
    }
    // 경과 시간 형식에서는 [h] 다음 분이 전체가 아니라 시간 안의 분
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn f(v: f64, code: &str) -> String {
        format_number(v, code, false).0
    }

    #[test]
    fn numbers() {
        assert_eq!(f(1234.5, "#,##0.00"), "1,234.50");
        assert_eq!(f(-1234.5, "#,##0"), "-1,235");
        assert_eq!(f(0.256, "0.0%"), "25.6%");
        assert_eq!(f(5.0, "000"), "005");
        assert_eq!(f(1234567.0, "#,##0,\"천\""), "1,235천");
        assert_eq!(f(-5.0, "#,##0;[Red](#,##0)"), "(5)");
        assert_eq!(format_number(-5.0, "#,##0;[Red](#,##0)", false).1, Some([255, 0, 0]));
        assert_eq!(f(0.0, "#,##0;-#,##0;\"-\""), "-");
        assert_eq!(f(12345.678, "0.00E+00"), "1.23E+04");
        assert_eq!(f(1.5, "#.##"), "1.5");
        assert_eq!(f(3000.0, "[$₩-412]#,##0"), "₩3,000");
        assert_eq!(f(1500.0, builtin(42).unwrap()).trim(), "₩1,500");
        assert_eq!(f(2.5, "0"), "3");
        assert_eq!(general(0.1 + 0.2), "0.3");
        assert_eq!(general(123456789012.0), "1.23457E+11");
        assert_eq!(general(-42.0), "-42");
        assert_eq!(f(7.0, "General"), "7");
    }

    #[test]
    fn dates() {
        assert_eq!(f(45994.0, "yyyy-mm-dd"), "2025-12-03");
        assert_eq!(f(45994.0, "yyyy\"년\" m\"월\" d\"일\" (aaa)"), "2025년 12월 3일 (수)");
        assert_eq!(f(45994.75, "h:mm AM/PM"), "6:00 PM");
        assert_eq!(f(1.5, "[h]:mm"), "36:00");
        assert_eq!(f(0.5 + 30.0 / 86400.0, "hh:mm:ss"), "12:00:30");
        assert_eq!(f(61.0, "yyyy-mm-dd"), "1900-03-01");
        assert_eq!(f(1.0, "d-mmm-yy"), "1-Jan-00");
        assert!(is_date_format("yyyy/mm/dd") && !is_date_format("#,##0") && is_date_format(builtin(14).unwrap()));
        assert_eq!(format_text("abc", "@\"님\""), "abc님");
    }
}
