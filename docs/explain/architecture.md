# fconv 구조 설명

> 작성일: 2026-12-03 · 대상: C/C++ 기초를 아는 사람 (Rust는 처음)

## 1. 한눈에 보기

```
main.rs ──┬─ 인자 없음/파일만 ─→ gui.rs (egui 창)
          └─ -t 등 옵션 있음 ──→ cli.rs (명령줄)
                                   │
                 둘 다 같은 함수 호출 ▼
                       convert/mod.rs  convert_file()
                 ┌──────┬──────┬───────┬──────┬──────┐
              image.rs vector.rs media.rs archive.rs font.rs doc.rs
                 │                 │
                 └──── ffmpeg.rs ──┘  (AVIF·HEIC·오디오·비디오)
formats.rs : 형식 목록과 "무엇을 무엇으로 바꿀 수 있나" 규칙
```

GUI와 CLI는 **화면만 다르고 변환 코드는 똑같이 공유**합니다. 변환 기능을 하나 고치면 양쪽에 함께 반영됩니다.

## 2. "가볍게"를 위해 내린 결정

| 결정 | 이유 |
|---|---|
| GUI는 egui + OpenGL(glow) | 웹뷰(Tauri)나 wgpu보다 실행 파일이 훨씬 작음 |
| 한글 글꼴은 Windows의 `malgun.ttf`를 실행할 때 읽음 | 글꼴(수 MB)을 exe에 넣지 않음 |
| AVIF·HEIC 읽기를 ffmpeg에 맡김 | Rust용 AVIF/HEIC 디코더는 C 라이브러리(dav1d, libheif)가 필요하고 무거움. 어차피 ffmpeg를 넣으므로 재활용 |
| 손실 WebP 저장도 ffmpeg(libwebp) | 순수 Rust `image` 크레이트는 무손실 WebP만 저장 가능 |
| WOFF/WOFF2 인코더는 직접 구현 | 글꼴 전체를 다루는 큰 라이브러리 대신 수백 줄로 해결 |
| PDF 저장도 직접 구현 | 이미지 한 장짜리 PDF는 JPEG를 그대로 넣으면 되므로 약 50줄 |
| ffmpeg는 xz로 압축해서 내장 | 105MB → 약 30MB. 처음 실행할 때 한 번만 풀어놓음 |

## 3. Rust 문법을 C/C++에 빗대어 보기

### `enum`과 `match`: 형식 목록

```rust
pub enum Format { Png, Jpg, Webp, /* ... */ }

pub fn ext(self) -> &'static str {
    match self {
        Png => "png",
        Jpg => "jpg",
        // ...
    }
}
```

C의 `enum` + `switch`와 같습니다. 다만 Rust의 `match`는 **모든 경우를 다 적지 않으면 컴파일 오류**가 납니다. 그래서 새 형식을 추가하면, 처리를 빠뜨린 곳을 컴파일러가 전부 알려 줍니다.

### `Result`와 `?`: 오류 처리

```rust
fn to_sfnt(data: &[u8]) -> Result<Vec<u8>> {
    let n = be16(data, 4)?;   // 실패하면 여기서 바로 오류를 돌려주고 끝
    ...
}
```

C에서 `if (ret < 0) return ret;`를 매번 쓰던 것을 `?` 한 글자가 대신합니다. 오류 메시지는 `bail!("...")`이나 `.context("...")`로 한국어로 붙여 두었습니다. 그래서 GUI의 "실패"에 마우스를 올리면 그 문장이 그대로 보입니다.

### `&dyn Fn(f32)`: 진행률 콜백

```rust
pub struct Ctx<'a> {
    pub progress: &'a dyn Fn(f32),   // C의 함수 포인터 + void* 를 합친 것
    pub cancel: &'a AtomicBool,
    pub opts: &'a Options,
}
```

변환 코드는 "지금 40% 했다"를 `(ctx.progress)(0.4)`로만 알립니다. 그 값을 받아서 무엇을 할지는 부르는 쪽이 정합니다.

- CLI: 터미널에 `40%`를 출력
- GUI: 진행 막대를 갱신

### `Arc<Mutex<T>>`: 스레드끼리 상태 나누기

GUI는 화면이 멈추지 않도록 변환을 **작업 스레드**에서 돌립니다. 그래서 화면 스레드와 작업 스레드가 같은 "진행 상태"를 함께 봐야 합니다.

- `Arc` = 참조 개수를 세는 공유 포인터. C++의 `std::shared_ptr`과 같습니다.
- `Mutex` = 한 번에 한 스레드만 값을 바꾸도록 막는 잠금. C++의 `std::mutex`와 같습니다.

Rust는 이렇게 감싸지 않고 스레드 사이에 값을 넘기면 **컴파일 자체가 되지 않습니다**. 그래서 데이터 경쟁(data race) 버그가 원천적으로 생기지 않습니다.

### `Drop`: 임시 파일 자동 삭제

```rust
impl Drop for TempFile {
    fn drop(&mut self) { let _ = std::fs::remove_file(&self.0); }
}
```

C++의 소멸자(RAII)와 같습니다. 변환 도중 오류로 함수를 빠져나가도 임시 파일이 반드시 지워집니다.

## 4. 변환 한 번이 흘러가는 길 (예: `fconv a.heic -t jpg`)

1. `cli::parse`가 인자를 읽어 `Command::Convert { to: Jpg, ... }`를 만듭니다.
2. `convert_file`이 출력 경로 `a.jpg`를 정합니다. 이미 있으면 `a (1).jpg`로 바꿉니다.
3. `Format::from_path`가 HEIC로 판별하고, 분류가 Image이므로 `image::convert`로 보냅니다.
4. `image::load`에서 HEIC는 ffmpeg로 임시 PNG를 만든 뒤 읽습니다. 이때 사진의 회전 정보(EXIF)도 반영합니다.
5. `image::save`에서 JPG는 투명한 곳을 흰색으로 합성한 뒤, 화질 85로 저장합니다.
6. 실패하면 반쯤 쓰인 `a.jpg`를 지웁니다(`convert()` 안의 정리 코드).

## 5. 직접 구현한 형식들

### WOFF (글꼴 포장 v1)

TTF는 "표(table)" 여러 개로 이루어져 있습니다(`cmap`, `glyf`, `head` …). WOFF는 그 표를 하나씩 zlib으로 압축하고, 맨 앞에 목록을 붙인 형식입니다. 압축했는데 오히려 커지면 원본을 그대로 넣는 것이 명세의 규칙입니다.

### WOFF2

표 전체를 이어 붙인 뒤 brotli로 한 번에 압축합니다. 원래 명세에는 `glyf` 표를 더 잘게 재배치하는 '변형(transform)'이 있습니다. 하지만 명세가 허용하는 '변형 없음(null transform)'으로 저장해 코드를 단순하게 유지했습니다. 변형까지 하면 몇 % 더 작아집니다.

Chrome의 글꼴 검사기(OTS)로 결과물을 검증했고 통과했습니다.

### DXF

vtracer가 따낸 윤곽선을 R12 형식의 `POLYLINE`으로 적습니다. 이미지는 y축이 아래로, CAD는 위로 증가하므로 y를 뒤집습니다.

## 6. 검증한 것

- 단위 테스트 6개: 형식 확장자, 와일드카드, ffmpeg 길이 파싱, base128, 날짜 변환
- 전 분류 실제 변환: PNG/JPG/WEBP/AVIF/SVG/ICO/…, WAV→MP3 등 6종, MOV→MP4/WEBM/MKV/AVI/GIF/MP3, ZIP↔TAR.GZ↔TAR.XZ, TTF→WOFF/WOFF2→TTF
- 결과물은 ffprobe로 코덱·길이·해상도를 확인했습니다.
- 글꼴은 표 단위로 원본과 비교했습니다. `head` 표만 다른데, 이는 WOFF2 해독기가 체크섬 칸을 다시 계산하기 때문이며 정상입니다.
