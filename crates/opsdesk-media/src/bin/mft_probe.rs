//! 枚举 Windows Media Foundation 的视频编码器 MFT（H.264 / AV1）。
//!
//! 只做只读探测：不创建编码会话、不写文件。用于确认本机是否有可接的硬件编码器。

use std::ptr;

use windows::core::PWSTR;
use windows::Win32::Media::MediaFoundation::{
    MFMediaType_Video, MFStartup, MFShutdown, MFTEnumEx, MFT_CATEGORY_VIDEO_ENCODER,
    MFT_ENUM_FLAG, MFT_ENUM_FLAG_ASYNCMFT, MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SYNCMFT,
    MFT_FRIENDLY_NAME_Attribute, MFT_REGISTER_TYPE_INFO, MFVideoFormat_AV1, MFVideoFormat_H264,
    MFSTARTUP_FULL, MF_VERSION,
};
use windows::Win32::System::Com::{CoInitializeEx, CoTaskMemFree, COINIT_MULTITHREADED};

fn probe(label: &str, subtype: windows::core::GUID) -> windows::core::Result<usize> {
    let info = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: subtype,
    };
    let flags = MFT_ENUM_FLAG(
        MFT_ENUM_FLAG_HARDWARE.0 | MFT_ENUM_FLAG_SYNCMFT.0 | MFT_ENUM_FLAG_ASYNCMFT.0,
    );
    let mut activates: *mut Option<windows::Win32::Media::MediaFoundation::IMFActivate> =
        ptr::null_mut();
    let mut count = 0u32;
    unsafe {
        MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            flags,
            None,
            Some(&info),
            &mut activates,
            &mut count,
        )?;
    }
    println!("{label}: {count} encoder MFT(s)");
    for i in 0..count as usize {
        unsafe {
            let Some(activate) = (*activates.add(i)).as_ref() else {
                continue;
            };
            let mut name = PWSTR::null();
            let mut len = 0u32;
            if activate
                .GetAllocatedString(&MFT_FRIENDLY_NAME_Attribute, &mut name, &mut len)
                .is_ok()
            {
                let text = name.to_string().unwrap_or_else(|_| "<bad utf16>".into());
                println!("  [{i}] {text}");
                CoTaskMemFree(Some(name.as_ptr() as _));
            } else {
                println!("  [{i}] <no friendly name>");
            }
        }
    }
    unsafe {
        CoTaskMemFree(Some(activates as _));
    }
    Ok(count as usize)
}

fn main() -> windows::core::Result<()> {
    unsafe {
        let _ = CoInitializeEx(None, COINIT_MULTITHREADED);
        MFStartup(MF_VERSION, MFSTARTUP_FULL)?;
    }
    let h264 = probe("H264", MFVideoFormat_H264)?;
    let av1 = probe("AV1", MFVideoFormat_AV1)?;
    unsafe {
        let _ = MFShutdown();
    }
    println!("SUMMARY h264_mfts={h264} av1_mfts={av1}");
    Ok(())
}
