//! ffmpeg.exe를 xz로 압축해 vendor/ffmpeg.exe.xz로 만든다 (내장 빌드 준비용).
//!
//!   cargo run --release --example pack_ffmpeg -- <ffmpeg.exe 경로>
//!
//! 경로를 생략하면 winget으로 설치한 Gyan.FFmpeg.Essentials를 찾아 쓴다.

use std::fs::File;
use std::io::{BufReader, BufWriter, Write};
use std::path::{Path, PathBuf};

fn main() -> std::io::Result<()> {
    let src = std::env::args_os().nth(1).map(PathBuf::from).or_else(find_winget_ffmpeg).expect(
        "ffmpeg.exe 경로를 인자로 주세요 (예: cargo run --release --example pack_ffmpeg -- C:\\ffmpeg\\bin\\ffmpeg.exe)",
    );
    let dst = Path::new(env!("CARGO_MANIFEST_DIR")).join("vendor").join("ffmpeg.exe.xz");
    std::fs::create_dir_all(dst.parent().unwrap())?;
    println!("압축 중: {} → {}", src.display(), dst.display());

    let input = BufReader::new(File::open(&src)?);
    let out = BufWriter::new(File::create(&dst)?);
    let mut opts = lzma_rust2::XzOptions::with_preset(9);
    opts.set_block_size(std::num::NonZeroU64::new(1 << 26));
    let threads = std::thread::available_parallelism().map(|n| n.get() as u32).unwrap_or(4);
    let mut w = lzma_rust2::XzWriterMt::new(out, opts, threads)?;
    std::io::copy(&mut { input }, &mut w)?;
    w.finish()?.flush()?;

    let a = std::fs::metadata(&src)?.len();
    let b = std::fs::metadata(&dst)?.len();
    println!("완료: {:.1} MB → {:.1} MB ({:.0}%)", a as f64 / 1e6, b as f64 / 1e6, b as f64 * 100.0 / a as f64);
    Ok(())
}

fn find_winget_ffmpeg() -> Option<PathBuf> {
    let base = PathBuf::from(std::env::var_os("LOCALAPPDATA")?).join(r"Microsoft\WinGet\Packages");
    for e in std::fs::read_dir(base).ok()?.flatten() {
        if e.file_name().to_string_lossy().starts_with("Gyan.FFmpeg.Essentials") {
            for sub in std::fs::read_dir(e.path()).ok()?.flatten() {
                let p = sub.path().join("bin").join("ffmpeg.exe");
                if p.is_file() {
                    return Some(p);
                }
            }
        }
    }
    None
}
