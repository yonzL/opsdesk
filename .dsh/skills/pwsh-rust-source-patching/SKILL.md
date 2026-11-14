---
name: pwsh-rust-source-patching
description: 用 PowerShell 就地修改 Rust 源码（prost 枚举加变体、struct 加字段、删重复定义、补构造点）并保持可编译：Select-String 锚点定位、同名类型预检、幂等替换守卫、单次编辑单次 cargo build、unclosed delimiter 用花括号深度扫描定位。当用户说「用 PowerShell 改 Rust 源码」「按行号改源码、编译报重复声明 / missing field / 根本没生效」「unclosed delimiter 怎么定位」「给 proto 枚举加变体」「给 struct 加字段后 E0063」时使用。
whenToUse: 用户要在 Windows 上不打开编辑器、直接用 PowerShell（Get-Content / [IO.File]::ReadAllText / List.RemoveRange / InsertRange）改 Rust 源码并跑 cargo build 验证；或刚从这种改法里拿到 E0428 / E0119 / E0063 / E0433 / E0425 / unclosed delimiter，需要按错误码分支收敛。不适用于正常编辑器内的重构，也不替代 code-review 或 diagnosing-bugs。
---

# PowerShell 直改 Rust 源码的安全套路

核心纪律：**一次编辑 → 一次 cargo build → 一次 Select-String 复核**。任何「连改三处再编译」都会把三个错误混成一个看不懂的报错。

## 不变量（违反任一条就会复现历史故障）

1. 插入任何类型/变体前，先 Select-String 确认同名不存在（proto 里常已有 `FileChunk` / `FileAck` / `FileDone`）。
2. 改行号之前先读出该区间并带行号打印；**绝不凭记忆写 `$L[n] = ...`**。
3. `Get-Content` 得到的数组是 0 基，`Select-String` 的 `LineNumber` 是 1 基；换算式：`0基索引 = LineNumber - 1`。
4. 字符串 `.Replace()` 未命中时静默返回原串 —— 必须配 `if($s -notmatch 'pattern')` 守卫，并在写盘后复核。
5. 新增 struct 字段 = 改定义 + 改**所有**构造点（含 `impl Default`）；只改定义必得 E0063。
6. 删除整段定义用「锚点 → 删到文件尾」或「锚点到下一个锚点」，不用固定行数 `RemoveRange(start, N)`。
7. 写文件统一 `[IO.File]::WriteAllLines($p,$L,(New-Object Text.UTF8Encoding($false)))` / `WriteAllText`，全程 UTF-8 无 BOM，别混用 `Set-Content`。
8. crate 内部引用本 crate 的模块写 `file_rx::`，不写 `ldesk_transport::file_rx::`（后者只在 crate 外成立）。

## Steps

### 1. 定位锚点，并做同名预检

```powershell
cd D:\dev_ai\LDesk
Select-String -Path crates\ldesk-proto\src\lib.rs -Pattern 'pub struct File|FileChunk\(FileChunk\)|FileAck\(FileAck\)' |
  ForEach-Object { "$($_.LineNumber): $($_.Line.Trim())" }
```

同一个名字出现两次就是 E0428/E0119 的源头。先看结果再决定「复用」还是「新增」。

### 2. 读区间，带行号确认上下文

```powershell
$p='crates\ldesk-transport\src\lib.rs'; $a=289; $b=318
(Get-Content $p)[$a..$b] | ForEach-Object -Begin { $i=$a+1 } -Process { "$i`: $_"; $i++ }
```

插入点必须在读到的上下文里**肉眼确认**（前一行是 `}`、后一行是空行之类），再算行号。

### 3. 选编辑方式

- **小幅局部改（单行、字段、初始化补一行）**：字符串替换 + 幂等守卫最稳。

```powershell
$p='apps\ldesk-client\src\main.rs'
$s=[IO.File]::ReadAllText($p,[Text.Encoding]::UTF8)
if($s -notmatch 'input_channel: None'){
  $s = $s.Replace('        info_channel: None,', "        info_channel: None,`n        input_channel: None,")
  [IO.File]::WriteAllText($p, $s, (New-Object Text.UTF8Encoding($false)))
}
```

- **插入多行块 / 按结构插枚举变体**：转成 `List[string]`，用 `-match` 找锚点，`InsertRange($i+1, ...)`。

```powershell
$p='crates\ldesk-proto\src\lib.rs'
$L=[System.Collections.Generic.List[string]]::new(); Get-Content $p | ForEach-Object { $L.Add($_) }
$i=-1; for($k=0;$k -lt $L.Count;$k++){ if($L[$k] -match '^    FileAck\(FileAck\),'){ $i=$k; break } }
if($i -lt 0){ throw 'anchor not found: FileAck(FileAck),' }
$L.InsertRange($i+1, [string[]]@(
  '    /// 传输完成',
  '    #[prost(message, tag = "18")]',
  '    FileDone(FileDone),'
))
[IO.File]::WriteAllLines($p, $L, (New-Object Text.UTF8Encoding($false)))
```

插入前先 `Select-String 'FileDone'`：已存在就跳过整段，不要靠 build 报错来发现重复。

### 4. 新增 struct 字段：定义与构造点一起改

```powershell
# a) 改定义
$p='crates\ldesk-transport\src\lib.rs'
$L=[System.Collections.Generic.List[string]]::new(); Get-Content $p | ForEach-Object { $L.Add($_) }
$i=-1; for($k=0;$k -lt $L.Count;$k++){ if($L[$k] -match '^pub struct SessionInfo \{'){ $i=$k; break } }
$L.InsertRange($i+6, [string[]]@('    /// 估算带宽（Mbps）', '    pub mbps: f32,'))
[IO.File]::WriteAllLines($p, $L, (New-Object Text.UTF8Encoding($false)))

# b) 列全部构造点，逐个补
Select-String -Path $p -Pattern 'SessionInfo \{|ServerOptions \{|opts\.inbox|inbox:' |
  ForEach-Object { "$($_.LineNumber): $($_.Line.Trim())" }
```

`Select-String 'Xxx {\b'` 命中的每一处（含 `impl Default for Xxx` 里的 `Self { ... }`）都要补字段；`Self {` 这种不写类型名的构造点也要靠读区间找出来，或者直接看 E0063 报的行。

### 5. 立刻单 crate 构建，并过滤输出

```powershell
Get-Process ldesk-service,ldesk-client -ErrorAction SilentlyContinue |
  Where-Object { $_.Path -like '*target*' } | Stop-Process -Force -ErrorAction SilentlyContinue
cargo build -p ldesk-transport 2>&1 |
  Select-String -Pattern 'error\[E|unclosed|Finished' | Select-Object -First 5 | ForEach-Object { $_.Line }
```

先停掉 target 下正在运行的 exe，否则 cargo 写不了目标文件。用 `-p 单个 crate` 缩小噪音；出错就**回退这一次编辑**再重做，不要叠第二处改动。

### 6. 按错误码分支处理

| 错误 | 含义 | 动作 |
| --- | --- | --- |
| E0428 / E0119 | 同名类型定义了两次 | 删掉本次插入的那一份（见步骤 7），不是删原有的 |
| E0063 | 构造点缺新字段 | 把 `Select-String 'Xxx {'` 的每个命中都补齐 |
| E0433 / E0423 | 模块路径写成 `crate_name::mod::` | 改成 crate 内相对路径 `mod::` |
| E0425 / E0382 | 插入的块引用了别的函数作用域里的变量 | 整块回退，改到正确的函数/侧重做 |
| unclosed delimiter | 括号被误删（报在**文件尾**，行号无信息） | 走步骤 8 的深度扫描 |

### 7. 删除整段定义：按锚点删到文件尾

固定行数 `RemoveRange(684, 28)` 会算错、删不干净（复核仍见两份 `FileChunk`）。改成：

```powershell
$p='crates\ldesk-proto\src\lib.rs'
$L=[System.Collections.Generic.List[string]]::new(); Get-Content $p | ForEach-Object { $L.Add($_) }
$start=-1; for($k=0;$k -lt $L.Count;$k++){ if($L[$k] -match '^#\[derive\(Clone, PartialEq, Message\)\]$' -and $L[$k+1] -match '^pub struct FileChunk \{'){ $start=$k; break } }
# 只删「第二份」：先确认第一份位置更靠前，再从这里删到 EOF
$L.RemoveRange($start, $L.Count - $start)
[IO.File]::WriteAllLines($p, $L, (New-Object Text.UTF8Encoding($false)))
Select-String -Path $p -Pattern '^pub struct FileChunk' | ForEach-Object { "$($_.LineNumber): $($_.Line.Trim())" }
```

删完必须 Select-String 复核：目标名字应只剩 1 处。

### 8. unclosed delimiter：花括号深度扫描 + last balanced line

cargo / rustfmt 只会把这类错误报在文件最后一行，行号毫无信息量。别继续猜。

```powershell
$p='crates\ldesk-transport\src\lib.rs'
$lines = Get-Content $p
$depth=0; $lastZero=0
for($i=0;$i -lt $lines.Count;$i++){
  $depth += ([regex]::Matches($lines[$i], '\{')).Count
  $depth -= ([regex]::Matches($lines[$i], '\}')).Count
  if($depth -eq 0){ $lastZero = $i+1 }
}
"final depth=$depth  last balanced line=$lastZero"
```

从 `last balanced line` 的下一行开始往下读 20 行，被破坏的块（通常是某次 `$L[n]=` 覆盖掉的 `input: None,` 和 `impl Default` 的 `}`）就在里面。定位后用 `RemoveAt`/`Insert` 补回完整的三行结尾：

```powershell
$L[356] = '        }'
$L[357] = '    }'
$L.Insert(358, '}')
[IO.File]::WriteAllLines($p, $L, (New-Object Text.UTF8Encoding($false)))
cargo build -p ldesk-transport 2>&1 | Select-String -Pattern 'error|Finished' | Select-Object -First 3 | ForEach-Object { $_.Line }
```

若文件里有含 `{}` 的格式串（`log::info!("video source: {}")`），行级粗扫会被 `{` 带偏；此时改用字符级扫描，跳过字符串/字符字面量与 `//`、`/* */` 注释再计深度。

### 9. 改完复核三件事

```powershell
# a) 结构唯一性 / 插入落位
Select-String -Path crates\ldesk-proto\src\lib.rs -Pattern 'FileDone' | ForEach-Object { "$($_.LineNumber): $($_.Line.Trim())" }
# b) 编译
cargo build -p ldesk-transport 2>&1 | Select-String -Pattern 'error\[E|Finished' | Select-Object -First 3 | ForEach-Object { $_.Line }
```

```powershell
# c) release 构建后确认新代码真的进二进制
$env:RUSTFLAGS='-C target-feature=+crt-static'
cargo build --release -p ldesk-service -p ldesk-client 2>&1 | Select-String -Pattern 'error\[E|Finished' | Select-Object -First 3 | ForEach-Object { $_.Line }
(Get-Item .\target\release\ldesk-service.exe).LastWriteTime
$txt=[Text.Encoding]::UTF8.GetString([IO.File]::ReadAllBytes('.\target\release\ldesk-service.exe'))
"has new log: $($txt.Contains('stats written ok'))"
```

`has new log: False` 就意味着构建没生效或跑的是旧 exe —— 回去重建、重启进程，别去调业务逻辑。

## Pitfalls

- **按行号插 proto 变体前没查同名**：`FileChunk` / `FileAck` 早就在 `ldesk-proto` 里，插完得到 E0428 + E0119 连锁错误，把真正的颜色 bug 完全挡住。插入前 Select-String。
- **固定行数 RemoveRange 删重复块**：`RemoveRange(684,28)` 少算几行，复核仍见两份定义；改成 `RemoveRange($start, $L.Count - $start)` 直接删到文件尾才干净。
- **`$L[n] = '...'` 盲写绝对行号**：一次覆盖同时删掉了 `input: None,` 又没补 `impl Default` 的尾部 `}`，产生只在文件尾报错的 unclosed delimiter；修复花了十几轮。改行号前先读区间。
- **crate 内写成 `ldesk_transport::file_rx::`**：E0433 / E0423 双报。crate 内只写 `file_rx::`。
- **新增字段只改定义**：E0063 missing field 会逐个构造点冒出来（`ServerOptions` 的 `impl Default`、`SessionInfo` 的 `tx.send(SessionInfo { ... })`）；一次性把 `Select-String 'Xxx {'` 的结果全补。
- **把独立任务块插进错误的函数作用域**：块里引用的 `ctl_rx` / `lost` / 被 move 的 `recv_c` 在该作用域不存在（E0425 / E0382）。整块回退，改到对侧重做。
- **字符串 Replace 静默失效**：`.Replace()` 没命中就原样返回，看起来「改了」其实没改。用 `if($s -notmatch ...)` 守卫，写盘后 Select-String 复核。
- **运行中的 exe 让 cargo 删文件失败**：构建前 `Get-Process ... | Where-Object Path -like '*target*' | Stop-Process -Force`。
- **`$L[618]` 改完偏移错位**：一次插入/删除后其后所有行号全部失效，同一轮里不要再按旧行号改第二处；每次编辑后重新 Select-String 锚点。

## Verification

1. `Select-String` 目标名字计数为 1（新增类型/变体/字段各 1 处定义）。
2. `cargo build -p <crate>` 输出 `Finished`，且没有 `error[E` / `unclosed`。
3. 花括号深度扫描 `final depth=0`（0 深度，无残留失衡）。
4. 涉及行为改动时：release 构建 + 二进制字符串检索（`$txt.Contains('新日志文本')`）为 True，或运行日志里出现新行。
5. 改动前的副本仍在（可选 `Copy-Item $p "$p.bak"`），便于一键回退。
