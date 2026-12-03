//! 자막 변환: SMI(SAMI) · SRT · VTT(WebVTT) · ASS/SSA 를 서로 바꾼다.
//!
//! 네 형식 모두 글자 파일이고 "언제부터 언제까지 이 글을 보여 준다"는 목록이다.
//! 읽은 자막은 공통 모양(`Cue`: 시작·끝 시각 + 모양 붙은 글 조각)으로 모은 뒤 원하는 형식으로 다시 쓴다.
//! - SRT:  번호 / `00:00:01,000 --> 00:00:03,500` / 글 (HTML 비슷한 <i> <b> <u> <font color>)
//! - VTT:  `WEBVTT` 머리 + SRT와 비슷한 칸 (소수점이 `.`, 시가 빠질 수 있음)
//! - SMI:  HTML 비슷한 글. `<SYNC Start=1000>` 시각마다 글이 바뀌고, 다음 SYNC가 끝 시각이다.
//!         한국에서 많이 쓰며 CP949(EUC-KR)로 저장된 파일이 많다.
//! - ASS:  `[Events]` 아래 `Dialogue:` 줄. 칸 순서는 `Format:` 줄이 정한다. 모양은 `{\i1}` 같은 명령.

use std::path::Path;

use anyhow::{Result, bail};

use crate::formats::Format;

/// 글 조각 하나와 그 모양
#[derive(Clone, Debug, Default, PartialEq)]
struct Run {
    text: String,
    i: bool,
    b: bool,
    u: bool,
    color: Option<[u8; 3]>,
}

/// 자막 한 장면. 시각은 밀리초. 줄바꿈은 글 속의 '\n'
#[derive(Clone, Debug, PartialEq)]
struct Cue {
    start: i64,
    end: i64,
    runs: Vec<Run>,
}

pub fn convert(input: &Path, from: Format, output: &Path, to: Format) -> Result<()> {
    let text = super::doc::decode_text(&std::fs::read(input)?);
    let cues = match from {
        Format::Srt => parse_srt(&text),
        Format::Vtt => parse_srt(&text),
        Format::Smi => parse_smi(&text),
        Format::Ass => parse_ass(&text),
        _ => bail!("자막 형식이 아닙니다"),
    };
    if cues.is_empty() {
        bail!("자막을 하나도 찾지 못했습니다");
    }
    let out = match to {
        Format::Srt => write_srt(&cues),
        Format::Vtt => write_vtt(&cues),
        Format::Smi => write_smi(&cues),
        Format::Ass => write_ass(&cues),
        _ => bail!("자막 형식이 아닙니다"),
    };
    // VTT는 표준이 UTF-8이고, 나머지는 옛 재생기가 한글을 알아보도록 BOM을 붙인다
    let mut bytes = if to == Format::Vtt { Vec::new() } else { vec![0xEF, 0xBB, 0xBF] };
    bytes.extend_from_slice(out.as_bytes());
    std::fs::write(output, bytes)?;
    Ok(())
}

// ───────────── 시각 ─────────────

/// "01:02:03,456" · "02:03.456" · "1:02:03.45"(ASS, 1/100초) → 밀리초
fn parse_time(s: &str) -> Option<i64> {
    let s = s.trim();
    let (hms, frac) = match s.rfind(['.', ',']) {
        Some(i) => (&s[..i], &s[i + 1..]),
        None => (s, ""),
    };
    let mut total = 0i64;
    for p in hms.split(':') {
        total = total * 60 + p.trim().parse::<i64>().ok()?;
    }
    // 소수 부분은 자릿수에 맞춰 밀리초로 (".5" = 500, ".45" = 450, ".456" = 456)
    let ms = if frac.is_empty() {
        0
    } else {
        let digits: String = frac.chars().take_while(|c| c.is_ascii_digit()).take(3).collect();
        let n: i64 = digits.parse().ok()?;
        n * 10i64.pow(3 - digits.len() as u32)
    };
    Some(total * 1000 + ms)
}

fn fmt_time(ms: i64, sep: char) -> String {
    let ms = ms.max(0);
    format!("{:02}:{:02}:{:02}{sep}{:03}", ms / 3_600_000, ms / 60_000 % 60, ms / 1000 % 60, ms % 1000)
}

fn fmt_ass_time(ms: i64) -> String {
    let cs = (ms.max(0) + 5) / 10;
    format!("{}:{:02}:{:02}.{:02}", cs / 360_000, cs / 6000 % 60, cs / 100 % 60, cs % 100)
}

// ───────────── HTML 비슷한 글 (SRT · VTT · SMI 공통) ─────────────

/// "&amp;" "&#44032;" 같은 글자 이름 → 글자
fn entity(name: &str) -> Option<char> {
    Some(match name {
        "amp" => '&',
        "lt" => '<',
        "gt" => '>',
        "quot" => '"',
        "apos" => '\'',
        "nbsp" => '\u{a0}',
        "lrm" => '\u{200e}',
        "rlm" => '\u{200f}',
        _ => {
            let n = name.strip_prefix('#')?;
            let v = match n.strip_prefix(['x', 'X']) {
                Some(h) => u32::from_str_radix(h, 16).ok()?,
                None => n.parse().ok()?,
            };
            char::from_u32(v)?
        }
    })
}

/// 색 이름이나 "#rrggbb" → RGB
fn parse_color(s: &str) -> Option<[u8; 3]> {
    let s = s.trim().trim_matches(['"', '\'']).to_ascii_lowercase();
    if let Some(h) = s.strip_prefix('#').or_else(|| (s.len() == 6 && s.chars().all(|c| c.is_ascii_hexdigit())).then_some(s.as_str())) {
        if h.len() == 6 {
            let v = u32::from_str_radix(h, 16).ok()?;
            return Some([(v >> 16) as u8, (v >> 8) as u8, v as u8]);
        }
        return None;
    }
    Some(match s.as_str() {
        "white" => [255, 255, 255],
        "black" => [0, 0, 0],
        "red" => [255, 0, 0],
        "green" => [0, 128, 0],
        "lime" => [0, 255, 0],
        "blue" => [0, 0, 255],
        "yellow" => [255, 255, 0],
        "cyan" | "aqua" => [0, 255, 255],
        "magenta" | "fuchsia" => [255, 0, 255],
        "orange" => [255, 165, 0],
        "gray" | "grey" => [128, 128, 128],
        "silver" => [192, 192, 192],
        "purple" => [128, 0, 128],
        "pink" => [255, 192, 203],
        _ => return None,
    })
}

/// 태그 안의 속성 값: `<font color="#ff0000">`에서 "color" → "#ff0000"
fn attr<'a>(tag: &'a str, name: &str) -> Option<&'a str> {
    let lower = tag.to_ascii_lowercase();
    let mut from = 0;
    while let Some(i) = lower[from..].find(name) {
        let at = from + i;
        from = at + name.len();
        // 이름 앞은 빈칸이어야 한다 (bgcolor의 color를 잡지 않게)
        if at > 0 && !lower.as_bytes()[at - 1].is_ascii_whitespace() {
            continue;
        }
        let rest = tag[from..].trim_start();
        let Some(rest) = rest.strip_prefix('=') else { continue };
        let rest = rest.trim_start();
        return Some(match rest.chars().next() {
            Some(q @ ('"' | '\'')) => rest[1..].split(q).next().unwrap_or(""),
            _ => rest.split(|c: char| c.is_whitespace() || c == '>').next().unwrap_or(""),
        });
    }
    None
}

/// HTML 비슷한 글 → 글 조각들. <i> <b> <u> <font color> <br>만 알아보고 나머지 태그는 버린다.
/// `newline_is_break`: SRT·VTT는 줄바꿈이 그대로 줄바꿈, SMI(HTML)는 빈칸
fn parse_markup(s: &str, newline_is_break: bool) -> Vec<Run> {
    let mut runs: Vec<Run> = Vec::new();
    let mut cur = Run::default();
    let mut colors: Vec<Option<[u8; 3]>> = Vec::new();
    let push = |runs: &mut Vec<Run>, cur: &Run, t: &str| {
        if t.is_empty() {
            return;
        }
        match runs.last_mut() {
            Some(last) if last.i == cur.i && last.b == cur.b && last.u == cur.u && last.color == cur.color => last.text.push_str(t),
            _ => runs.push(Run { text: t.to_string(), ..cur.clone() }),
        }
    };
    let mut i = 0;
    let b = s.as_bytes();
    let mut text = String::new();
    while i < s.len() {
        match b[i] {
            b'<' => {
                let Some(close) = s[i..].find('>') else {
                    text.push('<');
                    i += 1;
                    continue;
                };
                push(&mut runs, &cur, &text);
                text.clear();
                let tag = &s[i + 1..i + close];
                i += close + 1;
                let end = tag.starts_with('/');
                let name: String = tag.trim_start_matches('/').chars().take_while(|c| c.is_ascii_alphanumeric()).collect::<String>().to_ascii_lowercase();
                match name.as_str() {
                    "i" => cur.i = !end,
                    "b" => cur.b = !end,
                    "u" => cur.u = !end,
                    "br" => push(&mut runs, &cur, "\n"),
                    "font" if end => cur.color = colors.pop().flatten(),
                    "font" => {
                        colors.push(cur.color);
                        if let Some(c) = attr(tag, "color").and_then(parse_color) {
                            cur.color = Some(c);
                        }
                    }
                    _ => {}
                }
            }
            b'&' => {
                let semi = s[i..].find(';').filter(|&n| n <= 10);
                match semi.and_then(|n| entity(&s[i + 1..i + n]).map(|c| (c, n))) {
                    Some((c, n)) => {
                        text.push(c);
                        i += n + 1;
                    }
                    None => {
                        text.push('&');
                        i += 1;
                    }
                }
            }
            b'\r' => i += 1,
            b'\n' => {
                text.push(if newline_is_break { '\n' } else { ' ' });
                i += 1;
            }
            _ => {
                let c = s[i..].chars().next().unwrap();
                text.push(c);
                i += c.len_utf8();
            }
        }
    }
    push(&mut runs, &cur, &text);
    tidy(runs)
}

/// 줄 앞뒤 빈칸을 정리하고, 글자가 하나도 없으면 빈 목록
fn tidy(mut runs: Vec<Run>) -> Vec<Run> {
    for r in &mut runs {
        r.text = r.text.replace('\u{a0}', " ");
        // HTML처럼 빈칸 여러 개는 하나로 (줄바꿈은 그대로)
        while r.text.contains("  ") {
            r.text = r.text.replace("  ", " ");
        }
        r.text = r.text.replace(" \n", "\n").replace("\n ", "\n");
    }
    if let Some(f) = runs.first_mut() {
        f.text = f.text.trim_start().to_string();
    }
    if let Some(l) = runs.last_mut() {
        l.text = l.text.trim_end().to_string();
    }
    runs.retain(|r| !r.text.is_empty());
    if runs.iter().all(|r| r.text.trim().is_empty()) {
        return Vec::new();
    }
    runs
}

#[cfg(test)]
fn plain(runs: &[Run]) -> String {
    runs.iter().map(|r| r.text.as_str()).collect()
}

// ───────────── SRT · VTT 읽기 ─────────────

/// SRT와 VTT는 "시각 줄 + 글 줄들, 빈 줄로 구분"이라 같은 함수로 읽는다
fn parse_srt(text: &str) -> Vec<Cue> {
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let mut cues = Vec::new();
    let lines: Vec<&str> = text.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let Some((a, rest)) = line.split_once("-->") else {
            i += 1;
            continue;
        };
        // VTT는 시각 뒤에 위치 설정(align:start 등)이 붙을 수 있다
        let b = rest.split_whitespace().next().unwrap_or("");
        let (Some(start), Some(end)) = (parse_time(a), parse_time(b)) else {
            i += 1;
            continue;
        };
        i += 1;
        let mut body = Vec::new();
        while i < lines.len() && !lines[i].trim().is_empty() {
            // 빈 줄 없이 다음 자막이 바로 오는 망가진 파일: 번호 줄 + 시각 줄이면 멈춘다
            if lines[i].contains("-->") || (lines[i].trim().chars().all(|c| c.is_ascii_digit()) && lines.get(i + 1).is_some_and(|l| l.contains("-->"))) {
                break;
            }
            body.push(lines[i]);
            i += 1;
        }
        let runs = parse_markup(&body.join("\n"), true);
        if !runs.is_empty() {
            cues.push(Cue { start, end, runs });
        }
    }
    cues
}

// ───────────── SMI 읽기 ─────────────

fn parse_smi(text: &str) -> Vec<Cue> {
    let lower = text.to_ascii_lowercase();
    // (시각, 언어 칸 이름, 내용)
    let mut syncs: Vec<(i64, String, &str)> = Vec::new();
    let mut pos = 0;
    while let Some(at) = lower[pos..].find("<sync") {
        let start = pos + at;
        let Some(tag_end) = lower[start..].find('>').map(|n| start + n) else { break };
        let tag = &text[start..tag_end];
        let body_end = lower[tag_end..]
            .find("<sync")
            .or_else(|| lower[tag_end..].find("</body"))
            .map_or(text.len(), |n| tag_end + n);
        pos = tag_end;
        let Some(t) = attr(tag, "start").and_then(|v| v.trim_end_matches("ms").parse::<f64>().ok()) else { continue };
        let body = &text[tag_end + 1..body_end];
        let class = body
            .to_ascii_lowercase()
            .find("<p")
            .and_then(|p| body[p..].find('>').and_then(|e| attr(&body[p..p + e], "class")))
            .unwrap_or("")
            .to_string();
        syncs.push((t as i64, class, body));
    }
    // 여러 언어가 섞여 있으면 한국어 칸(KRCC 등)을, 없으면 처음 나온 칸을 쓴다
    let mut classes: Vec<String> = Vec::new();
    for (_, c, _) in &syncs {
        if !classes.contains(c) {
            classes.push(c.clone());
        }
    }
    let pick = classes.iter().find(|c| c.to_ascii_lowercase().starts_with("kr") || c.to_ascii_lowercase().contains("ko")).or(classes.first()).cloned().unwrap_or_default();
    let mine: Vec<&(i64, String, &str)> = syncs.iter().filter(|s| s.1 == pick || s.1.is_empty()).collect();
    let mut cues = Vec::new();
    for (k, (t, _, body)) in mine.iter().enumerate() {
        let runs = parse_markup(body, false);
        if runs.is_empty() {
            continue; // &nbsp; 만 있는 SYNC는 앞 자막을 끝내는 표시
        }
        let end = mine.get(k + 1).map_or(t + 4000, |n| n.0);
        cues.push(Cue { start: *t, end: end.max(*t), runs });
    }
    cues
}

// ───────────── ASS · SSA 읽기 ─────────────

fn parse_ass(text: &str) -> Vec<Cue> {
    let mut fields: Vec<String> = ["layer", "start", "end", "style", "name", "marginl", "marginr", "marginv", "effect", "text"]
        .map(String::from)
        .to_vec();
    let mut in_events = false;
    let mut cues = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_events = line.eq_ignore_ascii_case("[events]");
            continue;
        }
        if !in_events {
            continue;
        }
        if let Some(f) = line.strip_prefix("Format:") {
            fields = f.split(',').map(|s| s.trim().to_ascii_lowercase()).collect();
            continue;
        }
        let Some(rest) = line.strip_prefix("Dialogue:") else { continue };
        // 마지막 칸(Text)에는 쉼표가 들어 있을 수 있어서 칸 수만큼만 자른다
        let parts: Vec<&str> = rest.splitn(fields.len(), ',').collect();
        let get = |name: &str| fields.iter().position(|f| f == name).and_then(|i| parts.get(i)).map(|s| s.trim());
        let (Some(start), Some(end)) = (get("start").and_then(parse_time), get("end").and_then(parse_time)) else { continue };
        let body = fields.iter().position(|f| f == "text").and_then(|i| parts.get(i)).copied().unwrap_or("");
        let runs = ass_runs(body);
        if !runs.is_empty() {
            cues.push(Cue { start, end, runs });
        }
    }
    // ASS는 시각 순서가 아닐 수 있다
    cues.sort_by_key(|c| c.start);
    cues
}

/// ASS 글: {\i1}…{\i0}, {\b1}, {\u1}, {\c&HBBGGRR&}, \N 줄바꿈, \h 빈칸. 위치·효과 명령은 버린다
fn ass_runs(s: &str) -> Vec<Run> {
    let mut runs: Vec<Run> = Vec::new();
    let mut cur = Run::default();
    let mut text = String::new();
    let flush = |runs: &mut Vec<Run>, cur: &Run, text: &mut String| {
        if !text.is_empty() {
            runs.push(Run { text: std::mem::take(text), ..cur.clone() });
        }
    };
    let mut chars = s.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        match c {
            '{' => {
                let Some(close) = s[i..].find('}') else {
                    text.push(c);
                    continue;
                };
                flush(&mut runs, &cur, &mut text);
                for cmd in s[i + 1..i + close].split('\\').skip(1) {
                    let on = |v: &str| v.chars().next().is_some_and(|c| c != '0');
                    if let Some(v) = cmd.strip_prefix('i').filter(|v| v.chars().all(|c| c.is_ascii_digit())) {
                        cur.i = on(v);
                    } else if let Some(v) = cmd.strip_prefix('b').filter(|v| v.chars().all(|c| c.is_ascii_digit())) {
                        cur.b = on(v);
                    } else if let Some(v) = cmd.strip_prefix('u').filter(|v| v.chars().all(|c| c.is_ascii_digit())) {
                        cur.u = on(v);
                    } else if let Some(v) = cmd.strip_prefix("1c").or_else(|| cmd.strip_prefix('c').filter(|v| v.starts_with('&'))) {
                        let h = v.trim_matches(['&', 'H', 'h']);
                        cur.color = u32::from_str_radix(h, 16).ok().map(|v| [v as u8, (v >> 8) as u8, (v >> 16) as u8]);
                    } else if cmd == "r" {
                        cur = Run::default();
                    }
                }
                while chars.peek().is_some_and(|&(j, _)| j <= i + close) {
                    chars.next();
                }
            }
            '\\' => match chars.peek().map(|&(_, c)| c) {
                Some('N' | 'n') => {
                    chars.next();
                    text.push('\n');
                }
                Some('h') => {
                    chars.next();
                    text.push(' ');
                }
                _ => text.push('\\'),
            },
            _ => text.push(c),
        }
    }
    flush(&mut runs, &cur, &mut text);
    tidy(runs)
}

// ───────────── 쓰기 ─────────────

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
}

/// 글 조각 → HTML 비슷한 글 (SRT·SMI는 font 색까지, VTT는 i·b·u만)
fn markup(runs: &[Run], br: &str, color: bool) -> String {
    let mut s = String::new();
    for r in runs {
        let mut open = String::new();
        let mut close = String::new();
        if color && let Some([cr, cg, cb]) = r.color {
            open.push_str(&format!("<font color=\"#{cr:02x}{cg:02x}{cb:02x}\">"));
            close.insert_str(0, "</font>");
        }
        for (on, t) in [(r.b, "b"), (r.i, "i"), (r.u, "u")] {
            if on {
                open.push_str(&format!("<{t}>"));
                close.insert_str(0, &format!("</{t}>"));
            }
        }
        let body = esc(&r.text).replace('\n', br);
        s.push_str(&open);
        s.push_str(&body);
        s.push_str(&close);
    }
    s
}

fn write_srt(cues: &[Cue]) -> String {
    let mut s = String::new();
    for (n, c) in cues.iter().enumerate() {
        // SRT 재생기들은 &amp; 같은 글자 이름을 모르는 경우가 많아 글자를 그대로 쓴다
        let body = markup(&c.runs, "\n", true).replace("&amp;", "&").replace("&lt;", "<").replace("&gt;", ">");
        s.push_str(&format!("{}\r\n{} --> {}\r\n{}\r\n\r\n", n + 1, fmt_time(c.start, ','), fmt_time(c.end, ','), body.replace('\n', "\r\n")));
    }
    s
}

fn write_vtt(cues: &[Cue]) -> String {
    let mut s = String::from("WEBVTT\n\n");
    for c in cues {
        s.push_str(&format!("{} --> {}\n{}\n\n", fmt_time(c.start, '.'), fmt_time(c.end, '.'), markup(&c.runs, "\n", false)));
    }
    s
}

fn write_smi(cues: &[Cue]) -> String {
    let mut s = String::from(
        "<SAMI>\r\n<HEAD>\r\n<TITLE></TITLE>\r\n<STYLE TYPE=\"text/css\">\r\n<!--\r\n\
         P { margin-left:8pt; margin-right:8pt; margin-bottom:2pt; margin-top:2pt; text-align:center; font-size:20pt; font-family:sans-serif; font-weight:normal; color:white; }\r\n\
         .KRCC { Name:Korean; lang:ko-KR; SAMIType:CC; }\r\n-->\r\n</STYLE>\r\n</HEAD>\r\n<BODY>\r\n",
    );
    for (k, c) in cues.iter().enumerate() {
        s.push_str(&format!("<SYNC Start={}><P Class=KRCC>\r\n{}\r\n", c.start, markup(&c.runs, "<br>", true)));
        // 다음 자막이 바로 이어지지 않으면 글을 지우는 빈 SYNC를 넣는다
        if cues.get(k + 1).is_none_or(|n| n.start > c.end) {
            s.push_str(&format!("<SYNC Start={}><P Class=KRCC>&nbsp;\r\n", c.end));
        }
    }
    s.push_str("</BODY>\r\n</SAMI>\r\n");
    s
}

fn write_ass(cues: &[Cue]) -> String {
    let mut s = String::from(
        "[Script Info]\r\nScriptType: v4.00+\r\nPlayResX: 1920\r\nPlayResY: 1080\r\nWrapStyle: 0\r\nScaledBorderAndShadow: yes\r\n\r\n\
         [V4+ Styles]\r\nFormat: Name, Fontname, Fontsize, PrimaryColour, SecondaryColour, OutlineColour, BackColour, Bold, Italic, Underline, StrikeOut, ScaleX, ScaleY, Spacing, Angle, BorderStyle, Outline, Shadow, Alignment, MarginL, MarginR, MarginV, Encoding\r\n\
         Style: Default,Malgun Gothic,64,&H00FFFFFF,&H000000FF,&H00000000,&H80000000,0,0,0,0,100,100,0,0,1,3,1,2,60,60,50,1\r\n\r\n\
         [Events]\r\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\r\n",
    );
    for c in cues {
        let mut body = String::new();
        let mut prev = Run::default();
        for r in &c.runs {
            let mut tags = String::new();
            for (now, was, t) in [(r.i, prev.i, "i"), (r.b, prev.b, "b"), (r.u, prev.u, "u")] {
                if now != was {
                    tags.push_str(&format!("\\{t}{}", now as u8));
                }
            }
            if r.color != prev.color {
                let [cr, cg, cb] = r.color.unwrap_or([255, 255, 255]);
                tags.push_str(&format!("\\c&H{cb:02X}{cg:02X}{cr:02X}&"));
            }
            if !tags.is_empty() {
                body.push_str(&format!("{{{tags}}}"));
            }
            body.push_str(&r.text.replace('\n', "\\N"));
            prev = r.clone();
        }
        s.push_str(&format!("Dialogue: 0,{},{},Default,,0,0,0,,{}\r\n", fmt_ass_time(c.start), fmt_ass_time(c.end), body));
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times() {
        assert_eq!(parse_time("01:02:03,456"), Some(3_723_456));
        assert_eq!(parse_time("02:03.5"), Some(123_500));
        assert_eq!(parse_time("0:00:01.25"), Some(1250));
        assert_eq!(fmt_ass_time(1250), "0:00:01.25");
        assert_eq!(fmt_time(3_723_456, ','), "01:02:03,456");
    }

    #[test]
    fn smi_round_trip() {
        let smi = "<SAMI><BODY>\n<SYNC Start=1000><P Class=KRCC>안녕<br><font color=\"#ff0000\">빨강</font>\n\
                   <SYNC Start=2500><P Class=KRCC>&nbsp;\n<SYNC Start=3000><P Class=ENCC>hello\n\
                   <SYNC Start=3000><P Class=KRCC><i>기울임 &amp; 끝</i>\n</BODY></SAMI>";
        let cues = parse_smi(smi);
        assert_eq!(cues.len(), 2, "{cues:?}");
        assert_eq!((cues[0].start, cues[0].end), (1000, 2500));
        assert_eq!(plain(&cues[0].runs), "안녕\n빨강");
        assert_eq!(cues[0].runs[1].color, Some([255, 0, 0]));
        assert!(cues[1].runs[0].i && plain(&cues[1].runs) == "기울임 & 끝");

        let srt = write_srt(&cues);
        assert!(srt.contains("00:00:01,000 --> 00:00:02,500\r\n안녕\r\n<font color=\"#ff0000\">빨강</font>"), "{srt}");
        assert_eq!(parse_srt(&srt), cues);
        assert_eq!(parse_ass(&write_ass(&cues)), cues);
        assert_eq!(parse_smi(&write_smi(&cues)), cues);
        let vtt = write_vtt(&cues);
        assert!(vtt.contains("<i>기울임 &amp; 끝</i>"), "{vtt}");
    }

    #[test]
    fn ass_fields_and_cp949() {
        let ass = "[Events]\nFormat: Layer, Start, End, Style, Name, MarginL, MarginR, MarginV, Effect, Text\n\
                   Dialogue: 0,0:00:05.00,0:00:06.50,Default,,0,0,0,,{\\pos(10,10)}둘째, 쉼표\\N{\\b1}굵게\n\
                   Dialogue: 0,0:00:01.00,0:00:02.00,Default,,0,0,0,,첫째";
        let cues = parse_ass(ass);
        assert_eq!(cues.len(), 2);
        assert_eq!(plain(&cues[0].runs), "첫째");
        assert_eq!(plain(&cues[1].runs), "둘째, 쉼표\n굵게");
        assert!(cues[1].runs[1].b);
        let (bytes, _, _) = encoding_rs::EUC_KR.encode("1\n00:00:01,000 --> 00:00:02,000\n한글\n");
        assert_eq!(plain(&parse_srt(&crate::convert::doc::decode_text(&bytes))[0].runs), "한글");
    }
}
