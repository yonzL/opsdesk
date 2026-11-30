//! 通讯录存储层：JSON 自持格式 + CSV 导入导出。
//!
//! 拆成独立模块的目的：存储格式、CSV 互转、增删改这些逻辑不绑死在窗口渲染里，
//! 独立后可单测，也能被 CLI（`--book-import` / `--book-export`）直接复用。
//!
//! 自持格式是 **JSON**（默认 `<exe>/book.json`），CSV 只用于导入/导出：
//!
//! ```csv
//! 分组名,主机名,IPv4地址,端口号,备注,身份
//! 车间,A线-1号,192.168.99.191,21118,东侧机柜,
//! 车间,A线-2号,192.168.99.230,21118,,
//! ```
//!
//! - 第 1 行是表头（必须存在，按列名取值，顺序可变）；
//! - `端口号` 留空用默认 `21118`；`身份` 留空用默认私钥；
//! - `分组名` 相同的行归到一组，按首次出现顺序展示；
//! - CSV 读写用 `csv` crate（引号/逗号/CRLF/BOM 由它处理）。

use std::path::{Path, PathBuf};

/// 被控端默认监听端口（与 docs/25-decisions.md A3 一致：统一可配，缺省 21118）。
pub const DEFAULT_PORT: u16 = 21118;

use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------- 内存结构

/// 内存中的一台主机。
///
/// 从 `book_window.rs` 抽出：字段可见性保持 `pub`，原模块可直接读写。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Host {
    /// 显示名
    pub name: String,
    /// `地址:端口`
    pub addr: String,
    /// 身份私钥路径；`None` 表示用客户端默认私钥
    pub identity: Option<String>,
    /// 备注：列表上鼠标悬浮时显示
    pub note: String,
}

/// 内存中的一个分组（`open` 是折叠状态，会一起持久化）。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Group {
    pub name: String,
    pub hosts: Vec<Host>,
    pub open: bool,
}

// ---------------------------------------------------------------- JSON 结构

/// JSON 里的主机记录。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct HostJson {
    pub name: String,
    /// `地址:端口`
    pub addr: String,
    #[serde(default)]
    pub identity: Option<String>,
    #[serde(default)]
    pub note: String,
}

/// JSON 里的分组记录。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct GroupJson {
    pub name: String,
    #[serde(default = "default_open")]
    pub open: bool,
    #[serde(default)]
    pub hosts: Vec<HostJson>,
}

/// 缺 `open` 字段时默认展开。
pub fn default_open() -> bool {
    true
}

/// JSON 通讯录根对象。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct BookJson {
    #[serde(default = "default_version")]
    pub version: u32,
    #[serde(default)]
    pub groups: Vec<GroupJson>,
}

/// 缺 `version` 字段时默认 1。
pub fn default_version() -> u32 {
    1
}

// ---------------------------------------------------------------- 路径

/// 通讯录 JSON 的默认路径：**exe 同目录**（取不到再退回 `%ProgramData%\LDesk\book.json`）。
/// 安装脚本写的"启动即连"文件：exe 同目录的 `autoconnect.txt`，内容是一行 `ip:port`。
///
/// 存在的理由与 `book.json` 不同：通讯录是给人看的、可以编辑；这个文件是**装机时**
/// 由 `install-client.bat` 写下的既定事实（这台机器只服务一个控制端），用户不该改它。
pub fn autoconnect_path() -> PathBuf {
    exe_dir()
        .unwrap_or_else(|| std::path::PathBuf::from("."))
        .join("autoconnect.txt")
}

/// 读 `autoconnect.txt`：找不到文件就是"没有"。
///
/// 按字节读再 lossy 解码，因为安装脚本用 cmd 写这个文件，注释行会带**控制台代码页**
/// 的字节（简体中文机器上是 GBK）。`read_to_string` 遇到非 UTF-8 直接报错，
/// 整条免配连接会静默失效——这正是第一版的行为。
pub fn read_autoconnect() -> Option<String> {
    parse_autoconnect(&String::from_utf8_lossy(&std::fs::read(autoconnect_path()).ok()?))
}

/// 从文件内容里挑出地址：跳过空行与 `#` 注释，取第一行有效内容。
///
/// 允许注释是因为安装脚本会往这个文件里写一行说明（谁写的、什么时候写的），
/// 而运维习惯直接在文件里改地址再重启客户端。
pub fn parse_autoconnect(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with('#'))
        .map(str::to_string)
}

pub fn book_json_path() -> PathBuf {
    if let Some(dir) = exe_dir() {
        return dir.join("book.json");
    }
    // 便携口径：exe 同目录，不再退到 ProgramData。
    let base = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    Path::new(&base).join("LDesk").join("book.json")
}

/// 可执行文件所在目录（桌面应用把数据放这里，用户看得见、便于备份）。
pub fn exe_dir() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    exe.parent().map(|p| p.to_path_buf())
}

/// 老式 CSV 通讯录的默认路径：`%ProgramData%\LDesk\book.csv`（只用于迁移读取）。
pub fn default_book_path() -> PathBuf {
    // 便携口径：exe 同目录，不再退到 ProgramData。
    let base = std::env::current_exe()
        .ok()
        .and_then(|p| p.parent().map(|d| d.to_path_buf()))
        .unwrap_or_else(|| std::path::PathBuf::from("."));
    Path::new(&base).join("LDesk").join("book.csv")
}

// ---------------------------------------------------------------- 内存 <-> JSON

/// 内存结构 → JSON 结构。备注是用户手填的，必须原样落盘。
pub fn groups_to_json(groups: &[Group]) -> BookJson {
    BookJson {
        version: 1,
        groups: groups
            .iter()
            .map(|g| GroupJson {
                name: g.name.clone(),
                open: g.open,
                hosts: g
                    .hosts
                    .iter()
                    .map(|h| HostJson {
                        name: h.name.clone(),
                        addr: h.addr.clone(),
                        identity: h.identity.clone(),
                        note: h.note.clone(),
                    })
                    .collect(),
            })
            .collect(),
    }
}

/// JSON 结构 → 内存结构。
pub fn json_to_groups(b: &BookJson) -> Vec<Group> {
    b.groups
        .iter()
        .map(|g| Group {
            name: g.name.clone(),
            open: g.open,
            hosts: g
                .hosts
                .iter()
                .map(|h| Host {
                    name: h.name.clone(),
                    addr: h.addr.clone(),
                    identity: h.identity.clone(),
                    note: h.note.clone(),
                })
                .collect(),
        })
        .collect()
}

// ---------------------------------------------------------------- 读写

/// 写 JSON（父目录不存在会创建）。
pub fn save_book_json(path: &Path, groups: &[Group]) -> anyhow::Result<()> {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let json = groups_to_json(groups);
    let text = serde_json::to_string_pretty(&json)?;
    std::fs::write(path, text)?;
    Ok(())
}

/// 读通讯录：优先 JSON；没有就尝试从同名 CSV 迁移一次并落盘。
///
/// 语义与抽取前一致：文件存在但 JSON 坏掉时**返回 Err**，不静默清空用户通讯录。
pub fn load_book(path: &Path) -> anyhow::Result<Vec<Group>> {
    let legacy = default_book_path();
    load_book_with_legacy(path, Some(legacy.as_path()))
}

/// 同 [`load_book`]，但把「额外的老 CSV 路径」作为参数传进来（便于测试，不碰真实
/// `%ProgramData%`）。同目录下的 `book.csv` 仍然会先试。
pub fn load_book_with_legacy(
    path: &Path,
    legacy_csv: Option<&Path>,
) -> anyhow::Result<Vec<Group>> {
    if let Ok(text) = std::fs::read_to_string(path) {
        // 记事本另存过的 JSON 可能带 BOM
        let text = text.trim_start_matches('\u{feff}');
        if let Ok(b) = serde_json::from_str::<BookJson>(text) {
            return Ok(json_to_groups(&b));
        }
        // JSON 坏了：不要静默清空，报错让用户看到
        anyhow::bail!("通讯录 JSON 解析失败：{}", path.display());
    }

    // 迁移：先试同目录同名 .csv，再试传入的老路径
    let same_dir = path.with_extension("csv");
    let mut cands: Vec<&Path> = vec![same_dir.as_path()];
    if let Some(legacy) = legacy_csv {
        cands.push(legacy);
    }
    for cand in cands {
        if let Ok(text) = std::fs::read_to_string(cand) {
            let groups = parse_book(&text);
            let _ = save_book_json(path, &groups);
            log::info!(
                "已从 {} 导入 {} 个分组到 {}",
                cand.display(),
                groups.len(),
                path.display()
            );
            return Ok(groups);
        }
    }
    Ok(Vec::new())
}

// ---------------------------------------------------------------- CSV

/// 导出的 CSV 表头（与既有 landesk 通讯录约定一致，测试固定这一行）。
pub const CSV_HEADER: &str = "分组名,主机名,IPv4地址,端口号,备注,身份";

/// 导出为 CSV（表头固定：分组名,主机名,IPv4地址,端口号,备注,身份）。
///
/// 用 `csv` crate 写出，字段含逗号/引号/换行会自动加引号转义。
pub fn to_csv(groups: &[Group]) -> String {
    let mut wtr = csv::WriterBuilder::new()
        .terminator(csv::Terminator::Any(b'\n'))
        .from_writer(Vec::new());
    let _ = wtr.write_record(CSV_HEADER.split(','));
    for g in groups {
        for h in &g.hosts {
            let (addr, port) = match h.addr.rsplit_once(':') {
                Some((a, p)) if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) => {
                    (a.to_string(), p.to_string())
                }
                _ => (h.addr.clone(), DEFAULT_PORT.to_string()),
            };
            let _ = wtr.write_record([
                g.name.as_str(),
                h.name.as_str(),
                addr.as_str(),
                port.as_str(),
                h.note.as_str(),
                h.identity.clone().unwrap_or_default().as_str(),
            ]);
        }
    }
    let _ = wtr.flush();
    String::from_utf8(wtr.into_inner().unwrap_or_default()).unwrap_or_default()
}

/// 取列索引：按表头名找，找不到用默认位置兜底。
fn col_index(header: &[String], names: &[&str], fallback: usize) -> usize {
    for (i, h) in header.iter().enumerate() {
        if names.iter().any(|n| h.trim().eq_ignore_ascii_case(n)) {
            return i;
        }
    }
    fallback
}

/// CSV 文本 → 分组/主机。
///
/// 用 `csv` crate 解析：支持引号转义、CRLF、BOM，表头按列名匹配（顺序可变），
/// 空行与 `#` 注释行先被滤掉。
pub fn parse_book(text: &str) -> Vec<Group> {
    let mut groups: Vec<Group> = Vec::new();
    // 先滤掉注释行与空行（csv crate 不认识 `#` 注释）
    let cleaned: String = text
        .lines()
        .filter(|l| {
            let t = l.trim();
            !t.is_empty() && !t.starts_with('#')
        })
        .collect::<Vec<_>>()
        .join("\n");

    let mut rdr = csv::ReaderBuilder::new()
        .has_headers(true)
        .flexible(true)
        .from_reader(cleaned.trim_start_matches('\u{feff}').as_bytes());

    let header: Vec<String> = match rdr.headers() {
        Ok(h) => h.iter().map(|s| s.trim().to_string()).collect(),
        Err(_) => return groups,
    };
    let i_group = col_index(&header, &["分组名", "组", "group"], 0);
    let i_name = col_index(&header, &["主机名", "显示名", "名称", "name"], 1);
    let i_addr = col_index(&header, &["ipv4地址", "地址", "ip", "host", "addr"], 2);
    let i_port = col_index(&header, &["端口号", "端口", "port"], 3);
    let i_note = col_index(&header, &["备注", "note"], 4);
    let i_id = col_index(&header, &["身份", "identity"], 5);

    for rec in rdr.records().flatten() {
        let get = |i: usize| rec.get(i).map(|s| s.trim().to_string()).unwrap_or_default();

        let addr = get(i_addr);
        if addr.is_empty() {
            continue;
        }
        let port = get(i_port);
        let port = if port.is_empty() {
            DEFAULT_PORT.to_string()
        } else {
            port
        };
        let identity = {
            let v = get(i_id);
            if v.is_empty() {
                None
            } else {
                Some(v)
            }
        };
        let note = get(i_note);
        let group_name = {
            let g = get(i_group);
            if g.is_empty() {
                "未分组".to_string()
            } else {
                g
            }
        };
        let name = {
            let n = get(i_name);
            if n.is_empty() {
                addr.clone()
            } else {
                n
            }
        };

        if let Some(g) = groups.iter_mut().find(|g| g.name == group_name) {
            g.hosts.push(Host {
                name,
                addr: format!("{addr}:{port}"),
                identity,
                note,
            });
        } else {
            groups.push(Group {
                name: group_name,
                hosts: vec![Host {
                    name,
                    addr: format!("{addr}:{port}"),
                    identity,
                    note,
                }],
                open: true,
            });
        }
    }
    groups
}

// ---------------------------------------------------------------- 组合操作

/// 从 CSV 文本导入并落盘（供 `--book-import` 用）；返回 `(分组数, 主机数)`。
pub fn import_csv_into(json_path: &Path, csv_text: &str) -> anyhow::Result<(usize, usize)> {
    let groups = parse_book(csv_text);
    let hosts: usize = groups.iter().map(|g| g.hosts.len()).sum();
    save_book_json(json_path, &groups)?;
    Ok((groups.len(), hosts))
}

/// 把 JSON 通讯录导出成 CSV 文本。
pub fn export_csv_from(json_path: &Path) -> anyhow::Result<String> {
    let groups = load_book(json_path)?;
    Ok(to_csv(&groups))
}

/// 往 JSON 通讯录追加一台主机（UI「新增主机」与 `--book-add` 共用）；返回现有台数。
pub fn add_host_to_json(json_path: &Path, name: &str, addr: &str) -> anyhow::Result<usize> {
    let mut groups = load_book(json_path)?;
    let host = Host {
        name: name.to_string(),
        addr: addr.to_string(),
        identity: None,
                note: String::new(),
    };
    match groups.last_mut() {
        Some(g) => g.hosts.push(host),
        None => groups.push(Group {
            name: "新分组".into(),
            open: true,
            hosts: vec![host],
        }),
    }
    save_book_json(json_path, &groups)?;
    Ok(groups.iter().map(|g| g.hosts.len()).sum())
}

// ---------------------------------------------------------------- 单测
//
// 跑法 A（模块注册进 `lib.rs` 之后）：
//     cargo test -p ldesk-ui --features ui --lib book_json
// 跑法 B（还没注册时，本文件独立验证；用一个临时 harness crate 以 `#[path]` 引入）：
//     $h = "$env:TEMP\ldesk-book-json-harness"
//     # Cargo.toml: serde(derive) / serde_json / anyhow / log + 一个 ldesk-proto 桩
//     # src/lib.rs: #[path = "D:/dev_ai/LDesk/crates/ldesk-ui/src/book_json.rs"] pub mod book_json;
//     cargo test --offline        # 在 $h 下执行
// 本文件自身不依赖 gpui，因此 harness 里不需要 `--features ui`。

#[cfg(test)]
mod tests {
    use super::*;

    /// 建一个本次测试专用的临时目录（不引入 tempfile 依赖）。
    fn temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let mut p = std::env::temp_dir();
        p.push(format!(
            "ldesk-book-json-test-{tag}-{}-{nanos}",
            std::process::id()
        ));
        std::fs::create_dir_all(&p).expect("创建临时目录");
        p
    }

    fn cleanup(dir: &Path) {
        let _ = std::fs::remove_dir_all(dir);
    }

    fn sample_groups() -> Vec<Group> {
        vec![
            Group {
                name: "自测".into(),
                open: true,
                hosts: vec![Host {
                    name: "本机服务".into(),
                    addr: format!("127.0.0.1:{}", DEFAULT_PORT),
                    identity: None,
                note: String::new(),
                }],
            },
            Group {
                name: "Win10".into(),
                open: false,
                hosts: vec![
                    Host {
                        name: "D1".into(),
                        addr: "192.168.99.191:21118".into(),
                        identity: None,
                        note: String::new(),
                    },
                    Host {
                        name: "D2".into(),
                        addr: "192.168.99.230:21118".into(),
                        note: String::new(),
                        identity: Some("C:\\keys\\d2-client.bin".into()),
                    },
                ],
            },
        ]
    }

    /// 1) 空目录（JSON 与 CSV 都不存在）→ load 返回空，且不创建文件。
    #[test]
    fn load_empty_dir_returns_empty() {
        let dir = temp_dir("empty");
        let path = dir.join("book.json");
        let groups = load_book_with_legacy(&path, None).expect("空目录应返回 Ok");
        assert!(groups.is_empty(), "空目录应得到 0 个分组");
        assert!(!path.exists(), "load 失败路径不应写出 book.json");
        cleanup(&dir);
    }

    /// 2) save 后再 load，分组/主机/身份全部往返一致。
    #[test]
    fn save_then_load_roundtrip() {
        let dir = temp_dir("roundtrip");
        // 父目录故意多一层，验证 create_dir_all
        let path = dir.join("nested").join("book.json");
        let groups = sample_groups();
        save_book_json(&path, &groups).expect("写盘");
        assert!(path.exists(), "save 之后 book.json 应存在");

        let back = load_book_with_legacy(&path, None).expect("读回");
        assert_eq!(back.len(), 2, "分组数应往返一致");
        assert_eq!(back, groups, "分组/主机/身份应完全往返一致");
        // 折叠状态也要留住
        assert!(!back[1].open);
        cleanup(&dir);
    }

    /// 2b) 备注是用户手填的数据：落盘再读回必须一字不差。
    ///
    /// 旧实现把 `note` 恒写成空串，而 sample_groups 的备注全是空的，所以上面那条
    /// 往返用例一直是绿的。这条专门把备注填上。
    #[test]
    fn notes_survive_save_and_load() {
        let dir = temp_dir("notes");
        let path = dir.join("book.json");
        let mut groups = sample_groups();
        groups[1].hosts[0].note = "3 号线-贴标机".into();
        groups[1].hosts[1].note = "英文 note / with, comma".into();
        save_book_json(&path, &groups).expect("写盘");

        let back = load_book_with_legacy(&path, None).expect("读回");
        assert_eq!(back, groups, "备注也要往返一致");
        assert_eq!(back[1].hosts[0].note, "3 号线-贴标机");
        cleanup(&dir);
    }

    /// 3) CSV 文本 → 分组/主机数正确；空端口补默认端口，空身份为 None。
    #[test]
    fn csv_text_parses_group_and_host_counts() {
        let csv = "组,显示名,地址,端口,身份\n\
                   自测,本机服务,127.0.0.1,31361,\n\
                   Win10,D1,192.168.99.191,21118,\n\
                   Win10,D2,192.168.99.230,,C:\\keys\\d2-client.bin\n";
        let groups = parse_book(csv);
        assert_eq!(groups.len(), 2, "应聚成 2 个分组");
        assert_eq!(groups[0].name, "自测");
        assert_eq!(groups[1].name, "Win10");
        assert_eq!(groups[1].hosts.len(), 2, "Win10 应有 2 台");
        let total: usize = groups.iter().map(|g| g.hosts.len()).sum();
        assert_eq!(total, 3);
        // 端口留空 → 默认端口
        assert_eq!(
            groups[1].hosts[1].addr,
            format!("192.168.99.230:{}", DEFAULT_PORT)
        );
        // 身份留空 → None，填了 → Some
        assert_eq!(groups[0].hosts[0].identity, None);
        assert_eq!(
            groups[1].hosts[1].identity.as_deref(),
            Some("C:\\keys\\d2-client.bin")
        );
    }

    /// 4) 导出的 CSV 表头固定为 `组,显示名,地址,端口,身份`。
    #[test]
    fn exported_csv_header_is_fixed() {
        let csv = to_csv(&sample_groups());
        let mut lines = csv.lines();
        let header = lines.next().expect("应有表头");
        assert_eq!(header, CSV_HEADER, "表头应为 分组名,主机名,IPv4地址,端口号,备注,身份");
        assert_eq!(header.split(',').count(), 6, "应有 6 列");
        // 表头只出现一次，且每条主机一行
        assert_eq!(csv.lines().filter(|l| *l == CSV_HEADER).count(), 1);
        assert_eq!(csv.lines().count(), 1 + 3);
        // 无端口的主机导出时补默认端口
        let g = vec![Group {
            name: "裸地址".into(),
            open: true,
            hosts: vec![Host {
                name: "X".into(),
                addr: "10.0.0.7".into(),
                identity: None,
                note: String::new(),
            }],
        }];
        let one = to_csv(&g);
        assert_eq!(
            one.lines().nth(1).unwrap(),
            format!("裸地址,X,10.0.0.7,{},,", DEFAULT_PORT)
        );
    }

    /// 5) JSON 损坏 → load 返回 Err（而不是静默清空成 0 个分组）。
    #[test]
    fn broken_json_returns_err() {
        let dir = temp_dir("broken");
        let path = dir.join("book.json");
        std::fs::write(&path, "{ 这不是 JSON ]").expect("写坏文件");
        let r = load_book_with_legacy(&path, None);
        let err = r.expect_err("损坏的 JSON 必须返回 Err");
        let msg = format!("{err}");
        assert!(
            msg.contains("解析失败"),
            "错误信息应指向 JSON 解析失败，实际: {msg}"
        );
        cleanup(&dir);
    }

    /// 附加：同目录存在 book.csv 时迁移读入，并把它落成 book.json。
    #[test]
    fn legacy_csv_is_migrated_to_json() {
        let dir = temp_dir("migrate");
        let json = dir.join("book.json");
        std::fs::write(
            dir.join("book.csv"),
            "组,显示名,地址,端口,身份\nWin10,D1,192.168.99.191,21118,\n",
        )
        .expect("写 csv");
        let groups = load_book_with_legacy(&json, None).expect("迁移读入");
        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].hosts.len(), 1);
        assert!(json.exists(), "迁移后应落盘 book.json");
        cleanup(&dir);
    }
}

#[cfg(test)]
mod autoconnect_tests {
    use super::parse_autoconnect;

    #[test]
    fn takes_the_first_real_line() {
        let text = "# install-client.bat 写的：这台机器只连一个控制端\n\n192.168.78.67:21118\n9.9.9.9:1\n";
        assert_eq!(parse_autoconnect(text).as_deref(), Some("192.168.78.67:21118"));
    }

    #[test]
    fn only_comments_means_none() {
        assert_eq!(parse_autoconnect("# 只有注释\n\n   \n"), None);
        assert_eq!(parse_autoconnect(""), None);
    }
}
