//! 联调工具：只完成 QUIC 握手、**不开流也不发 Hello**，看被控端多久把连接关掉。
//!
//! 用来验未认证阶段的截止时间与准入配额：`accept_loop` 每个连接一个 blocking
//! 线程，没有截止时间时十几条这种连接就能把工控机拖垮。正常预期是每条连接在
//! `OPSDESK_HANDSHAKE_DEADLINE_MS`（默认 8 s）左右被对端关闭。
//!
//! 不进发布包：`tools/package.ps1` 只拷 `opsdesk-client.exe` / `opsdesk-host.exe`。
//!
//! 用法：
//!
//! ```text
//! cargo run -p opsdesk-net --bin flood_probe -- 192.168.78.134:21118 \
//!     --conns 16 --hold 20 --interval 100
//! ```
//!
//! 参数：`--conns`（默认 8）、`--hold`（观察秒数，默认 20）、`--interval`
//! （建连间隔毫秒，默认 100）、`--server-name`（默认 `opsdesk.local`）。

use std::net::SocketAddr;
use std::time::{Duration, Instant};

use opsdesk_net::{client_endpoint, TestVerifier};

fn arg(args: &[String], name: &str) -> Option<String> {
    args.iter()
        .position(|a| a == name)
        .and_then(|i| args.get(i + 1))
        .cloned()
}

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let target = args
        .first()
        .filter(|a| !a.starts_with("--"))
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("用法：flood_probe <ip:port> [--conns N] [--hold S]"))?;
    let addr: SocketAddr = target.parse()?;
    let conns: usize = arg(&args, "--conns")
        .and_then(|v| v.parse().ok())
        .unwrap_or(8);
    let hold: u64 = arg(&args, "--hold")
        .and_then(|v| v.parse().ok())
        .unwrap_or(20);
    let interval: u64 = arg(&args, "--interval")
        .and_then(|v| v.parse().ok())
        .unwrap_or(100);
    let server_name = arg(&args, "--server-name").unwrap_or_else(|| "opsdesk.local".into());

    let rt = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    rt.block_on(async move {
        opsdesk_net::install_crypto();
        // TestVerifier 接受任意证书：这个工具不验身份，只看连接活多久。
        let endpoint = client_endpoint(TestVerifier::new(true))?;
        let mut opened = Vec::new();
        for i in 0..conns {
            match endpoint.connect(addr, &server_name) {
                Ok(connecting) => match connecting.await {
                    Ok(conn) => {
                        println!("conn {i}: established");
                        opened.push(conn);
                    }
                    Err(e) => println!("conn {i}: connect failed: {e}"),
                },
                Err(e) => println!("conn {i}: endpoint.connect failed: {e}"),
            }
            if interval > 0 {
                tokio::time::sleep(Duration::from_millis(interval)).await;
            }
        }
        println!("--- {} connections established, holding {:?} ---", opened.len(), Duration::from_secs(hold));

        let start = Instant::now();
        let deadline = Duration::from_secs(hold);
        loop {
            let open = opened.iter().filter(|c| c.close_reason().is_none()).count();
            println!(
                "t={:>4.1}s open={}/{}",
                start.elapsed().as_secs_f32(),
                open,
                opened.len()
            );
            if open == 0 || start.elapsed() >= deadline {
                break;
            }
            tokio::time::sleep(Duration::from_secs(1)).await;
        }

        for (i, conn) in opened.iter().enumerate() {
            let reason = conn
                .close_reason()
                .map(|r| format!("{r:?}"))
                .unwrap_or_else(|| "still open at end of probe".to_string());
            println!("conn {i}: {reason}");
        }
        Ok::<_, anyhow::Error>(())
    })
}
