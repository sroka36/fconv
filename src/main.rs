//! fconv — 가벼운 파일 변환기. 인자 없이 실행하면 창(GUI), 인자를 주면 명령줄(CLI).

mod cli;
mod convert;
mod ffmpeg;
mod formats;
mod gui;

use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    match cli::parse(args) {
        cli::Mode::Cli(cmd) => cli::run(cmd),
        cli::Mode::Gui(files) => {
            hide_own_console();
            match gui::run(files) {
                Ok(()) => ExitCode::SUCCESS,
                Err(e) => {
                    eprintln!("GUI 실행 실패: {e}");
                    ExitCode::FAILURE
                }
            }
        }
    }
}

/// 탐색기에서 더블클릭하면 Windows가 콘솔 창을 하나 만들어 준다.
/// 그 콘솔을 쓰는 프로세스가 나 혼자뿐이면(=터미널에서 실행한 게 아니면) 창을 닫는다.
/// 터미널에서 실행했다면 터미널을 그대로 둔다.
fn hide_own_console() {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Console::{FreeConsole, GetConsoleProcessList};
        let mut pids = [0u32; 2];
        if GetConsoleProcessList(pids.as_mut_ptr(), 2) == 1 {
            FreeConsole();
        }
    }
}
