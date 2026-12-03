//! egui로 만든 창. 파일을 끌어다 놓고 → 형식을 고르고 → 변환.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use eframe::egui::{self, Color32, RichText};

use crate::convert::{self, Ctx, Options};
use crate::ffmpeg;
use crate::formats::{Category, Format};

pub fn run(files: Vec<PathBuf>) -> Result<(), String> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("파일 변환기")
            .with_inner_size([820.0, 580.0])
            .with_min_inner_size([560.0, 400.0])
            .with_drag_and_drop(true),
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    eframe::run_native(
        "fconv",
        options,
        Box::new(move |cc| {
            setup_fonts(&cc.egui_ctx);
            let mut app = App::new(cc.egui_ctx.clone());
            app.add_files(files);
            app.selftest_begin();
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| e.to_string())
}

/// egui 기본 글꼴에는 한글이 없으므로 Windows의 '맑은 고딕'을 불러온다.
/// (글꼴을 exe에 넣지 않으니 용량이 늘지 않는다)
fn setup_fonts(ctx: &egui::Context) {
    let candidates = [
        r"C:\Windows\Fonts\malgun.ttf",
        "/System/Library/Fonts/AppleSDGothicNeo.ttc",
        "/usr/share/fonts/truetype/nanum/NanumGothic.ttf",
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    ];
    for path in candidates {
        if let Ok(bytes) = std::fs::read(path) {
            ctx.add_font(egui::epaint::text::FontInsert::new(
                "korean",
                egui::FontData::from_owned(bytes),
                vec![
                    egui::epaint::text::InsertFontFamily {
                        family: egui::FontFamily::Proportional,
                        priority: egui::epaint::text::FontPriority::Highest,
                    },
                    egui::epaint::text::InsertFontFamily {
                        family: egui::FontFamily::Monospace,
                        priority: egui::epaint::text::FontPriority::Lowest,
                    },
                ],
            ));
            break;
        }
    }
}

#[derive(Clone, Debug)]
enum Status {
    Ready,
    Queued,
    Running(f32),
    Done(PathBuf),
    Failed(String),
}

struct Job {
    path: PathBuf,
    from: Format,
    to: Option<Format>,
    status: Arc<Mutex<Status>>,
}

struct Task {
    path: PathBuf,
    to: Format,
    status: Arc<Mutex<Status>>,
}

struct App {
    egui: egui::Context,
    jobs: Vec<Job>,
    opts: Options,
    out_dir: Option<PathBuf>,
    queue: Arc<Mutex<VecDeque<Task>>>,
    active_workers: Arc<AtomicUsize>,
    cancel: Arc<AtomicBool>,
    ffmpeg_status: Arc<Mutex<Option<String>>>,
    message: Option<String>,
    /// 디버그 빌드 자체 점검: FCONV_SELFTEST_TO=형식 이면 모두 변환하고 결과를 출력한 뒤 닫는다
    selftest: bool,
}

impl App {
    fn new(egui: egui::Context) -> Self {
        // 내장 ffmpeg는 처음 실행할 때 푸는 데 1~2초 걸리므로 뒤에서 미리 준비한다
        let ffmpeg_status = Arc::new(Mutex::new(None));
        let st = ffmpeg_status.clone();
        let ctx2 = egui.clone();
        std::thread::spawn(move || {
            let d = ffmpeg::describe();
            *st.lock().unwrap() = Some(d);
            ctx2.request_repaint();
        });
        Self {
            egui,
            jobs: Vec::new(),
            opts: Options::default(),
            out_dir: None,
            queue: Arc::new(Mutex::new(VecDeque::new())),
            active_workers: Arc::new(AtomicUsize::new(0)),
            cancel: Arc::new(AtomicBool::new(false)),
            ffmpeg_status,
            message: None,
            selftest: false,
        }
    }

    fn add_files(&mut self, files: Vec<PathBuf>) {
        let mut skipped = Vec::new();
        for path in files {
            if path.is_dir() {
                // 폴더를 놓으면 안의 파일들(한 단계)만 담는다
                if let Ok(rd) = std::fs::read_dir(&path) {
                    let mut inner: Vec<PathBuf> = rd.flatten().map(|e| e.path()).filter(|p| p.is_file()).collect();
                    inner.sort();
                    self.add_files(inner);
                }
                continue;
            }
            if self.jobs.iter().any(|j| j.path == path) {
                continue;
            }
            match Format::from_path(&path) {
                Some(from) if !from.targets().is_empty() => {
                    // 같은 형식의 파일이 이미 있으면 그 파일의 출력 형식을 따라간다
                    let to = self.jobs.iter().rev().find(|j| j.from == from).and_then(|j| j.to);
                    self.jobs.push(Job { path, from, to, status: Arc::new(Mutex::new(Status::Ready)) });
                }
                _ => skipped.push(path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default()),
            }
        }
        self.message = if skipped.is_empty() {
            None
        } else {
            Some(format!("지원하지 않는 파일 {}개 제외: {}", skipped.len(), skipped.join(", ")))
        };
    }

    fn selftest_begin(&mut self) {
        #[cfg(debug_assertions)]
        if let Some(to) = std::env::var("FCONV_SELFTEST_TO").ok().and_then(|v| Format::from_ext(&v)) {
            for j in &mut self.jobs {
                if j.from.can_convert(to) {
                    j.to = Some(to);
                }
            }
            self.selftest = true;
            self.start();
        }
    }

    fn busy(&self) -> bool {
        self.active_workers.load(Ordering::SeqCst) > 0
    }

    fn start(&mut self) {
        self.cancel.store(false, Ordering::SeqCst);
        let mut q = self.queue.lock().unwrap();
        for job in &self.jobs {
            let Some(to) = job.to else { continue };
            let mut st = job.status.lock().unwrap();
            if matches!(*st, Status::Ready | Status::Failed(_)) {
                *st = Status::Queued;
                q.push_back(Task { path: job.path.clone(), to, status: job.status.clone() });
            }
        }
        let n_tasks = q.len();
        drop(q);
        if n_tasks == 0 {
            self.message = Some("변환할 파일이 없습니다. 출력 형식을 골라 주세요.".into());
            return;
        }
        // 이미지 여러 장은 동시에, 동영상은 ffmpeg가 알아서 여러 코어를 쓴다
        let cores = std::thread::available_parallelism().map(|n| n.get()).unwrap_or(2);
        let workers = n_tasks.min(cores.clamp(1, 4)).saturating_sub(self.active_workers.load(Ordering::SeqCst));
        for _ in 0..workers {
            self.active_workers.fetch_add(1, Ordering::SeqCst);
            let queue = self.queue.clone();
            let active = self.active_workers.clone();
            let cancel = self.cancel.clone();
            let opts = self.opts.clone();
            let out_dir = self.out_dir.clone();
            let ctx = self.egui.clone();
            std::thread::spawn(move || {
                loop {
                    let Some(task) = queue.lock().unwrap().pop_front() else { break };
                    *task.status.lock().unwrap() = Status::Running(0.0);
                    ctx.request_repaint();
                    let st = task.status.clone();
                    let ctx2 = ctx.clone();
                    let progress = move |p: f32| {
                        *st.lock().unwrap() = Status::Running(p);
                        ctx2.request_repaint();
                    };
                    let c = Ctx { progress: &progress, cancel: &cancel, opts: &opts };
                    // 변환기 안에서 panic이 나도 작업 스레드가 죽지 않고 '실패'로 표시되게 한다
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        convert::convert_file(&task.path, task.to, out_dir.as_deref(), &c)
                    }))
                    .unwrap_or_else(|_| Err(anyhow::anyhow!("변환 중 내부 오류가 발생했습니다")));
                    *task.status.lock().unwrap() = match result {
                        Ok(out) => Status::Done(out),
                        Err(e) => Status::Failed(format!("{e:#}")),
                    };
                    ctx.request_repaint();
                }
                active.fetch_sub(1, Ordering::SeqCst);
                ctx.request_repaint();
            });
        }
    }

    fn cancel_all(&mut self) {
        self.cancel.store(true, Ordering::SeqCst);
        let mut q = self.queue.lock().unwrap();
        for t in q.drain(..) {
            *t.status.lock().unwrap() = Status::Ready;
        }
    }

    fn pick_files(&mut self) {
        if let Some(files) = rfd::FileDialog::new().set_title("변환할 파일 선택").pick_files() {
            self.add_files(files);
        }
    }
}

impl eframe::App for App {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        // 끌어다 놓은 파일 받기
        let dropped: Vec<PathBuf> = ui.input(|i| i.raw.dropped_files.iter().map(|f| f.path().to_path_buf()).collect());
        if !dropped.is_empty() {
            self.add_files(dropped);
        }
        let hovering = ui.input(|i| !i.raw.hovered_files.is_empty());
        let busy = self.busy();
        if self.selftest && !busy {
            for j in &self.jobs {
                eprintln!("SELFTEST {} -> {:?}: {:?}", j.path.display(), j.to, *j.status.lock().unwrap());
            }
            ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
            self.selftest = false;
        }

        egui::Panel::top("top").show(ui, |ui| {
            ui.add_space(6.0);
            ui.horizontal(|ui| {
                ui.heading(RichText::new("파일 변환기").strong());
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    let s = self.ffmpeg_status.lock().unwrap().clone();
                    let (text, color, hover) = match s {
                        None => ("ffmpeg 준비 중…".to_string(), ui.visuals().weak_text_color(), String::new()),
                        Some(s) if s.starts_with("ffmpeg 없음") => {
                            ("ffmpeg 없음: 오디오·비디오 변환 불가".to_string(), Color32::from_rgb(200, 120, 0), s)
                        }
                        Some(s) => ("ffmpeg 사용 가능".to_string(), Color32::from_rgb(46, 160, 67), s),
                    };
                    let r = ui.label(RichText::new(text).small().color(color));
                    if !hover.is_empty() {
                        r.on_hover_text(hover);
                    }
                });
            });
            ui.add_space(4.0);
        });

        egui::Panel::bottom("bottom").show(ui, |ui| {
            ui.add_space(6.0);
            ui.horizontal_wrapped(|ui| {
                ui.label("화질");
                ui.add(egui::Slider::new(&mut self.opts.quality, 1..=100))
                    .on_hover_text("JPG·WEBP·AVIF 화질, MP3·AAC 음질(85≈192kbps), 동영상 화질에 쓰입니다.\n100이면 WEBP는 무손실로 저장합니다.");
                ui.separator();
                ui.label("저장 위치");
                let label = match &self.out_dir {
                    None => "원본과 같은 폴더".to_string(),
                    Some(d) => short(d, 32),
                };
                if ui.button(label).on_hover_text("클릭해서 저장할 폴더 선택").clicked() {
                    if let Some(d) = rfd::FileDialog::new().pick_folder() {
                        self.out_dir = Some(d);
                    }
                }
                if self.out_dir.is_some() && ui.small_button("×").on_hover_text("원본과 같은 폴더로").clicked() {
                    self.out_dir = None;
                }
                ui.separator();
                ui.checkbox(&mut self.opts.overwrite, "덮어쓰기");
            });
            ui.add_space(4.0);
            ui.horizontal(|ui| {
                if ui.add_enabled(!busy, egui::Button::new("＋ 파일 추가")).clicked() {
                    self.pick_files();
                }
                if ui.add_enabled(!busy && !self.jobs.is_empty(), egui::Button::new("목록 비우기")).clicked() {
                    self.jobs.clear();
                    self.message = None;
                }
                if !self.jobs.is_empty() {
                    bulk_target_menu(ui, &mut self.jobs, busy);
                }
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    if busy {
                        if ui.button("취소").clicked() {
                            self.cancel_all();
                        }
                        ui.spinner();
                    } else {
                        let ready = self.jobs.iter().any(|j| {
                            j.to.is_some() && matches!(*j.status.lock().unwrap(), Status::Ready | Status::Failed(_))
                        });
                        let btn = egui::Button::new(RichText::new("  변환 시작  ").strong())
                            .fill(Color32::from_rgb(220, 70, 60));
                        if ui.add_enabled(ready, btn).clicked() {
                            self.start();
                        }
                    }
                });
            });
            if let Some(m) = &self.message {
                ui.label(RichText::new(m).small().color(Color32::from_rgb(200, 120, 0)));
            }
            ui.add_space(6.0);
        });

        egui::CentralPanel::default_margins().show(ui, |ui| {
            if self.jobs.is_empty() {
                empty_view(ui, &mut || self.pick_files());
            } else {
                job_list(ui, &mut self.jobs, busy);
            }
            if hovering {
                let rect = ui.max_rect();
                ui.painter().rect_filled(rect, 8.0, Color32::from_rgba_unmultiplied(220, 70, 60, 40));
                ui.painter().text(
                    rect.center(),
                    egui::Align2::CENTER_CENTER,
                    "여기에 놓으세요",
                    egui::FontId::proportional(24.0),
                    Color32::from_rgb(220, 70, 60),
                );
            }
        });
    }
}

fn short(p: &Path, max: usize) -> String {
    let s = p.display().to_string();
    let n = s.chars().count();
    if n <= max { s } else { format!("…{}", s.chars().skip(n - max).collect::<String>()) }
}

fn cat_color(c: Category) -> Color32 {
    match c {
        Category::Image => Color32::from_rgb(66, 133, 244),
        Category::Audio => Color32::from_rgb(156, 39, 176),
        Category::Video => Color32::from_rgb(220, 70, 60),
        Category::Document => Color32::from_rgb(0, 150, 136),
        Category::Archive => Color32::from_rgb(121, 85, 72),
        Category::Font => Color32::from_rgb(255, 152, 0),
        Category::Vector => Color32::from_rgb(76, 175, 80),
        Category::Subtitle => Color32::from_rgb(96, 125, 139),
        Category::Sheet => Color32::from_rgb(33, 115, 70),
    }
}

/// "모두 → [형식]": 목록의 모든 파일에 같은 출력 형식을 한 번에 지정
fn bulk_target_menu(ui: &mut egui::Ui, jobs: &mut [Job], busy: bool) {
    // 목록의 모든 파일이 공통으로 바꿀 수 있는 형식
    let mut common: Vec<Format> = jobs[0].from.targets();
    for j in jobs.iter() {
        let t = j.from.targets();
        common.retain(|f| t.contains(f) || *f == j.from);
    }
    // 같은 형식끼리는 "변환"이 아니므로, 그 파일만 빼고 적용한다
    common.retain(|f| jobs.iter().any(|j| j.from.can_convert(*f)));
    if common.is_empty() {
        return;
    }
    ui.add_enabled_ui(!busy, |ui| {
        egui::ComboBox::from_id_salt("bulk")
            .selected_text("모두 변환…")
            .show_ui(ui, |ui| {
                for f in common {
                    if ui.selectable_label(false, f.name()).clicked() {
                        for j in jobs.iter_mut() {
                            if j.from.can_convert(f) {
                                j.to = Some(f);
                                let mut st = j.status.lock().unwrap();
                                if matches!(*st, Status::Done(_)) {
                                    *st = Status::Ready;
                                }
                            }
                        }
                    }
                }
            });
    });
}

fn job_list(ui: &mut egui::Ui, jobs: &mut Vec<Job>, busy: bool) {
    let mut remove = None;
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        egui::Grid::new("jobs").num_columns(5).spacing([12.0, 10.0]).striped(true).show(ui, |ui| {
            for (i, job) in jobs.iter_mut().enumerate() {
                let cat = job.from.category();
                // 1) 형식 배지
                ui.label(
                    RichText::new(format!(" {} ", job.from.name()))
                        .small()
                        .strong()
                        .color(Color32::WHITE)
                        .background_color(cat_color(cat)),
                );
                // 2) 파일 이름
                let name = job.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
                let size = std::fs::metadata(&job.path).map(|m| m.len()).unwrap_or(0);
                let hover = format!("{}\n{}", job.path.display(), human_size(size));
                ui.label(truncate(&name, 40)).on_hover_text(hover);
                // 3) 출력 형식 고르기
                let status = job.status.lock().unwrap().clone();
                let editable = !busy && !matches!(status, Status::Queued | Status::Running(_));
                ui.add_enabled_ui(editable, |ui| {
                    egui::ComboBox::from_id_salt(("to", i))
                        .width(90.0)
                        .selected_text(job.to.map(|f| f.name()).unwrap_or("형식 선택"))
                        .show_ui(ui, |ui| {
                            let mut last_cat = None;
                            for t in job.from.targets() {
                                if last_cat.is_some() && last_cat != Some(t.category()) {
                                    ui.separator();
                                }
                                last_cat = Some(t.category());
                                let mut text = t.name().to_string();
                                if t.needs_ffmpeg() && !ffmpeg::available() {
                                    text.push_str(" (ffmpeg 필요)");
                                }
                                if ui.selectable_value(&mut job.to, Some(t), text).clicked() {
                                    *job.status.lock().unwrap() = Status::Ready;
                                }
                            }
                        });
                });
                // 4) 상태
                match &status {
                    Status::Ready => {
                        ui.label(RichText::new("대기").weak());
                    }
                    Status::Queued => {
                        ui.label(RichText::new("순서 기다리는 중").weak());
                    }
                    Status::Running(p) => {
                        ui.add(egui::ProgressBar::new(*p).desired_width(140.0).show_percentage());
                    }
                    Status::Done(out) => {
                        ui.horizontal(|ui| {
                            ui.label(RichText::new("완료").color(Color32::from_rgb(46, 160, 67)));
                            if ui.small_button("열기").on_hover_text(format!("기본 프로그램으로 열기
{}", out.display())).clicked() {
                                open_file(out);
                            }
                            if ui.small_button("폴더").on_hover_text("탐색기에서 결과 파일 보기").clicked() {
                                reveal(out);
                            }
                        });
                    }
                    Status::Failed(e) => {
                        ui.label(RichText::new("실패 (마우스를 올리면 이유)").color(Color32::from_rgb(220, 50, 50))).on_hover_text(e);
                    }
                }
                // 5) 빼기
                if ui.add_enabled(editable, egui::Button::new("×").frame(false)).clicked() {
                    remove = Some(i);
                }
                ui.end_row();
            }
        });
    });
    if let Some(i) = remove {
        jobs.remove(i);
    }
}

/// 처음 화면: 끌어다 놓기 안내 + 지원 형식 표 (참고한 화면처럼 분류별 세로 목록)
fn empty_view(ui: &mut egui::Ui, pick: &mut dyn FnMut()) {
    ui.vertical_centered(|ui| {
        ui.add_space(24.0);
        ui.label(RichText::new("파일을 여기에 끌어다 놓으세요").size(22.0));
        ui.add_space(6.0);
        ui.label(RichText::new("폴더를 놓으면 안의 파일을 모두 담습니다 · 아래 형식에 마우스를 올리면 바꿀 수 있는 형식이 보입니다").weak());
        ui.add_space(10.0);
        if ui.button(RichText::new("  파일 고르기  ").size(16.0)).clicked() {
            pick();
        }
        ui.add_space(24.0);
    });
    ui.separator();
    ui.add_space(8.0);
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        ui.columns(Category::ALL.len(), |cols| {
            for (col, cat) in cols.iter_mut().zip(Category::ALL) {
                col.label(RichText::new(cat.label()).strong().color(cat_color(cat)));
                col.add_space(6.0);
                for f in Format::ALL.iter().filter(|f| f.category() == cat && !f.targets().is_empty()) {
                    let targets: Vec<_> = f.targets().iter().map(|t| t.name()).collect();
                    col.label(f.name()).on_hover_text(format!("→ {}", targets.join(", ")));
                }
            }
        });
    });
}

fn truncate(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else {
        format!("{}…", s.chars().take(max - 1).collect::<String>())
    }
}

fn human_size(n: u64) -> String {
    match n {
        0..1024 => format!("{n} B"),
        1024..1_048_576 => format!("{:.1} KB", n as f64 / 1024.0),
        1_048_576..1_073_741_824 => format!("{:.1} MB", n as f64 / 1_048_576.0),
        _ => format!("{:.2} GB", n as f64 / 1_073_741_824.0),
    }
}

/// Windows API에 넘길 UTF-16 글자열 (끝에 0)
#[cfg(windows)]
fn wide(s: &std::ffi::OsStr) -> Vec<u16> {
    use std::os::windows::ffi::OsStrExt;
    s.encode_wide().chain(std::iter::once(0)).collect()
}

/// 셸 함수는 상대 경로를 못 알아듣으므로 절대 경로로 바꾼다
#[cfg(windows)]
fn wide_abs(p: &Path) -> Vec<u16> {
    wide(std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf()).as_os_str())
}

/// 결과 파일을 기본 프로그램으로 연다 (여러 쪽 그림처럼 폴더면 폴더를 연다).
/// explorer.exe를 따로 띄우면 창이 fconv 뒤에 숨을 수 있어서, 셸 함수(ShellExecuteW)를 직접 부른다.
/// 연결된 프로그램이 없으면 탐색기에서 보여 준다.
fn open_file(path: &Path) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::Shell::ShellExecuteW;
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        let file = wide_abs(path);
        let verb = wide("open".as_ref());
        // SAFETY: 모든 글자열은 0으로 끝나고 호출 동안 살아 있다
        let r = unsafe { ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), file.as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL) };
        // 32 이하는 실패 (연결된 프로그램 없음 등)
        if (r as isize) <= 32 {
            reveal(path);
        }
    }
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg(path).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    let _ = std::process::Command::new("xdg-open").arg(path).spawn();
}

/// 탐색기에서 결과 파일을 선택한 채로 폴더 열기
fn reveal(path: &Path) {
    #[cfg(windows)]
    {
        use windows_sys::Win32::UI::Shell::{ILCreateFromPathW, ILFree, SHOpenFolderAndSelectItems, ShellExecuteW};
        use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        let file = wide_abs(path);
        // SAFETY: 글자열은 0으로 끝나고, 만든 항목 목록(pidl)은 쓰고 나서 바로 돌려준다.
        // 이 셸 함수는 COM을 쓰므로 먼저 초기화한다 (이미 되어 있으면 아무 일도 하지 않음)
        let ok = unsafe {
            windows_sys::Win32::System::Com::CoInitializeEx(std::ptr::null(), windows_sys::Win32::System::Com::COINIT_APARTMENTTHREADED as u32);
            let pidl = ILCreateFromPathW(file.as_ptr());
            if pidl.is_null() {
                false
            } else {
                let hr = SHOpenFolderAndSelectItems(pidl, 0, std::ptr::null(), 0);
                ILFree(pidl);
                hr >= 0
            }
        };
        // 안 되면 들어 있는 폴더만이라도 연다
        if !ok && let Some(dir) = path.parent() {
            let d = wide_abs(dir);
            let verb = wide("open".as_ref());
            unsafe { ShellExecuteW(std::ptr::null_mut(), verb.as_ptr(), d.as_ptr(), std::ptr::null(), std::ptr::null(), SW_SHOWNORMAL) };
        }
    }
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg("-R").arg(path).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    if let Some(dir) = path.parent() {
        let _ = std::process::Command::new("xdg-open").arg(dir).spawn();
    }
}
