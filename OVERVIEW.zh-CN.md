# Vantheor OS

Vantheor OS 是一个面向 x86_64 UEFI PC 的独立桌面操作系统项目。自主 UEFI 加载器从磁盘加载独立的 Rust `no_std` ELF 内核，并在退出 Boot Services 后传递内存映射。内核通过 COM1 输出自检结果，接管引导核心的 GDT、TSS、IDT 和异常处理，并切换到自己的四级页表。

## 独有特性：自证启动账本

多数系统只是把启动审计写进日志，读者只能选择相信。Vantheor 让这份日志自证：

- 内核在启动自检结束后、进入常驻会话之前按时间顺序打印全部保留的审计事件，规范记录为 `seq|kind|subject|object|status|tick`。
- 每条记录被折叠进一条滚动 SHA-256 哈希链：链从 32 字节全零开始，逐条 `sha256(prev || record)`。
- 末尾输出 `VANTHEOR attest: records=<n> head=<64 位十六进制>`。
- `tools/vantheor.py` 内置离线验证器：重新读取串口输出、按同一规范重算整条链，并要求与内核打印的链头逐字节一致；不一致即判失败。

任何篡改、缺行或乱序都会改变链头而无法通过验证。账本记录的布局标识 `vantheor-audit/1`（`kernel/audit-schema.txt`）的 SHA-256 被写入**混合签名**（Ed25519 + LMS 后量子，见下文「后量子签名与证书链」）的发布清单，内核验签后会重算并比对，因此“账本格式”本身也受签名保护。实测中同一镜像的两次 VMware 启动得到完全相同的链头，说明账本对确定的启动序列稳定可复现。账本不只在内存里：`reboot` 与 `shutdown` 两个退出路径会在动电源之前把保留事件签名写入数据卷的 `/boot/audit.log`，并把上一份快照滚动保留为 `/boot/audit.1.log`，下次启动先验签再解析、打印 `restore`/`restore previous` 两行。由于签名私钥（开发种子）随镜像进入内核，这条链证明卷上账本与该内核写出的一致、未被第三方改过，不证明内核自身可信；生产需要把种子移出镜像。

## 功能状态

| 状态 | 功能 |
| --- | --- |
| 已实现 | GPT/FAT32 启动镜像、UEFI 加载器、启动 ABI v3、独立内核、自有 GDT/TSS/IDT/异常、四级页表与页帧池、内核堆、xAPIC 定时器与单核抢占、**AP 启动与每核定时器**（`-smp 4` 下低端 0x8000 三段式 trampoline、INIT-SIPI-SIPI、每核 GDT 拷贝与 `ltr`、GS 基址 per-CPU 块、向量 0x22 的 LAPIC 周期定时器；`boot-smp` 实测 `ap online=3 cpus=4` 与 `ap ticks=1:313,2:312,3:311 stalled=0`）、**每核运行队列与负载均衡**（`crates/runqueue` 决定「本核下一个跑谁」，21 项宿主测试覆盖同级轮转、静态优先级抢占与退休、同级时间片（片内保持/片用尽轮转/抢占后重启一片）、窃取阈值与按优先级选受害者、pinned 线程不迁移与每核计数；AP 的定时器分支与 BSP 走同一段 `dispatch`，因此 AP 真的执行内核线程，`boot-smp` 实测 `VANTHEOR sched: queues cpus=4 dispatched=0:312,1:1,2:1,3:1 migrated=2 steals=2 pinned=2`、`wake ipi sent=1 received=1`（向量 0x24 的跨核唤醒）、`idle_ticks=1034`；启动自检以优先级 1/2 两线程证明 `first=high` 后退休，`VANTHEOR sched: priority high=2 low=1 first=high high_at=1 low_at=2 ran=2`；两个同优先级线程再以 2 次派发的一片证明同级轮转按片发生：`VANTHEOR sched: quantum slice=2 threads=2 turns=3,3 keeps=4 rotations=4`）、ramfs VFS、IPC（新增 `crates/cap` 能力令牌表：槽位 + 代次令牌、`GRANT` 子集派生与按端点撤销，10 项宿主测试；内核在独立通道上用读写令牌各放行一次收发，启动自检 `VANTHEOR ipc: capability … verified=1`）、ring 3 与原生系统调用、**自检后不停机的常驻会话**（中断 + 事件派发主循环）、**IOAPIC 路由的真实输入**（IRQ1/IRQ12 → 向量 33/44，PIC 停用，中断内应答）、**xHCI + USB HID 真实输入**（控制器复位、命令/事件环、端口复位、`ENABLE SLOT`/`ADDRESS DEVICE`、描述符枚举、`SET_CONFIG`/`SET_PROTOCOL`、引导协议键盘与鼠标报告并入同一事件队列）、**多用户进程调度**（**堆上动态进程表**：`proc::Table` 按需追加槽位、安全上限 `PROC_LIMIT=256`，`fork` 十个孩子的 `run many` 实测 11 个进程同时存活；**进程调度权重**（`Process::nice` 0–9，数值大者先派发、同权重仍按游标轮转，默认 0 即原轮转；`spawn_with_nice` 入队、`SYS_SET_NICE`（17）自改并返回旧值、`fork` 继承；终端 `nice` 把同一 echo 镜像按权重 0/3 各入队一份，`boot-shell` 实测 `NICE LOW=1 HIGH=2` 后 `start pid=2 name=nice-high` 先于 `start pid=1 name=nice-low`，且 `proc: nice pid=2 old=3 new=1` 证明继承的权重；无权限检查，进程可自抬权重）；**堆上动态内核线程表**：`sched` 的槽位是堆上 `Vec`、上限 64，启动实测 6 个线程且每个都被定时器调度；从数据卷装载真实 ELF、各进程私有 CR3、ring 3 定时抢占、`yield`/`sleep`/`exit`/`fork`/`wait`/`exec` 与退出状态回收、**写时复制 `fork`**（只读共享页 + 页帧引用计数 + `#PF` 私有副本）、**内核管道**（`pipe`/`read`/`write`/`close`、阻塞与 EOF；管道表在堆上按需增长、上限 64 条 × 4 KiB，8 个描述符槽，`open_pipe` 命名管道与 `select` 掩码等待）、退出后地址空间帧按引用计数归还页帧池）、基础 Shell（10 条内置命令，含 `free`/`uptime`/`ps`/`audit` 实时统计）、软件合成器与窗口管理（渐变面板与 Dock、双层投影、聚焦窗口光晕、居中 VANTHEOR 水印）、macOS 风红黄绿交通灯（最大化/还原、最小化/关闭与 Dock 恢复）、增量重绘（damage rect 只重绘变化区域，逐像素等价整帧）、**可运行时切换的暗/亮主题**（`gfx::Palette` 把配色收敛为 26 个语义角色，暗色取值与原常量逐字节一致；`toggle_theme()` 翻转后所有绘制点经 `palette()` 换色，终端 `theme`/`主题`/`:ti` 与 Settings 窗口的 `T` 键都是入口，`boot-shell` 实测「亮 → 暗」往返且两次都触发重绘，`boot-release` 用 `theme switch light=1 dark=1 repaint=1` 证明设置窗口路径真的改了帧缓冲；配色与 WCAG 对比度函数在 `crates/theme`，5 项宿主测试守住正文/次文字/状态绿 ≥4.5:1、语法色 ≥4.5:1、行号 ≥2.0:1）与 TSC 帧耗时统计、输入事件队列与 `Tab`/`Shift+Tab` 双向键盘窗口焦点循环、标题栏指针拖动窗口（聚焦提升、边界钳制）、原生终端命令历史（`↑`/`↓` 召回、`Esc` 清空）与光标行编辑（`←`/`→`/`Home`/`End`/`Delete`，按光标插入删除）、可视输入行与块光标、六个原生应用（终端、文件、监视器、设置、安装器、**爻言编辑器**）、**第七个原生应用：浏览器与 HTML 子集引擎**（`crates/browser`，`#![no_std]`、零分配：h1/h2/p/li/ul/br/hr/a/title 与行内 `<b>/<i>/<code>` 解析、五种 XML 实体与十进制/十六进制字符引用、空白折叠、未闭合标签兜底；单列块排版、贪心按词换行与超长词内断行；逐字符强调位在布局里切成独立 run，合成器把粗体画成双点印、斜体画成下半行剪切、行内代码加底色；链接矩形与命中测试；`<img>` 资产解析与 PPM/`VRL1` 位图解码（≤96×96、失败清空、按比例只缩不放），图片矩形随排版给出、`Canvas::bitmap` 最近邻绘制。内核 `kernel/src/browser.rs` 内置 `about:home`/`about:security`/`about:memory` 三页与两张由 `kernel/build.rs` 生成的位图，终端 `browse [地址]` 打开或复用浏览器窗口并重解析，`browse up`/`browse down` 与 PageUp/PageDown/Home/End/方向键滚动；`gfx::draw_browser` 画地址栏、正文、链接下划线、列表方块、分隔线与滚动条。宿主 32 项 + `vantheor-http` 15 项单测 + 启动自检 `VANTHEOR browser: pages=4 nodes=29 lines=80 links=2 anchors=2 glyphs=1288 missing=0 bold=35 italic=34 code=10 images=2 bitmap_px=4608 colours=2 coloured=2 centred=2 rules=3 width=420 widest=420 parsed=0 layout=ok`，`boot-browser` 场景对截图做像素统计 `page_lit=11310 heading_px=1152 image_px=4608`（四个图片色块 1536/1536/768/768）证明文字与位图真的画在窗口里，并用真实 PS/2 左键点击链接（`VANTHEOR input: button pressed=1 pointer=365,468` → `click page=about:security`）与 12 项历史栈（`browse back|forward`）验证导航，窗口标题栏跟随 `<title>`（`VANTHEOR wm: title kind=browser text="Security model"`）；边界：无脚本/表格/表单、网络加载只有明文 `http://` 抓取（无缓存、重定向与 HTTPS）、无历史持久化、单列流式排版、固定容量 64 节点/2 KiB 文本/320 段、行内强调只作用于 ASCII 点阵、内置图片只支持 `P6`/`VRL1` 且无 alpha/平滑/放大）、版本化发行清单、**启动期混合（Ed25519 + LMS 后量子）清单验签、两级后量子证书链与装机载荷摘要锚定**、SHA-256 完整性校验（含账本 schema 绑定）、启动期 W^X 页表审计、自证启动账本（保留审计事件折叠为 SHA-256 哈希链并打印链头，附离线重算验证器：`python tools/vantheor.py test`；`reboot`/`shutdown` 退出路径自动把 64 条保留事件按发行 Ed25519 密钥签名写入 `/boot/audit.log`，上一份快照滚动保留为 `/boot/audit.1.log`，下次启动走签名读路径验签、再逐条校验记录形状，打印 `VANTHEOR audit: restore records=64 digest=… signature=ok status=ok` 与 `restore previous …`，缺失为 `absent`、验签或形状不符为 `corrupt`；滚动只保留一代，电源键 S5 与 `qemu-test-exit` 停驻路径不落盘）、AHCI 块 DMA 读写与写缓存 FLUSH、AHCI 失败后端口复位重试与拔出检测、**SATA 端口中断与端口重扫**（中断路由按固件证据分流：写了中断线时 `line=10/pin=1` 经 I/O APIC → 向量 47，未写（VMware EFI 的 `0xff`）时改用该功能的 MSI 能力——`hw/pci.rs` 遍历能力链、按 32/64 位布局写消息地址/数据并逐项回读、置 PCI 命令位 10 关闭 INTx；`GHC.IE` 是全局门、`PxIE` 只放行 DHRS/PCS/PRCS，端口初始化后重新武装；`boot-ahci-irq` 实测 `irq test vector=47 line=10 gsi=10 port=2 irqs=1 pxie=0x400041 is=0x4 pxis=0x1 status=ok`（VMware EFI 的同一路径是 `mode=msi address=0x00fee00000 data=0x002f irqs=1 is=0x1 pxis=0x1 status=ok`），终端 `rescan` 比较 `PxSSTS.DET` 在位位图并重识别新设备；QEMU 无法制造真实拔插事件，见 [TESTING.md](TESTING.md)）、**NVMe 控制器**（复位、admin 队列、IDENTIFY 控制器/活动命名空间列表/命名空间、`SET FEATURES` 队列数、自建 I/O 队列对、READ/WRITE/FLUSH；数据卷优先挂在 NVMe 命名空间上，`boot-nvme` 两次启动实测 `source=nvme` 与 `cat nvme` 回读）、Vantheor FS 数据盘格式化/挂载与持久化 A/B 启动槽位、**可写数据卷上的真实目录操作**（`/apps`、`/home` 镜像到磁盘：`save`/`cat`/`run`）、**卷目录层级与每文件 Ed25519 签名**（`VERSION=3` 文件表存绝对路径，`/boot`、`/apps`、`/home` 为真实层级；装机载荷签名覆盖路径 + 载荷 SHA-512 摘要，挂载与执行前双重验签）、**系统区/数据区分离与单向溢出**（`kernel/src/storage.rs` 把可写卷分成系统区槽 0–3 与数据区槽 4–31：`/apps`、`/home` 只在数据区分配，系统区满后自动借用数据区空闲槽并计 `borrowed`，数据区申请永不占用系统区——权限表自检打印 `reverse=refused`；终端 `storage`/`spill` 可观察，测试对启动镜像做 SHA-256 前后比对证明系统盘从未被写）、300 tick 长时间运行浸泡与审计环形覆盖计数、自创纯中文「爻言」语言（关键字与内建全为中文；词法/语法/字节码编译器 + 栈式字节码 VM + 5 项系统调用 ABI，支持整数、文本、可变清单、物（记录）、错误值、做法、分支、循环、位运算、可捕获运行期错误与编译期模块链接）、**爻言机器码值运行时**（`crates/yaoyan/src/runtime.rs`：整数为裸 i64、非整数为 `0x7FFE` 标记 + 48 位句柄，`RuntimeAbi` 35 个 sysv64 槽位在装载期回填，文本/清单/物/错误值/`试` 全部降级为机器码调用；10 个宿主机器码↔字节码逐条比对用例，`vantheor-yaoyan` 72 项单测；`yaoc 原生` 对需要运行时的程序明确拒绝，纯整型程序仍可独立启动）、`yaoc` 独立编译工具链（生成/运行/检查/反汇编/自举/版本，命令行全中文）与字节码容器反汇编、用爻言自身实现的编译器并验证三级自举固定点、终端内 `yaoyan`/`yaoyan edit` 编辑器与 REPL、**驱动框架与签名白名单**（`kernel/src/drivers/mod.rs`：统一设备表、精确 `(vendor, device)` 与类三元组匹配、优先级冲突裁决、MMIO/I/O/IRQ 能力校验、失败隔离与版本回滚、TSC 探测计时；驱动名单写进 Ed25519 + LMS 混合签名清单，未签名驱动即使链接进内核也不会 Active，`boot-drivers` 场景逐条给出 `conflict`/`capability`/`rollback`/`fail`/`summary` 证据）、**启动服务管理器**（`crates/service` + `kernel/src/services.rs`：定长服务表按名字记录依赖，`start_all` 每轮在「依赖全部 `Running`」的服务里取优先级最高者启动，钩子返回 `Err` 即 `Failed` 并沿依赖链把等待者标 `Blocked`，循环依赖判 `dependency cycle`；随启动声明的 6 个服务 `memory`/`ipc`/`vfs`/`sched`/`gfx`/`wm` 的钩子重新读取子系统当前状态，实测 `VANTHEOR services: registered=6 started=6 failed=0 blocked=0`，每个服务的状态另以 `kind=boot` 事件进入自证账本；9 项宿主测试覆盖依赖顺序、优先级、失败联动与循环）、**用户与账户管理**（`crates/account`：定长账户表，密码以「8 B 盐 + 32 B 摘要」保存——`SHA-256(盐‖密码)` 再迭代 512 轮，从不存明文；策略强制 8–64 字节、含字母与数字、无空格/控制字符且不等于账户名，并在占槽前执行；认证是状态机，正确密码遇到 MFA 账户只返回挑战而**不建会话**，只有六位一次性码（`totp`，接受当前步与上一步并记录已用步，重复输入判重放）才能开会话，挑战 50 tick 超时；连续 3 次错误锁定 100 tick、锁定期内正确密码也被拒、可管理员解锁；组授权只看当前会话，`switch` 先丢弃旧会话再校验凭据（失败即无人登录），改密需先证明当前密码。内核启动自检走完错密码 → 挑战 → 码 → 组授权 → 注销 → 锁定 → 解锁 → 切换 → 改密，实测 `VANTHEOR account: users=2 logins=4 denials=7 lockouts=1 policy=2 challenges=2 mfa=2 session=none`，14 项宿主测试；账户仅在内存、每次启动重建）、**软件包管理与应用商店底座**（`crates/package`：定长包目录与已装表，语义版本 `major.minor.patch` 按字段比较，同名多版本共存且查询取最高版本；安装先做依赖拓扑解析再一次性提交，缺依赖、已装版本低于 `min`、目录版本不达标与依赖环全部在规划阶段拒绝，失败不留半个安装；签名清单由外部钩子校验规范编码（名字/版本/字节数/依赖表，`0xFF` 分隔），未配置校验器或全零签名判 `Unsigned`、验签失败判 `BadSignature`；卸载拒绝仍被依赖的包，升级保留被替换的清单供回滚、回滚会让依赖者最低版本落空时拒绝。内核启动自检实测 `VANTHEOR package: install name=studio count=3 order=base,gfx,studio`、`reject name=mail reason=unsigned`、`reject name=mail reason=bad-signature`、`reject name=tool reason=dependency-version`、`reject name=cyc-a reason=cycle`、`reject name=base reason=in-use`、`upgrade name=gfx from=1.1.0 to=1.2.0`、`rollback name=gfx version=1.1.0`、`summary installed=2 installs=3 upgrades=1 removals=1 rollbacks=1 denials=6`，13 项宿主测试；无归档格式/下载器/落盘安装库与商店 UI）、**OTA 与恢复环境**（`crates/ota`：更新包 = 代次 + 最多 6 个「路径 + SHA-256 + 字节数」，签名覆盖规范编码、由外部钩子验签，未配置校验器或全零签名判 `Unsigned`、验签失败判 `BadSignature`；`Updater` 只记「已确认代次 floor / 待试代次 pending / 尝试次数 tries」，`stage` 拒绝代次不高于 floor（防回滚）与在途更新，每次启动给待试代次记一次尝试、超过 2 次即回退，`confirm` 才前移 floor；跨启动状态是 20 字节日志（floor/pending/tries + SHA-256 前 8 字节校验），损坏即视为无日志。内核启动自检复用 A/B 启动槽：`persist::stage_next` 把非活动槽排为下次目标，第二次启动重新校验盘上载荷才确认。两次启动的 `boot-ota` 实测 `apply generation=2 files=2 verified=2` → `staged generation=2 slot=B` → `journal floor=1 pending=2 tries=0 source=volume` → `boot generation=2 attempt=1 state=pending` → `confirmed generation=2 floor=2`，失败路径实测 `rollback generation=3 attempts=2 state=rolled-back` 与 `VANTHEOR recovery: reason=attempt-limit generation=3 restored=1 files=2 verified=2`，11 项宿主测试；另有 `crates/otadiff` 把一对镜像编码成 `COPY`/`INSERT` 指令流并重建、校验 SHA-256（11 项宿主测试，启动自检 `VANTHEOR ota: delta … verified=1`，3 KiB 镜像改三处 + 追加 64 字节得到 134 字节补丁）；更新的是数据区载荷文件而非引导介质镜像，无下载器/灰度与回滚窗口/独立恢复分区，差分补丁只在内存里验证、不随更新包传输）、**IPv6 控制面**（`kernel/src/hw/e1000.rs`：EUI-64 链路本地地址、Router Solicitation/Advertisement 解析与静态前缀回退、8 条 NDP 缓存与 NS/NA 双向应答（solicited-node 组播发 NS，收到针对本机地址的 NS 回 NA）、ICMPv6 echo 与 UDPv6 的伪首部校验和、内存报文的帧级自检 `checks=5/5`；`boot-net` 断言 IPv6 各行并用 `filter-dump` 抓 `build/boot-net.pcap` 证明 NS/NA 与对端 IPv6 帧真的过线；边界：QEMU slirp 在应答 NS 后仍不回送 echo/UDP 数据，日志写 `reply=absent`，没有扩展头/分片/SLAAC）、**拼音输入法框架**（`crates/ime`：≤16 字节组合缓冲、每页 8 个候选、`Pending/Commit/Consumed/Pass` 四种动作、20 项宿主测试；字典由 `tools/gen_pinyin.py` 从 408 个点阵字生成 389 条 `(音节, 码点)` 到 `kernel/src/gfx/pinyin.rs`；终端 `Ctrl+Space` 切换、候选栏绘制在输入行下方，`boot-ime` 实测键入 `lie`+`1`+回车执行 `列` 并得到真实目录列表；边界：单音节前缀查表，无词组/整句、多音字上下文与词频，翻页键未接）、**TLS 1.3 客户端**（`crates/tls`：自研 SHA-256 HMAC/HKDF、ChaCha20-Poly1305、X25519 与 RFC 8446 密钥调度，14 项宿主测试含 RFC 7748/8439/5869/4231 向量，另有互操作用例现场启动 OpenSSL 断言协商到 `TLS_CHACHA20_POLY1305_SHA256`/`TLSv1.3` 并解出明文；**对端认证**由新增的 `crates/x509` 完成：DER 证书解析（tbs、SPKI、有效期、basicConstraints/keyUsage/extKeyUsage/SAN）与逐级 Ed25519 验签，检查 CA 标志、pathLength、签发者/主体名、CMOS 时钟（`kernel/src/hw/rtc.rs`）下的有效期与 SAN 主机名，链顶必须命中内嵌锚，再用叶证书公钥校验 `CertificateVerify`（0x0807），失败即断开并回 `bad-peer-certificate`；`kernel/src/hw/e1000.rs` 用一条阻塞式 TCP 字节流连 `10.0.2.2:4443`，`boot-net` 实测 `VANTHEOR tls: handshake cipher=0x1303 … status=ok`、`response bytes=51 text="HTTP/1.0 200 OK..Content-Length: 12....VANTHEOR-TLS"`，同时 `tools/tls_server.py` 打印 `CIPHER=TLS_CHACHA20_POLY1305_SHA256 VERSION=TLSv1.3` 并把解出的请求落盘逐字节比对；日志写 `server_auth=chain peer_verified=1 chain_depth=2 cert_bytes=.. anchors=1 anchor=dev-ca clock=cmos`；边界：只认 Ed25519 证书链（RSA/ECDSA 明确拒绝），无 CRL/OCSP/吊销，只有客户端、只有 TLS 1.3、只有 x25519 + ChaCha20-Poly1305，随机数来自内核熵池（`crates/entropy` 的 SHA-256 计数器模式发生器，见「内核熵池」），时钟只有启动一次读数）、**内核熵池**（`crates/entropy`：SHA-256 计数器模式 DRBG（明确不是 NIST SP 800-90A Hash_DRBG、未认证），`absorb` 折入带标签的样本并计数，`fill` 按块输出、每次调用后 rekey；`kernel/src/entropy.rs` 在设备初始化之前吸收四类样本——CPUID 门控的 RDRAND 4 字、64 次连续 RDTSC 低字节、CMOS 时钟与栈地址，`boot-net` 实测 `VANTHEOR entropy: sources=rdrand,tsc,clock,stack rdrand=4 absorbed=4 fingerprint=47864bf9 output=32 health=ok`，同一镜像两次启动 fingerprint 不同；TLS 的 ClientHello 随机数、账户盐与 MFA 密钥、包/OTA 的每启动签名密钥、Linux 兼容层的 `getrandom`/`AT_RANDOM` 全部改走这条池；边界：启动只吸收一次、无按请求重播种与熵估计）、**自研工具链**（`crates/vasm` 手写 x86-64 汇编器与静态 ELF64 链接器（三页对齐的 `.text`/`.rodata`/`.data`、只写非空 `PT_LOAD`、32 位 PC 相对与 64 位绝对回填），`crates/vacc` 在其上实现 C 子集（`int`/`char`/`void` 与指针、函数与原型、`if`/`while`/`return`、算术/比较/短路/取值、字符串字面量，`write`/`exit` 内建成 `int 0x40`），13 + 12 项宿主测试逐字节核对机器码与帧布局；`kernel/build.rs` 构建期把 `kernel/userland/toolchain_demo.c` 编成 ELF 嵌入内核，`boot-toolchain` 实测 `image bytes=12288 measured=12288 functions=2 strings=2 entry=main` → `queued pid=1 name=c-demo` → 程序自己打印 `hello from C` 与 `loop sum=55` → `exit pid=1 status=0`；边界：无预处理/全局变量/`struct`/`for`/`switch`/函数指针/变参/浮点/优化器/调试信息/动态链接）、**架构 HAL 边界**（`crates/hal` 定义 `Target`/`Platform`（页大小、CPU 标识、tick、端口 I/O、中断状态）与确定性 `Stub`，6 项宿主测试；`kernel/src/arch/hal.rs` 接上 `apic::id`/`sched::timer_ticks`/RFLAGS.IF，启动打印 `VANTHEOR arch: hal target=x86_64 page=4096 ...` 并进入 `BOOT_PREFIX`；边界：只有 x86_64 有实现，QEMU 套件没有 aarch64/riscv64 目标，不声明多架构启动）、**QEMU 实测的设备驱动最小切片**（e1000 网卡真实 IPv4 栈：ARP、DHCP DORA、ICMP echo、带伪首部校验和的 UDP、16–23/ISA 线经 IOAPIC 路由的接收中断，以及单连接 TCP：被动打开与**主动连接**（三次握手、SYN 定时重试、校验和、窗口、重传与 FIN 关闭；主动连接对宿主侧服务端发出真实请求并收回应答）；virtio-gpu 控制队列、MSI-X 完成中断（向量 46）与驱动自有扫描输出（2D 上传 + 冲刷，宿主机截图逐像素复核）、virgl 能力探测与 3D 上下文/资源创建（`VIRTIO_GPU_F_VIRGL`、capset 1、`CTX_CREATE`/`RESOURCE_CREATE_3D`/`CTX_DESTROY`，未接入 `SUBMIT_3D`）、AC'97 播放与采样率切换（48 kHz/16 kHz 由 TSC 实测比值证实）、intel-hda 控制器复位、编解码器枚举与 PCM 播放（CORB/RIRB verb 往返读出 vendor 0x1af4:0x0022 与功能组 PCM 速率/格式；沿 subnode 表选出转换器 2 与插孔 3，配 48 kHz/16-bit/立体声后把两项 BDL 挂到首个输出流描述符，`BCIS` 置位算完成，宿主 WAV 峰值 8000、2026 个样本、20 次过零）、ACPI SCI→S5 关机与 FADT 复位寄存器重启（终端 `reboot` 实测二次启动）、S3 睡眠与唤醒续跑（FACS 唤醒向量指向低内存实模式 trampoline，唤醒后重建描述符表/APIC/中断路由，会话继续应答命令））、**安装器**（12 个签名载荷落盘、逐文件回读验签、`/boot/installed` 记录清单摘要，后续启动重算摘要比对；另有带 `\VANTHEOR\SETUP` 标记的独立安装介质，启动即自动安装） |
| 部分实现 | Linux ELF64 与 Windows PE32+ 兼容层（仅构建期嵌入的单个程序与最小调用集：Linux 30 余个系统调用号（含 `arch_prctl`/`brk`/`getrandom`/`writev`/`set_tid_address` 与静态启动路径的 `munmap`/`rt_sigaction`/`rt_sigprocmask`/`readlink`，入口栈带 12 对 auxv，冒烟程序实测 69 次调用；另有 16 槽描述符表、`open`/`close`/`read`/`lseek`、虚拟 `/proc` 11 个文件、Unix `socketpair` 与命名路径的 `socket`/`bind`/`listen`/`connect`/`accept`、4 个独立 `epoll` 实例 与 `SIGUSR1` 真实投递 + `rt_sigreturn`；**内建动态链接器**在同一用户窗口内加载一个 `ET_DYN` 可执行文件与一个真实 `.so`，解析 `DT_NEEDED`/`.dynsym`/`.dynstr`、应用 `R_X86_64_RELATIVE`/`GLOB_DAT`/`JUMP_SLOT`/`64`/`TPOFF64`、按 `PT_TLS` 装配以线程指针结尾的静态 TLS 块并设置 `IA32_FS_BASE`，实测 `dyn modules=2 relocations=11 relative=1 glob_dat=7 jump_slot=1 tpoff=2 tls=24 value=0x1122334455667788 exit=0`）；**Linux 用户线程**：`clone`（`CLONE_VM`/`CLONE_THREAD`/`CLONE_SETTLS`/`CLONE_PARENT_SETTID`/`CLONE_CHILD_SETTID`/`CLONE_CHILD_CLEARTID`，子线程回到 `syscall` 之后、`rax=0`、`rsp` 为父线程给的栈）、`gettid`、按线程的 `set_tid_address`、`sched_yield`、`exit`（只退本线程）/`exit_group` 与**真正阻塞的 `futex`**（`WAIT` 重读字面值后挂起并切走、`WAKE` 按地址唤醒并返回个数），线程表在 `crates/uthread`（10 项宿主测试），切换保存恢复 `rbx`/`rbp`/`r12`–`r15` 并写 `IA32_FS_BASE`，实测 `threads clones=4 exits=5 switches=10 tid_words=5 futex_waits=5 futex_wakes=5 futex_deadlocks=0 live=0 waiting=0 limit=16` 与用户态 `threads counter=4000 workers=4 futex=ok tls=ok tid=ok`（线程不并行：单核协作，只在 `syscall` 边界切换）；Win32 23 个导入（`LoadLibraryA`/`GetProcAddress`、内存注册表、窗口类注册、每窗口独立客户端面，以及 16 槽消息队列与 `GetMessageA`/`PeekMessageA`/`PostMessageA`/`DispatchMessageA`/`DefWindowProcA`——`DispatchMessageA` 通过 `int 0x3f` 回调门在 ring 3 真的调用窗口过程并取回 `LRESULT`）；Linux `uname` 如实返回 `Vantheor` 0.8 身份，Windows 侧 `GetVersion` 返回 Vantheor 0.8 兼容编码而非微软内核版本；macOS 的 Mach-O 未支持）；终端多方言命令解析（POSIX/CMD/PowerShell/macOS/原生拼写落到同一条命令，开关只做白名单翻译，汉字命令已可由内置拼音输入法直接键入（`Ctrl+Space` 组合 `lie` 选 1 得到 `列`），也可用 `:` 加拼音）；硬件发现：PCI 枚举、AHCI 多盘 `IDENTIFY DEVICE`/读写/FLUSH、ACPI XSDT/FADT/MADT 发现；持久化 A/B 状态机（单数据盘、每盘 32 个 ≤16 KiB 文件、路径 64 字节、无硬链接与权限位、`/home` 不签名；卷内系统区固定 4 槽、数据区 28 槽，借用按槽计数而非按字节增长的动态配额，引导介质对内核仍只读）；进程模型（用户进程表与内核线程表都在堆上按需扩容，安全上限分别为 256 与 64；堆上 64 条 × 4 KiB 内核管道（含命名管道与 `select`，描述符表 8 槽）、`fork` 的
写时复制共享页，以及显式 `shm` 段（16 条 × 16 页、960 KiB 映射窗口）；SMP 已完成每核运行队列与线程窃取（`-smp 4` 下 3 个 AP 各自装 per-CPU GDT/GS 块与 LAPIC 定时器，`ap online=3 cpus=4`、`ap ticks=1:313,2:312,3:311`；IPI 0x23 的 TLB shootdown 广播后 `acks=3`，共享原子计数 `shared=936 per_cpu=936 lag=0`；`sched: queues cpus=4 dispatched=0:312,1:1,2:1,3:1 migrated=2 steals=2 pinned=2` 证明每个核都在派发线程、且空闲核窃取了两个线程，`wake ipi sent=1` 是向量 0x24 的跨核唤醒），内核线程有静态优先级与同级时间片（`quantum` 默认 0 即每次派发轮转），但没有截止期调度、动态时间片与用户进程优先级，没有周期再平衡与 NUMA 亲和，用户进程仍只在 BSP 上抢占，跨核 `shm` 可见性未回归）；网络只有 e1000 的 IPv4/ICMP/UDP/DHCP、两个独立 TCP 端点（监听端 + 主动端可同时在握手中或已建立）与一条 TLS 用的阻塞式连接（ARP 邻接缓存 8 条，只在解析时应答填充；IPv4 分片重组 2 槽 × 1400 字节；IPv6 只有控制面：EUI-64 链路本地地址、NDP 双向应答与伪首部校验和，QEMU slirp 不回送 ICMPv6 echo/UDP 数据，因此没有 IPv6 数据面；TLS 1.3 客户端只有 `x25519` + `ChaCha20-Poly1305`，对端认证只认 Ed25519 证书链（RSA/ECDSA 证书被拒绝，无 CRL/OCSP），ClientHello 随机数来自内核熵池（`random=csprng`），时钟为启动时的一次 CMOS 读数；阻塞套接字 API 已落地（8 槽描述符表与 4 帧收件箱，`bind`/`listen`/`accept`/`connect`/`send`/`recv`/`close` 由宿主真实连接双向核对；DNS 解析已实现：`crates/dns` 的查询编码与 A 记录解析 9 项宿主测试，启动时向 DHCP 租约里的解析器发真实查询，`boot-net` 实测 `answers=2` 并返回真实地址；只有 UDP 明文、只解析 A 记录，无 EDNS/AAAA/PTR/缓存）、套接字无 `select`/`poll`/非阻塞模式与监听队列、无 UDP/IPv6 套接字、无拥塞控制与窗口缩放、无 ARP 老化、无分片发送、无 MSI/MSI-X）、图形驱动只有 virtio-gpu control 队列 + MSI-X 完成通知（2D 资源上传与冲刷，截图已逐像素复核；virgl 完成能力探测、3D 上下文/资源创建与最小 `SUBMIT_3D` 提交——宿主以 `0x1205` 拒绝最小 NOP 流，因此没有渲染，桌面仍由 CPU 写 GOP 帧缓冲）、主题可运行时切换但只是下一帧直接换色（无过渡动画；亮色取值由对比度宿主测试守住，但没有色盲模拟与逐像素无障碍审核；QEMU 下缩放恒为 1×）、音频只有 AC'97 播放与采样率切换（48000/16000 实测；录音通路已编程并启动 PCM-in，但宿主无采集源，`wav` 后端没有输入 voice，未得到真实录音样本）与 intel-hda 的单流播放（48 kHz/16-bit/立体声，一项 4000 帧方波经转换器与插孔播出、由宿主 WAV 复核；无流中断、无音量/静音控件；HDA 采集 DMA 通路已落地（`-audiodev none` 下描述符真的排空但宿主送静音，无真实麦克风样本））、电源有 S5 关机、ACPI 复位寄存器重启（终端 `reboot`，实测二次启动）与 S3 睡眠/唤醒续跑（`power::suspend` 先把 trampoline 写进 0x8000 并设 FACS `firmware_waking_vector=0x0800:0x0000`；唤醒后 CPU 从实模式回到长模式并重建 CPU 状态，但不保存/恢复设备与内存快照，只能在本机同构 QEMU/OVMF 上验证），无电池/热区；安装介质可单独构建（`build/vantheor-install.img` 带 `\VANTHEOR\SETUP` 标记，启动即自动安装并逐项校验 12 个签名载荷），但 `/boot/installed` 记录已由混合签名保护（`Ed25519 || LMS` 落在 `/boot/installed.sig`），没有签名更新与独立恢复分区 |
| 原型实现 | 固定物理地址启动、脚本化输入事件、断点/缺页/栈保护页探针 |
| 尚未实现 | 外部静态/动态 libc 二进制（离线工具链没有 linux 目标；`/proc` 文件、Unix 命名套接字、epoll、`SIGUSR1` 真实投递、`mmap`/`brk`/`getrandom` 等 69 次调用已由内嵌静态冒烟程序验证，动态链接器/共享库/静态 TLS 已由内嵌 `ET_DYN` + `.so` 对验证，但 `clone` 用户线程与阻塞 futex 仍未实现）、Win32 用户态 DLL 层与桌面合成器集成（shim `VANTHEORC.dll` 已提供 23 个入口、内存注册表、窗口类/窗口过程与真实消息循环，但 `GetMessageA` 不阻塞、窗口不进 `wm` 桌面窗口表）、macOS 兼容、SATA 热插拔事件的实机验证（QEMU 11 的 q35 IDE 总线拒绝 `device_add ide-hd`，其 AHCI 模型也从不置 `PxIS.PCS`，因此端口中断与重扫已在测试里跑通，只有「设备真的被拔插」缺实机证据）、套接字 API 的 `select`/`poll`/UDP/IPv6 扩展（阻塞 TCP 套接字已落地）、浏览器引擎的脚本/表格/表单、重定向、cookie 与 HTTPS 页面（当前有 HTML 子集、`style` 属性的 CSS 子集——颜色/对齐/margin/padding/`<hr>` 线宽、单列排版、内置页面、内置 PPM/`VRL1` 位图与明文 `http://` 抓取；真实鼠标左键点击已接，拖拽/右键/滚轮未接）、HDA 流中断/音量控件与真实麦克风录音（采集 DMA 通路已落地，宿主后端只送静音）、桌面 GPU 加速（virgl 完成能力探测、上下文/3D 资源创建与 SUBMIT_3D 提交，宿主以 `0x1205` 拒绝最小 NOP 流，渲染仍未实现）、S3 唤醒后的设备状态重建（当前只重建 CPU/中断状态，设备交给固件 S3 脚本）、电池/热区、签名更新、恢复分区、用户态驱动框架与驱动沙箱、驱动热更新/在线更新、驱动崩溃转储分析、驱动兼容性数据库与厂商 SDK（内核态只完成注册表 + 签名白名单 + 能力校验 + 失败隔离）、NVMe/Wi-Fi/蓝牙/打印/摄像头/指纹等没有固件与厂商文档的设备类别 |
| 未来规划 | 实机验证与硬件矩阵、Secure Boot 与 TPM 封装（吊销表与离线 Ed25519 签名已落地）、GPU 加速和网络更新 |

浏览器侧帧消费已有独立 crate `crates/compositor`（`vantheor-compositor`）：从
`vantheor_ipc` 固定 64 字节通道重组 `VHR1`/`VHC1`/`VHE1` 分片帧，经 FNV-1a
校验后在固定槽位内做非预乘 source-over 混合，写入调用方提供的 BGRA 扫描表面；
`#![no_std]` 且不分配，15 项宿主测试通过。该 crate 已接入内核启动路径：
`kernel/src/compose.rs` 在启动自检中创建真实 IPC 通道、发送 8×8 浏览器窗口
瓦片分片帧，用 `Compositor::compose_layers` 把**原生窗口图层与浏览器帧图层**
放进同一 z 序场景合成，并逐像素回读校验，串口输出
`VANTHEOR compose: ... pixels=64 verified`。该瓦片现由第二个 ring 3 演示程序
在用户栈上绘制，经 `SYS_PRESENT_FRAME` 系统调用交给内核（内核先与
`tile_pixel` 模型逐字节比对），串口输出
`VANTHEOR user: browser frame produced bytes=256 ring3 ...`。边界：该 ring 3
程序只是演示帧生产者，完整浏览器引擎仍未作为 OS 用户态应用运行；统一图层树
已在合成器 API 与启动自检中生效，但桌面窗口渲染器仍直接绘制原生窗口，尚未
改为经该图层树输出。

浏览器不再只有帧协议：`crates/browser`（`vantheor-browser`，`#![no_std]`、
零分配）实现了 HTML 子集的解析、单列块排版与链接命中测试，`kernel/src/browser.rs`
把六张内置页面（`about:home`、`about:security`、`about:memory`、`about:style`、`about:search`、`about:layout`）交给它排版，
`gfx::draw_browser` 在第七个原生窗口里画出地址栏、标题、正文、链接下划线与
滚动条；终端 `browse <地址>` 导航，`browse click <x> <y>` 与真实指针按下共用同一个
`browser::click`（命中即跳转），`browse back|forward` 与窗口内 Backspace 走 12 项历史栈，
指针悬停高亮链接（宿主用分步 PS/2 移动把指针走到链接上，串口出现 `hover page=…`），
PageUp/PageDown 与 `browse up|down` 滚动，行内 `<b>/<i>/<code>` 在合成器里分别是双点印、
下半行剪切与带底色的代码块。**真实鼠标左键也能点**：`drain_controller` 按 `0x64` 状态寄存器的
AUX 位分派字节（否则 IRQ1 会把鼠标字节当扫描码读走、整包错位），按下沿入队 `Event::Button`；
`boot-browser` 用 `pointer_sweep`（只发 `mouse_move`、不敲键盘，浏览器保持焦点与栈顶）把指针
走到 link0 中心，再发 `mouse_button 1/0`，串口依次出现
`VANTHEOR input: button pressed=1 pointer=365,468 buttons=1` 与
`VANTHEOR browser: click page=about:security nodes=8 lines=22 links=0`，并断言按键行先于 click 行。
窗口标题栏跟随文档 `<title>`：`wm::Window.title` 是定长 `Title`（48 字节 + 长度），
`wm::set_title` 由命令路径与指针/`browse click` 共同调用，串口写
`VANTHEOR wm: title kind=browser text="Security model" bytes=14`。

图片也在同一条链上：`crates/browser/src/image.rs`（`#![no_std]`、零分配、单张 ≤96×96）
解码二进制 PPM（`P6`/`maxval=255`/`#` 注释）与 `VRL1` 行程编码，失败即清空位图；`kernel/build.rs`
生成 64×48 双色块 PPM 与 48×32 交替行 RLE，启动自检解码到静态并打印
`VANTHEOR browser: image src=/media/logo.ppm format=ppm width=64 height=48 pixels=3072 encoded=9229 checksum=0x64f1b885`
（另一张为 `format=rle … encoded=136`）；`<img src>` 由 `Document::parse_with_images` 解析成块级节点，
`layout` 给出矩形（超栏宽按比例缩小），`Canvas::bitmap` 最近邻绘制，只有整块落在页面区内才画。
`boot-browser` 对截图统计四个色块 `1536/1536/768/768` 像素（`image_px=4608`），并在 PageDown
滚动（`VANTHEOR browser: scroll offset=180`）后仍用真实 PS/2 左键点中折叠线下方的链接。

样式子集同样接线：块级标签的 `style` 属性支持 `color:#rgb|#rrggbb`、`text-align:left|center|right`、
`margin:Npx`、`padding:Npx`，`<hr>` 另支持 `height:Npx` 与 `color`。颜色被 intern 进至多 8 槽的
调色板，槽号存在每字符样式字节的高 5 位（不增加逐字符内存）；排版把 margin 计入块前后间距、padding
同时收紧左右与上下，`text-align` 在每行发射前算左边界，`<hr>` 变成 `Layout::rule`（矩形 + 色槽）而不是
合成器里写死的 1 px 线。`about:style` 让同一句话出现两次——左对齐带 padding、居中——`boot-browser`
用两张截图逐像素对比：第二带最左像素比第一带右移 ≥20 px，并统计到
`style_px=2008 rule_px=1470`（规则正是 3 px × 490 px 页宽）。

网络加载也接上了：`crates/http`（`vantheor-http`，`#![no_std]`、零分配、15 项宿主单测）
只做 URL 拆分、请求头构造与响应头解析（chunked 直接拒绝），`kernel/src/http.rs` 用 e1000
的阻塞 TCP 把响应读进 4 KiB 缓冲，`browse http://10.0.2.2:<port>/` 真的发出 GET 并渲染
正文，失败则渲染带阶段与原因的 `Network error` 页。`boot-browser` 在宿主起 HTTP 服务，
断言串口 `VANTHEOR http: get … status=200 received=380 body=296`、宿主收到的
`GET / HTTP/1.0` 与 `Host` 头，以及截图里的正文/规则颜色（`net_px=4028 net_rule_px=1960`）；
`browse http://10.0.2.2:1/` 得到 `reason=connect-timeout` 与标题 `Network error`。

表单与输入也接上了：`<input name="q" action="about:search">` 是块级节点（最多 4 个），
地址栏与字段各有 96 字节定长缓冲，Ctrl+L 聚焦地址栏、Enter 提交、Esc 退出编辑、Backspace
先编辑再回退；输入框按 `<name>=<value>`（值百分号编码）以 GET 提交，`about:search?q=…`
与 `about:bookmarks` 由运行时页面渲染。书签每行一个 URL 落在数据卷 `/home/bookmarks`，
`bookmark add/list/remove` 三条命令，启动时读回并打印 `bookmarks loaded=N`。`boot-browser-input`
两次启动共享同一数据盘：第一次用真实按键提交 `vantheor`（`submit kind=input
url=about:search?q=vantheor`），`sendkey ctrl-l` 后键入 `about:security` 回车切换页面
（`submit kind=address url=about:security`），并保存书签；第二次启动打印
`bookmarks loaded=1 bytes=15`、`bookmark list` 回复 `BOOKMARKS 1`。

仍缺的是 Web 的另一半：class/id 选择器与层叠、脚本（`<script>` 整体跳过）、
`<form>` 与密码/复选/下拉控件、表格的 `colspan`/边框、重定向、cookie 与 HTTPS 页面（主机名也还不能解析，只接受点分十进制）；
拖拽窗口与右键/滚轮菜单未接线。`<pre>` 保留空白、等宽列表格、内联 `<style>` 与指向编入镜像资产的 `<link rel=stylesheet>` 已实现，
`boot-browser` 的 `about:layout` 页用截图逐像素证明它们真的上屏（`layout_px=4411`）。

外观设置也真正落盘：`/home/settings` 保存 `theme=` 与 `accent=`，启动时在卷挂载后读回并应用，
终端 `theme`/`accent` 与 Settings 窗口的 `T`/Enter 都会写回；卷元数据双块提交提供断电恢复。
`boot-persistence` 两次启动共享同一数据盘：第一次写入亮色主题、强调色槽位 1、`/home/note`
与一个书签，第二次启动打印 `settings: loaded theme=light accent=1 bytes=21`、
`bookmarks loaded=1 bytes=13`，`cat note` 读回 `persistent-value` 且 `theme=LIGHT` 已生效。

锁屏也接上了：`kernel/src/login.rs` 持有独立的账户表（口令三次失败即锁定本次启动，正确口令后
还要输入 TOTP 一次性码），`lock` 立即锁屏、`login timeout N` 设置空闲秒数，会话循环按 100 Hz
tick 自锁，合成器在锁屏时改画全屏面板；`login_test` 两次启动分别证明 `lockout failures=3` 与
`challenge … code=NNNNNN` → `login ok user=admin mfa=1`、`login timeout 2` 后的 `locked reason=idle`。
**边界**：开机不强制登录（桌面先进入会话），只有一个 `admin` 账户，开发构建把一次性码打到串口。

日常路径也补齐了：终端支持 `cp`/`mv`/`rm`（删除会提交卷元数据，重启不复活）、`clock` 与
`battery`，以及 `|`、`>`、`>>`（`kernel/src/pipeline.rs`，阶段经同一方言表规范化，支持
`echo`/`cat`/`grep`/`wc`/`ls`/`pwd`，上限 1024 B）；Files 窗口的 `C`/`D` 复制与删除选中文件；
面板时钟由 CMOS 读数 + 100 Hz tick 得到真实 UTC 时分，旁边按 DSDT 的 `PNP0C0A` 显示 `AC`/`BAT`。
`boot-daily` 用真实按键证明 `COPIED … BYTES=10 DISK=YES`、`REMOVED … DISK=YES`、
`REDIRECT … BYTES=6/11`、`LINES=2 WORDS=2 BYTES=11`，以及
`VANTHEOR power: battery present=0 source=ac percent=unknown` 与
`VANTHEOR desktop: panel clock=17:43 source=AC battery=0 percent=unknown`。边界：无引号/转义/
变量/子 shell/`2>&1`，重定向单文件 1024 B；`cp` 不复制目录；无电池模型与 AML 解释器，
有电池时也只能报存在、电量为 unknown。

后续迭代新增了三个纯软件 crate，都在启动自检里有对应证据：`crates/cap`
（`vantheor-cap`，16 槽能力令牌表，令牌带槽位代次、权限子集派生与按端点撤销，
10 项宿主测试；`kernel/src/ipc.rs` 在独立通道上用读/写令牌各放行一次收发，
`VANTHEOR ipc: capability … verified=1`）、`crates/dns`（`vantheor-dns`，RFC 1035
查询编码与 A 记录解析，含压缩名跳过、CNAME/AAAA 过滤与越界拒绝，9 项宿主测试；
`boot-net` 里先用自拼应答验证编解码，再向 DHCP 解析器发真实查询，实测
`answers=2 address=<真实地址> status=ok`）、`crates/otadiff`（`vantheor-otadiff`，
7 字节定宽的 `COPY`/`INSERT` 指令流加目标 SHA-256，`apply_verified` 拒绝与摘要
不符的重建结果，11 项宿主测试；`kernel/src/ota.rs` 在 3 KiB 合成镜像上实测
`VANTHEOR ota: delta … patch_bytes=134 verified=1`）。三者都是 `no_std`、无分配，
边界（令牌不可跨进程传递、DNS 只有 A 记录、补丁不落盘/不签名）分别写在
[ROADMAP.md](ROADMAP.md) 第 34–36 项。

### 常驻会话与真实输入

启动自检跑完后内核不再停机。`kernel/src/session.rs` 接管 BSP，进入「中断 + 事件派发」主循环：
队列为空时用 `sti; hlt; cli` 休眠（`sti` 的阴影只覆盖下一条指令，因此不会丢字节），
被中断唤醒后把 i8042 队列排空、按事件重绘桌面、唤醒到期的睡眠进程、再轮转派发用户进程。
定时器由 `arch::apic::restart()` 重新点亮——浸泡测试为了确定性会 `stop` 它，会话必须把它拿回来，
否则 ring 3 抢占和 `sleep` 唤醒都无从发生。

输入走真实的 IOAPIC 路由，不是轮询：`hw::init_interrupts` 先遮蔽 8259 对（`0x21`/`0xA1` 写 `0xff`），
再从 MADT 读出 I/O APIC 窗口与 GSI 覆盖（QEMU 上 IRQ0→GSI2），遮蔽全部重定向项后只装两条：
IRQ1→向量 33、IRQ12→向量 44，写入后回读校验；`input::enable_interrupts` 打开 8042 的
键盘/鼠标中断与鼠标流模式。中断处理在 `trap::dispatch` 里先 `apic::eoi()` 再入队。

```text
VANTHEOR hw: ioapic id=0 entries=23 cpus=1 pic=0xff,0xff key=1:33 mouse=12:44
VANTHEOR input: irq enabled controller=0x47 key=33 mouse=44
VANTHEOR session: ready keyboard_irqs=0 mouse_irqs=0 pic_masked=1
```

`boot-interactive` 场景用 QEMU monitor 的 `sendkey` 真按键（不是脚本注入）执行 `free`、`ls`，
断言命令确实被执行、`key_irqs`/`mouse_irqs` 真实增长、指针位置随鼠标移动改变。

### USB HID 真实输入

`kernel/src/hw/xhci.rs` 是一个真正的 xHCI 驱动，不是桩：从 PCI 选中 class 0x0c/0x03/0x30 的控制器，
用写全 1 回读算出 BAR 大小并逐页映射成不可缓存内存，然后停机、`HCRST`、等 `CNR` 清零，写
DCBAAP、`CONFIG.MaxSlotsEn`、命令环 `CRCR`（`RCS=1`）、事件环 `ERSTSZ`/`ERSTBA`/`ERDP`，最后置
`USBCMD.RS`。端口先置 `PP`，再 `PR` 复位并轮询 `PRC`；随后 `ENABLE SLOT`、`ADDRESS DEVICE`
（输入上下文的槽与 EP0 都指向自建控制环）、真实读设备/配置描述符、`SET_CONFIGURATION`、
`SET_PROTOCOL(0)`、`SET_IDLE(0)`，最后 `CONFIGURE ENDPOINT` 把 EP1 IN 挂到报告环并联通。

```text
VANTHEOR hw: xhci bar=0xc000004000 caplen=0x40 version=0x0100 slots=64 ports=8 context=32
VANTHEOR usb: port=5 speed=3 reset=ok
VANTHEOR usb: device slot=1 vid=0x0627 pid=0x0001 mps=64 class=0x00
VANTHEOR usb: interface=0 protocol=1 endpoint=0x81 packet=8 interval=7
VANTHEOR usb: hid ready slot=1 kind=keyboard endpoint=0x81 report=8
```

事件环由会话循环在每次派发前轮询（本内核没有为控制器路由 MSI-X/INTx，因此靠定时器 tick 唤醒），
解析 8 字节引导键盘报告与 3 字节鼠标报告，按下沿转成扫描码后**并入 PS/2 用同一条事件队列**，
桌面、Shell、终端的历史召回与光标编辑因此对 USB 键盘完全透明。`boot-usb` 场景刻意用
`-machine q35,i8042=off` 去掉 PS/2 控制器，再挂 `qemu-xhci` + `usb-kbd`：monitor 的 `sendkey`
只能落到 USB 键盘上，串口打出

```text
VANTHEOR usb: key usage=0x09 scancode=0x21 shift=0 reports=1
VANTHEOR session: command="free" reply="HEAP USED=48 FREE=16336 FRAMES=51894" commands=19 events=5 frames=18 key_irqs=0 mouse_irqs=0 ...
```

命令由真实 HID 报告拼出，而 `key_irqs=0` 说明全程没有 PS/2 参与。边界：单控制器、单槽、单 HID
接口；只有引导协议（不做报告描述符解析）；只轮询不接中断；无 hub、无热插拔重枚举、无等时/批量端点。

### 用户进程与可写数据卷

`kernel/src/proc.rs` 是一个真正的进程表（堆上 `Vec<Process>`，按需追加槽位、安全上限 256）：`run <名字>` 从数据卷读回 `/apps/<名字>` 的 ELF，
校验段布局，为每个权限段各分配独立页（不同权限混页会触发 NX 缺页），建私有 CR3 与用户栈，
再用 `iretq` 进入 ring 3。`int 0x40` 在进程激活时全部交给调度器：`exit` 回收状态码、
`yield` 存帧让出、`sleep <ticks>` 阻塞到 `wake_at`；定时器在 ring 3 触发时同样存帧抢占。
一次 `dispatch` 在退出/让出/抢占后回到会话循环，循环负责换下一个进程。

进程模型不再是「一个演示进程」：系统调用 5/6/7 分别是 `fork`、`wait`、`exec`。
`fork` 由 `memory::clone_user_space` 共享调用者的用户窗口：子进程拿到自己的页表树（4 张表帧），
每个叶子先以只读 + 软件位 `COW` 映射到同一个物理帧，父进程侧也清掉可写位；任何一侧第一次写入
触发 `#PF`，`paging::copy_on_write` 才分配私有副本，`SHARE_COUNTS` 引用计数保证最后一个映射者
退出时才归还帧。子进程从同一指令处返回 0、父进程拿到子 pid；`wait <pid>` 把父进程挂到 `Blocked`，
子进程退出时内核把状态码直接写回父进程保存的 trap 帧并唤醒它；`exec <名字>` 从数据卷
重新装载 ELF，把新映像装进同一 pid 的进程槽，旧地址空间等 CR3 切回内核根之后才拆。
每个进程退出（或被 `wait` 回收）时，`memory::destroy_user_space` 沿页表遍历按引用计数归还数据页、
并交还独占的页表帧，串口打印 `reclaim pid=.. frames=.. free=..`。

进程之间还能通过内核管道交换字节：系统调用 8/9/10/11/12 分别是 `pipe`、`read`、`close`、`open_pipe`、
`select`（`write` 改为按 fd 分派）。管道表在堆上按需增长（上限 64 条，每条 4 KiB 环形缓冲），`pipe`
返回 `read | write << 32` 两个描述符，`open_pipe` 按名字附加或创建一个命名管道并返回单个描述符（名字只在
内核内存里，不落盘）。读到空、写不进时进程存帧进 `Blocked`，另一侧改变状态后用 `wake_pipe` 唤醒，传输在
它下一次被派发、CR3 切到自己的页表之后才落地（结果写进保存的 trap 帧 `rax`）；最后一个写端关闭后读者读到
0 字节 EOF。`select` 取一个描述符位图与超时 tick，返回就绪子集（超时为 0），因此一个进程可以同时等两条
管道而不用轮询。

```text
VANTHEOR proc: start pid=1 name=worker root=0x1a0000
VANTHEOR proc: worker step 1
VANTHEOR proc: start pid=2 name=echo root=0x1a8000
VANTHEOR proc: exit pid=2 status=3 reaped=0 spawned=2 exits=1 switches=3
VANTHEOR session: command="ps" reply="PROCS 1 worker sleep"
VANTHEOR proc: worker step 2
VANTHEOR proc: worker step 3
VANTHEOR proc: exit pid=1 status=7 reaped=0 spawned=2 exits=2 switches=3
VANTHEOR proc: reclaim pid=1 frames=8 free=52225 reason=exit
```

`fork` 的现场证据（`boot-forks` 场景）：

```text
VANTHEOR proc: fork parent=1 child=2 root=0x1a8000
VANTHEOR proc: fork child running
VANTHEOR proc: exit pid=2 status=5 reaped=1 spawned=2 exits=1 switches=1
VANTHEOR proc: reclaim pid=2 frames=8 free=52217 reason=exit
VANTHEOR proc: fork parent reaped child
VANTHEOR proc: reclaim pid=1 frames=8 free=52225 reason=exit
```

两个进程地址空间不同、`echo` 在 `worker` 仍在睡眠时就退出，证明它们是并发而不是顺序跑脚本；
子进程的 8 帧在退出瞬间归还，父进程退出后空闲帧数回到基线，说明地址空间没有泄漏。

管道与写时复制的现场证据（`boot-pipes` 场景）：

```text
VANTHEOR proc: pipe pid=1 read=2 write=3 pipe=0
VANTHEOR proc: fork parent=1 child=2 root=0x1a9000
VANTHEOR memory: cow page=0x800001fff8 shared=0x1a7000 private=0x1ad000 free=51952 faults=1 pid=1
VANTHEOR proc: close pid=1 fd=3 pipe=0
VANTHEOR proc: pipe block pid=1 pipe=0 write=0
VANTHEOR memory: cow page=0x800001ffb0 shared=0x1a7000 private=0x1ae000 free=51952 faults=2 pid=2
VANTHEOR proc: close pid=2 fd=2 pipe=0
VANTHEOR proc: pipe write pid=2 pipe=0 bytes=31
VANTHEOR proc: close pid=2 fd=3 pipe=0
VANTHEOR proc: exit pid=2 status=3 reaped=0 spawned=2 exits=1 switches=1 pipes=1
VANTHEOR proc: pipe read pid=1 pipe=0 bytes=31
pipe payload: hello from child
VANTHEOR proc: pipe eof pid=1 pipe=0
VANTHEOR proc: close pid=1 fd=2 pipe=0
VANTHEOR proc: pipe parent read eof
VANTHEOR proc: exit pid=1 status=0 reaped=0 spawned=2 exits=2 switches=1 pipes=3
VANTHEOR proc: reclaim pid=2 frames=9 free=51957 reason=wait
VANTHEOR proc: reclaim pid=1 frames=9 free=51966 reason=exit
```

父进程阻塞在空管道上、子进程写入后被唤醒、读到数据后再读到 EOF，两次 `cow` 记录说明父与子
各自把共享的栈页分裂成不同的私有帧；子进程销毁时共享页只做引用计数 −1，空闲帧数差值正好等于
父进程仍在使用的 9 个帧。

命名管道与 `select` 的现场证据（`boot-select` 场景）：

```text
VANTHEOR proc: pipe pid=1 read=2 write=3 pipe=0
VANTHEOR proc: pipe pid=1 read=4 write=5 pipe=1
VANTHEOR proc: pipe open pid=1 name="select.chan" mode=0 fd=6 pipe=2 readers=1 writers=0
VANTHEOR proc: pipe open pid=1 name="select.chan" mode=1 fd=7 pipe=2 readers=1 writers=1
VANTHEOR proc: select block pid=1 mask=0x44 timeout=200
VANTHEOR proc: select resume pid=1 mask=0x44 ready=0x4 source=pipe
VANTHEOR proc: pipe open pid=2 name="select.chan" mode=1 fd=2 pipe=2 readers=1 writers=2
VANTHEOR proc: select resume pid=1 mask=0x44 ready=0x40 source=pipe
VANTHEOR proc: select timeout pid=1 mask=0x4 deadline=389
```

父进程在同一个掩码上阻塞两次：第一次只有匿名管道可读（`0x4`），第二次只有命名管道可读（`0x40`），
说明 `select` 报的是真实就绪子集；空管道那次两 tick 后返回 0，说明超时路径也走通。

显式共享内存（`boot-shm` 场景）的一段现场证据：

```text
VANTHEOR shm: create pid=1 id=1 pages=2 bytes=8192 segments=1
VANTHEOR shm: map pid=1 id=1 base=0x8000100000 pages=2
VANTHEOR memory: cow page=0x800001ffc0 shared=0x1b1000 private=0x1b9000 free=51786 faults=1 pid=1
VANTHEOR shm: child overwrote it
VANTHEOR shm: map pid=1 id=1 base=0x8000102000 pages=2
VANTHEOR shm: close pid=1 id=1 frames=2 released=2
```

子进程写进段里的字节在父进程读得到（真共享），而父子各自的栈页仍然分裂成不同的私有帧（写时复制照旧）。
系统调用 13/14/15/16 分别是 `shm_create`/`shm_map`/`shm_unmap`/`shm_close`：段帧由内核持有、映射只增加
引用计数，`fork` 保留共享叶子而不把它降权成 COW，映射窗口是用户地址空间第 1 MiB 起的 960 KiB。

数据卷是可写的、带目录层级和签名的 VANTHEOR FS（`VERSION=3`）：文件表存绝对路径，
`/boot/state`、`/apps/*`、`/home/*` 因此是真实的目录结构而不是扁平名字。首次启动把
4 个爻言样例与 7 个原生程序装机到盘上，之后每次启动都以盘为准（`seeded=0`）。
终端里 `save <名> <文本>`、`cat <名>`、`run <名>` 直接操作这些真实文件。

`/apps` 下每个装机文件都带 Ed25519 签名，签名消息是「零填充路径 + 载荷的 SHA-512 摘要」，
公钥由 `kernel/build.rs` 从发行密钥（生产种子 `tools/keys/release/release_ed25519.seed`，缺失时回退
`tools/keys/dev_ed25519.seed`）派生并嵌入内核。
挂载时逐个回读验签，`run`/`exec` 每次装载前再验一次：签名不符的文件不会进工作树，也不会被执行。
每个载荷的 SHA-256 还写进后量子签名覆盖的发布清单（`volume:<路径>=<摘要>`），挂载时逐个比对，
因此卷内容的最终信任不是那 64 字节 Ed25519 签名，而是后量子签名保护的摘要表：即使 Ed25519 被
量子计算攻破，改过的载荷仍会因为摘要不符被拒。

```text
VANTHEOR volume: file path="/boot/state" bytes=32 lba=34 signed=0
VANTHEOR volume: file path="/apps/worker" bytes=8560 lba=194 signed=1
VANTHEOR volume: mounted=1 loaded=4 seeded=9 nodes=10 signed=9 verified=9 rejected=0
VANTHEOR volume: pq anchors=9 source=release-certificate
```

`boot-signature` 场景把 `/apps/echo` 的载荷改一个字节、并重算 CRC 与元数据块校验和（即
「CRC 也已经对得上」），第二次启动会明确拒绝：

```text
VANTHEOR volume: rejected path="/apps/echo" reason=signature
VANTHEOR volume: mounted=1 loaded=4 seeded=0 nodes=10 signed=9 verified=8 rejected=1
VANTHEOR volume: pq anchors=8 source=release-certificate
```

边界：卷最多 32 个文件、单文件 16 KiB、路径 64 字节；没有独立的目录项（目录由路径前缀推导），
没有硬链接、权限位和属主；`/home` 是用户数据，只靠 CRC 保护、不签名。逐文件槽位里的签名仍是
Ed25519（槽位固定 256 字节，放不下 1292 字节的 LMS 签名），后量子保障来自上表中「摘要表」：
信任判定要求 Ed25519 与后量子摘要**两者都通过**。

### 后量子签名与证书链

项目里所有证书与签名都采用混合套件 `ed25519+lms-sha256-m32-h5`：一半是原有的 Ed25519，
一半是 RFC 8554 的 LMS 哈希签名（`LMOTS_SHA256_N32_W8` + `LMS_SHA256_M32_H5`）。后一半不依赖
大整数分解或离散对数，因此即使量子计算机可用仍然成立。参数集与 RFC 8554 附录 F 测试用例 1
完全一致，宿主测试逐字节固定了该用例（公钥 52 字节、签名 1292 字节、消息 162 字节）。

信任链是两级、全部由后量子签名串起来的：

1. 构建期从根 LMS 种子（生产 `tools/keys/release/release_root_lms.seed`，缺失时回退
   `tools/keys/dev_root_lms.seed`）派生 **根** LMS 密钥，自签根证书
   （`serial=1`、`name=vantheor-root`）。
2. 根再用**后量子签名**为用户签发**发行者证书**（`serial=2`、`name=vantheor-release`），
   把 Ed25519 公钥与发行者 LMS 公钥绑在同一张证书里。
3. 发布清单（含各工件 SHA-256、账本 schema 摘要、10 个装机载荷的 SHA-256）用**两把钥匙同时签**：
   Ed25519 与发行者 LMS 都必须通过。

启动时的顺序是证书链 → 混合签名 → 摘要，任何一步失败内核就拒绝继续：

```text
VANTHEOR release: certificate root serial=1 name=vantheor-root pq=lms-sha256-m32-h5 verify=ok root=a6456a93bac3cf08
VANTHEOR release: certificate leaf serial=2 name=vantheor-release issuer=a6456a93bac3cf08 ed25519=6480f37f3c77f54d pq=66d216b5b985e92c verify=ok
VANTHEOR release: signature hybrid ed25519+lms-sha256-m32-h5 verify=ok signer=6480f37f3c77f54d root=a6456a93bac3cf08 manifest=1488 bytes volume_digests=12 keys=production
```

证书格式是本项目自定义的定长 1434 字节记录（魔数 `VNCF`、版本、套件、序列号、主题名、
主题 Ed25519 公钥、签发者 key id、主题 LMS 公钥、1292 字节签发者 LMS 签名），
实现在 `crates/pqsign`（`#![no_std]`，无第三方依赖，`ed25519` 同级放置）。

边界：这套东西**不是 TLS/X.509**——没有 ASN.1、DER、握手协议、密钥交换和会话加密，
内核也没有网络证书消费方，所以这里不宣称 TLS。LMS 是**有状态**一次性签名：一把钥匙最多签
`2^5 = 32` 条消息，构建脚本按清单内容派生「构建纪元」密钥（每次构建换钥匙，同时保证同一把
钥匙不会用同一片叶子签两条不同消息），因此重签同一份清单是可复现的，改一个字节就会换钥匙并
要求内核一起重建。签名密钥由 `tools/keys/new_release.py` 从系统熵生成到
`tools/keys/release/`（私钥由 `.gitignore` 排除、公钥入库并由构建期交叉校验），
`--rotate` 归档旧密钥对后生成新对；生产种子缺失时构建回退开发种子并打印 `cargo:warning`，
启动行的 `keys=production|development` 会如实说明这份镜像是哪套信任根签的。
审计快照用的是**派生**密钥（`SHA-256("vantheor-audit-signer/1" ‖ 发行种子)`），
所以发行种子本身不进镜像。根密钥签发的吊销表已接入启动校验（生产表为空、自检表必须命中被吊销的签名者，`self_test=rejected`），离线清单签名由 `tools/keys/offline_sign.py` 提供**两半**：`sign`/`verify` 走 Ed25519，`lms-sign`/`lms-verify` 调用 `vantheor-lms-sign` 助手（与内核同一份 `crates/pqsign` 验签代码，签完先自验，篡改即 `invalid`）；HSM/TPM 封装、Secure Boot 与恢复分区仍在「未来规划」里。

安装记录 `/boot/installed` 也走同一条链：构建期把「文件数 + 载荷总字节 + 载荷摘要」这条
记录文本签名，安装器落盘时**逐字节比对签过的记录**（不一致直接拒绝写入），并把
`Ed25519 || LMS` 共 1356 字节写进 `/boot/installed.sig`；之后每次启动重走证书链验证这份签名，
再重新计算装机摘要比对：

```text
VANTHEOR install: stamp path="/boot/installed" bytes=111 digest=f3b8972d… match=yes
VANTHEOR install: stamp signature hybrid ed25519+lms-sha256-m32-h5 verify=ok
VANTHEOR install: verified digest=f3b8972d… files=9 match=yes
```

### 爻言（Yaoyan）

爻言是本项目自创的**白话中文**编程语言：写程序就像写文章，句号断句、冒号起块、`至此` 收块，
没有花括号、分号、圆括号和等号，也没有任何拉丁字母。关键字是话本里的白话词（`定`、`改`、
`言`、`倘若`、`但凡`、`立`、`问`…），句式全部自拟，不是任何既有语言的换皮。`crates/yaoyan`
的 `lexer`/`parser`/`compiler` 生成真实字节数组（1 字节操作码 + 小端操作数）的字节码，
`vm` 是栈式解释器，`abi` 定义 `SYS_OUT`、`SYS_TICKS`、`SYS_EXIT`、`SYS_READ`、
`SYS_ARG` 五项系统调用；内核通过 `Loader` 从 ramfs 解析 `取 「路径」 之 书 为 别名 。`，
在编译期链接模块并用 `外传` 交出值/做法。

语言表面（源码后缀 `.爻文`，产物后缀 `.爻码`）：

```text
立 阶乘 之 事 ， 需 数 ， 如此 办 ：
  倘若 数 不大于 一 ：
    答 以 一 。
  否则 ：
    答 以 数 乘 以 数 减 一 问 阶乘 。
  至此 。
办 毕 。

定 结果 为 以 十 问 阶乘 。
言 「阶乘 」 加 以 结果 问 转文 。
```

句式：`定 名字 为 表达式 。` 定义、`改 名字 为 表达式 。` 改值、`言 表达式 。` 说话、
`答 以 表达式 。` 回答、`倘若 … ： … 否则 ： … 至此 。` 分支、`但凡 条件 尚 立 ， 便 反复
如此 ： … 至此 。` 循环、`立 名字 之 事 ， 需 甲 、 乙 ， 如此 办 ： … 办 毕 。` 立一件事、
`试 ： … 倘若 失 以 因 ： … 至此 。` 接住运行期错误、`外传 立 …`/`外传 定 …`/`外传 物 …`
交出定义、`取 「路径」 之 书 为 别名 。` 取一本书来、`以 参数 问 做法` 请做法（无参数写
`问 做法`）、`别名 之 名字` 取书里或物里的东西。文字写在
`「」` 里，注释写在 `（…）` 里，整数用中文数字（`零 一 二 三 四 五 六 七 八 九 十 百 千
万 亿` 与 `负`），输出也用中文数字。

记录（物）：`物 点 有 横 、 纵 。` 在最外层声明一种物，`造 点 ， 横 三 ， 纵 四` 按声明
顺序造一个，`甲 之 横` 取字段，`改 甲 之 横 为 五 。` 改字段；物是共享值，交给做法修改后
调用方能看到新值，`言 甲` 打印成 `点〔横 五、纵 四〕`。字段名与顺序在造物时校验。写成
`外传 物 点 有 横 、 纵 。` 就把它交给别的书，别的书用 `造 形 之 点 ， 横 三 ， 纵 四` 来造，
字段校验照旧；没有 `外传` 的物只在本模块可见。

运行期错误：`试 ： … 倘若 失 以 因 ： … 至此 。` 里，正文任何一步失败（除零、越界、类型
不符、做法里冒上来的失败）都会把控制交到 `倘若 失` 那一段，并把原因包成错误值存进 `因`；
正文顺利走完就跳过这一段。`因` 就是普通的错误值，可以用 `是错`/`错因` 查看，条件里当作
不成立。没有 `试` 包住的失败仍然直接中止程序。

三值逻辑：值有整数、文本、清单、物、错误、`空` 和 `未定`。`未定` 既不是 `是` 也不是
`否`，`且`/`或`/`非` 按三值（Kleene）规则传播它，条件只在明确为 `是` 时成立，`未定`
走 `否则` 分支。**三进制与二进制的取舍**：机器层保持二进制——x86-64 没有三值硬件，
UTF-8（一个汉字 3 字节）、单字节操作码、64 位整数都是二进制的；需要“第三种答案”的是
白话本身（“不确定”“还没定”），所以三值放在语言层（`未定` 与三值逻辑），而不是机器层。
这既不虚构不存在的硬件，也让语言表达贴合中文。

位运算也写成词：`甲 位与 乙`、`位或`、`位异或`、`甲 左移 三`、`甲 右移 一`、`位非 甲`
（`非` 仍是逻辑非）。优先级从低到高为 `或 且 位或 位异或 位与 等于/不等于 比较 左移/右移
加减 乘除取余 一元`；移位量按 64 位字只取低六位，`右移` 保留符号位。字节缓冲用清单存放
`0` 到 `255`：`新建缓冲`、`追加字节`、`存字节`、`取字节项`、`缓冲转文`，`缓冲转文` 逐项
校验字节范围并要求整体构成合法 UTF-8。

16 个内建做法：`转文 此刻 退出 新建 添入 取出 改存 连串 长度 字节 截段 取字 认数 是数
读文 取参`。`新建/添入/取出/改存/连串` 操作可变清单，`长度/字节/截段/取字/认数/是数` 做
文本处理（`取字` 接受完整 Unicode 码点，拒绝代理区），`读文/取参` 通过系统调用读文件与取
命令行参数。缓冲另有 5 个内建做法：`新建缓冲 追加字节 取字节项 存字节 缓冲转文`；错误另有
3 个：`错误`（把一段文本包成错误值）、`是错`（问是不是错误）、`错因`（取出原因文本）。
内建做法共 24 个。语言名与既有语言无重名冲突（`洛书`、`文言`、`Yan`、`VNL`、`Vanta` 等均已核对占用）。

机器层：`以 地址 、 宽 问 读内存` / `以 地址 、 值 、 宽 问 写内存` 读写物理内存（宽
`一/二/四/八`），`以 口 、 宽 问 读端口` / `以 口 、 值 、 宽 问 写端口` 做端口 I/O（宽
`一/二/四`），`问 开中断` / `问 关中断` 控制可屏蔽中断，`以 描述符 问 装中断表` 装载 10 字节
中断表描述符，`问 停机` 让 CPU 停机等待中断。这些内建由宿主实现：内核在 ring 0 恒等映射物理
内存与设备寄存器，所以爻言程序读到的是真实寄存器与真实内存；宿主没有机器层时调用会报错，
不会假装成功。

**原生编译**：`yaoc 原生 源文件 [产物]` 把同一份字节码交给机器码后端（`crates/yaoyan/src/machine.rs`），
生成 x86-64 指令并写成 ELF64 映像（默认后缀 `.爻像`，`crates/yaoyan/src/elf.rs`）。映像按本机
引导器的约定链接在内核基址，可以直接当 KERNEL.ELF 启动。后端覆盖整数运算、比较、位运算、分支、
循环、做法调用（含递归）、模块全局量与上列机器层内建；文本、清单、物、错误值与 `未定` 走
`crates/yaoyan/src/runtime.rs` 的值运行时（`RuntimeAbi` 的 35 个 sysv64 槽位，装载期由
`bind_runtime` 回填地址），宿主测试里生成的机器码与字节码 VM 输出逐条一致。按当前边界，
`crates/yaoc` 的 `原生` 在 `Image::needs_runtime()` 为真时明确拒绝并报出调用点与常量数——ELF
映像尚未携带运行时，因此能独立启动的仍是纯整型程序。`python tools\vantheor.py test` 的
`boot-yaoyan-native` 场景即：爻言程序编译成机器码，经本机引导器加载并在 QEMU 里直接执行，串口
送出 `YY-NATIVE` 与循环累加的结果，再用调试退出端口结束虚拟机。

编译器 `yaoc`（`crates/yaoc`）的命令全部中文：`生成`/`运行`/`检查`/`反汇编`/`原生`/`自举`/`版本`。
`生成` 写出 `.爻码` 字节码容器（9 字节魔数 `爻言码`、版本 2、函数表/常量表/全局槽数/入口/
代码），`运行` 既可直接执行源码也可执行容器（按魔数判定），`反汇编` 反汇编源码或容器（助记
符、函数表、偏移全部中文或十进制），`原生` 写出 `.爻像` 机器码映像，`自举` 做三级自举验证。

**自举**：`lang/selfhost/compiler.爻文` 完全用爻言写成，包含词法分析器、递归下降语法分析器、
字节码生成器与容器编码器，不调用任何宿主实现。`yaoc 自举` 先用宿主 Rust 编译器编译它
（第一级），再用它编译自己（第二级），要求两轮产物逐字节相同（固定点成立），最后用它编译
`lang/examples/words.爻文` 并与宿主编译结果的运行输出逐行比对。实测：`固定点成立
字节=17115 函数=65 常量=142`（第一级代码 14232 字节），示例 7 行输出完全一致。

OS 集成：启动自检真实运行 `/apps/演示.爻文`（取 `/apps/数学库.爻文`，输出
`总计 十二 基数 四十`），把同一程序编码成容器再解码执行（`container bytes=399`），
运行 `/apps/读入.爻文` 验证 `读文`/`取参`（`read bytes=377` 与 `无参数`），并经真实输入
队列驱动终端 REPL/编辑器（键盘只有字母键，因此另设数字命令 `:3/:2/:4/:7`，中文命令
`：样例` 等同样可用）执行 `/apps/记录.爻文`（输出 `阶乘 一百二十`）。串口证据：
`VANTHEOR yaoyan: file lines=1 steps=107 status=0 container bytes=399 read bytes=377 repl runs=1 output="阶乘 一百二十" saved=250`。

### 爻言编辑器

桌面第 6 个 Dock 图标（`Y`）打开原生爻言编辑器：窗口里是真实的多行缓冲区、行号栏、
按编译器的词表着色、当前行高亮、块光标、自动缩进与 16 级撤销/重做。它固定加载
`/apps/演示.爻文`（首次打开时），并把同一个编译器与 VM（`crates/yaoyan`）接进窗口：

| 按键 | 动作 |
| --- | --- |
| `Ctrl+R` | 编译并运行整个缓冲区，输出写进状态栏下方的结果栏 |
| `Ctrl+K` | 只编译；出错时按编译器的行列号标红该行、把光标跳到那里，状态栏显示行号 |
| `Ctrl+S` | 经 VFS 写回当前文件，并立即回读比对 |
| `Ctrl+Z` / `Ctrl+Y` | 撤销 / 重做 |
| 方向键 / `Home` / `End` / `PgUp` / `PgDn` | 光标移动（按码点，一个汉字一步） |
| `Enter` / `Backspace` / `Delete` | 换行（复制当前缩进）/ 退格 / 前删 |

缓冲、光标、撤销环与着色分类在 `crates/editor`（`#![no_std]`，13 项宿主测试），
内核只负责把它接到窗口、VFS 与编译器上，所以编辑器不会和编译器对“什么算关键字”
产生分歧：着色调用的是 `vantheor_yaoyan::is_keyword` 与 `parse_number`。

启动自检用真实按键走完整条链路：Dock 打开 → `Ctrl+R` 运行样例（输出
`总计 十二 基数 四十`）→ 末尾 `Enter` 加 `zz` → `Ctrl+K` 报出第 10 行（新句子没有
`。`，编译器指向该句结束处）→ 三次 `Ctrl+Z` 回到 8 行原文 → `Ctrl+S` 写回 377 字节并
回读一致。串口证据：

```text
VANTHEOR editor: open=1 lines=8 runs=1 checks=1 errors=1 diagnostic_line=10 saves=1 bytes=377 readback=1 output="总计 十二 基数 四十"
VANTHEOR font: cjk glyphs=263 missing=0 table=408
```

中文显示不靠宿主字体：`tools/gen_cjk.py` 用 Noto Serif SC 14 px 把仓库里出现的
每个非 ASCII 字渲染成 14×14 单色点阵，写成受版本管理的 `kernel/src/gfx/cjk.rs`
（当前 408 字）。合成器按字符分派：ASCII 走 5×7 点阵，其余走该表；表里没有的字画
空心框而不是静默丢掉。启动自检会扫全部随附样例（263 个非 ASCII 字符），任一缺失即
拒绝继续启动，因此“字表过期”会在日志里变成失败而不是屏幕上的方框。

如实边界：没有 LSP、自动补全、重构、跳转定义、查找替换、多光标、鼠标文本选区与多文件
标签页；`Tab` 是全局窗口焦点快捷键，所以缩进用空格（编辑器自身插入 2 空格步进）；扫描码
键盘只产生 ASCII，编辑器里的中文源码仍只能从文件载入（终端已接拼音输入法，编辑器还没接）；
着色表上限每行 16 段；`/apps` 下的保存只进内存（该目录只由签名安装器写盘），要落盘请用 `/home`。
终端另有 `edit <路径>` 打开编辑器（ASCII 路径可直接键入），文件浏览器对 `.爻文` 的回车
也交给编辑器；但浏览器目前只列根目录，而 `/` 下没有 `.爻文`，所以这条关联分支已实现、
启动自检未覆盖。

如实边界：仅整数、文本、清单、字节缓冲、物（记录）、错误值、做法、分支、循环、位运算、
可捕获的运行期错误与编译期模块链接；无浮点、闭包、动态模块加载、GC 与标准库（标准库就是
24 个内建做法）。运行期错误默认直接中止程序，只有写进 `试` 的正文才能被接住（超过步数上限
与调用深度上限这两类不可捕获）；`试` 不参与算术，接住后得到的是错误值，而不是把程序状态
回滚。“看不出任何语言的影子”指的是**不借用形式**：没有借用关键字、括号、分号、
等号、英文助记符、ASCII 魔数与英文命令行；条件、循环、调用是计算本身，任何语言都要有，
这里只是用中文句子表达它们。终端键盘路径是扫描码 ASCII，因此 REPL 演示用数字命令载入中文
样例而不是键入中文；自举编译器只覆盖“自举子集”（不含 `外传`/`取`/`物`/`造`/`试`，无类型
检查与优化），但词表已扩到位运算词、缓冲内建与 `错误`/`是错`/`错因`，其产物与宿主编译器不
逐字节相同，一致性由“固定点”和“示例运行输出逐行比对”两项检查保证；它自己输出容器时用
十六进制数字（那是数据，不是语言语法）。内核、引导器与 ring 3 仍是 Rust，但原因已经不是“爻言
做不到”：指针就是整数地址，物理内存与 MMIO 由 `读内存/写内存` 直接读写，端口 I/O、中断开关、
中断表装载与停机都已就位，机器码与 ELF 映像也已经能由爻言程序生成、并由本机引导器在 QEMU 里
启动。缺的是把这些原语拼成完整内核的工程（页表管理、调度器、驱动、文件系统），以及让文字、
清单、物在没有宿主的裸机环境里可用的运行库：值运行时本身已经写好（`RuntimeAbi` 的 35 个槽位，
机器码直接调用，宿主测试与字节码 VM 逐条一致），但还没把它与分配器一起装进 ELF 映像，所以
`yaoc 原生` 目前对需要运行时的程序明确拒绝。在这些补齐之前，爻言能写出 ring 0 直接运行的批处理
程序与 MMIO 探针，但还不是一个能替换现有内核的完整实现。

## 构建与启动

构建需要 Python 3.10+、Rust 1.85+ 和 `x86_64-unknown-uefi`、`x86_64-unknown-none`。Rust 自带的 LLD 用于链接客体程序。宿主机单元测试还需要可用的宿主目标链接器。两个客体程序只依赖 Rust `core`、编译器内建组件与本仓库模块。[Rust UEFI 目标](https://doc.rust-lang.org/rustc/platform-support/unknown-uefi.html) [Rust 裸机 x86_64 目标](https://doc.rust-lang.org/rustc/platform-support/x86_64-unknown-none.html)

在仓库根目录执行。Windows 构建需要正常工作的 Rust 宿主链接器。

```powershell
python tools/vantheor.py build
python tools/vantheor.py release --version 0.1.0
python tools/vantheor.py vmware-test
```

`vmware-test` 使用 `VANTHEOR_VMWARE` 指定的 VMware Workstation 分别启动常规镜像与 `exception-probe` 镜像，核对 COM1 记录，然后关闭本次创建的虚拟机。常规镜像会额外启动两次：第二块 SATA 盘（8 MiB 空盘）被格式化为 Vantheor FS，第一次启动写入 `boots=1 slot=A pending=B`，第二次启动必须读出 `boots=2 slot=B` 且不得再次格式化，以证明状态真正跨重启持久化。每次执行会在 `build/VANTHEOR-OS-tests/`（或环境变量 `VANTHEOR_VMWARE_OUTPUT` 指定的目录）创建单独的测试目录，其中可查看串口输出、启动盘/数据盘与 VMware 配置。

新检出可使用自己的 Rust 工具链，并用 `rustup target add x86_64-unknown-uefi x86_64-unknown-none` 安装客体目标。宿主测试默认使用工具链的宿主目标，也可以通过 `VANTHEOR_HOST_TARGET` 指定。

首个启动里程碑使用的 QEMU 回归入口仍为 `python tools/vantheor.py run` 和 `python tools/vantheor.py test`。QEMU 与固件未自动发现时，可设置 `VANTHEOR_QEMU`、`VANTHEOR_OVMF_CODE` 和 `VANTHEOR_OVMF_VARS`。

构建产物位于 `build/`。`vantheor.img` 是 64 MiB 原始 GPT 磁盘镜像，其中的 FAT32 ESP 提供 `/EFI/BOOT/BOOTX64.EFI` 与 `/VANTHEOR/KERNEL.ELF`。同目录还可直接检查 `BOOTX64.EFI`、`KERNEL.ELF` 和测试串口日志。`release` 子命令在 `build/release/<version>/` 生成带 SHA-256 清单的可审计发行目录，并重新读取产物自校验。

## 工程文档

| 文档 | 内容 |
| --- | --- |
| [ARCHITECTURE.md](ARCHITECTURE.md) | 微内核、服务边界、内存、调度和图形设计 |
| [ROADMAP.md](ROADMAP.md) | 各阶段的当前状态与验收 |
| [TESTING.md](TESTING.md) | 测试矩阵、串口证据和复现信息 |
| [CHANGELOG.md](CHANGELOG.md) | 启动里程碑变更 |
| [CONTRIBUTING.md](CONTRIBUTING.md) | 模块研发、提交和底层代码约定 |
| [SECURITY.md](SECURITY.md) | 当前安全边界、威胁和后续设计 |
| [RELEASE.md](RELEASE.md) | 版本化发行、后量子混合签名清单与完整性校验 |
| [docs/](docs/README.md) | 启动 ABI、原生 ABI、存储、图形和兼容详细设计 |
| [VANTHEOR_AUDIT.md](VANTHEOR_AUDIT.md) | 全项目代码审计（逐模块状态、缺陷、测试覆盖与成熟度评分） |
| [VANTHEOR_GAP_ANALYSIS.md](VANTHEOR_GAP_ANALYSIS.md) | 现有能力与目标能力的差距及结构性阻塞 |
| [VANTHEOR_SECURITY_AUDIT.md](VANTHEOR_SECURITY_AUDIT.md) | 安全风险清单（SEC-01…）与修复验收 |
| [VANTHEOR_HARDWARE_MATRIX.md](VANTHEOR_HARDWARE_MATRIX.md) | 硬件支持与实机验证矩阵（当前仅 QEMU） |
| [VANTHEOR_ROADMAP.md](VANTHEOR_ROADMAP.md) | 里程碑级路线图与量化退出标准 |
| [VANTHEOR_TASKS.md](VANTHEOR_TASKS.md) | 可并行执行的工程任务单 |
| [VANTHEOR_ARCHITECTURE_DECISIONS.md](VANTHEOR_ARCHITECTURE_DECISIONS.md) | 关键架构决策记录（ADR） |

下一步：SATA 热插拔的实机验证（端口中断与重扫已落地）、套接字 API 的 `select`/UDP 扩展（阻塞 TCP 套接字已落地，DNS A 记录解析已落地，AAAA/PTR 仍未做）、桌面 GPU 加速（virgl 需补齐 3D 命令流与渲染）、HDA 流中断/音量控件与真实麦克风录音（采集 DMA 通路已落地，宿主只送静音）、电池/热区、恢复分区、更新包的差分传输与签名、用户态驱动框架、安全启动、实机硬件矩阵。
