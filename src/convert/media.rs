//! 오디오·비디오 변환: 형식별로 알맞은 코덱을 골라 ffmpeg에 맡긴다.

use std::ffi::OsString;
use std::path::Path;

use anyhow::Result;

use super::Ctx;
use crate::ffmpeg;
use crate::formats::{Category, Format};

pub fn convert(input: &Path, output: &Path, to: Format, ctx: &Ctx) -> Result<()> {
    let q = ctx.opts.quality.clamp(1, 100) as u32;
    // 화질 → 오디오 비트레이트: 85 → 192k, 100 → 320k, 50 → 128k 정도
    let kbps = match q {
        95.. => 320,
        85..=94 => 192,
        70..=84 => 160,
        50..=69 => 128,
        _ => 96,
    };
    // 화질 → 동영상 CRF (작을수록 고화질): 85 → 23, 100 → 17, 50 → 33
    let crf = (17.0 + (100 - q) as f32 * 0.4).round() as u32;
    let kb = format!("{kbps}k");
    let crf_s = crf.to_string();

    // 출력 쪽 인자 (코덱, 필터 등)
    let mut a: Vec<String> = Vec::new();

    match to.category() {
        Category::Audio => {
            a.push("-vn".into()); // 표지 그림·영상 트랙은 버린다
            a.extend(audio_codec(to, &kb).iter().map(|s| s.to_string()));
        }
        _ => match to {
            Format::Gif => {
                // 팔레트를 먼저 만들어 색이 깨지지 않는 GIF (12fps, 최대 너비 640)
                a.extend(
                    [
                        "-an",
                        "-vf",
                        "fps=12,scale='min(640,iw)':-2:flags=lanczos,split[a][b];[a]palettegen=stats_mode=diff[p];[b][p]paletteuse=dither=bayer:bayer_scale=4",
                        "-loop",
                        "0",
                    ]
                    .map(String::from),
                );
            }
            Format::Webm => a.extend(
                ["-c:v", "libvpx-vp9", "-crf", &(crf + 8).to_string(), "-b:v", "0", "-row-mt", "1",
                 "-deadline", "good", "-cpu-used", "4", "-c:a", "libopus", "-b:a", &kb]
                    .map(String::from),
            ),
            Format::Avi => a.extend(
                ["-c:v", "libxvid", "-q:v", "4", "-c:a", "libmp3lame", "-b:a", &kb].map(String::from),
            ),
            // MP4 · MOV · MKV: H.264 + AAC (가장 호환성이 좋음)
            _ => {
                a.extend(
                    ["-c:v", "libx264", "-preset", "medium", "-crf", &crf_s, "-pix_fmt", "yuv420p",
                     "-c:a", "aac", "-b:a", &kb]
                        .map(String::from),
                );
                if matches!(to, Format::Mp4 | Format::Mov) {
                    a.extend(["-movflags", "+faststart"].map(String::from));
                }
            }
        },
    }

    let mut args: Vec<OsString> = vec!["-i".into(), input.into()];
    args.extend(a.into_iter().map(OsString::from));
    args.push(output.into());
    ffmpeg::run(&args, ctx.progress, ctx.cancel)
}

fn audio_codec<'a>(to: Format, kb: &'a str) -> Vec<&'a str> {
    match to {
        Format::Mp3 => vec!["-c:a", "libmp3lame", "-b:a", kb],
        Format::Wav => vec!["-c:a", "pcm_s16le"],
        Format::Ogg => vec!["-c:a", "libvorbis", "-b:a", kb],
        Format::Opus => vec!["-c:a", "libopus", "-b:a", kb],
        Format::M4a => vec!["-c:a", "aac", "-b:a", kb],
        Format::Aac => vec!["-c:a", "aac", "-b:a", kb, "-f", "adts"],
        Format::Flac => vec!["-c:a", "flac"],
        _ => vec![],
    }
}
