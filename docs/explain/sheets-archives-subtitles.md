# 표 계산 · DOCX 저장 · 자막 · 7Z/RAR/ALZ/EGG 추가

2026-12-03. "더 추가할 변환이 있는지 검토"한 뒤 고른 기능들을 어떻게 만들었는지 정리합니다.

## 한눈에

| 기능 | 파일 | 크기 | 외부 라이브러리 |
|---|---|---|---|
| 표 계산(XLSX·XLS·ODS·CSV) | `src/convert/sheet/` (mod·numfmt·xlsx·xls·ods) | 약 2,600줄 | 없음 (zip·XML 읽기는 원래 쓰던 것) |
| DOCX로 저장 | `src/convert/typeset/docx_out.rs` | 약 800줄 | 없음 |
| 자막(SMI·SRT·VTT·ASS) | `src/convert/subtitle.rs` | 약 500줄 | 없음 |
| 7Z | `src/convert/archive.rs` | 짧음 | `sevenz-rust2` |
| RAR 풀기 | 〃 | 짧음 | `unrar-ng` (C++ unRAR 코드를 함께 컴파일) |
| EGG 풀기 | 〃 | 짧음 | `unegg` |
| ALZ 풀기 | 〃 | 약 120줄 | `bzip2` (직접 짠 해석기 + 압축 풀기만 빌림) |
| 읽기 전용 확장자 | `src/formats.rs` | 몇 줄 | ffmpeg가 원래 읽을 수 있는 것들 |

모든 새 형식은 원래 구조를 그대로 따릅니다. `formats.rs`의 `targets()`가 "이 형식은 무엇으로 바꿀 수 있나"를 정하고, `convert/mod.rs`가 종류(Category)를 보고 담당 파일로 보냅니다.

---

## 1. 표 계산

### 공통 모델: `Book` → `Sheet` → `SCell`

문서 쪽에서 모든 형식을 `Document` 하나로 모았듯이, 표 계산도 `Book` 하나로 모읍니다.

```rust
pub struct SCell {
    pub val: Val,              // Empty / Num(f64) / Str / Bool / Err
    pub style: Rc<CellStyle>,  // 글꼴·채우기·테두리·맞춤·표시 형식
    pub shown: Option<String>, // 파일이 이미 '보이는 글자'를 알려 주면 그것 (ODS)
    pub runs: Option<Vec<(String, Style)>>, // 한 칸 안에 모양이 섞인 글
}
```

C++로 치면 `Rc<CellStyle>`은 `std::shared_ptr<const CellStyle>`입니다. 같은 모양 칸이 수만 개여도 모양 정보는 하나만 두고 가리키기만 합니다.

`cells`는 `BTreeMap<(행, 열), SCell>`입니다. 빈칸이 대부분인 시트에서 2차원 배열을 만들면 메모리를 낭비하므로, 값이 있는 칸만 (행, 열) 순서로 담습니다. C++의 `std::map<std::pair<u32,u32>, SCell>`과 같습니다.

### 숫자 표시 형식 (`numfmt.rs`)

Excel은 숫자 `0.125`를 저장하고, 화면에는 표시 형식 `0.0%`에 따라 `12.5%`로 보여 줍니다. PDF로 바꾸려면 이 계산을 직접 해야 합니다.

- 형식 코드를 `;`로 나누면 "양수;음수;0;글자" 구역입니다. `[>=100]`처럼 조건이 붙을 수도 있습니다.
- `[Red]`·`[빨강]` 같은 색 지정은 떼어서 글자색으로 씁니다.
- 나머지는 토큰으로 자릅니다: 숫자 자리(`0 # ?`), 소수점, 천 단위 쉼표, `%`, 지수(`E+`), 날짜·시각(`yyyy mm dd hh mm ss AM/PM aaa`), 따옴표 글자.
- `m`은 앞뒤를 보고 판단합니다. `h` 뒤나 `s` 앞이면 '분', 아니면 '월'입니다.

날짜는 숫자입니다. Excel의 날짜 `45994`는 1899-12-31부터 센 날 수, 즉 2025-12-03입니다. Lotus 1-2-3과 맞추려고 **있지도 않은 1900-02-29(60번)** 를 세기 때문에 60보다 큰 수는 하루를 빼야 합니다. 맥용 옛 파일(1904 방식)은 1904-01-01부터 세므로 1461일을 더해서 1900 방식으로 맞춥니다.

반올림도 신경 써야 합니다. Rust의 `format!("{:.1}", 0.25)`는 "짝수 쪽으로 반올림"이라 `0.2`가 나오지만 Excel은 `0.3`입니다. 그래서 `round_half_up`을 따로 만들었습니다.

### 열 너비 (`digit_px`, `width_to_pt`)

Excel의 열 너비 `8.43`은 "기본 글꼴의 숫자 '0'이 몇 개 들어가는가"입니다. 단위가 글자 폭이라서 **기본 글꼴에 따라 실제 폭이 달라집니다**.

- Calibri 11pt: 숫자 폭 7px
- 맑은 고딕 11pt: 숫자 폭 8px

처음에는 7px로 고정했더니 한국어판 Excel 파일의 열이 15%쯤 좁게 나와 숫자가 옆 칸으로 넘쳤습니다. 이제는 기본 글꼴을 읽어 숫자 폭을 구한 뒤 `px = 너비 × 숫자폭`, `pt = px × 0.75`로 바꿉니다.

### 형식마다 읽는 법

| 형식 | 구조 | 특이한 점 |
|---|---|---|
| XLSX | zip 안 XML (`sharedStrings.xml`, `styles.xml`, `sheet1.xml`) | 글자는 공유 문자열 표의 번호로 저장. 색은 테마 색 번호 + 밝기(tint), 그래서 HSL로 바꿔 밝기를 계산 |
| XLS | OLE 상자 안의 BIFF8 레코드(종류 2바이트 + 길이 2바이트 + 내용) | 긴 레코드는 CONTINUE 레코드로 이어짐. 문자열이 그 경계에서 잘리면 새 조각 앞에 '압축 여부' 바이트가 다시 붙음. 숫자는 RK라는 30비트 압축 형식 |
| ODS | zip 안 XML (`content.xml`) | 칸에 '보이는 글자'(`<text:p>`)가 이미 있어서 표시 형식 계산이 필요 없음. 대신 빈 행 100만 개를 "100만 번 반복" 한 줄로 적기도 하므로 끝의 빈 반복은 펼치지 않음 |
| CSV | 글자 | 구분자(쉼표·탭·세미콜론·`|`)를 앞 10줄의 일관성으로 추측. 인코딩은 UTF-8 아니면 CP949 |

ODS → XLSX로 저장할 때는 ODS의 숫자 모양(`<number:percentage-style>` 등)을 XLSX 형식 코드(`0.0%`)로 옮깁니다. 음수만 빨간색 같은 설정은 ODS에서 "조건에 따라 다른 모양을 쓴다(`style:map`)"로 적혀 있는데, 이것을 XLSX의 `양수;음수` 구역으로 합칩니다.

### PDF로 그리기

시트를 `Document`의 표(`Block::Table`)로 바꿔 Typst에 맡깁니다.

- 병합 칸은 `colspan`·`rowspan`이 됩니다.
- 줄 바꿈하지 않는 긴 글은 Excel처럼 **오른쪽 빈칸으로 넘쳐 보이게** colspan을 늘립니다.
- 시트마다 새 구역(`Block::Section`)을 열고, 표가 세로 A4보다 넓으면 가로 방향으로 놓습니다.

Excel이 만든 PDF와 나란히 비교해서 확인했습니다. 남은 차이: 맑은 고딕에는 기울임 글꼴이 없어서 Typst가 기울이지 못함, 넘치지 않는 잘린 글은 잘리는 대신 줄이 바뀜.

---

## 2. DOCX로 저장 (`docx_out.rs`)

문서 읽기는 이미 모든 형식이 `Document` 하나로 모이므로, `Document` → DOCX 쓰기 하나만 만들면 HWP·HWPX·DOC·RTF·ODT·EPUB·HTML·MD·TXT가 한꺼번에 Word로 저장됩니다. 읽기 N개 + 쓰기 1개 구조의 장점입니다.

DOCX는 zip 안의 XML 묶음입니다.

```
word/document.xml   <w:p>(문단) → <w:r>(같은 모양 글자 조각) → <w:t>(글자)
word/styles.xml     기본 글꼴·제목 1~6 모양
word/numbering.xml  글머리표·번호 목록 모양
word/footnotes.xml  각주
word/header2.xml    머리글 (바닥글은 footer4.xml …)
word/media/…        그림
word/_rels/…        "rId3은 media/image1.png" 같은 연결표
```

단위가 여러 개라 헷갈리기 쉽습니다: 쪽·여백·표 폭은 **twip**(1pt = 20), 글자 크기는 **반 pt**(11pt → 22), 그림은 **EMU**(1pt = 12700).

옮기기 까다로웠던 것:

- **구역(가로 쪽 등)**: Word는 쪽 설정(`<w:sectPr>`)을 구역의 **마지막 문단 안에** 적습니다. 그래서 새 구역이 시작될 때 그 앞 구역의 설정을 빈 문단에 담아 닫고, 마지막 구역 설정은 본문 맨 끝에 둡니다.
- **세로로 합친 칸**: Typst 표는 합쳐진 자리를 아예 비워 두지만, Word는 아래 행마다 "위와 이어짐"(`<w:vMerge/>`) 칸을 실제로 놓아야 합니다. 열마다 "몇 행 더 이어지는지"를 기억하면서 채웁니다.
- **번호 목록**: 목록마다 새 번호 인스턴스를 만들고 "1부터 다시"(`startOverride`)를 걸어야, 두 번째 목록이 앞 목록 번호를 이어 세지 않습니다.
- **표 뒤의 표**: Word는 붙어 있는 두 표를 하나로 합쳐 버리므로 사이에 빈 문단을 넣습니다.
- **XML 순서**: Word는 `<w:rPr>` 안 요소의 순서까지 검사합니다(…`sz`, `u`, `shd`, `vertAlign`). 순서가 틀리면 "읽을 수 없는 내용" 경고가 뜹니다.
- **쪽 나눔**: Typst의 `pagebreak(weak: true)`처럼, 쪽 맨 앞에서의 쪽 나눔은 빼서 빈 쪽이 생기지 않게 했습니다.

DOCX로 옮기지 않는 것:

- 수식은 Word 수식(OMML)으로 바꾸지 않고 글자로 넣습니다.
- 차트는 "제목 + 값 표"로 넣습니다.
- SVG·WMF·EMF는 PNG로 그려서 넣습니다(예전 Word도 열 수 있게).
- PPT·PPTX는 슬라이드라서 DOCX 대상에서 뺐습니다.

확인 방법: 테스트(`write_then_read`)에서 만든 DOCX의 모든 XML이 올바른지 검사하고, 우리 DOCX 읽기로 다시 읽어 글자가 그대로인지 봅니다. 실제 HWP·DOC·RTF·ODT 파일을 바꿔 Word로 열고 PDF로 저장해 모양도 비교했습니다.

---

## 3. 자막 (`subtitle.rs`)

네 형식 모두 "언제부터 언제까지 이 글을 보여라"의 목록입니다. 공통 모델 `Cue { start, end, runs }`(시간은 ms)로 읽고 씁니다.

| 형식 | 생김새 | 읽을 때 주의 |
|---|---|---|
| SRT | `00:00:01,000 --> 00:00:03,500` + 글 | 가장 단순. `<b> <i> <u> <font color>` 태그 |
| VTT | SRT와 거의 같고 소수점이 `.`, 맨 위에 `WEBVTT` | 시각 줄 뒤 위치 설정은 무시 |
| SMI | HTML 비슷: `<SYNC Start=1000><P Class=KRCC>글` | 끝 시각이 없어서 **다음 SYNC가 끝**. `&nbsp;`만 있는 SYNC는 "지우기". 언어가 여럿이면 한국어 칸을 고름. CP949 파일이 많음 |
| ASS | `[Events]` 아래 `Dialogue: 0,0:00:01.00,…` | `Format:` 줄이 열 순서를 정함. 글 안의 `{\b1}` `{\i1}` `{\c&HBBGGRR&}` 태그(색이 **BGR** 순서) |

읽은 글은 HTML처럼 겹친 빈칸을 하나로 줄이고 앞뒤 빈칸을 정리합니다(`tidy`). 글자가 하나도 없는 자막(SMI의 "지우기")은 버립니다.

---

## 4. 압축: 7Z, 그리고 RAR·ALZ·EGG가 "풀기만" 되는 이유

| 형식 | 만들기 | 풀기 | 이유 |
|---|---|---|---|
| 7Z | ○ | ○ | 형식과 LZMA 알고리즘이 공개돼 있음 |
| RAR | × | ○ | RAR 압축 방법은 RARLAB의 독점 기술. 공개된 unRAR 코드는 "풀기 전용, 압축기를 만드는 데 쓰지 말 것"이라는 조건으로만 배포됨 |
| EGG | × | ○ | 알집 형식. 푸는 라이브러리는 있지만 만드는 쪽 명세(AZO 압축)는 공개되지 않음 |
| ALZ | × | ○ | 알집 옛 형식. 공식 문서 없이 거꾸로 분석된 구조로만 알려짐 |

풀기만 되는 형식은 "풀어서 ZIP·7Z·TAR로 다시 묶기"로 씁니다. RAR·EGG는 임시 폴더에 풀고 그 폴더를 묶고, ALZ는 파일마다 바로 읽어서 묶습니다.

### RAR을 붙일 때 생긴 링크 오류

`unrar-ng`는 C++ unRAR 코드를 함께 컴파일하는데, 그 빌드 스크립트가 Windows GNU에서도 `pthread`를 따로 링크했습니다. Rust 표준 라이브러리도 winpthread를 이미 넣어 두기 때문에 **같은 함수가 두 번 정의됐다**(`multiple definition of pthread_*`)는 오류가 났습니다.

C++에서 같은 `.cpp`를 두 번 링크하면 나는 오류와 같은 종류입니다. 해결: 그 크레이트를 `patches/unrar-ng-sys`에 복사해 문제의 한 줄을 빼고, `Cargo.toml`의 `[patch.crates-io]`로 원본 대신 쓰게 했습니다.

### ALZ 직접 읽기

ALZ는 단순합니다. `ALZ\x01` 머리 뒤에 `BLZ\x01` 레코드가 파일마다 이어집니다. 각 레코드는 이름 길이, 속성, 시각, 크기 바이트 수, 압축 방식(0 그대로, 1 bzip2, 2 deflate), CRC, 크기들, 이름(CP949), 데이터 순서입니다. 방식 3(알집 전용)과 암호 걸린 파일은 지원하지 않는다고 알립니다.

---

## 5. 읽기 전용 확장자

ffmpeg가 이미 읽을 수 있는 AIFF·AMR·FLV·3GP·TS(MTS·M2TS)·MPG(VOB)를 입력으로 받습니다. 저장 형식으로는 내놓지 않습니다(쓰는 사람이 드물어서 목록만 길어짐).

비슷한 확장자도 같은 형식으로 알아봅니다: DOCM·DOTX → DOCX, PPSX → PPTX, XLSM → XLSX, HWT → HWP, TSV → CSV, SSA → ASS, SAMI → SMI 등.

## 확인한 것

- 단위 테스트: 숫자 표시 형식, 날짜, BIFF 문자열 이어 붙이기, RK 숫자, XLSX 쓰고 다시 읽기, ODS 숫자 모양, 자막 왕복, 7Z 왕복, ALZ 해석, DOCX 쓰고 다시 읽기
- Excel로: fconv가 만든 XLSX(원본 XLSX·XLS·ODS·CSV에서)를 열어 값·표시 형식·병합·열 너비 확인
- Word로: HWP·HWPX·DOC·RTF·ODT → DOCX를 열고 PDF로 저장해 확인
- 반디집으로: fconv가 만든 7Z 무결성 검사 통과

실제 RAR·EGG 견본 파일로는 확인하지 못했습니다(반디집이 RAR·EGG를 만들지 못함). 오류 처리 경로만 확인했습니다.
