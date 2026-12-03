//! Typst가 조판할 때 필요한 '환경(World)': 원고 한 장, 그림 파일들, 글꼴들.
//! 글꼴은 Windows에 깔린 것을 쓴다. 파일 전체를 읽지 않고 메모리 매핑(mmap)으로
//! 열어서, 처음 한 번 목록을 만드는 데 1초도 걸리지 않는다.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::OnceLock;

use anyhow::{Result, anyhow};
use typst::diag::{FileError, FileResult, Severity};
use typst::foundations::{Bytes, Datetime};
use typst::syntax::{FileId, RootedPath, Source, VirtualPath, VirtualRoot};
use typst::text::{Font, FontBook};
use typst::utils::LazyHash;
use typst::{Library, LibraryExt, World};
use typst_layout::PagedDocument;

struct Fonts {
    book: LazyHash<FontBook>,
    fonts: Vec<Font>,
}

/// 글꼴 폴더들: Windows 공용 + 사용자 설치
fn font_dirs() -> Vec<PathBuf> {
    let mut v = Vec::new();
    let win = std::env::var_os("WINDIR").map(PathBuf::from).unwrap_or_else(|| r"C:\Windows".into());
    v.push(win.join("Fonts"));
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        v.push(PathBuf::from(local).join(r"Microsoft\Windows\Fonts"));
    }
    v
}

fn fonts() -> &'static Fonts {
    static FONTS: OnceLock<Fonts> = OnceLock::new();
    FONTS.get_or_init(|| {
        let mut fonts = Vec::new();
        for dir in font_dirs() {
            let Ok(rd) = std::fs::read_dir(&dir) else { continue };
            for e in rd.flatten() {
                let p = e.path();
                let ext = p.extension().and_then(|e| e.to_str()).unwrap_or("").to_ascii_lowercase();
                if !matches!(ext.as_str(), "ttf" | "otf" | "ttc" | "otc") {
                    continue;
                }
                let Ok(file) = std::fs::File::open(&p) else { continue };
                // SAFETY: 글꼴 파일은 실행 중에 바뀌지 않는다고 본다 (Typst 공식 도구도 같은 방식)
                let Ok(map) = (unsafe { memmap2::Mmap::map(&file) }) else { continue };
                fonts.extend(Font::iter(Bytes::new(map)));
            }
        }
        let book = LazyHash::new(FontBook::from_fonts(&fonts));
        Fonts { book, fonts }
    })
}

struct DocWorld {
    library: LazyHash<Library>,
    main: Source,
    files: HashMap<FileId, Bytes>,
}

fn file_id(path: &str) -> Option<FileId> {
    Some(RootedPath::new(VirtualRoot::Project, VirtualPath::new(path).ok()?).intern())
}

impl World for DocWorld {
    fn library(&self) -> &LazyHash<Library> {
        &self.library
    }
    fn book(&self) -> &LazyHash<FontBook> {
        &fonts().book
    }
    fn main(&self) -> FileId {
        self.main.id()
    }
    fn source(&self, id: FileId) -> FileResult<Source> {
        if id == self.main.id() { Ok(self.main.clone()) } else { Err(FileError::NotSource) }
    }
    fn file(&self, id: FileId) -> FileResult<Bytes> {
        self.files
            .get(&id)
            .cloned()
            .ok_or_else(|| FileError::NotFound(PathBuf::from(id.get().vpath().get_without_slash())))
    }
    fn font(&self, index: usize) -> Option<Font> {
        fonts().fonts.get(index).cloned()
    }
    fn today(&self, _offset: Option<typst::foundations::Duration>) -> Option<Datetime> {
        None
    }
}

/// Typst 원고 + 그림들 → PDF 바이트
pub fn compile_pdf(source: String, files: &HashMap<String, Vec<u8>>) -> Result<Vec<u8>> {
    let main_id = file_id("/main.typ").ok_or_else(|| anyhow!("내부 경로 오류"))?;
    let mut map = HashMap::new();
    for (name, data) in files {
        if let Some(id) = file_id(name) {
            map.insert(id, Bytes::new(data.clone()));
        }
    }
    let world = DocWorld { library: LazyHash::new(Library::default()), main: Source::new(main_id, source), files: map };
    let doc: PagedDocument = typst::compile(&world).output.map_err(|errs| {
        let msgs: Vec<String> =
            errs.iter().filter(|e| e.severity == Severity::Error).take(3).map(|e| e.message.to_string()).collect();
        anyhow!("문서 조판 실패: {}", msgs.join(" / "))
    })?;
    typst_pdf::pdf(&doc, &typst_pdf::PdfOptions::default()).map_err(|errs| {
        let msgs: Vec<String> = errs.iter().take(3).map(|e| e.message.to_string()).collect();
        anyhow!("PDF 저장 실패: {}", msgs.join(" / "))
    })
}
