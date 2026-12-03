//! 변환 진입점: 입력 형식 → 출력 형식에 맞는 변환기로 보낸다.

mod archive;
mod doc;
mod ebook;
mod font;
mod image;
mod media;
pub mod metafile;
mod pdf;
mod sheet;
mod subtitle;
pub mod typeset;
mod vector;
mod web;

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::AtomicBool;

use anyhow::{Context, Result, bail};

use crate::formats::{Category, Format};

#[derive(Debug, Clone)]
pub struct Options {
    /// 1~100. JPG/WEBP/AVIF 화질, MP3/AAC/OPUS 비트레이트, 동영상 화질에 쓰인다.
    pub quality: u8,
    /// 같은 이름의 파일이 있으면 덮어쓸지 (아니면 "이름 (1).png"처럼 새 이름)
    pub overwrite: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self { quality: 85, overwrite: false }
    }
}

/// 변환 중 진행 상황 보고와 취소 확인에 쓰는 묶음
pub struct Ctx<'a> {
    pub progress: &'a dyn Fn(f32),
    pub cancel: &'a AtomicBool,
    pub opts: &'a Options,
}

/// `input`을 `to` 형식으로 바꿔 `out_dir`(없으면 입력 파일 폴더)에 저장하고 결과 경로를 돌려준다.
pub fn convert_file(input: &Path, to: Format, out_dir: Option<&Path>, ctx: &Ctx) -> Result<PathBuf> {
    let from = Format::from_path(input)
        .with_context(|| format!("알 수 없는 형식: {}", input.display()))?;
    let dir = match out_dir {
        Some(d) => d.to_path_buf(),
        None => input.parent().map(Path::to_path_buf).unwrap_or_default(),
    };
    let output = Reserved::file(input, &dir, to, ctx.opts.overwrite);
    convert(input, from, &output.0, to, ctx)
}

/// 출력 경로를 정확히 지정해서 변환한다. 실제로 만든 결과의 경로를 돌려준다
/// (여러 쪽짜리 문서를 그림으로 바꾸면 파일 대신 폴더가 된다).
pub fn convert(input: &Path, from: Format, output: &Path, to: Format, ctx: &Ctx) -> Result<PathBuf> {
    if !from.can_convert(to) {
        bail!("{} → {} 변환은 지원하지 않습니다", from.name(), to.name());
    }
    if !input.is_file() {
        bail!("입력 파일이 없습니다: {}", input.display());
    }
    if let Some(dir) = output.parent() {
        if !dir.as_os_str().is_empty() {
            std::fs::create_dir_all(dir)?;
        }
    }
    (ctx.progress)(0.0);
    // 실패하면 반쯤 쓰인 출력 파일을 지운다
    let result = dispatch(input, from, output, to, ctx);
    if result.is_err() {
        let _ = std::fs::remove_file(output);
    } else {
        (ctx.progress)(1.0);
    }
    result
}

fn dispatch(input: &Path, from: Format, output: &Path, to: Format, ctx: &Ctx) -> Result<PathBuf> {
    use Category::*;
    let done = |r: Result<()>| r.map(|_| output.to_path_buf());
    match (from.category(), to.category()) {
        (Audio | Video, _) => done(media::convert(input, output, to, ctx)),
        (Archive, _) => done(archive::convert(input, from, output, to, ctx)),
        (Font, _) => done(font::convert(input, from, output, to)),
        (Subtitle, _) => done(subtitle::convert(input, from, output, to)),
        (Sheet, _) => sheet::convert(input, from, output, to, ctx),
        (Document, _) => doc::convert(input, from, output, to, ctx),
        (Image | Vector, _) => done(match to {
            Format::Svg if matches!(from, Format::Wmf | Format::Emf) => {
                image::metafile_svg(input).and_then(|s| std::fs::write(output, s).map_err(Into::into))
            }
            Format::Pdf if matches!(from, Format::Wmf | Format::Emf) => doc::metafile_to_pdf(input, output),
            Format::Svg => vector::to_svg(input, from, output, ctx),
            Format::Dxf => vector::to_dxf(input, from, output, ctx),
            Format::Pdf => doc::image_to_pdf(input, from, output, ctx),
            _ => image::convert(input, from, output, to, ctx),
        }),
    }
}

/// 지금 다른 작업이 쓰고 있는 출력 경로들.
/// 여러 파일을 동시에 변환할 때 "photo.png"와 "photo.avif"가 둘 다 "photo.webp"를
/// 고르는 일을 막는다.
static IN_FLIGHT: Mutex<Option<HashSet<PathBuf>>> = Mutex::new(None);

/// 예약한 출력 경로. 작업이 끝나 Drop 되면 예약이 풀린다.
pub(crate) struct Reserved(pub PathBuf);

impl Reserved {
    /// "사진.webp" + PNG → "사진.png". 이미 있거나 예약돼 있으면 "사진 (1).png", "사진 (2).png" …
    pub fn file(input: &Path, dir: &Path, to: Format, overwrite: bool) -> Reserved {
        let name = input.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let lower = name.to_ascii_lowercase();
        // 이중 확장자(.tar.gz)까지 떼어낸 이름
        let stem = if lower.ends_with(".tar.gz") || lower.ends_with(".tar.xz") {
            name[..name.len() - 7].to_string()
        } else {
            input.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or(name)
        };
        Self::pick(dir, &stem, &format!(".{}", to.ext()), overwrite, Some(input))
    }

    /// 여러 쪽짜리 결과를 담을 폴더 ("문서.png" → "문서" 폴더)
    pub fn dir_for(output: &Path, overwrite: bool) -> Reserved {
        let dir = output.parent().map(Path::to_path_buf).unwrap_or_default();
        let stem = output.file_stem().map(|s| s.to_string_lossy().to_string()).unwrap_or_default();
        Self::pick(&dir, &stem, "", overwrite, None)
    }

    fn pick(dir: &Path, stem: &str, suffix: &str, overwrite: bool, input: Option<&Path>) -> Reserved {
        let mut guard = IN_FLIGHT.lock().unwrap();
        let set = guard.get_or_insert_with(HashSet::new);
        let free = |p: &PathBuf| {
            !set.contains(p) && Some(p.as_path()) != input && (overwrite || !p.exists())
        };
        let first = dir.join(format!("{stem}{suffix}"));
        let chosen = if free(&first) {
            first
        } else {
            (1..).map(|i| dir.join(format!("{stem} ({i}){suffix}"))).find(|p| free(p)).unwrap()
        };
        set.insert(chosen.clone());
        Reserved(chosen)
    }
}

impl Drop for Reserved {
    fn drop(&mut self) {
        if let Some(set) = IN_FLIGHT.lock().unwrap().as_mut() {
            set.remove(&self.0);
        }
    }
}

/// 변환 중간에 쓰는 임시 파일 (Drop 될 때 지워진다)
pub(crate) struct TempFile(pub PathBuf);

impl TempFile {
    pub fn new(ext: &str) -> Self {
        use std::sync::atomic::{AtomicU64, Ordering};
        static N: AtomicU64 = AtomicU64::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        Self(std::env::temp_dir().join(format!("fconv-{}-{n}.{ext}", std::process::id())))
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// 변환 중간에 쓰는 임시 폴더 (Drop 될 때 통째로 지워진다)
pub(crate) struct TempDir(pub PathBuf);

impl TempDir {
    pub fn new() -> Result<Self> {
        let t = TempFile::new("d");
        let p = t.0.clone();
        std::mem::forget(t);
        std::fs::create_dir_all(&p)?;
        Ok(Self(p))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserved_names_do_not_collide() {
        let dir = std::env::temp_dir().join("fconv-reserve-test");
        let a = Reserved::file(Path::new("x/photo.png"), &dir, Format::Webp, false);
        let b = Reserved::file(Path::new("x/photo.avif"), &dir, Format::Webp, false);
        assert_ne!(a.0, b.0);
        assert!(b.0.ends_with("photo (1).webp"));
        drop(a);
        let c = Reserved::file(Path::new("x/photo.gif"), &dir, Format::Webp, false);
        assert!(c.0.ends_with("photo.webp"));
    }
}
