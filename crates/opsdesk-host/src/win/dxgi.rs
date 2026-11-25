//! 抓屏（DXGI Desktop Duplication）。
//!
//! 与 [`super::capture`] 的 GDI `BitBlt` 相比，这条路的差别在**拷贝量**：
//! GDI 每次都要 `GetDIBits` 把整屏从显存拉回内存（2560×1600 是 16 MB，实测 ~35 ms），
//! DXGI 只在画面**变了**的时候才产出一帧，且可以直接拷到一张复用的 staging 纹理。
//!
//! 两个必须知道的语义：
//!
//! 1. `AcquireNextFrame` 在画面静止时会**超时**（返回 `DXGI_ERROR_WAIT_TIMEOUT`）。
//!    远程桌面静止时本来就不需要新帧，但 `HostBackend::capture` 的契约是"给一帧"，
//!    所以这里缓存上一帧，静止时重复返回它。
//! 2. 一个 `IDXGIOutputDuplication` 只对应**一个输出**（一块屏）。多屏包围盒
//!    仍走 GDI——见 [`super::host::Win32Host::capture`] 的分流。
//!
//! 失败时（被别的程序独占、UAC 安全桌面、会话 0 无桌面）返回 `Err`，由调用方回退 GDI；
//! 这条回退路径必须保留，否则锁屏/切换用户时会直接黑屏。

use windows::core::Interface;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Resource, ID3D11Texture2D,
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAPPED_SUBRESOURCE,
    D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, D3D11_BOX,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    IDXGIAdapter, IDXGIDevice, IDXGIOutput1, IDXGIOutputDuplication, IDXGIResource,
    DXGI_ERROR_WAIT_TIMEOUT,
};

use windows::Win32::Foundation::RECT;

use crate::types::{Frame, PixelFormat};
use crate::HostError;

/// 单次抓取的等待上限。桌面静止时它会超时，这是正常路径而不是错误。
const ACQUIRE_TIMEOUT_MS: u32 = 16;

/// 一个输出（屏幕）的复制器。创建一次、反复用——每帧新建 device 会把收益全吃掉。
pub struct Duplicator {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    dup: IDXGIOutputDuplication,
    staging: Option<ID3D11Texture2D>,
    staging_size: (u32, u32),
    /// 桌面静止时重复返回的上一帧。
    last: Option<Frame>,
    /// 持久像素缓冲：脏矩形更新只覆盖变动部分，其余保留上一帧内容。
    pixels: Vec<u8>,
    /// 还没拷过一整个帧。首帧必须全量拷贝：`pixels` 刚分配成全 0，
    /// 只按脏矩形填的话，桌面没变过的区域会一直是黑的。
    first: bool,
    display_id: u8,
    rect: (i32, i32, u32, u32),
}

// COM 对象本身不是 Send：这里只把 `Duplicator` 交给持有它的那个宿主线程用
// （`Win32Host` 用 `Mutex` 包着它，同一时刻只有一个线程在 `capture`）。
// D3D11 device 是线程安全的，immediate context 由我们自己串行使用。
unsafe impl Send for Duplicator {}

impl Duplicator {
    /// 按屏幕矩形找对应的输出。
    ///
    /// `EnumOutputs` 的顺序与 `EnumDisplayMonitors` **不保证一致**（主屏不一定是 0 号），
    /// 所以不能凭序号猜，必须比 `DXGI_OUTPUT_DESC.DesktopCoordinates`。
    pub fn new_for(left: i32, top: i32, width: u32, height: u32, display_id: u8) -> Result<Self, HostError> {
        let mut last_err = HostError::NoDesktop;
        for index in 0..8u32 {
            match Self::new(index, display_id) {
                Ok(dup) => {
                    if dup.matches(left, top, width, height) {
                        return Ok(dup);
                    }
                    log::warn!(
                        "dxgi: output {index} 矩形不匹配 want=({left},{top},{width},{height}) got={:?}",
                        dup.rect_hint()
                    );
                    last_err = HostError::NoDesktop;
                }
                Err(e) => {
                    log::warn!("dxgi: output {index} 打开失败：{e:?}");
                    last_err = e;
                }
            }
        }
        Err(last_err)
    }

    fn matches(&self, left: i32, top: i32, width: u32, height: u32) -> bool {
        let (l, t, w, h) = self.rect;
        l == left && t == top && w == width && h == height
    }

    /// 诊断用：当前复制器对应的桌面矩形。
    pub fn rect_hint(&self) -> Option<(i32, i32, u32, u32)> {
        Some(self.rect)
    }

    /// 打开第 `output_index` 个输出（0 起）。
    pub fn new(output_index: u32, display_id: u8) -> Result<Self, HostError> {
        unsafe {
            let mut device: Option<ID3D11Device> = None;
            let mut context: Option<ID3D11DeviceContext> = None;
            let mut level = D3D_FEATURE_LEVEL_11_0;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                Some(&mut level),
                Some(&mut context),
            )
            .map_err(|e| HostError::Io(format!("D3D11CreateDevice: {e}")))?;
            let device = device.ok_or_else(|| HostError::Io("D3D11CreateDevice: no device".into()))?;
            let context =
                context.ok_or_else(|| HostError::Io("D3D11CreateDevice: no context".into()))?;

            let dxgi_dev: IDXGIDevice = device
                .cast()
                .map_err(|e| HostError::Io(format!("cast IDXGIDevice: {e}")))?;
            let adapter: IDXGIAdapter = dxgi_dev
                .GetAdapter()
                .map_err(|e| HostError::Io(format!("GetAdapter: {e}")))?;
            let output = adapter
                .EnumOutputs(output_index)
                .map_err(|e| HostError::Io(format!("EnumOutputs({output_index}): {e}")))?;
            let output1: IDXGIOutput1 = output
                .cast()
                .map_err(|e| HostError::Io(format!("cast IDXGIOutput1: {e}")))?;
            // 矩形必须在这里存下来：`IDXGIOutputDuplication` 不继承 `IDXGIOutput`，
            // 从它 cast 回 output 一定失败。之前 `matches()` 就是这么永久返回 false 的。
            let desc = output
                .GetDesc()
                .map_err(|e| HostError::Io(format!("GetDesc: {e}")))?;
            let d = desc.DesktopCoordinates;
            let rect = (
                d.left,
                d.top,
                (d.right - d.left).max(0) as u32,
                (d.bottom - d.top).max(0) as u32,
            );
            let dup = output1
                .DuplicateOutput(&device)
                .map_err(|e| HostError::Io(format!("DuplicateOutput: {e}")))?;

            // `AcquireNextFrame` 不保证第一次就给可用纹理：显示合成器可能还没往这个输出
            // 提交过内容，此时拿到的是一张全 0 的图。上游 Chromium 的
            // `DxgiDuplicatorController` 就是固定跳过前几帧。这里跳到出现一次
            // `LastPresentTime != 0` 为止，最多 5 次；一直没等到就算了，下一帧还有机会。
            for _ in 0..5u32 {
                let mut skip_info = Default::default();
                let mut skip_res: Option<IDXGIResource> = None;
                if dup
                    .AcquireNextFrame(ACQUIRE_TIMEOUT_MS, &mut skip_info, &mut skip_res)
                    .is_err()
                {
                    break;
                }
                let _ = dup.ReleaseFrame();
                if skip_info.LastPresentTime != 0 {
                    break;
                }
            }

            Ok(Self {
                device,
                context,
                dup,
                staging: None,
                staging_size: (0, 0),
                last: None,
                first: true,
                pixels: Vec::new(),
                display_id,
                rect,
            })
        }
    }

    /// 抓一帧。桌面静止时返回上一帧；连上一帧都没有时返回 `VideoStalled`。
    pub fn capture(&mut self) -> Result<Frame, HostError> {
        let started = std::time::Instant::now();
        unsafe {
            let mut info = Default::default();
            let mut resource: Option<IDXGIResource> = None;
            match self.dup.AcquireNextFrame(ACQUIRE_TIMEOUT_MS, &mut info, &mut resource) {
                Ok(()) => {}
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => {
                    // 画面没变：把上一帧原样交回去，只是把 capture_ms 记成这次的真实开销。
                    return match self.last.take() {
                        Some(mut f) => {
                            f.capture_ms = started.elapsed().as_millis() as u32;
                            self.last = Some(f.clone());
                            Ok(f)
                        }
                        None => Err(HostError::VideoStalled),
                    };
                }
                Err(e) => return Err(HostError::Io(format!("AcquireNextFrame: {e}"))),
            }

            // 拿到帧之后所有提前返回都必须 ReleaseFrame，否则下一次 Acquire 永远超时。
            // 脏矩形必须在 ReleaseFrame 之前取，释放之后再问就是空的。
            let dirty = self.dirty_rects(info.TotalMetadataBufferSize);
            let copied = match resource {
                Some(res) => self.copy_frame(&res, &dirty),
                None => Err(HostError::Io("AcquireNextFrame: no resource".into())),
            };
            let _ = self.dup.ReleaseFrame();

            let mut frame = copied?;
            frame.capture_ms = started.elapsed().as_millis() as u32;
            self.last = Some(frame.clone());
            Ok(frame)
        }
    }

    /// 取本次帧的脏矩形。失败或没有元数据时返回空切片，调用方退回全帧拷贝。
    unsafe fn dirty_rects(&self, meta_bytes: u32) -> Vec<RECT> {
        if meta_bytes == 0 {
            return Vec::new();
        }
        // 一条脏矩形 16 字节，留足余量；超出部分由 API 自己截断。
        let cap = ((meta_bytes as usize / 16) + 1).min(4096);
        let mut buf = vec![RECT::default(); cap];
        let mut used: u32 = 0;
        match self
            .dup
            .GetFrameDirtyRects(buf.len() as u32 * 16, buf.as_mut_ptr() as *mut _, &mut used)
        {
            Ok(()) => {
                let n = (used as usize / 16).min(buf.len());
                buf.truncate(n);
                buf
            }
            Err(_) => Vec::new(),
        }
    }

    /// 只把脏矩形从显存拷到 staging，再按矩形把这些行写进持久缓冲。
    ///
    /// 这里的收益全在**显存到内存的传输量**：全帧 2560×1600 是 16 MB，
    /// 一屏 Excel 打字通常只有几万像素，传输量差两个数量级。
    unsafe fn copy_frame(
        &mut self,
        resource: &IDXGIResource,
        dirty: &[RECT],
    ) -> Result<Frame, HostError> {
        let texture: ID3D11Texture2D = resource
            .cast()
            .map_err(|e| HostError::Io(format!("cast ID3D11Texture2D: {e}")))?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        texture.GetDesc(&mut desc);
        let (width, height) = (desc.Width, desc.Height);
        if width == 0 || height == 0 {
            return Err(HostError::NoDesktop);
        }
        let row_bytes = (width as usize) * 4;
        let full_len = row_bytes * height as usize;
        let size_changed = self.staging_size != (width, height);

        if size_changed || self.staging.is_none() {
            let sdesc = D3D11_TEXTURE2D_DESC {
                Width: width,
                Height: height,
                MipLevels: 1,
                ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM,
                SampleDesc: DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                MiscFlags: 0,
            };
            let mut staging: Option<ID3D11Texture2D> = None;
            self.device
                .CreateTexture2D(&sdesc, None, Some(&mut staging))
                .map_err(|e| HostError::Io(format!("CreateTexture2D(staging): {e}")))?;
            self.staging =
                Some(staging.ok_or_else(|| HostError::Io("CreateTexture2D: none".into()))?);
            self.staging_size = (width, height);
        }
        if self.pixels.len() != full_len {
            self.pixels = vec![0u8; full_len];
        }
        let staging = self
            .staging
            .as_ref()
            .ok_or_else(|| HostError::Io("staging texture missing".into()))?;

        let src: ID3D11Resource = texture
            .cast()
            .map_err(|e| HostError::Io(format!("cast ID3D11Resource: {e}")))?;
        let dst: ID3D11Resource = staging
            .cast()
            .map_err(|e| HostError::Io(format!("cast ID3D11Resource: {e}")))?;

        // 脏区总面积超过全屏 1/3 时，逐矩形反而更慢（每次 CopySubresourceRegion 都有固定开销）。
        let mut dirty_area: u64 = 0;
        for r in dirty {
            let w = (r.right - r.left).max(0) as u64;
            let h = (r.bottom - r.top).max(0) as u64;
            dirty_area += w * h * 4;
        }
        let full_copy =
            self.first || size_changed || dirty.is_empty() || dirty_area * 3 >= full_len as u64;

        if full_copy {
            self.context.CopyResource(&dst, &src);
        } else {
            for r in dirty {
                let left = r.left.clamp(0, width as i32);
                let top = r.top.clamp(0, height as i32);
                let right = r.right.clamp(0, width as i32);
                let bottom = r.bottom.clamp(0, height as i32);
                if right <= left || bottom <= top {
                    continue;
                }
                let bx = D3D11_BOX {
                    left: left as u32,
                    top: top as u32,
                    front: 0,
                    right: right as u32,
                    bottom: bottom as u32,
                    back: 1,
                };
                self.context.CopySubresourceRegion(
                    &dst,
                    0,
                    left as u32,
                    top as u32,
                    0,
                    Some(&src),
                    0,
                    Some(&bx as *const D3D11_BOX),
                );
            }
        }

        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        self.context
            .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
            .map_err(|e| HostError::Io(format!("Map: {e}")))?;

        // RowPitch ≥ width*4：显卡可能按 64/128 字节对齐，必须按行拷。
        let pitch = mapped.RowPitch as usize;
        if !mapped.pData.is_null() {
            if full_copy {
                for y in 0..height as usize {
                    let src_row = (mapped.pData as *const u8).add(y * pitch);
                    let dst_row = self.pixels.as_mut_ptr().add(y * row_bytes);
                    std::ptr::copy_nonoverlapping(src_row, dst_row, row_bytes);
                }
            } else {
                for r in dirty {
                    let left = r.left.clamp(0, width as i32) as usize;
                    let top = r.top.clamp(0, height as i32) as usize;
                    let right = r.right.clamp(0, width as i32) as usize;
                    let bottom = r.bottom.clamp(0, height as i32) as usize;
                    if right <= left || bottom <= top {
                        continue;
                    }
                    let span = (right - left) * 4;
                    for y in top..bottom {
                        let src_row = (mapped.pData as *const u8).add(y * pitch + left * 4);
                        let dst_row = self.pixels.as_mut_ptr().add(y * row_bytes + left * 4);
                        std::ptr::copy_nonoverlapping(src_row, dst_row, span);
                    }
                }
            }
        }
        self.context.Unmap(staging, 0);
        self.first = false;

        Ok(Frame {
            w: width,
            h: height,
            stride: row_bytes as u32,
            format: PixelFormat::Bgra8,
            pixels: self.pixels.clone(),
            capture_ms: 0,
            display_id: self.display_id,
        })
    }
}
