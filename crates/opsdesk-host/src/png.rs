//! 最小 PNG 编码器：把一帧 BGRA 写成 8 bit RGBA 的 PNG。
//!
//! 为什么自己写而不是引 `image`：`opsdesk-host` 的依赖表要保持"执行层只要系统
//! 原语 + 摘要"这一条（`docs/68` §2）。这里只用 **stored** deflate 块（不做熵编码），
//! PNG 规范允许，任何解码器都吃得下；体积比压缩后大，但截图是一次性产物，
//! 不为它引一个压缩库。
//!
//! 已知取舍：不做 zlib 动态 Huffman，1080p 截图约 8 MB 未压缩量级。

/// 8 bit RGBA 的 PNG。
pub fn encode_png_rgba(w: u32, h: u32, rgba: &[u8]) -> Vec<u8> {
    assert_eq!(rgba.len(), (w as usize) * (h as usize) * 4, "rgba 长度不匹配");
    let mut raw = Vec::with_capacity((h as usize) * (1 + (w as usize) * 4));
    let row = (w as usize) * 4;
    for y in 0..h as usize {
        raw.push(0); // filter: None
        raw.extend_from_slice(&rgba[y * row..(y + 1) * row]);
    }

    let mut out = Vec::with_capacity(raw.len() + 64);
    out.extend_from_slice(&[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);

    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]); // 8bit, RGBA, deflate, no filter, no interlace
    chunk(&mut out, b"IHDR", &ihdr);

    chunk(&mut out, b"IDAT", &zlib_stored(&raw));
    chunk(&mut out, b"IEND", &[]);
    out
}

/// BGRA → PNG（通道顺序换成 RGBA）。
pub fn encode_png_bgra(w: u32, h: u32, bgra: &[u8]) -> Vec<u8> {
    let mut rgba = Vec::with_capacity(bgra.len());
    for px in bgra.chunks_exact(4) {
        rgba.extend_from_slice(&[px[2], px[1], px[0], 0xff]);
    }
    encode_png_rgba(w, h, &rgba)
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let mut crc = Crc32::new();
    crc.update(kind);
    crc.update(data);
    out.extend_from_slice(&crc.finish().to_be_bytes());
}

/// zlib 容器 + stored deflate 块。
fn zlib_stored(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + data.len() / 65535 * 5 + 16);
    out.extend_from_slice(&[0x78, 0x01]); // CMF/FLG：deflate, 32K 窗口, 最快压缩
    let mut rest = data;
    if rest.is_empty() {
        out.extend_from_slice(&[0x01, 0x00, 0x00, 0xff, 0xff]);
    }
    while !rest.is_empty() {
        let take = rest.len().min(65535);
        let last = take == rest.len();
        out.push(if last { 1 } else { 0 }); // BFINAL, BTYPE=00 stored
        out.extend_from_slice(&(take as u16).to_le_bytes());
        out.extend_from_slice(&(!(take as u16)).to_le_bytes());
        out.extend_from_slice(&rest[..take]);
        rest = &rest[take..];
    }
    out.extend_from_slice(&adler32(data).to_be_bytes());
    out
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for byte in data {
        a = (a + *byte as u32) % 65521;
        b = (b + a) % 65521;
    }
    (b << 16) | a
}

struct Crc32 {
    table: [u32; 256],
    value: u32,
}

impl Crc32 {
    fn new() -> Self {
        let mut table = [0u32; 256];
        for (i, slot) in table.iter_mut().enumerate() {
            let mut c = i as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 { 0xedb8_8320 ^ (c >> 1) } else { c >> 1 };
            }
            *slot = c;
        }
        Self { table, value: 0xffff_ffff }
    }

    fn update(&mut self, data: &[u8]) {
        let mut c = self.value;
        for byte in data {
            c = self.table[((c ^ *byte as u32) & 0xff) as usize] ^ (c >> 8);
        }
        self.value = c;
    }

    fn finish(&self) -> u32 {
        self.value ^ 0xffff_ffff
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emits_valid_signature_and_chunks() {
        let px = vec![0u8; 2 * 2 * 4];
        let png = encode_png_rgba(2, 2, &px);
        assert_eq!(&png[..8], &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a]);
        assert_eq!(&png[12..16], b"IHDR");
        assert!(png.windows(4).any(|w| w == b"IDAT"));
        assert_eq!(&png[png.len() - 8..png.len() - 4], b"IEND");
    }

    #[test]
    fn crc_of_known_string() {
        let mut c = Crc32::new();
        c.update(b"123456789");
        assert_eq!(c.finish(), 0xcbf4_3926);
    }

    #[test]
    fn adler_of_known_string() {
        assert_eq!(adler32(b"abc"), 0x024d_0127);
    }

    #[test]
    fn bgra_is_swapped_to_rgba() {
        let bgra = vec![1, 2, 3, 4];
        let png = encode_png_bgra(1, 1, &bgra);
        // RGB 应在 IDAT 载荷里以 3,2,1,255 出现
        assert!(png.windows(4).any(|w| w == [3, 2, 1, 0xff]));
    }
}
