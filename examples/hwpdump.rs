//! 개발용: HWP 5.0 파일의 부분(stream) 목록과 레코드 나무를 출력한다.
//! cargo run --example hwpdump -- 파일.hwp [부분 이름]

use std::io::Read;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut cf = cfb::open(&args[1]).expect("open");
    let entries: Vec<(String, u64)> =
        cf.walk().filter(|e| e.is_stream()).map(|e| (e.path().display().to_string(), e.len())).collect();
    let mut head = Vec::new();
    cf.open_stream("/FileHeader").unwrap().read_to_end(&mut head).unwrap();
    let ver = u32::from_le_bytes(head[32..36].try_into().unwrap());
    let flags = u32::from_le_bytes(head[36..40].try_into().unwrap());
    println!("version {:08x} flags {:08x}", ver, flags);
    if args.len() < 3 {
        for (p, l) in entries {
            println!("{p} {l}");
        }
        return;
    }
    let mut raw = Vec::new();
    cf.open_stream(format!("/{}", args[2].trim_start_matches('/'))).unwrap().read_to_end(&mut raw).unwrap();
    let data = if flags & 1 != 0 {
        let mut v = Vec::new();
        flate2::read::DeflateDecoder::new(&raw[..]).read_to_end(&mut v).unwrap();
        v
    } else {
        raw
    };
    let limit: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(usize::MAX);
    let mut i = 0;
    let mut n = 0;
    while i + 4 <= data.len() && n < limit {
        let h = u32::from_le_bytes(data[i..i + 4].try_into().unwrap());
        let tag = h & 0x3FF;
        let level = (h >> 10) & 0x3FF;
        let mut size = (h >> 20) as usize;
        i += 4;
        if size == 0xFFF {
            size = u32::from_le_bytes(data[i..i + 4].try_into().unwrap()) as usize;
            i += 4;
        }
        let body = &data[i..(i + size).min(data.len())];
        i += size;
        n += 1;
        let mut extra = String::new();
        if tag == 0x43 || tag == 0x13 || tag == 0x58 || tag == 0x1A {
            let w: Vec<u16> = body.chunks_exact(2).map(|c| u16::from_le_bytes([c[0], c[1]])).collect();
            extra = String::from_utf16_lossy(&w).chars().map(|c| if (c as u32) < 32 { '·' } else { c }).take(120).collect();
        }
        if tag == 0x47 && body.len() >= 4 {
            let id = u32::from_le_bytes(body[0..4].try_into().unwrap()).to_be_bytes();
            extra = String::from_utf8_lossy(&id).into_owned();
        }
        let hex: String = body.iter().take(48).map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" ");
        println!("{}{:#04x} [{}] {} | {}", "  ".repeat(level as usize), tag, size, extra, hex);
    }
}
