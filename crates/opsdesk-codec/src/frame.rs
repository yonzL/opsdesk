use crate::CodecError;

/// BGRA8 帧。`stride` 是每行字节数，必须 >= width*4。
#[derive(Clone, Debug)]
pub struct Frame {
    pub width: u32,
    pub height: u32,
    pub stride: usize,
    pub pts_us: u64,
    pub data: Vec<u8>,
}

impl Frame {
    pub fn new_bgra(
        width: u32,
        height: u32,
        stride: usize,
        pts_us: u64,
        data: Vec<u8>,
    ) -> Result<Self, CodecError> {
        if width == 0 || height == 0 {
            return Err(CodecError::InvalidFrame("zero dimension".to_string()));
        }
        if width % 2 != 0 || height % 2 != 0 {
            return Err(CodecError::InvalidFrame(
                "I420 conversion requires even dimensions".to_string(),
            ));
        }
        if stride < width as usize * 4 {
            return Err(CodecError::InvalidFrame(format!(
                "stride {stride} < width*4 {}",
                width as usize * 4
            )));
        }
        let need = stride
            .checked_mul(height as usize)
            .ok_or_else(|| CodecError::InvalidFrame("frame size overflow".to_string()))?;
        if data.len() < need {
            return Err(CodecError::InvalidFrame(format!(
                "data {} < stride*height {}",
                data.len(),
                need
            )));
        }
        Ok(Self {
            width,
            height,
            stride,
            pts_us,
            data,
        })
    }

    /// BGRA -> I420（BT.601 limited range），返回 Y 后接 U、V。
    pub fn to_i420(&self) -> Vec<u8> {
        let w = self.width as usize;
        let h = self.height as usize;
        let mut y_plane = vec![0u8; w * h];
        let mut u_plane = vec![0u8; (w / 2) * (h / 2)];
        let mut v_plane = vec![0u8; (w / 2) * (h / 2)];

        for row in 0..h {
            for col in 0..w {
                let p = row * self.stride + col * 4;
                let b = self.data[p] as i32;
                let g = self.data[p + 1] as i32;
                let r = self.data[p + 2] as i32;
                y_plane[row * w + col] = (((66 * r + 129 * g + 25 * b + 128) >> 8) + 16) as u8;
            }
        }

        for row in (0..h).step_by(2) {
            for col in (0..w).step_by(2) {
                let mut u_sum = 0i32;
                let mut v_sum = 0i32;
                for dy in 0..2 {
                    for dx in 0..2 {
                        let p = (row + dy) * self.stride + (col + dx) * 4;
                        let b = self.data[p] as i32;
                        let g = self.data[p + 1] as i32;
                        let r = self.data[p + 2] as i32;
                        u_sum += ((-38 * r - 74 * g + 112 * b + 128) >> 8) + 128;
                        v_sum += ((112 * r - 94 * g - 18 * b + 128) >> 8) + 128;
                    }
                }
                let uv = (row / 2) * (w / 2) + col / 2;
                u_plane[uv] = (u_sum / 4).clamp(0, 255) as u8;
                v_plane[uv] = (v_sum / 4).clamp(0, 255) as u8;
            }
        }

        let mut out = Vec::with_capacity(w * h + 2 * (w / 2) * (h / 2));
        out.extend_from_slice(&y_plane);
        out.extend_from_slice(&u_plane);
        out.extend_from_slice(&v_plane);
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn i420_has_expected_planes_and_neutral_chroma() {
        let w = 4u32;
        let h = 2u32;
        let mut data = vec![0u8; (w * h * 4) as usize];
        for p in data.chunks_exact_mut(4) {
            p[0] = 128;
            p[1] = 128;
            p[2] = 128;
            p[3] = 255;
        }
        let f = Frame::new_bgra(w, h, (w * 4) as usize, 0, data).unwrap();
        let yuv = f.to_i420();
        assert_eq!(yuv.len(), (w * h + 2 * (w / 2) * (h / 2)) as usize);
        assert!(yuv[0] > 16);
        assert!((yuv[(w * h) as usize] as i32 - 128).abs() <= 8);
    }

    #[test]
    fn rejects_short_stride() {
        let e = Frame::new_bgra(2, 2, 4, 0, vec![0; 32]).unwrap_err();
        assert!(e.to_string().contains("stride"));
    }
}
