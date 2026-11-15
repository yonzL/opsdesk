# LDesk 密钥与权限模型

> 依据：① 你提出的"被控端两组密钥（控制/监视）、控制端每台可指定密钥"；
> ② 2026-11-14 对 Veyon 4.x 源码的只读调研（`main` 分支 + `v4.11.4` tag）。
> ⚠️ **本文的 caps / grant 矩阵部分已被 2026-11-15 的最终模型取代，见 `docs/31-handoff.md`。**`n> 最终模型：客户端只保管密钥（名称/私钥路径/备注/默认项），**没有角色、没有 caps、没有 grant 矩阵**；`n> 被控端安装时把两把公钥分别绑定成控制/监视角色，权限完全由服务端按公钥裁决。`n> 下文保留为调研记录（Veyon/TightVNC 对照），不要再照着 caps 模型实现。`n`n> 结论先行（**历史版本**）：密钥只做身份，权限单独一张表，控制/监视用能力位（caps）表达。

## 1. Veyon 到底怎么做的（带证据）

| 问题 | 事实 | 证据 |
|---|---|---|
| 密钥单位 | **一个"命名密钥对"**，落在 `<公钥目录>/<name>/key`（PEM, RSA-4096, SHA-512 签名） | `core/src/Filesystem.cpp:150-165`、`plugins/authkeys/AuthKeysManager.cpp:314,339`、`core/src/CryptoCore.h:37-46` |
| 多密钥 | 被控端可**同时信任多个 name**：客户端报 name → 服务端按名字取公钥验签 | `server/src/ServerAuthenticationManager.cpp:124-158` |
| 控制端选钥 | 优先 `VEYON_AUTH_KEY_NAME`，否则**扫目录挑第一把可读私钥**（隐式） | `core/src/VeyonCore.cpp:708-732` |
| 控制 vs 监视 | **密钥层没有权限位**。分离靠两个独立 Feature（`RemoteView` / `RemoteControl`）+ 被控端整机黑名单 `disabledFeatures` | `plugins/remoteaccess/RemoteAccessFeaturePlugin.cpp:42-56, 201-207, 319, 327, 356-358`、`core/src/VeyonConfigurationProperties.h:90` |
| 授权粒度 | `AccessControlProvider::checkAccess` **只在建连时算一次**，返回 Allow/Deny/ToBeConfirmed，**没有 per-feature 权限** | `core/src/AccessControlProvider.h:39-44`、`server/src/ServerAccessControlManager.cpp:118-144`、`core/src/AccessControlRule.h:37-73` |
| 首次信任 | **没有自动接受**：公钥不在白名单目录 → 直接 `AuthState::Failed`（fail-closed） | `server/src/ServerAuthenticationManager.cpp:146-158` |
| 与位置关系 | Location 只做**规则条件**，密钥完全不知道 location 存在 | `core/src/AccessControlProvider.cpp:83-121` |
| 撤销 | 删密钥只挡**新连接**；源码中无运行期重校验，已连会话不会被踢 | `ServerAuthenticationManager.cpp:87-95,107-166`；文档仅提"泄露需全网换钥" |

**一句话**：Veyon = 「密钥证明你是谁 + 建连时一次性裁决能不能连 + 功能开关决定能不能控」。
它做不到"这把钥匙只能监视、那把能控制"。

## 2. LDesk 的目标模型（比 Veyon 多一层）

### 2.1 三个概念分开

```
身份（auth_key）       ← 一把密钥一对（公/私），纯身份、零权限
能力（caps 位图）      ← VIEW / CONTROL / FILE_PUSH / FILE_PULL / CMD / POWER
授权（grant）          ← (被控端, 密钥) → caps，每台可不同
```

你要的"控制密钥 / 监视密钥"落地为：
**两把独立的密钥对**（不是一对里的两种用法）+ 被控端为它们的公钥分别授不同的 caps。

- 控制端持 `console-control` 私钥 → 在被控端上 grant = `VIEW|CONTROL|FILE_PUSH|FILE_PULL`
- 值班台持 `duty-monitor` 私钥 → grant = `VIEW`（只有 VIEW，服务端**拒收**任何输入帧）
- 两者可以同时信任在同一台机器上；也可以按组批量授，个别机器覆盖

### 2.2 数据模型（字段级）

```sql
auth_key(
  key_id      TEXT PRIMARY KEY,      -- UUID，协议里传这个，不传可读名
  name        TEXT UNIQUE NOT NULL,  -- 'console-control'，^[A-Za-z0-9_-]{1,64}$
  algo        TEXT NOT NULL DEFAULT 'rsa4096-sha512',
  pubkey_pem  BLOB NOT NULL,
  fingerprint TEXT UNIQUE NOT NULL,  -- SHA256(SPKI) hex，用于核对与去重
  private_ref TEXT,                  -- 仅控制端：DPAPI 加密句柄/加密文件，不存明文
  created_at  INTEGER NOT NULL,
  not_after   INTEGER,
  revoked_at  INTEGER,
  revoked_reason TEXT
);

target(                               -- 被控端（200 台静态 IP）
  target_id   TEXT PRIMARY KEY,
  name        TEXT UNIQUE NOT NULL,
  ip          TEXT UNIQUE NOT NULL,
  port        INTEGER NOT NULL DEFAULT 21118,
  group_id    TEXT,
  agent_fingerprint TEXT,             -- 被控端自身公钥指纹 → 双向认证，防 IP 冒名
  enrolled_at INTEGER NOT NULL,
  enroll_by   TEXT NOT NULL CHECK(enroll_by IN ('image','pairing_code','manual'))
);

grant(                                -- 这张表是 Veyon 缺的那层
  target_id TEXT NOT NULL REFERENCES target(target_id),
  key_id    TEXT NOT NULL REFERENCES auth_key(key_id),
  caps      INTEGER NOT NULL,         -- 1 VIEW | 2 CONTROL | 4 FILE_PUSH | 8 FILE_PULL | 16 CMD | 32 POWER
  expires_at INTEGER,
  PRIMARY KEY (target_id, key_id)
);

session_log(                          -- 审计
  conn_id TEXT PRIMARY KEY, target_id TEXT, key_id TEXT,
  granted_caps INTEGER, started_at INTEGER, closed_at INTEGER, close_reason TEXT
);
```

### 2.3 握手与运行期校验

1. 被控端发 `challenge(32B)` + `agent_fingerprint` + `proto_ver`；
2. 控制端发 `key_id` + `sign(challenge)`（**显式指定密钥**，禁止 Veyon 那种"挑第一把可读私钥"）；
3. 被控端按 `key_id` 查本地公钥，查不到 → 立即拒绝（fail-closed）；
4. 验签通过 → 查 `grant(target_id, key_id)` 得 `caps`；`caps==0` 或已 revoke → 拒绝；
5. 控制端校验被控端 `agent_fingerprint`（**双向认证**，Veyon 没有）；
6. **每条消息都按 `required_cap` 校验**，不是只在建连时算一次：
   监视会话收到输入注入帧 → 断开 + 审计（`close_reason='caps_violation'`）。

### 2.4 首次信任（200 台）

- **主路径**：装机镜像里预置"控制端公钥"，开机即完成信任（`enroll_by='image'`）；
- **补充路径**：被控端屏幕显示 6 位一次性配对码 + 有效期，控制台输入后把公钥写进去
  （`enroll_by='pairing_code'`，**必须有人在机器旁**）；
- **不做**"局域网内自动接受"——那等于丢掉 fail-closed。

### 2.5 撤销与轮换

- 控制端置 `revoked_at` → 新连接即拒；
- 同时下发 `revoked key_id 列表` → 被控端**主动关闭**匹配的活跃会话（`close_reason='revoked'`）；
  这一步 Veyon 没有，我们补上；
- 轮换用 `not_after` + 新旧两把同时有 grant，到期前切换，避免 200 台同时断连。

## 3. 可以直接抄 Veyon 的

1. 被控端只存公钥、控制端只存私钥（无账号体系下最干净）；
2. 挑战-响应（nonce + 签名），RSA-4096/SHA-512，不自创协议；
3. 一台被控端同时信任多把公钥（删一把不影响其他）；
4. fail-closed：查不到公钥/授权 → 直接拒；
5. 整机功能黑名单作为最后一道闸（即使授权写错，被控端也能强制只剩 VIEW）。

## 4. 明确不抄的

| Veyon 做法 | 为什么不抄 |
|---|---|
| 控制端"自动挑第一把可读私钥" | 多密钥时不可控；我们必须每台显式绑定 |
| 授权只在建连时算一次 | 监视模式会变成纯 UI 自觉，服务端必须逐消息校验 |
| 权限挂在 OS 用户组上 | 我们没有账号体系，这层依赖不成立 |
| 私钥默认放全局目录可读 | 控制端私钥必须 DPAPI/口令加密 |
| 撤销不主动断会话 | 我们要主动踢 |
| 用客户端自称的 username 做授权主体 | 授权主体必须是 `key_id` |
| 位置信息存在每台机器配置里 | 200 台的 topology 必须集中在控制端 |

## 5. 待你拍板

1. **两把独立密钥对**（控制 / 监视）这个形态，确认？（对应你说的"两组密钥"）
2. `caps` 位图里除了 VIEW / CONTROL / FILE_PUSH / FILE_PULL，**要不要现在就留 CMD（执行命令）和 POWER（开关机）**？
   —— 你说过分发"预留执行命令的接口"，我倾向现在就留位。
3. 首次信任用**镜像预置公钥**为主，配对码做补充，可以吗？

---

## 修订（2026-11-15）：权限简化为两个角色

**推翻原设计**（原名：`grant(目标, 钥匙) -> caps 位图`，逐项授权、能力矩阵）。

新规则只有两条：

| 角色 | 能做 |
|---|---|
| **控制钥匙** | 查看、键鼠控制、剪贴板（读/写）、文件上传/下载、电源/会话、截图、文件分发 |
| **监视钥匙** | 只能**查看 + 截图** |

理由：200 台现场那套"目标 × 能力"矩阵**配错一次就是事故**；TightVNC 用两个密码管了二十年，
说明两个角色足够。权限挂在**钥匙的角色**上，会话在握手时定死，之后逐消息只做一次布尔判断。

### 参照 TightVNC 2.8.90（本地源码 `D:\dev_ai\_upstream\tightvnc-2.8.90-gpl`）

| 事实 | 证据 |
|---|---|
| 只发一个 16 字节 challenge，两个密码各比一次 | `rfb-sconn/RfbInitializer.cpp:179-181` |
| **先比主密码，命中即完全权限并 return** | `RfbInitializer.cpp:194-202` |
| 主密码不中再比只读密码 → `m_viewOnlyAuth = true` | `RfbInitializer.cpp:203-211` |
| 只读是**粘性**的：`m_viewOnly = value \|\| m_viewOnlyAuth` | `rfb-sconn/RfbClient.cpp:148` |
| 键鼠消息读到后**直接丢弃**（服务端强制） | `rfb-sconn/ClientInputHandler.cpp:51, 61` |
| 剪贴板**双向**都禁 | `rfb-sconn/ClipboardExchange.cpp:96, 133` |
| 文件传输在**建处理器时**就关闭 | `RfbClient.cpp:249` → `ft-server-lib/FileTransferRequestHandler.cpp:54, 189` |
| viewer 侧"View only"是客户端自己不发（与服务器判定无关） | `tvnviewer/DesktopWindow.cpp:200, 257, 288, 689, 709` |

**结论**：权限边界只有一条——**这次握手用的是哪把钥匙**。"监视模式"是控制端的界面状态，不是权限。

### 同一把钥匙占两个角色 = 致命误配

TightVNC 里两个密码填一样，**先命中的是主密码 → 得到完全控制**（`RfbInitializer.cpp:194` 先比主密码）。
等于把"只能看"的凭据升级成"能操作 200 台"。

我们的处理（已实现，`infra/perm_io.rs`）：

1. `keys.json` 里同一指纹出现**不同角色** → `duplicate_keys()` 检出；
2. 加载时**一律取更严格的「监视」**（fail-safe），并 `tracing::warn!` 记录；
3. 权限窗口把重复指纹**标红**，并提示"当前按监视处理"；
4. 界面把某把钥匙从控制改成监视时，明确提示"将失去控制/传文件/剪贴板权限，已建立的会话要重连"；
5. 同一角色重复出现**不算**误配（幂等）。

### 会话不可升级（抄 TightVNC 的粘性语义）

用监视钥匙建的会话，要控制必须**断开重连**用控制钥匙。`state/perm.rs` 的 `Session` 在握手时定死 `role`，
`check()` 只看 `session.role`——事后改钥匙角色不影响已建立的会话（有单测覆盖）。

### 仍要做的事

- 被控端安装公钥时校验"控制槽与监视槽指纹不能相同"（安装脚本/配置加载时检查）
- 控制钥匙支持轮换：换钥匙后用 S2 的分发能力批量下发新公钥
- 审计日志记录"本次会话用的是哪把钥匙"（S6）