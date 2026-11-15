//! 客户端：连被控端、签完握手、按角色拿到服务级别。
//!
//! 与 `infra::agent` 对称。要点：
//! - 握手必须**签名**（服务端发挑战、我们用私钥签），不再用指纹声明；
//! - 服务端判定角色后回 `Welcome::Ok { control }`，客户端据此知道"这次能不能操作"；
//! - 这里只做连接/探活/上传；画面与输入留到 S4 协议下一步。

use std::io::Write;
use std::net::TcpStream;
use std::path::Path;
use std::time::{Duration, Instant};

use crate::infra::hash;
use crate::infra::keys::KeyPair;
use crate::infra::wire::{self, Auth, Challenge, Hello, Request, Response, Welcome};

/// 连上并完成握手后的会话。
pub struct WireClient {
    stream: TcpStream,
    reader: TcpStream,
    /// 服务端判定：能否操作
    control: bool,
    /// 握手往返时间（RTT），用于 HUD
    rtt: Duration,
}

/// 握手结果里的可读状态。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PeerKind {
    Control,
    Monitor,
}

impl WireClient {
    /// 连接 + 签名握手。`key_path` 是私钥文件（hex 种子）。
    pub fn connect(addr: &str, key_path: &Path) -> Result<Self, String> {
        let key = KeyPair::load(key_path)?;
        let started = Instant::now();
        let stream = TcpStream::connect(addr).map_err(|e| format!("连不上 {addr}: {e}"))?;
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .ok();
        stream
            .set_write_timeout(Some(Duration::from_secs(10)))
            .ok();
        let mut reader = stream.try_clone().map_err(|e| e.to_string())?;
        let mut s = stream;

        wire::write_frame(
            &mut s,
            &Hello {
                public_b64: key.public_b64(),
                actor_host: std::env::var("COMPUTERNAME").unwrap_or_default(),
            },
        )
        .map_err(|e| format!("发握手失败: {e}"))?;

        let chal: Challenge = wire::read_frame(&mut reader).map_err(|e| format!("读挑战失败: {e}"))?;
        let sig = base64::Engine::encode(
            &base64::engine::general_purpose::STANDARD,
            key.sign(&chal.nonce),
        );
        wire::write_frame(&mut s, &Auth { sig_b64: sig }).map_err(|e| format!("发签名失败: {e}"))?;

        let welcome: Welcome =
            wire::read_frame(&mut reader).map_err(|e| format!("读握手结果失败: {e}"))?;
        let rtt = started.elapsed();
        match welcome {
            Welcome::Ok { control } => Ok(Self {
                stream: s,
                reader,
                control,
                rtt,
            }),
            Welcome::UnknownKey => Err("被控端不认这把公钥（未绑定）".into()),
            Welcome::Rejected { reason } => Err(format!("被控端拒绝：{reason}")),
        }
    }

    pub fn control(&self) -> bool {
        self.control
    }

    pub fn kind(&self) -> PeerKind {
        if self.control {
            PeerKind::Control
        } else {
            PeerKind::Monitor
        }
    }

    pub fn rtt(&self) -> Duration {
        self.rtt
    }

    /// 探活：发 Ping，返回这次往返用时。
    pub fn ping(&mut self) -> Result<Duration, String> {
        let t0 = Instant::now();
        wire::write_frame(&mut self.stream, &Request::Ping).map_err(|e| e.to_string())?;
        let r: Response = wire::read_frame(&mut self.reader).map_err(|e| e.to_string())?;
        match r {
            Response::Pong => Ok(t0.elapsed()),
            Response::Denied { reason } => Err(format!("被拒：{reason}")),
            other => Err(format!("意外回应：{other:?}")),
        }
    }

    /// 上传一个文件（分块 + 末尾 SHA256 校验）。
    ///
    /// 监视角色会在第一块就被服务端 `Denied`，这里直接返回错误，不去重试。
    pub fn put_file(
        &mut self,
        src: &Path,
        progress: &mut dyn FnMut(u64),
    ) -> Result<(), String> {
        let data = std::fs::read(src).map_err(|e| format!("读源文件失败: {e}"))?;
        let name = src
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .ok_or_else(|| "源文件没有文件名".to_string())?;
        let sha = hash::sha256_bytes(&data);

        wire::write_frame(
            &mut self.stream,
            &Request::PutStart {
                name,
                size: data.len() as u64,
            },
        )
        .map_err(|e| e.to_string())?;
        let accepted: Response = wire::read_frame(&mut self.reader).map_err(|e| e.to_string())?;
        // 服务端可能已经有 `<name>.part`（上次断了）：从那里续，不重传
        let mut offset = match accepted {
            Response::Accepted { received } => received.min(data.len() as u64),
            Response::Denied { reason } => return Err(format!("被拒：{reason}")),
            other => return Err(format!("意外回应：{other:?}")),
        };
        if offset > 0 {
            progress(offset);
        }

        for chunk in data.chunks(64 * 1024) {
            let start = offset as usize;
            if start >= data.len() {
                break; // 已续到末尾
            }
            let end = (start + chunk.len()).min(data.len());
            let slice = &data[start..end];
            wire::write_frame(
                &mut self.stream,
                &Request::PutChunk {
                    offset,
                    data: slice.to_vec(),
                },
            )
            .map_err(|e| e.to_string())?;
            let r: Response = wire::read_frame(&mut self.reader).map_err(|e| e.to_string())?;
            match r {
                Response::Accepted { received } => {
                    offset = received;
                    progress(offset);
                }
                Response::Denied { reason } => return Err(format!("被拒：{reason}")),
                other => return Err(format!("意外回应：{other:?}")),
            }
        }

        wire::write_frame(&mut self.stream, &Request::PutEnd { sha256: sha })
            .map_err(|e| e.to_string())?;
        let end: Response = wire::read_frame(&mut self.reader).map_err(|e| e.to_string())?;
        match end {
            Response::Verified { sha256_match: true } => Ok(()),
            Response::Verified { sha256_match: false } => Err("服务端校验不一致".into()),
            Response::Denied { reason } => Err(format!("被拒：{reason}")),
            other => Err(format!("意外回应：{other:?}")),
        }
    }

    /// 删除远端文件（监视角色会被服务端拒）。
    pub fn delete_remote(&mut self, name: &str) -> Result<(), String> {
        wire::write_frame(&mut self.stream, &Request::Delete { name: name.into() })
            .map_err(|e| e.to_string())?;
        let r: Response = wire::read_frame(&mut self.reader).map_err(|e| e.to_string())?;
        match r {
            Response::Ok => Ok(()),
            Response::Denied { reason } => Err(format!("被拒：{reason}")),
            Response::Error { reason } => Err(reason),
            other => Err(format!("意外回应：{other:?}")),
        }
    }

    /// 重命名远端文件（监视角色会被服务端拒）。
    pub fn rename_remote(&mut self, from: &str, to: &str) -> Result<(), String> {
        wire::write_frame(
            &mut self.stream,
            &Request::Rename {
                from: from.into(),
                to: to.into(),
            },
        )
        .map_err(|e| e.to_string())?;
        let r: Response = wire::read_frame(&mut self.reader).map_err(|e| e.to_string())?;
        match r {
            Response::Ok => Ok(()),
            Response::Denied { reason } => Err(format!("被拒：{reason}")),
            Response::Error { reason } => Err(reason),
            other => Err(format!("意外回应：{other:?}")),
        }
    }
    /// 列远端目录（S5 两栏用）。
    pub fn list(&mut self, dir: &str) -> Result<Vec<(String, bool, u64)>, String> {
        wire::write_frame(&mut self.stream, &Request::List { dir: dir.into() })
            .map_err(|e| e.to_string())?;
        let r: Response = wire::read_frame(&mut self.reader).map_err(|e| e.to_string())?;
        match r {
            Response::Listing(items) => Ok(items),
            Response::Denied { reason } => Err(format!("被拒：{reason}")),
            other => Err(format!("意外回应：{other:?}")),
        }
    }

    /// 取一帧画面（服务端抓屏 + JPEG 编码）。返回 (宽, 高, JPEG 字节)。
    ///
    /// `monitor`: 0 = 所有屏拼接，n>=1 = 第 n 台显示器。
    pub fn frame(&mut self, monitor: u8) -> Result<(u32, u32, Vec<u8>), String> {
        wire::write_frame(&mut self.stream, &Request::Frame { monitor })
            .map_err(|e| e.to_string())?;
        let (w, h, payload) =
            wire::read_frame_pixels(&mut self.reader).map_err(|e| format!("读帧失败: {e}"))?;
        if w == 0 && h == 0 {
            return Err(String::from_utf8_lossy(&payload).to_string());
        }
        Ok((w, h, payload))
    }

    /// 注入一条键鼠事件但**不等回应**（高频输入用）。
    pub fn send_input_fire(&mut self, ev: &crate::infra::wire::InputEvent) -> Result<(), String> {
        wire::write_frame(
            &mut self.stream,
            &Request::InputFire { ev: ev.clone() },
        )
        .map_err(|e| e.to_string())
    }
    /// 注入一条键鼠事件。监视角色会被服务端 `Denied`（返回 Err）。
    pub fn send_input(&mut self, ev: &crate::infra::wire::InputEvent) -> Result<(), String> {
        wire::write_frame(&mut self.stream, &Request::Input { ev: ev.clone() })
            .map_err(|e| e.to_string())?;
        let r: Response = wire::read_frame(&mut self.reader).map_err(|e| e.to_string())?;
        match r {
            Response::Ok => Ok(()),
            Response::Denied { reason } => Err(format!("被拒：{reason}")),
            other => Err(format!("意外回应：{other:?}")),
        }
    }

    /// 设置被控端剪贴板（监视角色会被服务端拒）。
    pub fn set_clipboard(&mut self, text: &str) -> Result<(), String> {
        wire::write_frame(&mut self.stream, &Request::SetClipboard { text: text.into() })
            .map_err(|e| e.to_string())?;
        let r: Response = wire::read_frame(&mut self.reader).map_err(|e| e.to_string())?;
        match r {
            Response::Ok => Ok(()),
            Response::Denied { reason } => Err(format!("被拒：{reason}")),
            other => Err(format!("意外回应：{other:?}")),
        }
    }

    /// 读被控端剪贴板（两种角色都可以）。
    pub fn get_clipboard(&mut self) -> Result<String, String> {
        wire::write_frame(&mut self.stream, &Request::GetClipboard).map_err(|e| e.to_string())?;
        let r: Response = wire::read_frame(&mut self.reader).map_err(|e| e.to_string())?;
        match r {
            Response::Clipboard { text } => Ok(text),
            Response::Denied { reason } => Err(format!("被拒：{reason}")),
            other => Err(format!("意外回应：{other:?}")),
        }
    }

    /// 发送 Ctrl+Alt+Del（监视角色会被服务端拒）。
    pub fn send_cad(&mut self) -> Result<(), String> {
        wire::write_frame(&mut self.stream, &Request::SendCad).map_err(|e| e.to_string())?;
        let r: Response = wire::read_frame(&mut self.reader).map_err(|e| e.to_string())?;
        match r {
            Response::Ok => Ok(()),
            Response::Denied { reason } => Err(format!("被拒：{reason}")),
            other => Err(format!("意外回应：{other:?}")),
        }
    }

    /// 让被控端截图并存到它自己的 inbox，返回路径。
    pub fn screenshot(&mut self) -> Result<String, String> {
        wire::write_frame(&mut self.stream, &Request::Screenshot).map_err(|e| e.to_string())?;
        let r: Response = wire::read_frame(&mut self.reader).map_err(|e| e.to_string())?;
        match r {
            Response::Saved { path } => Ok(path),
            Response::Denied { reason } => Err(format!("被拒：{reason}")),
            other => Err(format!("意外回应：{other:?}")),
        }
    }
    /// 主动断开（让服务端尽快看到 EOF）。
    pub fn close(mut self) {
        let _ = self.stream.flush();
        let _ = self.stream.shutdown(std::net::Shutdown::Both);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::infra::agent::{serve_once, AgentConfig, BoundKeys};

    fn keys(name: &str) -> (KeyPair, std::path::PathBuf) {
        let dir = std::env::temp_dir().join(format!("opsdesk-cli-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mut seed = [0u8; crate::infra::keys::SEED_LEN];
        seed[0] = 3;
        let k = KeyPair::from_seed(&seed);
        let path = dir.join("ctrl.key");
        k.save(&path).unwrap();
        (k, path)
    }

    #[test]
    fn signed_handshake_reports_control_and_rtt() {
        let (ctrl, key_path) = keys("ok");
        let inbox = std::env::temp_dir().join(format!("opsdesk-cli-inbox-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&inbox);
        let cfg = AgentConfig {
            keys: BoundKeys {
                control: Some(ctrl.fingerprint()),
                monitor: None,
            },
            inbox: inbox.clone(),
        };
        let (port, handle) = serve_once(cfg).unwrap();

        let mut c = WireClient::connect(&format!("127.0.0.1:{port}"), &key_path).expect("握手过");
        assert!(c.control(), "控制公钥应拿到 control=true");
        assert_eq!(c.kind(), PeerKind::Control);
        assert!(c.rtt().as_millis() < 5000);

        // Ping 通
        let rtt = c.ping().expect("ping 应通");
        assert!(rtt.as_millis() < 5000);

        c.close();
        let _ = handle.join();
        let _ = std::fs::remove_dir_all(&inbox);
    }

    #[test]
    fn unbound_key_is_rejected_at_handshake() {
        let (_, key_path) = keys("bad");
        let mut seed = [0u8; crate::infra::keys::SEED_LEN];
        seed[0] = 99;
        let other = KeyPair::from_seed(&seed);
        let cfg = AgentConfig {
            keys: BoundKeys {
                control: Some(other.fingerprint()),
                monitor: None,
            },
            inbox: std::env::temp_dir(),
        };
        let (port, handle) = serve_once(cfg).unwrap();
        let err = WireClient::connect(&format!("127.0.0.1:{port}"), &key_path)
            .err()
            .expect("应被拒");
        assert!(err.contains("不认") || err.contains("拒绝"), "{err}");
        let _ = handle.join();
    }

    #[test]
    fn monitor_role_cannot_upload() {
        let (ctrl, _kp) = keys("mon");
        let mut seed = [0u8; crate::infra::keys::SEED_LEN];
        seed[0] = 11;
        let mon = KeyPair::from_seed(&seed);
        let dir = std::env::temp_dir().join(format!("opsdesk-cli-mon-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mon_path = dir.join("mon.key");
        mon.save(&mon_path).unwrap();
        let payload = dir.join("p.bin");
        std::fs::write(&payload, vec![5u8; 4096]).unwrap();
        let inbox = dir.join("inbox");

        let cfg = AgentConfig {
            keys: BoundKeys {
                control: Some(ctrl.fingerprint()),
                monitor: Some(mon.fingerprint()),
            },
            inbox: inbox.clone(),
        };
        let (port, handle) = serve_once(cfg).unwrap();

        let mut c = WireClient::connect(&format!("127.0.0.1:{port}"), &mon_path).expect("握手过");
        assert!(!c.control(), "监视公钥 control 必须是 false");
        let err = c
            .put_file(&payload, &mut |_| {})
            .expect_err("监视角色上传必须失败");
        assert!(err.contains("被拒"), "{err}");
        c.close();
        let _ = handle.join();
        assert!(!inbox.join("p.bin").exists(), "不该落地任何文件");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn monitor_role_can_fetch_frames() {
        let (ctrl, _kp) = keys("frame-mon");
        let mut seed = [0u8; crate::infra::keys::SEED_LEN];
        seed[0] = 21;
        let mon = KeyPair::from_seed(&seed);
        let dir = std::env::temp_dir().join(format!("opsdesk-frame-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mon_path = dir.join("mon.key");
        mon.save(&mon_path).unwrap();

        let cfg = AgentConfig {
            keys: BoundKeys {
                control: Some(ctrl.fingerprint()),
                monitor: Some(mon.fingerprint()),
            },
            inbox: dir.join("inbox"),
        };
        let (port, handle) = serve_once(cfg).unwrap();
        let mut c = WireClient::connect(&format!("127.0.0.1:{port}"), &mon_path).expect("握手过");
        assert!(!c.control());
        match c.frame(0) {
            Ok((w, h, jpg)) => {
                assert!(w > 0 && h > 0);
                assert_eq!(&jpg[0..2], &[0xFF, 0xD8], "应是 JPEG 数据");
                assert!(
                    jpg.len() < (w as usize * h as usize * 4),
                    "压过的应比原始像素小"
                );
            }
            Err(e) => {
                // 抓屏在无桌面会话下会失败；这种情况允许，但要能报错而不是崩
                assert!(e.contains("抓屏失败") || e.contains("被拒"), "{e}");
            }
        }
        c.close();
        let _ = handle.join();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn interrupted_upload_resumes_from_part_file() {
        let (ctrl, kp) = keys("resume");
        let dir = kp.parent().unwrap().to_path_buf();
        let inbox = dir.join("inbox");
        let _ = std::fs::remove_dir_all(&inbox);
        std::fs::create_dir_all(&inbox).unwrap();

        // 256 KiB 测试文件
        let src = dir.join("big.bin");
        let data: Vec<u8> = (0..256 * 1024).map(|i| (i % 251) as u8).collect();
        std::fs::write(&src, &data).unwrap();

        // 第一次：只写前 100 KiB 到 .part，然后断开（模拟传输中断）
        let part = inbox.join("big.bin.part");
        std::fs::write(&part, &data[..100 * 1024]).unwrap();

        let cfg = AgentConfig {
            keys: BoundKeys {
                control: Some(ctrl.fingerprint()),
                monitor: None,
            },
            inbox: inbox.clone(),
        };
        let (port, handle) = serve_once(cfg).unwrap();
        let mut c = WireClient::connect(&format!("127.0.0.1:{port}"), &kp).unwrap();

        let mut first_progress = None;
        c.put_file(&src, &mut |sent| {
            if first_progress.is_none() {
                first_progress = Some(sent);
            }
        })
        .expect("续传应成功");

        // 第一次回调就是续传起点（≈100 KiB），而不是从 0 开始
        let start = first_progress.expect("应有进度回调");
        assert!(
            start >= 100 * 1024,
            "应从已有部分继续（起点 {start}），而不是重传"
        );

        c.close();
        let report = handle.join().unwrap().expect("有报告");
        assert_eq!(report.sha_match, Some(true), "续传后 SHA 必须一致");
        // 正式文件已就位，且内容完整
        let done = std::fs::read(inbox.join("big.bin")).expect("正式文件应存在");
        assert_eq!(done.len(), data.len());
        assert_eq!(done, data);
        // .part 已被改名，不残留
        assert!(!part.exists(), "完成后不应留下 .part");
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn monitor_role_input_is_denied_by_server() {
        use crate::infra::wire::InputEvent;
        let (ctrl, _kp) = keys("in-mon");
        let mut seed = [0u8; crate::infra::keys::SEED_LEN];
        seed[0] = 31;
        let mon = KeyPair::from_seed(&seed);
        let dir = std::env::temp_dir().join(format!("opsdesk-in-mon-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mon_path = dir.join("mon.key");
        mon.save(&mon_path).unwrap();
        let inbox = dir.join("inbox");
        let cfg = AgentConfig {
            keys: BoundKeys {
                control: Some(ctrl.fingerprint()),
                monitor: Some(mon.fingerprint()),
            },
            inbox: inbox.clone(),
        };
        let (port, handle) = serve_once(cfg).unwrap();
        let mut c = WireClient::connect(&format!("127.0.0.1:{port}"), &mon_path).unwrap();
        let err = c
            .send_input(&InputEvent::Key {
                vk: 0x41,
                down: true,
            })
            .expect_err("监视角色必须被拒");
        assert!(err.contains("被拒"), "{err}");
        c.close();
        let report = handle.join().unwrap().expect("有报告");
        assert_eq!(report.denied_ops, 1, "被拒次数要记在报告里");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn control_role_input_is_accepted() {
        use crate::infra::wire::InputEvent;
        let (ctrl, kp) = keys("in-ctrl");
        let dir = kp.parent().unwrap().to_path_buf();
        let cfg = AgentConfig {
            keys: BoundKeys {
                control: Some(ctrl.fingerprint()),
                monitor: None,
            },
            inbox: dir.join("inbox"),
        };
        let (port, handle) = serve_once(cfg).unwrap();
        let mut c = WireClient::connect(&format!("127.0.0.1:{port}"), &kp).unwrap();
        c.send_input(&InputEvent::MouseMove { x: 1, y: 1 })
            .expect("控制角色应被接受");
        c.close();
        let report = handle.join().unwrap().expect("有报告");
        assert_eq!(report.denied_ops, 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn monitor_role_cannot_write_clipboard_or_send_cad() {
        use crate::infra::wire::InputEvent;
        let _ = InputEvent::Key { vk: 0, down: false };
        let (ctrl, _kp) = keys("mon-ops");
        let mut seed = [0u8; crate::infra::keys::SEED_LEN];
        seed[0] = 41;
        let mon = KeyPair::from_seed(&seed);
        let dir = std::env::temp_dir().join(format!("opsdesk-monops-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mon_path = dir.join("mon.key");
        mon.save(&mon_path).unwrap();
        let cfg = AgentConfig {
            keys: BoundKeys {
                control: Some(ctrl.fingerprint()),
                monitor: Some(mon.fingerprint()),
            },
            inbox: dir.join("inbox"),
        };
        let (port, handle) = serve_once(cfg).unwrap();
        let mut c = WireClient::connect(&format!("127.0.0.1:{port}"), &mon_path).unwrap();

        assert!(c.set_clipboard("hello").unwrap_err().contains("被拒"), "监视不能写剪贴板");
        assert!(c.send_cad().unwrap_err().contains("被拒"), "监视不能发组合键");
        // 截图属于"看"，放行（服务端可能因无桌面会话失败，但不应是被拒）
        match c.screenshot() {
            Ok(path) => assert!(!path.is_empty()),
            Err(e) => assert!(!e.contains("被拒"), "截图不该被权限拒绝：{e}"),
        }
        c.close();
        let report = handle.join().unwrap().expect("有报告");
        assert!(report.denied_ops >= 2, "至少两次被拒，实际 {}", report.denied_ops);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn control_role_can_rename_and_delete_remotely() {
        let (ctrl, kp) = keys("rw-ctrl");
        let dir = kp.parent().unwrap().to_path_buf();
        let inbox = dir.join("inbox");
        let _ = std::fs::remove_dir_all(&inbox);
        std::fs::create_dir_all(&inbox).unwrap();
        std::fs::write(inbox.join("a.txt"), b"hi").unwrap();

        let cfg = AgentConfig {
            keys: BoundKeys {
                control: Some(ctrl.fingerprint()),
                monitor: None,
            },
            inbox: inbox.clone(),
        };
        let (port, handle) = serve_once(cfg).unwrap();
        let mut c = WireClient::connect(&format!("127.0.0.1:{port}"), &kp).unwrap();

        c.rename_remote("a.txt", "b.txt").expect("改名应成功");
        assert!(inbox.join("b.txt").exists());
        assert!(!inbox.join("a.txt").exists());

        // 目标是已存在文件时应报错，而不是覆盖
        std::fs::write(inbox.join("c.txt"), b"x").unwrap();
        let err = c.rename_remote("b.txt", "c.txt").expect_err("不该覆盖");
        assert!(err.contains("已存在"), "{err}");

        c.delete_remote("c.txt").expect("删除应成功");
        assert!(!inbox.join("c.txt").exists());

        c.close();
        let _ = handle.join();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn monitor_role_cannot_rename_or_delete() {
        let (ctrl, _kp) = keys("rw-mon");
        let mut seed = [0u8; crate::infra::keys::SEED_LEN];
        seed[0] = 51;
        let mon = KeyPair::from_seed(&seed);
        let dir = std::env::temp_dir().join(format!("opsdesk-rwmon-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let mon_path = dir.join("mon.key");
        mon.save(&mon_path).unwrap();
        let inbox = dir.join("inbox");
        std::fs::create_dir_all(&inbox).unwrap();
        std::fs::write(inbox.join("x.txt"), b"1").unwrap();

        let cfg = AgentConfig {
            keys: BoundKeys {
                control: Some(ctrl.fingerprint()),
                monitor: Some(mon.fingerprint()),
            },
            inbox: inbox.clone(),
        };
        let (port, handle) = serve_once(cfg).unwrap();
        let mut c = WireClient::connect(&format!("127.0.0.1:{port}"), &mon_path).unwrap();

        assert!(c.rename_remote("x.txt", "y.txt").unwrap_err().contains("被拒"));
        assert!(c.delete_remote("x.txt").unwrap_err().contains("被拒"));
        assert!(inbox.join("x.txt").exists(), "监视角色不该改动文件");

        c.close();
        let report = handle.join().unwrap().expect("有报告");
        assert!(report.denied_ops >= 2, "两次都应记入 denied_ops");
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn control_role_uploads_and_lists() {
        let (ctrl, kp) = keys("up");
        let dir = kp.parent().unwrap().to_path_buf();
        let payload = dir.join("hello.bin");
        std::fs::write(&payload, vec![9u8; 128 * 1024]).unwrap();
        let inbox = dir.join("inbox");
        let cfg = AgentConfig {
            keys: BoundKeys {
                control: Some(ctrl.fingerprint()),
                monitor: None,
            },
            inbox: inbox.clone(),
        };
        let (port, handle) = serve_once(cfg).unwrap();

        let mut c = WireClient::connect(&format!("127.0.0.1:{port}"), &kp).unwrap();
        let mut seen = 0u64;
        c.put_file(&payload, &mut |sent| seen = sent).expect("上传成功");
        assert_eq!(seen, 128 * 1024, "进度回调要跑到末尾");

        let listing = c.list("").expect("列目录");
        assert!(
            listing.iter().any(|(n, is_dir, len)| n == "hello.bin" && !is_dir && *len == 128 * 1024),
            "列表里应有刚上传的文件：{listing:?}"
        );
        c.close();
        let _ = handle.join();
        let _ = std::fs::remove_dir_all(&dir);
    }
}
