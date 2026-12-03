# fconv — 가벼운 파일 변환기

창(GUI)과 명령줄(CLI)을 함께 쓰는 Windows용 파일 변환기입니다. Rust로 만들었고, 실행 파일 하나로 동작합니다.

- **이미지**: PNG · JPG · WEBP · AVIF · GIF · BMP · ICO · TIFF · TGA, HEIC(읽기)
- **벡터**: SVG → 이미지, 이미지 → SVG(자동 윤곽선 따기), 이미지 → DXF(CAD), WMF · EMF(옛 Office 그림) → SVG · PDF · 이미지
- **오디오**: MP3 · WAV · OGG · OPUS · M4A · AAC · FLAC, WMA · AIFF · AMR(읽기)
- **비디오**: MP4 · MOV · MKV · WEBM · AVI · GIF, 동영상에서 소리만 뽑기, WMV · FLV · 3GP · TS(MTS·M2TS) · MPG(VOB)(읽기)
- **문서**
  - PDF → PNG · JPG · WEBP · TIFF(쪽마다 한 장), EPUB, TXT
  - DOCX · DOC · ODT · RTF · PPTX · PPT · **HWP · HWPX(한글)** · EPUB · HTML · Markdown → PDF, PNG · JPG · WEBP · TIFF, TXT
  - **HWP · HWPX · DOC · RTF · ODT · EPUB · HTML · Markdown · TXT → DOCX(Word)**
  - TXT → PDF, 이미지 / Markdown → HTML / 이미지 → PDF
- **표 계산**: XLSX · XLS · ODS · CSV(TSV) → PDF, 이미지, XLSX, CSV, HTML
- **자막**: SMI(SAMI) ↔ SRT ↔ VTT ↔ ASS(SSA)
- **압축 파일**: ZIP ↔ 7Z ↔ TAR ↔ TAR.GZ ↔ TAR.XZ, RAR · ALZ · EGG(풀어서 다른 압축 형식으로)
- **글꼴**: TTF/OTF → WOFF · WOFF2, WOFF/WOFF2 → TTF/OTF

DOCM · DOTX · PPSX · XLSM · HWT · TSV 같은 비슷한 확장자도 같은 형식으로 알아봅니다.

오디오·비디오·AVIF·HEIC는 ffmpeg로 처리합니다. 내장 빌드에는 ffmpeg가 들어 있습니다.

### 문서 변환은 프로그램 안에서 끝납니다

Word, PowerPoint, Edge, LibreOffice 같은 다른 프로그램이 **없어도** 됩니다.

- **조판**: 문서를 쪽으로 나누고 글자를 배치하는 일은 프로그램 안에 넣은 조판 엔진 [Typst](https://typst.app)가 합니다.
- **글꼴**: Windows에 깔린 글꼴을 그대로 씁니다. 한글은 맑은 고딕이 기본입니다.
- **문서 읽기**: 각 형식(DOCX, PPTX, EPUB …)은 fconv가 직접 읽습니다.

| 형식 | 옮겨지는 것 | 빠지는 것 |
|---|---|---|
| DOCX | 제목, 굵게/기울임/밑줄/색/크기/글꼴, 정렬, 글머리·번호 목록, 표(칸 합치기, 배경색), 그림, 쪽 나눔, 용지 크기·여백, **머리글·바닥글**(첫 쪽 따로), **쪽 번호·전체 쪽 수**, **각주·미주**, **수식**, **차트**(막대·가로 막대·꺾은선·원형), **구역**(가로 방향 쪽 등) | 도형·글 상자의 자유 배치, 단(여러 칸) 나누기, 변경 내용 추적·메모 |
| ODT | DOCX와 같음 (수식은 LibreOffice 수식 개체, 차트는 내장 차트 개체) | DOCX와 같음 |
| RTF | 글자 모양, 정렬, 목록 기호, 그림(PNG·JPG·**WMF·EMF**), **표**(칸 합치기), **머리글·바닥글, 쪽 번호, 각주, 수식, 구역**, 끼워 넣은 차트(Word가 넣어 둔 그림으로) | 그리기 도형 |
| PPTX | 슬라이드 크기, 배경, 마스터·레이아웃 꾸밈, 글 상자와 글머리, 도형 채우기·테두리, 그림, 표와 **표 스타일**, **선·연결선, 회전·뒤집기, 그라데이션, 둥근 사각형, 차트, SmartArt**, 개체의 미리보기 그림 | 애니메이션·전환, 3D 효과, 그림자 |
| DOC (Word 97–2003) | 제목·스타일, 글자 모양(굵게/기울임/밑줄/취소선/색/형광펜/크기/글꼴/위·아래 첨자), 정렬·들여쓰기·줄 간격, 글머리·번호 목록, **표**(테두리, 배경색, 칸 합치기, 세로 정렬, 제목 행), **그림**(글자처럼 놓인 것·떠 있는 것, WMF·EMF 포함), 각주·미주, 머리글·바닥글, 쪽 번호, 하이퍼링크, 구역(용지 크기·여백·가로 방향) | 도형·글 상자, 단 나누기, 변경 내용 추적·메모 |
| PPT (PowerPoint 97–2003) | 슬라이드 크기, 배경, 마스터 꾸밈, 글 상자와 글머리·들여쓰기·정렬, 글자 모양(색·크기·글꼴·굵게 등), 도형 채우기·테두리·**그라데이션**, 타원·둥근 사각형·선, 회전·뒤집기, 묶은 개체(그룹), 그림 | 애니메이션·전환, 그림자, 3D 효과 |
| HWP · HWPX (한글) | 글자 모양(글꼴·크기·색·굵게 등), 문단 모양(정렬·여백·줄 간격), 개요·문단 번호·글머리표, **표**(칸 합치기, 테두리, 배경색), 그림, 글상자 글, **한글 수식**, 머리말·꼬리말, 쪽 번호, 각주·미주, 하이퍼링크, 용지 크기·여백 | 도형의 자유 배치, 차트, 암호·배포용 문서 |
| EPUB · HTML · Markdown | 제목, 문단, 글자 모양, 목록, 표, 인용, 코드, 그림, **CSS**(태그·클래스·id 규칙의 색·글꼴·크기·굵기·정렬·배경색), **MathML 수식** | 복잡한 CSS(자손 선택자, `:hover`, `@media`, 상자 배치·여백), 자바스크립트 |

- 여러 쪽짜리 문서를 이미지로 바꾸면 `문서` 폴더 안에 `문서-01.png`, `문서-02.png` …로 저장합니다. 한 쪽이면 파일 하나만 만듭니다.
- 이미지 해상도는 150dpi, 화질을 95 이상으로 주면 300dpi입니다.
- PDF → EPUB은 글자를 뽑을 수 있으면 글자 크기를 바꿀 수 있는 전자책으로, 스캔한 PDF면 쪽 그림을 그대로 넣은 전자책으로 만듭니다.
- HTML·EPUB 안의 그림은 파일 안이나 같은 폴더에 있는 것만 씁니다. 인터넷에서 내려받지 않습니다.
- Word와 똑같은 모양을 보장하지는 않습니다. 줄바꿈 위치나 쪽 수가 원본과 조금 다를 수 있습니다.

### Word(DOCX)로 저장

읽은 문서를 Word 파일로 다시 씁니다. 한글(HWP·HWPX)이나 옛 Word(DOC) 문서를 Word에서 고쳐 쓰고 싶을 때 씁니다.

- 옮겨지는 것: 제목 스타일, 글자 모양, 정렬·들여쓰기, 글머리·번호 목록, 표(칸 합치기·테두리·배경색·제목 행), 그림, 각주, 머리글·바닥글, 쪽 번호, 하이퍼링크, 쪽 나눔, 구역(용지 크기·여백·가로 방향)
- 바뀌는 것: 수식은 글자로, 차트는 값 표로 들어갑니다. SVG·WMF·EMF 그림은 PNG로 그려서 넣습니다.

### 표 계산

- XLSX · XLS(Excel 97–2003) · ODS · CSV를 읽습니다. 수식은 다시 계산하지 않고 파일에 저장된 값을 씁니다.
- 셀 표시 형식(천 단위 쉼표, 통화 ₩, 퍼센트, 날짜 `yyyy-mm-dd`, `aaa` 요일 등), 글꼴, 채우기, 테두리, 맞춤, 줄 바꿈, 병합, 열 너비·행 높이, 숨긴 행·열을 옮깁니다.
- PDF·이미지는 시트마다 새 쪽에서 시작하고, 넓은 시트는 가로 방향으로 놓습니다.
- CSV로 저장하면 시트가 여럿일 때 `파일-시트이름.csv`로 나눠 저장합니다(UTF-8, Excel에서 한글이 깨지지 않게 BOM 포함).
- CSV를 읽을 때 쉼표·탭·세미콜론 구분과 UTF-8·CP949(EUC-KR) 인코딩을 자동으로 알아냅니다.

### 자막

- SMI · SRT · VTT · ASS를 서로 바꿉니다. 시간, 줄바꿈, 굵게·기울임·밑줄·글자색을 옮깁니다.
- SMI에 언어가 여러 개 있으면 한국어(KRCC 등)를 고릅니다. CP949로 저장된 옛 자막도 읽습니다.

### 압축 파일

- 7Z는 만들고 풀 수 있습니다(LZMA2).
- RAR · ALZ · EGG는 **풀기만** 합니다. 안의 파일을 ZIP·7Z·TAR 등으로 다시 묶어 줍니다.
  - RAR은 만드는 방법이 공개되지 않은 형식이라 RAR로 저장할 수 없습니다(풀기는 공개된 unRAR 코드 사용).
  - ALZ·EGG는 알집 전용 형식입니다. 저장은 지원하지 않습니다.
- 암호가 걸린 압축 파일은 풀지 못합니다.

## 사용법

### 창으로 쓰기

`fconv.exe`를 더블클릭하고, 파일이나 폴더를 창에 끌어다 놓습니다. 파일마다 출력 형식을 고르거나 **모두 변환 ▸**으로 한 번에 지정한 뒤 **변환 시작**을 누릅니다.
탐색기에서 파일을 `fconv.exe` 아이콘 위로 끌어다 놓아도 그 파일들이 담긴 채로 창이 열립니다.

### 명령줄로 쓰기

```powershell
fconv 사진.heic -t jpg
```

```powershell
fconv *.wav -t mp3 -q 95 -o 변환됨
```

```powershell
fconv 영상.mov 영상.mp4
```

```powershell
fconv 보고서.hwp -t docx
```

```powershell
fconv --list
```

| 옵션 | 뜻 |
|---|---|
| `-t, --to <형식>` | 출력 형식 (png, jpg, mp3, mp4, pdf, docx, xlsx, srt, zip, 7z …) |
| `-o, --out <폴더>` | 저장 폴더 (기본: 원본과 같은 폴더) |
| `-q, --quality <1-100>` | 화질·음질 (기본 85) |
| `-y, --overwrite` | 같은 이름이 있으면 덮어쓰기 (기본은 `이름 (1).png`처럼 새 이름) |
| `--info <파일>` | 이 파일을 무엇으로 바꿀 수 있는지 |

## 빌드

Rust GNU 툴체인(`x86_64-pc-windows-gnu`)으로 빌드합니다. Visual Studio는 필요 없습니다.

가벼운 빌드는 ffmpeg 없이 만듭니다. 이 경우 실행할 때 프로그램 옆이나 PATH에 있는 ffmpeg를 찾아 씁니다.

```powershell
cargo build --release
```

ffmpeg 내장 빌드는 두 단계입니다. 먼저 ffmpeg.exe를 xz로 압축해 `vendor/ffmpeg.exe.xz`를 만들고, 그다음 내장 기능을 켜고 빌드합니다.

```powershell
cargo run --release --example pack_ffmpeg -- C:\경로\ffmpeg.exe
```

```powershell
cargo build --release --features bundled-ffmpeg
```

경로를 생략하면 winget으로 설치한 `Gyan.FFmpeg.Essentials`를 자동으로 찾습니다.
결과물은 `target\release\fconv.exe`입니다.

| 빌드 | 크기 | 비고 |
|---|---|---|
| 가벼운 빌드 | 40.8 MB | ffmpeg는 프로그램 옆이나 PATH에서 찾음 |
| 내장 빌드 | 69.2 MB | ffmpeg 105 MB를 xz로 28 MB까지 압축해서 넣음. 첫 실행 때 약 3초 걸려 풀어놓음 |

### ffmpeg를 찾는 순서

1. 환경변수 `FCONV_FFMPEG`
2. `fconv.exe`와 같은 폴더의 `ffmpeg.exe`
3. 내장판: 처음 쓸 때 `%LOCALAPPDATA%\fconv\`에 한 번 풀어놓음
4. PATH

## 지원하지 않는 것

- PPTX로 저장하기, PDF → DOCX: 지원하지 않습니다. PPT·PPTX를 DOCX로 바꾸는 것도 지원하지 않습니다.
- XLS · ODS로 저장하기: 표 계산은 XLSX·CSV로만 저장합니다.
- RAR · ALZ · EGG로 저장하기: 풀기만 합니다.
- 스캔한 PDF → TXT: 글자 인식(OCR)이 필요해 지원하지 않습니다.
- 암호가 걸린 PDF·Word·한글 문서와 한글 배포용 문서는 열지 못합니다.
- TTF ↔ OTF: 글자 윤곽선 방식(TrueType ↔ CFF)이 달라 단순 변환이 불가능합니다.
- 움직이는 GIF/WebP를 이미지로 변환하면 첫 장면만 저장됩니다.
- AVIF로 저장하면 투명도가 사라집니다.

## 라이선스 참고

내장 빌드에 들어가는 ffmpeg(gyan.dev essentials)는 GPL입니다. 내장 빌드를 다른 사람에게 배포하려면 GPL 조건(소스 제공 등)을 따라야 합니다.
