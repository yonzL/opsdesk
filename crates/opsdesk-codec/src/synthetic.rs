use crate::Frame;

/// 生成确定性的 1080p 测试帧：渐变底 + 移动色块 + 条纹。
/// 不依赖屏幕抓取，保证 bench 可复现。
pub fn synthetic_frames(width: u32, height: u32, count: usize, fps: u32) -> Vec<Frame> {
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let mut data = vec![0u8; (width * height * 4) as usize];
        let shift = (i * 7) as u32;
        for y in 0..height {
            for x in 0..width {
                let p = ((y * width + x) * 4) as usize;
                let b = ((x + shift) & 0xff) as u8;
                let g = ((y + shift * 3) & 0xff) as u8;
                let r = ((x ^ y).wrapping_add(shift * 5) & 0xff) as u8;
                data[p] = b;
                data[p + 1] = g;
                data[p + 2] = r;
                data[p + 3] = 255;
            }
        }
        // 一个明显的移动矩形，避免编码器把整帧当静止纹理。
        let bw = width / 6;
        let bh = height / 6;
        let bx = (i as u32 * 37) % (width - bw);
        let by = (i as u32 * 23) % (height - bh);
        for y in by..by + bh {
            for x in bx..bx + bw {
                let p = ((y * width + x) * 4) as usize;
                data[p] = 0;
                data[p + 1] = 255;
                data[p + 2] = 255;
                data[p + 3] = 255;
            }
        }
        let pts_us = i as u64 * 1_000_000 / fps.max(1) as u64;
        out.push(Frame::new_bgra(width, height, (width * 4) as usize, pts_us, data).unwrap());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_are_deterministic_and_move() {
        let a = synthetic_frames(64, 32, 2, 60);
        let b = synthetic_frames(64, 32, 2, 60);
        assert_eq!(a[0].data, b[0].data);
        assert_ne!(a[0].data, a[1].data);
        assert_eq!(a[1].pts_us, 16_666);
    }
}
