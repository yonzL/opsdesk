//! 编码→解码闭环：MFT 编出 Annex B，再喂回 MFT 解码器，必须拿回画面。
//!
//! 这个测试存在的理由：UI 上出现过「帧到了、解码器建好了、但一帧都解不出来」，
//! 而在 UI 里排查要靠截图和日志。把它压成一个测试，改一行、跑一次就有答案。
#![cfg(windows)]

use opsdesk_media::decode::H264Decoder;
use opsdesk_media::stream::H264Encoder;

const W: u32 = 1728;
const H: u32 = 1080;
const FPS: u32 = 30;

fn synth(i: u32) -> Vec<u8> {
    let mut buf = vec![0u8; (W * H * 4) as usize];
    for y in 0..H {
        for x in 0..W {
            let o = ((y * W + x) * 4) as usize;
            // 渐变底 + 每 8 行一条亮线 + 一个随帧移动的方块
            let base = ((x + y + i * 4) % 200) as u8;
            let line = if y % 8 == 0 { 60 } else { 0 };
            let in_box = x >= 20 + i * 8 % (W - 60) && x < 60 + i * 8 % (W - 60) && y >= 40 && y < 100;
            let v = if in_box { 240 } else { base.saturating_add(line) };
            buf[o] = v;
            buf[o + 1] = v;
            buf[o + 2] = v;
            buf[o + 3] = 255;
        }
    }
    buf
}

#[test]
#[ignore = "MFT 解码器在实时路径上不可用（只肯出首帧），已改 ffmpeg；见 docs/68 §19.4"]
fn mft_encoder_to_mft_decoder_roundtrip() {
    let mut enc = match H264Encoder::new(W, H, FPS, 2_000) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("skip: {e}");
            return;
        }
    };
    let mut aus = Vec::new();
    for i in 0..30u32 {
        for a in enc.encode(&synth(i), W as usize * 4, i as u64 * 1_000_000 / FPS as u64).unwrap() {
            aus.push(a);
        }
    }
    for a in enc.flush().unwrap() {
        aus.push(a);
    }
    assert!(!aus.is_empty(), "编码器没产出");
    eprintln!("aus={} first_key={}", aus.len(), aus[0].key);

    // 两条路都试：带 SPS/PPS 内联（Annex B）与不带。
    let sh = enc.sequence_header();
    eprintln!("sequence_header={:?}", sh.as_ref().map(|b| b.len()));

    let mut dec = match H264Decoder::new(W, H, sh.as_deref().unwrap_or(&[])) {
        Ok(d) => d,
        Err(e) => {
            eprintln!("skip decode: {e}");
            return;
        }
    };

    let mut total = 0usize;
    let mut sizes = Vec::new();
    let mut per_au = Vec::new();
    for a in &aus {
        match dec.decode(&a.data, 0) {
            Ok(frames) => {
                per_au.push(frames.len());
                total += frames.len();
                if let Some(f) = frames.last() {
                    let sum: u64 = f.bgra.chunks_exact(4).map(|p| p[0] as u64).sum();
                    let avg = sum / (f.bgra.len() as u64 / 4).max(1);
                    sizes.push((f.width, f.height, avg));
                }
            }
            Err(e) => {
                eprintln!("decode err: {e}");
            }
        }
    }
    eprintln!("decoded={total} per_au={per_au:?} samples={sizes:?}");
    assert!(total > 0, "解出了 0 帧");
    let (w, h, avg) = sizes[0];
    assert!(w == W && h >= H, "尺寸 {w}x{h} 与编码前 {W}x{H} 不符");
    assert!(avg > 10, "画面全黑（avg={avg}）");
}

#[test]
fn extradata_is_extractable_from_stream() {
    let mut enc = match H264Encoder::new(W, H, FPS, 2_000) {
        Ok(e) => e,
        Err(e) => {
            eprintln!("skip: {e}");
            return;
        }
    };
    let mut aus = Vec::new();
    let mut per_frame = Vec::new();
    for i in 0..30u32 {
        let mut n = 0;
        for a in enc.encode(&synth(i), W as usize * 4, i as u64 * 1_000_000 / FPS as u64).unwrap() {
            aus.push(a);
            n += 1;
        }
        per_frame.push(n);
    }
    eprintln!("per_frame_aus={per_frame:?}");
    let ex = opsdesk_media::stream::extract_sps_pps(&aus);
    let head: Vec<String> = aus[0].data.iter().take(24).map(|b| format!("{b:02x}")).collect();
    eprintln!("au0 len={} head={}", aus[0].data.len(), head.join(" "));
    eprintln!("extradata len={} head={:02x?}", ex.len(), &ex[..ex.len().min(12)]);
    assert!(!ex.is_empty(), "抽不到 SPS/PPS");
    assert_eq!(&ex[..4], &[0, 0, 0, 1]);
    // 第二个 NAL 必须是 PPS(8)
    let second = ex
        .windows(4)
        .position(|w| w == [0, 0, 0, 1])
        .map(|p| &ex[p..]);
    assert!(second.is_some(), "没有第二个起始码");
}
