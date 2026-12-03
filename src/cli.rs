//! 명령줄 모드. 인자 없이 실행하면 GUI, 인자가 있으면 여기서 처리한다.

use std::ffi::OsString;
use std::io::Write;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::AtomicBool;

use crate::convert::{self, Ctx, Options};
use crate::ffmpeg;
use crate::formats::{Category, Format};

pub enum Mode {
    /// GUI 실행 (미리 담아둘 파일 목록)
    Gui(Vec<PathBuf>),
    Cli(Command),
}

pub enum Command {
    Help,
    List,
    Info(Vec<PathBuf>),
    Convert {
        inputs: Vec<PathBuf>,
        to: Option<Format>,
        /// `fconv a.webp b.png` 처럼 출력 파일을 직접 준 경우
        output_file: Option<PathBuf>,
        out_dir: Option<PathBuf>,
        opts: Options,
    },
    Error(String),
}

const HELP: &str = "\
fconv — 가벼운 파일 변환기

사용법:
  fconv                                  창(GUI)으로 실행
  fconv <파일...>                         파일을 담은 채로 창 열기
  fconv <파일...> -t <형식> [옵션]        변환
  fconv <입력 파일> <출력 파일>             확장자를 보고 변환 (예: fconv a.webp a.png)
  fconv --info <파일...>                  이 파일을 무엇으로 바꿀 수 있는지 보기
  fconv --list                            지원하는 모든 변환 보기

옵션:
  -t, --to <형식>       출력 형식 (png, jpg, mp3, mp4, pdf, docx, xlsx, srt, zip, 7z ...)
  -o, --out <폴더>      저장할 폴더 (기본: 원본과 같은 폴더)
  -q, --quality <1-100> 화질/음질 (기본 85)
  -y, --overwrite       같은 이름의 파일이 있으면 덮어쓰기
  -h, --help            도움말

예:
  fconv 사진.heic -t jpg
  fconv *.wav -t mp3 -q 95 -o 변환됨
  fconv 영상.mov 영상.mp4
  fconv 보고서.hwp -t docx
  fconv 표.xls -t xlsx
  fconv 자막.smi -t srt
  fconv 묶음.egg -t zip
";

pub fn parse(args: Vec<OsString>) -> Mode {
    if args.is_empty() {
        return Mode::Gui(vec![]);
    }
    let mut inputs: Vec<PathBuf> = Vec::new();
    let mut to = None;
    let mut out_dir = None;
    let mut opts = Options::default();
    let mut info = false;
    let mut gui = false;
    let mut it = args.into_iter();
    let err = |m: String| Mode::Cli(Command::Error(m));

    while let Some(a) = it.next() {
        let s = a.to_string_lossy().to_string();
        match s.as_str() {
            "-h" | "--help" | "/?" => return Mode::Cli(Command::Help),
            "--list" | "-l" => return Mode::Cli(Command::List),
            "--info" | "-i" => info = true,
            "--gui" => gui = true,
            "-y" | "--overwrite" => opts.overwrite = true,
            "-t" | "--to" => {
                let Some(v) = it.next() else { return err("-t 뒤에 형식을 적어주세요".into()) };
                match Format::from_ext(&v.to_string_lossy()) {
                    Some(f) => to = Some(f),
                    None => return err(format!("모르는 형식: {}", v.to_string_lossy())),
                }
            }
            "-o" | "--out" => {
                let Some(v) = it.next() else { return err("-o 뒤에 폴더를 적어주세요".into()) };
                out_dir = Some(PathBuf::from(v));
            }
            "-q" | "--quality" => {
                let v = it.next().map(|v| v.to_string_lossy().to_string()).unwrap_or_default();
                match v.parse::<u8>() {
                    Ok(q @ 1..=100) => opts.quality = q,
                    _ => return err("-q는 1~100 사이 숫자여야 합니다".into()),
                }
            }
            _ if s.starts_with('-') && s.len() > 1 && !PathBuf::from(&a).exists() => {
                return err(format!("모르는 옵션: {s}  (도움말: fconv -h)"));
            }
            _ => inputs.extend(expand(a)),
        }
    }

    if info {
        return Mode::Cli(Command::Info(inputs));
    }
    // 출력 형식 없이 파일만 주면 → 그 파일들을 담은 채 GUI (탐색기에서 exe에 끌어다 놓기)
    let mut output_file = None;
    if to.is_none() && inputs.len() == 2 && !inputs[1].exists() {
        if let Some(f) = Format::from_path(&inputs[1]) {
            to = Some(f);
            output_file = inputs.pop();
        }
    }
    if gui || (to.is_none() && !inputs.is_empty()) {
        return Mode::Gui(inputs);
    }
    if inputs.is_empty() {
        return err("변환할 파일을 적어주세요  (도움말: fconv -h)".into());
    }
    Mode::Cli(Command::Convert { inputs, to, output_file, out_dir, opts })
}

/// PowerShell/cmd는 *.png를 펼쳐주지 않으므로 간단한 와일드카드를 직접 처리한다.
fn expand(arg: OsString) -> Vec<PathBuf> {
    let p = PathBuf::from(&arg);
    let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    if !name.contains('*') && !name.contains('?') {
        return vec![p];
    }
    let dir = p.parent().filter(|d| !d.as_os_str().is_empty()).map(PathBuf::from).unwrap_or_else(|| ".".into());
    let mut found: Vec<PathBuf> = std::fs::read_dir(&dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter(|e| wildcard(&name.to_lowercase(), &e.file_name().to_string_lossy().to_lowercase()))
        .map(|e| e.path())
        .filter(|p| p.is_file())
        .collect();
    found.sort();
    if found.is_empty() { vec![p] } else { found }
}

fn wildcard(pat: &str, s: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pat.chars().collect(), s.chars().collect());
    fn go(p: &[char], t: &[char]) -> bool {
        match p.first() {
            None => t.is_empty(),
            Some('*') => (0..=t.len()).any(|i| go(&p[1..], &t[i..])),
            Some('?') => !t.is_empty() && go(&p[1..], &t[1..]),
            Some(c) => t.first() == Some(c) && go(&p[1..], &t[1..]),
        }
    }
    go(&p, &t)
}

pub fn run(cmd: Command) -> ExitCode {
    match cmd {
        Command::Help => {
            print!("{HELP}");
            ExitCode::SUCCESS
        }
        Command::Error(m) => {
            eprintln!("오류: {m}");
            ExitCode::from(2)
        }
        Command::List => {
            println!("{}\n", ffmpeg::describe());
            for cat in Category::ALL {
                println!("[{}]", cat.label());
                for f in Format::ALL.iter().filter(|f| f.category() == cat) {
                    let t = f.targets();
                    if t.is_empty() {
                        continue;
                    }
                    let names: Vec<_> = t.iter().map(|t| t.name()).collect();
                    let mark = if f.needs_ffmpeg() { " *" } else { "" };
                    println!("  {:<9} → {}{mark}", f.name(), names.join(", "));
                }
                println!();
            }
            println!("* 표시는 ffmpeg가 필요합니다");
            println!("문서 변환은 프로그램 안의 조판 엔진으로 처리합니다 (Word·Edge 등 다른 프로그램 불필요)");
            println!("RAR·ALZ·EGG는 풀기만 합니다 (다른 압축 형식으로 바꾸기)");
            ExitCode::SUCCESS
        }
        Command::Info(files) => {
            for f in files {
                match Format::from_path(&f) {
                    Some(fmt) => {
                        let names: Vec<_> = fmt.targets().iter().map(|t| t.ext()).collect();
                        println!("{}: {} ({}) → {}", f.display(), fmt.name(), fmt.category().label(), names.join(", "));
                    }
                    None => println!("{}: 알 수 없는 형식", f.display()),
                }
            }
            ExitCode::SUCCESS
        }
        Command::Convert { inputs, to, output_file, out_dir, opts } => {
            let to = to.expect("parse에서 보장");
            let cancel = AtomicBool::new(false);
            let total = inputs.len();
            let mut failed = 0;
            for (i, input) in inputs.iter().enumerate() {
                let label = format!("[{}/{}] {}", i + 1, total, input.display());
                let progress = |p: f32| {
                    eprint!("\r{label}  {:>3}%", (p * 100.0) as u32);
                    let _ = std::io::stderr().flush();
                };
                let ctx = Ctx { progress: &progress, cancel: &cancel, opts: &opts };
                let result = match (&output_file, Format::from_path(input)) {
                    (Some(out), Some(from)) => convert::convert(input, from, out, to, &ctx),
                    (Some(_), None) => Err(anyhow::anyhow!("알 수 없는 입력 형식")),
                    (None, _) => convert::convert_file(input, to, out_dir.as_deref(), &ctx),
                };
                match result {
                    Ok(out) => eprintln!("\r{label}  완료 → {}", out.display()),
                    Err(e) => {
                        failed += 1;
                        eprintln!("\r{label}  실패: {e:#}");
                    }
                }
            }
            if failed > 0 {
                eprintln!("\n{total}개 중 {failed}개 실패");
                ExitCode::FAILURE
            } else {
                ExitCode::SUCCESS
            }
        }
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn wildcard() {
        assert!(super::wildcard("*.png", "a.png"));
        assert!(!super::wildcard("*.png", "a.jpg"));
        assert!(super::wildcard("im?.jp*", "img.jpeg"));
    }
}
