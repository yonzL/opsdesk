// 桌面应用：Windows 上不弹控制台窗口（日志写文件，见 init_logging）
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::Result;
use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::util::SubscriberInitExt as _;
use tracing_subscriber::EnvFilter;

/// 启动时清理过期日志（保留 90 天）。桌面端不需要常驻定时器，开一次够用。
fn sweep_old_logs() {
    let dir = exe_dir().join("logs");
    if !dir.exists() {
        return;
    }
    let audit = opsdesk_ui::infra::audit_log::cleanup(&dir);
    // 分发日志用同一套规则
    let names: Vec<String> = std::fs::read_dir(&dir)
        .map(|it| {
            it.filter_map(|e| e.ok())
                .filter_map(|e| e.file_name().to_str().map(|s| s.to_string()))
                .collect()
        })
        .unwrap_or_default();
    let olds = opsdesk_ui::infra::logfile::expired(
        &names,
        "push",
        &opsdesk_ui::infra::logfile::today(),
        opsdesk_ui::infra::logfile::KEEP_DAYS,
    );
    let mut push = 0;
    for n in olds {
        if std::fs::remove_file(dir.join(n)).is_ok() {
            push += 1;
        }
    }
    if audit + push > 0 {
        tracing::info!(audit, push, "已清理过期日志");
    }
}

fn main() -> ExitCode {
    let _log_guard = init_logging();
    sweep_old_logs();
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!(error = %format!("{e:#}"), "启动失败");
            eprintln!("错误: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(|s| s.as_str()) {
        // 双击启动（无参数）：直接开界面
        None => open_ui(ThemeArg::parse(&args)),
        Some("--help" | "-h") => {
            print_help();
            Ok(())
        }
        Some("--version" | "-V") => {
            println!("{}", opsdesk_ui::version_line());
            Ok(())
        }
        Some("--ui") => open_ui(ThemeArg::parse(&args)),
        Some("--push") => push_cli(&args),
        Some("--perm-check") => perm_check_cli(&args),
        Some("--agent-serve") => agent_serve_cli(&args),
        Some("--agent-put") => agent_put_cli(&args),
        Some("--frame-probe") => frame_probe_cli(&args),
        Some("--put-probe") => put_probe_cli(&args),
        Some("--input-probe") => input_probe_cli(&args),
        Some("--keygen") => keygen_cli(&args),
        // --autoconnect ADDR：启动后直接对这台主机开会话窗（跳过 GUI 点击）。
        // 排障与自动化用，等价于在通讯录里双击那一行。
        Some("--autoconnect") => {
            let Some(addr) = args.get(1) else {
                anyhow::bail!("--autoconnect 需要一个地址，例如 192.168.78.67:21118");
            };
            std::env::set_var("AERLYN_AUTOCONNECT_HOST", addr);
            open_ui(ThemeArg::parse(&args))
        }
        Some(other) => {
            print_help();
            anyhow::bail!("未知参数: {other}");
        }
    }
}

/// 无界面分发：跑**真实**链路（复制 + SHA256 + 并发 + 断点续传 + push 日志）。
///
/// 这条路径与推送窗口共用 `state::push_run` + `infra::local_copy`，
/// 用于在没有可靠截图的情况下验证分发核心（也便于脚本化回归）。
///
/// 用法：
/// `opsdesk-client --push --file X --base DIR --to a,b,c [--concurrency 2]`
fn push_cli(args: &[String]) -> Result<()> {
    let get = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let file = get("--file").ok_or_else(|| anyhow::anyhow!("缺少 --file"))?;
    let base_arg = get("--base");
    // 两个 ``--base`` 语义：本地模式是落盘目录（默认 `push-targets`），
    // 真协议模式是被控端收件目录下的子目录（空 = 收件根）。
    let base = base_arg.clone().unwrap_or_else(|| "push-targets".to_string());
    let targets = get("--to").ok_or_else(|| anyhow::anyhow!("缺少 --to"))?;
    let concurrency: usize = get("--concurrency")
        .and_then(|s| s.parse().ok())
        .unwrap_or(1);

    let src = std::path::PathBuf::from(&file);
    let bytes = std::fs::metadata(&src)?.len();
    let digest = opsdesk_ui::infra::hash::sha256_file(&src)?;
    let targets: Vec<String> = targets
        .split(',')
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .collect();

    let mut state = opsdesk_ui::state::push::PushState::new(targets.clone(), bytes);
    let conc = state.set_concurrency(concurrency);
    let spec = opsdesk_ui::state::push_run::SendSpec {
        file_name: src
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_else(|| "payload.bin".into()),
        bytes,
        sha256: digest.clone(),
        resume_from: 0,
    };
    // 默认走真协议（`FileOffer → 块 → FileEnd → FileDone`）。
    // `--local-copy` 保留旧的本地复制路径，只用于没有可用被控端时的回归/演示。
    let local_copy = args.iter().any(|a| a == "--local-copy");
    let trust_new = args.iter().any(|a| a == "--trust-new");
    let block = get("--block").and_then(|s| s.parse::<u32>().ok());
    let report = if local_copy {
        let mut transfer = opsdesk_ui::infra::local_copy::LocalCopyTransfer::new(&base, &src);
        opsdesk_ui::state::push_run::run_to_completion(&mut state, &mut transfer, &spec)
    } else {
        let key_path = match get("--key") {
            Some(p) => std::path::PathBuf::from(p),
            None => {
                return Err(anyhow::anyhow!(
                    "真协议推送需要 --key <私钥路径>；要用旧的本地复制加 --local-copy"
                ))
            }
        };
        let known_hosts =
            opsdesk_ui::infra::book_io::book_json_path().with_file_name("known_hosts.json");
        let remote_dir = base_arg.clone().unwrap_or_default();
        let mut transfer = opsdesk_ui::infra::net_transfer::NetTransfer::new(
            key_path,
            known_hosts,
            src.clone(),
            remote_dir,
        );
        if trust_new {
            transfer = transfer.with_trust_new();
        }
        if let Some(b) = block {
            transfer = transfer.with_block(b, 8);
        }
        opsdesk_ui::state::push_run::run_to_completion(&mut state, &mut transfer, &spec)
    };

    // 写 push 日志（按天一份）
    let log_dir = std::path::PathBuf::from(&base).join("logs");
    let today = today_string();
    for (i, row) in state.rows().iter().enumerate() {
        let rec = opsdesk_ui::infra::push_log::PushRecord {
            target: row.addr.clone(),
            file: src
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default(),
            dest: format!("{}/{}", base, opsdesk_ui::infra::local_copy::host_dir_name(&row.addr)),
            bytes,
            elapsed_ms: 0,
            ok: row.state == opsdesk_ui::state::push::RowState::Done,
            sha256: digest.clone(),
            sha256_match: Some(row.state == opsdesk_ui::state::push::RowState::Done),
            note: row.note.clone(),
        };
        let _ = i;
        if let Err(e) = opsdesk_ui::infra::push_log::append(&log_dir, &today, &rec) {
            eprintln!("写 push 日志失败: {e}");
        }
    }

    println!(
        "{{\"file\":\"{}\",\"bytes\":{},\"sha256\":\"{}\",\"concurrency\":{},\"done\":{},\"failed\":{},\"skipped\":{},\"cancelled\":{}}}",
        file, bytes, digest, conc, report.done, report.failed, report.skipped, report.cancelled
    );
    Ok(())
}

/// 权限表自查：读 `keys.json`，对每把钥匙 × 每种消息打印放行/拒绝与原因。
///
/// 用途：验证 S3 的权限模型（两把钥匙 + 逐消息校验 + TOFU）在真实配置文件上成立。
/// 用法：`opsdesk-client --perm-check --keys keys.json --target ip:port --host-fp FP`
fn perm_check_cli(args: &[String]) -> Result<()> {
    use opsdesk_ui::state::perm::Intent;

    let get = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let keys_path = get("--keys").ok_or_else(|| anyhow::anyhow!("缺少 --keys"))?;
    let key_name = get("--key-name").unwrap_or_default();
    let intent = Intent::from_str(&get("--intent").unwrap_or_else(|| "control".into()));

    let file = opsdesk_ui::infra::perm_io::PermFile::load(std::path::Path::new(&keys_path))?;
    let reg = file.to_registry();

    println!(
        "{{\"keys\":{},\"default\":\"{}\",\"known_hosts\":{}}}",
        reg.key_count(),
        reg.default_key().unwrap_or(""),
        reg.host_count()
    );
    println!("界面选择：{}（仅界面行为，不改变权限）", intent.label());
    match reg.resolve(&key_name) {
        Ok(k) => {
            println!("将使用密钥：{}", k.name);
            println!("私钥路径：{}", if k.path.is_empty() { "（未登记）" } else { &k.path });
            println!(
                "权限：由服务端按这把公钥绑定的角色决定——客户端无权更改；\
                 若服务端绑的是监视公钥，本次只会收到画面"
            );
        }
        Err(e) => println!("拒绝 — {}", e.message()),
    }
    Ok(())
}
/// 打印一行；无控制台（双击启动的 GUI 子系统）时忽略失败，不让 println! panic。
fn say(line: impl AsRef<str>) {
    use std::io::Write as _;
    let text = line.as_ref();
    if writeln!(std::io::stdout(), "{text}").is_err() {
        let _ = writeln!(std::io::stderr(), "{text}");
    }
}
/// 生成一对密钥并打印指纹（公钥给被控端绑定用）。
///
/// `--keygen --out keys/ctrl.key`
fn keygen_cli(args: &[String]) -> Result<()> {
    let get = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let out = get("--out").ok_or_else(|| anyhow::anyhow!("缺少 --out"))?;
    // `--if-missing`：装机脚本用。已经有一把就用它，不重新生成——
    // 换钥匙等于换身份，被控端那边的 `--control` 绑定会立刻失效。
    let if_missing = args.iter().any(|a| a == "--if-missing");
    let fp_only = args.iter().any(|a| a == "--fp-only");
    let path = std::path::Path::new(&out);
    let comment = get("--comment").unwrap_or_else(|| {
        // 默认备注取密钥名：粘进被控端 authorized_keys 之后能看出是谁的钥匙
        path.file_stem()
            .map(|s| format!("{}@opsDesk", s.to_string_lossy()))
            .unwrap_or_else(|| "opsdesk@unknown".into())
    });
    let k = if if_missing && path.is_file() {
        opsdesk_ui::infra::keys::KeyPair::load(path).map_err(anyhow::Error::msg)?
    } else {
        let k = opsdesk_ui::infra::keys::KeyPair::generate();
        k.save(path)
            .map_err(|e| anyhow::anyhow!("保存失败: {e}"))?;
        k
    };
    // 私钥总会在；`.pub` 缺失就补写一份（老安装脚本只生成私钥）
    let pub_path = path.with_extension("pub");
    if !pub_path.is_file() {
        k.save_pair(path, &comment)
            .map_err(|e| anyhow::anyhow!("写 .pub 失败: {e}"))?;
    }
    if fp_only {
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout(), "{}", k.fingerprint());
        return Ok(());
    }
    // 无控制台（windows_subsystem=windows）时 println 会失败，这里容错处理
    let line = format!(
        "{{\"private\":\"{}\",\"public\":\"{}\",\"public_b64\":\"{}\",\"fingerprint\":\"{}\"}}",
        out,
        pub_path.display(),
        k.public_b64(),
        k.fingerprint()
    );
    use std::io::Write as _;
    if writeln!(std::io::stdout(), "{line}").is_err() {
        // 退回到 stderr；两者都不可用就算了，指纹可以从私钥文件再算
        let _ = writeln!(std::io::stderr(), "{line}");
    }
    Ok(())
}
/// 被控端：起一次监听并处理一次连接（最小可用，用于真机/回环联调）。
///
/// `--agent-serve --control SHA256:ctrl --monitor SHA256:mon --inbox DIR [--port 0]`
fn agent_serve_cli(args: &[String]) -> Result<()> {
    use opsdesk_ui::infra::agent::{AgentConfig, BoundKeys};

    let get = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    // 也支持直接给私钥文件：由它自己算指纹（CLI 无控制台时 stdout 不可靠）
    let fp_of = |path: Option<String>| -> Option<String> {
        path.and_then(|p| opsdesk_ui::infra::keys::KeyPair::load(std::path::Path::new(&p)).ok())
            .map(|k| k.fingerprint())
    };
    let cfg = AgentConfig {
        keys: BoundKeys {
            control: get("--control").or_else(|| fp_of(get("--control-key"))),
            monitor: get("--monitor").or_else(|| fp_of(get("--monitor-key"))),
        },
        inbox: std::path::PathBuf::from(get("--inbox").unwrap_or_else(|| "inbox".into())),
    };
    let want_port: u16 = get("--port")
        .and_then(|p| p.parse().ok())
        .unwrap_or(0);
    let max_conn: Option<usize> = get("--max").and_then(|v| v.parse().ok());
    // 干跑：只记录输入、不注入（回环测精度用，避免注入→光标移动→再捕获的反馈环）
    if args.iter().any(|a| a == "--no-inject") {
        opsdesk_ui::infra::input::set_dry_run(true);
        say("{\"dry_run\":true}");
    }
    // 配置校验失败时给出直白原因并退出（不要带着错配置监听）
    cfg.keys.validate().map_err(|e| anyhow::anyhow!(e))?;
    let (port, handle) = opsdesk_ui::infra::agent::serve_loop(want_port, cfg, max_conn)
        .map_err(|e| anyhow::anyhow!("监听失败: {e}"))?;
    say(format!("{{\"listening\":{port}}}"));
    match handle.join() {
        Ok(reports) if !reports.is_empty() => {
            for r in reports {
                say(format!(
                    "{{\"role\":\"{:?}\",\"written\":{},\"sha_match\":{},\"denied\":{}}}",
                    r.role,
                    r.written_bytes,
                    r.sha_match.map(|b| b as i32).unwrap_or(-1),
                    r.denied_ops
                ));
            }
        }
        _ => say("{\"role\":null}"),
    }
    Ok(())
}

/// 直接通过协议发一条鼠标事件，用于验收"输入链路"（agent 侧会打印 inject pointer）。
///
/// `--input-probe --addr ip:port --key priv.key --x 100 --y 200 [--click]`
/// 真协议输入探针：移动、点击、按键、打字。
///
/// `--input-probe --addr ip:port --key control.key [--x 400 --y 300] [--click] [--text "abc"]`
///
/// 旧实现走的是 v1 的 JSON 协议（`infra::client::WireClient`），和现在的
/// Aerlyn Wire host 对不上话；这里换成 `Probe` + `Link`，与会话窗同一条路。
fn input_probe_cli(args: &[String]) -> Result<()> {
    use opsdesk_client::{InputBatch, InputEvent, LinkCommand, LinkEvent, LinkOptions, Probe};
    use opsdesk_identity::KeyPair;
    use std::time::Duration;

    let get = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let addr = get("--addr").unwrap_or_else(|| "127.0.0.1:21118".into());
    let key_path = get("--key").ok_or_else(|| anyhow::anyhow!("缺少 --key"))?;
    let x: i32 = get("--x").and_then(|v| v.parse().ok()).unwrap_or(400);
    let y: i32 = get("--y").and_then(|v| v.parse().ok()).unwrap_or(300);
    let text = get("--text");
    let click = args.iter().any(|a| a == "--click");

    let sock: std::net::SocketAddr = addr
        .parse()
        .map_err(|_| anyhow::anyhow!("--addr 要写成 ip:port"))?;
    let (key, _created) = KeyPair::load_or_create(std::path::Path::new(&key_path))
        .map_err(|e| anyhow::anyhow!("读密钥失败: {e}"))?;

    let mut opts = LinkOptions::new(sock);
    opts.video.display = 1;
    opts.video.active = true;

    let probe =
        Probe::open(&opts, Duration::from_secs(5)).map_err(|e| anyhow::anyhow!("连接失败: {e}"))?;
    say(format!("peer cert: {}", probe.cert_fp));
    let link = probe
        .start(&opts, key)
        .map_err(|e| anyhow::anyhow!("开始会话失败: {e}"))?;

    // 等一个 Ready，确认对端认下了这一侧的身份；输入不依赖画面，所以超时也继续。
    let mut ready = false;
    for _ in 0..20 {
        match link.recv_timeout(Duration::from_millis(300)) {
            Some(LinkEvent::Ready {
                width, height, codec, ..
            }) => {
                say(format!("ready: {width}x{height} codec={codec}"));
                ready = true;
                break;
            }
            Some(LinkEvent::Closed { reason }) => anyhow::bail!("会话被关闭: {reason}"),
            Some(_) | None => {}
        }
    }
    if !ready {
        say("ready: 没等到（继续发输入）".to_string());
    }

    let mut seq = 0u32;
    let mut sent = 0usize;
    let mut send = |events: Vec<InputEvent>| -> Result<()> {
        seq += 1;
        let batch = InputBatch {
            seq,
            ts_us: u64::from(seq) * 1000,
            monitor: 1,
            events,
        };
        if !link.send(LinkCommand::Input(batch)) {
            anyhow::bail!("发送输入失败（连接已断）");
        }
        sent += 1;
        std::thread::sleep(Duration::from_millis(120));
        Ok(())
    };

    send(vec![InputEvent::Move { x, y }])?;
    if click {
        // 与 host 的 `inject.step` 用同一个时钟（SystemTime::now），同机回环时可直接相减。
        if let Ok(d) = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH) {
            eprintln!("click_at_ms={}", d.as_millis());
        }
        send(vec![
            InputEvent::Button {
                button: 0,
                down: true,
                x,
                y,
            },
            InputEvent::Button {
                button: 0,
                down: false,
                x,
                y,
            },
        ])?;
    }
    if let Some(t) = text {
        say(format!("typed: {t}"));
        send(vec![InputEvent::Text { text: t }])?;
    }
    // 安全桌面上 `SendInput` 的 Unicode 路径（KEYEVENTF_UNICODE）会被登录界面忽略，
    // 只有虚拟键（VK）能进去。所以登录界面输密码要走 `--vk-text`，按字符发 VK。
    if let Some(t) = get("--vk-text") {
        for ch in t.chars() {
            let vk = match ch {
                'a'..='z' => ch.to_ascii_uppercase() as u16,
                'A'..='Z' => ch as u16,
                '0'..='9' => ch as u16,
                ' ' => 0x20,
                '.' => 0xBE,
                '-' => 0xBD,
                _ => continue,
            };
            send(vec![InputEvent::Key {
                vk,
                scan: 0,
                chr: u32::from(ch),
                mods: 0,
                down: true,
            }])?;
            send(vec![InputEvent::Key {
                vk,
                scan: 0,
                chr: u32::from(ch),
                mods: 0,
                down: false,
            }])?;
        }
    }
    if args.iter().any(|a| a == "--enter") {
        // 登录界面输完密码要回车；`vk: 0x0D` 是 VK_RETURN。
        send(vec![InputEvent::Key {
            vk: 0x0D,
            scan: 0x1C,
            chr: 0,
            mods: 0,
            down: true,
        }])?;
        send(vec![InputEvent::Key {
            vk: 0x0D,
            scan: 0x1C,
            chr: 0,
            mods: 0,
            down: false,
        }])?;
    }

    // 给 host 一点时间把最后一批注入完再断开。
    std::thread::sleep(Duration::from_millis(400));
    link.close();
    say(format!(
        "{{\"sent\":{sent},\"x\":{x},\"y\":{y}}}"
    ));
    Ok(())
}

/// 走真协议上传一个文件，打印续传起点与结果（验证断点续传）。
///
/// `--put-probe --addr ip:port --key priv.key --file X`
fn put_probe_cli(args: &[String]) -> Result<()> {
    let get = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let addr = get("--addr").unwrap_or_else(|| "127.0.0.1:21118".into());
    let key = get("--key").ok_or_else(|| anyhow::anyhow!("缺少 --key"))?;
    let file = get("--file").ok_or_else(|| anyhow::anyhow!("缺少 --file"))?;

    let mut c = opsdesk_ui::infra::client::WireClient::connect(&addr, std::path::Path::new(&key))
        .map_err(|e| anyhow::anyhow!("连接失败: {e}"))?;
    let mut first = None;
    let mut last = 0u64;
    c.put_file(std::path::Path::new(&file), &mut |sent| {
        if first.is_none() {
            first = Some(sent);
        }
        last = sent;
    })
    .map_err(|e| anyhow::anyhow!("上传失败: {e}"))?;
    c.close();
    say(format!(
        "{{\"resume_from\":{},\"final\":{}}}",
        first.unwrap_or(0),
        last
    ));
    Ok(())
}
/// 取一帧并打印尺寸与字节数（验证"所有屏/单屏"是否真的生效）。
///
/// `--frame-probe --addr ip:port --key priv.key --monitor 0`
fn frame_probe_cli(args: &[String]) -> Result<()> {
    let get = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let addr = get("--addr").unwrap_or_else(|| "127.0.0.1:21118".into());
    let key = get("--key").ok_or_else(|| anyhow::anyhow!("缺少 --key"))?;
    let monitor: u8 = get("--monitor").and_then(|v| v.parse().ok()).unwrap_or(0);

    let mut c = opsdesk_ui::infra::client::WireClient::connect(&addr, std::path::Path::new(&key))
        .map_err(|e| anyhow::anyhow!("连接失败: {e}"))?;
    let (w, h, jpg) = c.frame(monitor).map_err(|e| anyhow::anyhow!("取帧失败: {e}"))?;
    c.close();
    say(format!(
        "{{\"monitor\":{monitor},\"width\":{w},\"height\":{h},\"jpeg_bytes\":{}}}",
        jpg.len()
    ));
    Ok(())
}

/// 客户端：按给定指纹连上去上传一个文件，打印服务端答复。
///
/// `--agent-put --port P --key-fp SHA256:ctrl --file X`
fn agent_put_cli(args: &[String]) -> Result<()> {
    use opsdesk_ui::infra::wire::{self, Hello, Request, Response, Welcome};
    use std::io::Write;

    let get = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let port: u16 = get("--port")
        .ok_or_else(|| anyhow::anyhow!("缺少 --port"))?
        .parse()?;
    let key_fp = get("--key-fp").unwrap_or_default();
    let file = get("--file").ok_or_else(|| anyhow::anyhow!("缺少 --file"))?;
    let data = std::fs::read(&file)?;

    let mut s = std::net::TcpStream::connect(("127.0.0.1", port))?;
    let mut reader = s.try_clone()?;
    let key = opsdesk_ui::infra::keys::KeyPair::load(std::path::Path::new(&key_fp))
        .map_err(|e| anyhow::anyhow!("读私钥失败: {e}"))?;
    wire::write_frame(
        &mut s,
        &Hello {
            public_b64: key.public_b64(),
            actor_host: std::env::var("COMPUTERNAME").unwrap_or_default(),
        },
    )?;
    let chal: opsdesk_ui::infra::wire::Challenge = wire::read_frame(&mut reader)?;
    let sig = base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        key.sign(&chal.nonce),
    );
    wire::write_frame(&mut s, &opsdesk_ui::infra::wire::Auth { sig_b64: sig })?;
    let welcome: Welcome = wire::read_frame(&mut reader)?;
    say(format!("welcome: {welcome:?}"));
    if !matches!(welcome, Welcome::Ok { .. }) {
        return Ok(());
    }

    let name = std::path::Path::new(&file)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| "payload.bin".into());
    wire::write_frame(
        &mut s,
        &Request::PutStart {
            name,
            size: data.len() as u64,
        },
    )?;
    let _: Response = wire::read_frame(&mut reader)?;

    let mut denied = 0;
    let mut offset = 0u64;
    for chunk in data.chunks(64 * 1024) {
        wire::write_frame(
            &mut s,
            &Request::PutChunk {
                offset,
                data: chunk.to_vec(),
            },
        )?;
        let r: Response = wire::read_frame(&mut reader)?;
        if matches!(r, Response::Denied { .. }) {
            denied += 1;
        }
        offset += chunk.len() as u64;
    }
    let sha = opsdesk_ui::infra::hash::sha256_bytes(&data);
    wire::write_frame(&mut s, &Request::PutEnd { sha256: sha })?;
    let end: Response = wire::read_frame(&mut reader)?;
    say(format!("end: {end:?} (denied chunks: {denied})"));
    let _ = s.flush();
    Ok(())
}
/// `YYYY-MM-DD`（本地时区近似：用 UTC 日期，日志按天切分够用）。
fn today_string() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = secs / 86_400;
    // 从 1970-01-01 起算的民用日期
    let z = days as i64 + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = if m <= 2 { y + 1 } else { y };
    format!("{y:04}-{m:02}-{d:02}")
}

#[derive(Clone, Copy)]
enum ThemeArg {
    System,
    Dark,
    Light,
}

impl ThemeArg {
    fn parse(args: &[String]) -> Self {
        match args
            .iter()
            .position(|a| a == "--theme")
            .and_then(|i| args.get(i + 1))
            .map(|s| s.as_str())
        {
            Some("dark") => ThemeArg::Dark,
            Some("light") => ThemeArg::Light,
            _ => ThemeArg::System,
        }
    }
}

#[cfg(feature = "ui")]
fn open_ui(theme: ThemeArg) -> Result<()> {
    use opsdesk_ui::app::ThemePreference;
    let pref = match theme {
        ThemeArg::Dark => ThemePreference::Dark,
        ThemeArg::Light => ThemePreference::Light,
        // 跟随系统：读 HKCU 的 AppsUseLightTheme（0=深色，1=浅色），读不到就按浅色
        ThemeArg::System => {
            if windows_apps_use_light() == Some(false) {
                ThemePreference::Dark
            } else {
                ThemePreference::Light
            }
        }
    };
    let book = exe_dir().join("book.json");
    tracing::info!(?pref, path = %book.display(), "打开通讯录");
    opsdesk_ui::window::book::run(book, pref)
}

#[cfg(not(feature = "ui"))]
fn open_ui(_theme: ThemeArg) -> Result<()> {
    anyhow::bail!("这个构建没有界面：用 `cargo build -p opsdesk-client --features ui`")
}

/// 读注册表 `HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize\AppsUseLightTheme`。
///
/// 返回 `Some(true)` = 浅色，`Some(false)` = 深色，`None` = 读不到（走默认）。
/// 不引入额外依赖：直接问 `reg.exe`，一次启动只调一次，代价可忽略。
fn windows_apps_use_light() -> Option<bool> {
    if !cfg!(windows) {
        return None;
    }
    let out = std::process::Command::new("reg")
        .args([
            "query",
            r"HKCU\Software\Microsoft\Windows\CurrentVersion\Themes\Personalize",
            "/v",
            "AppsUseLightTheme",
        ])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    // reg query 输出的是 `AppsUseLightTheme    REG_DWORD    0x0` —— 十六进制，别直接 parse::<u32>
    let raw = text.split_whitespace().last()?;
    let digits = raw.strip_prefix("0x").or_else(|| raw.strip_prefix("0X")).unwrap_or(raw);
    let value = u32::from_str_radix(digits, 16).ok()?;
    Some(value != 0)
}

/// exe 所在目录（数据、配置、日志都放这里，用户看得见）。
pub fn exe_dir() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(std::env::temp_dir)
}

/// 日志：`tracing` + `tracing-subscriber`，按天切分写 `<exe>/logs/opsdesk-client.YYYY-MM-DD.log`。
///
/// - `RUST_LOG` 覆盖默认级别（默认 `info`）；
/// - `gpui` 一类的 `log` crate 记录通过 `tracing-log` 桥接进来（GPUI 内部仍在用 `log`）；
/// - 返回的 guard 必须在 `main` 存续期间存活，否则后台写盘线程会被回收、末行日志丢失。
fn init_logging() -> tracing_appender::non_blocking::WorkerGuard {
    let dir = exe_dir().join("logs");
    let _ = std::fs::create_dir_all(&dir);

    // 按天切分：tracing-appender 会在跨天时换文件，文件名带日期前缀。
    // 已知限制：agent 与控制器是同一个 exe，两个进程写**同一个**日志文件时行会互相覆盖
    // （tracing-appender 不跨进程安全）。带 PID 的文件名试验过，但会让写入变成 0 字节，
    // 所以保持固定名；验收时只起一个写日志的进程即可（见 docs/34 坑清单第 14 条）。
    let appender = tracing_appender::rolling::daily(&dir, "opsdesk-client.log");
    let (writer, guard) = tracing_appender::non_blocking(appender);

    // `log` → `tracing` 桥：让 GPUI/winit 的 log::info! 也进同一个文件
    let _ = tracing_log::LogTracer::init();

    let filter = EnvFilter::try_from_default_env()
        .unwrap_or_else(|_| EnvFilter::new("info,gpui=warn,gpui_windows=warn"));

    let file_layer = tracing_subscriber::fmt::layer()
        .with_writer(writer)
        .with_ansi(false)
        .with_target(true)
        .with_thread_ids(false);

    let _ = tracing_subscriber::registry()
        .with(filter)
        .with(file_layer)
        .try_init();

    guard
}

fn print_help() {
    println!("{}", opsdesk_ui::version_line());
    println!();
    println!("用法: opsdesk-client [选项]");
    println!();
    println!("  (无参数)         打开控制台界面（双击启动）");
    println!("  --ui             打开控制台界面");
    println!("  --theme <mode>   system | dark | light（默认 system）");
    println!("  -V, --version    版本");
    println!("  -h, --help       帮助");
    println!();
    println!("日志: <exe目录>/logs/opsdesk-client.<日期>.log（按天切分，RUST_LOG 可调级别）");
}
