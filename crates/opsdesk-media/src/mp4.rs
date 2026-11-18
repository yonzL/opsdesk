//! 从 MP4 拆出 H.264 sample，并按原始布局重组。
//!
//! 只处理 SinkWriter 生成的布局：`ftyp` → `mdat` → `moov`，样本在 mdat 中连续。

#[derive(Debug, Clone)]
pub struct Mp4Split {
    /// `ftyp` + `mdat` header（mdat payload 之前的所有字节）
    pub prefix: Vec<u8>,
    /// 原始 `moov` box（含 size/type）
    pub moov: Vec<u8>,
    pub samples: Vec<Vec<u8>>,
}

fn be32(b: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(off..off + 4)?.try_into().ok()?))
}

fn boxes(data: &[u8]) -> Vec<(usize, usize, [u8; 4])> {
    let mut out = Vec::new();
    let mut off = 0;
    while off + 8 <= data.len() {
        let size = be32(data, off).unwrap_or(0) as usize;
        if size < 8 || off + size > data.len() {
            break;
        }
        let mut ty = [0u8; 4];
        ty.copy_from_slice(&data[off + 4..off + 8]);
        out.push((off, size, ty));
        off += size;
    }
    out
}

pub fn split_mp4(path: &str) -> Result<Mp4Split, String> {
    let data = std::fs::read(path).map_err(|e| e.to_string())?;
    let top = boxes(&data);
    let mdat = top
        .iter()
        .find(|(_, _, ty)| ty == b"mdat")
        .ok_or("no mdat")?;
    let moov = top
        .iter()
        .find(|(_, _, ty)| ty == b"moov")
        .ok_or("no moov")?;
    let mdat_payload = mdat.0 + 8;
    let mdat_len = mdat.1.saturating_sub(8);

    // locate stsz inside moov
    let moov_bytes = &data[moov.0..moov.0 + moov.1];
    let pos = moov_bytes
        .windows(4)
        .position(|w| w == b"stsz")
        .ok_or("no stsz")?;
    let box_start = pos.saturating_sub(4);
    let stsz_size = be32(moov_bytes, box_start).ok_or("bad stsz size")? as usize;
    eprintln!("stsz pos={pos} box_start={box_start} size={stsz_size}");
    if box_start + stsz_size > moov_bytes.len() || stsz_size < 20 {
        return Err("bad stsz box".into());
    }
    let sample_size = be32(moov_bytes, box_start + 12).ok_or("stsz sample_size")?;
    let count = be32(moov_bytes, box_start + 16).ok_or("stsz count")? as usize;

    let mut sizes = Vec::with_capacity(count);
    if sample_size != 0 {
        sizes.resize(count, sample_size as usize);
    } else {
        for i in 0..count {
            let o = box_start + 20 + i * 4;
            sizes.push(be32(moov_bytes, o).ok_or("stsz entry")? as usize);
        }
    }
    let total: usize = sizes.iter().sum();
    eprintln!("mp4 split: mdat_len={mdat_len} count={count} sample_size={sample_size} total={total}");
    if total > mdat_len {
        return Err(format!("stsz total {total} > mdat {mdat_len}"));
    }

    let mut samples = Vec::with_capacity(count);
    let mut off = mdat_payload;
    for n in sizes {
        samples.push(data[off..off + n].to_vec());
        off += n;
    }

    Ok(Mp4Split {
        prefix: data[..mdat_payload].to_vec(),
        moov: moov_bytes.to_vec(),
        samples,
    })
}

pub fn rebuild_mp4(split: &Mp4Split, path: &str) -> Result<(), String> {
    let mut out = Vec::with_capacity(
        split.prefix.len()
            + split.samples.iter().map(|s| s.len()).sum::<usize>()
            + split.moov.len(),
    );
    out.extend_from_slice(&split.prefix);
    for s in &split.samples {
        out.extend_from_slice(s);
    }
    out.extend_from_slice(&split.moov);
    // 修正 mdat 的 32-bit size（prefix 末尾是 4-byte type + 4-byte size）
    if split.prefix.len() >= 8 {
        let mdat_size = 8 + split.samples.iter().map(|s| s.len()).sum::<usize>();
        let at = split.prefix.len() - 8;
        out[at..at + 4].copy_from_slice(&(mdat_size as u32).to_be_bytes());
    }
    std::fs::write(path, out).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_and_rebuild_roundtrip() {
        let path = "target/m3_h264.mp4";
        if !std::path::Path::new(path).exists() {
            return;
        }
        let split = split_mp4(path).unwrap();
        assert!(!split.samples.is_empty());
        rebuild_mp4(&split, "target/test_rebuild.mp4").unwrap();
        let a = std::fs::read(path).unwrap();
        let b = std::fs::read("target/test_rebuild.mp4").unwrap();
        assert_eq!(a.len(), b.len());
    }
}
