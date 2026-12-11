# VANTHEOR OS 安全审计报告

- 审计日期：2026-12-10
- 方法：只读代码审查 + 启动日志核对；未做动态渗透
- 当前安全等级评估：**原型级（Prototype）**。有完整的「发行签名 + 登录 + 审计」骨架，但缺少内核级隔离、权限模型与外部信任根。
- 关联：[VANTHEOR_AUDIT.md](VANTHEOR_AUDIT.md)、[VANTHEOR_GAP_ANALYSIS.md](VANTHEOR_GAP_ANALYSIS.md)

## 1. 威胁模型与信任边界

| 资产 | 当前保护 | 保护强度 |
| --- | --- | --- |
| 发行清单与装机载荷 | Ed25519 + LMS 混合签名、两级证书链、吊销表 | 中（信任根自证，见 SEC-05） |
| 审计账本 | 派生的审计密钥签名、哈希链、落盘 | 中低（密钥在镜像内，可伪造） |
| 用户凭据 | 盐 + SHA-256×512、TOTP、锁定 | 中（TOTP 明文上串口，见 SEC-06） |
| 用户文件 | 可选 Ed25519 签名；`/home` 未签名 | 低（无权限、无加密、可任意改写） |
| 内核内存 | 独立 CR3、W^X、guard 页 | 低（无 SMEP/SMAP、指针校验不足） |
| 设备（MMIO/端口/IRQ） | 驱动能力声明 + 签名白名单 | 低（运行期无隔离） |

信任边界假设（当前实际成立的范围）：
1. 攻击者**不能**重新构建镜像并替换启动介质 —— 若不成立，则整个签名体系失效（无 Secure Boot/TPM）。
2. 攻击者**不能**取得串口输出 —— 若不成立，可读到 TOTP 验证码（SEC-06）。
3. 所有驱动均被信任 —— 驱动与内核同特权级（SEC-04）。

## 2. 任务书「特别检查」逐项结论

| # | 检查项 | 结论 | 证据 |
| --- | --- | --- | --- |
| 1 | 普通用户能否自行提高进程优先级 | **能**。`SYS_SET_NICE` 直接写 `table[slot].nice`，无任何凭证检查 | [proc.rs](kernel/src/proc.rs#L1144-L1156) |
| 2 | 是否存在绕过权限检查的系统调用 | **是**。系统调用层没有 uid/gid/能力参数；`reboot`/`shutdown`/`socket`/文件写入均无权限判断 | `proc.rs` 分发、[apps.rs](kernel/src/apps.rs#L496-L510) |
| 3 | 是否存在未授权访问内存/设备/文件的路径 | **是**。用户指针只做区间校验、不查页表；设备由任意 ring 3 程序经 syscall 触达；文件无 mode/owner | [linux.rs](kernel/src/linux.rs#L671-L677)、[user.rs](kernel/src/user.rs#L433-L445) |
| 4 | 开发密钥是否可能进入正式发行 | **会**。生产种子缺失时构建回退开发种子，镜像由开发密钥签名 | [build.rs](kernel/build.rs#L224-L242) |
| 5 | Production 构建在密钥缺失时必须失败关闭 | **不满足**。当前是 `cargo:warning` + 回退，构建仍成功 | 同上 |
| 6 | TOTP/敏感认证信息是否可能经串口泄漏 | **会**。挑战阶段把六位码直接写入串口 | [login.rs](kernel/src/login.rs#L216-L221) |
| 7 | LMS/HSS 状态是否安全持久化、防回滚/防重复使用 | **未持久化**。每次构建按清单派生新 LMS 密钥对并从叶 0 开始签名；同一清单重复构建得到相同叶与相同消息（不构成一次性签名泄漏），但**信任根随之每次重建**，无外部锚 | [build.rs](kernel/build.rs#L659-L687) |
| 8 | 审计密钥是否受保护 | **否**。审计密钥由发行种子派生并编入镜像，镜像持有者可伪造任意审计记录 | [build.rs](kernel/build.rs#L437-L438) |

## 3. 风险清单

严重度：**P0** 阻断发行/可远程破坏；**P1** 本地提权或持久化破坏；**P2** 加固项。

### SEC-01 内核未启用 SMEP/SMAP（P0）
- 证据：`paging.rs` 只处理 `CR4_PAE/PGE/LA57/PCIDE/PKS`，全仓库无 `SMEP`/`SMAP` 位设置（[paging.rs](kernel/src/memory/paging.rs#L39-L47)）。
- 影响：内核可执行用户页、可读写用户页；配合 SEC-02，用户地址可被当作内核缓冲区使用。
- 修复：在 `arch` 中检测 CPUID 后置位 CR4.SMEP/SMAP；`copy_from_user` 用 `stac/clac` 包裹。
- 验收：开启后 37 个场景全绿；构造「内核直接解引用用户地址」用例必须触发 #PF 并被识别。

### SEC-02 用户指针校验只做区间检查（P0）
- 证据：`linux.rs::user_range` 只比较 `USER_BASE`/`USER_WINDOW_BYTES`；`user.rs::user_range` 只到 `USER_STACK_TOP`（[linux.rs](kernel/src/linux.rs#L671-L677)、[user.rs](kernel/src/user.rs#L433-L445)）。
- 影响：传入未映射地址导致内核态 #PF（拒绝服务）；若未来开放更大窗口，可能读到未初始化内核映射。
- 修复：新增 `copy_from_user/copy_to_user`，逐页查当前 `CR3` 页表并校验 `PRESENT|USER`；失败返回 `EFAULT`。
- 验收：任意 syscall 传入未映射地址 ⇒ 返回 `-EFAULT`，串口无 `panic`。

### SEC-03 系统调用无权限/凭证模型（P0）
- 证据：进程表无 `uid/gid` 字段（[proc.rs](kernel/src/proc.rs#L50-L84) 仅有 `nice`、`name`）；`set_nice` 无检查。
- 影响：任何进程可改优先级（调度饥饿）、可 `reboot`、可占用任意端口。
- 修复：进程增加 `Credential{uid,gid,groups,capabilities}`；`set_nice` 需 `CAP_SYS_NICE`；`reboot/shutdown` 需 `CAP_SYS_BOOT`。
- 验收：`guest` 会话执行 `nice`/`reboot` 返回 `EPERM` 并有审计事件。

### SEC-04 驱动与内核同特权级（P0）
- 证据：`drivers/mod.rs` 只隔离「探测失败」，驱动运行在内核地址空间（[drivers/mod.rs](kernel/src/drivers/mod.rs#L2-L13)）。
- 影响：任一驱动越界/空指针即整机崩溃；恶意或被篡改的固件可借驱动攻击内核。
- 修复（分两步）：先加运行期看门狗与 `panic=recover`（仅重启驱动）；长期迁到用户态驱动宿主（IPC + IOMMU/DMA 授权）。
- 验收：注入空指针的测试驱动只导致该设备不可用，桌面与网络继续运行。

### SEC-05 信任根自证 + 生产密钥可回退（P0）
- 证据：`release_keys()` 在生产种子缺失时回退开发种子并只打印 warning（[build.rs](kernel/build.rs#L224-L242)）；LMS 根每次构建按清单派生（[build.rs](kernel/build.rs#L659-L665)），内嵌公钥与签名同源。
- 影响：
  1. 「Release」构建可能由开发密钥签名，且只靠一行 `keys=development` 提示；
  2. 谁都能重建镜像并生成自己的根与签名，链只证明「镜像内部自洽」；
  3. 无 Secure Boot/TPM，没有任何外部锚。
- 修复：
  1. `--features release` 或 `VANTHEOR_ENFORCE_KEYS=1` 时缺生产种子必须**构建失败**（`panic!`/`compile_error!`）；
  2. 固定信任根（根密钥长期不变，签发型密钥），LMS 状态落盘并记录已用叶；
  3. 以 UEFI Secure Boot 自定义密钥库或 TPM PCR 封印作为外部锚。
- 验收：删除生产种子后 `release` 构建失败且错误信息明确；`keys=development` 的镜像被 `release` 流程拒绝。

### SEC-06 TOTP 验证码写入串口（P1）
- 证据：`login.rs` 挑战分支打印 `code={code:06}`（[login.rs](kernel/src/login.rs#L216-L221)）。
- 影响：任何能读串口/日志的人可在 30 s 窗口内完成 MFA，MFA 形同虚设。
- 修复：仅在 `cfg!(feature="dev-mfa-console")` 下打印；发行构建改由屏幕一次性显示（仍需确认不可被截屏外泄）。
- 验收：发行构建串口日志中不存在六位验证码；测试用 feature 显式开启。

### SEC-07 文件系统无权限/属主/加密（P1）
- 证据：`vantheorfs` 文件表只有 `path/len/crc/signature`（[vantheorfs](crates/vantheorfs/src/lib.rs#L315-L352)），无 mode/uid/gid；全仓库无存储加密。
- 影响：任何进程可改写 `/home` 与 `/apps` 中未签名文件；离线攻击者可直接读盘。
- 修复：格式 v4 增加 `mode/uid/gid/mtime`；引入静态加密（每文件 AEAD，密钥由账户密钥派生）。
- 验收：`guest` 写 `admin` 文件返回 `EACCES`；未持密钥读盘得到密文。

### SEC-08 审计日志可被镜像持有者伪造（P1）
- 证据：审计签名密钥由发行种子派生并编入镜像（[build.rs](kernel/build.rs#L437-L438)）。
- 影响：审计只防第三方改写，不防「系统自己」伪造；与任务书「不能只依靠签名和日志」一致，需外部可信时间/远程锚。
- 修复：审计密钥移出镜像（TPM 封装或外部签名服务）；增加只追加的远程锚（可选）。
- 验收：无 TPM 时审计行明确标注 `anchor=local`；有 TPM 时 `anchor=tpm` 且 PCR 绑定。

### SEC-09 无 ASLR（P1）
- 证据：全仓库无 `aslr` 命中；用户基址/栈顶固定（[memory/mod.rs](kernel/src/memory/mod.rs#L29-L42)）。
- 影响：配合 SEC-02 的地址可预测性，利用难度下降。
- 修复：镜像基址与栈基址加熵（来自 `entropy`），并在启动日志打印实际基址。
- 验收：连续 10 次启动用户基址不同；`linux: compat` 场景仍通过。

### SEC-10 网络无权限隔离、无监听队列（P1）
- 证据：`socket.rs` 8 槽、无 `uid` 绑定、无特权端口概念（[socket.rs](kernel/src/socket.rs#L23-L30)）。
- 影响：任意进程可绑定任意端口/发起任意连接；收件箱满即丢（`dropped=4` 实测）。
- 修复：端口 <1024 需 `CAP_NET_BIND`；每进程 socket 配额；引入监听队列。
- 验收：非特权进程 bind 80 返回 `EACCES`；backlog=4 时第三个连接不丢。

### SEC-11 TLS 证书策略过窄、时钟漂移（P1）
- 证据：`crates/x509` 只验 Ed25519；时钟仅启动读一次 CMOS（`hw/rtc.rs`）。
- 影响：几乎无法访问真实站点；长时间运行后有效期判断漂移；无 CRL/OCSP。
- 修复：支持 P-256/RSA-2048 验签；RTC 周期刷新或单调补偿；接入 CRL/OCSP 最小实现。
- 验收：3 个公共 HTTPS 站点握手成功；过期证书被拒；系统运行 24 h 后时间误差 <2 s。

### SEC-12 熵源与 DRBG 未认证（P2）
- 证据：`crates/entropy` 明确「非 NIST SP 800-90A 认证」；启动只吸收一次样本。
- 影响：长期运行后随机性不再有新鲜熵；不满足高保证场景。
- 修复：改 ChaCha20-DRBG、增加启动后重播种（定时/事件驱动）与健康测试（重复计数）。
- 验收：连续输出 1 GiB 通过 NIST 基本统计；重播种计数 >0。

### SEC-13 无崩溃转储与看门狗（P2）
- 证据：`panic` 打印后停驻（[main.rs](kernel/src/main.rs) `#[panic_handler]`），无转储、无 NMI 看门狗。
- 影响：稳定性问题难以取证；死锁只能人工发现。
- 修复：panic/异常路径落盘最小转储（CR2/CS/寄存器/栈回溯），加 NMI 看门狗。
- 验收：人为触发 #PF 后下次启动能打印上次崩溃摘要。

### SEC-14 兼容层无进程隔离（P2，但会升级为 P0）
- 证据：`linux.rs`/`windows.rs` 直接运行在内核上下文，复用内核子系统。
- 影响：一旦运行真实第三方二进制，任何 ABI 缺陷都变成内核漏洞。
- 修复：兼容层独立进程 + 受限 syscall 白名单。
- 验收：兼容层程序崩溃只影响自身（`boot-linux-crash` 场景）。

### SEC-15 敏感信息可能出现在资源紧张的日志路径（P2）
- 证据：`VANTHEOR proc: nice`、`linux: compat` 等日志包含 pid/句柄；未发现密码/种子输出（除 SEC-06）。
- 影响：低；但日志量本身是性能与信息面风险。
- 修复：日志分级（release 关闭 debug 行），统一 `log!` 宏。
- 验收：release 镜像不含 `compat services` 之外的诊断细节（或由开关控制）。

### SEC-16 包/OTA 验签依赖注入钩子（P1）
- 证据：`crates/package`/`crates/ota` 的签名校验是外部钩子，未配置时判 `Unsigned` 并拒绝（设计正确）；但内核侧实际钩子是否总被配置需逐个调用点确认。
- 影响：若某个调用点忘了配置钩子，包会被判 `Unsigned`（安全失败）——目前是「失败关闭」，方向正确；需防未来回归。
- 修复：把「未配置校验器」变成类型系统约束（构造时必须传 verifier）。
- 验收：新增调用点若漏传 verifier 则编译失败。

## 4. 加固优先级（与任务排序一致）

| 顺序 | 风险 | 理由 |
| --- | --- | --- |
| 1 | SEC-05 | 发行安全的前提；任务书明确要求「失败关闭」 |
| 2 | SEC-01 + SEC-02 | 内核隔离的地基，越晚做改动面越大 |
| 3 | SEC-03 | 所有权限功能的前提（uid/gid + 能力） |
| 4 | SEC-06 | 一行修复，消除 MFA 失效 |
| 5 | SEC-07 | 依赖存储格式升级，与 M4 同批 |
| 6 | SEC-04 / SEC-14 | 需要新架构（用户态驱动/兼容层进程） |
| 7 | SEC-08 / SEC-09 / SEC-10 / SEC-11 | 加固与可用性 |
| 8 | SEC-12 / SEC-13 / SEC-15 / SEC-16 | 工程化收尾 |

## 5. 明确不成立的声明（避免文档误导）

- 「具备完整安全边界的多用户操作系统」——不成立（无内核级权限模型）。
- 「支持 Secure Boot / TPM 可信启动」——不成立（未实现、未验证）。
- 「生产级发行签名」——不成立（密钥可回退、根自证、LMS 状态未持久化）。
- 「TLS 可访问现代 HTTPS 站点」——不成立（只认 Ed25519 链）。
