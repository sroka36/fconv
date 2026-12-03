//! 개발용: DOC 파일의 FIB 표 위치와 원하는 표의 바이트를 보여 준다.
//! cargo run --example docdump -- file.doc [표 번호]
use std::io::Read;

fn u16_at(b: &[u8], i: usize) -> usize {
    u16::from_le_bytes([b[i], b[i + 1]]) as usize
}
fn u32_at(b: &[u8], i: usize) -> usize {
    u32::from_le_bytes([b[i], b[i + 1], b[i + 2], b[i + 3]]) as usize
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let mut cf = cfb::open(&args[1]).unwrap();
    let mut wd = Vec::new();
    cf.open_stream("/WordDocument").unwrap().read_to_end(&mut wd).unwrap();
    let flags = u16_at(&wd, 0x0A);
    let name = if flags & 0x200 != 0 { "/1Table" } else { "/0Table" };
    let mut tb = Vec::new();
    cf.open_stream(name).unwrap().read_to_end(&mut tb).unwrap();
    let csw = u16_at(&wd, 32);
    let lw = 34 + csw * 2 + 2;
    let cslw = u16_at(&wd, 34 + csw * 2);
    let ccp: Vec<usize> = (0..8).map(|k| u32_at(&wd, lw + (3 + k) * 4)).collect();
    println!("nFib {:#x} ccp {:?}", u16_at(&wd, 2), ccp);
    let base = lw + cslw * 4;
    let n = u16_at(&wd, base);
    for i in 0..n {
        let (fc, lcb) = (u32_at(&wd, base + 2 + i * 8), u32_at(&wd, base + 6 + i * 8));
        if lcb > 0 {
            print!("{i}:{fc}+{lcb} ");
        }
    }
    println!();
    // 본문 글자 (조절 문자는 <xx>로)
    if args.get(2).map(String::as_str) == Some("text") {
        let k = 33;
        let (fc, lcb) = (u32_at(&wd, base + 2 + k * 8), u32_at(&wd, base + 6 + k * 8));
        let clx = &tb[fc..fc + lcb];
        let mut p = 0;
        while clx[p] == 1 {
            p += 3 + u16_at(clx, p + 1);
        }
        let lcb = u32_at(clx, p + 1);
        let plc = &clx[p + 5..p + 5 + lcb];
        let n = (lcb - 4) / 12;
        let mut cp = 0;
        for i in 0..n {
            let (a, b) = (u32_at(plc, i * 4), u32_at(plc, i * 4 + 4));
            let raw = u32_at(plc, (n + 1) * 4 + i * 8 + 2);
            println!("piece {i}: cp {a}..{b} fc {raw:#x}");
            for k in 0..(b - a) {
                let c = if raw & 0x4000_0000 != 0 { wd[(raw & 0x3FFF_FFFF) / 2 + k] as u32 } else { u16_at(&wd, raw + k * 2) as u32 };
                if c < 0x20 { print!("<{c:02x}@{cp}>"); if c == 13 { println!(); } } else { print!("{}", char::from_u32(c).unwrap_or('?')); }
                cp += 1;
            }
        }
        println!();
        return;
    }
    if let Some(k) = args.get(2).and_then(|s| s.parse::<usize>().ok()) {
        let (fc, lcb) = (u32_at(&wd, base + 2 + k * 8), u32_at(&wd, base + 6 + k * 8));
        for (j, c) in tb[fc..fc + lcb].chunks(16).enumerate().take(64) {
            println!("{:5x}: {}", j * 16, c.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(" "));
        }
    }
}
