//! Win32 window presentation for decoded BGRA frames.
//!
//! This is deliberately small: a top-level window, a top-down 32-bit DIB
//! section, and `SetDIBitsToDevice` on `WM_PAINT`. It is enough to prove that
//! the realtime path reaches a real desktop surface instead of a memory-only sink.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender, TrySendError};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Result};

/// Statistics from one presenter lifetime.
#[derive(Debug, Clone)]
pub struct PresentReport {
    pub frames: u64,
    pub dropped: u64,
    pub first_present_ms: u64,
    pub elapsed_ms: u64,
}

/// A live Win32 window plus the channel feeding it decoded frames.
pub struct Presenter {
    tx: SyncSender<Arc<Vec<u8>>>,
    dropped: Arc<AtomicU64>,
    join: JoinHandle<Result<PresentReport>>,
}

impl Presenter {
    pub fn spawn(width: u16, height: u16) -> Result<Self> {
        let (tx, rx) = mpsc::sync_channel(2);
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
        let dropped = Arc::new(AtomicU64::new(0));
        let dropped_thread = Arc::clone(&dropped);
        let join =
            thread::spawn(move || present_thread(rx, width, height, ready_tx, dropped_thread));
        match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(())) => Ok(Self { tx, dropped, join }),
            Ok(Err(e)) => {
                let _ = join.join();
                Err(anyhow!("presenter: {e}"))
            }
            Err(e) => {
                let _ = join.join();
                Err(anyhow!("presenter startup timeout: {e}"))
            }
        }
    }

    /// Queue a frame. If the window cannot keep up, the new frame is dropped
    /// and counted instead of blocking the decoder reader.
    pub fn submit(&self, frame: Arc<Vec<u8>>) -> bool {
        match self.tx.try_send(frame) {
            Ok(()) => true,
            Err(TrySendError::Full(_)) | Err(TrySendError::Disconnected(_)) => {
                self.dropped.fetch_add(1, Ordering::Relaxed);
                false
            }
        }
    }

    pub fn finish(self) -> Result<PresentReport> {
        drop(self.tx);
        match self.join.join() {
            Ok(Ok(report)) => Ok(report),
            Ok(Err(e)) => Err(anyhow!("presenter: {e}")),
            Err(_) => Err(anyhow!("presenter thread panicked")),
        }
    }
}

#[cfg(windows)]
fn present_thread(
    rx: Receiver<Arc<Vec<u8>>>,
    width: u16,
    height: u16,
    ready: mpsc::Sender<Result<(), String>>,
    dropped: Arc<AtomicU64>,
) -> Result<PresentReport> {
    use std::ffi::c_void;
    use std::mem::size_of;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::{
        BeginPaint, CreateDIBSection, CreateSolidBrush, DeleteObject, EndPaint, GetDC,
        InvalidateRect, ReleaseDC, SetDIBitsToDevice, UpdateWindow, BITMAPINFO, BITMAPINFOHEADER,
        BI_RGB, DIB_RGB_COLORS, HBITMAP, HBRUSH, PAINTSTRUCT,
    };
    use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        AdjustWindowRect, CreateWindowExW, DefWindowProcW, DestroyWindow, DispatchMessageW,
        LoadCursorW, PeekMessageW, PostQuitMessage, RegisterClassW, ShowWindow, TranslateMessage,
        UnregisterClassW, CS_HREDRAW, CS_VREDRAW, CW_USEDEFAULT, IDC_ARROW, MSG, PM_REMOVE,
        SW_SHOW, WM_DESTROY, WM_PAINT, WNDCLASSW, WS_OVERLAPPEDWINDOW, WS_VISIBLE,
    };

    struct Canvas {
        width: i32,
        height: i32,
        bmi: BITMAPINFO,
        bits: *mut c_void,
        bitmap: HBITMAP,
    }

    thread_local! {
        static CANVAS: std::cell::RefCell<Option<Canvas>> = const { std::cell::RefCell::new(None) };
    }

    unsafe extern "system" fn wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        match msg {
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let hdc = BeginPaint(hwnd, &mut ps);
                CANVAS.with(|slot| {
                    if let Some(canvas) = slot.borrow().as_ref() {
                        SetDIBitsToDevice(
                            hdc,
                            0,
                            0,
                            canvas.width as u32,
                            canvas.height as u32,
                            0,
                            0,
                            0,
                            canvas.height as u32,
                            canvas.bits as *const c_void,
                            &canvas.bmi,
                            DIB_RGB_COLORS,
                        );
                    }
                });
                EndPaint(hwnd, &ps);
                0
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                0
            }
            _ => DefWindowProcW(hwnd, msg, wparam, lparam),
        }
    }

    let class_name: Vec<u16> = "OpsdeskRealtimeWindow\0".encode_utf16().collect();
    let title: Vec<u16> = "opsdesk realtime\0".encode_utf16().collect();
    let hinstance = unsafe { GetModuleHandleW(null()) };
    let brush: HBRUSH = unsafe { CreateSolidBrush(0x0010_1010) };

    let mut wc = WNDCLASSW::default();
    wc.style = CS_HREDRAW | CS_VREDRAW;
    wc.lpfnWndProc = Some(wndproc);
    wc.hInstance = hinstance;
    wc.hCursor = unsafe { LoadCursorW(null_mut(), IDC_ARROW) };
    wc.hbrBackground = brush;
    wc.lpszClassName = class_name.as_ptr();
    let atom = unsafe { RegisterClassW(&wc) };
    if atom == 0 {
        unsafe {
            DeleteObject(brush as _);
        }
        let _ = ready.send(Err("RegisterClassW failed".into()));
        return Err(anyhow!("RegisterClassW failed"));
    }

    let mut rect = RECT {
        left: 0,
        top: 0,
        right: width as i32,
        bottom: height as i32,
    };
    unsafe {
        AdjustWindowRect(&mut rect, WS_OVERLAPPEDWINDOW, 0);
    }
    let hwnd = unsafe {
        CreateWindowExW(
            0,
            class_name.as_ptr(),
            title.as_ptr(),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            rect.right - rect.left,
            rect.bottom - rect.top,
            null_mut(),
            null_mut(),
            hinstance,
            null(),
        )
    };
    if hwnd.is_null() {
        unsafe {
            DeleteObject(brush as _);
            UnregisterClassW(class_name.as_ptr(), hinstance);
        }
        let _ = ready.send(Err("CreateWindowExW failed".into()));
        return Err(anyhow!("CreateWindowExW failed"));
    }

    let screen = unsafe { GetDC(null_mut()) };
    let mut bmi = BITMAPINFO::default();
    bmi.bmiHeader = BITMAPINFOHEADER {
        biSize: size_of::<BITMAPINFOHEADER>() as u32,
        biWidth: width as i32,
        biHeight: -(height as i32),
        biPlanes: 1,
        biBitCount: 32,
        biCompression: BI_RGB,
        biSizeImage: 0,
        biXPelsPerMeter: 0,
        biYPelsPerMeter: 0,
        biClrUsed: 0,
        biClrImportant: 0,
    };
    let mut bits: *mut c_void = null_mut();
    let bitmap =
        unsafe { CreateDIBSection(screen, &bmi, DIB_RGB_COLORS, &mut bits, null_mut(), 0) };
    unsafe {
        ReleaseDC(null_mut(), screen);
    }
    if bitmap.is_null() || bits.is_null() {
        unsafe {
            DestroyWindow(hwnd);
            DeleteObject(brush as _);
            UnregisterClassW(class_name.as_ptr(), hinstance);
        }
        let _ = ready.send(Err("CreateDIBSection failed".into()));
        return Err(anyhow!("CreateDIBSection failed"));
    }

    CANVAS.with(|slot| {
        *slot.borrow_mut() = Some(Canvas {
            width: width as i32,
            height: height as i32,
            bmi,
            bits,
            bitmap,
        });
    });
    unsafe {
        ShowWindow(hwnd, SW_SHOW);
        UpdateWindow(hwnd);
    }
    let _ = ready.send(Ok(()));
    println!("CLIENT_WINDOW hwnd={hwnd:?} {}x{}", width, height);

    let frame_len = width as usize * height as usize * 4;
    let started = Instant::now();
    let mut frames = 0u64;
    let mut first_present_ms = None;
    let mut msg = MSG::default();
    let mut running = true;

    while running {
        while unsafe { PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) } != 0 {
            if msg.message == 0x0012 {
                // WM_QUIT
                running = false;
                break;
            }
            unsafe {
                TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
        if !running {
            break;
        }
        match rx.recv_timeout(Duration::from_millis(5)) {
            Ok(frame) => {
                if frame.len() < frame_len {
                    continue;
                }
                CANVAS.with(|slot| {
                    if let Some(canvas) = slot.borrow().as_ref() {
                        unsafe {
                            std::ptr::copy_nonoverlapping(
                                frame.as_ptr(),
                                canvas.bits as *mut u8,
                                frame_len,
                            );
                        }
                    }
                });
                frames += 1;
                if first_present_ms.is_none() {
                    first_present_ms = Some(started.elapsed().as_millis() as u64);
                }
                unsafe {
                    InvalidateRect(hwnd, null(), 0);
                    UpdateWindow(hwnd);
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }

    unsafe {
        DestroyWindow(hwnd);
    }
    // Drain the WM_DESTROY/WM_QUIT that DestroyWindow posts.
    while unsafe { PeekMessageW(&mut msg, null_mut(), 0, 0, PM_REMOVE) } != 0 {
        unsafe {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }

    CANVAS.with(|slot| {
        if let Some(canvas) = slot.borrow_mut().take() {
            unsafe {
                DeleteObject(canvas.bitmap as _);
            }
        }
    });
    unsafe {
        DeleteObject(brush as _);
        UnregisterClassW(class_name.as_ptr(), hinstance);
    }
    let elapsed = started.elapsed();
    Ok(PresentReport {
        frames,
        dropped: dropped.load(Ordering::Relaxed),
        first_present_ms: first_present_ms.unwrap_or(0),
        elapsed_ms: elapsed.as_millis() as u64,
    })
}

#[cfg(not(windows))]
fn present_thread(
    _rx: Receiver<Arc<Vec<u8>>>,
    _width: u16,
    _height: u16,
    ready: mpsc::Sender<Result<(), String>>,
    _dropped: Arc<AtomicU64>,
) -> Result<PresentReport> {
    let _ = ready.send(Err("Win32 presentation is only available on Windows".into()));
    Err(anyhow!("Win32 presentation is only available on Windows"))
}
