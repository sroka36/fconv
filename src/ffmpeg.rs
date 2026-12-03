//! ffmpeg 찾기 · (내장판이면) 풀어놓기 · 진행률을 읽으며 실행하기.

use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context, Result, bail};

#[cfg(feature = "bundled-ffmpeg")]
static BUNDLED_XZ: &[u8] = include_bytes!(concat!(env!("CARGO_MANIFEST_DIR"), "/vendor/ffmpeg.exe.xz"));

static FFMPEG: OnceLock<Option<PathBuf>> = OnceLock::new();

const EXE: &str = if cfg!(windows) { "ffmpeg.exe" } else { "ffmpeg" };

/// 사용할 ffmpeg 경로. 찾는 순서:
/// 1) 환경변수 FCONV_FFMPEG  2) 프로그램 옆의 ffmpeg  3) 내장판(첫 실행 때 풀어놓음)  4) PATH
pub fn path() -> Option<&'static Path> {
    FFMPEG.get_or_init(locate).as_deref()
}

pub fn available() -> bool {
    path().is_some()
}

/// 어디서 찾은 ffmpeg인지 사람이 읽을 설명
pub fn describe() -> String {
    match path() {
        None => "ffmpeg 없음 — 오디오·비디오·AVIF·HEIC 변환 불가".into(),
        Some(p) => {
            if cfg!(feature = "bundled-ffmpeg") && p.starts_with(cache_dir()) {
                "ffmpeg: 내장판".into()
            } else {
                format!("ffmpeg: {}", p.display())
            }
        }
    }
}

fn locate() -> Option<PathBuf> {
    if let Some(p) = std::env::var_os("FCONV_FFMPEG").map(PathBuf::from) {
        if p.is_file() {
            return Some(p);
        }
    }
    if let Some(dir) = std::env::current_exe().ok().and_then(|e| e.parent().map(Path::to_path_buf)) {
        let p = dir.join(EXE);
        if p.is_file() {
            return Some(p);
        }
    }
    #[cfg(feature = "bundled-ffmpeg")]
    match extract_bundled() {
        Ok(p) => return Some(p),
        Err(e) => eprintln!("내장 ffmpeg 풀기 실패: {e:#}"),
    }
    let path_var = std::env::var_os("PATH")?;
    std::env::split_paths(&path_var)
        .map(|d| d.join(EXE))
        .find(|p| p.is_file())
}

fn cache_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .or_else(|| std::env::var_os("XDG_CACHE_HOME"))
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    base.join("fconv")
}

/// 내장된 xz 압축 ffmpeg를 %LOCALAPPDATA%\fconv\ 에 한 번만 풀어놓는다.
/// 파일 이름에 내용 해시를 넣어서, 버전이 바뀌면 새로 푼다.
#[cfg(feature = "bundled-ffmpeg")]
fn extract_bundled() -> Result<PathBuf> {
    // FNV-1a 해시 (외부 의존성 없이 충분)
    let mut h: u64 = 0xcbf29ce484222325;
    for b in BUNDLED_XZ {
        h = (h ^ *b as u64).wrapping_mul(0x100000001b3);
    }
    let dir = cache_dir();
    let target = dir.join(format!("ffmpeg-{h:016x}.exe"));
    if target.is_file() {
        return Ok(target);
    }
    std::fs::create_dir_all(&dir)?;
    // 다른 fconv 프로세스와 겹치지 않게 임시 이름으로 푼 뒤 이름을 바꾼다
    let tmp = dir.join(format!("ffmpeg-{h:016x}.{}.part", std::process::id()));
    {
        let mut reader = lzma_rust2::XzReader::new(BUNDLED_XZ, false);
        let mut out = std::io::BufWriter::new(std::fs::File::create(&tmp)?);
        std::io::copy(&mut reader, &mut out)?;
        std::io::Write::flush(&mut out)?;
    }
    if std::fs::rename(&tmp, &target).is_err() {
        let _ = std::fs::remove_file(&tmp);
        if !target.is_file() {
            bail!("ffmpeg를 {}에 쓰지 못했습니다", target.display());
        }
    }
    // 예전 버전 정리
    if let Ok(rd) = std::fs::read_dir(&dir) {
        for e in rd.flatten() {
            let p = e.path();
            let name = e.file_name().to_string_lossy().to_string();
            if p != target && name.starts_with("ffmpeg-") && name.ends_with(".exe") {
                let _ = std::fs::remove_file(p);
            }
        }
    }
    Ok(target)
}

/// 콘솔 창이 깜빡이지 않도록 설정한 ffmpeg 명령
pub fn command() -> Result<Command> {
    let p = path().context("ffmpeg를 찾을 수 없습니다 (오디오·비디오·AVIF·HEIC 변환에 필요)")?;
    let mut cmd = Command::new(p);
    cmd.args(["-hide_banner", "-nostdin", "-y"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    Ok(cmd)
}

/// ffmpeg를 실행하면서 진행률(0.0~1.0)을 알려준다. cancel이 켜지면 중단한다.
/// `args`에는 입력/출력을 포함한 나머지 인자를 넣는다.
pub fn run(args: &[std::ffi::OsString], progress: &dyn Fn(f32), cancel: &AtomicBool) -> Result<()> {
    let mut cmd = command()?;
    cmd.args(["-progress", "pipe:1", "-nostats", "-loglevel", "info"])
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd.spawn().context("ffmpeg 실행 실패")?;

    // stderr: 전체 길이(Duration)를 찾고, 오류 메시지를 모아둔다
    let stderr = child.stderr.take().unwrap();
    let duration = std::sync::Arc::new(std::sync::Mutex::new(None::<f64>));
    let dur2 = duration.clone();
    let err_thread = std::thread::spawn(move || {
        let mut tail: Vec<String> = Vec::new();
        for line in BufReader::new(stderr).lines().map_while(Result::ok) {
            if let Some(d) = parse_duration(&line) {
                let mut g = dur2.lock().unwrap();
                if g.is_none() {
                    *g = Some(d);
                }
            }
            tail.push(line);
            if tail.len() > 12 {
                tail.remove(0);
            }
        }
        tail
    });

    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    loop {
        if cancel.load(Ordering::Relaxed) {
            kill(&mut child);
            bail!("취소됨");
        }
        line.clear();
        if reader.read_line(&mut line)? == 0 {
            break;
        }
        // out_time_us=12345678 (마이크로초)
        if let Some(v) = line.trim().strip_prefix("out_time_us=") {
            if let (Ok(us), Some(total)) = (v.parse::<f64>(), *duration.lock().unwrap()) {
                if total > 0.0 {
                    progress((us / 1e6 / total).clamp(0.0, 1.0) as f32);
                }
            }
        }
    }
    let status = child.wait()?;
    let tail = err_thread.join().unwrap_or_default();
    if !status.success() {
        let msg = tail
            .iter()
            .rev()
            .find(|l| !l.trim().is_empty() && !l.starts_with("  "))
            .cloned()
            .unwrap_or_default();
        bail!("ffmpeg 오류: {msg}");
    }
    progress(1.0);
    Ok(())
}

fn kill(child: &mut Child) {
    let _ = child.kill();
    let _ = child.wait();
    // 남은 출력은 버린다
    if let Some(mut s) = child.stdout.take() {
        let _ = s.read_to_end(&mut Vec::new());
    }
}

/// "  Duration: 00:01:02.50, start: ..." → 62.5
fn parse_duration(line: &str) -> Option<f64> {
    let rest = line.trim_start().strip_prefix("Duration:")?.trim_start();
    let t = rest.split(',').next()?.trim();
    let mut parts = t.split(':');
    let h: f64 = parts.next()?.parse().ok()?;
    let m: f64 = parts.next()?.parse().ok()?;
    let s: f64 = parts.next()?.parse().ok()?;
    Some(h * 3600.0 + m * 60.0 + s)
}

#[cfg(test)]
mod tests {
    #[test]
    fn duration() {
        assert_eq!(super::parse_duration("  Duration: 00:01:02.50, start: 0"), Some(62.5));
        assert_eq!(super::parse_duration("  Duration: N/A, bitrate"), None);
    }
}
