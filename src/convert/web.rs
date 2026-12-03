//! HTML 도우미: 파일 주소 만들기, 특수문자 처리, HTML → 일반 글자

use std::path::Path;

/// 파일 경로 → file:/// 주소 (한글·공백은 %인코딩)
pub fn file_url(path: &Path) -> String {
    let abs = std::path::absolute(path).unwrap_or_else(|_| path.to_path_buf());
    let s = abs.to_string_lossy().replace('\\', "/");
    let s = s.trim_start_matches("//?/");
    let mut url = String::from("file:///");
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'/' | b':' | b'-' | b'_' | b'.' | b'~' => url.push(b as char),
            _ => url.push_str(&format!("%{b:02X}")),
        }
    }
    url
}

/// 프로그램이 만드는 HTML에 넣는 보안 규칙: 자바스크립트 실행 금지
pub const NO_SCRIPT: &str = r#"<meta http-equiv="Content-Security-Policy" content="script-src 'none'">"#;

/// HTML 특수문자 처리
pub fn escape(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

/// HTML → 일반 글자. 블록 태그는 줄바꿈, script/style 내용은 버린다.
pub fn html_to_text(html: &str) -> String {
    let mut out = String::new();
    let mut chars = html.char_indices().peekable();
    let lower = html.to_ascii_lowercase();
    while let Some((i, c)) = chars.next() {
        if c == '<' {
            let end = html[i..].find('>').map(|e| i + e).unwrap_or(html.len() - 1);
            let tag = lower[i + 1..end].trim_start_matches('/');
            let name: String = tag.chars().take_while(|c| c.is_ascii_alphanumeric()).collect();
            // <script>, <style>, <head> 안쪽은 통째로 건너뛴다
            if !lower[i + 1..].starts_with('/') && matches!(name.as_str(), "script" | "style" | "head" | "title") {
                let close = format!("</{name}");
                let skip_to = lower[end..].find(&close).map(|p| end + p).unwrap_or(html.len());
                let skip_end = html[skip_to..].find('>').map(|e| skip_to + e).unwrap_or(html.len() - 1);
                while chars.peek().is_some_and(|(j, _)| *j <= skip_end) {
                    chars.next();
                }
                continue;
            }
            if matches!(
                name.as_str(),
                "p" | "div" | "br" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "li" | "tr" | "section" | "blockquote" | "pre" | "hr"
            ) && !out.ends_with('\n')
            {
                out.push('\n');
            }
            while chars.peek().is_some_and(|(j, _)| *j <= end) {
                chars.next();
            }
        } else if c == '&' {
            let end = html[i..].find(';').filter(|e| *e <= 10).map(|e| i + e);
            if let Some(end) = end {
                let ent = &html[i + 1..end];
                let decoded = match ent {
                    "amp" => Some('&'),
                    "lt" => Some('<'),
                    "gt" => Some('>'),
                    "quot" => Some('"'),
                    "apos" => Some('\''),
                    "nbsp" => Some(' '),
                    _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                        u32::from_str_radix(&ent[2..], 16).ok().and_then(char::from_u32)
                    }
                    _ if ent.starts_with('#') => ent[1..].parse().ok().and_then(char::from_u32),
                    _ => None,
                };
                if let Some(d) = decoded {
                    out.push(d);
                    while chars.peek().is_some_and(|(j, _)| *j <= end) {
                        chars.next();
                    }
                    continue;
                }
            }
            out.push('&');
        } else if c.is_whitespace() {
            if !out.ends_with(char::is_whitespace) {
                out.push(if c == '\n' { ' ' } else { c });
            }
        } else {
            out.push(c);
        }
    }
    // 줄마다 앞뒤 공백을 정리하고 빈 줄이 셋 이상 이어지지 않게
    let mut text = String::new();
    let mut blank = 0;
    for line in out.lines().map(str::trim) {
        if line.is_empty() {
            blank += 1;
            if blank > 1 {
                continue;
            }
        } else {
            blank = 0;
        }
        text.push_str(line);
        text.push('\n');
    }
    text.trim().to_string() + "\n"
}

#[cfg(test)]
mod tests {
    #[test]
    fn text() {
        let t = super::html_to_text("<html><head><title>x</title><style>p{}</style></head><body><h1>제목</h1><p>A &amp; B&#44; C</p><script>bad()</script></body></html>");
        assert_eq!(t, "제목\nA & B, C\n");
    }

    #[test]
    fn url() {
        assert!(super::file_url(std::path::Path::new(r"C:\a b\한.html")).ends_with("/a%20b/%ED%95%9C.html"));
    }
}
