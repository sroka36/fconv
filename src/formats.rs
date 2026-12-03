//! 지원하는 파일 형식과 "어떤 형식을 어떤 형식으로 바꿀 수 있는지" 규칙.

use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Category {
    Image,
    Audio,
    Video,
    Document,
    Archive,
    Font,
    Vector,
    Subtitle,
    Sheet,
}

impl Category {
    pub const ALL: [Category; 9] = [
        Category::Image,
        Category::Audio,
        Category::Video,
        Category::Document,
        Category::Sheet,
        Category::Archive,
        Category::Font,
        Category::Vector,
        Category::Subtitle,
    ];

    pub fn label(self) -> &'static str {
        match self {
            Category::Image => "이미지",
            Category::Audio => "오디오",
            Category::Video => "비디오",
            Category::Document => "문서",
            Category::Archive => "압축 파일",
            Category::Font => "글꼴",
            Category::Vector => "벡터",
            Category::Subtitle => "자막",
            Category::Sheet => "표 계산",
        }
    }
}

/// 형식 하나의 정보를 표 한 줄로 모아 둔다: (형식, 확장자, 표시 이름, 분류)
macro_rules! formats {
    ($( $v:ident, $ext:literal, $name:literal, $cat:ident; )*) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
        pub enum Format { $($v),* }

        impl Format {
            pub const ALL: &'static [Format] = &[$(Format::$v),*];

            /// 출력 파일에 붙일 확장자
            pub fn ext(self) -> &'static str {
                match self { $(Format::$v => $ext),* }
            }

            /// 화면에 보여줄 이름
            pub fn name(self) -> &'static str {
                match self { $(Format::$v => $name),* }
            }

            pub fn category(self) -> Category {
                match self { $(Format::$v => Category::$cat),* }
            }
        }
    };
}

formats! {
    // 이미지 (래스터)
    Png,   "png",   "PNG",   Image;
    Jpg,   "jpg",   "JPG",   Image;
    Webp,  "webp",  "WEBP",  Image;
    Gif,   "gif",   "GIF",   Image;
    Bmp,   "bmp",   "BMP",   Image;
    Ico,   "ico",   "ICO",   Image;
    Tiff,  "tiff",  "TIFF",  Image;
    Tga,   "tga",   "TGA",   Image;
    Avif,  "avif",  "AVIF",  Image;
    Heic,  "heic",  "HEIC",  Image;
    // 벡터
    Svg,   "svg",   "SVG",   Vector;
    Dxf,   "dxf",   "DXF",   Vector;
    Wmf,   "wmf",   "WMF",   Vector;
    Emf,   "emf",   "EMF",   Vector;
    // 오디오
    Mp3,   "mp3",   "MP3",   Audio;
    Wav,   "wav",   "WAV",   Audio;
    Ogg,   "ogg",   "OGG",   Audio;
    Opus,  "opus",  "OPUS",  Audio;
    M4a,   "m4a",   "M4A",   Audio;
    Aac,   "aac",   "AAC",   Audio;
    Flac,  "flac",  "FLAC",  Audio;
    Wma,   "wma",   "WMA",   Audio;
    Aiff,  "aiff",  "AIFF",  Audio;
    Amr,   "amr",   "AMR",   Audio;
    // 비디오
    Mp4,   "mp4",   "MP4",   Video;
    Mov,   "mov",   "MOV",   Video;
    Mkv,   "mkv",   "MKV",   Video;
    Webm,  "webm",  "WEBM",  Video;
    Avi,   "avi",   "AVI",   Video;
    Wmv,   "wmv",   "WMV",   Video;
    Flv,   "flv",   "FLV",   Video;
    ThreeGp, "3gp", "3GP",   Video;
    Ts,    "ts",    "TS",    Video;
    Mpg,   "mpg",   "MPG",   Video;
    // 문서
    Pdf,   "pdf",   "PDF",   Document;
    Epub,  "epub",  "EPUB",  Document;
    Docx,  "docx",  "DOCX",  Document;
    Doc,   "doc",   "DOC",   Document;
    Odt,   "odt",   "ODT",   Document;
    Rtf,   "rtf",   "RTF",   Document;
    Pptx,  "pptx",  "PPTX",  Document;
    Ppt,   "ppt",   "PPT",   Document;
    Hwp,   "hwp",   "HWP",   Document;
    Hwpx,  "hwpx",  "HWPX",  Document;
    Html,  "html",  "HTML",  Document;
    Md,    "md",    "MARKDOWN", Document;
    Txt,   "txt",   "TXT",   Document;
    // 표 계산
    Xlsx,  "xlsx",  "XLSX",  Sheet;
    Xls,   "xls",   "XLS",   Sheet;
    Ods,   "ods",   "ODS",   Sheet;
    Csv,   "csv",   "CSV",   Sheet;
    // 압축
    Zip,   "zip",   "ZIP",   Archive;
    SevenZ, "7z",   "7Z",    Archive;
    Tar,   "tar",   "TAR",   Archive;
    TarGz, "tar.gz", "TAR.GZ", Archive;
    TarXz, "tar.xz", "TAR.XZ", Archive;
    Rar,   "rar",   "RAR",   Archive;
    Alz,   "alz",   "ALZ",   Archive;
    Egg,   "egg",   "EGG",   Archive;
    // 글꼴
    Ttf,   "ttf",   "TTF",   Font;
    Otf,   "otf",   "OTF",   Font;
    Woff,  "woff",  "WOFF",  Font;
    Woff2, "woff2", "WOFF2", Font;
    // 자막
    Smi,   "smi",   "SMI",   Subtitle;
    Srt,   "srt",   "SRT",   Subtitle;
    Vtt,   "vtt",   "VTT",   Subtitle;
    Ass,   "ass",   "ASS",   Subtitle;
}

use Format::*;

impl Format {
    /// 확장자(또는 "webp" 같은 이름)로 형식을 찾는다.
    pub fn from_ext(ext: &str) -> Option<Format> {
        let e = ext.trim_start_matches('.').to_ascii_lowercase();
        Some(match e.as_str() {
            "jpeg" | "jpe" | "jfif" => Jpg,
            "tif" => Tiff,
            "heif" => Heic,
            "svgz" => Svg,
            "markdown" => Md,
            "htm" | "xhtml" => Html,
            "tgz" => TarGz,
            "txz" => TarXz,
            "targz" => TarGz,
            "tarxz" => TarXz,
            "m4v" => Mp4,
            "text" => Txt,
            "emz" => Emf,
            "wmz" => Wmf,
            // 매크로 포함·서식 파일·슬라이드 쇼 파일은 안의 구조가 같다
            "docm" | "dotx" | "dotm" => Docx,
            "dot" => Doc,
            "pptm" | "ppsx" | "ppsm" | "potx" | "potm" => Pptx,
            "pps" | "pot" => Ppt,
            "hwt" => Hwp,
            "sami" => Smi,
            "xlsm" | "xltx" | "xltm" => Xlsx,
            "xlt" => Xls,
            "tsv" | "tab" => Csv,
            "ssa" => Ass,
            "webvtt" => Vtt,
            "aif" | "aifc" => Aiff,
            "3g2" => ThreeGp,
            "mts" | "m2ts" | "m2t" => Ts,
            "mpeg" | "vob" | "m2v" => Mpg,
            _ => return Format::ALL.iter().copied().find(|f| f.ext() == e),
        })
    }

    /// 파일 이름으로 형식을 추정한다 (".tar.gz" 같은 이중 확장자 처리).
    pub fn from_path(path: &Path) -> Option<Format> {
        let name = path.file_name()?.to_string_lossy().to_ascii_lowercase();
        if name.ends_with(".tar.gz") {
            return Some(TarGz);
        }
        if name.ends_with(".tar.xz") {
            return Some(TarXz);
        }
        Format::from_ext(path.extension()?.to_str()?)
    }

    /// ffmpeg가 있어야만 처리할 수 있는 형식인가?
    pub fn needs_ffmpeg(self) -> bool {
        matches!(self.category(), Category::Audio | Category::Video) || matches!(self, Avif | Heic)
    }

    /// 출력 형식으로 쓸 수 있는가? (HEIC, WMA, DOC 등은 읽기만 지원)
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn writable(self) -> bool {
        !matches!(self, Heic | Wma | Aiff | Amr | Wmv | Flv | ThreeGp | Ts | Mpg | Md | Doc | Odt | Rtf | Ppt | Pptx | Hwp | Hwpx | Wmf | Emf | Rar | Alz | Egg | Xls | Ods)
    }

    /// 이 형식을 무엇으로 바꿀 수 있는지.
    pub fn targets(self) -> Vec<Format> {
        const RASTER_OUT: [Format; 9] = [Png, Jpg, Webp, Avif, Gif, Bmp, Ico, Tiff, Tga];
        // 문서를 그림으로 바꿀 때 쓸 형식 (여러 쪽이면 쪽마다 한 장)
        const PAGE_OUT: [Format; 4] = [Png, Jpg, Webp, Tiff];
        let v: Vec<Format> = match self.category() {
            Category::Image => RASTER_OUT.iter().copied().chain([Svg, Dxf, Pdf]).collect(),
            Category::Vector => match self {
                Svg => RASTER_OUT.iter().copied().chain([Pdf]).collect(),
                // 옛 Windows 그림: SVG로 옮긴 뒤 그 SVG를 그리거나 PDF로
                Wmf | Emf => [Svg, Pdf].into_iter().chain(RASTER_OUT).collect(),
                _ => vec![],
            },
            Category::Audio => vec![Mp3, Wav, Ogg, Opus, M4a, Aac, Flac],
            Category::Video => vec![Mp4, Mov, Mkv, Webm, Avi, Gif, Mp3, Wav, Ogg, M4a, Aac, Flac],
            Category::Document => match self {
                Pdf => PAGE_OUT.iter().copied().chain([Epub, Txt]).collect(),
                // 나머지 문서는 모두 프로그램 안의 조판 엔진(Typst)으로 PDF를 만들고,
                // 그림은 그 PDF를 쪽마다 그려서 만든다
                // Word(DOCX)로 저장: 같은 문서 모델을 Word XML로 쓴다 (슬라이드는 제외)
                Epub | Doc | Docx | Odt | Rtf | Ppt | Pptx | Hwp | Hwpx | Html => {
                    let docx = (!matches!(self, Docx | Ppt | Pptx)).then_some(Docx);
                    [Pdf].into_iter().chain(docx).chain(PAGE_OUT).chain([Txt]).collect()
                }
                Md => [Html, Pdf, Docx].into_iter().chain(PAGE_OUT).chain([Txt]).collect(),
                Txt => [Pdf, Docx].into_iter().chain(PAGE_OUT).collect(),
                _ => vec![],
            },
            Category::Archive => vec![Zip, SevenZ, Tar, TarGz, TarXz],
            Category::Subtitle => vec![Smi, Srt, Vtt, Ass],
            // 표 계산: 조판해서 PDF·그림으로, 보이는 글자 그대로 CSV·HTML로, 다른 형식은 XLSX로
            Category::Sheet => match self {
                Xlsx => [Pdf].into_iter().chain(PAGE_OUT).chain([Csv, Html]).collect(),
                Csv => [Xlsx, Pdf].into_iter().chain(PAGE_OUT).chain([Html]).collect(),
                _ => [Xlsx, Pdf].into_iter().chain(PAGE_OUT).chain([Csv, Html]).collect(),
            },
            // TTF(glyf)와 OTF(CFF)는 윤곽선 방식이 달라 서로 바꾸지 않는다.
            // WOFF/WOFF2를 풀 때만 원래 방식(TTF 또는 OTF)으로 되돌린다.
            Category::Font => match self {
                Ttf | Otf => vec![Woff, Woff2],
                _ => vec![Ttf, Otf, Woff, Woff2],
            },
        };
        v.into_iter().filter(|t| *t != self).collect()
    }

    pub fn can_convert(self, to: Format) -> bool {
        self.targets().contains(&to)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ext_roundtrip() {
        for &f in Format::ALL {
            assert_eq!(Format::from_ext(f.ext()), Some(f), "{f:?}");
        }
        assert_eq!(Format::from_path(Path::new("a/b.TAR.GZ")), Some(TarGz));
        assert_eq!(Format::from_path(Path::new("x.jpeg")), Some(Jpg));
    }

    #[test]
    fn targets_are_writable() {
        for &f in Format::ALL {
            for t in f.targets() {
                assert!(t.writable(), "{f:?} -> {t:?}");
            }
        }
    }
}
