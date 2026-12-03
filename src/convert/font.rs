//! 글꼴 변환: TTF/OTF(sfnt) ↔ WOFF ↔ WOFF2
//!
//! - WOFF : 표(table)마다 zlib으로 압축한 포장 형식 → 직접 구현
//! - WOFF2: 전체를 brotli로 압축. 풀기는 woff2 크레이트, 만들기는 직접 구현
//!   (glyf/loca 변형 없이 "null transform"으로 저장 — 명세가 허용하는 방식)

use std::io::Write;
use std::path::Path;

use anyhow::{Context, Result, bail, ensure};

use crate::formats::Format;

pub fn convert(input: &Path, _from: Format, output: &Path, to: Format) -> Result<()> {
    let data = std::fs::read(input)?;
    let sfnt = to_sfnt(&data)?;
    let is_cff = &sfnt[0..4] == b"OTTO";
    let out = match to {
        Format::Ttf if is_cff => bail!("이 글꼴은 OTF(CFF) 방식이라 OTF로만 풀 수 있습니다"),
        Format::Otf if !is_cff => bail!("이 글꼴은 TTF(TrueType) 방식이라 TTF로만 풀 수 있습니다"),
        Format::Ttf | Format::Otf => sfnt,
        Format::Woff => encode_woff(&sfnt)?,
        Format::Woff2 => encode_woff2(&sfnt)?,
        _ => bail!("{}는 글꼴 형식이 아닙니다", to.name()),
    };
    std::fs::write(output, out)?;
    Ok(())
}

/// 어떤 글꼴 파일이든 기본 sfnt(TTF/OTF) 바이트로 만든다.
fn to_sfnt(data: &[u8]) -> Result<Vec<u8>> {
    ensure!(data.len() >= 12, "글꼴 파일이 너무 짧습니다");
    match &data[0..4] {
        b"wOFF" => decode_woff(data),
        b"wOF2" => woff2::convert_woff2_to_ttf(&mut &data[..])
            .map_err(|e| anyhow::anyhow!("WOFF2 해독 실패: {e:?}")),
        b"ttcf" => bail!("글꼴 모음(TTC)은 지원하지 않습니다"),
        [0, 1, 0, 0] | b"OTTO" | b"true" => Ok(data.to_vec()),
        _ => bail!("글꼴 파일이 아닙니다"),
    }
}

// ---------- 작은 바이트 읽기/쓰기 도우미 ----------

fn be16(d: &[u8], o: usize) -> Result<u16> {
    Ok(u16::from_be_bytes(d.get(o..o + 2).context("글꼴 데이터가 잘렸습니다")?.try_into()?))
}
fn be32(d: &[u8], o: usize) -> Result<u32> {
    Ok(u32::from_be_bytes(d.get(o..o + 4).context("글꼴 데이터가 잘렸습니다")?.try_into()?))
}
fn pad4(n: usize) -> usize {
    (n + 3) & !3
}
fn put16(v: &mut Vec<u8>, x: u16) {
    v.extend_from_slice(&x.to_be_bytes());
}
fn put32(v: &mut Vec<u8>, x: u32) {
    v.extend_from_slice(&x.to_be_bytes());
}

/// sfnt 안의 표 하나
struct Table<'a> {
    tag: [u8; 4],
    checksum: u32,
    data: &'a [u8],
}

fn read_tables(sfnt: &[u8]) -> Result<Vec<Table<'_>>> {
    let n = be16(sfnt, 4)? as usize;
    let mut tables = Vec::with_capacity(n);
    for i in 0..n {
        let rec = 12 + i * 16;
        let tag: [u8; 4] = sfnt.get(rec..rec + 4).context("표 목록이 잘렸습니다")?.try_into()?;
        let checksum = be32(sfnt, rec + 4)?;
        let off = be32(sfnt, rec + 8)? as usize;
        let len = be32(sfnt, rec + 12)? as usize;
        let data = sfnt.get(off..off + len).context("표 데이터가 파일 밖을 가리킵니다")?;
        tables.push(Table { tag, checksum, data });
    }
    tables.sort_by_key(|t| t.tag);
    Ok(tables)
}

/// 표 목록으로 sfnt 파일을 조립한다.
fn build_sfnt(flavor: u32, tables: &[(/*tag*/ [u8; 4], /*checksum*/ u32, Vec<u8>)]) -> Vec<u8> {
    let n = tables.len() as u16;
    let mut entry_selector = 0u16;
    while (1u32 << (entry_selector + 1)) <= n as u32 {
        entry_selector += 1;
    }
    let search_range = (1u16 << entry_selector) * 16;
    let mut out = Vec::new();
    put32(&mut out, flavor);
    put16(&mut out, n);
    put16(&mut out, search_range);
    put16(&mut out, entry_selector);
    put16(&mut out, n * 16 - search_range);
    let mut offset = 12 + 16 * tables.len();
    for (tag, checksum, data) in tables {
        out.extend_from_slice(tag);
        put32(&mut out, *checksum);
        put32(&mut out, offset as u32);
        put32(&mut out, data.len() as u32);
        offset += pad4(data.len());
    }
    for (_, _, data) in tables {
        out.extend_from_slice(data);
        out.resize(pad4(out.len()), 0);
    }
    out
}

fn sfnt_total_size(tables: &[Table]) -> u32 {
    (12 + 16 * tables.len() + tables.iter().map(|t| pad4(t.data.len())).sum::<usize>()) as u32
}

// ---------- WOFF 1 ----------

fn encode_woff(sfnt: &[u8]) -> Result<Vec<u8>> {
    let flavor = be32(sfnt, 0)?;
    let tables = read_tables(sfnt)?;
    let header_len = 44 + 20 * tables.len();

    let mut dir = Vec::new();
    let mut body = Vec::new();
    for t in &tables {
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
        z.write_all(t.data)?;
        let comp = z.finish()?;
        // 압축해도 작아지지 않으면 원본 그대로 넣는다 (명세 규칙)
        let stored: &[u8] = if comp.len() < t.data.len() { &comp } else { t.data };
        dir.extend_from_slice(&t.tag);
        put32(&mut dir, (header_len + body.len()) as u32);
        put32(&mut dir, stored.len() as u32);
        put32(&mut dir, t.data.len() as u32);
        put32(&mut dir, t.checksum);
        body.extend_from_slice(stored);
        body.resize(pad4(body.len()), 0);
    }

    let mut out = Vec::with_capacity(header_len + body.len());
    out.extend_from_slice(b"wOFF");
    put32(&mut out, flavor);
    put32(&mut out, (header_len + body.len()) as u32);
    put16(&mut out, tables.len() as u16);
    put16(&mut out, 0);
    put32(&mut out, sfnt_total_size(&tables));
    put16(&mut out, 1); // 글꼴 버전 (major)
    put16(&mut out, 0);
    for _ in 0..5 {
        put32(&mut out, 0); // 메타데이터·개인 데이터 없음
    }
    out.extend_from_slice(&dir);
    out.extend_from_slice(&body);
    Ok(out)
}

fn decode_woff(d: &[u8]) -> Result<Vec<u8>> {
    let flavor = be32(d, 4)?;
    let n = be16(d, 12)? as usize;
    let mut tables = Vec::with_capacity(n);
    for i in 0..n {
        let e = 44 + i * 20;
        let tag: [u8; 4] = d.get(e..e + 4).context("WOFF 표 목록이 잘렸습니다")?.try_into()?;
        let off = be32(d, e + 4)? as usize;
        let comp_len = be32(d, e + 8)? as usize;
        let orig_len = be32(d, e + 12)? as usize;
        let checksum = be32(d, e + 16)?;
        let raw = d.get(off..off + comp_len).context("WOFF 표 데이터가 잘렸습니다")?;
        let data = if comp_len < orig_len {
            let mut out = Vec::with_capacity(orig_len);
            std::io::Read::read_to_end(&mut flate2::read::ZlibDecoder::new(raw), &mut out)?;
            ensure!(out.len() == orig_len, "WOFF 표 크기가 맞지 않습니다");
            out
        } else {
            raw.to_vec()
        };
        tables.push((tag, checksum, data));
    }
    tables.sort_by_key(|t| t.0);
    Ok(build_sfnt(flavor, &tables))
}

// ---------- WOFF 2 ----------

/// WOFF2 명세의 "알려진 표 이름" 목록 (번호 하나로 이름 4바이트를 대신한다)
const KNOWN_TAGS: [&[u8; 4]; 63] = [
    b"cmap", b"head", b"hhea", b"hmtx", b"maxp", b"name", b"OS/2", b"post", b"cvt ", b"fpgm",
    b"glyf", b"loca", b"prep", b"CFF ", b"VORG", b"EBDT", b"EBLC", b"gasp", b"hdmx", b"kern",
    b"LTSH", b"PCLT", b"VDMX", b"vhea", b"vmtx", b"BASE", b"GDEF", b"GPOS", b"GSUB", b"EBSC",
    b"JSTF", b"MATH", b"CBDT", b"CBLC", b"COLR", b"CPAL", b"SVG ", b"sbix", b"acnt", b"avar",
    b"bdat", b"bloc", b"bsln", b"cvar", b"fdsc", b"feat", b"fmtx", b"fvar", b"gvar", b"hsty",
    b"just", b"lcar", b"mort", b"morx", b"opbd", b"prop", b"trak", b"Zapf", b"Silf", b"Glat",
    b"Gloc", b"Feat", b"Sill",
];

/// 7비트씩 끊어 쓰는 가변 길이 정수 (UIntBase128)
fn put_base128(v: &mut Vec<u8>, mut x: u32) {
    let mut bytes = [0u8; 5];
    let mut n = 0;
    loop {
        bytes[n] = (x & 0x7f) as u8;
        n += 1;
        x >>= 7;
        if x == 0 {
            break;
        }
    }
    for i in (0..n).rev() {
        v.push(bytes[i] | if i > 0 { 0x80 } else { 0 });
    }
}

fn encode_woff2(sfnt: &[u8]) -> Result<Vec<u8>> {
    let flavor = be32(sfnt, 0)?;
    let mut tables = read_tables(sfnt)?;
    // 명세: loca는 반드시 glyf 바로 뒤에 와야 한다
    if let Some(li) = tables.iter().position(|t| &t.tag == b"loca") {
        let loca = tables.remove(li);
        let gi = tables.iter().position(|t| &t.tag == b"glyf").context("loca는 있는데 glyf가 없습니다")?;
        tables.insert(gi + 1, loca);
    }

    let mut dir = Vec::new();
    let mut stream = Vec::new();
    for t in &tables {
        let is_glyf_loca = &t.tag == b"glyf" || &t.tag == b"loca";
        // 변형 번호: glyf/loca는 3(변형 없음), 나머지는 0(변형 없음)
        let version: u8 = if is_glyf_loca { 3 } else { 0 };
        match KNOWN_TAGS.iter().position(|k| **k == t.tag) {
            Some(i) => dir.push(i as u8 | (version << 6)),
            None => {
                dir.push(63 | (version << 6));
                dir.extend_from_slice(&t.tag);
            }
        }
        put_base128(&mut dir, t.data.len() as u32);
        stream.extend_from_slice(t.data); // WOFF2 안에서는 표 사이에 패딩이 없다
    }

    // 큰 글꼴(한글 등)은 최고 품질 압축이 오래 걸리므로 조금 낮춘다
    let quality = if stream.len() > 4 << 20 { 9 } else { 11 };
    let mut comp = Vec::new();
    {
        let mut w = brotli::CompressorWriter::new(&mut comp, 1 << 16, quality, 22);
        w.write_all(&stream)?;
    }

    let header_len = 48;
    let mut total = header_len + dir.len() + comp.len();
    total = pad4(total);
    let mut out = Vec::with_capacity(total);
    out.extend_from_slice(b"wOF2");
    put32(&mut out, flavor);
    put32(&mut out, total as u32);
    put16(&mut out, tables.len() as u16);
    put16(&mut out, 0);
    put32(&mut out, sfnt_total_size(&tables));
    put32(&mut out, comp.len() as u32);
    put16(&mut out, 1);
    put16(&mut out, 0);
    for _ in 0..5 {
        put32(&mut out, 0);
    }
    out.extend_from_slice(&dir);
    out.extend_from_slice(&comp);
    out.resize(total, 0);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base128() {
        let mut v = Vec::new();
        put_base128(&mut v, 63);
        assert_eq!(v, [63]);
        v.clear();
        put_base128(&mut v, 0x3fff);
        assert_eq!(v, [0xff, 0x7f]);
    }
}
