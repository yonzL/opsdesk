//! RAW 兜底的 BGRA 脏矩形编解码。
//!
//! 载荷只包含 Header.rects 按顺序列出的矩形像素，不携带整帧；
//! 每行像素按 `w * 4` 字节连续存储。所有矩形必须在源图边界内。

use opsdesk_proto::media::{Rect, MAX_RECTS};

pub const MAX_RAW_BYTES: usize = 16 << 20;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawRectPixels {
    pub rect: Rect,
    pub pixels: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RawError {
    BadDimensions,
    TooManyRects,
    EmptyRects,
    BadRect(Rect),
    BadPayload { expected: usize, got: usize },
    TooLarge { bytes: usize },
}

impl std::fmt::Display for RawError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::BadDimensions => write!(f, "raw dimensions must be non-zero"),
            Self::TooManyRects => write!(f, "raw rect count exceeds {MAX_RECTS}"),
            Self::EmptyRects => write!(f, "raw frame needs at least one dirty rect"),
            Self::BadRect(r) => write!(
                f,
                "raw rect out of bounds: x={} y={} w={} h={}",
                r.x, r.y, r.w, r.h
            ),
            Self::BadPayload { expected, got } => {
                write!(f, "raw payload length {got}, expected {expected}")
            }
            Self::TooLarge { bytes } => {
                write!(f, "raw payload {bytes} bytes exceeds {MAX_RAW_BYTES}")
            }
        }
    }
}

impl std::error::Error for RawError {}

fn validate(width: u16, height: u16, rects: &[Rect]) -> Result<usize, RawError> {
    if width == 0 || height == 0 {
        return Err(RawError::BadDimensions);
    }
    if rects.len() > MAX_RECTS {
        return Err(RawError::TooManyRects);
    }
    if rects.is_empty() {
        return Err(RawError::EmptyRects);
    }
    let mut total = 0usize;
    for &r in rects {
        if r.w == 0
            || r.h == 0
            || r.x as u32 + r.w as u32 > width as u32
            || r.y as u32 + r.h as u32 > height as u32
        {
            return Err(RawError::BadRect(r));
        }
        total = total
            .checked_add(r.w as usize * r.h as usize * 4)
            .ok_or(RawError::TooLarge { bytes: usize::MAX })?;
    }
    if total > MAX_RAW_BYTES {
        return Err(RawError::TooLarge { bytes: total });
    }
    Ok(total)
}

fn source_stride(width: u16) -> usize {
    width as usize * 4
}

fn rect_bytes(bgra: &[u8], stride: usize, r: Rect) -> Vec<u8> {
    let row = r.w as usize * 4;
    let mut out = Vec::with_capacity(row * r.h as usize);
    for y in 0..r.h as usize {
        let start = (r.y as usize + y) * stride + r.x as usize * 4;
        out.extend_from_slice(&bgra[start..start + row]);
    }
    out
}

/// 从整帧 BGRA 提取脏矩形，按 Header.rects 的顺序拼接。
pub fn encode_raw_rects(
    width: u16,
    height: u16,
    bgra: &[u8],
    rects: &[Rect],
) -> Result<Vec<u8>, RawError> {
    let expected_total = validate(width, height, rects)?;
    let expected_frame = width as usize * height as usize * 4;
    if bgra.len() != expected_frame {
        return Err(RawError::BadPayload {
            expected: expected_frame,
            got: bgra.len(),
        });
    }
    let stride = source_stride(width);
    let mut out = Vec::with_capacity(expected_total);
    for &r in rects {
        out.extend_from_slice(&rect_bytes(bgra, stride, r));
    }
    Ok(out)
}

/// 按 Header.rects 拆分 RAW 载荷；越界矩形不会读取载荷之外的数据。
pub fn decode_raw_rects(rects: &[Rect], payload: &[u8]) -> Result<Vec<RawRectPixels>, RawError> {
    if rects.is_empty() {
        return Err(RawError::EmptyRects);
    }
    if rects.len() > MAX_RECTS {
        return Err(RawError::TooManyRects);
    }
    let mut expected = 0usize;
    for &r in rects {
        if r.w == 0 || r.h == 0 {
            return Err(RawError::BadRect(r));
        }
        expected = expected
            .checked_add(r.w as usize * r.h as usize * 4)
            .ok_or(RawError::TooLarge { bytes: usize::MAX })?;
    }
    if payload.len() != expected {
        return Err(RawError::BadPayload {
            expected,
            got: payload.len(),
        });
    }
    if expected > MAX_RAW_BYTES {
        return Err(RawError::TooLarge { bytes: expected });
    }
    let mut out = Vec::with_capacity(rects.len());
    let mut at = 0usize;
    for &r in rects {
        let len = r.w as usize * r.h as usize * 4;
        out.push(RawRectPixels {
            rect: r,
            pixels: payload[at..at + len].to_vec(),
        });
        at += len;
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gradient(w: u16, h: u16) -> Vec<u8> {
        let mut v = Vec::with_capacity(w as usize * h as usize * 4);
        for y in 0..h {
            for x in 0..w {
                v.extend_from_slice(&[x as u8, y as u8, (x ^ y) as u8, 0xff]);
            }
        }
        v
    }

    #[test]
    fn extracts_and_reassembles_dirty_rects() {
        let frame = gradient(8, 6);
        let rects = [Rect::new(1, 2, 3, 2), Rect::new(5, 0, 2, 3)];
        let payload = encode_raw_rects(8, 6, &frame, &rects).unwrap();
        let parts = decode_raw_rects(&rects, &payload).unwrap();
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].pixels.len(), 3 * 2 * 4);
        assert_eq!(parts[1].pixels.len(), 2 * 3 * 4);
        for part in &parts {
            for y in 0..part.rect.h as usize {
                let row = part.rect.w as usize * 4;
                let src = (part.rect.y as usize + y) * 8 * 4 + part.rect.x as usize * 4;
                assert_eq!(&part.pixels[y * row..(y + 1) * row], &frame[src..src + row]);
            }
        }
    }

    #[test]
    fn rejects_empty_out_of_bounds_and_short_payload() {
        let frame = gradient(4, 4);
        assert_eq!(
            encode_raw_rects(4, 4, &frame, &[]),
            Err(RawError::EmptyRects)
        );
        assert!(matches!(
            encode_raw_rects(4, 4, &frame, &[Rect::new(3, 0, 2, 1)]),
            Err(RawError::BadRect(_))
        ));
        assert!(matches!(
            encode_raw_rects(4, 4, &frame, &[Rect::new(0, 0, 4, 1)]).map(|_| ()),
            Ok(())
        ));
        let r = [Rect::new(0, 0, 2, 1)];
        assert!(matches!(
            decode_raw_rects(&r, &[0u8; 7]),
            Err(RawError::BadPayload { .. })
        ));
    }
}
