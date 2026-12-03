//! 압축 파일 형식 바꾸기 (ZIP ↔ 7Z ↔ TAR ↔ TAR.GZ ↔ TAR.XZ, RAR·ALZ·EGG → 나머지).
//! 대부분은 압축을 디스크에 풀지 않고, 항목을 하나씩 읽어 바로 새 압축 파일에 쓴다.
//! RAR·EGG는 풀어 주는 라이브러리가 '폴더에 풀기'만 하므로 임시 폴더에 풀었다가 다시 묶는다.
//! RAR·ALZ·EGG는 만드는 방법이 공개되지 않았거나(RAR은 라이선스가 풀기만 허락) 쓰는 곳이 없어 풀기만 한다.

use std::fs::File;
use std::io::{BufReader, BufWriter, Read, Seek, Write};
use std::path::Path;
use std::sync::atomic::Ordering;

use anyhow::{Context, Result, bail};
use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use lzma_rust2::{XzOptions, XzReader, XzWriter};

use super::Ctx;
use crate::formats::Format;

pub fn convert(input: &Path, from: Format, output: &Path, to: Format, ctx: &Ctx) -> Result<()> {
    let mut out = Out::create(output, to)?;
    match from {
        Format::Zip => {
            let mut zip = zip::ZipArchive::new(BufReader::new(File::open(input)?))
                .context("ZIP 파일을 열 수 없습니다")?;
            let n = zip.len();
            for i in 0..n {
                check_cancel(ctx)?;
                let mut entry = zip.by_index(i)?;
                let Some(name) = entry.enclosed_name() else { continue };
                let name = name.to_string_lossy().replace('\\', "/");
                let mtime = entry.last_modified().map(unix_from_zip).unwrap_or(0);
                if entry.is_dir() {
                    out.add_dir(&name, mtime)?;
                } else {
                    let size = entry.size();
                    let mode = entry.unix_mode();
                    out.add_file(&name, size, mode, mtime, &mut entry)?;
                }
                (ctx.progress)((i + 1) as f32 / n.max(1) as f32);
            }
        }
        Format::Tar | Format::TarGz | Format::TarXz => {
            let total = std::fs::metadata(input)?.len().max(1);
            let read_counter = std::cell::Cell::new(0u64);
            let file = Counting { inner: BufReader::new(File::open(input)?), count: &read_counter };
            let reader: Box<dyn Read> = match from {
                Format::TarGz => Box::new(GzDecoder::new(file)),
                Format::TarXz => Box::new(XzReader::new(file, true)),
                _ => Box::new(file),
            };
            let mut ar = tar::Archive::new(reader);
            for entry in ar.entries().context("TAR 파일을 열 수 없습니다")? {
                check_cancel(ctx)?;
                let mut entry = entry?;
                let name = entry.path()?.to_string_lossy().replace('\\', "/");
                let kind = entry.header().entry_type();
                let mtime = entry.header().mtime().unwrap_or(0);
                if kind.is_dir() {
                    out.add_dir(&name, mtime)?;
                } else if kind.is_file() {
                    let size = entry.header().size()?;
                    let mode = entry.header().mode().ok();
                    out.add_file(&name, size, mode, mtime, &mut entry)?;
                }
                // 링크·장치 파일 등은 ZIP에 담을 수 없으므로 건너뛴다
                (ctx.progress)((read_counter.get() as f64 / total as f64).min(0.99) as f32);
            }
        }
        Format::SevenZ => {
            use sevenz_rust2::{ArchiveReader, Error as SzError, Password};
            let mut ar = match ArchiveReader::new(BufReader::new(File::open(input)?), Password::empty()) {
                Ok(a) => a,
                Err(SzError::PasswordRequired | SzError::MaybeBadPassword(_)) => bail!("암호가 걸린 7Z 파일은 풀 수 없습니다"),
                Err(e) => bail!("7Z 파일을 열 수 없습니다: {e}"),
            };
            let n = ar.archive().files.len().max(1);
            let mut done = 0;
            let mut failed: Option<anyhow::Error> = None;
            let r = ar.for_each_entries(|e, r| {
                let step = (|| -> Result<()> {
                    check_cancel(ctx)?;
                    let name = e.name.replace('\\', "/");
                    let mtime = if e.has_last_modified_date { unix_from_system(e.last_modified_date.into()) } else { 0 };
                    if e.is_directory {
                        out.add_dir(&name, mtime)
                    } else {
                        out.add_file(&name, e.size, None, mtime, r)
                    }
                })();
                done += 1;
                (ctx.progress)(done as f32 / n as f32);
                match step {
                    Ok(()) => Ok(true),
                    Err(err) => {
                        failed = Some(err);
                        Ok(false)
                    }
                }
            });
            if let Some(e) = failed {
                return Err(e);
            }
            match r {
                Ok(()) => {}
                Err(SzError::PasswordRequired | SzError::MaybeBadPassword(_)) => bail!("암호가 걸린 7Z 파일은 풀 수 없습니다"),
                Err(e) => bail!("7Z 파일을 푸는 중 오류: {e}"),
            }
        }
        Format::Alz => alz(input, &mut out, ctx)?,
        Format::Rar | Format::Egg => {
            let tmp = TempDir::new()?;
            if from == Format::Rar {
                unrar_ng::Archive::new(&input.to_path_buf())
                    .open_for_processing()
                    .and_then(|a| a.extract_all(&tmp.0))
                    .map_err(|e| {
                        let m = e.to_string();
                        if m.to_ascii_lowercase().contains("password") {
                            anyhow::anyhow!("암호가 걸린 RAR 파일은 풀 수 없습니다")
                        } else {
                            anyhow::anyhow!("RAR 파일을 풀 수 없습니다: {m}")
                        }
                    })?;
            } else {
                let mut ar = unegg::archive::EggArchive::open(BufReader::new(File::open(input)?))
                    .map_err(|e| anyhow::anyhow!("EGG 파일을 열 수 없습니다: {e}"))?;
                if ar.is_encrypted || ar.entries.iter().any(|e| e.encrypt_info.is_some()) {
                    bail!("암호가 걸린 EGG 파일은 풀 수 없습니다");
                }
                unegg::extract::extract_all(&mut ar, &tmp.0, None, false).map_err(|e| anyhow::anyhow!("EGG 파일을 푸는 중 오류: {e}"))?;
            }
            (ctx.progress)(0.5);
            check_cancel(ctx)?;
            pack_dir(&tmp.0, &mut out, ctx)?;
        }
        _ => bail!("압축 파일이 아닙니다"),
    }
    out.finish()
}

/// 변환이 끝나면 지워지는 임시 폴더
struct TempDir(std::path::PathBuf);

impl TempDir {
    fn new() -> Result<TempDir> {
        static N: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = N.fetch_add(1, Ordering::Relaxed);
        let p = std::env::temp_dir().join(format!("fconv-{}-{n}", std::process::id()));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p)?;
        Ok(TempDir(p))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn unix_from_system(t: std::time::SystemTime) -> u64 {
    t.duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
}

/// 폴더 안의 모든 것을 이름 순서대로 압축 파일에 담는다
fn pack_dir(root: &Path, out: &mut Out, ctx: &Ctx) -> Result<()> {
    fn walk(dir: &Path, rel: &str, list: &mut Vec<(String, std::path::PathBuf, bool)>) -> Result<()> {
        let mut items: Vec<_> = std::fs::read_dir(dir)?.collect::<std::io::Result<_>>()?;
        items.sort_by_key(|e| e.file_name());
        for e in items {
            let name = format!("{rel}{}", e.file_name().to_string_lossy());
            if e.file_type()?.is_dir() {
                list.push((name.clone(), e.path(), true));
                walk(&e.path(), &format!("{name}/"), list)?;
            } else {
                list.push((name, e.path(), false));
            }
        }
        Ok(())
    }
    let mut list = Vec::new();
    walk(root, "", &mut list)?;
    let n = list.len().max(1);
    for (k, (name, path, is_dir)) in list.into_iter().enumerate() {
        check_cancel(ctx)?;
        let meta = std::fs::metadata(&path)?;
        let mtime = meta.modified().map_or(0, unix_from_system);
        if is_dir {
            out.add_dir(&name, mtime)?;
        } else {
            out.add_file(&name, meta.len(), None, mtime, &mut BufReader::new(File::open(&path)?))?;
        }
        (ctx.progress)(0.5 + 0.5 * (k + 1) as f32 / n as f32);
    }
    Ok(())
}

/// ALZ(알집의 옛 형식) 읽기.
/// 머리 "ALZ\x01"(8바이트) 뒤에 항목마다 "BLZ\x01" 기록이 이어지고, "CLZ\x01"(목록)이나 "ELZ\x01"(설명)에서 끝난다.
///   이름 길이(2) 속성(1) 날짜(4, MS-DOS 형식) 표시(1) 빈칸(1)
///   [표시의 위 4비트가 크기 칸의 바이트 수(1·2·4·8). 0이 아니면] 압축 방식(1) 빈칸(1) CRC(4) 압축 크기 원래 크기
///   이름(CP949) → 데이터
/// 압축 방식: 0 그대로, 1 bzip2, 2 deflate. (3은 deflate를 비틀어 둔 아주 옛 방식이라 지원하지 않는다)
fn alz(input: &Path, out: &mut Out, ctx: &Ctx) -> Result<()> {
    let total = std::fs::metadata(input)?.len().max(1);
    let mut f = BufReader::new(File::open(input)?);
    let mut head = [0u8; 8];
    f.read_exact(&mut head).context("ALZ 파일이 아닙니다")?;
    if &head[..4] != b"ALZ\x01" {
        bail!("ALZ 파일이 아닙니다");
    }
    let mut pos = 8u64;
    loop {
        check_cancel(ctx)?;
        let mut sig = [0u8; 4];
        match f.read_exact(&mut sig) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => break,
            Err(e) => return Err(e.into()),
        }
        match &sig {
            b"BLZ\x01" => {}
            b"CLZ\x01" | b"ELZ\x01" => break,
            _ => bail!("ALZ 파일이 망가졌습니다"),
        }
        let mut h = [0u8; 9];
        f.read_exact(&mut h)?;
        let name_len = u16::from_le_bytes([h[0], h[1]]) as usize;
        let attrs = h[2];
        let dos = u32::from_le_bytes([h[3], h[4], h[5], h[6]]);
        let flags = h[7];
        let width = (flags >> 4) as usize;
        let (mut method, mut crc, mut csize, mut size) = (0u8, 0u32, 0u64, 0u64);
        pos += 13;
        if width != 0 {
            if !matches!(width, 1 | 2 | 4 | 8) {
                bail!("ALZ 파일이 망가졌습니다");
            }
            let mut m = vec![0u8; 6 + 2 * width];
            f.read_exact(&mut m)?;
            method = m[0];
            crc = u32::from_le_bytes([m[2], m[3], m[4], m[5]]);
            let num = |b: &[u8]| b.iter().rev().fold(0u64, |v, &x| v << 8 | x as u64);
            csize = num(&m[6..6 + width]);
            size = num(&m[6 + width..]);
            pos += m.len() as u64;
        }
        let mut raw = vec![0u8; name_len];
        f.read_exact(&mut raw)?;
        pos += name_len as u64;
        let name = match std::str::from_utf8(&raw) {
            Ok(s) => s.to_string(),
            Err(_) => encoding_rs::EUC_KR.decode(&raw).0.into_owned(),
        }
        .replace('\\', "/");
        // MS-DOS 날짜(현지 시각) → ZIP 날짜 모양과 같으므로 같은 함수로 바꾼다
        let mtime = zip::DateTime::try_from_msdos((dos >> 16) as u16, dos as u16).map_or(0, unix_from_zip);
        if attrs & 0x10 != 0 {
            out.add_dir(&name, mtime)?;
        } else {
            if flags & 1 != 0 {
                bail!("암호가 걸린 ALZ 파일은 풀 수 없습니다");
            }
            let data = (&mut f).take(csize);
            let mut r: Box<dyn Read + '_> = match method {
                0 => Box::new(data),
                1 => Box::new(bzip2::read::BzDecoder::new(data)),
                2 => Box::new(flate2::read::DeflateDecoder::new(data)),
                m => bail!("이 ALZ 파일의 압축 방식({m})은 지원하지 않습니다"),
            };
            let mut check = Crc { inner: &mut r, crc: flate2::Crc::new() };
            out.add_file(&name, size, None, mtime, &mut check)?;
            if check.crc.sum() != crc {
                bail!("ALZ 파일이 망가졌습니다 (CRC가 맞지 않음: {name})");
            }
            drop(r);
        }
        pos += csize;
        // 압축 해제기가 데이터를 덜 읽었을 수 있으니 다음 기록 자리로 정확히 옮긴다
        f.seek(std::io::SeekFrom::Start(pos))?;
        (ctx.progress)((pos as f64 / total as f64).min(0.99) as f32);
    }
    Ok(())
}

/// 읽으면서 CRC-32를 함께 계산하는 래퍼
struct Crc<'a, R: Read + ?Sized> {
    inner: &'a mut R,
    crc: flate2::Crc,
}

impl<R: Read + ?Sized> Read for Crc<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.crc.update(&buf[..n]);
        Ok(n)
    }
}

fn check_cancel(ctx: &Ctx) -> Result<()> {
    if ctx.cancel.load(Ordering::Relaxed) {
        bail!("취소됨");
    }
    Ok(())
}

/// 읽은 바이트 수를 세는 래퍼 (TAR 진행률 표시용)
struct Counting<'a, R> {
    inner: R,
    count: &'a std::cell::Cell<u64>,
}

impl<R: Read> Read for Counting<'_, R> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.count.set(self.count.get() + n as u64);
        Ok(n)
    }
}

/// 출력 압축 파일 (형식별로 쓰는 방법이 달라 열거형으로 감쌌다)
enum Out {
    Zip(zip::ZipWriter<BufWriter<File>>),
    Tar(tar::Builder<BufWriter<File>>),
    TarGz(tar::Builder<GzEncoder<BufWriter<File>>>),
    TarXz(tar::Builder<XzWriter<BufWriter<File>>>),
    SevenZ(sevenz_rust2::ArchiveWriter<File>),
}

impl Out {
    fn create(path: &Path, to: Format) -> Result<Out> {
        let w = BufWriter::new(File::create(path)?);
        Ok(match to {
            Format::Zip => Out::Zip(zip::ZipWriter::new(w)),
            Format::Tar => Out::Tar(tar::Builder::new(w)),
            Format::TarGz => Out::TarGz(tar::Builder::new(GzEncoder::new(w, Compression::default()))),
            Format::TarXz => Out::TarXz(tar::Builder::new(XzWriter::new(w, XzOptions::with_preset(6))?)),
            Format::SevenZ => {
                drop(w);
                Out::SevenZ(sevenz_rust2::ArchiveWriter::create(path).context("7Z 파일을 만들 수 없습니다")?)
            }
            _ => bail!("{}는 압축 형식이 아닙니다", to.name()),
        })
    }

    fn add_dir(&mut self, name: &str, mtime: u64) -> Result<()> {
        let name = format!("{}/", name.trim_end_matches('/'));
        match self {
            Out::Zip(z) => z.add_directory(name, zip_opts(Some(0o755), 0, mtime))?,
            Out::Tar(b) => tar_dir(b, &name, mtime)?,
            Out::TarGz(b) => tar_dir(b, &name, mtime)?,
            Out::TarXz(b) => tar_dir(b, &name, mtime)?,
            Out::SevenZ(w) => {
                let mut e = sevenz_rust2::ArchiveEntry::new_directory(name.trim_end_matches('/'));
                set_7z_time(&mut e, mtime);
                w.push_archive_entry::<&[u8]>(e, None)?;
            }
        }
        Ok(())
    }

    fn add_file(&mut self, name: &str, size: u64, mode: Option<u32>, mtime: u64, r: &mut dyn Read) -> Result<()> {
        match self {
            Out::Zip(z) => {
                z.start_file(name, zip_opts(mode, size, mtime))?;
                std::io::copy(r, z)?;
            }
            Out::Tar(b) => tar_file(b, name, size, mode, mtime, r)?,
            Out::TarGz(b) => tar_file(b, name, size, mode, mtime, r)?,
            Out::TarXz(b) => tar_file(b, name, size, mode, mtime, r)?,
            Out::SevenZ(w) => {
                let mut e = sevenz_rust2::ArchiveEntry::new_file(name);
                set_7z_time(&mut e, mtime);
                w.push_archive_entry(e, Some(r))?;
            }
        }
        Ok(())
    }

    fn finish(self) -> Result<()> {
        match self {
            Out::Zip(z) => {
                z.finish()?.flush()?;
            }
            Out::Tar(b) => b.into_inner()?.flush()?,
            Out::TarGz(b) => b.into_inner()?.finish()?.flush()?,
            Out::TarXz(b) => b.into_inner()?.finish()?.flush()?,
            Out::SevenZ(w) => {
                w.finish()?;
            }
        }
        Ok(())
    }
}

fn set_7z_time(e: &mut sevenz_rust2::ArchiveEntry, mtime: u64) {
    if mtime > 0 && let Ok(t) = (std::time::UNIX_EPOCH + std::time::Duration::from_secs(mtime)).try_into() {
        e.last_modified_date = t;
        e.has_last_modified_date = true;
    }
}

fn zip_opts(mode: Option<u32>, size: u64, mtime: u64) -> zip::write::SimpleFileOptions {
    let mut o = zip::write::SimpleFileOptions::default()
        .compression_method(zip::CompressionMethod::Deflated)
        .large_file(size >= 0xFFFF_FFFF);
    if let Some(dt) = zip_from_unix(mtime) {
        o = o.last_modified_time(dt);
    }
    if let Some(m) = mode {
        o = o.unix_permissions(m & 0o7777);
    }
    o
}

fn tar_dir<W: Write>(b: &mut tar::Builder<W>, name: &str, mtime: u64) -> Result<()> {
    let mut h = tar::Header::new_gnu();
    h.set_mtime(mtime);
    h.set_entry_type(tar::EntryType::Directory);
    h.set_mode(0o755);
    h.set_size(0);
    b.append_data(&mut h, name, std::io::empty())?;
    Ok(())
}

fn tar_file<W: Write>(b: &mut tar::Builder<W>, name: &str, size: u64, mode: Option<u32>, mtime: u64, r: &mut dyn Read) -> Result<()> {
    let mut h = tar::Header::new_gnu();
    h.set_mtime(mtime);
    h.set_entry_type(tar::EntryType::Regular);
    h.set_mode(mode.map(|m| m & 0o7777).filter(|m| *m != 0).unwrap_or(0o644));
    h.set_size(size);
    b.append_data(&mut h, name, r)?;
    Ok(())
}

// ---------- 날짜 변환: ZIP은 "연월일 시분초", TAR는 "1970년부터 지난 초" ----------

/// 그레고리력 날짜 → 1970-01-01부터 지난 일수 (Howard Hinnant의 공식)
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (yoe + era * 400 + if m <= 2 { 1 } else { 0 }, m, d)
}

/// 현지 시각 - UTC (초). ZIP은 현지 시각, TAR는 UTC로 시간을 적기 때문에 필요하다.
fn local_offset_secs() -> i64 {
    #[cfg(windows)]
    unsafe {
        use windows_sys::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
        let mut tz: TIME_ZONE_INFORMATION = std::mem::zeroed();
        // 반환값 2 = 지금 일광절약시간 적용 중
        let r = GetTimeZoneInformation(&mut tz);
        let bias = tz.Bias + if r == 2 { tz.DaylightBias } else { tz.StandardBias };
        -(bias as i64) * 60
    }
    #[cfg(not(windows))]
    0
}

fn unix_from_zip(dt: zip::DateTime) -> u64 {
    let days = days_from_civil(dt.year() as i64, dt.month() as i64, dt.day() as i64);
    let local = days * 86400 + dt.hour() as i64 * 3600 + dt.minute() as i64 * 60 + dt.second() as i64;
    (local - local_offset_secs()).max(0) as u64
}

fn zip_from_unix(secs: u64) -> Option<zip::DateTime> {
    let secs = secs as i64 + local_offset_secs();
    let (y, m, d) = civil_from_days(secs.div_euclid(86400));
    let t = secs.rem_euclid(86400);
    // ZIP 날짜는 1980~2107년만 표현할 수 있다
    zip::DateTime::from_date_and_time(
        u16::try_from(y).ok()?, m as u8, d as u8, (t / 3600) as u8, (t / 60 % 60) as u8, (t % 60) as u8,
    )
    .ok()
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};
    use std::sync::atomic::AtomicBool;

    use super::super::{Ctx, Options};
    use crate::formats::Format;

    fn ctx_run(f: impl FnOnce(&Ctx)) {
        let cancel = AtomicBool::new(false);
        let opts = Options::default();
        f(&Ctx { progress: &|_| {}, cancel: &cancel, opts: &opts });
    }

    /// ZIP 안의 (이름, 내용) 목록
    fn zip_list(p: &std::path::Path) -> Vec<(String, Vec<u8>)> {
        let mut z = zip::ZipArchive::new(std::fs::File::open(p).unwrap()).unwrap();
        (0..z.len())
            .map(|i| {
                let mut e = z.by_index(i).unwrap();
                let mut v = Vec::new();
                e.read_to_end(&mut v).unwrap();
                (e.name().unwrap().to_string(), v)
            })
            .collect()
    }

    fn tmp(name: &str) -> std::path::PathBuf {
        let d = std::env::temp_dir().join(format!("fconv-test-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        d.join(name)
    }

    #[test]
    fn seven_z_round_trip() {
        let sz = tmp("a.7z");
        let mut out = super::Out::create(&sz, Format::SevenZ).unwrap();
        out.add_dir("폴더", 1_700_000_000).unwrap();
        out.add_file("폴더/글.txt", 6, None, 1_700_000_000, &mut &b"hello!"[..]).unwrap();
        out.finish().unwrap();
        let z = tmp("a.zip");
        ctx_run(|c| super::convert(&sz, Format::SevenZ, &z, Format::Zip, c).unwrap());
        let mut l = zip_list(&z);
        l.sort();
        assert_eq!(l, vec![("폴더/".to_string(), vec![]), ("폴더/글.txt".to_string(), b"hello!".to_vec())]);
    }

    #[test]
    fn alz_entries() {
        // 손으로 만든 ALZ: 폴더 하나 + 그대로 / bzip2 / deflate 파일
        let mut v = b"ALZ
   ".to_vec();
        let mut rec = |name: &[u8], attrs: u8, method: u8, data: &[u8], packed: &[u8]| {
            v.extend_from_slice(b"BLZ");
            v.extend_from_slice(&(name.len() as u16).to_le_bytes());
            v.push(attrs);
            v.extend_from_slice(&0x5B83_0000u32.to_le_bytes()); // 2025-12-03
            if attrs & 0x10 != 0 {
                v.extend_from_slice(&[0, 0]);
            } else {
                v.extend_from_slice(&[0x40, 0, method, 0]);
                let mut c = flate2::Crc::new();
                c.update(data);
                v.extend_from_slice(&c.sum().to_le_bytes());
                v.extend_from_slice(&(packed.len() as u32).to_le_bytes());
                v.extend_from_slice(&(data.len() as u32).to_le_bytes());
            }
            v.extend_from_slice(name);
            v.extend_from_slice(packed);
        };
        let text = "가나다라 ".repeat(50);
        let mut bz = bzip2::write::BzEncoder::new(Vec::new(), bzip2::Compression::default());
        bz.write_all(text.as_bytes()).unwrap();
        let bz = bz.finish().unwrap();
        let mut df = flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
        df.write_all(text.as_bytes()).unwrap();
        let df = df.finish().unwrap();
        let (dir, _, _) = encoding_rs::EUC_KR.encode("자료");
        let (name, _, _) = encoding_rs::EUC_KR.encode("자료\\그대로.txt");
        rec(&dir, 0x10, 0, b"", b"");
        rec(&name, 0x20, 0, b"plain", b"plain");
        rec(b"b.txt", 0x20, 1, text.as_bytes(), &bz);
        rec(b"d.txt", 0x20, 2, text.as_bytes(), &df);
        v.extend_from_slice(b"CLZ");
        let alz = tmp("t.alz");
        std::fs::write(&alz, &v).unwrap();
        let z = tmp("t.zip");
        ctx_run(|c| super::convert(&alz, Format::Alz, &z, Format::Zip, c).unwrap());
        let l = zip_list(&z);
        let names: Vec<&str> = l.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, ["자료/", "자료/그대로.txt", "b.txt", "d.txt"]);
        assert_eq!(l[1].1, b"plain");
        assert_eq!(l[2].1, text.as_bytes());
        assert_eq!(l[3].1, text.as_bytes());
    }

    #[test]
    fn date_roundtrip() {
        let t = 1_764_720_000 - super::local_offset_secs() as u64; // 현지 시각 2025-12-03 00:00:00
        let dt = super::zip_from_unix(t).unwrap();
        assert_eq!((dt.year(), dt.month(), dt.day(), dt.hour()), (2025, 12, 3, 0));
        assert_eq!(super::unix_from_zip(dt), t);
        assert!(super::zip_from_unix(0).is_none()); // 1970년은 ZIP 범위 밖
    }
}
