//! DOCX·PPTX·ODT는 모두 "zip 안의 XML 파일들"이다. 그걸 읽는 공통 도구.

use std::collections::HashMap;
use std::io::Read;
use std::path::Path;

use anyhow::{Context, Result};
use roxmltree::Node;

/// zip 파일 하나를 통째로 메모리에 (문서 파일은 보통 작다)
pub struct Package {
    files: HashMap<String, Vec<u8>>,
}

impl Package {
    pub fn open(path: &Path) -> Result<Package> {
        let f = std::fs::File::open(path)?;
        let mut zip = zip::ZipArchive::new(f).context("문서 파일을 열 수 없습니다 (손상됐거나 암호가 걸린 파일일 수 있음)")?;
        let mut files = HashMap::new();
        let mut total = 0u64;
        for i in 0..zip.len() {
            let mut e = zip.by_index(i)?;
            if e.is_dir() {
                continue;
            }
            // 압축 폭탄 방지: 풀었을 때 1GB 넘으면 중단
            total += e.size();
            anyhow::ensure!(total < 1 << 30, "문서 안의 파일이 너무 큽니다");
            let mut buf = Vec::with_capacity(e.size().min(64 << 20) as usize);
            e.read_to_end(&mut buf)?;
            let name = e.name()?.to_string();
            files.insert(name.trim_start_matches('/').to_string(), buf);
        }
        Ok(Package { files })
    }

    pub fn get(&self, name: &str) -> Option<&[u8]> {
        self.files.get(name.trim_start_matches('/')).map(|v| v.as_slice())
    }

    pub fn text(&self, name: &str) -> Option<String> {
        self.get(name).map(|b| {
            let b = b.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(b);
            String::from_utf8_lossy(b).into_owned()
        })
    }

    /// "word/document.xml"의 관계 파일(word/_rels/document.xml.rels)을 읽어
    /// rId → (대상 경로, 외부 링크인지)
    pub fn rels(&self, part: &str) -> HashMap<String, (String, bool)> {
        let (dir, file) = part.rsplit_once('/').unwrap_or(("", part));
        let rels_path = if dir.is_empty() { format!("_rels/{file}.rels") } else { format!("{dir}/_rels/{file}.rels") };
        let mut out = HashMap::new();
        let Some(xml) = self.text(&rels_path) else { return out };
        let Ok(doc) = roxmltree::Document::parse(&xml) else { return out };
        for r in doc.descendants().filter(|n| n.has_tag_name_local("Relationship")) {
            let (Some(id), Some(target)) = (r.attribute("Id"), r.attribute("Target")) else { continue };
            let external = r.attribute("TargetMode") == Some("External");
            let path = if external { target.to_string() } else { resolve(dir, target) };
            out.insert(id.to_string(), (path, external));
        }
        out
    }
}

/// 상대 경로를 zip 안의 절대 경로로: ("ppt/slides", "../media/a.png") → "ppt/media/a.png"
pub fn resolve(dir: &str, target: &str) -> String {
    if let Some(abs) = target.strip_prefix('/') {
        return abs.to_string();
    }
    let mut parts: Vec<&str> = dir.split('/').filter(|s| !s.is_empty()).collect();
    for seg in target.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

/// 이름공간(w:, a:, p: …)을 무시하고 태그·속성을 찾는 도우미
pub trait NodeExt<'a, 'i> {
    fn has_tag_name_local(&self, name: &str) -> bool;
    fn local(&self) -> &'a str;
    fn child(&self, name: &str) -> Option<Node<'a, 'i>>;
    fn children_named(&self, name: &'static str) -> Box<dyn Iterator<Item = Node<'a, 'i>> + 'a>;
    fn find(&self, name: &str) -> Option<Node<'a, 'i>>;
    fn attr(&self, name: &str) -> Option<&'a str>;
    fn attr_f(&self, name: &str) -> Option<f32>;
    /// <w:b/>, <w:b w:val="1"/>, <w:b w:val="false"/> 같은 켜짐/꺼짐 값
    fn on(&self) -> bool;
}

impl<'a, 'i: 'a> NodeExt<'a, 'i> for Node<'a, 'i> {
    fn has_tag_name_local(&self, name: &str) -> bool {
        self.is_element() && self.tag_name().name() == name
    }
    fn local(&self) -> &'a str {
        if self.is_element() { self.tag_name().name() } else { "" }
    }
    fn child(&self, name: &str) -> Option<Node<'a, 'i>> {
        self.children().find(|c| c.has_tag_name_local(name))
    }
    fn children_named(&self, name: &'static str) -> Box<dyn Iterator<Item = Node<'a, 'i>> + 'a> {
        Box::new(self.children().filter(move |c| c.has_tag_name_local(name)))
    }
    fn find(&self, name: &str) -> Option<Node<'a, 'i>> {
        self.descendants().find(|c| c.has_tag_name_local(name))
    }
    fn attr(&self, name: &str) -> Option<&'a str> {
        self.attributes().find(|a| a.name() == name).map(|a| a.value())
    }
    fn attr_f(&self, name: &str) -> Option<f32> {
        self.attr(name).and_then(|v| v.trim().parse().ok())
    }
    fn on(&self) -> bool {
        !matches!(self.attr("val"), Some("0" | "false" | "off" | "none"))
    }
}

/// "FF0000" → [255, 0, 0]
pub fn hex_color(s: &str) -> Option<[u8; 3]> {
    let s = s.trim().trim_start_matches('#');
    if s.len() != 6 {
        return None;
    }
    let v = u32::from_str_radix(s, 16).ok()?;
    Some([(v >> 16) as u8, (v >> 8) as u8, v as u8])
}

/// "2.5cm", "1in", "12pt", "30mm" → pt
pub fn length_pt(s: &str) -> Option<f32> {
    let s = s.trim();
    let num_end = s.find(|c: char| !(c.is_ascii_digit() || c == '.' || c == '-')).unwrap_or(s.len());
    let v: f32 = s[..num_end].parse().ok()?;
    let k = match s[num_end..].trim() {
        "pt" | "" => 1.0,
        "in" => 72.0,
        "cm" => 72.0 / 2.54,
        "mm" => 72.0 / 25.4,
        "pc" => 12.0,
        "px" => 0.75,
        _ => return None,
    };
    Some(v * k)
}

#[cfg(test)]
mod tests {
    #[test]
    fn paths() {
        assert_eq!(super::resolve("ppt/slides", "../media/a.png"), "ppt/media/a.png");
        assert_eq!(super::resolve("word", "media/b.jpeg"), "word/media/b.jpeg");
        assert_eq!(super::resolve("word", "/x/c.png"), "x/c.png");
        assert_eq!(super::length_pt("1in"), Some(72.0));
        assert_eq!(super::hex_color("00ff10"), Some([0, 255, 16]));
    }
}
