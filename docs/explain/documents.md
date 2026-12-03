# 문서 변환 추가 + 이미지 변환 점검 (2026-12-03)

> **바뀐 점**: 아래 2장의 "Edge·Word·PowerPoint를 빌려 쓰는 방식"은 없앴습니다. 지금은 모든 문서 변환을 프로그램 안의 Typst 조판 엔진으로 합니다. 자세한 내용은 [typeset.md](typeset.md)를 보세요. 1장(이미지 변환 점검)과 PDF → 이미지 부분은 그대로 유효합니다.

## 1. "이미지는 아예 변환 안 되는 거야?"에 대한 답

**이미지 변환은 됩니다.** 다음 두 경로로 확인했습니다.

- **명령줄**: 1920×1200 JPG 한 장을 PNG·WEBP·AVIF·GIF·BMP·ICO·TIFF·TGA·SVG·PDF로 바꿔 보았습니다. 모두 성공했습니다.
- **창(GUI)**: 디버그 빌드에 넣어 둔 자동 점검 기능으로 확인했습니다. JPG·PNG·AVIF·SVG 파일을 담고 PNG·WEBP로 변환해 모두 "완료"가 떴습니다.

점검하다가 실제 버그를 하나 찾았습니다.

- **증상**: 같은 이름의 파일 두 개(`사진.jpg`, `사진.png`)를 둘 다 PNG로 바꾸면 결과가 꼬였습니다.
- **원인**: 두 작업이 동시에 돌면서, 둘 다 "`사진.png`는 아직 없네"라고 판단하고 같은 파일에 썼습니다. 그래서 하나가 다른 하나를 덮어쓰거나, 원본 `사진.png`를 덮을 수 있었습니다.
- **고침**: 프로그램 전체가 함께 보는 **"쓰는 중인 파일 이름 목록"**(`IN_FLIGHT`)을 만들었습니다.
  - 어떤 작업이 이름을 고르면 그 이름을 목록에 올립니다.
  - 다른 작업은 목록에 있는 이름을 피해서 `사진 (1).png`를 고릅니다.
  - 작업이 끝나면 이름이 자동으로 목록에서 빠집니다. Rust의 `Drop`이 이 일을 하는데, C++의 소멸자와 같습니다.

```rust
// convert/mod.rs (요약)
static IN_FLIGHT: Mutex<Option<HashSet<PathBuf>>> = Mutex::new(None);
//      ↑ 전역 변수. Mutex = 한 번에 한 스레드만 만지게 하는 자물쇠 (C의 pthread_mutex)

pub struct Reserved(pub PathBuf);
impl Drop for Reserved {            // C++의 ~Reserved()
    fn drop(&mut self) { /* 목록에서 self.0 지우기 */ }
}
```

혹시 다른 증상(특정 파일, 특정 형식)이 있었다면 알려 주세요. 그 경우를 따로 재현해 보겠습니다.

## 2. 새로 된 문서 변환

| 변환 | 방법 | 파일 |
|---|---|---|
| PDF → PNG/JPG/WEBP/TIFF | **hayro**(순수 Rust PDF 그리기 엔진)로 쪽마다 그림을 그림 | `convert/pdf.rs` |
| PDF → TXT | **pdf-extract**로 글자를 뽑음 | `convert/pdf.rs` |
| PDF → EPUB | 글자가 있으면 글자 전자책, 스캔본이면 쪽 그림 전자책 | `convert/doc.rs`, `ebook.rs` |
| EPUB → PDF | EPUB(=zip)을 풀고 장(chapter)들을 HTML 하나로 이어 붙인 뒤 Edge로 인쇄 | `convert/ebook.rs`, `web.rs` |
| EPUB → TXT | 장마다 HTML 태그를 벗겨 냄 | `convert/ebook.rs` |
| MD/HTML/TXT → PDF | HTML로 만든 뒤 Edge로 인쇄 | `convert/web.rs` |
| DOC/DOCX/PPT/PPTX → PDF | 설치된 Word·PowerPoint에 "PDF로 내보내기"를 시킴 (없으면 LibreOffice) | `convert/office.rs` |
| DOC/DOCX/PPT/PPTX → 이미지 | 위처럼 PDF를 만든 다음, PDF → 이미지 | `convert/doc.rs` |

### 왜 Edge와 Word를 빌려 쓰나

문서를 **정확하게** 그리려면 두 가지가 필요합니다.

- **글꼴, 줄바꿈, 표, CSS를 해석하는 조판 엔진**: 브라우저 하나만큼 큽니다.
- **Word 문서(.docx) 해석기**: LibreOffice 하나만큼 큽니다.

이것들을 프로그램 안에 넣으면 수백 MB가 됩니다. 그래서 대신 이렇게 합니다.

- **Edge**: Windows 11에 항상 깔려 있습니다. `msedge --headless --print-to-pdf=결과.pdf 파일.html`처럼 **창 없이 PDF로 인쇄**하는 명령을 그대로 씁니다.
- **Word/PowerPoint**: **COM**이라는 Windows 기능으로 원격 조종합니다. PowerShell 스크립트가 "Word를 숨긴 채로 켜고, 문서를 열고, PDF로 내보내고, 닫아라"를 시킵니다.

이렇게 해서 프로그램 크기는 그대로 두고, 결과는 Word나 브라우저에서 직접 인쇄한 것과 똑같이 나옵니다.

### PDF 그리기는 프로그램 안에서

PDF → 이미지는 외부 프로그램 없이 **hayro**로 직접 그립니다. 그래서 늘린 크기는 약 1~2 MB 정도입니다.

PDF 안에 글꼴이 들어 있지 않은 한글 문서가 있으면 글자가 비어 보입니다. 그래서 이런 경우에는 Windows의 `맑은 고딕`(malgun.ttf)을 대신 쓰도록 연결해 두었습니다.

```rust
// convert/pdf.rs (요약) — "이 글꼴 없으면 뭘 쓸까?"라고 물으면 대답하는 함수
FontQuery::Fallback(f) => match 한중일_종류 {
    한국어 => system_font("malgun.ttf"),
    일본어 => system_font("msgothic.ttc"),
    중국어 => system_font("msyh.ttc"),
    ...
}
```

### 여러 쪽짜리를 이미지로 바꾸면

이미지 한 장에는 한 쪽만 담깁니다. 그래서 출력이 다음처럼 나뉩니다.

- **한 쪽짜리**: `보고서.png` 하나만 만듭니다.
- **여러 쪽짜리**: `보고서\` 폴더를 만들고 그 안에 `보고서-01.png`, `보고서-02.png` …를 넣습니다.
  - 폴더 이름도 위의 "쓰는 중인 이름 목록"을 거쳐 정합니다. 그래서 기존 폴더와 겹치면 `보고서 (1)\`처럼 새 이름이 됩니다.

### 안전장치

- **Edge로 인쇄하는 HTML에는 자바스크립트 금지 규칙**(`Content-Security-Policy`)을 넣습니다. EPUB 안에 스크립트가 숨어 있어도 실행되지 않습니다.
- **Word는 읽기 전용으로 엽니다.** 암호가 걸린 문서를 만나면 암호 입력 창을 띄우지 않습니다. 가짜 암호로 바로 실패하게 해서 프로그램이 멈추지 않게 했습니다.
- **변환이 끝나도 Word·PowerPoint를 무조건 끄지는 않습니다.** 사용자가 열어 둔 문서가 있으면 그대로 두고, 없을 때만 끕니다.
- **pdf-extract가 이상한 PDF에서 panic(프로그램 강제 종료)을 내도 버팁니다.** 별도 스레드에서 돌리고 그 스레드만 실패로 처리합니다.
- **창(GUI) 쪽도 같은 방식으로 지킵니다.** 변환 하나가 panic을 내면 `catch_unwind`로 잡아서 "실패"로 표시합니다. 이를 위해 `Cargo.toml`의 `panic = "abort"`를 뺐습니다.

## 3. 검증한 것

| 입력 | 출력 | 결과 |
|---|---|---|
| note.md (한글, 표, 상대 경로 그림) | pdf | 성공, 그림까지 나옴 |
| memo.txt (CP949 인코딩) | pdf | 성공, 한글 정상 |
| page.html | pdf | 성공 |
| book.epub (2장, CSS 색, 그림) | pdf, txt | 성공, 장마다 새 쪽, 제목 색 적용 |
| report.docx (2쪽) | pdf, png | 성공, png는 `report\` 폴더에 2장 |
| deck.pptx (2장) | pdf, jpg | 성공 |
| report2.pdf | txt, epub, png | 성공, 한글 글자 정상 |
| photo.pdf (그림만 있음) | epub, jpg | 성공 (epub은 그림 전자책) |
| photo.pdf | txt | 예상대로 "스캔한 문서일 수 있음" 오류 |

창(GUI)에서도 자동 점검으로 docx·pptx·epub·md → pdf, 여러 쪽 pdf → png(폴더)가 모두 "완료"되는 것을 확인했습니다.
변환 후 Word·PowerPoint가 뒤에 남아 있지 않은 것도 확인했습니다.

**확인하지 못한 것**

- LibreOffice만 있는 PC에서의 변환. 이 PC에는 Office가 있어서 그쪽 길로 가지 않았습니다.
- 수백 쪽짜리 큰 PDF의 속도와 메모리 사용량.
