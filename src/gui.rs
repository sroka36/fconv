//! egui로 만든 창. 파일을 끌어다 놓고 → 형식을 고르고 → 변환.
//!
//! 모양: Windows 11 설정 앱처럼 회색 바탕 + 강조색(파랑) 하나. 테마는 시스템/라이트/다크 중 고를 수 있다.
//! 아이콘은 Windows에 들어 있는 'Segoe Fluent Icons' 글꼴을 불러 쓴다 (exe 크기가 늘지 않음).

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use eframe::egui::{self, Color32, CornerRadius, FontFamily, FontId, Margin, RichText, Stroke, vec2};

use crate::convert::{self, Ctx, Options};
use crate::ffmpeg;
use crate::formats::{Category, Format};

/// 처음 창 크기. 디버그 빌드에서는 FCONV_SIZE=가로x세로 로 바꿔 좁은 창 화면을 확인할 수 있다
fn start_size() -> [f32; 2] {
    #[cfg(debug_assertions)]
    if let Some((w, h)) = std::env::var("FCONV_SIZE").ok().and_then(|v| {
        let (w, h) = v.split_once('x')?;
        Some((w.parse().ok()?, h.parse().ok()?))
    }) {
        return [w, h];
    }
    [880.0, 620.0]
}

pub fn run(files: Vec<PathBuf>) -> Result<(), String> {
    let options = eframe::NativeOptions {
        viewport: egui::ViewportBuilder::default()
            .with_title("fconv — 파일 변환기")
            .with_inner_size(start_size())
            .with_min_inner_size([620.0, 440.0])
            .with_drag_and_drop(true)
            // 이것이 없으면 egui 로고가 창 아이콘으로 나온다. (Windows에선 첫 장면에서 exe 안의 아이콘으로 다시 바꾼다)
            .with_icon(window_icon()),
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    eframe::run_native(
        "fconv",
        options,
        Box::new(move |cc| {
            setup_fonts(&cc.egui_ctx);
            setup_theme(&cc.egui_ctx);
            // 지난번에 고른 테마(시스템/라이트/다크)를 불러온다
            #[allow(unused_mut)]
            let mut theme = load_theme();
            // 디버그 빌드에서 FCONV_THEME=dark|light|system 으로 테마를 고정해 볼 수 있다
            #[cfg(debug_assertions)]
            match std::env::var("FCONV_THEME").as_deref() {
                Ok("dark") => theme = egui::ThemePreference::Dark,
                Ok("light") => theme = egui::ThemePreference::Light,
                Ok("system") => theme = egui::ThemePreference::System,
                _ => {}
            }
            cc.egui_ctx.set_theme(theme);
            let mut app = App::new(cc.egui_ctx.clone());
            app.theme = theme;
            app.add_files(files);
            app.selftest_begin();
            Ok(Box::new(app))
        }),
    )
    .map_err(|e| e.to_string())
}

// ───────────────────────────── 글꼴 · 아이콘 ─────────────────────────────

/// 아이콘 글꼴을 불러왔는지 (없으면 아이콘 자리를 비운다)
static ICONS: OnceLock<bool> = OnceLock::new();
/// 굵은 한글 글꼴을 불러왔는지
static BOLD: OnceLock<bool> = OnceLock::new();

fn add_font(ctx: &egui::Context, name: &str, bytes: Vec<u8>, families: Vec<egui::epaint::text::InsertFontFamily>) {
    ctx.add_font(egui::epaint::text::FontInsert::new(name, egui::FontData::from_owned(bytes), families));
}

/// egui 기본 글꼴에는 한글이 없으므로 Windows의 '맑은 고딕'을 불러온다.
/// 아이콘은 Windows 11의 Segoe Fluent Icons(없으면 Windows 10의 Segoe MDL2 Assets).
/// (글꼴을 exe에 넣지 않으니 용량이 늘지 않는다)
fn setup_fonts(ctx: &egui::Context) {
    use egui::epaint::text::{FontPriority, InsertFontFamily};
    let korean = [
        r"C:\Windows\Fonts\malgun.ttf",
        "/System/Library/Fonts/AppleSDGothicNeo.ttc",
        "/usr/share/fonts/truetype/nanum/NanumGothic.ttf",
        "/usr/share/fonts/opentype/noto/NotoSansCJK-Regular.ttc",
    ];
    if let Some(bytes) = korean.iter().find_map(|p| std::fs::read(p).ok()) {
        add_font(
            ctx,
            "korean",
            bytes,
            vec![
                InsertFontFamily {
                    family: FontFamily::Proportional,
                    priority: FontPriority::Highest,
                },
                InsertFontFamily {
                    family: FontFamily::Monospace,
                    priority: FontPriority::Lowest,
                },
            ],
        );
    }
    // 굵은 글씨용 맑은 고딕 Bold (제목 등)
    let bold_font = std::fs::read(r"C:\Windows\Fonts\malgunbd.ttf").ok();
    let _ = BOLD.set(bold_font.is_some());
    if let Some(bytes) = bold_font {
        add_font(
            ctx,
            "korean-bold",
            bytes,
            vec![InsertFontFamily {
                family: bold(),
                priority: FontPriority::Highest,
            }],
        );
    }
    let icons = [r"C:\Windows\Fonts\SegoeIcons.ttf", r"C:\Windows\Fonts\segmdl2.ttf"];
    let found = icons.iter().find_map(|p| std::fs::read(p).ok());
    let _ = ICONS.set(found.is_some());
    if let Some(bytes) = found {
        add_font(
            ctx,
            "icons",
            bytes,
            vec![InsertFontFamily {
                family: icon_family(),
                priority: FontPriority::Highest,
            }],
        );
    }
}

fn icon_family() -> FontFamily {
    FontFamily::Name("icons".into())
}

fn bold() -> FontFamily {
    FontFamily::Name("bold".into())
}

/// 굵은 글씨 (Bold 글꼴이 없으면 보통 글씨)
fn strong(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text).font(FontId::new(size, bold_or_regular()))
}

/// Segoe 아이콘 글꼴의 글자 번호
mod ic {
    pub const ADD: char = '\u{E710}'; // ＋
    pub const OPEN: char = '\u{E8A7}'; // 네모 밖으로 나가는 화살표 = 다른 프로그램으로 열기
    pub const FOLDER: char = '\u{E8B7}'; // 닫힌 폴더
    pub const FOLDER_OPEN: char = '\u{E838}'; // 열린 폴더 = 탐색기에서 보기
    pub const DELETE: char = '\u{E74D}'; // 휴지통
    pub const CLOSE: char = '\u{E711}'; // ✕
    pub const CONVERT: char = '\u{E8AB}'; // ⇄ 바꾸기
    pub const CHECK: char = '\u{E73E}'; // ✓
    pub const ERROR: char = '\u{E783}'; // (!)
    pub const INFO: char = '\u{E946}'; // (i)
    pub const CLOCK: char = '\u{E823}'; // 시계 = 순서 기다림
    pub const ARROW: char = '\u{E72A}'; // →
    pub const DROP: char = '\u{E896}'; // ↓ 내려놓기
    pub const SYSTEM: char = '\u{E7F4}'; // 모니터 = Windows 설정 따르기
    pub const SUN: char = '\u{E706}'; // 해 = 라이트
    pub const MOON: char = '\u{E708}'; // 달 = 다크
    // 분류
    pub const IMAGE: char = '\u{EB9F}';
    pub const VECTOR: char = '\u{E70F}';
    pub const AUDIO: char = '\u{E8D6}';
    pub const VIDEO: char = '\u{E714}';
    pub const DOCUMENT: char = '\u{E8A5}';
    pub const SHEET: char = '\u{E80A}';
    pub const ARCHIVE: char = '\u{E7B8}';
    pub const SUBTITLE: char = '\u{E7F0}';
    pub const FONT: char = '\u{E8D2}';
}

/// 아이콘 한 글자 (아이콘 글꼴이 없으면 빈 글자)
fn icon(c: char, size: f32) -> RichText {
    if has_icons() {
        RichText::new(c.to_string()).font(FontId::new(size, icon_family()))
    } else {
        RichText::new("")
    }
}

fn has_icons() -> bool {
    *ICONS.get().unwrap_or(&false)
}

// ───────────────────────────── 테마 ─────────────────────────────
//
// Windows 11 설정 앱처럼 회색 바탕 + 강조색(파랑) 하나. 장식은 줄이고 모서리는 살짝만 둥글게.

/// 이 창에서 쓰는 색 (밝은/어두운 테마마다)
#[derive(Clone, Copy)]
struct Pal {
    /// 강조 글자·선 (선택된 것, 진행 막대)
    accent: Color32,
    /// 주 버튼 바탕과 그 위 글자
    fill: Color32,
    on_fill: Color32,
    /// 창 바탕 / 목록 판 바탕
    bg: Color32,
    surface: Color32,
    /// 마우스를 올린 줄 / 눌러 둔(선택된) 칸
    hover: Color32,
    pressed: Color32,
    border: Color32,
    /// 끌어다 놓는 자리의 점선처럼 조금 더 진한 선
    border_strong: Color32,
    text: Color32,
    weak: Color32,
    ok: Color32,
    bad: Color32,
    warn: Color32,
    dark: bool,
}

fn palette(dark: bool) -> Pal {
    if dark {
        Pal {
            accent: Color32::from_rgb(96, 205, 255),
            fill: Color32::from_rgb(76, 194, 255),
            on_fill: Color32::BLACK,
            bg: Color32::from_rgb(32, 32, 32),
            surface: Color32::from_rgb(43, 43, 43),
            hover: Color32::from_rgb(50, 50, 50),
            pressed: Color32::from_rgb(61, 61, 61),
            border: Color32::from_rgb(58, 58, 58),
            border_strong: Color32::from_rgb(95, 95, 95),
            text: Color32::from_rgb(240, 240, 240),
            weak: Color32::from_rgb(166, 166, 166),
            ok: Color32::from_rgb(108, 203, 95),
            bad: Color32::from_rgb(255, 153, 164),
            warn: Color32::from_rgb(252, 211, 77),
            dark: true,
        }
    } else {
        Pal {
            accent: Color32::from_rgb(0, 95, 184),
            fill: Color32::from_rgb(0, 95, 184),
            on_fill: Color32::WHITE,
            bg: Color32::from_rgb(243, 243, 243),
            surface: Color32::WHITE,
            hover: Color32::from_rgb(246, 246, 246),
            pressed: Color32::from_rgb(233, 233, 233),
            border: Color32::from_rgb(225, 225, 225),
            border_strong: Color32::from_rgb(170, 170, 170),
            text: Color32::from_rgb(27, 27, 27),
            weak: Color32::from_rgb(96, 96, 96),
            ok: Color32::from_rgb(15, 123, 15),
            bad: Color32::from_rgb(196, 43, 28),
            warn: Color32::from_rgb(157, 93, 0),
            dark: false,
        }
    }
}

fn pal(ui: &egui::Ui) -> Pal {
    palette(ui.visuals().dark_mode)
}

fn setup_theme(ctx: &egui::Context) {
    use egui::{TextStyle, Theme, Visuals};
    let r4 = CornerRadius::same(4);
    let make = |dark: bool| {
        let p = palette(dark);
        let mut v = if dark { Visuals::dark() } else { Visuals::light() };
        v.panel_fill = p.bg;
        v.window_fill = p.surface;
        v.window_stroke = Stroke::new(1.0, p.border);
        v.window_corner_radius = CornerRadius::same(6);
        v.menu_corner_radius = CornerRadius::same(6);
        v.extreme_bg_color = p.surface;
        v.faint_bg_color = p.hover;
        v.hyperlink_color = p.accent;
        v.slider_trailing_fill = true;
        // 슬라이더의 채워진 부분, 목록에서 고른 항목
        v.selection.bg_fill = if dark { Color32::from_rgb(0, 72, 110) } else { Color32::from_rgb(204, 228, 247) };
        v.selection.stroke = Stroke::new(1.0, p.text);
        v.popup_shadow = egui::Shadow {
            offset: [0, 2],
            blur: 8,
            spread: 0,
            color: Color32::from_black_alpha(if dark { 80 } else { 22 }),
        };
        v.window_shadow = v.popup_shadow;
        // 버튼·드롭다운 위에 마우스를 올리면 손가락 모양 (나머지는 hand_cursor가 맡는다)
        v.interact_cursor = Some(egui::CursorIcon::PointingHand);
        let rail = if dark { Color32::from_rgb(80, 80, 80) } else { Color32::from_rgb(200, 200, 200) };
        let border_hi = if dark { Color32::from_rgb(80, 80, 80) } else { Color32::from_rgb(200, 200, 200) };
        let w = &mut v.widgets;
        w.noninteractive.bg_fill = p.surface;
        w.noninteractive.weak_bg_fill = p.surface;
        w.noninteractive.bg_stroke = Stroke::new(1.0, p.border);
        w.noninteractive.fg_stroke = Stroke::new(1.0, p.text);
        w.noninteractive.corner_radius = r4;
        for (wv, fill, stroke) in [
            (&mut w.inactive, p.surface, p.border),
            (&mut w.hovered, p.hover, border_hi),
            (&mut w.active, p.pressed, border_hi),
            (&mut w.open, p.hover, border_hi),
        ] {
            wv.weak_bg_fill = fill;
            wv.bg_fill = rail;
            wv.bg_stroke = Stroke::new(1.0, stroke);
            wv.fg_stroke = Stroke::new(1.0, p.text);
            wv.corner_radius = r4;
            wv.expansion = 0.0;
        }
        // 슬라이더 손잡이는 강조색
        w.inactive.bg_fill = rail;
        w.hovered.bg_fill = p.accent;
        w.active.bg_fill = p.accent;
        v
    };
    ctx.set_visuals_of(Theme::Light, make(false));
    ctx.set_visuals_of(Theme::Dark, make(true));
    ctx.all_styles_mut(|s| {
        s.spacing.item_spacing = vec2(8.0, 8.0);
        s.spacing.button_padding = vec2(12.0, 5.0);
        s.spacing.interact_size = vec2(32.0, 30.0);
        s.spacing.slider_width = 140.0;
        s.spacing.combo_height = 320.0;
        s.spacing.menu_margin = Margin::same(4);
        // 글자를 끌어서 고르는 기능은 끈다 (실수로 파랗게 칠해지는 일이 없게)
        s.interaction.selectable_labels = false;
        s.text_styles.insert(TextStyle::Heading, FontId::proportional(20.0));
        s.text_styles.insert(TextStyle::Body, FontId::proportional(14.0));
        s.text_styles.insert(TextStyle::Button, FontId::proportional(14.0));
        s.text_styles.insert(TextStyle::Small, FontId::proportional(12.0));
    });
}

/// 테마 선택(시스템/라이트/다크)을 저장해 두는 파일: %APPDATA%\fconv\theme.txt
fn theme_file() -> Option<PathBuf> {
    let base = std::env::var_os("APPDATA").map(PathBuf::from).or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))?;
    Some(base.join("fconv").join("theme.txt"))
}

fn load_theme() -> egui::ThemePreference {
    use egui::ThemePreference as T;
    let saved = theme_file().and_then(|f| std::fs::read_to_string(f).ok()).unwrap_or_default();
    match saved.trim() {
        "light" => T::Light,
        "dark" => T::Dark,
        _ => T::System,
    }
}

fn save_theme(t: egui::ThemePreference) {
    use egui::ThemePreference as T;
    let Some(f) = theme_file() else { return };
    let text = match t {
        T::Light => "light",
        T::Dark => "dark",
        T::System => "system",
    };
    if let Some(dir) = f.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let _ = std::fs::write(f, text);
}

/// 분류마다 아이콘 (색은 쓰지 않고 모두 같은 회색으로)
fn cat_icon(c: Category) -> char {
    match c {
        Category::Image => ic::IMAGE,
        Category::Vector => ic::VECTOR,
        Category::Audio => ic::AUDIO,
        Category::Video => ic::VIDEO,
        Category::Document => ic::DOCUMENT,
        Category::Sheet => ic::SHEET,
        Category::Archive => ic::ARCHIVE,
        Category::Subtitle => ic::SUBTITLE,
        Category::Font => ic::FONT,
    }
}

/// 배경 위에 비치는 옅은 색
fn tint(c: Color32, alpha: u8) -> Color32 {
    Color32::from_rgba_unmultiplied(c.r(), c.g(), c.b(), alpha)
}

// ───────────────────────────── 상태 ─────────────────────────────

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
    /// 디버그 빌드: FCONV_SHOT=그림.png 이면 화면을 찍어 저장하고 닫는다 (모양 확인용)
    shot: Option<PathBuf>,
    #[cfg_attr(not(debug_assertions), allow(dead_code))]
    frames: u32,
    /// 테마 고르기: 시스템 / 라이트 / 다크
    theme: egui::ThemePreference,
    /// 창 아이콘을 exe 안의 것으로 바꿔 붙였는지 (첫 장면에서 한 번만)
    icon_done: bool,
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
            #[cfg(debug_assertions)]
            shot: std::env::var_os("FCONV_SHOT").map(PathBuf::from),
            #[cfg(not(debug_assertions))]
            shot: None,
            frames: 0,
            theme: egui::ThemePreference::System,
            icon_done: false,
        }
    }

    fn add_files(&mut self, files: Vec<PathBuf>) {
        let mut skipped = Vec::new();
        for path in files {
            // 상대 경로로 들어와도 절대 경로로 바꿔 둔다 (폴더 표시·열기·탐색기에서 보기가 정확해짐)
            let path = std::path::absolute(&path).unwrap_or(path);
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
                    self.jobs.push(Job {
                        path,
                        from,
                        to,
                        status: Arc::new(Mutex::new(Status::Ready)),
                    });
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
                q.push_back(Task {
                    path: job.path.clone(),
                    to,
                    status: job.status.clone(),
                });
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
                    let Some(task) = queue.lock().unwrap().pop_front() else {
                        break;
                    };
                    *task.status.lock().unwrap() = Status::Running(0.0);
                    ctx.request_repaint();
                    let st = task.status.clone();
                    let ctx2 = ctx.clone();
                    let progress = move |p: f32| {
                        *st.lock().unwrap() = Status::Running(p);
                        ctx2.request_repaint();
                    };
                    let c = Ctx {
                        progress: &progress,
                        cancel: &cancel,
                        opts: &opts,
                    };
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
    fn ui(&mut self, ui: &mut egui::Ui, frame: &mut eframe::Frame) {
        if !self.icon_done {
            self.icon_done = true;
            set_native_icon(frame);
        }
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
            if self.shot.is_none() {
                ui.ctx().send_viewport_cmd(egui::ViewportCommand::Close);
            }
            self.selftest = false;
        }
        #[cfg(debug_assertions)]
        self.take_shot(ui.ctx(), busy);

        let p = pal(ui);
        self.header(ui, p);
        self.footer(ui, p, busy);

        let central = egui::Frame::new().fill(p.bg).inner_margin(Margin {
            left: 16,
            right: 16,
            top: 4,
            bottom: 12,
        });
        egui::CentralPanel::no_frame().frame(central).show(ui, |ui| {
            if let Some(m) = self.message.clone() {
                if banner(ui, p, &m) {
                    self.message = None;
                }
                ui.add_space(4.0);
            }
            if self.jobs.is_empty() {
                empty_view(ui, p, &mut || self.pick_files());
            } else {
                match job_list(ui, p, &mut self.jobs, busy) {
                    ListAction::Add => self.pick_files(),
                    ListAction::Clear => {
                        self.jobs.clear();
                        self.message = None;
                    }
                    ListAction::None => {}
                }
            }
            if hovering {
                drop_overlay(ui, p);
            }
        });
        hand_cursor(ui.ctx());
    }
}

/// 누를 수 있는 것(버튼·드롭다운·스위치·슬라이더…) 위에 마우스가 있으면 손가락 모양 커서.
/// egui 설정(interact_cursor)은 일반 버튼에만 적용되므로, 마우스 아래 위젯을 직접 확인한다.
fn hand_cursor(ctx: &egui::Context) {
    if ctx.output(|o| o.cursor_icon) != egui::CursorIcon::Default {
        return; // 글자 입력 칸 등이 이미 정한 모양은 그대로 둔다
    }
    let hovered: Vec<egui::Id> = ctx.interaction_snapshot(|s| s.hovered.iter().copied().collect());
    let clickable = hovered
        .into_iter()
        .any(|id| ctx.read_response(id).is_some_and(|r| r.enabled() && (r.sense.senses_click() || r.sense.senses_drag())));
    if clickable {
        ctx.set_cursor_icon(egui::CursorIcon::PointingHand);
    }
}

impl App {
    /// 위: 이름, (문제가 있을 때만) ffmpeg 알림, 테마 고르기
    fn header(&mut self, ui: &mut egui::Ui, p: Pal) {
        let frame = egui::Frame::new().fill(p.bg).inner_margin(Margin {
            left: 16,
            right: 16,
            top: 10,
            bottom: 8,
        });
        egui::Panel::top("top").frame(frame).show_separator_line(false).resizable(false).show(ui, |ui| {
            ui.horizontal(|ui| {
                ui.label(strong("fconv", 16.0).color(p.text));
                ui.label(RichText::new("파일 변환기").color(p.weak));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    self.theme_switch(ui, p);
                    ui.add_space(8.0);
                    // ffmpeg는 잘 될 때는 굳이 보이지 않고, 준비 중이거나 없을 때만 알린다
                    let s = self.ffmpeg_status.lock().unwrap().clone();
                    match s {
                        None => {
                            ui.label(RichText::new("ffmpeg 준비 중…").size(12.0).color(p.weak));
                        }
                        Some(s) if s.starts_with("ffmpeg 없음") => {
                            // 오른쪽부터 쌓이므로 글자 → 아이콘 순서로 넣어야 아이콘이 왼쪽에 온다
                            let r = ui.label(RichText::new("ffmpeg 없음 · 오디오·비디오 변환 불가").size(12.0).color(p.warn));
                            ui.label(icon(ic::INFO, 13.0).color(p.warn));
                            r.on_hover_text(s);
                        }
                        Some(_) => {}
                    }
                });
            });
        });
    }

    /// 테마 고르기: [모니터 | 해 | 달] 세 칸짜리 버튼 묶음
    fn theme_switch(&mut self, ui: &mut egui::Ui, p: Pal) {
        use egui::ThemePreference as T;
        // 오른쪽부터 쌓이므로 거꾸로 적는다 → 화면에는 시스템, 라이트, 다크 순서
        let items = [
            (T::Dark, ic::MOON, "다크 모드"),
            (T::Light, ic::SUN, "라이트 모드"),
            (T::System, ic::SYSTEM, "Windows 설정 따르기"),
        ];
        egui::Frame::new()
            .fill(p.surface)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin::same(2))
            .show(ui, |ui| {
                ui.horizontal(|ui| {
                    ui.spacing_mut().item_spacing.x = 2.0;
                    for (pref, c, tip) in items {
                        let on = self.theme == pref;
                        let btn = egui::Button::new(icon(c, 14.0).color(if on { p.accent } else { p.weak }))
                            .fill(if on { p.pressed } else { Color32::TRANSPARENT })
                            .stroke(Stroke::NONE)
                            .corner_radius(CornerRadius::same(4))
                            .min_size(vec2(30.0, 24.0));
                        if ui.add(btn).on_hover_text(tip).clicked() && !on {
                            self.theme = pref;
                            ui.ctx().set_theme(pref);
                            save_theme(pref);
                        }
                    }
                });
            });
    }

    /// 아래: 설정(화질·저장 위치·덮어쓰기)과 변환 시작 버튼.
    /// 창이 넉넉하면 한 줄, 좁으면 설정 줄과 버튼 줄 두 줄로 놓는다.
    fn footer(&mut self, ui: &mut egui::Ui, p: Pal, busy: bool) {
        let frame = egui::Frame::new().fill(p.bg).inner_margin(Margin {
            left: 16,
            right: 16,
            top: 10,
            bottom: 12,
        });
        egui::Panel::bottom("bottom")
            .frame(frame)
            .show_separator_line(true)
            .resizable(false)
            .show(ui, |ui| {
                // 설정 묶음 폭(대략) + 버튼 자리
                let need = 600.0 + if self.out_dir.is_some() { 150.0 } else { 0.0 } + 190.0;
                if ui.available_width() >= need {
                    ui.horizontal(|ui| {
                        self.settings_ui(ui, p, false);
                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| self.action_ui(ui, p, busy));
                    });
                } else {
                    ui.horizontal_wrapped(|ui| self.settings_ui(ui, p, true));
                    ui.add_space(6.0);
                    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| self.action_ui(ui, p, busy));
                }
            });
    }

    /// 화질 / 저장 위치 / 덮어쓰기. 이름과 조작부가 떨어지지 않게 설정마다 한 덩어리로 묶고,
    /// `wrap`이면 남은 폭이 모자랄 때 묶음째 다음 줄로 넘긴다.
    fn settings_ui(&mut self, ui: &mut egui::Ui, p: Pal, wrap: bool) {
        let gap = |ui: &mut egui::Ui, need: f32| {
            if wrap {
                next_group(ui, need);
            } else {
                ui.add_space(16.0);
            }
        };
        ui.horizontal(|ui| {
            ui.label(RichText::new("화질").color(p.weak));
            let tip = "JPG·WEBP·AVIF 화질, MP3·AAC 음질(85≈192kbps), 동영상 화질에 쓰입니다.\n100이면 WEBP는 무손실로 저장합니다.";
            slider_u8(ui, p, &mut self.opts.quality, 1, 100).on_hover_text(tip);
            ui.add(egui::DragValue::new(&mut self.opts.quality).range(1..=100)).on_hover_text(tip);
        });
        gap(ui, if self.out_dir.is_some() { 330.0 } else { 290.0 });
        ui.horizontal(|ui| {
            ui.label(RichText::new("저장 위치").color(p.weak));
            let label = match &self.out_dir {
                None => "원본과 같은 폴더".to_string(),
                Some(d) => short(d, 30),
            };
            if ui
                .add(egui::Button::new((icon(ic::FOLDER, 13.0).color(p.weak), label)))
                .on_hover_text("눌러서 저장할 폴더 고르기")
                .clicked()
                && let Some(d) = rfd::FileDialog::new().pick_folder()
            {
                self.out_dir = Some(d);
            }
            if self.out_dir.is_some() && icon_button(ui, p, ic::CLOSE, "원본과 같은 폴더로 되돌리기").clicked() {
                self.out_dir = None;
            }
        });
        gap(ui, 120.0);
        ui.horizontal(|ui| {
            toggle(ui, p, &mut self.opts.overwrite)
                .on_hover_text("같은 이름의 파일이 있으면 덮어씁니다.\n끄면 '이름 (1).png'처럼 새 이름으로 저장합니다.");
            ui.label(RichText::new("덮어쓰기").color(p.weak));
        });
    }

    /// 변환 시작 / (변환 중이면) 진행 수와 취소. 오른쪽부터 쌓이는 자리에서 부른다.
    fn action_ui(&mut self, ui: &mut egui::Ui, p: Pal, busy: bool) {
        if busy {
            if ui.add(egui::Button::new((icon(ic::CLOSE, 12.0), "취소")).min_size(vec2(96.0, 34.0))).clicked() {
                self.cancel_all();
            }
            let count = |f: &dyn Fn(&Status) -> bool| self.jobs.iter().filter(|j| f(&j.status.lock().unwrap())).count();
            let total = count(&|s| !matches!(s, Status::Ready));
            let done = count(&|s| matches!(s, Status::Done(_) | Status::Failed(_)));
            ui.label(RichText::new(format!("{done} / {total}")).color(p.weak));
            ui.spinner();
            return;
        }
        let ready = self
            .jobs
            .iter()
            .filter(|j| j.to.is_some() && matches!(*j.status.lock().unwrap(), Status::Ready | Status::Failed(_)))
            .count();
        let text = if ready > 0 {
            format!("변환 시작 ({ready})")
        } else {
            "변환 시작".to_string()
        };
        let resp = ui.add(primary_button(p, ic::CONVERT, text, ready > 0).min_size(vec2(140.0, 34.0)));
        if ready > 0 {
            if resp.clicked() {
                self.start();
            }
        } else {
            // 누를 수 없을 때도 흐릿하게 지우지 않고, 회색 버튼 + 이유 풍선말
            let why = if self.jobs.is_empty() { "먼저 파일을 추가하세요" } else { "목록에서 바꿀 형식을 고르세요" };
            resp.on_hover_cursor(egui::CursorIcon::NotAllowed).on_hover_text(why);
        }
    }
    /// 디버그 빌드: 몇 장면 그린 뒤 화면을 PNG로 저장하고 창을 닫는다
    #[cfg(debug_assertions)]
    fn take_shot(&mut self, ctx: &egui::Context, busy: bool) {
        let Some(path) = self.shot.clone() else {
            return;
        };
        if busy || self.selftest {
            ctx.request_repaint();
            return;
        }
        self.frames += 1;
        if self.frames == 8 {
            let ctx2 = ctx.clone();
            ctx.request_screenshot(move |img| {
                let [w, h] = img.resolution();
                let bytes: Vec<u8> = img.pixels().iter().flat_map(|c| c.to_array()).collect();
                if let Some(buf) = image::RgbaImage::from_raw(w as u32, h as u32, bytes) {
                    let _ = buf.save(&path);
                }
                ctx2.send_viewport_cmd(egui::ViewportCommand::Close);
            });
        }
        ctx.request_repaint();
    }
}

fn short(p: &Path, max: usize) -> String {
    let s = p.display().to_string();
    let n = s.chars().count();
    if n <= max {
        s
    } else {
        format!("…{}", s.chars().skip(n - max).collect::<String>())
    }
}

/// 강조색으로 칠한 주 버튼 (누를 수 없으면 회색)
fn primary_button(p: Pal, c: char, text: impl Into<String>, enabled: bool) -> egui::Button<'static> {
    let (fill, fg, stroke) = if enabled {
        (p.fill, p.on_fill, Stroke::NONE)
    } else {
        (p.pressed, p.weak, Stroke::new(1.0, p.border))
    };
    egui::Button::new((icon(c, 14.0).color(fg), strong(text, 14.0).color(fg)))
        .fill(fill)
        .stroke(stroke)
        .corner_radius(CornerRadius::same(4))
}

/// 테두리 없이 아이콘만 있는 작은 버튼 (마우스를 올리면 배경이 생긴다)
fn icon_button(ui: &mut egui::Ui, p: Pal, c: char, hover: &str) -> egui::Response {
    ui.add(egui::Button::new(icon(c, 14.0).color(p.weak)).frame_when_inactive(false).min_size(vec2(30.0, 30.0)))
        .on_hover_text(hover)
}

/// 켜기/끄기 스위치 (Windows 11 모양: 꺼지면 테두리만, 켜지면 강조색)
fn toggle(ui: &mut egui::Ui, p: Pal, on: &mut bool) -> egui::Response {
    let (rect, mut resp) = ui.allocate_exact_size(vec2(40.0, 20.0), egui::Sense::click());
    if resp.clicked() {
        *on = !*on;
        resp.mark_changed();
    }
    let t = ui.ctx().animate_bool_responsive(resp.id, *on);
    let r = rect.height() / 2.0;
    let painter = ui.painter();
    if *on {
        painter.rect_filled(rect, r, p.fill);
    } else {
        let fill = if resp.hovered() { p.hover } else { p.surface };
        painter.rect(rect, r, fill, Stroke::new(1.0, p.weak), egui::StrokeKind::Inside);
    }
    let x = egui::lerp((rect.left() + r)..=(rect.right() - r), t);
    let knob = if *on { p.on_fill } else { p.weak };
    painter.circle_filled(egui::pos2(x, rect.center().y), if resp.hovered() { 6.0 } else { 5.0 }, knob);
    resp
}

/// Windows 11 모양 슬라이더: 가는 줄 + 채운 부분은 강조색 + 흰 동그라미 손잡이(가운데 강조색 점).
/// egui 기본 슬라이더는 손잡이와 줄을 같은 색으로 칠해서 따로 그린다.
fn slider_u8(ui: &mut egui::Ui, p: Pal, v: &mut u8, lo: u8, hi: u8) -> egui::Response {
    let (rect, mut resp) = ui.allocate_exact_size(vec2(140.0, 24.0), egui::Sense::click_and_drag());
    let r = 9.0; // 손잡이 반지름
    let (x0, x1) = (rect.left() + r, rect.right() - r);
    // 누르거나 끄는 동안 마우스 위치를 값으로 바꾼다
    if let Some(pos) = resp.interact_pointer_pos() {
        let t = ((pos.x - x0) / (x1 - x0)).clamp(0.0, 1.0);
        let nv = (lo as f32 + t * (hi - lo) as f32).round() as u8;
        if nv != *v {
            *v = nv;
            resp.mark_changed();
        }
    }
    let t = ((*v).clamp(lo, hi) - lo) as f32 / (hi - lo) as f32;
    let x = egui::lerp(x0..=x1, t);
    let cy = rect.center().y;
    let painter = ui.painter();
    let rail = egui::Rect::from_min_max(egui::pos2(x0, cy - 2.0), egui::pos2(x1, cy + 2.0));
    painter.rect_filled(rail, 2.0, p.border_strong);
    painter.rect_filled(egui::Rect::from_min_max(rail.min, egui::pos2(x, rail.max.y)), 2.0, p.fill);
    painter.circle(egui::pos2(x, cy), r, p.surface, Stroke::new(1.0, p.border));
    // 마우스를 올리면 점이 커지고, 끄는 동안은 작아진다 (Windows와 같은 움직임)
    let dot = if resp.dragged() {
        4.0
    } else if resp.hovered() {
        6.0
    } else {
        5.0
    };
    painter.circle_filled(egui::pos2(x, cy), dot, p.fill);
    resp
}

/// 알림 띠 (닫기를 누르면 true)
fn banner(ui: &mut egui::Ui, p: Pal, msg: &str) -> bool {
    let mut close = false;
    egui::Frame::new()
        .fill(tint(p.warn, if p.dark { 26 } else { 18 }))
        .stroke(Stroke::new(1.0, tint(p.warn, 70)))
        .corner_radius(CornerRadius::same(4))
        .inner_margin(Margin::symmetric(10, 4))
        .show(ui, |ui| {
            ui.set_width(ui.available_width());
            ui.horizontal(|ui| {
                ui.label(icon(ic::INFO, 14.0).color(p.warn));
                ui.add(egui::Label::new(RichText::new(msg).color(p.text)).truncate()).on_hover_text(msg);
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    close = icon_button(ui, p, ic::CLOSE, "닫기").clicked();
                });
            });
        });
    close
}

/// 파일을 끌고 들어오는 동안 덮는 안내
fn drop_overlay(ui: &mut egui::Ui, p: Pal) {
    let rect = ui.max_rect().shrink(2.0);
    let painter = ui.painter();
    painter.rect(rect, 6.0, tint(p.bg, 238), Stroke::new(2.0, p.accent), egui::StrokeKind::Inside);
    if has_icons() {
        painter.text(rect.center() - vec2(0.0, 20.0), egui::Align2::CENTER_CENTER, ic::DROP, FontId::new(34.0, icon_family()), p.accent);
    }
    painter.text(rect.center() + vec2(0.0, 24.0), egui::Align2::CENTER_CENTER, "여기에 놓으세요", FontId::proportional(18.0), p.accent);
}

fn bold_or_regular() -> FontFamily {
    if *BOLD.get().unwrap_or(&false) { bold() } else { FontFamily::Proportional }
}

/// "전체 형식": 목록의 모든 파일에 같은 출력 형식을 한 번에 지정
fn bulk_target_menu(ui: &mut egui::Ui, p: Pal, jobs: &mut [Job], busy: bool) {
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
            .selected_text(RichText::new("전체 형식 바꾸기").color(p.text))
            .width(130.0)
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
            })
            .response
            .on_hover_text("목록의 모든 파일을 같은 형식으로");
    });
}

/// 목록 위 버튼이 눌렸을 때 App에 알려 줄 일
enum ListAction {
    None,
    Add,
    Clear,
}

/// 파일 목록: 흰 판 하나 안에 한 줄에 한 파일, 줄 사이는 가는 선
fn job_list(ui: &mut egui::Ui, p: Pal, jobs: &mut Vec<Job>, busy: bool) -> ListAction {
    let mut action = ListAction::None;
    // 머리: 개수 · 결과 요약, 오른쪽에 전체 형식 / 추가 / 비우기
    ui.horizontal(|ui| {
        let count = |f: &dyn Fn(&Status) -> bool| jobs.iter().filter(|j| f(&j.status.lock().unwrap())).count();
        let done = count(&|s| matches!(s, Status::Done(_)));
        let failed = count(&|s| matches!(s, Status::Failed(_)));
        ui.label(strong(format!("파일 {}개", jobs.len()), 14.0).color(p.text));
        if done > 0 {
            ui.label(RichText::new(format!("완료 {done}")).color(p.ok));
        }
        if failed > 0 {
            ui.label(RichText::new(format!("실패 {failed}")).color(p.bad));
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            ui.add_enabled_ui(!busy, |ui| {
                if icon_button(ui, p, ic::DELETE, "목록 비우기").clicked() {
                    action = ListAction::Clear;
                }
                if ui
                    .add(egui::Button::new((icon(ic::ADD, 13.0), "파일 추가")))
                    .on_hover_text("변환할 파일 더 고르기")
                    .clicked()
                {
                    action = ListAction::Add;
                }
            });
            bulk_target_menu(ui, p, jobs, busy);
        });
    });
    ui.add_space(4.0);

    let mut remove = None;
    egui::Frame::new()
        .fill(p.surface)
        .stroke(Stroke::new(1.0, p.border))
        .corner_radius(CornerRadius::same(6))
        .inner_margin(Margin::same(1))
        .show(ui, |ui| {
            egui::ScrollArea::vertical().auto_shrink([false, true]).show(ui, |ui| {
                ui.spacing_mut().item_spacing.y = 0.0;
                const ROW_H: f32 = 54.0;
                for (i, job) in jobs.iter_mut().enumerate() {
                    let status = job.status.lock().unwrap().clone();
                    let editable = !busy && !matches!(status, Status::Queued | Status::Running(_));
                    let (row, row_resp) = ui.allocate_exact_size(vec2(ui.available_width(), ROW_H), egui::Sense::hover());
                    // 줄 사이 가는 선, 마우스를 올린 줄은 살짝 어둡게
                    if i > 0 {
                        ui.painter().hline(row.x_range().shrink(12.0), row.top(), Stroke::new(1.0, p.border));
                    }
                    if row_resp.contains_pointer() {
                        ui.painter().rect_filled(row.shrink(1.0), 4.0, p.hover);
                    }
                    let inner = row.shrink2(vec2(14.0, 0.0));
                    let mut ui = ui.new_child(egui::UiBuilder::new().max_rect(inner).layout(egui::Layout::left_to_right(egui::Align::Center)));
                    job_row(&mut ui, p, job, i, &status, editable, &mut remove);
                }
            });
        });
    if let Some(i) = remove {
        jobs.remove(i);
    }
    action
}

/// 목록의 한 줄: [분류 아이콘] 이름/정보 ……… → [형식▾] 상태 ✕
fn job_row(ui: &mut egui::Ui, p: Pal, job: &mut Job, i: usize, status: &Status, editable: bool, remove: &mut Option<usize>) {
    ui.label(icon(cat_icon(job.from.category()), 18.0).color(p.weak));
    ui.add_space(4.0);
    // 오른쪽 조작부의 폭을 먼저 떼어 두고 남는 만큼 이름을 보여 준다
    const RIGHT: f32 = 360.0;
    let name_w = (ui.available_width() - RIGHT).max(90.0);
    let name = job.path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let size = std::fs::metadata(&job.path).map(|m| m.len()).unwrap_or(0);
    // 한글 글꼴에선 \ 가 ₩ 로 보여 긴 경로가 지저분하다 → 폴더 이름만 보이고 전체 경로는 마우스를 올리면
    let dir = job.path.parent().and_then(|d| d.file_name()).map(|d| d.to_string_lossy().to_string()).unwrap_or_default();
    let mut meta = format!("{} · {}", job.from.name(), human_size(size));
    if !dir.is_empty() {
        meta.push_str(&format!(" · {dir} 폴더"));
    }
    ui.allocate_ui_with_layout(vec2(name_w, 38.0), egui::Layout::top_down(egui::Align::Min), |ui| {
        ui.set_width(name_w);
        ui.spacing_mut().item_spacing.y = 2.0;
        let full = job.path.display().to_string();
        ui.add(egui::Label::new(RichText::new(&name).color(p.text)).truncate()).on_hover_text(&full);
        ui.add(egui::Label::new(RichText::new(meta).size(12.0).color(p.weak)).truncate()).on_hover_text(&full);
    });
    ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
        // 빼기
        ui.add_enabled_ui(editable, |ui| {
            if icon_button(ui, p, ic::CLOSE, "목록에서 빼기").clicked() {
                *remove = Some(i);
            }
        });
        // 상태 (고정 폭)
        ui.allocate_ui_with_layout(vec2(150.0, 30.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
            ui.set_width(150.0);
            status_cell(ui, p, status);
        });
        // 출력 형식 고르기
        ui.add_enabled_ui(editable, |ui| {
            egui::ComboBox::from_id_salt(("to", i))
                .width(92.0)
                .selected_text(match job.to {
                    Some(f) => RichText::new(f.name()).color(p.text),
                    None => RichText::new("형식 선택").color(p.weak),
                })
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
        ui.label(icon(ic::ARROW, 13.0).color(p.weak));
    });
}

/// 한 파일의 진행 상태
fn status_cell(ui: &mut egui::Ui, p: Pal, status: &Status) {
    ui.spacing_mut().item_spacing.x = 6.0;
    match status {
        Status::Ready => {}
        Status::Queued => {
            ui.label(icon(ic::CLOCK, 13.0).color(p.weak));
            ui.label(RichText::new("순서 기다림").color(p.weak));
        }
        Status::Running(v) => {
            ui.add(
                egui::ProgressBar::new(*v)
                    .desired_width(100.0)
                    .desired_height(4.0)
                    .fill(p.accent)
                    .corner_radius(CornerRadius::same(2)),
            );
            ui.label(RichText::new(format!("{:.0}%", v * 100.0)).size(12.0).color(p.weak));
        }
        Status::Done(out) => {
            ui.label(icon(ic::CHECK, 13.0).color(p.ok));
            ui.label(RichText::new("완료").color(p.ok));
            ui.add_space(2.0);
            if icon_button(ui, p, ic::OPEN, &format!("열기 (기본 프로그램)\n{}", out.display())).clicked() {
                open_file(out);
            }
            if icon_button(ui, p, ic::FOLDER_OPEN, "탐색기에서 결과 파일 보기").clicked() {
                reveal(out);
            }
        }
        Status::Failed(e) => {
            ui.label(icon(ic::ERROR, 13.0).color(p.bad)).on_hover_text(e);
            ui.label(RichText::new("실패").color(p.bad)).on_hover_text(e);
            ui.label(RichText::new("이유 보기").size(12.0).color(p.weak).underline())
                .on_hover_cursor(egui::CursorIcon::Help)
                .on_hover_text(e);
        }
    }
}

/// 처음 화면: 점선으로 그린 끌어다 놓는 자리 + 분류별 지원 형식 표
fn empty_view(ui: &mut egui::Ui, p: Pal, pick: &mut dyn FnMut()) {
    egui::ScrollArea::vertical().auto_shrink([false, false]).show(ui, |ui| {
        // 1) 끌어다 놓는 자리
        let (rect, _) = ui.allocate_exact_size(vec2(ui.available_width(), 196.0), egui::Sense::hover());
        ui.painter().rect_filled(rect, 6.0, p.surface);
        dashed_rect(ui.painter(), rect, Stroke::new(1.0, p.border_strong));
        let mut zone = ui.new_child(egui::UiBuilder::new().max_rect(rect).layout(egui::Layout::top_down(egui::Align::Center)));
        zone.add_space(32.0);
        zone.label(icon(ic::DROP, 28.0).color(p.weak));
        zone.add_space(6.0);
        zone.label(RichText::new("변환할 파일을 여기로 끌어다 놓으세요").size(16.0).color(p.text));
        zone.label(RichText::new("폴더를 놓으면 안의 파일을 모두 담습니다").size(12.5).color(p.weak));
        zone.add_space(10.0);
        if zone.add(primary_button(p, ic::ADD, "파일 선택", true).min_size(vec2(120.0, 32.0))).clicked() {
            pick();
        }

        // 2) 지원 형식: 한 줄에 한 분류
        ui.add_space(18.0);
        ui.label(strong("지원 형식", 14.0).color(p.text));
        ui.label(RichText::new("형식 이름에 마우스를 올리면 무엇으로 바꿀 수 있는지 보입니다").size(12.0).color(p.weak));
        ui.add_space(2.0);
        egui::Frame::new()
            .fill(p.surface)
            .stroke(Stroke::new(1.0, p.border))
            .corner_radius(CornerRadius::same(6))
            .inner_margin(Margin::symmetric(14, 4))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                let cats: Vec<Category> = Category::ALL
                    .iter()
                    .copied()
                    .filter(|&c| Format::ALL.iter().any(|f| f.category() == c && !f.targets().is_empty()))
                    .collect();
                for (k, cat) in cats.iter().enumerate() {
                    if k > 0 {
                        let y = ui.cursor().top();
                        ui.painter().hline(ui.max_rect().x_range(), y, Stroke::new(1.0, p.border));
                    }
                    ui.add_space(6.0);
                    ui.horizontal(|ui| {
                        // 왼쪽: 아이콘 + 분류 이름 (고정 폭)
                        ui.allocate_ui_with_layout(vec2(96.0, 20.0), egui::Layout::left_to_right(egui::Align::Center), |ui| {
                            ui.set_width(96.0);
                            ui.label(icon(cat_icon(*cat), 15.0).color(p.weak));
                            ui.label(RichText::new(cat.label()).color(p.weak));
                        });
                        // 오른쪽: 형식 이름들 (넘치면 다음 줄)
                        ui.horizontal_wrapped(|ui| {
                            ui.spacing_mut().item_spacing = vec2(14.0, 4.0);
                            for f in Format::ALL.iter().filter(|f| f.category() == *cat && !f.targets().is_empty()) {
                                let targets: Vec<_> = f.targets().iter().map(|t| t.name()).collect();
                                ui.label(RichText::new(f.name()).color(p.text))
                                    .on_hover_text(format!("{} →  {}", f.name(), targets.join(", ")));
                            }
                        });
                    });
                    ui.add_space(6.0);
                }
            });
    });
}

/// 점선 네모 (끌어다 놓는 자리)
fn dashed_rect(painter: &egui::Painter, r: egui::Rect, stroke: Stroke) {
    let r = r.shrink(0.5);
    let pts = [r.left_top(), r.right_top(), r.right_bottom(), r.left_bottom(), r.left_top()];
    for shape in egui::Shape::dashed_line(&pts, stroke, 6.0, 4.0) {
        painter.add(shape);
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
        let r = unsafe {
            ShellExecuteW(
                std::ptr::null_mut(),
                verb.as_ptr(),
                file.as_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                SW_SHOWNORMAL,
            )
        };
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
            unsafe {
                ShellExecuteW(
                    std::ptr::null_mut(),
                    verb.as_ptr(),
                    d.as_ptr(),
                    std::ptr::null(),
                    std::ptr::null(),
                    SW_SHOWNORMAL,
                )
            };
        }
    }
    #[cfg(target_os = "macos")]
    let _ = std::process::Command::new("open").arg("-R").arg(path).spawn();
    #[cfg(all(unix, not(target_os = "macos")))]
    if let Some(dir) = path.parent() {
        let _ = std::process::Command::new("xdg-open").arg(dir).spawn();
    }
}

/// 한 줄 안에 설정 묶음을 이어 붙일 때: 남은 폭이 `need`보다 좁으면 다음 줄로, 넉넉하면 간격만 띄운다
fn next_group(ui: &mut egui::Ui, need: f32) {
    if ui.available_size_before_wrap().x < need + 14.0 {
        ui.end_row();
    } else {
        ui.add_space(14.0);
    }
}

/// 창 아이콘 (assets/icon-256.png를 exe에 넣어 둔 것)
fn window_icon() -> egui::IconData {
    let img = image::load_from_memory_with_format(include_bytes!("../assets/icon-256.png"), image::ImageFormat::Png)
        .map(|i| i.into_rgba8())
        .unwrap_or_else(|_| image::RgbaImage::new(1, 1));
    egui::IconData {
        width: img.width(),
        height: img.height(),
        rgba: img.into_raw(),
    }
}

/// Windows: exe 안에 넣은 아이콘(assets/icon.rc의 1번)을 창에 붙인다.
/// 큰 그림 하나만 주면 Windows가 제목 표시줄용 16px로 줄이면서 흐려지므로,
/// ICO 안의 여러 크기 중에서 화면 배율에 맞는 것을 Windows가 직접 고르게 한다.
#[cfg(windows)]
fn set_native_icon(frame: &eframe::Frame) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::HiDpi::{GetDpiForWindow, GetSystemMetricsForDpi};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        ICON_BIG, ICON_SMALL, IMAGE_ICON, LR_DEFAULTCOLOR, LoadImageW, SM_CXICON, SM_CXSMICON, SendMessageW, WM_SETICON,
    };
    let Ok(handle) = frame.window_handle() else { return };
    let RawWindowHandle::Win32(h) = handle.as_raw() else { return };
    let hwnd = h.hwnd.get() as windows_sys::Win32::Foundation::HWND;
    // SAFETY: hwnd는 지금 살아 있는 이 창이고, 자원 번호(1)는 정수를 포인터 자리에 넣는 Windows 관례(MAKEINTRESOURCE)다
    unsafe {
        let module = GetModuleHandleW(std::ptr::null());
        let dpi = GetDpiForWindow(hwnd).max(96);
        for (which, metric) in [(ICON_SMALL, SM_CXSMICON), (ICON_BIG, SM_CXICON)] {
            let size = GetSystemMetricsForDpi(metric, dpi);
            let icon = LoadImageW(module, 1usize as *const u16, IMAGE_ICON, size, size, LR_DEFAULTCOLOR);
            if !icon.is_null() {
                SendMessageW(hwnd, WM_SETICON, which as usize, icon as isize);
            }
        }
    }
}

#[cfg(not(windows))]
fn set_native_icon(_frame: &eframe::Frame) {}
