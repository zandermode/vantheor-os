# Vantheor OS 变更记录

## v0.1.0-preview.3

- 改进鼠标与窗口拖拽，加入渐显桌面提示和悬停反馈。
- 系统浏览器与 Windows 端共用 DOM 实现，并扩展支持的 JavaScript 语法。Windows 端增加历史导航、常见图片、表单提交和会话 Cookie。
- Linux 兼容层可运行静态 musl 示例，新增虚拟硬件快照、软件 TPM 测试、OVMF Secure Boot 测试以及签名更新暂存和确认。

## v0.1.0-preview.2

- Windows x64 宿主浏览器加入 JavaScript 子集、地址输入和 GET 表单输入。内核浏览器与 Windows 宿主共用 HTML 解析和布局。
- 内置浏览器支持兼容的 TLS 1.3 HTTPS 页面，并更新 DNS 查询与网络适配逻辑。
- Mozilla 根证书数据通过 certifi 生成并按 MPL-2.0 分发，详细来源见 [第三方声明](THIRD_PARTY_NOTICES.md)。

## 2026-12-10 · 锁屏验证码不再走进死路（重试重印、Esc 返回、码阶段超时回退）

用户实操时卡在「输验证码」：`code=320931` 是提交密码那一刻的 TOTP，**只有 30 秒有效期**（`MFA_STEP_TICKS = 30 * 100`），人把码读出来再敲进去时早就过期了；而输错后 `submit_code` 只把 stage 留在 `STAGE_CODE`、既不重印新码也不回退，`tick()` 又在「已锁屏」时直接 `return false`，于是**没有任何路径能回到输密码那一步**——只能重启。

- `submit_code` 拒绝时重印当前步的码：`VANTHEOR login: code-retry user=admin step=… code=NNNNNN`，用户直接输新码即可，不必重输密码（与「只在提交密码后打印」的开发期边界一致）。
- `Esc`（扫描码 0x01）在码阶段回到密码阶段，提示语改为 `INVALID OR EXPIRED CODE - ESC FOR PASSWORD`。
- `tick()` 在锁屏且处于码阶段时开始计空闲：超过 `login timeout` 设定（默认 60 s）就退回密码阶段并返回 `true`（会话因此重绘一次）。
- 证据（扩展 `boot-login` 第二段）：`challenge` 之后故意输 `000000` → 断言出现 `code-retry user=admin` 并从中取出新码 → 用新码解锁成功；`PASS boot-login … lockout=3 mfa=1 code-retry=1 idle-lock=1`。
- 边界：码窗口仍是单步 30 秒（`verify` 接受当前步与下一步），没有「记住设备/延长挑战」；重印只发生在码被拒绝时，锁屏被丢下不管 30 秒内不会有新码。

## 2026-12-10 · 画面残留与鼠标跟手性：窗口内容裁剪、光标保存-恢复、指针采样提速、浏览器上 Dock

用户反馈：「还是一闪一闪的，而且鼠标太慢了，图形化界面呢，我的原生应用和浏览器编译器呢」。截图取证看到两类真实缺陷：

1. **窗口内容画到窗口外面**：`draw_terminal` 等绘制函数按固定行数（终端 10 行、文件列表 8 项、监视器若干行）铺内容，没有任何裁剪到窗口体，所以窗口被缩小（启动自检会把终端缩到 −40×−24）后，文字和底色溢出边框一大片。这些溢出像素不在任何窗口矩形里，拖动窗口时的脏区算不到它们，于是留在原处变成「幽灵条」——截图里终端下方的大块黑色、左上角残留的三个红绿灯方块都是这么来的。
   - 修复：`draw_window` 给窗口体（`body`）派生一个**裁剪到窗口体 ∩ 整帧脏区**的子画布 `body_canvas`，七种应用内容全部改画在它上面。`gfx: repaint` 的空转像素从 290048 降到同值但整帧周期 12.7M→10.3M，且不再有越界写。
2. **鼠标慢**：每次移动都要重画一遍「旧指针矩形 + 新指针矩形」的整个场景（每次 `repaint` 都是整棵窗口树的裁剪遍历，实测 3.26M 周期 ≈ 1 ms，一动鼠标就是两次）。
   - 修复：改用**保存-恢复式光标**（save-under）。`static BACKING` 记住精灵覆盖的 8×13 个扫描出像素（原样 32 位字，无需重新编码），移动时「把旧像素写回 → 读走新位置的场景像素 → 画箭头」，完全不遍历场景。
   - 度量：新增启动自检 `VANTHEOR gfx: cursor moved=1 cycles=363953 pixels=104 full_frame_cycles=3262856 ok=1`——**单次移动 364k 周期，是局部重绘的 1/9**（移动 6 px 的实测值；含 104 次非缓存 MMIO 读，这是 QEMU 帧缓冲读的真实代价）。同一份镜像在 VMware SVGA 下实测 `cycles=10001`（约 3 µs），因为 VMware 的帧缓冲读便宜约 36 倍。
   - 一致性：`paint()` 现在是「先恢复旧光标 → 合成场景（整帧或脏区）→ 抓取新位置像素 → 画箭头」，所以脏区重绘不会把箭头烤进保存的像素里；锁屏时不建立 backing（锁屏不画光标）。
3. **鼠标采样率 100→200 Hz**（`0xF3 0xC8`）：快速甩动不再被量化成几个报告，指针跟手性改善。**没有**加指针加速曲线——1 count 仍是 1 像素，长距离移动仍需多划几下；试过 1.5 倍增益与 8 counts/mm，会让 QEMU 的 `pointer_sweep`（按 1:1 推算落点）偏移，`boot-browser` 立刻失败，因此撤回；另外**不要在这段 PS/2 初始化里多加命令对**：每条命令的 ACK 是最后统一 drain 的，多加一对 `0xD4` + 数据会让 8042 失去同步，实测直接导致 `boot-browser` 的 SYN 握手 `connect reason=read-timeout`（A/B 可复现）。
4. **浏览器上 Dock**：Dock 从 6 格扩到 7 格（`DOCK_ICONS=7`，宽度按格数算，6 格仍是原来的 344 px），新增 `B` 图标（`Kind::Browser`），点击即打开 `about:home` 浏览器窗口并同步标题。至此**七种原生应用都能从桌面直接打开**：T 终端、F 文件、M 监视器、S 设置、I 安装器、Y 爻言编辑器/编译器、B 浏览器。

验证：`boot-release` 全 PASS（`gfx: repaint` 校验和仍相等、`wm: snap` / `wm: controls` / `apps: session` 不变）；`boot-pointer-frames` 仍 `moves=20 frames=3`；全量 44 场景 PASS。

边界（这一轮没做）：仍然**没有双缓冲、没有垂直同步**——整帧合成（开合窗口、打字、切主题、拖动窗口的脏区）依旧直写帧缓冲，所以大范围重绘时仍可能看到一道撕裂线；拖动窗口时脏区是「旧窗口 ∪ 新窗口（外扩 16 px）」，没有按像素合并。光标的保存-恢复假设「场景在下一帧之前不变」，因此任何场景重绘都必须经 `gfx::paint`/`repaint`（当前所有重绘路径都满足）。

## 2026-12-10 · 窗口边缘吸附（左半/右半/最大化瓷砖）

- 新增能力：拖动标题栏到屏幕**左/右边缘**松手，窗口占据工作区的左半或右半；拖到**顶部**松手则铺满工作区。判定带只有 8 px（`wm::SNAP_MARGIN`），普通拖动只是移动窗口，不会误触发。
- 实现：`wm::drag_to` 在每次移动时把指针所在的边缘区记进 `Drag::snap`（松手前离开边缘就取消，所以「拖出去再拖回来」不会留下半屏窗口）；`wm::end_drag` 按 `work_area()` 计算目标矩形、应用并打印 `VANTHEOR wm: snap window=… kind=left|right|max x=… y=… width=… height=…`。
- 恢复语义：吸附前把浮动矩形存进 `restore[]` 并把窗口标记为最大化，因此**点一次绿灯**（或再次双击最大化）就能回到原来的尺寸，和真桌面一致；吸附后的窗口不会被缩放带误抓（`begin_resize` 跳过最大化窗口）。
- 与脏矩形重绘的关系：松手是 `Button` 事件，属于 `Change::Scene`，所以吸附走一次整屏合成，不需要额外拼脏区。
- 证据：启动自检在测量读数之后追加一次「拖 Files 标题栏到左边界并松手」的手势，串口得到 `VANTHEOR wm: snap window=1 kind=left x=8 y=40 width=952 height=1080`（1920×1200 下工作区为 1904×1080，左半 952 宽）。`tools/vantheor.py` 新增 marker `VANTHEOR wm: snap ` 与三条断言：`kind=left`、`width == (screen_width - 2x)/2 ±2`、`y >= 32` 且 `y + height <= screen_height`。手势跑完后立刻 `toggle_maximize` 复原，启动后的桌面布局与之前一致（`boot-release` 仍 `apps: session windows=6 … window drag moves=3 delta=24,18`）。
- 边界：只有左/右/上三个方向，没有四角四分之一瓷砖、没有吸附预览轮廓、没有多显示器边缘；拖动过程中不做实时预览（松手才应用）；吸附不影响窗口最小尺寸约束（工作区小于 2×MIN_WIDTH 时两半仍按工作区均分）。

## 2026-12-10 · 闪烁收尾：指针移动与锁屏不再整屏重绘（脏矩形）

- 现象（用户反馈）：上一轮之后画面仍「一闪一闪」，锁屏时尤其明显；用户只看到几段横向蓝色渐变带，没有任何锁屏文字——那是「壁纸画完了、内容还没画」的中间帧被显示出来。
- 根因一（锁屏）：`kernel/src/apps.rs` 的 `handle_event` 在锁屏分支里对**每个**事件都调用 `gfx::render()`，包括鼠标移动。锁屏根本不画指针，于是一份纯属浪费的整屏合成以鼠标报告频率（约 100 Hz）反复写帧缓冲，一次合成十几毫秒，屏幕就在新旧内容之间撕裂。
- 根因二（桌面）：只要本批有输入就整屏重绘，而指针精灵和拖动窗口都靠鼠标报告驱动，因此鼠标一动手就开始连续整屏重绘。
- 修复一：锁屏分支只在 `Event::Key` 时重绘一次（遮罩字段与提示才需要更新），指针/按钮事件返回 `Change::None`，一个像素都不动。
- 修复二：`apps::pump` 现在返回 `Batch { events, scene, pointer }`，`handle_event` 返回它到底改了什么（`Change::{None,Pointer,Scene}`）。`kernel/src/session.rs` 据此分流：`scene` 才整屏 `gfx::render()`；只有指针移动时用脏矩形——先在 `wm` 里累积窗口改动（新增 `wm::add_damage`/`damage_window`/`take_damage`，`drag_to`/`resize_to` 记录「旧矩形 ∪ 新矩形」并外扩 16 px 覆盖阴影与焦点光晕），再调 `gfx::repaint(damage)` 与新增的 `gfx::repaint_pointer()`。
- `gfx::repaint_pointer()`：桌面没有独立光标层，精灵是画进场景里的，所以移动必须同时恢复**旧位置**的像素——`static POINTER_AT` 记录精灵上次画在哪里，先重绘旧矩形（8×13，含 1 px 余量）再重绘新矩形；`paint()` 在锁屏早退处把该记录清成 `None`。
- 顺带修掉的浪费：`pump` 里 `files.refresh()`（会走一遍根目录 VFS 列举）原来每批都跑，现在只在 `scene` 批跑；`browser::hover`/`unhover` 改为返回「高亮真的变了没」，鼠标在页面上划过时不再触发重绘，只有高亮切换才把浏览器窗口矩形记为脏区。
- 证据（A/B 对照，新用例 `boot-pointer-frames`）：键入 `free` → 连发 20 次 `mouse_move 6 4` → 键入 `ls`，两条 `VANTHEOR session: command=…` 的 `frames=` 差值：**旧路径 23 帧**（20 次移动各一帧 + `ls` 的 3 个按键）、**新路径 3 帧**（只剩按键）。`PASS boot-pointer-frames … moves=20 frames=3`。全量回归 44 个场景全部 PASS，`boot-login` 仍 `lockout=3 mfa=1 idle-lock=1`（锁屏按键照旧重绘、解锁流程不受影响），启动自检里局部重绘与整屏重绘的校验和仍相等。
- 边界：仍无双缓冲、无垂直同步、无像素级脏矩形合并——拖动窗口时重绘的是「旧窗口 ∪ 新窗口（外扩 16 px）」，指针和窗口矩形重叠时会多画一点；浏览器滚动/高亮按整个窗口矩形重绘；第一次进入桌面、切换主题、开合窗口仍是一次整屏合成（这些是真正的场景变化）。

## 2026-12-10 · 桌面「疯狂跳动」修复：不再每轮整屏重绘

- 现象：进桌面后画面持续抖动/撕裂，监视器里的帧计数飞快增长（实测已到 55351 帧），鼠标一动输入队列就丢事件（`dropped_events=97 events=55`），整机像在空转。
- 根因：`kernel/src/session.rs` 把**累计**处理事件数 `events` 当成「本帧有输入」，`if events > 0 { gfx::render() }` 于是第一次输入之后**每一轮循环都整屏重绘**。会话线程空闲时在 `sti; hlt` 上等中断，而 100 Hz 的调度器 tick 正好把它叫醒——每秒一百次全屏重绘直接写进帧缓冲，既没有双缓冲也没有垂直同步，画面就撕裂、抖动，CPU 也被吃满。
- 修复：`let handled = apps::pump()…; events += handled; let mut repaint = handled > 0;`，只有**本批**真有输入（或锁屏计时到点）才重绘一次。
- 同时修掉输入丢事件：`kernel/src/input.rs` 原来先压指针事件、队列一满就 `return`，按钮按下/抬起会被整条丢掉，窗口管理器于是永远停在拖动状态、窗口跟着鼠标乱跑。现在按钮事件先入队，队列满时淘汰最旧的一条**指针移动**（位置本来就会被下一次报告覆盖）：新增 `Queue::push_keep_state`，保证改变状态的事件不丢、位置只保留最新的。
- 证据：新增临时用例 `idle-frames`（键入 `ls` → 空转 4 秒 → 再键入 `ls`），两条 `VANTHEOR session: command="ls"` 的 `frames=` 为 3 → 6，增量 3 正好是第二次的 2 个字母 + 回车，即**空转期间 0 帧**；修复前同样 4 秒会多出约 400 帧。
- 边界：一批输入仍对应一次整屏重绘（`gfx::repaint(area)` 的局部重绘只用于启动自检），鼠标高频拖动时一帧十几毫秒，指针会有可见延迟；仍无双缓冲/垂直同步，也没有脏矩形合成。

## 2026-12-10 · 主动 TCP 重传修正（`boot-browser` 的取页失败）

- 现象：`boot-browser` 的 `http://10.0.2.2:PORT/` 取页在 `stage=connect` 报 `read-timeout`，宿主测试服务器同时 `accept` 超时并记录 `b'error timed out'`——即「连接建立了两边却都收不到数据」。同一镜像在同一会话内连续复现，把上一轮（`msi-v5`）的镜像用同一测试跑也**同样失败**，因此不是本轮线程改动的回归。
- 根因：`stream_connect_to` 每次重试都推进 `snd_nxt` 再发 SYN，于是三次 SYN 携带三个不同序号。对端（slirp）为第一次 SYN 建了宿主侧连接并被 `accept` 取走，而后续 SYN 又被当成新连接、数据的序号落在**第二条**连接上——宿主的 `accept` 拿到的是空连接，客机的读端等的是另一条流，双方各自超时。
- 修正：SYN 重传复用第一次的序号（`let syn = connection.snd_nxt` 提到循环外，握手成功后 `snd_nxt = syn + 1`），迟到的 SYN-ACK 也能被后续尝试认领。这同时修好了一个真实 TCP 错误：重传的 SYN 必须携带原序号。
- 证据：修正后 `boot-browser` 连续两次 `PASS boot-browser … net_body=296 refusal=connect-timeout`（`refusal` 是刻意连 `10.0.2.2:1` 的负例，仍按预期 `connect-timeout`）。

## 2026-12-10 · Linux 兼容层 v5：`clone` 用户线程 + 真正阻塞的 `futex`

- 之前的状态：`kernel/src/linux.rs` 的 `futex` 是桩（`FUTEX_WAIT` 直接返回 `EAGAIN`、`FUTEX_WAKE` 恒返回 0），`clone` 落到 `ENOSYS`，`gettid` 不存在，`set_tid_address` 是一个全局地址——单线程程序看不出问题，但任何用到线程的程序都会拿到错误答案。
- 新增 `crates/uthread`（10 条宿主机单元测试）：线程表本身（tid、状态、恢复帧、线程指针、待清零的 tid 字）与轮转顺序。`spawn` 分配 tid 与可运行槽；`wait` 把线程移出轮转、`wake` 按地址只唤醒该地址上的等待者并如实返回唤醒了几个；`exit` 返回下一个可运行线程（没有则 `None`）；`exit_all` 对应 `exit_group`；`take_clear_tid` 保证一个 tid 字只被清一次。测试覆盖满表拒绝、唤醒计数上限、跳过着已阻塞线程的轮转、无效索引。
- 切换机制（关键设计）：兼容程序仍只占**一个内核线程**，用户线程在 `syscall` 边界协作切换。`SyscallFrame` 现在额外保存 `rbx`/`rbp`/`r12`–`r15`——这是本轮实际踩到的缺陷：第一版只保存了系统调用 ABI 的寄存器，结果被唤醒的线程带着另一个线程的 `r14` 继续跑，在主线程 `while READY != 4` 的循环里以 `cr2=0x0` 缺页（`rip=0x8000001493`）。加上 6 个被调用者保存寄存器后，切换 = "把当前帧存进表、把目标帧装进帧、写 `IA32_FS_BASE`、`sysret`"，被阻塞线程的 Rust 栈帧直接作废，内核栈不做线程栈使用。
- `kernel/src/linux.rs`：`SYS_CLONE` 只接受 `CLONE_VM|CLONE_THREAD`（无 `CLONE_VM` 即 fork，本层没有第二个地址空间，返回 `EINVAL` 而不是半复制）；校验子栈在兼容窗口内且 16 字节对齐；`CLONE_PARENT_SETTID`/`CLONE_CHILD_SETTID` 真写 tid 字、`CLONE_CHILD_CLEARTID` 与 `set_tid_address` 记录到**该线程**、`CLONE_SETTLS` 写入该线程的线程指针（未设置则继承父线程）。`SYS_GETTID` 返回当前线程 tid；`SYS_SCHED_YIELD` 交出处理器；`SYS_EXIT` 只退当前线程（最后一个才结束进程），`SYS_EXIT_GROUP` 清掉所有注册的 tid 字再结束。`FUTEX_WAIT` 先重读字面值（不等即 `EAGAIN`）、相等才阻塞并切走；`FUTEX_WAKE` 唤醒并返回个数；`FUTEX_PRIVATE_FLAG` 与不支持的 op 分别处理。
- 边界（写进实现而不是藏起来）：**没有其它可运行线程的 `FUTEX_WAIT` 不死锁**——真实 Linux 会永久阻塞，这里返回 `EDEADLK` 并打印 `VANTHEOR linux: futex wait refused address=… runnable=0`，因为让整机挂死比说清边界更糟。
- 夹具 `kernel/userland/linux_smoke.rs`：`brk` 扩堆 8 页（4 页线程栈 + 4 页线程局部块），用 `global_asm!` 的 `vtd_thread_clone` 走原始 `clone`（`r10` 传子 tid 字），子线程回到同一指令后 `rax=0`、`rsp` 为父线程给的栈，随后进入 `vtd_worker_entry`：经 `arch_prctl(ARCH_GET_FS)` 读回自己的线程指针定位槽位（同时证明 `%fs` 是每线程的）、写读 `%fs:0x10` 标记、做 1000 次原子自增、`set_tid_address` 必须是自己的 tid、在 `GATE` 上真阻塞；主线程用 `sched_yield` 等四个 worker 就位、`FUTEX_WAKE` 一次唤醒 4 个、再在 `FINISHED` 上阻塞直到 4 个都退出，最后核对计数 4000、四个线程局部块各自的标记、四个 tid 字已清零、`gettid=1`/`getpid=1`、以及过期期望值返回 `EAGAIN`。
- 证据（`build/boot-release.serial.log`，QEMU）：`VANTHEOR linux: threads counter=4000 workers=4 futex=ok tls=ok tid=ok`（用户态自己打印）、`VANTHEOR linux: threads clones=4 exits=5 switches=10 tid_words=5 futex_waits=5 futex_wakes=5 futex_deadlocks=0 live=0 waiting=0 limit=16`（内核记账：4 次 clone、5 次退出含主线程、10 次切换、5 个 tid 字被清、5 次真阻塞、5 次唤醒、无死锁、结束时无存活/等待线程）。同一次启动的 `compat verified syscalls=110 exit=0 mmap=0x8000040000 …` 证明原有证据未被破坏。
- `tools/vantheor.py`：`BOOT_MESSAGES` 增 `VANTHEOR linux: threads clones=`；新增两条断言（`clones≥3`、`tid_words≥clones`、`futex_waits≥1`、`futex_wakes≥1`、`futex_deadlocks=0`、`live=0`、`waiting=0`、`limit≥2`，以及用户态 `counter=4000`、`workers=4`）；`host_tests` 增 `-p vantheor-uthread`。
- 边界：线程**不并行**（单核协作，只在 `syscall` 边界切换，用户态死循环的线程会独占处理器）；不支持 `clone` 的 fork 语义、`CLONE_NEW*`、`CLONE_VFORK`；`FUTEX_WAIT_BITSET`/`FUTEX_REQUEUE`/`FUTEX_CMP_REQUEUE`/超时/`FUTEX_CLOCK_REALTIME` 均 `ENOSYS`；无优先级、无 CPU 亲和、无线程组信号投递（信号仍全进程共享，投给正在运行的线程）；描述符表全进程共用（视作隐含 `CLONE_FILES`）；无 pthread/TLS 析构与 `__thread` 运行时；进程退出状态取第一个退出线程的码；线程栈上限由 `MAX_THREADS=16` 与堆上限共同决定。

## 2026-12-10 · 中断路由 v1：PCI MSI 能力（VMware EFI 下 SATA 完成中断真正送达）

- 现象与根因：VMware 的 EFI 固件不写 PCI 配置空间的中断线寄存器（AHCI 控制器 `0x3c` 读回 `0x000001ff`，`line=0xff`、`pin=1`），旧代码只能落到「按槽位/引脚猜 GSI」的 legacy swizzle，猜出 GSI 16 并把它写进 I/O APIC。诊断行证明控制器本身已经在断言：`ghc=0x80000002`（`AE`+`IE` 均置位）、`is=0x00000001`、`pxis=0x00000001`，但 `irqs=0`、`is=0x0`——HBA 的中断从未过到 CPU，因为那条线不是控制器真正连的那条。
- 新增 `crates/hw-abi/src/msi.rs`：`parse()` 按 32/64 位布局解出能力结构（控制字、消息地址、消息数据、`data_offset`、`mask_offset`），`message_address()`（`0xfee00000 | apic_id << 12`）、`message_data()`（固定投递 = 向量号）、`enabling_control()`（置使能位、清 MME，因为本内核只给一个向量）。5 条宿主机单元测试覆盖宽/窄布局、掩码偏移、外来与截断结构、地址/数据编码与 MME 清除。
- `kernel/src/hw/pci.rs`：`Device::capability(id)` 遍历能力链（状态寄存器 bit 4 判定、指针按 4 字节对齐、`< 0x40` 即终止以免走回头部、上限 16 项）；`Device::enable_msi(vector, destination)` 读回整段能力结构后**按设备自己的布局**写地址/数据、清零 per-vector 掩码、置使能位，再逐项回读校验（使能位、地址、数据三次读回不一致即报错），最后写 PCI 命令寄存器 bit 10 关闭 INTx——一个已经在发消息的功能不许再拉线，否则会落到没人拥有的路由上。
- `kernel/src/hw/ahci.rs`：`route_interrupt` 现在按固件留下的证据分流：`line` 在 `1..=23` 时仍走 `route_pci`（QEMU 的 `line=10` 走 ISA 覆盖表，路径与证据都不变）；`line` 未分配（`0`/`0xff`）时先试 MSI，只有设备没有 MSI 能力才退回 swizzle 并用自检如实报告 `absent`。`IoRoute` 增 `msi`/`msi_address`/`msi_data`，`irq_selftest` 在消息模式下改成打印消息地址与数据而不是虚构的 `line`/`gsi`。
- `kernel/src/hw/ioapic.rs`：PCI INTx 的两个分支（`line` 落在 16–23 与 swizzle 兜底）改成 level + active-low。PCI INTx# 按规范就是电平触发的低有效信号，原先按高有效编程；QEMU 走的是 ISA 覆盖分支，不受影响。
- `kernel/src/hw/mod.rs`：MSI 路由打印独立一行 `ahci irq mode=msi line=255 pin=1 vector=47 address=0x00fee00000 data=0x002f ports=30 status=ready`，INTx 行保持原格式。
- 证据（VMware EFI，1 vCPU / 2 块 SATA 盘）：`VANTHEOR hw: ahci irq mode=msi line=255 pin=1 vector=47 address=0x00fee00000 data=0x002f ports=30 status=ready`、`VANTHEOR hw: ahci irq test vector=47 mode=msi address=0x00fee00000 data=0x002f port=0 irqs=1 pxie=0x400041 is=0x1 pxis=0x1 events=0 status=ok`。同一镜像在 QEMU 下仍是 `ahci irq line=10 pin=1 gsi=10 vector=47 ports=6 status=ready`、`ahci irq test vector=47 line=10 gsi=10 port=2 irqs=1 ... status=ok`。
- 边界：只实现 MSI，**没有 MSI-X**（表与向量池未做），没有 MME 多向量分配；能力链仍用 CF8/CFC，未接 MCFG/ECAM；只有 AHCI 使用消息中断，e1000/NVMe/xHCI 仍各自轮询或走 INTx；per-vector 掩码寄存器只清零未回读；消息路由只在 VMware EFI 与 QEMU 两个虚拟平台验证，无实机证据。

## 2026-12-10 · Linux 兼容层 v4：内核内建动态链接器（共享库 + PIE + 静态 TLS）

- 新增夹具 `kernel/userland/linux_dyn_lib.rs`（共享对象 `libvn.so`）与 `kernel/userland/linux_dyn_main.rs`（`ET_DYN` 可执行文件），二者都是**真实工具链产物**：rustc 编出 ELF 目标文件后由 rust-lld `-shared`（带 `-soname`）与 `-pie --no-dynamic-linker` 链接，因此 `.dynsym`/`.dynstr`/`.hash`/`.rela.dyn`/`.rela.plt`/`PT_TLS` 全部由链接器生成，没有手写桩。
- `crates/linux-abi`：新增 `parse_dynamic()`（`PT_DYNAMIC` 标签表、`PT_TLS` 模板、`DT_HASH` 取动态符号数、`.dynsym`/`.dynstr` 读取、`find_export`、`.rela.dyn`+`.rela.plt` 迭代、`vaddr → 文件偏移` 映射）与 `R_X86_64_{64,GLOB_DAT,JUMP_SLOT,RELATIVE,TPOFF64}` 常量；`parse()` 现在允许共享对象（`ET_DYN` 且 `e_entry == 0`），但仍要求可执行文件入口落在已映射段内。新增 2 个宿主机单元测试（`parses_dynamic_tables`、`accepts_shared_object_without_entry`）。
- `kernel/src/linux.rs`：静态冒烟程序之后新增第二阶段 `run_dynamic()`。加载器把两个模块的 `PT_LOAD` 段拷进各自的 16 KiB 内核缓冲区，**先重定位再建用户页**（用户态永远看不到半重定位的镜像）：`DT_NEEDED` 必须等于被加载库的 `DT_SONAME`；`R_X86_64_RELATIVE` 用模块基址加 addend，`GLOB_DAT`/`JUMP_SLOT`/`R_X86_64_64` 先在自身 `.dynsym` 查定义、否则跨模块按名解析，`TPOFF64` 写成相对线程指针的有符号偏移；每次写入前检查 `r_offset + 8` 落在缓冲区内，越界即启动失败而不是写坏内核数据。`PT_TLS` 汇总成一个以线程指针结尾的静态块（variant II：偏移为负），`.tdata` 真实拷入、`.tbss` 保持清零；线程控制块页里写入 `%fs:0`/`%fs:16` 自指针，`IA32_FS_BASE` 在进入 ring 3 前指向该页，退出后清零。
- 布局：可执行文件 `USER_BASE+0x10000`、共享对象 `USER_BASE+0x80000`、TLS 块页 `+0x1a000`、TCB 页（线程指针）`+0x1b000`、栈顶 `+0x1e000`；两模块页数合计必须 ≤12 页，重叠即报错。
- 证据（`build/boot-release.serial.log`）：`VANTHEOR linux: dyn loaded entry=0x80000114b0 modules=2 pages=10 relocations=11 relative=1 glob_dat=7 jump_slot=1 absolute=0 tpoff=2 tls=24 tls_offset=-24`、`VANTHEOR linux: dyn main reached its entry through the loader`、`VANTHEOR linux: dyn modules=2 relocations=11 relative=1 glob_dat=7 jump_slot=1 tpoff=2 tls=24 value=0x1122334455667788 syscalls=2 exit=0`。程序自身的出口条件覆盖：PLT 调用返回值、`lib_dispatch` 经模块内指针表、`LIB_STATE` 数据导入与自增、`vn_tls_read()` 经 `%fs:0` 读到 `.tdata` 魔数、`vn_tls_read_zero()` 读到 0；任何一项不对即以 1 退出。
- `kernel/src/release.rs` / `kernel/build.rs`：两个新工件的 SHA-256 进入同一份 Ed25519+LMS 签名清单（`dyn`/`dynlib`），启动时逐个复算。
- `tools/vantheor.py`：`BOOT_MESSAGES` 增 `dyn loaded entry=`、`dyn modules=`；新增两条断言（2 个模块、≥8 页、`tls_offset<0`、`tls≥8`、五类重定位均非零、TLS 魔数 `0x1122334455667788`、`exit=0`）。
- 边界：**没有用户态 `ld.so`/`glibc`**，只支持单个 `DT_NEEDED`（正好一个内嵌库）、无 `DT_NEEDED` 递归解析；不执行 `DT_INIT`/`DT_INIT_ARRAY`/`DT_FINI_ARRAY`；不实现 `R_X86_64_IRELATIVE`/`COPY`/`TLS_GD`（不实现 `__tls_get_addr`）；`PT_GNU_RELRO` 未强制（`.got` 与 `.data.rel.ro` 同页，页粒度无法只读化）；无符号版本、`DT_RPATH`、`dlopen`/`dlsym`（`LoadLibrary` 式运行时加载仍只有 Win32 shim）；只有构建期内嵌的这 2 个模块，未测外部 libc 二进制。

## 2026-12-10 · 测试工具：浏览器截图改为「页面区域连续两帧一致」判定

- `tools/vantheor.py`：`browser_test` 的 `capture()` 原先要求页面区域出现 ≥300 个 `#e6edf5` 文本像素才认定帧已画完。`about:style`/`about:layout` 的文字主要是 `#f0a35e`/`#38bdf8`/`#e7c07b`，这个判据永远不会满足，于是循环取满 16 次后保留最后一次转储——而 HMP screendump 可能正好读到半帧（窗口体已填、页面还没画），于是 `boot-browser` 偶发报 `heading=0 header=0 cell=0 pre=0`。
- 判据改为：页面区域内连续两次转储逐字节一致，且页面里非背景色 `#070b10` 的像素 ≥300。半帧不会再被接受，且不再假设文字颜色。复跑 `browser_test`：`layout_px=4411 net_px=4028`，PASS。
- 该失败与 Win32 消息循环改动无关（同一镜像下 `boot-browser` 复跑即通过）；这是截图判定的老缺陷，被启动耗时变化暴露。

## 2026-12-10 · Win32：真实窗口对象与消息循环（窗口过程在 ring 3 真被调用）

- `kernel/src/windows.rs`：`RegisterClassExA` 记录 `WNDCLASSEXA.lpfnWndProc`（偏移 8）与 `lpszClassName`（偏移 64），过程地址必须落在镜像可执行节内（`TEXT_START`/`TEXT_END`），否则拒绝注册；`CreateWindowExA` 现在按类名匹配注册类、读取 `x`/`y`/`cx`/`cy` 并给每个窗口分配自己的客户端像素面（`SURFACES[slot]`，上限 256×144，超出即失败而不是静默缩小），窗口对象含句柄、类名、标题、几何、可见性、窗口过程；线程消息队列 16 槽（FIFO，`PostMessageA` 满即失败），`CreateWindowExA` 排 `WM_CREATE`，`ShowWindow` 排 `WM_SHOWWINDOW`/`WM_SIZE`/`WM_PAINT`，`DestroyWindow` 排 `WM_DESTROY`（销毁后的窗口仍能收到这条消息，与 `DestroyWindow` 真实时序一致）；`GetMessageA`/`PeekMessageA` 按 hwnd 与消息区间过滤并把 48 字节 `MSG`（hwnd/message/wParam/lParam/time/pt）写回用户缓冲；`BeginPaint` 返回窗口自己的 DC 并填 `PAINTSTRUCT`，`TextOutA` 只画进该 DC 对应的客户端面并按客户区裁剪，`EndPaint` 对该窗口客户区算像素数与 FNV 校验和；`TranslateMessage` 返回 0（无键盘消息源），`DefWindowProcA` 处理 `WM_CLOSE`（转 `DestroyWindow`）并计数。
- `kernel/src/windows.rs`：`DispatchMessageA` 真的在 ring 3 调用窗口过程。内核把当前门控帧拷进 `DISPATCH_FRAME`，在程序自己的栈上压入返回地址（预留 32 字节 shadow space、保持 16 字节对齐），构造回调帧 `iretq` 到 `lpfnWndProc`；过程 `ret` 落到注入的 `int 0x3f; ret` 返回桩，`handle_callback` 取 RAX 作为 `LRESULT` 写回被挂起的帧并恢复它，于是原来的 `DispatchMessageA` 带着该返回值返回。嵌套分发被拒绝（只有一份挂起帧）。
- `kernel/src/arch/trap.rs` / `arch/mod.rs`：新增 `WIN32_CALLBACK_VECTOR=0x3f` 与 DPL 3 门、`frame_stack_pointer`/`copy_frame`/`user_callback_frame` 三个帧助手。选择 0x3f 是因为 0x42 已被 ACPI SCI 占用。
- `kernel/userland/windows_smoke.rs`：导入 16 → 23（新增 `RegisterClassExA`、`PostMessageA`、`PeekMessageA`、`GetMessageA`、`TranslateMessage`、`DispatchMessageA`、`DefWindowProcA`），`.nvaidata` 的 ILT/IAT 各扩到 24 项（偏移注释同步为 ILT `0x30`、IAT `0xf0`、DLL 名 `0x1b0`）；程序改为标准 Win32 形态：注册类 → 创建两个窗口（200×100 与 160×90）→ 显示 → `PostMessageA` 两条自定义消息 → `while (GetMessageA(..) > 0) { TranslateMessage; DispatchMessageA }` → `DestroyWindow` 两个 → `PeekMessageA(PM_REMOVE)` 抽干 `WM_DESTROY`。**没有任何直接调用窗口过程的地方**，`WM_CREATE`/`WM_PAINT`/`WM_DESTROY`/自定义消息全部由内核队列经 `DispatchMessageA` 送达。
- `kernel/build.rs`：`IMPORT_NAMES` 同步 23 项。
- `tools/vantheor.py`：`BOOT_MESSAGES` 增加 `window class=` 与 `messages windows=`；`windows_gdi` 改为 `findall` 并断言两个窗口、每个客户区非空、像素总数 ≥10；新增 `messages windows=… posted=… dispatched=… paints=… defproc=…` 断言（≥2 窗口、≥10 条投递、≥10 次分发、≥2 次绘制、≥4 次默认过程）。
- 证据（`build/boot-release.serial.log`）：`window class=VantheorCompat proc=0x80000010a0 status=registered`、`window handle=0x4000 class=VantheorCompat title=Win32 GDI at=10,10 size=200x100 status=created`、`window handle=0x4001 … size=160x90 status=created`、`gdi window=0x4000 surface=200x100 pixels=201 checksum=0x7388017329deeaf8 status=painted`、`gdi window=0x4001 surface=160x90 pixels=201 checksum=0x70202f8318fe4598 status=painted`、`window handle=0x4000 … status=destroyed`、`messages windows=2 posted=12 dispatched=12 paints=2 defproc=4 status=ok`、`compat verified imports=23 calls=69 exit=0`。
- 边界：`GetMessageA` 不阻塞——兼容层还没有把输入设备接到窗口（队列空即返回 0，与收到 `WM_QUIT` 同义），真实 Win32 程序会睡眠等消息；`TranslateMessage` 恒返回 0（无虚拟键消息源）；没有 `SendMessageA`、无菜单/对话框/控件、无每线程多队列与 `PostThreadMessageA`；窗口仍画进自己的客户端面，**没有进入 VANTHEOR 桌面合成器**（Win32 窗口不出现在 `wm` 的窗口表里）；无 NT 对象/同步、SEH、DLL 重定位、Direct3D 与音频；只有构建期内嵌程序，无第三方 Windows 二进制。

## 2026-12-10 · Linux 兼容层 v3：命名 Unix 套接字、11 个 `/proc`、4 个 epoll 实例

- `kernel/src/linux.rs`：新增 `FD_SOCKET` 状态机（`FREE`/`BOUND`/`LISTENING`/`CONNECTED`）、4 条路径名端点表（`/` 最长 32 B）与 `alloc_pair`；实现 `socket`/`bind`/`listen`/`connect`/`accept`，重复 `bind` 返回 `EADDRINUSE(-98)`、未注册路径的 `connect` 返回 `ECONNREFUSED(-111)`、无排队连接时 `accept` 返回 `EAGAIN`。`epoll` 由单实例改为 `EPOLL_INSTANCES=4` 个独立表，`fd` 新增 `epoll` 索引；`/proc` 从 5 个扩展到 11 个（新增 `version`、`self/stat`、`interrupts`、`filesystems`、`mounts`、`uptime`）。`close` 现在按 `FD_UNIX`/`FD_SOCKET`/`FD_EPOLL` 三类分别释放端点、路径名与实例，避免句柄泄漏。
- `crates/linux-abi`：新增 `SYS_SOCKET=41`、`SYS_CONNECT=42`、`SYS_ACCEPT=43`、`SYS_BIND=49`、`SYS_LISTEN=50` 与 `EADDRINUSE`/`ECONNREFUSED`。
- `kernel/userland/linux_smoke.rs`：新增命名套接字往返（客户端 `write` 9 B → 服务端 `read` 逐字节比对 → 反向 10 B）、重复 `bind` 负向用例、第二个 epoll 实例、`/proc/version` 读取；调用次数 48 → 69。
- 证据：`VANTHEOR linux: compat services proc_opens=3 proc_bytes=… proc_files=11 unix_bytes=… unix_binds=1 unix_connects=1 unix_accepts=1 epoll_events=1 epoll_instances=4 signals delivered=1 returns=1 handler=0x…`、`VANTHEOR linux: compat verified syscalls=69 exit=0`。
- 边界：仍无 `socket(AF_INET)` 绑定、无命名套接字的跨进程阻塞等待（同一进程内配对）、无 `unlink` 路径回收。

## 2026-12-10 · 离线 LMS 签名助手

- 新增 `crates/pqsign/src/bin/lms_sign.rs` 与 `[[bin]] required-features=["signer"]`：`vantheor-lms-sign sign|verify`，从 32 字节种子派生 LMS 密钥对、签清单并**先自验再落盘**，输出 `sha256`/`public`/`keyid`/签名 hex；`verify` 用同一份 `crates/pqsign` 验签代码。
- `tools/keys/offline_sign.py`：新增 `lms-sign`/`lms-verify` 子命令，自动定位 `target/release/vantheor-lms-sign[.exe]`，避免在签名站重写 RFC 8554。
- 宿主实测：签名 13 B 清单 → `status=ok`；把清单改一行 → `status=invalid`（退出码 1）。
- 边界：单密钥 32 个叶（`H=5`），签名器仍每次从叶 0 开始，状态化防重放与叶号持久化未做。

## 2026-12-10 · virgl SUBMIT_3D 真实提交与拒绝证据

- `kernel/src/hw/virtio_gpu.rs`：在 3D 上下文存活期间用 `CMD_SUBMIT_3D`（0x0207）提交最小合法命令流（`len=4, ccmd=0` 的 `VIRGL_CCMD_NOP`），并把宿主答复写进串口：`VANTHEOR gpu: virgl submit3d bytes=4 accepted=0 response=0x1205 reason=state-objects`。
- QEMU 日志同时记录 `virtio_gpu_virgl_process_cmd: ctrl 0x207, error 0x1205`（`VIRTIO_GPU_RESP_ERR_INVALID_PARAMETER`）。
- `tools/vantheor.py` 的 `gpu_gl_test` 断言该行存在。**不声明任何 3D 渲染能力**：virglrenderer 仍要求 Mesa 级状态对象，NOP 流被拒绝；只有将来补齐 rasterizer/framebuffer/shader 状态后，`accepted=1` 才可能出现。

## 2026-12-10 · 发行安全：吊销表与离线签名

- `kernel/build.rs`：用根密钥签发两份吊销表（生产表为空，自检表写入本次签名者 key id），并以 `VANTHEOR_REVOCATIONS*` 环境变量注入。
- `kernel/src/release.rs`：新增 `revocation_state`，在证书链之后用 `verify_lms(root, list, sig)` 验签、解析 `keyid=<hex>` 并与签名者 key id 比对；生产表命中即拒绝启动，自检表必须命中，日志 `VANTHEOR release: revocation entries=0 verify=ok self_test=rejected`。
- 新增 `tools/keys/offline_sign.py`：仅凭种子与清单离线产出/校验 Ed25519 签名，签名文件记录 sha256、公钥与「LMS 半由 pqsign 产出」的边界；宿主实测签名 29 B 清单、验签通过、改动一个字节后 `InvalidSignature`。
- 边界：无 HSM/TPM 封装（本机无 `swtpm`）、LMS 半无离线脚本、Secure Boot 未启用（OVMF secure 固件只带微软 db，未做自定义密钥库）、无恢复分区与网络更新。

## 2026-12-10 · Win32：DLL 加载、注册表与窗口/GDI

- `kernel/build.rs`：导入描述符改由扫描 `.nvaidata` 中的名字字符串定位，新增导入不必再手改偏移；shim DLL 更名 `VANTHEORC.dll`，导出 16 个入口。
- `kernel/src/windows.rs`：`LoadLibraryA`（识别 `vantheorc/kernel32/user32/gdi32/advapi32`）、`GetProcAddress`（返回对应 `int 0x41` stub 地址）、8 槽内存注册表（REG_SZ/REG_DWORD 的 open/set/query/close）、`CreateWindowExA`/`ShowWindow`/`BeginPaint`/`TextOutA`/`EndPaint`/`DestroyWindow`（128×48 离屏 BGR 面，内核 5×7 字体，FNV 校验和）。
- `kernel/src/arch/trap.rs`：新增 `win32_stack_address`，第五个及以后的 Microsoft x64 参数从 `[rsp+0x28]` 读取（32 字节 shadow space 之后）。
- `kernel/userland/windows_smoke.rs`：16 个导入、19 次调用，覆盖库解析后经函数指针调用 `TextOutA`、注册表写入/读回、窗口创建与 GDI 绘制。
- 证据：`library name=user32.dll handle=0x1000 status=ok`、`registry key=Software\Vantheor handle=0x2000 status=ok`、`window class=VantheorCompat title=Win32 GDI handle=1 status=created`、`gdi surface=128x48 pixels=45 checksum=0x2fc34b741f85f42c status=painted`、`compat verified imports=16 calls=19 exit=0`、`compat services registry opens=1 set=1 queried=6 surface=0x2fc34b741f85f42c`。
- 边界：单一 shim DLL；注册表不落卷、无子键枚举/权限；窗口是离屏 BSS 面而非桌面合成器，无消息队列/输入事件/窗口过程；无 NT 原生接口、SEH 与 DLL 重定位。

## 2026-12-10 · Linux 兼容层：/proc、Unix 套接字、epoll 与真实信号投递

- `kernel/src/linux.rs`：新增 16 槽描述符表与 `open`/`close`/`read`/`lseek`，虚拟 `/proc` 文件（cpuinfo、self/status、self/maps、self/cmdline、meminfo）；`socketpair(AF_UNIX, SOCK_STREAM)` 双向字节队列；`epoll_create1`/`epoll_ctl`/`epoll_wait` 返回 packed `struct epoll_event`；`rt_sigaction` 记录 `SIGUSR1` 处理函数、`kill` 置待决位、返回帧被改成先执行处理函数、`ret` 落到可执行 trampoline 页（`mov eax,15; syscall; ud2`）触发 `rt_sigreturn` 恢复上下文。
- 修复 syscall 返回桩只恢复 rax/rcx/r11 的问题：现在恢复 rdi/rsi/rdx/r10/r8/r9，信号处理函数才能收到 `rdi=信号号`。
- `crates/linux-abi`：补 `SYS_OPEN/CLOSE/LSEEK/SOCKETPAIR/KILL/EPOLL_*`、`SYS_RT_SIGRETURN`、`AF_UNIX/SOCK_STREAM/SEEK_SET/SIGUSR1/EPOLLIN/EPOLL_CTL_ADD/EPOLL_EVENT_BYTES`、`ESPIPE`。
- `kernel/userland/linux_smoke.rs`：扩到 48 次调用——读两个 `/proc` 文件、`lseek` 回绕、Unix 双向各 9 字节、epoll 就绪事件带 data 标记、信号处理函数写回信号号。
- 证据：`VANTHEOR linux: compat services proc_opens=2 proc_bytes=160 unix_bytes=58 epoll_events=1 signals delivered=1 returns=1 handler=0x8000000c00`、`VANTHEOR linux: compat verified syscalls=48 exit=0 ...`、`VANTHEOR linux: signal handler entered`。
- 边界：`/proc` 只有 5 个静态文件；Unix 套接字只有 `socketpair`；epoll 单实例 8 项、只报可读、TSC 限时；信号只有 `SIGUSR1`、无屏蔽/排队；仍无用户线程（`clone`）与动态链接/共享库。

## 2026-12-10 · HDA 采集通路

- `kernel/src/hw/hda.rs`：新增采集转换器/插孔发现（widget 类型 0x1、插孔能力位 4）、采集格式与 `SET_CHANNEL_STREAMID`（标签 2）配置、输入流描述符 `0x80` 的两项 BDL 与 `SDnCTL.RUN` 采集轮询；缓冲区非零字节统计后写 `VANTHEOR hda: capture adc=… pin=… format=… tag=2 bytes=… lpib=… status=… nonzero=… host_input=samples|silence`，没有输入流/ADC 或 BDL 未消费时写 `status=unavailable reason=…`，不伪造样本。
- `tools/vantheor.py`：`qemu_command` 新增 `hda_backend`（`wav`/`none` 等）；`hda_test` 拆出 `_hda_boot`，先以 `wav` 验证播放与 WAV 波形、并接受「wav 后端无输入」的采集不可用证据，再以 `none` 后端单独启动 `boot-hda-capture`，要求输入描述符排空、`host_input=silence` 且 `nonzero=0`。
- 证据：`PASS boot-hda-capture -> build/boot-hda-capture.serial.log adc=4 pin=5 bytes=16000 lpib=8256 host_input=silence`；`PASS boot-hda ... peak=8000 samples=2026 transitions=20`。
- 边界：单流单标签、轮询无流中断、无音量/静音 verb；`wav` 后端无输入能力，`none` 后端只送静音，因此没有真实麦克风样本。

## 2026-12-10 · 阻塞套接字 API

- 新增 `kernel/src/socket.rs`：8 槽描述符表（`Free/Open/Bound/Listen/Connected`）、4 槽帧收件箱、`open`/`bind`/`listen`/`accept`/`connect`/`send`/`recv`/`close` 与 `status`，每个操作都写一条 `VANTHEOR socket:` 串口证据行；终端命令 `socket ...` 直接驱动该表。
- `kernel/src/hw/e1000.rs`：新增 `socket_accept`（等 SYN → 回 SYN-ACK → 校验 ACK 序号，随末次 ACK 到达的首批数据也收下）与 `socket_connect`；`StreamTcp` 补 `send_bytes`/`recv_bytes`/`shutdown`/`peer`/`totals`；`service()` 把不属于演示端点的 TCP 帧交给 `socket::deliver`，阻塞路径自己排空会话队列，因此中断先到的帧不会丢。
- 修复 `StreamTcp::fill`：FIN 与末尾数据同段时先收数据再关流，不再把最后一段静默吞掉（`socket recv` 曾因此返回 0 字节）。
- `kernel/src/apps.rs`/`kernel/src/main.rs`：注册 `socket` 模块并接上终端命令分派。
- `tools/vantheor.py`：`qemu_command` 新增 `host_forward_guest`（默认 2323）；新增 `socket_test` 并加入 `run_tests`——宿主经转发端口连 guest 2325，guest `accept` 后回读 14 B 并回写 12 B；guest 再主动连宿主 2324，发送 16 B、回读 16 B，宿主逐字节核对两个方向。
- 证据：`PASS boot-socket -> build/boot-socket.serial.log`；串口 `VANTHEOR socket: op=accept fd=1 listener=0 port=2325 peer=10.0.2.2:<port> status=ok`、`op=recv fd=1 bytes=14 status=ok`、`op=close fd=1 sent=12 received=14 status=ok`、`op=connect fd=1 local=<port> peer=10.0.2.2:2324 status=ok`、`op=status fds=… inbox=… dropped=…`；`boot-net` 回归照旧 PASS。
- 边界：单线程阻塞、描述符固定 8 槽、一次一个阻塞调用；无 `select`/`poll`/非阻塞、无监听队列（只接受第一个 SYN）、无套接字选项与 UDP/IPv6 套接字；收件箱 4 帧且只在会话线程消费。

## 2026-12-10 · NVMe 控制器、命名空间与以 NVMe 承载数据卷

- 新增 `kernel/src/hw/nvme.rs`：按 class 0x01/0x08 选中控制器，映射 BAR0（寄存器窗口 + 0x1000 起的门铃窗口），置配置空间的内存空间与总线主控位；`CC.EN=0` 并等 `CSTS.RDY=0` 后，写入 AQA/ASQ/ACQ（SQ/CQ 各一页 4 KiB 对齐静态内存）再以 `CSS=NVM`、`MPS=4 KiB`、`IOSQES=6`、`IOCQES=4` 使能并等 `RDY=1`，读到 `CSTS.CFS` 时报明确错误。
- 命令路径：admin 队列实现 IDENTIFY（CNS=1 控制器数据、CNS=2 活动命名空间列表、CNS=0 每命名空间）、`SET FEATURES`（FID=7 队列数，按完成 DW0 校验实际分配）、`CREATE I/O COMPLETION QUEUE` 与 `CREATE I/O SUBMISSION QUEUE`（qid=1、物理连续、轮询）；数据路径实现 READ(0x02)/WRITE(0x01)/FLUSH(0x00)。提交项写好后 `mfence` 再环门铃，完成项按 DW3 的「低半 CID + 位 16 相位 + 31:17 状态」轮询并校验 CID，收尾写 CQ 头门铃、回绕时翻转相位。
- 几何解析：`NSZE`×逻辑块折算成 512 B 扇区，`FLBAS` 选中 `LBAF`（低半元数据、上半以 2 为底的块大小，`0x0009_0000` 即 512 B）；逻辑块 512 B 时按整扇区直读，更大逻辑块时整块读后切窗、写时先读回再改，越界与不整除在入口拒绝，不支持的块大小只报告不认领。
- `kernel/src/hw/mod.rs`：新增 `pub mod nvme`、`NVME` 控制器槽与 `nvme_controller()`，PCI 枚举保留首个 class 0x01/0x08 功能并走 `drivers::begin/finish("nvme")`；启动打印 `VANTHEOR hw: nvme bar=… version=… mqes=… nn=… serial/model/firmware`、每命名空间 `id/sectors/lba`、`queues admin=… io=… iopairs=…`、探测读 `io nsid=… lba=0 … status=ok` 与 `irq mode=polled`。
- `kernel/src/persist.rs`：把设备抽成 `Device{Ahci,Nvme}` 统一实现 `BlockDevice`，挂载优先 NVMe 命名空间、否则退回 AHCI；格式化/状态/写失败行都带 `source=nvme|ahci`，AHCI 的 task-file 细节只在 AHCI 失败时打印。
- `kernel/src/drivers/mod.rs` / `kernel/build.rs`：注册已签名的 `nvme` v1（优先级 95、`caps=mmio,dma`、不声明中断），签名清单同步加入 `("nvme", 1)`；`nvme-unsigned` 仍是常驻反例，清单变为 `declared=12 signed=11 rejected=1`。
- `tools/vantheor.py`：`qemu_command` 新增 `nvme` 参数（数据盘改挂 `-device nvme,drive=vhdata,serial=vantheor`）；新增 `nvme_test`（8 MiB 空白命名空间、两次启动：第一次 `save nvme nvme-value`，第二次 `cat nvme` 回读，并断言 IDENTIFY/容量、`source=nvme`、不重复格式化）并加入 `run_tests`；`drivers_test` 的清单与汇总数字同步为 `declared=12 signed=11`、`registered=11 signed=11`。
- 证据：`PASS boot-nvme -> build/boot-nvme-2.serial.log namespace=1 sectors=16384 lba=512 source=nvme`；启动日志 `nvme namespace id=1 sectors=16384 lba=512 status=ok`、`queues admin=16 io=16 iopairs=64`、`io nsid=1 lba=0 bytes=512 sector0=0x00000000 status=ok`、`persist: formatted seq=2 sectors=16384 source=nvme`，第二次启动 `state boots=2 … source=nvme` 且 `cat nvme` 得到 `nvme-value`。
- 边界：一个 I/O 队列对、单命令在飞、轮询完成（无 MSI/MSI-X）；无命名空间管理、元数据、SGL 与单命令 64 KiB 以上传输；无多控制器聚合与实机验证。

## 2026-12-09 · 浏览器：`<pre>`、等宽列表格与 `<style>` 样式表

- `crates/browser/src/lib.rs`：新增 `Block::Preformatted`——`<pre>` 内文本逐字节保留空白与换行（只解码实体，`finish` 不裁尾随空格），排版给 8 px 左槽并让 run 携带 `EMPHASIS_CODE`，因此列表用代码样式绘制。新增 `Block::TableRow`——`<tr>` 成为行节点，`<td>`/`<th>` 以 `\t` 分隔写入同一节点、表头字符带粗体位；排版按 `MAX_TABLE_COLUMNS=4` 等分列宽、每列独立换行、行高取最高单元格，第 5 个及以后单元并入最后一列。新增 `parse_sheet`/`declare_for`/`sheet_declaration`——解析内联 `<style>` 的元素选择器（`h1`/`h2`/`p`/`li`/`pre`/`tr`/`td`/`th`/`hr` 与 `*`），规则按源码顺序合并，块自身的 `style` 属性覆盖；新增 `parse_with_sources` 让 `<link rel="stylesheet" href>` 在调用方提供的样式资产里找同一语法，找不到就忽略；`<script>` 体不再被当作正文排版。
- `kernel/src/browser.rs`：新增内置页 `about:layout`（`<link>` 指向编入镜像的 `/media/site.css`，`<style>` 给标题、表头、单元格上色，一个三行 `<pre>`，一张三行两列表格）；新增 `SITE_CSS`/`SHEETS` 两个样式资产；自检统计并打印 `pre=… table_rows=… table_cells=… sheets=…`，不达标即断言失败；首页说明文字改为实际边界（仍缺联网样式表、脚本与网络图片）。
- `tools/vantheor.py`：`browser_test` 新增 `browse about:layout` 与截图步骤；自检正则加入四个新字段，断言 `pre_bytes>=20`、`table_rows>=3`、`table_cells>=6`、`sheets>=4`；对 `layout.ppm` 页区逐像素统计 `#f0a35e`/`#38bdf8`/`#e6edf3`/`#f7b267` 四种样式颜色。
- 证据：`PASS boot-browser -> build/boot-browser.serial.log pages=6 nodes=39 lines=101 links=3 missing=0 images=2 colours=8 rules=4 layout_px=4411 …`；串口 `VANTHEOR browser: pages=6 … glyphs=1604 missing=0 … colours=8 coloured=12 … inputs=1 pre=29 table_rows=3 table_cells=6 sheets=6 parsed=0 layout=ok`；标题色 1575 px、表头色 950 px、表体色 816 px、`<pre>` 1070 px；宿主 `vantheor-browser` 45 项单测全过（新增 8 项）。
- 边界：`<pre>` 长行按空格/单词换行；表格无 `colspan`/`rowspan`/边框/列宽声明；`<style>`/`<link>` 必须出现在被作用元素之前，`<link>` 只解析编进镜像的样式资产、不联网；没有 class/id/后代/属性选择器与 `@` 规则；`<script>` 不执行，也没有 DOM/事件模型。
- 回归：全量 `python tools\vantheor.py test --timeout 60` 共 41 行 PASS（宿主单测 + selfhost 固定点 + 40 条 QEMU 场景），退出码 0，日志 `build/regression.log`。

## 2026-12-09 · 日常可用性：复制/删除、管道与重定向、时钟与电源

- 新增 `kernel/src/pipeline.rs`：终端行含 `|` 或 `>` 时改走管道。`>>` 先匹配（追加）、再匹配 `>`（覆盖），重定向目标按 `cat` 的约定解析（绝对路径原样、裸名在 `/home`）；每个阶段经 `vantheor_shellcmd::resolve` 规范化，阶段内支持 `echo`/`cat`/`grep`/`wc`/`ls`/`pwd`，第一段无标准输入、后续段吃上一段输出；单管道/单重定向上限 1024 B，超限报错而不是截断。
- `kernel/src/apps.rs`：终端新增 `cp`/`mv`/`rm`/`clock`/`battery`；`cp`/`mv` 经 VFS 读写（`mv` 在目标写成功后才删源），`rm` 走新的 `fs::remove_persistent`；`clock` 打印 `CLOCK UTC=HH:MM:SS SOURCE=CMOS`，`battery` 打印 `BATTERY ABSENT|PRESENT SOURCE=ac|battery PERCENT=UNKNOWN`；管道执行后向串口打印 `VANTHEOR shell: pipeline stages=… bytes=… redirect=… append=… status=ok`。Files 窗口新增 `C` 复制选中文件到 `/home/<name>.copy`、`D` 删除选中文件，两者各打印 `VANTHEOR files: copy/delete …` 行；启动自检新增探针文件的复制/删除与回读。
- `kernel/src/fs.rs`：新增 `remove_persistent`，同时从 ramfs 与镜像目录（`/apps`、`/home`）对应的数据卷删除；签名目录不会被运行时删除。
- `kernel/src/persist.rs`：新增 `volume_remove`，调用 `vantheor_fs::remove_file` 并提交元数据块，所以删除能跨重启保持。
- `kernel/src/hw/acpi.rs`：新增 `has_battery`，在 DSDT 字节流里找 `PNP0C0A` 的 packed EisaId（`41 d0 0c 0a`，小端）或字符串字面量，只回答设备存在性，不求值 `_STA`/`_BIF`/`_BST`。
- `kernel/src/hw/power.rs`：新增 `set_battery`/`battery_present`/`source_name`；`hw/mod.rs` 在 ACPI 探测后打印 `VANTHEOR power: battery present=… source=… percent=unknown`。
- `kernel/src/hw/rtc.rs`：新增 `now_hms` 与 `hour_minute`——CMOS 启动读数加 100 Hz tick 折算成当前 UTC 时分秒，供面板与 `clock` 命令共用。
- `kernel/src/gfx/mod.rs`：面板时钟从占位 `12:00` 改为真实 UTC 时分（`panel_clock`），并在时钟左侧绘制电源来源药丸（`panel_source`）；`main` 打印 `VANTHEOR desktop: panel clock=HH:MM source=… battery=… percent=unknown`。
- `tools/vantheor.py`：`type_keys` 支持 `>`/`<`/`|`（`shift-dot`/`shift-comma`/`shift-backslash`）；新增 `daily_test` 并注册到全量回归，按真实按键执行 `save`/`cp`/`rm`/两次重定向/两条管道/`battery`/`clock`。
- `bootloader/src/main.rs`：内核引导栈从 64 KiB 提升到 128 KiB。全量回归暴露 `boot-volume` 第二次启动在挂载已有数据卷时于栈上触发 #PF（`rsp == cr2`）；挂载路径同时保留 `Image` 解码副本、提交缓冲与静态存储移交，峰值越过 64 KiB。提升后该场景恢复 PASS。
- 证据：`PASS boot-daily -> build/boot-daily.serial.log copy=1 delete=1 redirect=2 pipe=2 clock=1 battery=1`；启动自检 `VANTHEOR apps: files copy_bytes=7 delete=1 readback=1`、`VANTHEOR power: battery present=0 source=ac percent=unknown`、`VANTHEOR desktop: panel clock=17:43 source=AC battery=0 percent=unknown`。
- 边界：管道无引号/转义/变量/子 shell/`2>&1`，`grep` 只做子串匹配；`cp`/`mv` 不保留元数据、不复制目录；`rm` 无回收站与递归；QEMU 无电池模型、内核无 AML 解释器，因此只能证明「无电池时如实报 absent」，有电池时电量为 unknown；面板时钟随重绘更新，无秒针与 NTP。

## 2026-12-09 · 会话与账户：锁屏、口令 + 一次性码、锁定与空闲超时

- 新增 `kernel/src/login.rs`：锁屏状态机持有独立的 `vantheor_account::Users`（不复用启动自检那张会故意失败/锁定/登出的账户表），口令阶段累计 `MAX_FAILURES=3` 次失败后本次启动内拒绝再试；通过口令后进入一次性码阶段，`totp` 码接受当前与上一步并拒绝重放，挑战窗口 60 s、步长 30 s；`lock(reason)`、`tick(now)`（100 Hz 空闲计时）、`activity()`、`set_timeout(seconds)`、`type`/`backspace`/`submit_password`/`submit_code`、`stage`/`message`/`masked`/`code_digits`/`user`。
- `kernel/src/gfx/mod.rs`：`paint` 在锁屏时改画全屏 `draw_lock` 面板（阶段标题、掩码输入、提示与锁定说明），不再绘制桌面。
- `kernel/src/apps.rs`：终端新增 `lock`（立即锁屏）与 `login [timeout N]`（查询/设置空闲秒数，0 关闭）；锁屏期间会话把每个按键先交给锁屏状态机，指针与窗口键盘路径不接收；`main` 在 `account::boot_check` 之后调用 `login::init`（从 `crate::entropy` 取盐与 MFA 密钥）。
- `kernel/src/session.rs`：会话循环按 tick 调 `login::tick`，空闲到期时锁屏并打印 `VANTHEOR session: locked reason=idle`；解锁成功后打印 `VANTHEOR session: login ok user=admin mfa=1` 并继续派发输入。
- `tools/vantheor.py`：新增 `login_test`（两次启动）：第一次连续三次错误口令断言 `deny failures=1/2` 与 `lockout failures=3`；第二次正确口令后从串口读回 `code=NNNNNN` 并逐键输入，断言 `login ok user=admin mfa=1`、桌面继续执行 `uptime`，最后 `login timeout 2` 证明空闲自锁。
- 证据：`PASS boot-login -> build/boot-login-2.serial.log lockout=3 mfa=1 idle-lock=1`。
- 边界：开机不强制登录（桌面先进入会话，锁屏由命令、空闲或 API 抬起，没有「启动必须先认证」策略开关）；只有一个 `admin` 账户，开发口令写死；无账户管理/改密/切换会话、失败计数不持久化；开发构建在正确口令后把一次性码打到串口（生产构建必须带外下发，这是该打印的唯一理由）；空闲计时基于调度 tick，不是硬件看门狗。

## 2026-12-09 · 窗口管理：边缘缩放、可拖滚动条、Alt+Tab

- `kernel/src/wm.rs`：新增 `Resize` 手势与 `begin_resize`/`resize_to`/`resizing`/`end_resize`；在顶窗内侧 5 px 边缘带起拖，被按边跟随指针、对面边固定，最小 240×160，最大化窗口跳过；`focused_kind` 供 Alt+Tab 证据行使用。
- `kernel/src/browser.rs`：新增 `Scrollbar`/`scrollbar`（与合成器同一轨道与滑块几何）、`scrollbar_press`/`scrollbar_drag`/`scrollbar_release`，把滑块拖动映射为滚动偏移。
- `kernel/src/gfx/mod.rs`：无改动（滚动条绘制沿用，拖动手势读同一几何）。
- `kernel/src/input.rs`：跟踪 Alt（扫描码 0x38），`Event::Key` 增加 `alt` 字段；`kernel/src/hw/xhci.rs` 与脚本化输入同步补 `alt: false`。
- `kernel/src/apps.rs`：指针移动顺序为「缩放 → 拖动 → 滚动条拖动 → 悬停」，按下顺序为「Dock → 交通灯 → 滚动条 → 边缘缩放 → 标题栏拖动 → 点击」，释放时结束缩放并记录 `resize_steps`/`resize_from`/`resize_to`/`scroll_drags`；启动自检新增右下角缩放与滚动条拖动，并发送一次 Alt+Tab。
- `kernel/src/main.rs`：断言缩放步数 3、位移 −40/−24、滚动手势 ≥1，并打印 `VANTHEOR apps: window resize …`、`VANTHEOR browser: scrollbar drags=…`。
- 证据：`PASS boot-browser`；`VANTHEOR apps: window resize steps=3 from=640,360 to=600,336`、`VANTHEOR browser: scrollbar drags=3`、`VANTHEOR wm: focus ring window=VANTHEOR TERMINAL alt=1`。
- 边界：无边角缩放手柄提示、最大化态不能缩放；滚动条只属于浏览器；Alt+Tab 是环形切换，无 MRU/缩略图；无吸附/平铺/多工作区。

## 2026-12-09 · 可写持久化：主题与强调色落盘、启动恢复、自检隔离

- 新增 `kernel/src/settings.rs`：数据卷上的 `/home/settings` 以 `theme=light|dark`、`accent=N` 两行保存外观设置；`init` 在卷挂载后读回并应用到 `gfx` 与 `apps::set_accent_index`，打印 `VANTHEOR settings: loaded theme=… accent=… bytes=… path=/home/settings`；`persist` 把当前值写回并打印 `VANTHEOR settings: saved … reason=… status=ok`。断电恢复沿用 Vantheor FS 的双元数据块（`commit` 写另一块并递增序号，挂载取最大有效序号）。
- `kernel/src/apps.rs`：`theme` 命令、新 `accent` 命令、Settings 窗口的 `T` 与 Enter 都保存设置；强调色索引改为 `ACCENT_INDEX` 原子（渲染与设置写入共用，避免在持有状态锁时再次加锁）；`settings_snapshot` 读原子，所以终端改色后 Settings 窗口立即一致。启动自检 `apps::session` 强制从暗色开始、在其开始与结束恢复加载的主题/强调色，并在自检期间用 `SESSION_TEST` 抑制落盘。
- `kernel/src/main.rs`：启动时调用 `settings::init`；强调色重绘探针保存并恢复加载值，且在 `compose::verify` 之后再恢复，避免改变合成器自检期望的场景校验和。
- `kernel/src/gfx/mod.rs`：新增 `theme_is_light` 与 `set_theme`。
- `tools/vantheor.py`：新增 `persistence_test`（两次启动共享同一 8 MiB 数据盘）：第一次 `theme`、`accent`、`save note persistent-value`、`bookmark add about:memory`；第二次断言 `settings: loaded theme=light accent=1 bytes=21`、`bookmarks loaded=1 bytes=13`、`bookmark list` 回复 `BOOKMARKS 1`、`cat note` 回复 `persistent-value` 且会话行 `theme=LIGHT`。
- 证据：`PASS boot-persistence … settings=theme:light,accent:1 file=/home/note bookmark=about:memory`；单场景连跑 `boot-browser`、`boot-browser-input`、`boot-persistence` 均 PASS。
- 边界：设置文件整文件重写（非跨文件事务），只有主题与强调色两个键；书签只有 URL；单文件上限 16 KiB，卷满时返回错误。

## 2026-12-09 · 浏览器表单与地址栏：`<input>`、真实按键提交、书签落盘

- `crates/browser/src/lib.rs`：新增 `Block::Input`、`MAX_INPUTS=4`、`INPUT_HEIGHT=22`、`INPUT_MAX_WIDTH=260`。`<input name="q" action="about:search">` 解析为块级节点：字段名写进节点文本范围，提交目标经独立的 NUL 分隔表 intern（`Node::action` + `Document::action(slot)`），`Document::input_node(ordinal)`/`input_count()` 按排版顺序取字段；`Layout` 新增 `inputs` 矩形表与 `input(index)`/`input_at(x,y)`，输入框在排版中占 22 px 高、最宽 260 px，并参与块间距。
- `kernel/src/browser.rs`：焦点模型为「页面 / 地址栏 / 第 n 个输入框」，地址栏与每个字段各有 96 字节定长缓冲（`Field`），输入不重排页面。新增 `focus_address`（Ctrl+L：清空并聚焦）、`focus_at`（按页坐标命中输入框）、`type_byte`/`backspace`/`escape`、`submit`：地址栏提交走 `open_url`；输入框把 `<name>=<value>` 追加到 `action`（值百分号编码）后以 GET 打开，因此 `about:search?q=` 成为页面地址。`about:search` 与 `about:bookmarks` 由运行时页面生成（1600 字节静态缓冲 + HTML 转义）。
- 历史栈由「页号数组」改为 `HistoryEntry { address, kind, index }`：后退/前进能重放内建页、抓取页、搜索页与书签页；链接点击统一走 `open_url`，所以页面里的 `http://` 链接现在也会抓取。
- 书签：`/home/bookmarks` 每行一个 URL，`bookmarks_init` 在卷挂载后读回并打印 `VANTHEOR browser: bookmarks loaded=N bytes=M`；`bookmark_add`/`bookmark_remove` 整表重写回卷；`bookmark add URL`/`bookmark list`/`bookmark remove N` 三条命令，`list` 逐条打印 `VANTHEOR bookmark: index=… url=…` 并回复 `BOOKMARKS N`。
- `kernel/src/gfx/mod.rs`：地址栏获得焦点时边框换成强调色并绘制光标；页内输入框绘制底色、边框（焦点态强调色）、已输入文本与光标。
- `kernel/src/apps.rs`：浏览器键盘路径重排——滚动键始终可用，Ctrl+L 聚焦地址栏，Esc 退出编辑，Enter 提交，Backspace 先编辑焦点字段、无编辑时才后退，其余可打印键进入焦点字段；`browse click` 命中输入框时回复 `BROWSE CLICK INPUT=n` 并把键盘交给浏览器窗口；`report_browser` 新增 `VANTHEOR browser: input index=… rect=… name=… action=…` 行；指针点击地址栏聚焦地址栏、点击输入框聚焦字段、点击其它位置才跟随链接。
- `tools/vantheor.py`：新增 `browser_input_test`（两次启动共享同一数据卷）：第一次启动 `browse about:search`、读输入框矩形、`browse click` 命中、真实按键输入 `vantheor` 并回车（`submit kind=input url=about:search?q=vantheor`）、`bookmark add about:security`、`browse about:home` 后 `sendkey ctrl-l` + 真实按键输入 `about:security` + 回车（`submit kind=address url=about:security`）；第二次启动断言 `bookmarks loaded=1 bytes=15`、`bookmark list` 回复 `BOOKMARKS 1` 并列出该 URL。`browser_test` 的自检行与页数（5）同步更新。
- 证据：`PASS boot-browser-input … field=input query=vantheor address=about:security bookmarks=1 bytes=15`；`PASS boot-browser … pages=5 nodes=34 lines=88 links=3 … inputs=1`；宿主 `vantheor-browser` 36 项单测全部 `test result: ok`（新增 4 项：字段名与目标、无目标回退、矩形与命中、宽度上限与字段数上限）。
- 边界：只有块级 `<input name action>`；无 `<form>`、无 method 选择（固定 GET）、无密码/复选/下拉/多行、无校验与自动完成；地址栏 Ctrl+L 清空重输，无选择/粘贴/前进后退按钮；书签只有 URL、最多 8 条、整文件重写（非原子）；页面输入框最多 4 个、单值 96 字节。

## 2026-12-09 · 浏览器 HTTP 客户端：`crates/http`、阻塞 GET 与 `http://` 页面

- 新增 `crates/http`（`vantheor-http`，`#![no_std]`、零分配、15 项宿主单测）：`parse_url` 把 `http://host[:port][/path]` 拆成 host/port/path，默认端口 80、默认路径 `/`，拒绝其它 scheme、userinfo、IPv6 字面量、空主机与非法端口；`parse_ipv4` 只接受四段十进制八位组；`build_get` 产出 `GET <path> HTTP/1.0`、`Host`（端口非 80 才追加）、`Connection: close`、`User-Agent: Vantheor/1.0`；`parse_head` 解析状态行与头（头名大小写不敏感、值去空白、`Content-Length` 非数字即报错、`Transfer-Encoding: chunked` 直接以 `unsupported-transfer` 拒绝而不是误读），`body_len` 在声明长度时截断、未声明时读到对端关闭。
- `kernel/src/hw/e1000.rs`：把 TLS 的阻塞客户端抽成 `stream_connect_to(ip, port, local_port)`（RST 立刻返回 `connect-refused`，静默对端重试三次后报 `connect-timeout`），`wait` 现在也把 RST 交给调用方；新增 `StreamTcp::read`（保留失败原因）与 `http_get(ip, port, request, out)`：发完整请求、按序读入调用方缓冲、读满或收到 FIN 即结束，随后发 FIN。新增 `POLLING` 静态：请求期间接收中断只读 `ICR` 清线、把帧留在环里，不让中断处理把轮询要用的段搬走。
- `kernel/src/http.rs`：4 KiB 的 `RESPONSE` 静态缓冲（不在页面锁内做网络 I/O——`IrqLock` 会关中断）、4 KiB 的 `PAGE`（URL + 正文 + 长度）与 `with_page`。成功时打印 `VANTHEOR http: get url=… host=…:… status=200 received=… body=…`；任何失败（非法 URL、主机名、连接、响应头）都生成 `<title>Network error</title>` 的错误页并打印 `VANTHEOR http: get url=… status=failed stage=… reason=…`，所以 `browse` 之后永远有文档可画。
- `kernel/src/browser.rs`：新增自带字节的 `Address`（`ADDRESS_MAX=128`），`State`/`Info`/`View` 都改用它，抓取页与内置页因此同型；`history` 用 `PAGES.len()` 作为抓取页槽位，`load_entry` 在回退/前进时重新解析保留的响应；新增 `open_url`（`http://` 先 `http::fetch` 再排版并记录历史，其它地址仍走 `open`），`Info.page` 改为 `Info.url`，`apps.rs` 的六处日志与回复改用 `info.url.as_str()`。`crates/browser` 与内置页未改，自检计数保持不变。
- `tools/vantheor.py`：`browser_test` 在宿主起线程 HTTP 服务（`HTTP/1.0 200`、`Content-Length`、`Connection: close`，返回标题 `Network page`、正文含 `color:#7c4dff` 段落与 `height:4px;color:#a3e635` 规则的 HTML），QEMU 加 `network=True`；脚本新增 `browse http://10.0.2.2:<port>/`、`browse http://10.0.2.2:1/` 与两张截图，并用新的 `tab` 动作在命令之间把焦点交回 Shell（截图必须在 Tab 之前，否则终端窗口会盖住页面）。断言包括：宿主服务器收到的请求以 `GET / HTTP/1.0\r\nHost: 10.0.2.2:<port>` 开头、成功/失败两条 `VANTHEOR http:` 行、两条 `open page=` 行与回复、标题序列追加 `Network page`/`Network error`，以及截图像素。
- 证据：`PASS boot-browser … pages=4 nodes=29 lines=80 links=2 missing=0 images=2 colours=2 rules=3 page_lit=11310 heading_px=1152 image_px=4608 style_px=2008 rule_px=1470 net_px=4028 net_rule_px=1960 net_body=296 refusal=connect-timeout`；串口 `VANTHEOR http: get url=http://10.0.2.2:61122/ host=10.0.2.2:61122 status=200 received=380 body=296`、`VANTHEOR browser: open page=http://10.0.2.2:61122/ nodes=4 lines=6 links=0 images=0 link0=none`、`… open page=http://10.0.2.2:1/ nodes=5 lines=7 …`；`#a3e635` 的 1960 像素正好是 4 px × 490 px 页宽；宿主 `vantheor-http` 15 项单测全部 `test result: ok`。
- 截图稳健性：`browser_test` 的截图改由 `capture` 取帧——连续两张的页区（`267,309,490,240`）完全一致且含 ≥300 个正文像素才接受，最多重拍 16 次。首次全量回归抓到一张「窗口壳已画、页面未画」的半帧（`same=0 lit=117600`，页区只有 `window_bg` 与阴影），此后用重拍判定，像素断言未放宽；单场景连跑两次与全量回归都稳定。
- 边界：只支持明文 `http://` 与点分十进制主机（主机名需要同步 DNS，未做）；无重定向、cookie、认证、代理、缓存、分块与压缩；请求在会话线程内阻塞，期间桌面不重绘（键盘仍由中断入队）；响应截断到 4 KiB，解析器只保留 2 KiB 文本；`http` 页里的链接只有 `about:` 目标可导航，其它链接不抓取；QEMU 用户态网络对关闭端口静默丢包，失败所以是 `connect-timeout`，`connect-refused` 只在真实返回 RST 的对端出现。

## 2026-12-09 · 浏览器 CSS 子集：`style` 属性、调色板、对齐与可配规则线

- `crates/browser/src/lib.rs`：新增 `Declaration{color, align, margin, padding, thickness}` 与 `Document::declare`，只解析块级标签（`h1/h2/p/li/hr`）`style` 属性里的 `color`（`#rgb`/`#rrggbb`，其余写法——命名颜色、`rgb()`、alpha——一律忽略并保留默认）、`text-align`（`left/center/right`，其余值忽略）、`margin`/`padding`（`Npx` 或 `N`，封顶 `MAX_SPACING=24`）与 `<hr>` 的 `height`（线宽，封顶 `MAX_RULE_THICKNESS=12`）。颜色经 `Document::add_color` intern 进 `[u32; MAX_COLORS]`（8 槽，槽号从 1 开始，`0` 表示默认），槽号写进每字符 `styles` 字节的高 5 位（`COLOR_SHIFT=3`），所以逐字符内存没有增加；`style_at` 仍返回整个样式字节，新增 `palette(slot)`、`color_at(byte)`、`color_count()`。`Node` 增加 `align/margin/padding/color`，`Divider` 把线宽存进 `width`；`Run` 增加 `color`，`emphasis` 只保留三个强调位。
- 排版：`layout()` 把 margin 计入块前后间距，padding 同时缩进左右（右边界由 `width - padding` 收紧）与上下；`text-align` 在 `wrap` 里按「该行文本宽度与 limit 的差值」算每行左边界（居中取半、右对齐取全部），因此同一份文本只换样式就会得到不同的 `Run.x`。`<hr>` 不再生成文本 run，而是写入新增的 `Layout::rules`（`Rect` + 色槽，最多 8 条），`Layout::rule_count/rule(index)` 交给合成器。
- `kernel/src/browser.rs`：新增第四张内置页 `about:style`（`NODES=6`），让同一句话出现两次——左对齐带 `margin:4px;padding:4px`、居中 `text-align:center`——下面是 `height:3px;color:#38bdf8` 的规则与一行默认文本；`View` 新增 `rule_count/rule/color`。启动自检新增 `colours/coloured/centred/rules` 四个计数，断言每个 run 的色槽都能在调色板里解析、每条规则不越栏且不超过子集允许的厚度、内置页至少各有一处颜色与对齐、且存在一条加粗着色规则。
- `kernel/src/gfx/mod.rs`：`draw_browser` 删除写死的 `style==4` 单像素分隔线，改为按布局里的规则矩形用文档颜色（缺省 `panel_border`）填 `rect.height` 行；行颜色优先级为「链接强调色 > 文档声明的颜色 > 代码/标题默认色」，所以链接始终保持可点击的强调色。
- `tools/vantheor.py` 的 `browser_test` 增加第 10 步 `browse about:style` 与一张额外截图（新增 `shot` 动作；`browse home` 会把焦点交给浏览器窗口，所以截图后发一次 Tab 把键盘交回 Shell）。自检正则增加 `colours/coloured/centred/rules` 并要求 `pages=4`；`open` 序列与链接/图片数序列各增加一项（`about:style` 的 `links=0 images=0`），回复与标题序列同步增加 `BROWSE PAGE=about:style NODES=6 …` 与 `Style subset`；像素检查分成两张截图：首页仍验正文/标题/四个图片色块，样式页统计 `#ff5ac8` 与 `#38bdf8`，把粉色像素按行分组为两条行带并要求第二带最左像素比第一带右移 ≥20 px（这就是「同一文档两种样式像素统计不同」的判据）。
- 证据：`PASS boot-browser … pages=4 nodes=29 lines=80 links=2 missing=0 images=2 colours=2 rules=3 page_lit=11310 heading_px=1152 image_px=4608 style_px=2008 rule_px=1470`；串口 `VANTHEOR browser: pages=4 nodes=29 lines=80 links=2 anchors=2 glyphs=1288 missing=0 bold=35 italic=34 code=10 images=2 bitmap_px=4608 colours=2 coloured=2 centred=2 rules=3 width=420 widest=420 parsed=0 layout=ok` 与 `VANTHEOR browser: open page=about:style nodes=6 lines=5 links=0 images=0 link0=none`；`#38bdf8` 的 1470 像素正好是 3 px × 490 px 页宽。宿主 `vantheor-browser` 32 项单测全部 `test result: ok`（新增 6 项：色值进入字符与调色板、`#rgb` 展开与非法声明退化、三种对齐的行首、margin/padding 对自身与后继块的影响、规则厚度与颜色、无样式 `<hr>` 退化）。
- 边界：只支持 `style` 属性（无选择器、无层叠、无样式表文件、无继承链——只有块内文本继承该块的颜色）；`margin`/`padding` 只有整体写法、单位只认 px（省略也按 px）、数值封顶 24 px；颜色只认 `#rgb`/`#rrggbb`，命名颜色/`rgb()`/alpha 被忽略而不是近似；`text-align` 只影响文本行，不影响图片与列表符号；规则线最多 8 条、最厚 12 px，且没有 `border`/`background`/圆角/虚线与行内 `style`（`<span>` 未实现）。

## 2026-12-09 · 浏览器图片：PPM/RLE 解码、`<img>` 排版与像素证据

- 新增 `crates/browser/src/image.rs`：`#![no_std]`、零分配、固定容量（单张 ≤96×96、`MAX_BITMAP_PIXELS=9216`）的位图解码器。接受两种格式——二进制 PPM（`P6`、`maxval=255`、`#` 注释、任意空白；头与光栅之间只消费一个分隔字节，避免把第一个像素的低值字节当空白跳过）与 `VRL1` 行程编码（`u16` 小端宽高 + `(count, r, g, b)`，`count ∈ 1..=255`，累计像素必须精确等于宽×高且无尾随字节）。`Bitmap::decode` 直接写入调用方已有的位图（失败即清空），所以内核把 4608 个像素解进静态时不需要在 16 KiB 栈上放 36 KiB 的临时对象；`image::dimensions` 只校验头部与载荷形状，供解析期判定引用是否可用。
- `crates/browser/src/lib.rs`：新增 `pub mod image`、`Asset { source, data }`、`Block::Image` 与节点上的 `width`/`height`/`image` 字段。`Document::parse_with_images` 把 `<img src>` 解析成块级节点，按资产表解析固有尺寸；未提供或头部畸形的 `src` 被跳过（不留空块），`Document::parse` 等价于空资产表。`Layout` 新增至多 4 个图片矩形（`MAX_IMAGES`）：图片宽度超过栏宽时按比例缩小、高度取整且至少 1 px，否则保持 1:1，`Layout::image(index)` 返回 `(Rect, asset)`。
- `kernel/build.rs` 新增 `emit_browser_assets`：生成 64×48 的 PPM（左右各半 32 列，`#1f6feb`/`#f2a33c`）与 48×32 的 `VRL1`（交替行 `#d25a8f`/`#2fd0a8`），写入 `browser_assets.rs` 由内核 `include!`；颜色值是 QEMU 截图断言的契约。
- `kernel/src/browser.rs`：`ASSETS` 把 `/media/logo.ppm`、`/media/stripes.rle` 映射到生成字节，`IMAGES` 是 `IrqLock<[Bitmap; 2]>`，`ensure_images()` 在第一次打开页面前解码（也由启动自检调用），`with_image(index, render)` 只在位图非空时交出它。`load()` 改用 `parse_with_images`，`Info` 新增 `images`，首页顶部放两张位图并改写「未实现」段落。`selftest` 打印每个资产的 `image src=… format=… width=… height=… pixels=… encoded=… checksum=…`，断言每个资产真的解码、每页的图片节点数与布局矩形数一致、矩形不越栏，并把 `images=`/`bitmap_px=` 加入汇总行（图片数为 0 时断言失败）。
- `kernel/src/gfx/mod.rs`：新增 `Canvas::bitmap`，按目标尺寸做最近邻采样并裁剪到画布；`draw_browser` 在正文之后绘制图片，只有整块落在页区内才画（半滚动时整块跳过，不允许覆盖窗口边框）。
- `kernel/src/apps.rs`：`open page=` 行新增 `images=`；浏览器窗口的 PageUp/PageDown/Home/End 滚动改为经 `log_browser_scroll` 打印 `VANTHEOR browser: scroll offset=<n>`，让测试能在折叠线下方定位链接。
- `tools/vantheor.py` 的 `browser_test` 相应扩展：自检行要求 `images=2 bitmap_px=4608` 并逐条核对两个 `image src=` 行的格式与 `width*height=pixels`；`open` 行新增图片数序列 `2,2,2,0,2`；截图页面区除背景/正文/标题外，再按四种颜色统计图片色块（`1536/1536/768/768`，逐色容许 10% 偏差，总和 `image_px=4608`）。由于图片把链接推到折叠线下方，真实指针点击前先用 PageDown 滚动（`scroll offset=180`），目标坐标由报告的链接矩形减去日志中的滚动量算出；`browse click` 命令路径改用日志里的矩形中心。
- 证据：`PASS boot-browser ... pages=3 nodes=23 lines=77 links=2 missing=0 images=2 page_lit=11310 heading_px=1152 image_px=4608`；串口 `VANTHEOR browser: image src=/media/logo.ppm format=ppm width=64 height=48 pixels=3072 encoded=9229 checksum=0x64f1b885`、`… stripes.rle format=rle width=48 height=32 pixels=1536 encoded=136 checksum=0xb7209325`、`pages=3 nodes=23 lines=77 links=2 anchors=2 glyphs=1196 missing=0 bold=35 italic=34 code=10 images=2 bitmap_px=4608 width=420 widest=420 parsed=0 layout=ok`、`scroll offset=180`；宿主 `vantheor-browser` 26 项单测（新增 11 项：PPM 注释解码、RLE 解码、截断拒绝、坏头/越界/尾随字节拒绝、跨容量拒绝、失败清空、校验和、`<img>` 节点、未知/畸形资产丢弃、图片矩形、宽图缩放）。
- 边界：只解码 `P6` 与 `VRL1`（`P3` ASCII、16 位样本、PNG/JPEG/GIF 未实现）；只在缩小时做最近邻采样，无平滑、无 alpha；图片必须完整落在页区内才绘制；资产随内核镜像编译，不能从卷或网络加载；`<img>` 是块级元素，不支持行内环绕或图文混排；单文档最多 4 张图片，单张 ≤96×96。

## 2026-12-09 · 生产发行密钥：从系统熵生成、构建期优先、审计密钥与发行密钥分离

- 新增 `tools/keys/new_release.py`：从 `os.urandom` 生成 32 字节 Ed25519 发行种子与 LMS 根种子，写 `tools/keys/release/release_ed25519.seed`/`release_root_lms.seed`（权限 0600，`.gitignore` 排除），并按同一构造导出**公钥** `release_ed25519.pub`/`release_root_lms.pub`（入库，作为离线验证锚点）。`--rotate` 先把当前四份文件整体移入 `tools/keys/release/archive/<UTC 时间>/` 再生成新对，绝不原地覆盖；写完立刻回读公钥与种子重算结果比对，截断或改格式当场失败。脚本头注释写明：LMS 公钥的 Python 派生是 `crates/pqsign/src/signer.rs` 的镜像实现，由构建期交叉校验兜底。
- `kernel/build.rs` 新增 `release_keys()`：生产种子存在时优先使用，并用 `check_ed25519_public`/`check_pq_public` 把签入公钥与种子重新派生的结果逐字节比对（不一致直接 panic，提示 `--rotate` 后重建），生产种子缺失时回退开发种子并打印 `cargo:warning`；两条种子的 `rerun-if-changed` 都注册，公钥文件同样注册，因此轮换后下一次构建必然重签。新增 `VANTHEOR_KEY_SOURCE` 环境变量，内核发行行末尾打印 `keys=production|development`。
- **审计密钥与发行密钥分离**：`volume_signatures.rs` 的 `AUDIT_SIGNER_SEED` 改为 `SHA-256("vantheor-audit-signer/1"‖release_seed)`，并新增 `AUDIT_PUBLIC_KEY`；`kernel/src/persist.rs` 的 `volume_read_signed_with`/`volume_write_signed_with` 让审计快照的读写都用审计密钥对，其他落盘签名仍用发行密钥对。结果是**发行种子不再进入镜像**：镜像里没有可用于重签发行清单的私钥，只有一把只能伪造审计日志的派生密钥。
- `tools/vantheor.py` 新增 `release_test`：先正常启动一次，断言发行行 `keys=production`（若 `tools/keys/release/release_ed25519.pub` 存在，还要求 `signer=<前 16 位>` 与签入公钥一致；不存在时要求 `keys=development`，避免镜像冒充信任根），再把镜像里 `linux=<64 hex>\nwindows=` 的第一位十六进制数字改掉（`tamper_release_manifest`），启动并等待 `VANTHEOR kernel: error: release: manifest ed25519 signature invalid`，同时断言篡改镜像上没有 `signature hybrid` 行、没有 `VANTHEOR session: ready`，且确实先走到 `kernel: boot checks passed`（说明是验签失败而不是加载失败）。该测试已加入 `run_tests`。
- 证据：`PASS boot-release-keys ... keys=production signer=6480f37f3c77f54d`、`PASS boot-release-tamper ... tampered_offset=0x2d6ddd`；篡改镜像串口先 `certificate root serial=1 … verify=ok`、`certificate leaf serial=2 … verify=ok`，然后 `VANTHEOR kernel: error: release: manifest ed25519 signature invalid` 并停驻；把两份生产种子临时移开重建得到 `signer=a5812e7f1b837811 root=6b2bdf17c8bdb067 … keys=development`，恢复后回到 `keys=production`。`boot-audit` 三启动（`reboot`/`reboot`/`shutdown`）在审计密钥改派后仍 `restore … signature=ok`，`rotated=1`。
- 边界：没有 HSM/TPM 封装，生产种子以文件形式留在构建机；没有离线签名站与证书吊销；审计密钥仍随镜像分发（持有镜像者可伪造审计日志，但无法伪造发行清单）；`archive/` 只是本地轮换记录，不含远端审计；开发 TLS CA 种子不随发行密钥轮换。

## 2026-12-09 · 内核熵池：RDRAND + SHA-256 计数器模式发生器

- 新增 `crates/entropy`（`vantheor-entropy`，`#![no_std]`，只依赖 `crates/integrity` 的 SHA-256）：`Pool::absorb(label, bytes)` 把 `key‖label‖bytes‖counter` 折进密钥并累加吸收计数；`fill(out)` 每 32 字节块输出 `SHA-256(key‖"vantheor drbg output"‖counter)`，整段输出后再用 `"vantheor drbg rekey"` 派生新密钥，因此两次同长度 `fill` 不返回同一串字节；`fingerprint()` 是 `SHA-256(key‖标签)` 的前 4 字节，单向，供启动行自证已播种。8 项宿主测试固定确定性、不同种子、连续调用差异、吸收后再取、非对齐长度、未播种仍出字节且 `seeded()=false`、fingerprint 随 rekey 变化、同一 `fill` 内各块互不相同。
- 新增 `kernel/src/hw/rdrand.rs`：先用 CPUID leaf 1 的 ECX bit 30 判定 RDRAND 是否存在，判存在才进 `#[target_feature(enable = "rdrand")]` 的采样函数（每次最多重试 16 次）。这道门是必需的——第一版直接执行指令，QEMU 默认 `qemu64` 模型没有 RDRAND，启动自检当场 `VANTHEOR kernel: fatal exception vector=6` 并停在会话之前，`VANTHEOR session: ready` 再没出现。
- 新增 `kernel/src/entropy.rs`：`init` 在**设备初始化之前**（`main` 里紧跟堆自检、`hw::init` 之前）吸收四类独立样本——RDRAND 4 个 64 位字、64 次连续 `RDTSC` 的低字节、CMOS 时钟的 Unix 秒、一个栈地址，`absorbed=4`；串口按实际结果打印 `VANTHEOR entropy: sources=rdrand,tsc,clock,stack rdrand=4 absorbed=4 fingerprint=47864bf9 output=32 health=ok`，没有 RDRAND 的机器打印 `sources=tsc,clock,stack` 而不是冒充硬件源。`fill` 是内核唯一的取随机入口（`IrqLock<Pool>`，每次调用 rekey）。
- 使用方全部改到新源：TLS ClientHello 随机数（`kernel/src/hw/e1000.rs`，日志 `random=csprng`）、`kernel/src/account.rs` 的每启动盐与 MFA 密钥、`kernel/src/package.rs` 与 `kernel/src/ota.rs` 的每启动 Ed25519 种子、`kernel/src/linux.rs` 的 `getrandom` 与入口栈 `AT_RANDOM`。原先这些地方都是「TSC 经 xorshift」，注释里写着「不是 CSPRNG」，现在这条限定只对发生器本身适用（SHA-256 计数器模式，非 NIST 认证）。
- 时钟与熵池的初始化顺序随之前移，`tools/vantheor.py` 的 `BOOT_TAIL` 相应把 `VANTHEOR clock:` 与 `VANTHEOR entropy:` 两行从 gfx 之后移到「堆自检」与 `hw: pci devices=` 之间——有序断言第一次就是因为这个顺序变化报 `missing or unordered marker`。
- `tools/vantheor.py` 给 QEMU 命令行加 `-cpu qemu64,+rdrand`（默认 `qemu64` 没有该位），`boot-net` 新增熵断言：`sources=rdrand,tsc,clock,stack`、`rdrand=4`、`absorbed=4`、`output=32`、`health=ok`，并要求 TLS 行是 `random=csprng`。
- 证据：`PASS boot-net`，串口 `VANTHEOR clock: … unix=1796814684 …` → `VANTHEOR entropy: … rdrand=4 absorbed=4 fingerprint=47864bf9 …` → `VANTHEOR tls: handshake … random=csprng server_auth=chain peer_verified=1 chain_depth=2 …`；同一镜像三次启动的 fingerprint 各不相同（`dd3ac2f9`/`47864bf9`/`45374e8a`）。
- 边界：这是 SHA-256 计数器模式构造，不是 NIST SP 800-90A Hash_DRBG，也不声称预测抗性；只在启动吸收一次，没有按请求重新播种、熵估计与启动后健康测试（只有来源、样本数与单向 fingerprint）；`fill` 在未播种时仍产出字节，`Pool::seeded()` 如实报告；`-cpu qemu64,+rdrand` 只是 TCG 的模型开关，RDRAND 在物理机上未验证。

## 2026-12-09 · 窗口标题跟随文档 `<title>`

- `wm::Window.title` 由 `&'static str` 换成定长 `Title`（`TITLE_MAX = 48` 字节 + 长度，`const fn new`/`as_str`/`set`），因此窗口可以在没有分配器的内核里改名；新增 `wm::set_title(kind, text)`。
- 浏览器在两条导航路径上都同步标题：命令路径在 `report_browser` 里、点击路径在 `apps` 的指针按下与 `browse click` 两处，均调用 `sync_browser_title()`（锁内只做串口写，`set_title` 放在锁外，避免不可重入的串口锁自锁——第一次实现就是踩了这个坑）。每次改标题打印 `VANTHEOR wm: title kind=browser text="Security model" bytes=14`。
- `boot-browser` 断言标题序列为 `VANTHEOR Home → Security model → VANTHEOR Home → Security model → VANTHEOR Home → Security model → VANTHEOR Home`（命令与真实点击交替驱动），并检查 `bytes` 与文本长度一致；像素检查（`page_lit`/`heading_px`）在标题栏变化后仍通过。
- 边界：`Title` 只截断不舍入（超长标题按 48 字节截断），非 ASCII 标题按字节截断可能落在多字节字符中间（内置页标题都是 ASCII）。

## 2026-12-09 · 输入：按键事件不再丢，鼠标左键真的能点

- 修复 8042 输出缓冲的**来源分派**缺陷：`kernel/src/input.rs` 原来在 IRQ1 里直接把缓冲字节当成键盘扫描码读走，而键盘与鼠标共用一个输出缓冲，电平触发的 IRQ1 可能在鼠标字节待取时仍被断言，于是鼠标包整体错位——表现为「移动正常、按键事件被当成失步丢弃」。现在两条中断都调用 `drain_controller`：先读 `0x64` 状态寄存器，`OUTPUT_FULL` 为 0 就停，否则按 **AUX 位（bit 5）** 决定交给 `keyboard_byte` 还是 `mouse_byte`，每取一个字节累加对应计数（`key_irqs`/`mouse_irqs` 由「中断次数」变为「字节次数」，语义更准）。按键位变化仍入队 `Event::Button`，并新增串口证据行 `VANTHEOR input: button pressed=1 pointer=365,468 buttons=1`。
- `tools/vantheor.py` 新增 `pointer_sweep`：不敲键盘、只发 `mouse_move`（先八次 `-200 -200` 饱和到已知原点，再以 ≤100 px 的包走到目标），因此点击时浏览器窗口仍持有焦点且在栈顶——这正是用户点击时的状态。`boot-browser` 的点击步骤改为真实流程：`pointer_sweep` → 串口出现 `hover page=about:security link=0` → `mouse_button 1/0` → 串口出现 `VANTHEOR browser: click page=about:security nodes=8 lines=22 links=0`。
- 测试脚本相应扩展：真实点击（首页 → 安全页）之后 `browse back`、`browse click 98 159`（命令路径仍在覆盖）、再 `browse back`、`browse down`、`browse forward`、`browse about:nowhere`、`browse home`；断言 5 条 open 行（`home, home, home, security, home`，链接数 `2,2,2,0,2`）、两次 `click page=about:security`，并要求**第一条 `button pressed=1` 行出现在第一条 click 行之前**，把导航归因到真实按键而不是后续命令。
- 证据：`PASS boot-browser ... pages=3 nodes=21 lines=75 links=2 missing=0 page_lit=11956 heading_px=1292`（像素检查在真实点击后仍通过）。
- 边界：只验证左键；拖拽窗口、悬停之外的右键/滚轮菜单未接线；`input` 队列仍只有键盘与指针两类事件。

## 2026-12-09 · 浏览器行内强调：`<b>`/`<i>`/`<code>` 走到像素

- `crates/browser` 为每个字符增加强调位（`EMPHASIS_BOLD`/`EMPHASIS_ITALIC`/`EMPHASIS_CODE`），
  解析器用「标签嵌套深度」维护三种强调（`<b>`/`<strong>`、`<i>`/`<em>`、`<code>`），
  不配对的关闭标签饱和到 0 而不是下溢；`Run` 新增 `emphasis`，布局在链接或强调变化处都切分 run，
  并暴露 `style_at`、`emphasis_bytes`（自检统计用）。画布新增 `text_emphasis`：粗体是向右 1 px
  的第二次点印（5×7 点阵无第二字面也能变粗）、斜体是下半部分行右移 1 px 的剪切、行内代码块
  由合成器填 `panel` 底色与上下边线并用绿色字。CJK 字表不参与粗/斜模拟，文档写明这一点。
- 内置页改用强调（首页 `self-hosted`/斜体从句/`W^X` 代码、安全页 `signature`/`Ed25519` 代码、
  内存页 `write and execute`），自检断言三类强调计数都 > 0。
- 证据：`boot-browser` 通过，串口
  `VANTHEOR browser: pages=3 nodes=21 lines=75 links=2 anchors=2 glyphs=1125 missing=0 bold=35 italic=34 code=10 width=420 widest=408 parsed=0 layout=ok`；
  宿主断言 `bold>=4 italic>=4 code>=2`，并继续检查每页无缺字、无越界、锚点可解、链接矩形可点中。
- 边界：合成强调只作用于 ASCII 点阵；`<pre>` 不是保留空白块（仍未实现），没有 CSS 字体/字号控制。

## 2026-12-09 · TLS 对端认证：X.509 证书链验签、CertificateVerify 与 CMOS 时钟

- 新增 `crates/x509`（`vantheor-x509`，`#![no_std]`、零分配）：DER 读取器（短/长格式长度、tag 校验）
  解析证书的 tbs 字节、序列号、签发者与主体名、有效期（UTCTime 与 GeneralizedTime 换算 Unix 秒）、
  签名算法与 SPKI，以及 `basicConstraints`（含 pathLength）、`keyUsage`、`extendedKeyUsage`、
  `subjectAltName` dNSName；**未知的关键扩展直接拒绝**（RFC 5280 4.2）。`Chain` 保存最多 4 张证书，
  可解析「TLS 列表」式拼接输入。`x509::verify` 逐级 Ed25519 验签、要求签发者为 CA 且可签证书、
  检查 pathLength、签发者/主体一致、有效期窗口与 SAN 主机名（通配符只在最左整段），链顶必须命中
  调用方信任锚；自签根会验证自身签名。15 项宿主单测覆盖合法链、锚点直签叶、主机名不符、过期、
  未知根、外来 CA、ECDSA 叶密钥、篡改签名、截断 DER、通配符单层匹配、超长链与拼接解析。
- `crates/tls` 改为**认证服务端**：按 `CertificateEntry`（u24 DER + u16 扩展长度）拆链 →
  `x509::verify` → 用叶证书公钥验证 `CertificateVerify`（0x0807，签名覆盖 64 空格 +
  `TLS 1.3, server CertificateVerify` + 0x00 + 转录哈希）；缺证书、链不通过或握手签名不对都返回
  `no-peer-certificate`/`bad-peer-certificate`/`bad-certificate-verify` 并断开，`Client::certificate_error()`
  暴露 x509 的具体原因。`handshake` 现在接收 `Peer { host, anchors, now_unix }`；`Summary` 新增
  `peer_verified`、`chain_depth`、`certificate_bytes`。宿主 14 项测试，其中
  `handshake_refuses_an_untrusted_chain`（未知锚 → `untrusted-root`）与
  `handshake_refuses_a_foreign_host_name`（→ `host-mismatch`）证明认证失败即断。
- 测试对端改造：`tools/tls_server.py` 从 `tools/keys/dev_tls_ca.seed` 派生 Ed25519 开发 CA，
  签发 `vantheor.local` 叶证书（SAN、serverAuth、basicConstraints），以「叶 + 根」形式交给 OpenSSL
  发出，并打印 `ANCHOR=<公钥 hex>`；`kernel/build.rs` 新增 `emit_tls_anchor`，只把该种子的公钥写进
  `OUT_DIR/tls_trust.rs`（`VANTHEOR_TLS_TRUST`）供内核 `include!`。私钥永远不进镜像。
- 新增 `kernel/src/hw/rtc.rs`：CMOS MC146818 读取（等待更新周期结束、二次读一致、BCD/二进制与
  12/24 小时模式、年份窗口 2000–2099 的合理性检查），换算 Unix 秒并缓存在启动期。串口
  `VANTHEOR clock: source=cmos utc=2026-12-09T10:00:08 unix=1796810408 binary=0 hour24=1 valid=1`
  已进 `BOOT_TAIL`，所有启动场景都会断言；TLS 用它作为证书有效期的时间基准。
- 证据：`boot-net` 通过，串口
  `VANTHEOR tls: handshake cipher=0x1303 group=x25519 key_share=32 server_finished=1 client_finished=1 records=6 handshake_bytes=1050 random=tsc server_auth=chain peer_verified=1 chain_depth=2 cert_bytes=613 anchors=1 anchor=dev-ca clock=cmos now=1796810408 status=ok`；
  宿主 `vantheor.py` 断言 `peer_verified=1`、`chain_depth=2`、`cert_bytes>=200` 与 `now` 落在
  2020–2100 年之间，同时仍检查 OpenSSL 侧 `CIPHER`/`VERSION` 与落盘明文请求。
- 边界：只做 Ed25519（RSA/ECDSA 链明确拒绝）；无 CRL/OCSP/name constraints/吊销；时钟只有启动
  一次读数、无 NTP；CA 仍是仓库内开发种子（无 HSM、无轮换流程，见 ROADMAP 生产化路线第 5 项）。

## 2026-12-09 · 后续迭代：浏览器窗口与 HTML 子集引擎

- 新增 `crates/browser`（`vantheor-browser`，`#![no_std]`、零分配）：HTML 子集解析器（块级
  `h1/h2/p/li/hr`、换行 `br`、行内 `a`、`title`，五种 XML 实体与十进制/十六进制字符引用，空白折叠，
  未知标签连同属性跳过，未闭合块在下一个块开始时收尾）、单列块排版（标题/正文/列表字号与缩进、
  分隔线、贪心按词换行、超长词内断行、行高与字宽和帧缓冲字体同源）以及链接矩形与 `link_at`
  命中测试；12 项宿主测试覆盖实体、跨行内标签的空白折叠、未闭合标签、换行、链接命中与 CJK 字宽。
- `kernel/src/browser.rs`：三张内置页面（`about:home`/`about:security`/`about:memory`）、页面状态
  （当前页、滚动、视口）与启动自检；窗口宽度变化时只重排版不重解析；`selftest` 断言每行不超栏宽、
  每个锚点可解析、每个字符都有字形、每个链接矩形都能命中自己，打印
  `VANTHEOR browser: pages=3 nodes=20 lines=45 links=2 anchors=2 glyphs=1019 missing=0 width=420 widest=408 parsed=0 layout=ok`。
- `gfx::draw_browser` + `wm::Kind::Browser`：第七个原生窗口，画地址栏、正文、链接下划线、列表方块、
  分隔线与滚动条；只绘制完整落在页面区内的行段，半行不会溢出窗口。窗口槽位 `MAX_WINDOWS` 6→7。
- 终端命令 `browse [地址]`（打开或复用窗口、重解析并回报节点/行段/链接数）、`browse up|down`
  （四分之三屏滚动）；浏览器窗口的 PageUp/PageDown/Home/End/方向键也滚动。
  `LINE_CAPACITY` 48→64，否则较长的 `BROWSE` 回复会被静默截断。
- 浏览器可点：`browser::click` 命中链接并导航，指针按下与 `browse click <x> <y>` 共用同一函数；
  指针移动经过页面时高亮所在链接（底色 + 2 px 下划线），地址栏右侧显示文档 `<title>`。
- 前进/后退：12 项历史栈，`browse back|forward` 与浏览器窗口内的 Backspace 走同一条路径，
  栈空时回报 `BROWSE NO HISTORY`；新导航丢弃前向栈。
- 打开页面前先用窗口实际宽度 `set_width` 重排版，修掉一个真实缺陷：此前页面按 420 px 排版、
  按 490 px 绘制，日志里的链接矩形与屏幕上画出的位置不一致，`browse click` 会点到相邻链接。
- 证据：`boot-browser` 场景逐条输入 `browse`、`browse click <链接中心>`、`browse back`、`browse down`、
  `browse forward`、`browse about:nowhere`、`browse home`，串口
  `VANTHEOR browser: open page=about:home nodes=7 lines=14 links=2 link0=14,150,168,19`、
  `VANTHEOR browser: click page=about:security nodes=7 lines=14 links=0`，终端逐条回
  `BROWSE PAGE=…/BROWSE CLICK PAGE=about:security/BROWSE SCROLL=…/BROWSE FAILED no such page`；宿主对 QEMU
  截图按页面区域统计像素（`page_lit=11128 heading_px=1152`），证明正文与标题真的画在窗口里。
- 边界：无 CSS、脚本、图片、表格、表单；无网络加载、缓存与历史持久化；单列流式排版；固定容量
  64 节点/2 KiB 文本/24 链接/320 行段；标题栏仍显示固定窗口名（页面 `<title>` 只出现在地址栏右侧）；
  宿主侧只能证明 PS/2 **移动**（把 QEMU 的 HMP `mouse_move` 按每包 ≤100 px 分步、再读回内核里的指针坐标，
  最终落在链接上并触发 `hover`），按键无法注入：`mouse_button` 发出的 3 字节包在驱动里被判为失步丢弃，
  `input-send-event` 又到不了 legacy PS/2，所以导航证据走 `browse click`，与指针处理器调用同一个
  `browser::click`；真实硬件上的按钮按下未在宿主侧验证。
- 回归：`boot-browser` 单场景与 `vantheor-browser` 12 项宿主测试先通过，随后全量
  `python tools\vantheor.py test --timeout 60` 跑 35 条（`selfhost` + 34 个 QEMU 场景）全绿。

## 2026-12-09 · 后续迭代：SATA 端口中断与端口重扫

- `kernel/src/hw/ioapic.rs` 新增 `route_pci`：把 PCI 功能的 INTx 路由收口成一处（配置空间
  line/pin → 全局系统中断、MADT ISA 覆盖或传统 PCI 交换），`e1000::route_interrupt` 改为调用它，
  行为与日志格式不变。
- `kernel/src/hw/ahci.rs` 新增端口中断通路：探测时记录 ABAR、已实现端口位图与 PCI 功能；路由时按
  配置空间 `line=10/pin=1` 把 GSI 10 指到向量 47，并给全部 6 个已实现端口写
  `PxIE = DHRS|PCS|PRCS (0x0040_0041)`。两处控制器事实是本次的阻塞点：`GHC.IE`（bit 1）是全局中断
  门，只置 `GHC.AE` 时 `ahci_check_irq` 永远不会拉起 PCI 线；端口初始化序列会把 `PxIE` 清零，所以
  `start_port` 在引擎启动后按已安装的路由重新武装中断源。
- `on_irq` 只碰状态寄存器：读 `GHC.IS` 找到端口、读 `PxIS` 记录 DHRS/PCS/PRCS 并写回清除，计数
  `irqs/events`；成功命令不再在轮询路径里清 `PxIS`（改由中断处理者清），错误路径仍就地确认。
- 新增终端命令 `rescan`：逐个已实现端口读 `PxSSTS.DET`/`PxSIG`，与探测时的在位位图比较，拓扑变化
  打印 `VANTHEOR hw: ahci hotplug port=N state=attached|detached det=… sig=…`，新出现的设备重新
  `IDENTIFY DEVICE` 并读一个扇区，最后打印
  `VANTHEOR hw: ahci rescan ports=6 attached=1 irqs=1 is=0x4 pxis=0x1 events=0 changes=0`。
- 证据：`boot-ahci-irq` 场景串口先有
  `VANTHEOR hw: ahci irq line=10 pin=1 gsi=10 vector=47 ports=6 status=ready`，随后路由后的一次读
  令控制器自己拉起中断：`irq test vector=47 line=10 gsi=10 port=2 irqs=1 pxie=0x400041 is=0x4
  pxis=0x1 events=0 status=ok`（`is=0x4` 即端口 2，`pxis=0x1` 即 DHRS），终端 `rescan` 回报
  `RESCAN PORTS=6 ATTACHED=1 CHANGES=0`，宿主脚本断言这些字段并交叉核对宿主侧无附加设备。
- 边界：QEMU 11 的 q35 IDE 总线拒绝 `device_add ide-hd,bus=ide.0`（`Bus 'ide.0' does not support
  hotplugging`），其 AHCI 模型也从不置 `PxIS.PCS/PRCS`，因此热插拔**事件本身**在测试 VM 里造不出来：
  中断投递、原因分类与重扫比较都是真的，缺的是「设备真的被拔插」这一条实机证据。另外重扫只报告拓扑，
  不重挂卷（`persist` 仍持有启动时的盘引用），ATAPI/CD 不做识别，无端口倍增器。
- 回归：`boot-ahci-irq` 单场景先通过，随后 `python tools\vantheor.py test --timeout 60` 全量 34 条
  PASS（`selfhost` + 33 个 QEMU 场景），退出码 0。

## 2026-12-09 · 后续迭代：HDA 播放通路（流描述符、BDL 与转换器配置）

- `kernel/src/hw/hda.rs` 不再停在枚举：沿音频功能组的 subnode 表读
  `AUDIO_WIDGET_CAP`（参数 0x09）按类型挑出输出转换器与插孔，缺应答的 widget 直接跳过（本机 NID 2
  是转换器、3 是线路输出插孔、4/5 是采集侧）。转换器有连接列表时用 `GET_CONNECTION_LIST`(0xf02) 跟随
  图走，没有就退回首个插孔。
- 下发 `SET_STREAM_FORMAT`(0x200, `0x11` = 48 kHz/16-bit/2 声道)、`SET_CHANNEL_STREAMID`(0x706,
  标签 1/声道 0)、`SET_PIN_WIDGET_CONTROL`(0x707, 输出使能)、`SET_EAPD_BTLENABLE`(0x70c) 到转换器
  与插孔，然后把 4000 帧 440 Hz 方波切成两项各 8000 字节的 BDL（地址 128 字节对齐、IOC=1）。
- 三处控制器行为按实物改写：输出流描述符在 `0x80 + 4*0x20 = 0x100`（该窗口 0~3 为输入流、4~7 为输出
  流，直接写 0x80 会启动一条采集流）；`CORBSIZE` 可读不可写且命令/应答引擎按 256 项回绕，因此指针
  按 256 取模——沿用回读的 8 项会让第 9 条命令落到引擎没读的槽位（实测收到恒 0 应答），这是本次唯一
  让枚举后所有 verb 失联的原因；`SDnCTL.SRST` 是锁存位，置位后要软件写 0 才落。
- 完成判据用 `SDnSTS.BCIS`(0x04) 而不是 LPIB 等于缓冲长度：该引擎在 BDL 末尾把 LPIB 回绕到 0。停止时
  只清 `RUN` 位、保留标签，让编解码器收到的是「停掉标签 1」而不是「停掉标签 0」。
- 证据：`boot-hda` 串口新增
  `VANTHEOR hda: stream dac=2 pin=3 format=0x11 tag=1 bytes=16000 lpib=8192 status=0x24 status_text=played`；
  宿主解析 `-audiodev wav` 落盘的 `boot-hda.wav`：峰值 8000（等于方波幅度）、2026 个 16-bit 立体声
  样本、20 次过零，断言峰值 ≥1000 且过零 ≥8，静音或噪声都会失败。
- 边界写进 `ROADMAP.md` 第 10 项 v4：单流单标签、轮询无中断、未下发音量/静音 verb（本机转换器默认
  满幅不静音）、HDA 侧仍无采集样本。
- 回归：受影响场景 `boot-hda` 先单独通过，随后 `python tools\vantheor.py test --timeout 60` 全量 33 条
  PASS（`selfhost` + 32 个 QEMU 场景），退出码 0；AC'97 的 `boot-audio` 断言不变。

## 2026-12-09 · 后续迭代：审计账本的退出落盘、签名与滚动保留

- 退出路径自动落盘：`kernel/src/apps.rs` 的 `reboot` 在写复位寄存器前、新增的 `shutdown` 命令在写 S5
  前都调用 `persist::audit_persist(serial, reason)`（`reason=reboot`/`shutdown`，手工 `audit save` 传
  `command`）。`kernel/src/hw/power.rs` 新增 `power_off()`，把私有的 S5 写出口暴露成线程上下文入口；
  SCI 里的电源键路径仍在中断上下文直接关机，不取任何锁。
- 用发行密钥签名：`kernel/build.rs` 在 `volume_signatures.rs` 里新增 `AUDIT_SIGNER_SEED`，落盘走
  `fs::sign_payload` + `persist::volume_write_signed`（写前自验），恢复走 `fs::read_signed_file`
  （CRC + Ed25519 验签）再交给 `audit::verify_records` 校验 `seq|kind|subject|object|status|tick`
  形状。`/boot/audit.sha256` 伴随文件因此不再写入；`audit.rs` 的 `verify_snapshot` 收缩为只校验形状的
  `verify_records`，digest 仍打印在日志里供离线比对。
- 滚动保留：落盘前把当前快照读回并验证，通过后重新签名写入 `/boot/audit.1.log`；验签失败的快照不
  重签，避免把被改过的内容提升为可信历史。
- 证据：`audit_test` 重写为三次启动、不键入 `audit save`。`boot-audit` 第一
  次 `reboot` → `persistence reason=reboot records=64 digest=… signature=ok rotated=no`；第二次启动
  `restore records=64 digest=<同值> signature=ok`，再 `reboot` → `rotated=yes`；第三次启动同时出现
  `restore … status=ok` 与 `restore previous records=64 digest=<第一次的值> status=ok`，最后 `shutdown`
  得到 `persistence reason=shutdown … rotated=yes` 并让 QEMU 以状态 0 退出。测试比对三条落盘摘要与两条
  恢复摘要、断言 `rotated` 为 `no,yes,yes`、并检查日志无 `status=corrupt`。
  `boot-power-cycle` 无数据盘，`reboot` 打印 `persistence … status=skipped detail=no-volume` 后照常重启。
- 边界写进 `ROADMAP.md` 第 41 项：开发签名种子随镜像进入内核，拿到镜像即可签发同样的快照，这条链只
  证明卷上账本与该内核写出的一致、未被第三方改过，不证明内核自身没作弊；只有一代滚动；电源键 S5 与
  `qemu-test-exit` 停驻路径不落盘；没有多代轮转、压缩与异地转发。
- 回归：`python tools\vantheor.py test --timeout 60` 全量 33 条 PASS，退出码 0；受影响场景单独重跑
  （`boot-audit`、`boot-power-cycle`）先各自通过。

## 2026-12-09 · 后续迭代：用户进程的调度权重

- `kernel/src/proc.rs`：`Process` 新增 `nice: u8`（0–9，数值大者先跑；默认 0）。`dispatch` 的选人
  从「游标后第一个 Ready」改成「游标起权重最高的 Ready，同权重仍轮转」，所以默认全 0 时行为不变；
  新增 `spawn_with_nice`（`spawn` 委托给它并传 0），`fork` 让子进程继承父进程权重，`exec` 保留。
- 系统调用 17 `set_nice`：越界（>9）或无当前进程返回 `u64::MAX`，否则写入并打印
  `VANTHEOR proc: nice pid=… old=… new=…`，返回旧权重。`kernel/userland/native_echo.rs` 启动后立刻
  调用它，因此每个 echo 进程都真实走过 ring 3 的该调用路径并留下可断言的串口行。
- 终端命令 `nice`（`kernel/src/apps.rs`）：把同一个内嵌 echo 镜像按权重 0 与 3 各入队一份（低权重
  先入队），回复 `NICE LOW=<pid> HIGH=<pid>`；派发后先出现 `start pid=<high> name=nice-high`。
- 证据：`boot-shell` 新增该命令，`shell_test` 解析回复与两条 `start` 行的先后，输出
  `nice=high-first(2 before 1)`，并断言 `VANTHEOR proc: nice pid=2 old=3 new=1`（继承的权重从 3 起
  跑）；`boot-forks` 的 fork 行变为 `… root=0x1bd000 nice=0 inherited=yes`，`fork_test` 的正则同步；
  `boot-procs` 里 echo 行 `VANTHEOR proc: nice pid=2 old=0 new=1` 覆盖普通进程路径。
- 边界写进 `ROADMAP.md` 第 40 项：权重静态、无老化/动态调整，无权限检查（进程可自抬权重，因此不是
  安全边界），只作用于用户进程队列，用户进程仍只在 BSP 上被抢占。
- 回归：`python tools\vantheor.py test --timeout 60` 全量 **33 条 PASS**（`selfhost` 固定点 + 32 个
  QEMU 场景函数，`boot-shell` 扩展了 `nice` 命令而不是新增场景），退出码 0；宿主单测全部
  `test result: ok`（`vantheor-runqueue` 21 项）。

## 2026-12-09 · 后续迭代：同级线程的调度时间片

- `crates/runqueue`：线程槽新增 `quantum: u8`（一片允许的派发次数）与 `used: u8`（本片已用次数）。
  `DEFAULT_QUANTUM=0` 保持既有行为（每次派发都参与轮转）；新增 `allocate_with_quantum` 与
  `set_quantum` 显式指定，`allocate`/`allocate_with_priority` 不变。`dispatch` 先给被中断线程
  的 `used` 加一，`pick` 在其优先级仍为最高级别且 `used < quantum` 时直接返回它，所以同级的
  其它线程要等到这片用完才被切换进来；`activate`/`set_current` 清空新线程的 `used`，被高优先级
  抢占后重新获得的是一整片。新增只读访问器 `quantum`/`quantum_used`/`waiting_with_priority`。
- 宿主测试：新增 6 项（片内保持、片用尽轮转且新线程从 0 起算、高优先级抢占后低优先级重启一片、
  `quantum=0` 仍每次派发轮转、未知线程拒绝、同优先级等待计数只算本级），`vantheor-runqueue`
  共 21 项全绿。
- 启动证据：`kernel/src/sched.rs` 再排入两个同优先级（3）、同片（2 次派发）的自旋线程，各自等到
  被切换进 3 次后记录并 `retire`；`dispatch` 统计「片内保持」（`keeps`）与「片用尽轮转」
  （`rotations`），只统计带时间片的线程。`BOOT_TAIL` 新增 `VANTHEOR sched: quantum `：
  `VANTHEOR sched: quantum slice=2 threads=2 turns=3,3 keeps=4 rotations=4`（`boot-release` 与
  `-smp 4` 的 `boot-smp` 逐字一致；任一自检线程没拿到 3 次切换或两个计数为 0 即停机）。
- 边界写进 `ROADMAP.md` 第 39 项：时间片是静态值，无动态调整/多级反馈/老化；`used` 为 8 位；
  用户进程仍走 `proc::preempt` 的独立路径，不读这里的 `quantum`，因此没有用户态 `nice`。
- `boot-wide` 的 `scheduler ready threads=6`/`kernel threads=6` 断言不受影响：四个自检线程都在该行
  打印之后入队，退休后槽位不计入就绪数。

## 2026-12-09 · 后续迭代：静态优先级调度与审计日志持久化

- 优先级策略：`crates/runqueue` 的线程槽新增 `priority: u8`（`allocate` 默认 0，新增
  `allocate_with_priority` 显式指定）。`pick` 先扫出本核就绪线程的最高优先级，再只在该
  级别内按 `cursor` 轮转，同级的被中断线程排在最后作为回退，所以高优先级线程不必等满一个
  轮转周期，而低优先级线程在高优先级线程可运行时拿不到 CPU。`steal` 先比可偷线程的优先级
  再比队伍长度，同一队列优取高优先级的可迁移线程（同级仍取最新）。新增 `retire(thread)`
  让线程完成后永久离开队列并释放槽位，`priority(thread)` 暴露优先级供报告与测试读取。
- 宿主测试：新增 5 项（高优先级抢占、低优先级等退休后才运行、同级共享轮转且低级别不插队、
  窃取取最高优先级、退休后槽位可被新优先级复用），`vantheor-runqueue` 共 15 项全绿。
- 启动自检：`kernel/src/sched.rs` 给两个不自迁移的线程分配优先级 1（低）与 2（高），各自
  记录首次运行的序号后调用 `retire` 退出；`main.rs` 在开中断前入队、4 个启动 tick 后校验。
  `BOOT_TAIL` 新增 `VANTHEOR sched: priority `：
  `VANTHEOR sched: priority high=2 low=1 first=high high_at=1 low_at=2 ran=2`（两次
  `boot-release` 运行顺序一致）。
- 边界写进 `ROADMAP.md` 第 37 项：静态优先级，无优先级继承/捐赠/老化、无时间片配额、
  无实时期限调度与用户进程优先级；`retire` 是线程自行退出而非内核回收栈，两个自检栈各
  8 KiB 按线程生命周期存在。
- 审计日志持久化：`kernel/src/audit.rs` 新增 `snapshot`（把保留事件按哈希链同款规范记录序列化）
  与 `verify_snapshot`（先比 SHA-256，再逐条校验字段数、kind/status 白名单与数字序号/tick）。
  `kernel/src/persist.rs` 的 `audit_persist` 由终端命令 `audit save` 触发，把快照与摘要写到
  `/boot/audit.log`、`/boot/audit.sha256`；`audit_restore` 在卷挂载后校验上一启动的快照，
  缺失记 `absent`、摘要或形状不符记 `corrupt` 并记一条失败事件。证据：`boot-audit-1` 的
  `VANTHEOR audit: persistence records=64 bytes=2051 digest=39efde3a… status=ok`，同一数据盘
  `boot-audit-2` 的 `VANTHEOR audit: restore records=64 digest=39efde3a… status=ok`，摘要与
  首次逐字相同；restore 行进 `BOOT_TAIL`，并由新增的 `boot-audit` 两启动场景断言。
- 回归：`python tools\vantheor.py test --timeout 60` 全量 **33 条 PASS**（`selfhost` 固定点 +
  32 个 QEMU 场景函数，新增 `boot-audit`），宿主单测全部 `test result: ok`（`vantheor-runqueue`
  15 项）。首轮在 `boot-power-cycle` 因宿主 `sendkey` 丢失一个字母（日志为
  `command="echo resued"`）超时，单场景重跑 PASS；其余场景首轮全过。`boot-smp` 的
  `pinned=2`、`migrated=2` 与存储区布局断言保持不变。

## 2026-12-09 · 后续迭代：差分补丁、DNS 解析与能力令牌

- OTA 差分补丁：新增 `crates/otadiff`（`vantheor-otadiff`，`#![no_std]`、无分配，只依赖
  `crates/integrity`）。补丁是 7 字节定宽指令流（`COPY{基址偏移,长度}` /
  `INSERT{字面量偏移,长度}`）加字面量块，`encode` 用贪心块匹配（≥8 字节共享串才成为
  `COPY`），头部带目标长度与目标 SHA-256；`apply` 检查越界/未知操作码/截断/长度不符，
  `apply_verified` 再比一次摘要，所以“重建出的字节不是目标”会被拒绝而不是报告成功。
  11 项宿主测试覆盖相同缓冲、改一字节、前后缀插入、空目标、4 KiB 镜像改两处仍复制
  ≥4000 字节、截断、未知操作码、越界、伪造摘要、输出过小与两种缓冲耗尽。内核
  `kernel/src/ota.rs` 的 `delta_demo` 在 3 KiB 合成镜像上编码/应用/验摘要，并把补丁体积
  与复制比例作为断言，`BOOT_TAIL` 新增 `VANTHEOR ota: delta `：
  `VANTHEOR ota: delta base=3072 target=3136 ops=8 copies=4 inserts=4 copied=3058 inserted=78 patch_bytes=134 verified=1`。
- DNS：新增 `crates/dns`（`vantheor-dns`，`#![no_std]`、无分配、无依赖）。`encode_query`
  写 RFC 1035 头部（id、递归位、QDCOUNT=1）与长度前缀 QNAME 加 QTYPE=A/QCLASS=IN，并
  拒绝空名、空标签、超 63 字节标签、非法字符与超 255 字节总长；`parse_response` 校验 id
  与 QR 位、跳过问题区与压缩指针名、逐条读 TYPE/CLASS/TTL/RDLENGTH，只保留 A/IN/长度 4
  的记录（CNAME 与 AAAA 被跳过），越界判 `BadRecord`、字段不全判 `Truncated`。9 项宿主
  测试含逐字节查询布局与五类非法名称。内核 `kernel/src/hw/e1000.rs` 先用编码出的查询自拼
  一条应答验证编解码（`dns selftest … address=93.184.216.34 status=ok`），再向 DHCP 租约
  里的解析器发真实查询：`boot-net` 实测 `VANTHEOR net: dns query name="example.com"
  server=10.0.2.3 id=0x5644 attempts=1 answers=2 address=172.66.147.243 status=ok`，无应答
  与空应答分别打印 `reason=no-response`/`reason=empty`。
- 能力令牌：新增 `crates/cap`（`vantheor-cap`，`#![no_std]`、无分配）。16 槽 `Table` 的
  `grant(端点, 权限)` 返回带槽位与代次的 `Capability`，`check(令牌, 需要权限)` 是唯一把
  令牌换成端点的入口；撤销只清 `used`、代次留给下一次 `grant` 递增，所以撤销前发出的令牌
  之后仍然无效（`Revoked`），未发放过的槽位返回 `Unknown`；`derive` 要求源令牌带 `GRANT`
  且新权限是子集（越权 `Escalation`、缺权 `Denied`），`revoke_endpoint` 一次清零一个端点
  的全部令牌。10 项宿主测试覆盖上述路径与表满回收。内核 `kernel/src/ipc.rs` 在独立通道上
  用写令牌发出 16 字节、用读令牌收下，再按端点撤销并确认旧令牌失效，`BOOT_TAIL` 新增
  `VANTHEOR ipc: capability channel=1 message=16 grants=3 live=0 revoked=3 denied=5 verified=1`。
- 构建与测试入口：`Cargo.toml` 成员、`kernel/Cargo.toml` 依赖与 `tools/vantheor.py` 的
  `host_tests()` 都加入三个 crate（新增依赖首次构建未带 `--locked`，之后恢复）。边界都写进
  `ROADMAP.md` 第 34–36 项：令牌不能跨进程传递、DNS 只有 UDP 明文 A 记录、差分补丁不落盘
  也不参与签名（签名仍覆盖整份 `Bundle` 规范编码）。
- 回归：`python tools\vantheor.py test --timeout 60` 为 **32 条 PASS**（`selfhost` 固定点 +
  31 个 QEMU 场景，`boot-net` 的 DNS 两条新断言全部命中），退出码 0；宿主单测新增
  `vantheor-otadiff` 11 项、`vantheor-dns` 9 项、`vantheor-cap` 10 项，其余 crate 仍为
  `test result: ok`。

## 2026-12-09 · 爻言值运行时、Linux 静态启动路径与可切换主题

- 爻言机器码后端的值运行时：新增 `crates/yaoyan/src/runtime.rs`，给机器码定义值表示（整数保持
  裸 i64；非整数为 `OBJECT_TAG | index`，`OBJECT_TAG = 0x7FFE_0000_0000_0000`，高 16 位等于
  `0x7FFE` 即判为对象，低 48 位是 `Vec<Value>` 句柄表下标，对象分配后不移动）与
  `#[repr(C)]` 的 `RuntimeAbi`（`runtime` 指针、常量表指针、`unit`/`unsure` 常量与 35 个
  `extern "sysv64"` 槽位）。槽位覆盖输出、转文、清单五件、长度/字节/截段/取字/认数/是数/缓冲转文、
  物三件、错误三件、算术、比较、与/或、二/一元、tick、读文、取参、装/弹处理器、修剪与加字段；
  错误文案与字节码 VM 逐字一致（`加 不能组合 X 与 Y`、`除零`、`整数溢出`、
  `` `点` 没有字段 `横` ``）。`machine.rs` 用 `bind_runtime(table)` 在装载期回填地址（与
  `bind_globals` 同一套补丁机制），把 `PUSH_STR`/`SAY`/`TO_TEXT`/`LIST_*`/`RECORD_*`/`FIELD_*`/
  `ERROR_*`/`SET_HANDLER`/`POP_HANDLER`/三值逻辑/文本相等降级为「`mov r11, imm64(表)` →
  `mov rdi, r11` → 对齐 `rsp` → `call [r11+32+8*n]`」，函数帧多留两个 scratch 槽（造物中间记录、
  调用前 `rsp`）；`试` 的捕获地址用 `lea rsi,[rip+disp32]` 补丁，raise 写 `[rbp-8*(slot+1)]` 后
  长跳转回 `失` 段，函数返回前 `TRIM` 弹出本帧处理器。宿主测试新增 10 个值映像用例，直接执行
  生成的机器码并与字节码 VM 逐条比对输出，`vantheor-yaoyan` 共 72 项单测全过。
  `crates/yaoc` 的 `原生` 在 `Image::needs_runtime()` 为真时明确拒绝并报出调用点与常量数，
  ELF 映像尚未携带运行时，纯整型程序照旧可独立启动。
- Linux 兼容层静态 libc 启动路径：`kernel/src/linux.rs` 布置 argc/argv/NULL/envp/NULL/auxv 入口栈，
  auxv 写 12 对（`AT_PAGESZ`/`AT_PHDR`/`AT_PHENT`/`AT_PHNUM`/`AT_ENTRY`/`AT_UID`/`AT_EUID`/
  `AT_GID`/`AT_EGID`/`AT_SECURE`/`AT_RANDOM`/`AT_EXECFN`）加 `AT_NULL`；因映像头页不在首个
  `PT_LOAD`，`AT_PHDR` 指向入口栈顶下方的程序头副本（用户态读回 `p_type == 1` 即为有效）；
  `AT_RANDOM` 为 16 字节 TSC 播种 xorshift 且要求非零。新增 `SYS_MUNMAP`（真清 PTE、flush 并
  归还帧）、`SYS_RT_SIGACTION`/`SYS_RT_SIGPROCMASK`（no-op 语义返回 0）与 `SYS_READLINK`
  （`/proc/self/exe` 答 `/init`）。`kernel/userland/linux_smoke.rs` 换成 `global_asm!` 的
  `_start`（`mov rdi,rsp` → `and rsp,-16` → `call linux_start`）逐项校验，失败以 `0x90+n` 退出。
  证据：`VANTHEOR linux: auxv entries=12 phdr=0x800001fe00 stack=0x800001fef0`、
  `startup signals=3 munmap_pages=1 exec_path=5`、`compat verified syscalls=23 exit=0
  mmap=0x8000040000 brk=0x8000102000 tid_cleared=1 random=16`。
- 美观最小切片升级为可运行时切换的主题：`kernel/src/gfx/mod.rs` 把原来的 11 个颜色常量整理成 26 个
  语义角色的 `Palette`（壁纸、面板、Dock、窗口、标题、文字、侧栏、阴影、终端/面板/编辑器底色与编辑器
  语法色），暗色取值与原常量逐字节相同，所以默认帧不变；`palette()` 按 `AtomicBool` 返回当前方案，
  `toggle_theme()` 翻转并返回新状态，`theme_name()` 给终端与串口输出 `LIGHT`/`DARK`。所有绘制点都读
  `palette()`，切换不改几何、下一次重绘直接换色。终端命令 `theme`（原生 `主题`、`:ti`）经 `shellcmd`
  归一后调用 `toggle_theme()`，回复 `THEME LIGHT`/`THEME DARK`。另保留 `Theme { dark, light }`
  （surface/text 成对翻转，`raised(level) = mix(surface, accent, level, 16)`）、`scale_for(width, height)`
  （宽 ≥2560、高 ≥1600 或像素数 ≥5,000,000 时 2×）与 `Motion { from, to, millis }` 的 smoothstep 采样；
  启动自检 `aesthetics_selftest()` 在暗/亮主题下各画 16×16 瓦片并从 MMIO 读回算 FNV 校验和，再校验
  HiDPI 前缀宽度翻倍与动画从 0 到 100（200 ms）在 0/100/200 ms 的三次采样为 0/50/100。证据：
  `VANTHEOR gfx: theme dark=0xfb5d679cae854a25 light=0x35ecc19ef373a825 scale=1 hidpi=2 motion=0/50/100 ok=1`；
  `boot-shell` 在真实会话里连按两次 `theme`，串口依次为
  `command="theme" reply="THEME LIGHT" ... frames=132 ... theme=LIGHT` 与
  `command="theme" reply="THEME DARK" ... frames=143 ... theme=DARK`，帧数递增说明两次切换都触发了重绘。设置窗口
  另提供 `T` 键入口（面板最后一行为 `THEME DARK`/`THEME LIGHT`），`boot-release` 的
  `VANTHEOR apps: theme switch light=1 dark=1 repaint=1` 是设置窗口路径的证据：第一次按 `T` 后 Dock 像素改变、
  第二次按 `T` 后像素回到原值，说明切换真的落在帧缓冲而不是只改名义状态。配色与对比度审计已抽到
  新 crate `crates/theme`（`vantheor-theme`，`#![no_std]`、只依赖 `core`）：`Palette`/`DARK`/`LIGHT`
  与 WCAG 2.1 的 `relative_luminance`/`contrast_ratio` 同处一个 crate，5 项宿主测试断言正文、次文字
  与状态绿在所有承载表面上 ≥4.5:1、编辑器语法色（行号除外）≥4.5:1、行号 ≥2.0:1，且 26 个角色在两套
  方案中互不相同（`test result: ok. 5 passed`）。
- 回归：`python tools\vantheor.py test --timeout 60` 为 **32 条 PASS**（`selfhost` 固定点 +
  31 个 QEMU 场景）；宿主单测 `vantheor-yaoyan` 72 项、全仓各 crate `test result: ok`。

## 2026-12-09 · TLS 1.3 客户端与自研工具链

- TLS 1.3 客户端：新增 `crates/tls`（`vantheor-tls`，`#![no_std]`、无分配，只依赖
  `crates/integrity` 的 SHA-256）。密码学原语全部自研并在宿主测试里比对公开向量：HMAC-SHA256
  （RFC 4231）、HKDF-Extract/Expand 与 `HKDF-Expand-Label`（RFC 5869）、ChaCha20（RFC 8439 §2.4.2）、
  Poly1305（26 位肢体、`2^130-5` 约减、末端补位）、ChaCha20-Poly1305 AEAD（RFC 8439 §2.8.2，含篡改
  拒绝）、X25519（radix-2^51 域运算 + 蒙哥马利阶梯，RFC 7748 两组向量）；握手只声明
  `TLS_CHACHA20_POLY1305_SHA256` + `x25519` + TLS 1.3，按 RFC 8446 §7.1 推导握手/应用密钥、校验
  服务端 `Finished`、发兼容 `ChangeCipherSpec` 与客户端 `Finished`；记录层把多个握手消息从记录中
  拆开重组。除 11 项向量测试外，新增互操作用例 `handshake_against_a_real_tls13_server`：现场启动
  `tools/tls_server.py`（OpenSSL 3.5.7、自签 EC 证书、最低 TLS 1.3），断言协商到
  `TLS_CHACHA20_POLY1305_SHA256`/`TLSv1.3`、服务端解出明文请求、客户端解出 `HTTP/1.0 200 OK`。
  内核侧 `kernel/src/hw/e1000.rs` 新增阻塞式 TCP 字节流 `StreamTcp`（独立于事件驱动的两个端点，
  实现 `vantheor_tls::Stream`，启动路径上直接轮询收发环、按序 ACK、SYN 重发上限 3 次），`tls_demo`
  连 `10.0.2.2:4443` 完成握手、发请求、解密响应并关闭。`boot-net` 新增断言：
  `VANTHEOR tls: connect target=10.0.2.2:4443 local_port=45001 status=ok`、
  `handshake cipher=0x1303 group=x25519 key_share=32 server_finished=1 client_finished=1 ... random=tsc server_auth=finished-only status=ok`、
  `request bytes=40 sent=yes`、`response bytes=51 text="HTTP/1.0 200 OK..Content-Length: 12....VANTHEOR-TLS" status=ok`、
  `close sent=yes acknowledged=..`；同一场景启动 `tools/tls_server.py`，断言它打印
  `CIPHER=TLS_CHACHA20_POLY1305_SHA256 VERSION=TLSv1.3`，并把解出的明文请求写到
  `build/boot-net.tls-request.bin` 供测试逐字节比对，两个方向都有证据。边界：**不校验证书链**
  （无 X.509、主机名、有效期与吊销，对端身份只由 `Finished` 证明，日志写 `server_auth=finished-only`）；
  只有客户端、只有 TLS 1.3、只有 x25519 + ChaCha20-Poly1305；无会话恢复/0-RTT/ALPN/客户端证书；
  随机数来自 TSC 而非 CSPRNG；阻塞连接无重传超时与拥塞控制。
- 自研工具链：新增 `crates/vasm`（`vantheor-vasm`，`#![no_std]` + `alloc`）——手写 x86-64 汇编器
  （`.text`/`.rodata`/`.data`、标签、`.global`、`.byte`/`.quad`/`.ascii`/`.string`；64 位整数算术与
  比较、`setcc`、`push`/`pop`、`lea` RIP 相对、`mov` 寄存器/32 位立即数/`[base+disp32]`、`movzx`
  `al` 与 `[base+index]`、条件与无条件跳转、`call`/`ret`/`int`）与静态 ELF64 链接器（`.text` 放在
  `0x0000_0080_0000_0000` 可读可执行、`.rodata` 只读、`.data` 可写，各自独占一页；只写非空
  `PT_LOAD`，因为加载器拒绝 `memsz == 0`；回填 32 位 PC 相对与 64 位绝对地址），13 项宿主测试
  逐字节核对编码（含 SIB/disp32）、前向标签、重复/未定义标签、缺入口与 ELF 头。新增 `crates/vacc`
  （`vantheor-vacc`）——C 子集编译器：`int`/`char`/`void` 与指针、函数与原型、局部变量、`if`/`else`、
  `while`、`return`、赋值与 `== != < <= > >= + - * / % && || !`、`[]` 字节取值、字符串字面量去重；
  调用走 System V 寄存器序（最多 6 个），`write`/`exit` 内建成 `int 0x40`，演示因此不需要 libc，
  12 项宿主测试覆盖帧布局、参数落栈、短路标签、`idiv`、`rodata` 去重与错误行号。`kernel/build.rs`
  在构建期调用两者把 `kernel/userland/toolchain_demo.c` 编成 ELF（不调用任何系统 C 编译器、汇编器
  或链接器），经 `cargo:rustc-env` 交给 `kernel/src/toolchain.rs`，由 `proc::spawn` 放进真实调度器，
  终端命令 `toolchain` 触发。新增 `boot-toolchain` 场景，断言
  `image bytes=12288 measured=12288 functions=2 strings=2 entry=main compiler=vacc assembler=vasm linker=vld`、
  `queued pid=1 name=c-demo`、程序自己打印的 `VANTHEOR toolchain: hello from C` 与 `loop sum=55`
  （`while` 累加 1..10 并由 `if` 判定）、以及 `proc: exit pid=1 status=0`。边界：无预处理器、无全局
  变量与 `.bss`、无 `struct`/`union`/`enum`/`typedef`、无 `for`/`switch`/`break`/`continue`、无函数
  指针与变参、无浮点与 SSE、无优化器、无调试信息、无共享库与动态链接。
- 回归与文档：`host_tests` 纳入 `vantheor-tls`/`vantheor-vasm`/`vantheor-vacc`/`vantheor-hal`，
  QEMU 场景 30 → 31（新增 `boot-toolchain`）；全量 `python tools\vantheor.py test --timeout 60`
  为 **32 条 PASS**（`selfhost` 固定点 + 31 个 QEMU 场景），宿主单测另计且全部 `test result: ok`。
  同步更新 ROADMAP（新增第 32、33 项）、README、ARCHITECTURE、TESTING。

## 2026-12-09 · IPv6 控制面、拼音输入法、架构 HAL 边界

- IPv6（`kernel/src/hw/e1000.rs`）：在 IPv4 的收发环上加独立控制面。MAC 经 modified EUI-64 生成
  `fe80::/64` 链路本地地址；发 Router Solicitation，解析 Router Advertisement 的源链路层地址、前缀信息与
  MTU 选项，按通告 `/64` 组成全球地址；slirp 不回应 RS 时退回静态 `fec0::/64` 并在日志标
  `source=static`。`NDP_CACHE` 8 条（轮换替换，`NDP_HITS`/`NDP_MISSES` 计数），`ndp_resolve` 先查缓存，
  再向 solicited-node 组播发 Neighbor Solicitation，后端不答时用 IPv4 ARP 学到的下一跳 MAC 重试一次
  （日志 `next_hop=arp-hint`）。反方向也实现：收到针对本机地址的 NS 时回 Neighbor Advertisement
  （Solicited+Override、带 Target Link-Layer 选项，`NDP_SOLICITATIONS` 计数）。ICMPv6 echo 与 UDPv6
  都按 IPv6 伪首部算校验和，回包必须折叠为 0 才接受；`ipv6_frame_selftest` 用内存报文验证头部往返、
  RA/NA 解析与两种校验和（`checks=5/5`）。把 `RCTL` 的 MPE 位打开，组播帧才能进环（NDP 应答走
  `33:33:..`）；IPv6 帧不再进入 IPv4 帧队列与 IPv4 计数，避免干扰既有的中断自检。`boot-net` 新增断言
  `ipv6 selftest checks=5/5`、`ipv6 global ...`、`ipv6 ndp target=...`、`icmpv6 echo ...`、
  `udp6 echo ...`、`ipv6 summary ... solicitations_answered=N`，并给 QEMU 加
  `-object filter-dump` 抓 `build/boot-net.pcap`，解析后要求两个方向都真的出现：本机发出的 NS（ICMPv6
  135）、应答的 NA（136）与来自对端的 IPv6 帧。边界：**slirp 应答 NS 之后仍不回送 ICMPv6 echo 与 UDP
  数据**，日志写 `reply=absent` / `status=unavailable`，没有端到端数据面证据；无扩展头、分片、DAD/SLAAC、
  多路由器与地址生命周期。
- 拼音输入法：新增 `crates/ime`（`vantheor-ime`，`#![no_std]`、无分配、无依赖），`Composer` 保存
  ≤16 字节拼音缓冲与每页 8 个候选，`feed(Key, table)` 返回 `Action::{Pending, Commit, Consumed, Pass}`；
  空格提交首候选、数字选当前页、回车提交、Esc 取消、退格缩短，翻页夹紧不环绕，20 项宿主测试覆盖前缀
  匹配、跨页选字、取消/退格与溢出。新增 `tools/gen_pinyin.py`：从 `kernel/src/gfx/cjk.rs` 的 408 个
  点阵字用 `pypinyin` 取首读音（无调、只保留 `[a-z]+`），按（音节，码点）排序生成
  `kernel/src/gfx/pinyin.rs` 的 389 条 `(&str, u32)`；缺的 19 个都是标点/符号，重跑输出字节一致。
  内核侧 `kernel/src/apps.rs` 只在终端窗口接管输入：`Ctrl+Space` 切换，组合态按键先给 `Composer`，
  提交的码点编码成 UTF-8 写进终端缓冲；`gfx::draw_terminal` 在输入行下方画组合串、编号候选与页码。
  新增 `boot-ime` 场景：QEMU monitor 真实发 `ctrl-spc`、`lie`、`1`、回车、`ctrl-spc`，串口出现
  `ime: active=1 text="lie" candidates=1 page=1/1 first=列`、`commits=1` 与
  `VANTHEOR session: command="列" reply="etc/ readme.txt apps/ home/ "`——汉字命令名第一次由键盘输入
  并执行。边界：单音节前缀查表，无词组/整句、词频、多音字上下文与自造词；内核未把翻页键接到方向键；
  输入法只接终端，编辑器窗口仍是 ASCII。
- 架构 HAL：新增 `crates/hal`（`vantheor-hal`，`#![no_std]`）定义 `Target`（`X86_64`/`AArch64`/
  `RiscV64`，只有 `x86_64` 的 `implemented()` 为真）与 `Platform` trait（页大小、CPU 标识、tick、
  端口 I/O、中断状态），`Stub` 是宿主测试用的确定性实现（6 项测试）。`kernel/src/arch/hal.rs` 用
  `static PLATFORM: X86_64` 接上 `apic::id`、`sched::timer_ticks`、RFLAGS.IF 与 4 KiB 页，启动打印
  `VANTHEOR arch: hal target=x86_64 page=4096 cpu=.. ticks=.. ports=io interrupts=off`，该行已进
  `BOOT_PREFIX`（单核与 `-smp 4` 都断言）。边界：**只有 x86_64 有实现**；镜像格式、分页、异常入口与
  启动协议仍是 x86_64 专属，QEMU 套件没有 `qemu-system-aarch64`/`qemu-system-riscv64`，AArch64 与
  RISC-V 只记录方向，不声明多架构启动。

## 2026-12-09 · OTA 与恢复环境：签名更新包、跨启动确认与尝试上限回退

- 新增 `crates/ota`（`vantheor-ota`，`#![no_std]`、无分配、只依赖 `crates/integrity` 的 SHA-256）：
  `Bundle` 描述一次更新（代次 + 最多 6 个文件，每个文件带路径、32 B 摘要与字节数），`encode` 产出
  规范字节（代次、条目数，随后每条路径以 `0xFF` 结束、32 B 摘要、字节数），签名覆盖的就是这份字节。
  验签是钩子 `set_verifier(fn(&Bundle, &[u8; 64]) -> bool)`，crate 自身不持有密钥：未配置校验器或
  签名全零判 `Unsigned`，校验器返回假判 `BadSignature`。
- `Updater` 保存「已确认代次（floor）、待试代次（pending）、已用尝试次数（tries）」：`stage` 拒绝
  `generation <= floor`（防回滚 `AntiRollback`）、拒绝在上一次更新尚未确认时再排一次（`InFlight`）、
  仍要求签名先通过；`begin_boot` 每次启动给待试代次记一次尝试，超过 `MAX_ATTEMPTS=2` 就丢弃它并返回
  `Boot::RolledBack{generation, attempts}`；`confirm` 只有在有待试代次时才把它提升为 floor；`rollback`
  可显式丢弃。`journal` 是 20 字节记录（floor、pending、tries、前 12 字节的 SHA-256 前 8 字节校验），
  `restore` 对损坏记录返回 `None`，因此坏日志不会被当作可信状态；计数器 `staged`/`confirmed`/`rollbacks`/
  `rejections` 由更新器自身累加。
- 11 项宿主测试覆盖：规范编码绑定代次/文件且稳定、空路径与条目溢出、未签名/伪造签名/未配置校验器、
  代次回滚与等于 floor、在途更新拒绝、空表启动、两次尝试后回退且 floor 不变、确认推进 floor 且无待试
  代次时返回 `None`、显式回退、日志往返与三种损坏（校验字节、长度、非法尝试数）、各计数器与错误名。
- 内核侧新增 `kernel/src/ota.rs`：加载 `/home/ota/journal`（坏或缺失则用出厂代次 1）→ 在独立更新器上
  跑失败路径（排入代次 3、三次启动都不确认 → `RolledBack` → 恢复例程重写最近可用载荷并逐个回读比对）→
  按日志状态分支：
  - 空闲：拒绝全零签名（`unsigned`）、改一个字节的签名（`bad-signature`）与**正确签名但更旧**的代次
    （`anti-rollback`），然后用真实签名排入代次 2，写入两个载荷文件并回读比对摘要，调用
    `persist::stage_next` 把**另一个启动槽**排为下次启动目标，最后保存日志并回读；
  - 有待试代次：把盘上载荷逐条与包内摘要比对，全部一致才 `confirm` 并推进 floor，否则回退并走恢复例程。
- `kernel/src/persist.rs` 新增 `stage_next`（把非活动槽排为下次启动并保存启动记录）与 `pending_slot`，
  OTA 因此复用既有 A/B 启动槽状态机：更新写入载荷 → 排槽 → 下次启动才确认，未确认的槽由
  `BootSlot::begin` 在尝试上限后回滚。
- 新增 `boot-ota` 场景（同一块 8 MiB 数据盘连续两次启动）：第一次 `journal ... source=default`、
  `rollback generation=3 attempts=2 state=rolled-back`、
  `VANTHEOR recovery: reason=attempt-limit generation=3 restored=1 files=2 verified=2`、
  `boot state=idle floor=1`、三条拒绝行、`apply generation=2 files=2 verified=2 bytes=55`、
  `staged generation=2 slot=B journal=saved`、`summary floor=1 pending=yes staged=1 confirmed=0 rollbacks=0 rejections=3`；
  第二次 `VANTHEOR persist: state boots=2 slot=B pending=B result=pending`、
  `journal floor=1 pending=2 tries=0 source=volume`、`boot generation=2 attempt=1 state=pending`、
  `confirmed generation=2 floor=2 journal=saved`、`summary floor=2 pending=none staged=0 confirmed=1 rollbacks=0 rejections=0`。
  这证明日志跨重启保留、待试代次被计数、载荷在确认前重新校验、floor 只在确认后前移。
- 三条 `kind=persist` 事件（`stage-generation`/`confirm-generation`/`rollback-scratch` 与 `restore-floor`）
  进入自证账本；无数据盘时打印 `VANTHEOR ota: unavailable reason=no-volume state=memory-only` 并继续启动。
- 边界：更新替换的是数据区里的载荷文件，**不是**引导介质上的内核/加载器镜像（内核仍无写引导介质的
  路径），所以没有镜像级 A/B 系统更新；没有下载器、差分补丁、断点续传、带宽/重试策略、灰度与回滚窗口
  配置、更新通道与元数据服务；恢复环境是内核内的一段例程而不是独立分区或独立内核；签名密钥由 TSC 经
  xorshift 派生（不是 CSPRNG）；日志只带 floor/pending/tries，不带更新历史与失败原因列表。
- 全量回归 `python tools\vantheor.py test --timeout 60`：30 条 PASS（宿主单测含新增 `vantheor-ota` 11 项 +
  `selfhost` 固定点 + 29 个 QEMU 场景，含新增的两次启动 `boot-ota`）。

## 2026-12-09 · 软件包管理与应用商店：依赖求解、签名清单、升级与回滚

- 新增 `crates/package`（`vantheor-package`，`#![no_std]`、无分配）：定长包目录 `MAX_PACKAGES=12`，
  每个包最多 `MAX_DEPS=4` 个直接依赖；`Version` 为 `major.minor.patch`，按字段比较，`Version::parse`
  只接受三段十进制（`1.0`、`1.0.0.1`、`1..0` 都是 `None`）。目录允许同名多版本（同一 `(名字, 版本)`
  第二次 `add` 是 `Duplicate`），查询总是取**最高版本**，因此「仓库更新」就是再 `add` 一个新版本。
- 安装是「先规划、后提交」：`install` 递归解析依赖、按拓扑顺序把依赖排在被依赖者之前，只有一个包
  都没有缺时才逐条写入已装表；解析失败（缺依赖 `MissingDependency`、已装版本低于 `min`
  `DependencyVersion`、目录里最高版本低于 `min`、依赖环 `Cycle`）不会留下半个安装。返回本次安装的
  包数，计数按包逐个累加而不是按调用累加。
- 签名清单校验是**钩子**：`set_verifier(fn(&Manifest, &[u8; 64]) -> bool)`，校验的是
  `encode` 出的规范字节（名字、版本、字节数、依赖表，`0xFF` 分隔变长字段）而不是调用方手里的副本。
  未配置校验器、或签名全零，一律 `Unsigned`；校验器返回假是 `BadSignature`。crate 本身不持有任何密钥。
- 卸载先查反向依赖：还有别的已装包依赖它时返回 `InUse`；成功卸载后表内压实，安装顺序仍可观察。
  升级只接受比已装版本更高的目录版本（否则 `NoUpgrade`），会把新版本引入的依赖一并安装，并把被替换
  的清单留在槽位里；`rollback` 恢复它，若某个已装包要求的最低版本高于被恢复版本则拒绝（`DependencyVersion`），
  第二次回滚是 `NoRollback`。计数 `installs`/`upgrades`/`removals`/`rollbacks`/`denials` 全部由仓库自身累加。
- 13 项宿主测试覆盖：版本解析/比较/显示、目录拒绝（空名/重复/依赖过多/自依赖）与同名新版本、
  依赖先装、重复安装、未签名与伪造签名、缺依赖不留痕迹、最低版本强制、依赖环、卸载拒绝与放开、
  升级→回滚→再回滚、升级引入新依赖与伪造签名、依赖者阻止回滚、规范编码绑定名字/版本/依赖且稳定。
- 内核侧新增 `kernel/src/package.rs`：在账户自检之后发布 7 条目录项，安装 `studio` 时解析出
  `base → gfx → studio` 的依赖顺序（`count=3`），随后逐条演示拒绝路径——未签名 `mail`、伪造签名
  `mail`、`tool` 要求 `base>=2.0.0` 而当前是 1.0.0、`cyc-a`/`cyc-b` 互相依赖、`studio` 仍在时卸载 `base`；
  再通过一次「目录刷新」（`add` 新版本 `gfx 1.2.0`）完成升级，回滚到 1.1.0 并证明第二次回滚被拒，
  最后卸载 `studio` 留下两个依赖。签名用 TSC 经 xorshift 派生的每启动 Ed25519 密钥（明确声明不是
  CSPRNG），校验器把同一把公钥交给仓库，因此签名路径是真的 Ed25519 验签而不是比较摘要。
- 新增 10 条串口证据行，其中 4 条进 `BOOT_TAIL`（28 个 QEMU 场景全部断言）：
  `VANTHEOR package: install name=studio count=3 order=base,gfx,studio`、
  `VANTHEOR package: reject name=base reason=in-use`、
  `VANTHEOR package: upgrade name=gfx from=1.1.0 to=1.2.0`、
  `VANTHEOR package: summary installed=2 installs=3 upgrades=1 removals=1 rollbacks=1 denials=6`；
  另有三条 `kind=boot subject=package` 事件（`install-studio`/`reject-unsigned`/`reject-in-use`）
  进入自证账本，随 `VANTHEOR attest` 哈希链离线可校验。汇总行的每个数字都从包仓库读回，
  结束时的已装数不等于 2 或 `studio` 仍在表里即停机。
- 边界：没有归档格式、下载器、增量补丁与磁盘上的安装数据库，清单与它们描述的载荷都编进镜像；
  没有应用商店 UI、评分/评论/截图，没有按用户或按组的安装权限，没有版本冲突时的多版本共存与并行安装，
  没有安装脚本与触发器，没有网络源与镜像校验。以上都不声明。
- 全量回归 `python tools\vantheor.py test --timeout 60`：29 条 PASS（宿主单测含新增
  `vantheor-package` 13 项 + `selfhost` 固定点 + 28 个 QEMU 场景）。

## 2026-12-09 · 用户与账户管理：密码哈希、锁定策略与 MFA 状态机

- 新增 `crates/account`（`vantheor-account`，`#![no_std]`、无分配）：定长账户表（`MAX_USERS=8`、
  每账户最多 4 个组），每个账户保存名字、8 B 盐、32 B 密码摘要、组列表、失败计数、锁定截止 tick 与
  可选 MFA 密钥。密码摘要 = `SHA-256(盐 || 密码)` 后再迭代 512 轮 `SHA-256(摘要 || 盐)`（复用
  `crates/integrity` 的 SHA-256，因此宿主与内核跑同一份实现）。盐与 MFA 密钥由调用方提供：这个 crate
  既不读时钟也不产生熵。
- 认证是一台状态机：`login` 要么直接开会话（`Stage::Authenticated`），要么返回
  `Stage::Challenge` 并把会话**留空**，只有 `verify(六位码)` 才能把挑战变成会话。一次码由
  `totp(密钥, step)` 生成（`SHA-256(密钥 || step_be)` 前 4 字节取模 10⁶），接受当前步与上一步，
  并把已接受的步记在账户上——同一份码二次输入是 `ReplayedCode`。挑战有 `CHALLENGE_TICKS=50` 的
  有效期，超时返回 `ChallengeExpired` 且不建会话。
- 密码策略 `check_password`：8–64 字节、至少一个字母与一个数字、不含空格与控制字符、不得等于账户名；
  注册与改密都先过策略再落表，所以被策略拒绝的注册**不会占用槽位**。
- 失败与锁定：连续 3 次密码错误即锁定账户 `LOCKOUT_TICKS=100` 个 tick，锁定期内即使密码正确也返回
  `Locked`；`state(name, now)` 给出 `Active` 或 `Locked{until}`，`unlock` 清计数与截止 tick。
- 组与授权：`in_group(name, group)` 查成员关系，`authorize(group)` 只对**当前会话**的账户判定，
  未登录时一律为假。`switch` 换账户时先丢弃旧会话再校验新凭据（失败即无人登录，不保留旧身份）；
  `set_password` 要求先证明当前密码，再按同一策略检查新密码。计数接口 `logins`/`denials`/`lockouts`/
  `policy_rejections`/`challenges`/`mfa_logins` 全部由表自身累加。
- 14 项宿主测试覆盖：无 MFA 登录、错密码计数与成功清零、第三次失败锁定 + 到期可用、提前解锁、
  策略拒绝（过短/无数字/无字母/空格/控制字符/超长）、组授权随会话变化、MFA 挑战→码→会话、错误码
  不破坏挑战、挑战超时、码不可重放而下一步可用、切换失败即登出、改密需当前密码且旧密码失效、
  注册拒绝路径（空名/重名/组过多/表满）、未知账户查询与 `totp` 步进。
- 内核侧新增 `kernel/src/account.rs`：启动末尾（服务表之后、审计转储之前）注册 `admin`（组
  `admin`/`audit`，启用 MFA）与 `guest`（组 `users`），盐与 MFA 密钥取自 TSC 经 xorshift 搅拌的
  每启动字节（明确声明不是密码学 RNG），然后按顺序走完整条路径：错密码 → 正确密码得到挑战 →
  用当前步的码开会话 → 组授权（`audit=1 users=0`）→ 注销 → `guest` 三次失败被锁 → 管理员解锁 →
  `guest` 登录 → 切换到 `admin`（需下一步的码）→ 改密（错当前密码与弱密码都被拒，旧密码失效）。
- 新增 10 条串口证据行，其中 4 条进 `BOOT_TAIL`（28 个 QEMU 场景全部断言）：
  `VANTHEOR account: deny user=admin reason=bad-password failures=1`、
  `VANTHEOR account: mfa user=admin state=challenge`、
  `VANTHEOR account: lockout user=guest failures=3 until=...`、
  `VANTHEOR account: users=2 logins=4 denials=7 lockouts=1 policy=2 challenges=2 mfa=2 session=none`；
  另有三条 `kind=boot subject=account` 事件（`deny-bad-password`/`login-admin-mfa`/`lockout-guest`）
  进入自证账本，随 `VANTHEOR attest` 哈希链离线可校验。汇总行的每个数字都从账户表读回，账户数不等于 2
  或启动结束时仍有会话即停机。
- 边界：账户只在内存里、每次启动重新建立，没有落盘的账户数据库；没有控制台登录提示、没有按用户隔离的
  文件权限与进程属主、没有 PAM/会话总线、没有密码过期与历史、没有真正的 TOTP 时间源（步长取自
  100 Hz 调度 tick 而非墙钟）、没有硬件令牌与恢复码；盐与密钥来自 TSC 搅拌而非 CSPRNG。
- 全量回归 `python tools\vantheor.py test --timeout 60`：29 条 PASS（宿主单测含新增
  `vantheor-account` 14 项 + `selfhost` 固定点 + 28 个 QEMU 场景）。

## 2026-12-09 · SMP 收尾：每核运行队列、线程窃取与跨核唤醒

- 新增 `crates/runqueue`（`vantheor-runqueue`，`#![no_std]`、无分配、无第三方依赖）：每核运行队列的
  **策略**表。`MAX_CPUS=64`、`MAX_THREADS=64`、`STEAL_THRESHOLD=2`；`allocate(cpu, 可迁移)` 把线程挂到
  某个核的队列，`set_current` 标记某核正在跑谁，`dispatch(cpu)` 先让被中断的线程重新可运行、再按
  轮转顺序挑本队列的下一个（`Decision::Keep` 表示维持原上下文、`Switch(index)` 表示换成该线程），
  只有本队列**无人在等**时才 `steal(cpu)`：从「等待 ≥2 个线程」的最忙队列里取一个**可迁移**线程
  （优先取最新创建的那个），迁移与窃取分别计数。`pinned` 线程永不移动。10 项宿主测试覆盖空表、
  首次切换、轮转顺序（含被打断线程重新排到队尾）、独占时不切换也不计数、窃取阈值、固定线程不迁移、
  优先窃取最新线程、每核独立计数、跨队列放置与非法索引/表满拒绝。
- 内核侧 `kernel/src/sched.rs` 重写为「每核队列 + 机器状态」：`SCHED` 一把锁同时保护 `Vec<Slot>`
  （每线程的 `saved_rsp` 与 `ticks`）和 `Queues`（归属/运行中/可迁移/游标/每核 dispatch 计数），
  因此线程不会同时出现在两个核上。`spawn` 固定在当前核（启动线程与 IPC 线程，设备初始化的顺序
  依赖它），`spawn_shared` 挂在当前核但可被窃取，`spawn_on(entry, stack, cpu)` 直接放到指定核的队列
  并在跨核时发唤醒 IPI。
- AP 不再是「只跑 idle + 两个中断」：`trap.rs` 的 0x22 分支先累加每核 tick，再把中断帧交给
  `sched::on_ap_timer`，由 AP **自己的运行队列**决定返回哪个栈指针——与 BSP 的定时器路径完全同构，
  所以 AP 真的在执行内核线程（`idle_ticks=1034` 即被迁移线程在 AP 上累计的 tick）。
- 新增 IPI 向量 `0x24`（`WAKE_VECTOR`）与 `smp::wake(cpu)`：`spawn_on` 把线程放到别的核后立刻唤醒它，
  不必等下一个 10 ms 周期；`smp` 另加 `bsp_index`/`is_online`/`online_count`/`first_ap` 查询。
  BSP 判定改为「当前核索引 == BSP 索引」，因此用户进程抢占只在 BSP 上发生。
- 启动拓扑：第 1 个额外线程用 `spawn_on` 放到第一个 AP 并被 IPI 唤醒，其余 3 个用 `spawn_shared` 留在
  BSP，于是**空闲的 AP 必须靠窃取**才能拿到工作——这正是负载均衡的可观测证据。
- 新增两条串口行：`VANTHEOR sched: queues cpus=<在线核数> dispatched=<核:次数,...> migrated=<n> steals=<n> pinned=<n>`
  与 `VANTHEOR sched: wake ipi sent=<n> received=<n>`，均已加入 `BOOT_TAIL`（单核与 `-smp 4` 都断言）。
  内核自检：任何在线核 `dispatched==0` 即停机；`cpus>=3` 时 `migrated==0` 停机；`received>sent` 停机；
  `cpus>=2` 时 `sent==0` 停机。
- 证据（`-smp 4`）：`ap online=3 cpus=4`、`ap ticks=1:313,2:312,3:311 stalled=0`、`shared=936 per_cpu=936 lag=0`、
  `VANTHEOR sched: queues cpus=4 dispatched=0:312,1:1,2:1,3:1 migrated=2 steals=2 pinned=2`、
  `VANTHEOR sched: wake ipi sent=1 received=1`、`scheduler: kernel threads=6 limit=64 idle_ticks=1034`、
  `preemption verified switches=315 a=4 b=104`、`stability: soak ticks=300 switches=300 ... heap_delta=0 frame_delta=0`。
  单核（`boot-release`）为 `queues cpus=1 dispatched=0:318 migrated=0 steals=0 pinned=2`、`wake ipi sent=0 received=0`。
- 顺带修掉新调度暴露的一个 S3 缺陷：唤醒后 CPU 从复位状态起来，`IA32_GS_BASE` 被清空，而定时器现在
  每次中断都要读 `gs:[0]` 取核索引，于是唤醒后第一个 tick 就 `#PF cr2=0`。`smp::reinstall_gs()` 在
  `after_wake` 里重装 per-CPU 基址（串口新增 `VANTHEOR power: resumed percpu=gs`），`boot-power-cycle`
  恢复为通过（`boots=2 ... guest_resumed=1`，唤醒后 `echo resumed` 仍有回复）。
- 全量回归 `python tools\vantheor.py test --timeout 60`：29 条 PASS（宿主单测含新增 `vantheor-runqueue`
  10 项 + `selfhost 固定点成立` + 28 个 QEMU 场景）；`boot-smp` 额外严格解析新行并要求「4 个核的
  dispatched 全部 >0、migrated ≥1、steals == migrated、pinned == 2、wake sent/received ≥1」。
- 边界：调度仍无优先级、无截止期、无线程退出与槽位回收，线程只能把自己停驻；窃取只在「本核没有可跑线程 +
  受害者等待 ≥2」时发生（不做周期再平衡、不做 NUMA/缓存亲和）；跨核 `shm` 可见性与用户进程多核调度
  仍未做，用户进程依旧只在 BSP 上抢占；`boot-smp` 的断言只看「每个 AP 至少 dispatch 一次 + 至少一次迁移」，
  不承诺特定的分配比例。

## 2026-12-09 · 系统服务管理：依赖拓扑启动、失败联动与启动账本

- 新增 `crates/service`（`vantheor-service`，`#![no_std]`、无分配、无第三方依赖）：定长服务表
  `MAX_SERVICES=16`、每服务最多 4 个依赖。`register(名字, 优先级, 是否自启动, 依赖名列表)` 拒绝空名、
  重名、依赖过多与表满；依赖按**名字**保存，所以声明顺序不受限。
- `Manager::start_all(钩子)` 是唯一的启动入口：先把「依赖名在表里不存在」的服务判 `Failed`，再每次挑
  「依赖全部 `Running` 且优先级最高（同级取注册顺序）」的一个服务调用钩子；钩子返回 `Err` 即 `Failed`，
  并沿依赖链把等待中的服务标成 `Blocked`（不调用它们的钩子，不假装启动）。循环依赖在收敛阶段判
  `Failed reason="dependency cycle"`，不会任选一个先跑。
- 状态与计数是查询接口：`state`/`reason`/`starts`/`counts`（`registered`/`running`/`failed`/`blocked`）。
  9 项宿主测试覆盖依赖先于依赖者、优先级裁决、同级注册顺序、钩子失败连带阻塞、未知依赖、循环、手动
  （不自启动）服务保持 `Registered`、注册拒绝路径与查询越界。
- 内核侧新增 `kernel/src/services.rs`：启动末尾声明 6 个服务并按优先级注册——
  `memory(100)`、`ipc(90,←memory)`、`vfs(80,←memory)`、`sched(70,←memory)`、`gfx(60,←memory)`、
  `wm(50,←gfx)`。每个启动钩子**重新读取子系统自身状态**（页帧与堆容量、`ipc::ready()`、
  `fs::node_count()`、`sched::threads()`、`gfx::dimensions()`、`wm::window(0)`），因此“服务在跑”等价于
  “子系统此刻可服务”，不是启动流程里的假定。
- 每个服务的最终状态写进既有审计账本（`kind=boot`、`subject=<服务名>`、`object=<状态>`），随
  `VANTHEOR attest` 哈希链一起可离线重算；实测顺序即优先级顺序：`memory` → `ipc` → `vfs` → `sched` →
  `gfx` → `wm`。
- 新增串口行 `VANTHEOR services: registered=6 started=6 failed=0 blocked=0`（单核与 `-smp 4` 相同），
  已加入 `tools/vantheor.py` 的 `BOOT_TAIL`，因此 28 个 QEMU 场景全部断言这一行；`registered` 不等于
  6、或有任何 `failed`/`blocked`，内核在进入会话前停机。
- 边界：这是**内核态启动期**的服务表。没有用户态服务控制 API（手动启动/停止/重启）、没有守护式重启
  监督、没有每服务权限与资源配额、没有服务依赖之外的启动顺序推理（并行启动按就绪顺序关键路径排，
  但钩子串行执行）、没有定时任务与事件总线；可写卷按其设计在无数据盘时降级为 memory-only，所以它
  不在这 6 个服务里，否则默认启动会永远记一次失败。
- 全量回归 `python tools\vantheor.py test --timeout 60`：29 条 PASS（宿主单测含 `vantheor-service` 9 项 +
  `selfhost` 固定点 + 28 个 QEMU 场景）。

## 2026-12-09 · SMP 第三步：IPI 广播的 TLB shootdown 与跨核原子计数

- `smp.rs` 新增 `TLB_VECTOR = 0x23` 与 shootdown 状态（`SHOOTDOWN_ADDRESS`/`EPOCH`/`ACKS`、`STARTED`、
  `BSP_ID`）。`shootdown(address)` 只由页表所有者（BSP）发起：写地址 → `epoch += 1` → 清 ack → 逐个
  `send_ipi(id, 0x23)` → 最多等 50 ms 收齐 ack；超时返回错误，而不是当作成功。AP 侧 `on_tlb_ipi` 先读
  epoch/地址、`invlpg`、再按 epoch 校验后才计数，因此迟到的 ack 不可能替新一轮背书。`STARTED` 之前
  （AP 还在启动）广播是空操作，避免等待尚未可中断的核。
- `apic.rs` 新增 `send_ipi`（fixed delivery mode，命令即向量）。`trap.rs` 新增 0x23 分支。
- `memory` 把 shootdown 接进真正改共享内核映射的路径：`map_mmio_page`、`map_low_page`、
  `remap_data_page`、`remap_code_page` 在本地 `invlpg` 之后广播，失败即返回错误。AP 自己的
  `map_mmio_page` 调用因 `BSP_ID` 门控而不广播（只有 BSP 改表）。
- `ap_entry` 改成先 `sti` 再置 online：只有"已开中断"的核才算上线，BSP 才可能把它算进 IPI 收件人。
- 启动自检：`smp::init` 在 AP 全部上线后对 trampoline 页做一次 writable→code 往返，两轮各自广播并等待
  全部 ack，打印 `VANTHEOR smp: tlb shootdown acks=3 vector=35 epoch=2`；ack 数不等于上线核数就失败。
- 跨核原子计数：每个 AP 的定时中断先 `SHARED_TICKS.fetch_add(1)` 再累加本核 tick；浸泡结束后按
  "先读各核 tick、后读共享计数"的顺序打印 `VANTHEOR smp: shared=971 per_cpu=971 lag=0 processors=3`。
  由于中断处理先加共享量，共享值必然不小于各核之和，偏差最多为"每核一个在飞处理"，超出即判定丢更新。
- `tools/vantheor.py` 的 `boot-smp` 增加断言：`acks=3`、`vector=0x23`、`processors=3`、
  `shared >= per_cpu` 且 `lag <= 3`。
- 实测：`VANTHEOR smp: ap online=3 cpus=4 bsp=0 vector=34 gs=percpu`、
  `VANTHEOR smp: tlb shootdown acks=3 vector=35 epoch=2`、
  `VANTHEOR smp: ap ticks=1:325,2:324,3:322 total=971 stalled=0`、
  `VANTHEOR smp: shared=971 per_cpu=971 lag=0 processors=3`。
- 全量回归 `python tools\vantheor.py test --timeout 60`：29 条 PASS（宿主单测 + `selfhost 固定点成立` + 28 个
  QEMU 场景），`boot-smp` 结果显示 `shootdown_acks=3 shared=972`。
- 边界：**仍然没有每核运行队列/负载均衡**。AP 只跑空闲循环与两个中断（自身定时器、shootdown），用户进程
  与内核线程依旧只由 BSP 调度；shootdown 目前服务于内核共享映射（trampoline/MMIO），用户地址空间由各自
  CR3 隔离、暂不需要跨核广播。

## 2026-12-09 · SMP 第二步：AP 真正启动、每核 GDT/TSS/APIC 定时器与 GS 基址

- 新增 `kernel/src/arch/ap_trampoline.S`：给 AP 用的实模式 trampoline，`.code16 → .code32 → .code64`
  三段。16 位段装临时 GDT 后开 PE；32 位段开 PAE、装内核 CR3、置 EFER.LME|NXE 后开 PG；64 位段装内核
  GDT/IDT、`ltr`、切回 0x08 代码段并跳到 Rust 入口。代码只看被 BSP 补丁写入的立即数/数据槽（GDTR 地址、
  far-jump 目标、CR3），64 位段全部用 RIP 相对寻址，因此整页被拷到任何低端地址都能正确执行。
- `kernel/src/smp.rs`：把 trampoline 拷进 0x8000（先 `memory::map_low_page` 建可写映射，补丁完再
  `remap_code_page`，全程不出现可写且可执行页），按 MADT 的 LAPIC ID 逐个发 INIT → 等 10 ms → STARTUP
  （首个 STARTUP 未在 2 ms 内上线才补发第二个，避免把已在跑的核重启）。每个 AP 从堆上拿 16 KiB 栈，
  装自己的 per-CPU 块（`IA32_GS_BASE` 指向含 index/APIC id/tick 的结构），用自己的 LAPIC 定时器
  （向量 0x22，周期复用 BSP 校准值，不重复占用 PIT）后 `sti; hlt`。
- 每核一份 GDT 拷贝的原因写进了代码：BSP 的 `ltr` 会把共享 GDT 里的 TSS 描述符标成 busy，第二个核再
  `ltr 0x28` 必然 `#GP(0x28)`（首次实测就是这个异常）。`prepare_gdt` 因此把内核 GDT 拷到堆上、把
  TSS 描述符类型从 0xB 改回 0x9；这份拷贝不能复用 trampoline 页，因为它要长期留在原地给中断门解析
  0x08 选择子。
- `kernel/src/arch/apic.rs` 重构：`BASE`/`PERIOD` 改为原子量，新增 `send_init`/`send_sipi`（含 ICR 投递
  状态等待）、`init_ap`（AP 侧 LAPIC + 周期定时器）与 `delay_us`/`pit_wait`（PIT 通道 2 忙等，用于
  INIT-SIPI 间隔）。`storage::stop`/`restart`/`eoi` 只作用于调用它的核。
- `trap.rs` 新增向量 0x22 分支：AP 的定时中断只累加本核计数，不进入 BSP 的 `sched::on_timer`，因为后者
  会改写全局线程表与当前线程的保存栈。
- 启动日志新增两行：`VANTHEOR smp: ap online=… cpus=… bsp=… vector=34 gs=percpu`（单核机器打印
  `ap online=0 cpus=1`）与浸泡测试之后的 `VANTHEOR smp: ap ticks=<id>:<n>,… total=… stalled=0`。
- `tools/vantheor.py` 的 `boot-smp` 场景升级：除原有 4 个 APIC ID 检查外，断言 `ap online=3 cpus=4`、
  三个 AP 的 tick 都大于 0、`stalled=0`。实测 `-smp 4`：`ap online=3 cpus=4 bsp=0 vector=34 gs=percpu`、
  `ap ticks=1:326,2:328,3:325 total=979 stalled=0`。
- 边界：**本轮只做到"AP 启动并各自跑定时器"**。调度仍是 BSP 单执行流（AP 上没有运行队列），没有负载
  均衡、没有 IPI/TLB shootdown、没有跨核共享内存协议的回归，因此不声明"多核调度已完成"；这些是
  `ROADMAP` 第 23 项剩下的部分。
- 全量回归 `python tools\vantheor.py test --timeout 60`：宿主单测 + `selfhost 固定点成立` + 28 个 QEMU
  场景共 29 条 PASS，`boot-smp` 的 AP tick 全部非零。过程中两次失败均为宿主环境问题（`CODE.fd` 被占用、
  monitor 端口 bind 失败），重跑通过，与内核改动无关。

## 2026-12-08 · SMP 第一步：MADT 处理器表与 4 核启动验证

- `crates/hw-abi` 的 `Madt` 现在保留每个**已启用** Processor Local APIC 条目的 APIC ID
  （`lapics: [u8; MAX_CPUS]`、`lapic_count`、`lapic_ids()`），不再只累加 `cpus` 计数；禁用条目（熔核/固件
  关闭）被跳过。新增宿主单测 `skips_disabled_local_apics`，原 fixture 扩成双核并断言 `lapic_ids()=[0,1]`。
- `hw::init_interrupts` 在 I/O APIC 路由之后打印 `VANTHEOR smp: cpus=… bsp=… apic_ids=…`，BSP 的 APIC ID
  来自 `arch::apic::id()`，因此固件表与真实运行核可以互相对照；这张表就是后续 AP 启动（INIT-SIPI-SIPI）
  要消费的输入。
- `tools/vantheor.py`：`qemu_command` 新增 `smp` 参数（默认 1，既有场景不受影响），新增 `boot-smp` 场景用
  `-smp 4` 启动，断言 `cpus=4`、4 个互不重复的 APIC ID 恰为 `0,1,2,3`、且 `bsp` 必须在这张表里。
  实测：`VANTHEOR smp: cpus=4 bsp=0 apic_ids=0,1,2,3`。
- 边界：**本轮只做"看见所有 CPU"，没有启动它们**。AP 引导（低端内存 trampoline、per-CPU GDT/TSS/IDT、
  LAPIC 定时器、每核运行队列、IPI/TLB shootdown）仍是下一步；`-smp 4` 下其余三核停在固件的 SIPI 等待状态，
  调度仍然只有 BSP 一个执行流，不能据此声称已支持 SMP。
- 同步记录：用户已确认"完全自主"包含自研工具链，并把 x86_64 内核核心列为下一阶段；两者都属规划，
  尚无代码，详见 ROADMAP 第 25 项。

## 2026-12-08 · 驱动框架与驱动管理（设备表、匹配、生命周期、签名白名单）

- 新增 `kernel/src/drivers/mod.rs`：把此前散落在 `hw/mod.rs` 里的探测顺序，收口成一张驱动注册表。
  `Device` 统一表示 PCI 功能（`bus<<16|slot<<8|function`）与 USB 功能（槽号）；
  `Matcher` 支持 `(vendor, device)` 精确表、类/子类/编程接口三元组；`Spec` 带版本、优先级与
  `Caps { mmio, io, irq, dma }` 资源声明。注册表是堆上 `Vec`，`MAX_DRIVERS=32`、`MAX_DEVICES=32` 为安全上限。
- 生命周期状态机：`Registered → Matched → Probing → Active`，另有 `Failed` 与 `Denied`。`begin`/`finish`
  在探测前后打点，用 TSC 差值打印每个驱动的 `cycles=`（驱动探测发生在 100 Hz 定时器启动之前，
  `sched::timer_ticks()` 恒为 0，因此不能用调度 tick 计时）。
- 匹配与冲突：同一设备多驱动候选按优先级排序，`ahci`（90）优先于 `pci-ata-legacy`（40），落选者保留
  `registered` 状态并打印 `conflict winner=… loser=… priority=…`；同名不同版本（`smbus` v2/v1）不算冲突。
- 能力校验与回滚：探测前用 `pci::Device::memory_bar`/`memory_bar_size`/`io_bar`/中断引脚核对驱动声明，
  越权即 `denied` 并尝试下一候选（计一次 `rollbacks`）；`smbus` v2 声称 BAR4 是内存窗口（实际是 I/O BAR）
  被拒后回滚到 v1，v1 的桩探测如实返回 `smbus: controller programming unsupported`，设备最终 `failed` 隔离。
- 签名白名单：`kernel/build.rs` 把 `driver:<名字>=<版本>` 追加进已有的 Ed25519 + LMS 混合签名清单；
  `release::driver_signed` 解析清单、`release::manifest_hybrid_ok` 在注册表建立时重走证书链与双签验证，
  因此**未列入清单的驱动即使被链接进内核也不会 Active**（`nvme-unsigned` 是常驻反例）。
- `hw/mod.rs` 的 6 个真实驱动（ahci/e1000/xhci/virtio-gpu/ac97/hda）改为在注册表内 begin/finish；
  `xhci::attached()/slot()` 暴露已配置 USB 功能的 vid/pid/接口类，USB HID 作为独立设备走 `usb-hid` 驱动；
  汇总行在 ACPI 之后打印：`VANTHEOR drivers: summary registered=… signed=… rejected=… devices=… matched=…
  active=… failed=… denied=… conflicts=… rollbacks=…`。
- 证据（`boot-drivers`，一台机器同时挂 AHCI、e1000、xHCI+USB 键盘、virtio-gpu、AC'97 与 ICH9 SMBus）：
  `signature driver=nvme-unsigned version=1 verify=rejected reason=not-in-signed-manifest` →
  `manifest declared=11 signed=10 rejected=1 hybrid=ok` →
  `conflict winner=ahci priority=90 loser=pci-ata-legacy priority=40 device=pci:00:1f.2` →
  `capability driver=smbus version=2 field=mmio-bar result=denied device=pci:00:1f.3` →
  `rollback driver=smbus from=2 to=1 reason=capability` → 6 条 `match … state=active cycles=…` →
  `fail device=pci:00:1f.3 driver=smbus version=1 state=failed` → `match device=usb:1 driver=usb-hid …` →
  `summary registered=10 signed=10 rejected=1 devices=10 matched=7 active=6 failed=1 denied=1 conflicts=1 rollbacks=1`。
- `tools/vantheor.py` 新增 `boot-drivers` 场景（并在 `boot-hda` 里追加 `hda` 的注册表行），`BOOT_TAIL` 加入
  `VANTHEOR drivers: summary `，因此每次启动都必须打出汇总行；场景数 27 → 28。新打印行改变了启动时序，
  暴露出 `boot-net` 里"监听端数据阶段"与"主动端握手"被错误地写进同一条全局顺序断言；现改为存在性断言，
  主动端自身的 `scheduled → target → connected → request → response → fin` 仍按顺序校验。
- 边界：本批落地的只是"驱动框架 + 6 个已验证驱动 + 1 条安装路径"，不是整机驱动清单。清单里其余类别
  （NVMe、Wi-Fi/蓝牙、打印、摄像头、指纹、电池/热区、Thunderbolt、DPU 等）没有固件、厂商寄存器文档或
  可验证设备，本会话不声明支持；用户态驱动框架、驱动沙箱、热更新与在线更新、崩溃转储分析、
  兼容性数据库、厂商 SDK 仍属后续迭代（内核态只做到签名白名单 + 能力声明校验 + 失败隔离）。

## 2026-12-08 · 网络栈：ARP 缓存、IPv4 分片重组、双 TCP 端点

- `kernel/src/hw/e1000.rs`：新增 ARP 邻接表 `ARP_CACHE: IrqLock<[ArpEntry; 8]>`（`ArpEntry { ip, mac, used }`，
  满时按 `ARP_CURSOR` 轮换替换），`arp_resolve` 先查表（命中即返回，不再发请求），未命中才上线并在收到应答时
  写入；`ARP_HITS`/`ARP_MISSES` 计数。启动时对网关解析两次，第二次命中并打印
  `VANTHEOR net: arp cache target=10.0.2.2 mac=… hit=yes entries=1 hits=1 misses=1 status=ok`。
- IPv4 解析补上分片字段：`Ipv4` 结构新增 `flags`（MF/DF）与 `offset`（8 字节单位），由头部第 6–7 字节的高三位
  与低 13 位解码（此前的实现把整字段强转 `u8`，会把 MF 读成偏移量）。
- 新增分片重组：`REASSEMBLY` 两个槽（按源地址 + 标识 + 协议匹配），每槽 1400 字节缓冲；`reassemble`
  对完整报文原样返回，对分片按偏移落盘并在最后一片到达时重建一帧（清 MF/偏移、改总长、重算首部校验和），
  从而让上层解析器只看到完整报文；DF 置位的分片被丢弃并打印 `dropped=df`。`service` 在 `tcp_parse` 之前
  调用它。`fragment_selftest` 在启动时用内存里构造的两片 UDP 报文（16 + 24 字节）驱动整条路径，打印
  `VANTHEOR net: fragment selftest parts=2 bytes=40 datagrams=1 ok=1`。
- TCP 从"一个端点两种角色"改成两个端点：监听端 `TCP` 与主动端 `CLIENT`，各自有独立状态机。
  `handle_segment` 先用 4 元组匹配主动端（源地址、源端口、目的端口），再按端口匹配监听端，因此两边不会互相
  抢占；`check_retransmit` 拆成 `retransmit_server`（数据/FIN）与 `retransmit_client`（SYN/FIN），
  `service` 只在主动端空闲时才启动排队的连接，与监听端状态无关；`restore_listener` 与 `role` 字段被删除。
- 演示顺序改为由入站连接触发出站连接：监听端进入 `Established` 时排队 `tcp_connect(10.0.2.2, 2324)`
  并打印 `tcp connect scheduled reason=inbound-established`，于是两个端点真正同时忙碌，串口按时间顺序给出
  `tcp concurrent server=established client=closed` → `client=syn-sent` → `client=established` → `client=closed`。
- `tools/vantheor.py`：`net_test` 不再等待 `tcp listen … state=resumed`（该行已不存在），改为等到
  `tcp endpoints server=listening client=idle concurrent=yes` 后再建主机连接；串口断言加入 ARP 缓存行、
  分片自检与重组行、并发状态行；两条连接各自关闭，其收尾事件按"存在性"断言而不是全局顺序。
- 证据（`boot-net`）：`arp cache … hit=yes entries=1` → `fragment id=23130 offset=0 … mf=1 state=partial`
  → `fragment id=23130 offset=16 … state=complete` → `fragment reassembled … protocol=udp bytes=40` →
  `fragment selftest parts=2 bytes=40 datagrams=1 ok=1` → `tcp listen port=2323` →
  `tcp syn peer=10.0.2.2:60033` → `tcp established` → `tcp connect scheduled` →
  `tcp concurrent server=established client=syn-sent` → `tcp connected … role=client` →
  `tcp client request bytes=18` → `tcp concurrent server=established client=established` →
  `tcp retransmit segment=data attempt=1/2` → `tcp client closed` → `tcp closed state=closed`。
- 边界：ARP 表只在解析应答时填充（不从数据帧学习、无老化与超时，最多 8 条）；分片只有 2 个槽 × 1400 字节，
  不做重叠分片、乱序跨槽合并或超时丢弃，超长分片直接丢弃；TCP 仍是两个各只承载一条连接的端点（没有
  监听队列、没有多连接表），无 ARP 队列、无拥塞控制、无窗口缩放；仍是 IPv4-only、单网卡、无 IPv6。

## 2026-12-08 · 显式共享内存（shm）

- `kernel/src/memory/mod.rs`：新增 `USER_SHARED_BASE = USER_BASE + 0x10_0000` 与 `USER_SHARED_END =
  USER_BASE + 0x1f_0000`（用户窗口里 960 KiB 的共享段窗口），以及三个段级接口：
  `create_shared_frames(pages)`（分配并清零帧，每帧先给段记一份引用）、`release_shared_frames(&frames)`
  （归还段引用，引用归零才真正释放帧）、`map_user_shared` / `unmap_user_shared`。
- `kernel/src/memory/paging.rs`：新增软件位 `SHARED = 1 << 10`、`map_shared_pages`（在共享窗口里找第一段
  全空叶子、连续映射、叶子保留可写并打 `SHARED`、逐页失效 TLB）与 `unmap_shared_range`（从给定地址向上
  连续摘除 `SHARED` 叶子，一次解除一整段）。`share_user_window` 遇到 `SHARED` 叶子**不再降权为写时复制**，
  所以 `fork` 之后父子拿到的是同一批物理页；普通可写页（栈等）照旧转成只读 + `COW`。
- 新系统调用：`SYS_SHM_CREATE=13`（`arg0` 字节数，1..=64 KiB，返回段 id）、`SYS_SHM_MAP=14`（`arg0` id，
  返回用户基址，第二次映射会落在窗口里下一个连续空段）、`SYS_SHM_UNMAP=15`（`arg0` 基址，返回摘除页数）、
  `SYS_SHM_CLOSE=16`（`arg0` id，丢弃段自身引用，被映射的帧继续存活）。段表是堆上 `Vec<Segment>`
  （上限 `SHM_LIMIT = 16`，单段上限 `SHM_MAX_PAGES = 16`）。
- 新增 `kernel/userland/native_shm.rs`（装机为 `/apps/shm`）：父进程建 2 页段、映射、写入载荷与一个栈变量，
  `fork`；子进程校验能看到父进程的字节、覆写整段、把栈变量改成 2 后退出；父进程 `wait` 后读回**子进程写的
  字节**（共享生效），同时看到自己的栈变量仍是 1（`fork` 的写时复制未被破坏），随后把同一段再映射一次，
  两次地址互为别名（改一处另一处立即可见），再逐段解除并关闭。装机载荷 11 → 12。
- `tools/vantheor.py` 新增 `boot-shm` 场景：断言 `create pages=2 bytes=8192 segments=1`、两次 `map` 的基址
  分别是 `0x8000100000` 与 `+0x2000`、两次 `unmap pages=2` 顺序相反、`close frames=2 released=2`、
  `cow` 记录里共享帧与私有帧不同、`exit pid=2 status=4` / `exit pid=1 status=0`；载荷计数同步到
  `boot-volume`/`boot-signature`/`boot-install`/`boot-install-medium`/`boot-storage`（应答变为
  `SYS 4/4 DATA 13/28 BORROW=8192`）。
- 证据（`boot-shm` 串口）：`VANTHEOR shm: create pid=1 id=1 pages=2 bytes=8192 segments=1` →
  `VANTHEOR shm: map pid=1 id=1 base=0x8000100000 pages=2` → `VANTHEOR memory: cow page=0x800001ffc0
  shared=0x1b1000 private=0x1b9000 … pid=1`（父进程自己写栈页仍走 COW）→ `VANTHEOR shm: child
  overwrote it`（父进程读回子进程写的内容）→ `VANTHEOR shm: map pid=1 id=1 base=0x8000102000 pages=2`
  → `VANTHEOR shm: unmap … pages=2` ×2 → `VANTHEOR shm: close pid=1 id=1 frames=2 released=2`。
- 边界：段上限 16 条 × 16 页（64 KiB），共享窗口 960 KiB，没有文件后备、没有权限位（一律用户可读写不可执行）、
  没有销毁协议与跨核可见性保证（单核 BSP，靠同一 CR3 与自然顺序）；`fork` 之后共享页在两边的地址相同，是因为
  子进程继承整张用户窗口，而不是内核重映射；段 id 在重启后从 1 重新开始。

## 2026-12-08 · 命名管道与 select

- `kernel/src/proc.rs`：管道表从 `[Pipe; 4]` 换成堆上 `Vec<Pipe>`，新增 `PIPE_LIMIT = 64` 安全上限与
  `reserve_pipe()`（先复用已释放槽、没有就追加）；每个 `Pipe` 的缓冲从 `[u8; 512]` 变成堆上 4 KiB
  `Vec<u8>`（`PIPE_BYTES = 4096`），并新增 `name: [u8; 32]`/`name_len`。`Pipe` 不再是 `Copy`，槽位释放
  统一走 `release()`（名字与缓冲一起丢弃）。
- 描述符表 `MAX_FDS` 4 → 8（`INITIAL_FDS` 同步），所以一个进程可以同时持有三条管道的两端。
- 新系统调用：`SYS_OPEN_PIPE=11`（`arg0` 名字指针、`arg1` 长度、`arg2` 0=读端 1=写端）在**内核内存
  命名空间**里附加或创建命名管道，返回单个 fd；`SYS_SELECT=12`（`arg0` 描述符位图、`arg1` 超时 tick）
  返回就绪子集，超时返回 0，`arg1=0` 为纯轮询。命名管道不落盘、不跨启动存在，两端计数归零即释放名字。
- 新增 `Wait::Select { mask, wake_at }`：阻塞时存帧并打印 `select block pid=.. mask=0x.. timeout=..`；
  `wake_pipe()`（管道状态变化）与 `wake()`（定时器 tick）都用 `select_mask()` 重算位图，就绪即写回保存帧
  并打印 `select resume pid=.. mask=0x.. ready=0x.. source=pipe|tick`，到点未就绪则写回 0 并打印
  `select timeout pid=.. mask=0x.. deadline=..`。已释放的管道按“可读”处理，避免进程永久停在死句柄上。
- 新增 `kernel/userland/native_select.rs`（装机为 `/apps/select`）：父进程建两条匿名管道、按名字创建并
  附加命名管道（fd 6/7，即第 8 个描述符）、`fork`；子进程写第一条管道后阻塞在应答管道上，收到应答才按
  名字附加命名管道并写入第二段字节。父进程两次 `select` 同一掩码 `0x44`，分别只能得到 `0x4` 与 `0x40`，
  随后新建一条空管道用 2 tick 超时验证返回 0。`kernel/build.rs` 与 `kernel/src/fs.rs` 的载荷表同步加入
  该程序，装机载荷 10 → 11（`signed=11 verified=11`、`pq anchors=11`、安装摘要 `files=11`）。
- `tools/vantheor.py` 新增 `boot-select` 场景（注册在 `boot-pipes` 之后）：断言命名管道的创建/自附加/
  子进程附加三次 `pipe open` 的 fd 与端点计数、两次 `select block` 的掩码、两次 `select resume` 的
  就绪位顺序（先匿名 `0x4`、后命名 `0x40`，来源都是 `source=pipe`）、空管道 `select timeout` 掩码 `0x4`、
  两段载荷原文、退出状态 3/0 与两个 `reclaim frames=8`；装载量变化同步到 `boot-volume`/`boot-signature`/
  `boot-install`/`boot-install-medium`/`boot-storage`（终端应答变为 `SYS 4/4 DATA 12/28 BORROW=8192`）。
- 证据：`pipe pid=1 read=2 write=3 pipe=0` → `pipe open pid=1 name="select.chan" mode=0 fd=6 pipe=2
  readers=1 writers=0` → `mode=1 fd=7 pipe=2 readers=1 writers=1` → `select block pid=1 mask=0x44
  timeout=200` → `select resume pid=1 mask=0x44 ready=0x4 source=pipe` → `pipe read pid=1 pipe=0
  bytes=33` → `pipe open pid=2 name="select.chan" mode=1 fd=2 pipe=2 readers=1 writers=2` →
  `select resume pid=1 mask=0x44 ready=0x40 source=pipe` → `select timeout pid=1 mask=0x4 deadline=389` →
  `exit pid=2 status=3`、`exit pid=1 status=0`、`pipes=6`。
- 边界：描述符上限仍是固定 8 个（没有按需 fd 表），管道上限 64 条 × 4 KiB 是硬数字；命名管道只存在于
  内核内存，没有文件节点、没有权限与阻塞式 `open`（打开即返回），`select` 只接受读端、没有写就绪位与
  `except` 集合；仍是单核 BSP，无 SMP。

## 2026-12-08 · 进程表与内核线程表改为堆上动态表

- `kernel/src/proc.rs`：`static TABLE` 从 `[Process; 8]` 换成堆上 `Table { entries: Vec<Process> }`，
  新增 `Table::reserve()`——有空槽就复用，没有就追加一个新槽，直到 `PROC_LIMIT = 256` 这个明确的安全
  上限（不再有编译期槽数）。`fork`/`spawn` 都走 `reserve()`，满额时分别返回
  `process limit reached` 并回收刚建立的地址空间。
- 同一文件的延迟回收队列 `PENDING` 也从固定数组改成堆上 `Vec`：`Releases` 批量缓冲被删除，
  `free_slot` 直接 `defer_release`，因此一次拆链（退出进程 + 被孤立的僵尸）不会再受批次容量限制；
  `release_pending` 用 `mem::take` 取走队列，不动热路径的内存分配器。
- `dispatch` 的就绪扫描、`free_slot` 的孤儿扫描与 `summary`（`ps`）都按 `table.len()` 迭代，`ps` 的
  进程数改为两位十进制输出（11 个进程时打印 `PROCS 11`，旧实现会截成 `9`）。
- `kernel/src/sched.rs`：内核线程槽从 `[u64; 4]` + `u32` 位图换成堆上 `Vec<Slot>`（`saved_rsp`、
  `ticks`、`ready` 三个原子字段），`THREAD_LIMIT = 64`；`spawn` 复用空闲槽或追加新槽，新增
  `threads()` 供监视器/`ps` 打印实时线程数。定时器仍按“当前槽 +1 找下一个 ready”轮转。
- `kernel/src/main.rs`：除线程 B 之外，再用**堆上 8 KiB 栈**拉起 4 个空闲内核线程（只 `hlt`），启动打印
  `VANTHEOR kernel: scheduler ready threads=6 limit=64`；浸泡结束后打印
  `VANTHEOR scheduler: kernel threads=6 limit=64 idle_ticks=212`，`idle_ticks` 为这四个线程被定时器
  调度到的次数之和。浸泡采样改成按 tick 补齐（一次唤醒可能跨过多个采样点），因此在 6 个线程轮转下
  仍保持每 4 tick 一条审计记录。
- `kernel/src/memory/heap.rs`：`KernelHeap::alloc` 在单次请求大于一个 4 KiB arena 时循环 `grow`，
  直到凑够相邻帧或帧池耗尽。之前只补一个 arena 就重试，大于 4 KiB 的分配（8 KiB 线程栈、扩容后的
  进程表 `Vec`）会直接触发 `memory allocation of 8192 bytes failed` panic。
- 新增 `kernel/userland/native_many.rs`（装机为 `/apps/many`）：连续 `fork` 十个孩子、每个孩子立刻
  `exit(0)`，父进程再 `wait` 十次，输出 `many begin` / `many child running` / `many forked all` /
  `many reaped all`。`kernel/build.rs` 与 `kernel/src/fs.rs` 的载荷表同步加入该程序，装机载荷从 9 个
  增至 10 个（`signed=10 verified=10`、`pq anchors=10`、安装摘要 `files=10`）。
- `tools/vantheor.py` 新增 `boot-wide` 场景：`run many` 后断言 11 条 `start pid=1..11`、11 个不同
  root、11 条 `reclaim ... frames=8`、`many forked all` 先于 `many reaped all`、内核线程
  `threads=6 limit=64` 且 `idle_ticks>0`，并要求日志里没有 `process limit reached` 或
  `many fork failed`；装载载荷数量变化同步到 `boot-volume`/`boot-signature`/`boot-install`/
  `boot-install-medium`/`boot-storage` 的断言。
- 证据：`layout` 之后 `VANTHEOR volume: file path="/apps/many" bytes=8664 lba=450 signed=1`、
  `seeded=10 signed=10 verified=10 rejected=0`；`run many` 后 `start pid=11 name=many root=0x1d7000`
  与 11 条 `reclaim pid=.. frames=8 free=..`；浸泡 `soak ticks=300 switches=300 samples=73
  overwrites=15 heap_delta=0 frame_delta=0`（堆扩容 10 个 arena 后仍无漂移）。
- 边界：两个上限仍是硬数字（256 进程 / 64 内核线程），满额时明确报错而不是无限增长；内核线程没有
  退出路径，槽位只增不回收；单核、无每核运行队列、无 SMP，管道仍是 4 槽 × 512 B 的匿名管道。

## 2026-12-08 · 存储分区：系统区/数据区分离与单向溢出

- 新增 `kernel/src/storage.rs`：可写卷的 32 个文件槽分成**系统区**（槽 0–3）与**数据区**（槽 4–31）。
  每次写入先问 `storage::place`：`/boot/*` 先用系统区，系统区没有空槽时自动借用数据区的一个空闲槽
  并记 `borrowed`；`/apps/*`、`/home/*` 只在数据区分配，数据区满了也不会回落到系统区。单向规则只写在
  权限表 `storage::allowed` 里，启动时用它自检并打印 `policy … overflow=one-way reverse=refused`。
- `crates/vantheorfs` 新增区间分配 API：`Slots` 类型、`Image::free_slot`/`free_slots`/`put_in`/
  `put_signed_in` 与 `store_file_in`/`store_signed_file_in`。新文件只在给定区间内选槽；已存在的文件保持
  原槽，所以重写不会把文件搬过区域边界。磁盘格式不变（仍是平铺 32 槽、`VERSION=3`），旧镜像照常挂载。
- `kernel/src/persist.rs`：`volume_write`/`volume_write_signed` 改走策略；新增 `volume_write_placed`
  （返回落点槽号与是否借用）、`volume_slot` 与 `usage()`（按槽区分系统区/数据区的文件数、字节数、
  剩余槽数、借用字节与错位计数）。
- 启动报告新增 `VANTHEOR storage:` 行：`layout`（槽位与槽大小）、`system`/`data`（两区账目）、
  `usage`（借用字节、`boot=read-only apps=data user=data`）、`policy`（单向自检）与安装后的 `ready`
  汇总；终端新增 `storage`（`SYS n/4 DATA n/28 BORROW=`）与 `spill`（写一个 8 KiB 系统态文件以观察
  自动溢出）。
- `tools/vantheor.py` 新增 `boot-storage` 场景：连按四次 `spill` 观察前三次落系统区、第四次
  `pool=data reason=system-region-full borrowed=8192`；断言所有 `/apps/*` 的 lba 都在数据区、
  `/boot/state` 在系统区；在宿主机上直接解析数据盘镜像核对 `/boot/spill-4` 的槽号与字节；并对
  启动镜像做 SHA-256 前后比对，证明系统盘一个字节都没被写。
- 证据：`layout system_slots=4 data_slots=28 slot_bytes=16384` → `ready system_used=32
  system_free_slots=3 data_used=47991 data_free_slots=19 borrowed=0` → 四次 `spill` 中
  `slot=1/2/3 pool=system`、`slot=13 pool=data borrowed=8192 reason=system-region-full` →
  `command="storage" reply="SYS 4/4 DATA 10/28 BORROW=8192"`。
- 边界：引导介质对内核仍然只读，系统盘一侧只做度量与保证、不做写入；系统区固定 4 槽（64 KiB 上限），
  借用以槽为单位、只在系统区无空槽时发生；没有按字节增长的动态配额、没有归还借用的回收器，也不自动
  迁移历史错位文件（只在启动时打印 `layout legacy misplaced=`）。
- 实测：`python tools\vantheor.py test --timeout 60` 全绿，23 个 QEMU 场景 PASS（新增 `boot-storage`），
  宿主测试新增 `slot_ranges_partition_the_table`。

## 2026-12-08 · 电源 v3：S3 唤醒续跑（FACS 唤醒向量 + 低内存 trampoline）

- 新增 `kernel/src/hw/resume.rs`：睡眠前把一段手工编码的实模式 trampoline 写进物理 0x8000
  （先经 `map_mmio_page` 得到可写映射，写完调用新的 `memory::remap_code_page` 只剩可执行位，
  同一页始终不会既可写又可执行），包含 16 位入口、32 位保护模式恢复段、GDT/GDTR 与 64 位跳板。
  16 位代码用物理绝对地址（固件可能以 `CS=0:IP=0x8000` 或 `CS=0x0800:IP=0` 进入），所以
  `lgdt [0x8f40]` 与 `jmp 0x08:0x8100`/`0x18:0x8200` 在两种入口下都成立。
- `power::suspend()` 在写 `SLP_TYP|SLP_EN` 之前调用 `resume::prepare()`：恢复 CR0/CR3/CR4 的立即数、
  PAE + LME + NXE（内核页表带 NX 位，EFER.NXE 没开就会在第一次压栈时 `#PF` 保留位违规）、
  16 KiB 续跑栈与 `after_wake` 入口；随后把 FACS `firmware_waking_vector` 写成 `0x0800:0x0000`、
  64 位向量清 0 并回读校验。`acpi::Fadt` 新增 `facs` 字段（偏移 36），`power::init` 把它交给
  `resume::arm`。
- `after_wake()`：重建描述符表（`arch::init`）、100 Hz APIC 定时器、IOAPIC 路由（键盘/鼠标/NIC/SCI，
  并重新武装电源键）、`input::enable_interrupts()`（新增对键盘设备发 0xF4——S3 复位后扫描默认关闭），
  记录一条审计事件后回到 `session::resume()`。
- `session.rs` 拆出 `loop_forever`/`resume`，唤醒后从同一份内存里的应用状态继续；`apps` 的 `suspend`
  改为置位 `SUSPEND`，由会话主循环在应用状态锁释放后再睡眠——否则唤醒后的输入处理会卡在
  睡眠时持有的那把锁上。
- `tools/vantheor.py` 的 `power_cycle_test` 改为要求真实续跑：等待 `resumed reason=s3`、唤醒后键入
  `echo resumed` 并等待 `reply="resumed"`、断言 armed/resumed 的向量与 CR3 相同、启动次数仍是 2，
  最后打印 `guest_resumed=1`。
- 证据：`resume armed vector=0x0800:0x0000 facs=0xf7dd000 length=64 cr0=0x80010033 cr3=0x100000
  entry=0x203ffd0` → `suspend s3 target=0x2401`（monitor `paused (suspended)`）→ `resumed reason=s3
  vector=0x0800:0x0000 cr0=0x80010033 cr3=0x100000 cr4=0x668`、`descriptors=gdt tss idt`、
  `timer hz=100`、`input config=0x43` → `command="echo resumed" reply="resumed" commands=20`。
- 边界：不保存/恢复设备与内存快照（设备由固件 S3 脚本恢复），只重建 CPU 与中断状态；单 CPU；
  唤醒向量与 FACS 布局按本机 QEMU/OVMF 实测，实机未验证。
- 实测：`python tools\vantheor.py test --timeout 60` 全绿，22 个 QEMU 场景 PASS（`boot-power-cycle`
  `guest_resumed=1`）。

## 2026-12-08 · HDA v1：控制器复位、CORB/RIRB 与编解码器枚举

- 新增 `kernel/src/hw/hda.rs`：Intel HDA 控制器（PCI 基类 0x04 / 子类 0x03）的 BAR0 映射、
  `GCTL.CRST` 复位序列、`CORBRP`/`RIRBWP` 指针复位（部分控制器会把复位位锁存到软件写回，
  因此写 0 显式清除）、`CORBSIZE`/`RIRBSIZE` 与 `RINTCNT` 编程，`CORBCTL`/`RIRBCTL` 只开 DMA
  不开中断，全部轮询。`RINTCNT` 复位后为 0，响应计数门会永久挡住命令引擎——这一步不写就一条
  verb 都发不出去。
- 新增 `hda_test` 场景（`-device intel-hda -device hda-duplex,audiodev=snd1`），并在
  `hw::probe` 里同时认领 AC'97（子类 0x01）与 HDA（子类 0x03）。
- `tools/vantheor.py`：`qemu_command` 增加 `hda` 开关，复用 WAV 音频后端。
- 证据：`controller gcap=0x4401 out=4 in=4 codecs=0x0001 bar0=0x81010000`、
  `codec addr=0 vendor=0x1af4:0x0022 revision=0x00100101 nodes=1 start=1`、
  `codec addr=0 function=0x00000001 rates=0x000201fc formats=0x00000001`。
- 未实现且如实记录：`stream status=not-implemented reason=no-stream-descriptor`——没有流描述符、
  BDL、`SET_STREAM_FORMAT`/`SET_CHANNEL_STREAMID` 与转换器/插孔控件，也没有 PCM 播放与采集。
- 实测：`python tools\vantheor.py test --timeout 60` 全绿，QEMU 场景增至 22 个。

## 2026-12-08 · virgl 能力探测、3D 上下文与资源（GPU v3）

- `kernel/src/hw/virtio_gpu.rs`：按设备 offer 协商 `VIRTIO_GPU_F_VIRGL`（低字 bit0），新增
  `probe_virgl`：`GET_CAPSET_INFO`（capset 1 / version 1 / max_size=308）、`CTX_CREATE`
  （debug name `vantheor`，`nlen=8`）、`RESOURCE_CREATE_3D`（target=2D texture、format=b8g8r8a8、
  bind=render-target|scanout、320×200）与 `CTX_DESTROY`。`REQUEST_BYTES` 由 64 提到 128。
  新增 `boot-gpu-gl` 场景（`-display egl-headless,gl=on -vga none -device virtio-vga-gl`）。
- 修正一处诚实性问题：2D 扫描输出在 virgl 设备上会被拒绝（QEMU 日志 `ctrl 0x103, error 0x1203`），
  旧代码在容错分支之后仍无条件打印 `scanout set=... accepted=1`；现在只有真正成功才打印，否则只有
  `scanout2d status=rejected`。
- `SUBMIT_3D` 未接入。开发中按 virgl 编码手工构造过 `CLEAR`（payload 7 dwords）与
  `SET_VIEWPORT_STATE`（payload 8 dwords）：修正长度计数后解码可以通过，但 virglrenderer 仍以
  `EINVAL` 拒绝分发（QEMU 日志 `failed to dispatch ...: 22`），缺少 Mesa 级状态对象
  （rasterizer / framebuffer / shader），因此不声明任何 3D 绘制能力，也不提交半成品命令流。
- 证据：`boot-gpu-gl` 的 `virgl offered=1 capset=1 version=1 max_size=308`、
  `virgl context ctx=1 created=1`、
  `virgl resource id=2 format=b8g8r8a8 bind=render-target accepted=1`、
  `virgl context ctx=1 destroyed=1`；非 GL 的 `boot-gpu` 仍完成 2D 扫描输出与截图逐像素复核。
- 实测：`python tools\vantheor.py test --timeout 60` 全绿，QEMU 场景增至 21 个。

## 2026-12-08 · 主动 TCP 连接（客户端）

- `kernel/src/hw/e1000.rs` 在同一份 TCP 状态机上补上主动打开：新增 `TcpState::SynSent`、
  `tcp_connect` 队列与 `start_client`。端点空闲（`Closed`，或刚建立、尚未服务过的 `Listen`）时，
  会话循环的 `service()` 用临时本地端口（`40xxx`）向宿主别名发 SYN；`SYN+ACK` 必须满足
  `ack == snd_nxt` 才建链，随后同一个 poll 里发 ACK 和 18 B 请求 `GET / HTTP/1.0\r\n\r\n`。
  应答 22 B 到达后回 ACK、主动 FIN → LastAck → Closed，再把端点还原成 `listen port=2323`，
  因此被动打开仍在同一次启动里照常工作。SYN 复用同一 RTO（10 tick）重发，3 次未果打印
  `tcp connect status=failed attempts=3` 后回到监听（对端回 RST 时走 `status=refused`）。
  `service()` 原先在 `Closed` 直接返回，现在先看队列再决定是否空转。
- `tools/vantheor.py`：`net_test` 在启动 VM 前于 `127.0.0.1:2324` 起一个真实服务端（后台线程
  `accept`、逐字节比对请求、回 `VANTHEOR-CLIENT-OK 200`），并等串口出现
  `tcp listen port=2323 state=resumed` 之后才建立被动打开的转发连接——两个阶段串行，避免抢同
  一个端点。
- 启动证据：`tcp connect target=10.0.2.2:2324 local_port=40306 iss=1129054514 state=syn-sent`、
  `tcp connected peer=10.0.2.2:2324 role=client snd_wnd=65535 rcv_wnd=4096 irs=1088001`、
  `tcp client request bytes=18 sent=yes`、
  `tcp client response bytes=22 total=22 payload="VANTHEOR-CLIENT-OK 200"`、
  `tcp client fin state=fin-wait`、
  `tcp client closed state=closed responses=1 bytes=22 retransmits=0`、
  `tcp listen port=2323 state=resumed`；宿主服务端收到的请求字节与常量逐字节相同。
- 失败路径另用一次性探针验证（宿主 2324 无人监听）：`syn retry attempt=2/3` →
  `status=failed attempts=3` → `state=resumed`，其后宿主转发连接仍能完成被动打开与回声。
- 实测：`python tools\vantheor.py test --timeout 60` 全绿（宿主测试含 `vantheor-editor` 13 项、
  `selfhost 固定点`、20 个 QEMU 场景）。
- 边界：端点同一时刻只服务一条连接，无套接字 API、无并发连接与端口复用、无乱序重组/去重、
  无拥塞控制/Nagle/SACK/时间戳/TIME_WAIT；没有 DNS，也没有 HTTP 语义——请求是一个固定常量。

## 2026-12-08 · 原生爻言编辑器、CJK 字形表与 Ctrl 修饰位

- **新 crate `crates/editor`**（`vantheor-editor`，`no_std` + alloc，13 项宿主测试）：以「每行一个
  `String` + 码点光标」保存文档，插入/退格/前删/换行（复制当前缩进）、`Tab` 到偶数停位、
  方向键/`Home`/`End`/`PgUp`/`PgDn`、16 级整篇快照撤销与重做。文档只有几 KB，快照比逆操作日志
  更容易审计。`spans()` 把一行切成最多 16 段颜色分类（关键字/数字/文本/备注/标点/名字），
  关键字与数字判定直接调用 `vantheor_yaoyan::is_keyword` 与 `parse_number`，所以编辑器不会和
  编译器对词表产生分歧。`Diagnostic` 保留编译器的 1 基行列。
- **第六个原生应用**：`wm::Kind::Editor` + Dock 第 6 个图标（`Y`），`apps::EditorApp` 把缓冲区接到
  VFS、`yaoyan::check_source` 与 `yaoyan::run_source`；`gfx::draw_editor` 画行号、当前行高亮、
  块光标、状态栏与结果栏，保存后立即回读比对。`Ctrl+R` 运行、`Ctrl+K` 只编译（出错标红该行、光标
  跳到该行、状态栏显示行号）、`Ctrl+S` 保存、`Ctrl+Z`/`Ctrl+Y` 撤销重做。终端新增 `edit <路径>`
  （路径写进 `Terminal::edit_request`，等命令返回、状态锁释放后由 `State::fulfil_edit_request` 开窗，
  避免终端命令执行期间自锁），文件浏览器对 `.爻文` 的回车也交给同一编辑器实例。
- **`Event::Key` 新增 `ctrl` 位**：PS/2 在 `on_keyboard_irq` 里跟踪 Ctrl 按下沿，xHCI HID 直接读报告
  修饰字节；`Shift`/`Ctrl` 都显式随事件传递，快捷键不再退化成普通字母。终端顺带支持 `Ctrl+L` 清屏。
- **CJK 字形表**：`tools/gen_cjk.ps1` 收集 `kernel/src`、`crates/yaoyan/src`、`crates/editor/src` 与
  样例文本里的非 ASCII 字符，用构建机 SimSun 14 px 渲染成 14×14 单色点阵（每字 14 个 `u16` 行，
  底线对齐 ASCII 2 倍行的基线），写出受版本管理的 `kernel/src/gfx/cjk.rs`（408 字）。合成器按字符
  分派：ASCII 走 5×7 点阵，其余走该表，表外字符画空心框。启动自检扫 5 个随附 `.爻文` 的 263 个
  非 ASCII 字符，任一缺失即打印 `font table incomplete` 并停驻。
- **启动证据**：`VANTHEOR editor: open=1 lines=8 runs=1 checks=1 errors=1 diagnostic_line=10 saves=1
  bytes=377 readback=1 output="总计 十二 基数 四十"`、`VANTHEOR font: cjk glyphs=263 missing=0 table=408`；
  `apps: session windows=6`、`keyboard focus cycles=6 windows=6` 覆盖第 6 个窗口。
- 实测：`python tools\vantheor.py test --timeout 60` 全绿（宿主测试含 `vantheor-editor` 13 项、
  `selfhost 固定点`、20 个 QEMU 场景）。
- 边界：没有 LSP、补全、重构、跳转定义、查找替换、多光标、鼠标文本选区与多文件标签页；`Tab` 仍是
  全局窗口焦点，缩进用 2 空格步进；扫描码键盘只产生 ASCII，中文源码只能从文件载入（无输入法）；
  `/apps` 下的保存只进内存，落盘请用 `/home`。

## 2026-12-08 · 后量子签名与证书链：所有证书与签名改为混合套件

- **新 crate `crates/pqsign`**（`vantheor-pqsign`，`no_std`、零依赖）：从零实现 RFC 8554 的
  LMS/LM-OTS，参数集 `LMOTS_SHA256_N32_W8` + `LMS_SHA256_M32_H5`（公钥 52 B、签名 1292 B、
  一把钥匙 32 片一次性叶子）。验签路径完全流式（每 34 条 Winternitz 链边算边喂哈希），
  栈占用只有几百字节，因此可以直接在内核启动路径上跑。`signer` 特性提供宿主侧构树与签名，
  同一 32 字节种子确定性复现同一密钥对。
- **RFC 8554 向量固定**：宿主测试把附录 F 测试用例 1 的第二级公钥、`final_signature`（1292 B）
  与 162 字节消息逐字节固定，`verify` 必须为真；改一个消息字节、改认证路径末字节、改公钥根、
  把 LMS 类型换成 `0x00000006` 全部必须拒绝。自签侧另有确定性、叶子耗尽（第 33 次返回 `None`）、
  跨种子不同公钥等反例。
- **自定义定长证书**：`crates/pqsign/src/certificate.rs` 定义 1434 字节记录（魔数 `VNCF`、
  版本、套件、序列号、主题名 16 B、主题 Ed25519 公钥、签发者 key id、主题 LMS 公钥、
  1292 B 签发者后量子签名）。**这不是 X.509/TLS**：没有 ASN.1/DER、握手、密钥交换、会话加密，
  内核也没有网络证书消费方。
- **两级信任链**：构建期从 `tools/keys/dev_root_lms.seed` 派生根密钥，自签根证书
  （`serial=1`、`vantheor-root`），再由根签发发行者证书（`serial=2`、`vantheor-release`），
  把 Ed25519 公钥与发行者 LMS 公钥绑在同一张后量子签名保护的证书里。`kernel/src/release.rs`
  按「证书链 → 混合签名 → 摘要」顺序校验，任一步失败即停驻；证书序列号、签发者 key id、
  主题 Ed25519 公钥只要被改就落在签名覆盖范围内。
- **混合清单签名**：发布清单用 Ed25519 + LMS 双签，内核要求两半同时通过，且 LMS 必须来自
  证书里的发行者公钥（不是根）。日志：
  `VANTHEOR release: signature hybrid ed25519+lms-sha256-m32-h5 verify=ok signer=... root=... manifest=1077 bytes volume_digests=9`。
- **卷内容后量子锚定**：清单新增 9 行 `volume:<路径>=<sha256>`，`fs::init` 在每个 `/apps`
  载荷通过 Ed25519 验签后再比对摘要，汇总输出 `VANTHEOR volume: pq anchors=9 source=release-certificate`；
  逐文件表项固定 256 B 放不下 1292 B 签名，因此槽位仍是 Ed25519，但信任判定要求两者都通过。
- **安装记录签名**：`/boot/installed` 不再只是摘要记录。构建期把「文件数 + 载荷总字节 +
  载荷摘要」这条文本签名，安装器落盘前**逐字节比对签过的记录**（不一致即
  `install: stamp is not the signed record`），并把 `Ed25519 || LMS`（共 1356 字节）写入
  `/boot/installed.sig`；写完回读再验一遍。之后每次启动重走证书链验证该签名
  （`VANTHEOR install: stamp signature hybrid ed25519+lms-sha256-m32-h5 verify=ok`），
  失败即记录 `Signature/signature failed` 审计并跳过摘要比对。
- **密钥纪元**：LMS 是有状态一次性签名，同一叶子绝不复用于两条不同消息；构建脚本按清单内容
  派生每次构建独立的根/发行者密钥，因此重签同一份清单可复现、改一个字节就换钥匙（并要求内核
  一起重建）。开发种子与 `dev_ed25519.seed` 同在仓库，构建仍打印轮换警告。
- 实测：`python tools\vantheor.py test --timeout 60` 全绿（19 个 QEMU 场景 + `selfhost 固定点`
  + 宿主测试，`vantheor-pqsign` 新增 10 项）；`boot-signature` 的篡改仍以
  `reason=signature` 拒绝，`pq anchors=8`。
- 事实边界：无 TLS 传输层、无 X.509/ASN.1、无证书吊销与有效期、无 OCSP；LMS 每次构建换钥匙，
  跨构建的钥匙轮换/持久化序号未实现；根种子仍是仓库内开发密钥。

## 2026-12-08 · 电源 v2：ACPI 复位重启、S3 睡眠与独立安装介质

- **重启路径**：`acpi.rs` 解析 FADT 的 `Flags.RESET_REG_SUP`、`RESET_REG` 通用地址结构与
  `RESET_VALUE`（ACPI 地址空间 0=内存、1=I/O）；`power.rs` 新增 `reboot()`：优先写固件公布的
  复位寄存器（QEMU q35 实测 `0x0cf9:0x0f`），失败再退回芯片组 `0xcf9` 的 `0x02`/`0x06` 时序。
  终端新增 `reboot` / `Restart-Computer` / `:chong`（同一规范命令），日志
  `VANTHEOR power: reboot source=acpi port=0x0cf9 value=0x0f`，随后机器真的重启并在串口
  留下第二次 `VANTHEOR loader: UEFI`（测试断言恰好两次启动）。
- **S3 睡眠**：`sleep_type()` 取代只认 `_S5` 的解析，从 DSDT 读 `_S3`（QEMU q35 的编码是 1），
  终端 `suspend` / `:mian` 写 `SLP_TYP|SLP_EN`；日志给出 control/target 与来源。
  证据取自 hypervisor 而非自述：guest 写完后 monitor 的 `info status` 变成
  `VM status: paused (suspended)`，`system_wakeup` 后回到 `running`。**我们仍不做唤醒续跑**：
  S3 恢复需要睡眠前安装 resume vector，内核没有实现，所以唤醒后 vCPU 不再执行我们的代码，
  测试显式断言串口里没有 `VANTHEOR power: resume`，不宣称“恢复现场”。
- **独立安装介质**：`vantheor_boot` 协议加 `flags` 字段（`BOOT_FLAG_INSTALLER`），loader 在
  ESP 上找 `\VANTHEOR\SETUP` 标记并置位；`tools/image.py` 的 `write_image(..., installer=True)`
  生成带该标记的 `build/vantheor-install.img`。内核看到标记后自动执行安装（无需键盘），日志
  `VANTHEOR loader: medium=installer marker=yes`、`VANTHEOR install: medium=installer auto=yes`、
  `VANTHEOR install: files=9 installed=0 verified=9 ... stamp path="/boot/installed" match=yes`
  （`installed=0` 是因为同一镜像在 persist 初始化时已把 9 个签名载荷种入数据盘，安装步骤逐项
  校验后无需重写）。测试用这块介质启动、另挂一块空白数据盘，最后在数据盘里读回
  `/boot/installed` 并核对摘要；同时断言普通发行镜像不会出现安装器标记。
- 实测：`PASS boot-power-cycle boots=2 reset=acpi:0x0cf9:0x0f s3=1 runstate=suspended->running guest_resumed=0`、
  `PASS boot-install-medium medium=vantheor-install.img files=9 installed=0 verified=9 digest=f3b8972d...`。
- 事实边界：电池与热区仍未实现——QEMU q35 不提供 ACPI0003 电池设备，热区 `_TMP` 是 AML 方法，
  需要 AML 解释器；`/boot/installed` 仍未签名，它是安装记录（摘要与路径），可被改坏但会在下次
  启动比对时报 mismatch，不具有密码学签名。

## 2026-12-08 · 音频 v2：采样率切换与录音通路

- `kernel/src/hw/ac97.rs` 把原来「一次 48 kHz 播放」改成三段可验证的流程：
  - **采样率切换**：同一段 4800 帧方波先用 `PCM_FRONT_DAC_RATE=48000` 播放，再写 16000
    播放同一段，最后恢复 48000；每次写入后回读寄存器，只有回读等于写入才继续。两次播放
    用 TSC 计时，16 kHz 必须是 48 kHz 的约 3 倍才算通过——这是「速率寄存器真的驱动取样
    消耗」的直接证据，而不是只把值写进去。多次运行的 TSC 比值在 3.03–3.38 之间（理论 3.00）。
  - **录音通路**：解除 Record Gain 静音并选 MIC 输入，`PCM_LR_ADC_RATE=48000` 回读确认后，
    用 PCM-in 通道（bus master 0x00 组）建两项描述符表并启动，等待 CIV/PICB 与状态位。
    宿主环境没有采集源：QEMU 的 `wav` 后端 `max_voices_in = 0`（源码可见），本机
    DirectSound 也报 `Could not initialize DirectSoundCapture`，因此引擎不会推进。
    驱动如实输出 `capture ... completed=0` 与 `capture host_input=none
    reason=no-backend-input-voice`，不宣称录到了声音。
  - 等待循环从「固定 6 万次端口写」改成 TSC 截止时间（播放 6e9 周期、采集 1e9 周期）。
    原来的固定次数在宿主负载高时会先到时，导致 100 ms 的缓冲被误判为停滞。
- `tools/vantheor.py`：`audio_test` 断言两次播放的 `rate`/`readback`、`civ=1 picb=0`、
  16 kHz 的 cycles ≥ 2×48 kHz，以及采集行的存在与 `completed` 语义（完成则要求
  CIV/PICB/BCIS；未完成则必须出现 `host_input=none`）。WAV 侧仍校验立体声 16 位、
  峰值 ≥1000、过零 ≥8（本次 `peak=8000`、过零 170 余次）。
- 实测：`PASS boot-audio ... rate=44100 peak=8000 transitions=173 cycles≈3x capture_completed=0`。
- 事实边界：HDA 控制器仍未实现；录音只到「编解码器 + 总线主控编程 + DMA 描述符被启动」，
  没有可用的宿主采集源，因此没有真实录音样本；无中断（仍靠 CIV/PICB 轮询），无音量渐变。

## 2026-12-08 · GPU v2：MSI-X 中断与真实扫描输出截图复核

- `kernel/src/hw/virtio_gpu.rs`：
  - **MSI-X**：遍历 PCI 能力链找到标准 MSI-X 能力（ID `0x11`），按 table BIR/offset 映射表页，
    给 entry 0 写入「目的 APIC id + 向量 46、data=46、control=0（未屏蔽）」，置 message control
    的使能位并打开命令寄存器的 memory space + bus master，然后把 control 队列的
    `queue_msix_vector` 设为 0。`trap.rs` 新增向量 46 分支（读 ISR 清状态后 EOI），
    `session.rs` 在打印 `session: ready` 之前跑 `msix_selftest`：发一条 `GET_DISPLAY_INFO`，
    以 `sti; hlt; cli` 等消息到达。证据行：`VANTHEOR gpu: msix vector=46 table=0x80812000 entry=0`、
    `VANTHEOR gpu: msix vector=46 irqs=1 status=ok`。
  - **补齐 2D 显示协议链路**：此前只发 `RESOURCE_CREATE_2D`/`ATTACH_BACKING`/`SET_SCANOUT`，
    设备端的 2D 图像其实在宿主内存里，从未被写入。现在补上 `RESOURCE_TRANSFER_TO_HOST_2D`
    （整幅 320×200、offset=0）与 `RESOURCE_FLUSH`（整幅矩形），命令数 `driver ready commands=7`。
- `tools/vantheor.py`：`gpu_test` 在 `session: ready` 后通过 QEMU monitor 发 `screendump screen.ppm`，
  新增 `read_ppm` 解析 P6 PPM，断言截图尺寸不小于扫描输出，并逐点校验
  `(R,G,B) = (0x40, y & 0xff, x & 0xff)` 与内核写入 B8G8R8X8 后备存储的公式一致；
  同时断言 `msix vector=46 ... status=ok` 且 `irqs>=1`。截图留档为 `build/boot-gpu.ppm`。
- 实测：`PASS boot-gpu ... screenshot=build/boot-gpu.ppm size=320x200 msix_irqs=1`。
  这一步纠正了此前的两处不实描述：MSI-X 已实现（不再是「轮询 used ring、无 MSI-X」），
  扫描输出也不再只靠「设备接受了 SET_SCANOUT」，而是由宿主机截图逐像素复核。
- 事实边界：QEMU `GET_DISPLAY_INFO` 在 headless 下仍返回设备配置的输出尺寸（1280x800），
  不是扫描矩形，因此它不能当作扫描输出的证明；证明来自 monitor 截图。3D/virgl 仍未实现：
  本机 QEMU 虽有 `virtio-gpu-gl-pci`/`virtio-vga-gl`，但 virgl 的命令集（capset、context、
  submit、fence）未实现，`VIRTIO_GPU_F_VIRGL` 也未协商，所以不宣称任何 3D 能力。
  桌面仍由 CPU 写 GOP 线性帧缓冲，virtio-gpu 只扫描输出驱动自有的 320×200 渐变表面。

## 2026-12-08 · 网络 v2：TCP 真实握手、窗口、重传与关闭

- `kernel/src/hw/e1000.rs` 在网络 v1 之上加了 TCP 最小实现，驱动方式是最贴近真实对端的一种：
  QEMU 用户态网络的 `hostfwd=tcp:127.0.0.1:HOST-:2323` 让宿主侧一个普通客户端连进来，
  内核作为**被动打开**的一方完成真实握手。协议路径全部是实帧：
  - **状态机**：`Closed → Listen → SynReceived → Established → LastAck → Closed`。收到 SYN 校验
    目的端口、伪首部校验和后回 SYN+ACK（带 MSS=1460 选项）；只有 `ACK` 等于自己的 `snd_nxt`
    才进入 Established，RST 退回 Listen。
  - **窗口**：SYN+ACK 与每个 ACK 都通告 `rcv_wnd=4096`，记录对端 `snd_wnd`，发送前按窗口判断；
    证据行打印双方的窗口。
  - **序号与确认**：`rcv_nxt` 按载荷长度推进，接收后立即回 ACK；`snd_una/snd_nxt` 跟踪未确认
    数据，纯 ACK 只推进 `snd_una`，不会误清未确认数据。
  - **重传**：用 100 Hz 调度节拍做 RTO（10 tick）。为让重传真的被观测到，测试对**第一个数据段
    做受控丢包**（不写到发送环），定时器到期后把同一段载荷按 `snd_una` 重发，宿主回声证明
    重发的段真的到达。证据里明确写 `attempt=1 reason=injected-drop`，不把它伪装成链路随机丢包。
  - **关闭**：收到对端 FIN 后 ACK+FIN、进入 LastAck，收到最终 ACK 后输出
    `tcp closed state=closed received=.. echoed=.. retransmits=1`。
- **接收路径改造**：中断处理不再解析后丢弃，而是把整帧复制进 4 槽帧队列（满则计数丢弃）；
  会话循环新增 `e1000::service()`，在线程上下文弹出帧、校验 TCP 校验和并推进状态机，发送也
  在线程上下文完成。接收队列让"中断只做最少工作"这条约定保持不变。
- `tools/vantheor.py`：`qemu_command` 增加 `host_forward`，`net_test` 用真实本地连接驱动 TCP：
  等待 `VANTHEOR session: ready` 后连接转发端口，发送 `VANTHEOR-TCP`，逐字节校验回声后关闭；
  断言 SYN、Established（双方窗口 > 0）、接收载荷逐字节一致、受控丢包记录、重发 `sent=yes`、
  FIN 与 `closed`（`received=echoed=12`、`retransmits=1`）。
- 实测证据（`build/boot-net.serial.log`，临时端口与 ISN 每次启动不同）：
  `tcp listen port=2323 mss=1460 window=4096`、
  `tcp syn peer=10.0.2.2:<临时端口> irs=768001 iss=1447100726 state=syn-received`、
  `tcp established peer=10.0.2.2:<临时端口> snd_wnd=65535 rcv_wnd=4096`、
  `tcp received bytes=12 total=12 payload="VANTHEOR-TCP"`、
  `tcp retransmit segment=data attempt=1 reason=injected-drop bytes=12`、
  `tcp retransmit segment=data attempt=2 sent=yes bytes=12 seq=1447100727 window=65535`、
  `tcp fin peer=10.0.2.2:<临时端口> received=12 echoed=12 state=last-ack`、
  `tcp closed state=closed received=12 echoed=12 retransmits=1`。
- 验证：`python tools\vantheor.py test --timeout 60` 全通过（宿主单元测试 + `selfhost 固定点成立`
  + 18 个 QEMU 场景）。
- 事实边界：只有**被动打开**的单连接服务端；没有主动连接（`connect`）、没有套接字系统调用与
  端口多路复用、没有乱序重组/去重、没有拥塞控制与 Nagle、没有 SACK/时间戳选项、没有
  TIME_WAIT 计时（LastAck 收到 ACK 直接 Closed）、只有 IPv4 与单网卡；重传路径由受控丢包触发，
  不是随机链路丢包。DNS 解析仍未验证。

## 2026-12-08 · 网络 v1：IPv4 / ICMP / UDP / DHCP 与接收中断

- `kernel/src/hw/e1000.rs` 在既有 ARP 之上加了一层真实 IPv4 栈，全部收发都走同一对 DMA
  描述符环，没有旁路或伪造帧：
  - **IPv4**：构造 20 B 头（版本/IHL、总长、标识、TTL=64、协议、头部校验和）并做接收侧解析
    （长度、版本、IHL、总长、头部校验和逐项校验后才交付上层）。
  - **ICMP**：向网关 10.0.2.2 发 `echo request`（16 B 载荷、真实校验和），只在收到
    `type=0`、id/seq 匹配、校验和折叠为 `0xffff` 的应答时才判成功。
  - **UDP**：带 IPv4 伪首部的完整校验和；DHCP 的 DISCOVER/REQUEST 都用它发出。
  - **DHCP**：真实 DORA——广播 DISCOVER（0.0.0.0:68 → 255.255.255.255:67，`flags=0x8000`）
    → OFFER → REQUEST（option 50/54）→ ACK，并解析 option 1/3/6/51 得到掩码、网关、DNS 与租期；
    得到的地址随后真的用于 ICMP 源地址（`source=dhcp`）。DHCP 失败时退回静态 10.0.2.15 并打印
    `dhcp state=failed`，不会假装成功。
  - **发送环**：改为 8 项轮转 + 等待 `DD` 后才复用描述符（旧实现固定用 0 号项，第二个包会因
    `TDH==TDT` 发不出去）。
- **接收中断**：`route_interrupt` 从 PCI 配置空间 `0x3c` 读固件写入的 Interrupt Line/Pin，
  按 16–23 用 PCI link GSI（level、active high）或 1–15 走 MADT 覆盖路由到向量 45；`IMS` 只开
  接收类原因（RXT0/RXDMT0/RXO/RXSEQ/LSC）。`trap::dispatch` 在 `EOI` 之前调用
  `e1000::on_irq()`：读 `ICR` 清原因（同时撤销电平线）并把接收环排空、按以太网类型/IP 协议
  记录最后一帧。会话入口用 `irq_selftest` 发第二个 ping，在定时器节拍限定内用 `sti; hlt; cli`
  等待，只有中断真的把这一帧搬走才算通过。
- `tools/vantheor.py` 的 `net_test` 升级为端到端断言：等待 `VANTHEOR net: irq line=`，校验
  DORA 全流程、租约值（10.0.2.15 / 掩码 / 网关 / 租期 > 0）、ICMP 应答（TTL 非零、≥8 B）、
  路由行与中断报告一致、`rx_irqs ≥ 1`、`frames ≥ 1`、`last=icmp`、`icmp_type=0`、`icmp_seq=2`、
  `cause != 0` 且 `status=ok`。
- 实测证据（`build/boot-net.serial.log`）：
  `dhcp discover transaction=0x56174e05 udp=68->67`、`dhcp offer address=10.0.2.15 server=10.0.2.2`、
  `dhcp ack address=10.0.2.15 mask=255.255.255.0 gateway=10.0.2.2 dns=10.0.2.3 server=10.0.2.2 lease=86400 state=bound`、
  `ipv4 configured address=10.0.2.15 ... source=dhcp`、
  `icmp echo id=0x5641 seq=1 target=10.0.2.2 reply=ok ttl=255 bytes=40`、
  `driver ready tx=4 rx=4 source=dhcp`、`irq route line=11 pin=1 gsi=11 vector=45`、
  `irq line=11 pin=1 gsi=11 vector=45 rx_irqs=1 frames=1 last=icmp icmp_type=0 icmp_seq=2 cause=0x83 status=ok`。
- 验证：`python tools\vantheor.py test --timeout 60` 全通过（宿主单元测试 + `selfhost 固定点成立`
  + 18 个 QEMU 场景）。
- 事实边界：仍**没有 TCP**（握手/重传/窗口未实现）、没有套接字系统调用与端口复用、没有 ARP
  缓存表（只保存网关 MAC）、没有 DNS 解析验证（UDP 的往返由 DHCP 证明，未向外网发查询）、
  没有分片重组、没有 MSI/MSI-X（走 PCI INTx）、只有单网卡与 IPv4。中断路由行 `line=11` 来自
  QEMU q35 固件写入的 Interrupt Line；16–23 与未编程的回退分支代码存在，但本轮只实测了 line=11。

## 2026-12-08 · Linux 兼容 L1：真实系统调用扩展

- `crates/linux-abi` 新增系统调用号与 ABI 常量：`brk=12`、`writev=20`、`arch_prctl=0x9e`、
  `set_tid_address=218`、`getrandom=318`，以及 `ARCH_SET_FS=0x1002`/`ARCH_GET_FS=0x1003`、
  `struct iovec` 的 16 字节布局、`writev` 最多 8 项上限与 `EINVAL`。
- `kernel/src/linux.rs` 把这五个调用翻译成 VANTHEOR 服务，而不是返回成功的空实现：
  - `arch_prctl` 真正读写 `IA32_FS_BASE`（`0xC0000100`）；`ARCH_GET_FS` 回读 MSR 本身，程序退出后
    内核把 FS 基址清零。用户态用 `mov fs:[0x20]` 存取，证明 CPU 真的应用了新基址。
  - `brk` 以 `0x8000_0010_0000` 为堆底、上限 512 KiB；向上增长时逐页
    `memory::map_user_anonymous` 映射真实零页并 `invlpg`，缩小只降低记录值（页保持映射），
    越界请求返回当前 break。
  - `set_tid_address` 记录 `clear_child_tid` 指针并返回 tid=1；`exit`/`exit_group` 先向该地址写 0
    （真实 Linux 语义），内核记录并断言写入确实发生。
  - `getrandom` 从 TSC 播种的 xorshift64 取字节，单次最多 256 字节；如实声明这是伪随机而非
    密码学熵源，全零块强制首字节非零。
  - `writev` 校验描述符表（≤8 项）与每个 iovec 范围，累计 ≤256 字节后沿既有串口路径写出，
    返回拼接字节数；表外数量返回 `EINVAL`，越界指针返回 `EFAULT`。
- 内嵌冒烟程序 `kernel/userland/linux_smoke.rs` 增加五段真实断言：FS 基址往返与 `%fs` 存取、
  `brk(0)`/增长/尾字节可写、`set_tid_address` 返回 1、`getrandom` 16 字节非全零、`writev`
  两个缓冲区拼接。新增串口证据行：
  `VANTHEOR linux: compat verified syscalls=17 exit=0 mmap=0x8000040000 brk=0x8000102000 tid_cleared=1 random=16`。
- `tools/vantheor.py` 的 Linux 兼容断言升级：`syscalls >= 16`、`brk > 0x8000_0010_0000`、
  `tid_cleared = 1`、`random >= 16`，仍要求 `exit=0` 与 `mmap=0x8000040000`。
- 验证：`python tools\vantheor.py test --timeout 60` 全通过（宿主单元测试 + `selfhost 固定点成立` +
  18 个 QEMU 场景；`build/boot-release.serial.log` 里可直接读到上述数值）。
- 事实边界：本机离线工具链只装了 `x86_64-pc-windows-gnu`/`x86_64-unknown-none`/`x86_64-unknown-uefi`，
  没有 `*-linux-musl`/`*-linux-gnu` 目标，因此**仍未运行过任何外部 libc 二进制**；17 次调用全部来自
  构建期嵌入的静态冒烟程序，只证明这条 ABI 通路与内核语义，不证明 glibc/musl 程序可运行。
  动态链接、信号、线程、`/proc`、文件系统调用等 L2 内容尚未开始；`brk` 上限 512 KiB，
  `getrandom` 是非密码学 PRNG。

## 2026-12-08 · 终端多方言命令解析与独属命令

- 新增 `crates/shellcmd`（`no_std`、可宿主单测）：把 POSIX / CMD / PowerShell / macOS / 原生五种
  拼写解析成一条规范命令，表驱动 `TABLE` 覆盖 `ls`/`dir`/`Get-ChildItem`/`gci`/`列`/`:lie`、
  `cat`/`type`/`Get-Content`/`gc`/`读`/`:du`、`pwd`/`Get-Location`/`:zhi`、`clear`/`cls`/`Clear-Host`/`:qing`、
  `ps`/`tasklist`/`Get-Process`/`:cheng`、`uname`/`ver`/`sw_vers`/`:ming`、`uptime`/`:shi`、
  `free`/`:xian`、`run`←`open`/`start`/`:pao`、`help`←`man`/`?`/`:bang`、`echo`/`Write-Output`、
  `save`/`:cun`、`install`/`:zhuang`、`audit`/`:zhen`。解析结果带着方言名与原始拼写，便于审计。
- 开关只做白名单翻译：`dir /w` 与 `ls -l` 都映射成规范开关 `-l`，表外开关（`dir /q`、`ls -a`）
  返回 `FLAG NOT IMPLEMENTED` 而不是猜语义；CMD 的 `/x` 只在“斜杠加一个字母”时才当开关，
  因此 `type /etc/motd` 的路径不会被误判。
- `kernel/src/apps.rs` 的终端改为先解析再分发：每次方言替换都向串口打印一行
  `VANTHEOR cli: <dialect> <typed>-><canonical>`（例如 `cmd dir->ls`、`native :ming->uname`），
  命令历史仍记录用户原始输入而不是规范形式；`help` 改为列出可键入的原生命令。
- 新增 `ls -l`（文件显示字节数）与 `cls`/`clear`（清屏并把行计数归零）两条真实实现，
  使 `dir /w`、`cls` 有可验证的行为，而不是空映射。
- `tools/vantheor.py`：`type_keys` 补齐非字母键名（`slash`/`minus`/`dot`/`shift-semicolon` 等），
  之前只能键入字母数字与空格；新增 `shell_test`（`boot-shell`），依次键入 11 条跨方言命令，
  断言同义命令回复逐字节相同、方言替换行存在、未支持开关被拒。
- 验证：`cargo test -p vantheor-shellcmd` 8 例通过；`python tools\vantheor.py test --timeout 60`
  全通过（宿主单元测试 + `selfhost 固定点成立` + 18 个 QEMU 场景，新增 `boot-shell`）。
- 事实边界：汉字命令名（`列`/`读`/…）已在解析表中，但 PS/2 与 USB HID 键盘只产生 ASCII 扫描码，
  没有输入法就键入不了汉字，因此可键入形式是 `:` 加拼音；`copy`/`move`/`del`、`free -m`、
  `ps aux` 等没有实现或没有对应开关的写法不会凭空成功。

## 2026-12-08 · 网络、GPU、音频、电源与安装器

- 新增 `kernel/src/hw/e1000.rs`：按 `0x8086:0x100e/0x100f` 选中 82540EM，写全 1 测 BAR0 长度后
  逐页 `map_mmio_page`，`CTRL.RST` 复位并等自清，读 `RAL0/RAH0` 得 MAC、`STATUS` 判链路速度与双工，
  在自有静态内存上建 16 项接收环 / 8 项发送环（`#[repr(C, align(16))]` 描述符、2048 B 对齐缓冲），
  向 QEMU 用户态网关 10.0.2.2 发真实 ARP 请求并轮询收到应答。证据行：
  `VANTHEOR net: e1000 bar=.. mac=.. link=up speed=1000 duplex=full`、
  `arp request target=10.0.2.2 tx=1`、`arp reply from=10.0.2.2 mac=52:55:0a:00:02:02 status=ok`、
  `driver ready tx=1 rx=1`。边界：没有 IP/ICMP/TCP/UDP、没有中断（轮询收环）、没有 DHCP。
- 新增 `kernel/src/hw/virtio_gpu.rs`：遍历现代 virtio-pci capability 列表（`cap_len`/`cfg_type`/`bar`
  的偏移易错，按 0/1/2/3/4 顺序解析）定位 common/notify/device 窗口，置 `ACKNOWLEDGE|DRIVER`、
  协商 `VIRTIO_F_VERSION_1`（高字 bit0）后置 `FEATURES_OK`，用 `#[repr(C, align(4096))]` 静态内存
  装 control virtqueue（队列 0、8 项、desc/avail/used 三段地址、`NO_VECTOR` 轮询）再置 `DRIVER_OK`；
  依次发 `GET_DISPLAY_INFO`、`RESOURCE_CREATE_2D`、`RESOURCE_ATTACH_BACKING`（320×200 B8G8R8X8
  渐变）、`SET_SCANOUT`（字段顺序是 rect → scanout_id → resource_id，写反设备回 `0x1202`）。
  证据行：`VANTHEOR gpu: virtio common=.. notify=.. queue=0 features=0x30000002/0x00000101 scanouts=1 status=0x0f`、
  `scanout0=1280x800 enabled=1 response=0x1101`、`scanout set=320x200 resource=1 accepted=1`、
  `driver ready commands=4`。边界：桌面仍由 CPU 写 GOP 帧缓冲；无 3D/virgl/MSI-X；headless 下
  `GET_DISPLAY_INFO` 报宿主机窗口尺寸，无法用截图复核扫描输出。
- 新增 `kernel/src/hw/ac97.rs`：AC'97 编解码器（混音 BAR0 + 总线主控 BAR1），软复位后读
  `VENDOR_ID1/2`、把 master/PCM 音量置 0 dB、DAC 速率写 48000；总线主控按 Intel ICH 布局
  （三通道 16 字节步长，播放通道从 0x10 起：`BDBAR/CIV/LVI/SR/PICB/CR`），描述符长度按
  AC'97 语义填**16 位采样数**而不是字节数，写两项描述符表后 `RPBM` 启动，用 `CIV`/`PICB`
  判定播放完成（`DCH` 在复位后本来就是 1，不能当启动标志）。证据行：
  `VANTHEOR audio: ac97 mixer=0x6000 bus=0x6400 vendor=0x8384:0x7600 rate=48000`、
  `stream bdl=.. bytes=19200 civ=1 picb=0 status=0x000f`、`driver ready played=19200`；
  `boot-audio` 另外解析宿主 `-audiodev wav` 落盘的 WAV，断言立体声 16 位、峰值非零、有 80 余次过零。
  原计划用 QEMU 的 HDA 控制器，实测其 CORB 只处理第一条命令（`corb_rp = 1` 后不再前进），
  故删除 `hda.rs` 改走 AC'97，`-device AC97` 也带来真实的宿主 WAV 证据。边界：只播放、单缓冲、
  轮询、无录音与采样率切换。
- 新增 `kernel/src/hw/power.rs` 与 SCI 分发：FADT 的 `SCI_INT` 经 I/O APIC 路由到向量 66，
  清 `PM1_STS` 后开 `PM1_EN.PWRBTN` 与 `PM1_CNT.SCI_EN`；SCI 到达时先清状态再关机。
  DSDT 地址在 FADT 偏移 40（36 是 FACS），`acpi::s5_type` 现场解析 `_S5_` 的 AML 整数，
  QEMU 实测 `SLP_TYP=0`（硬编码 5 会让 `system_powerdown` 无声失败），`PM1_CNT` 必须按 16 位访问
  （32 位读回 `0xffff0001`）。证据行：`VANTHEOR power: sci gsi=9 vector=66`、
  `acpi pm1a event=0x0600 control=0x0604 sci=9 status=0x0001 pwrbtn=enabled s5=0 source=dsdt`、
  `acpi event pwrbtn`、`shutdown s5 control=0x0001 target=0x2001`，QEMU 以状态 0 退出。
- 新增 `kernel/src/install.rs` 与终端命令 `install` / `install repair`：把 9 个装机载荷经签名写入卷、
  逐文件回读验签并比对字节，按固定顺序把「路径 + 载荷 SHA-256」折叠成一份清单摘要，写入
  `/boot/installed` 并回读校验；`fs::payload_files()` 暴露同一份装机清单，避免测试与运行路径分叉。
  `fs::init` 在挂载到带安装记录的盘时重算摘要并打印
  `VANTHEOR install: verified digest=.. files=9 match=yes`。证据行：
  `VANTHEOR install: files=9 installed=0 verified=9 bytes=47991 digest=..`、
  `stamp path="/boot/installed" bytes=111 digest=.. match=yes`。
- `tools/vantheor.py` 新增四个 QEMU 场景与断言：`net_test`（PCI 报 1 块网卡、ARP 应答 MAC ≠ 本机
  MAC）、`power_test`（`system_powerdown` 后 QEMU 状态 0、`source=dsdt`、`SLP_TYP/SLP_EN` 位正确）、
  `gpu_test`（加载器 GOP 与内核帧缓冲一致、`status&0x0f==0x0f`、`VIRTIO_F_VERSION_1`、`0x1101`）、
  `audio_test`（三条音频行 + 宿主 WAV 解析）；并把 `gpu`/`audio`/`network` 三个参数加进 `qemu_command`
  （`virtio-vga`、`AC97,audiodev=`、`e1000,netdev=`）。
- `install_test` 覆盖安装器三段：空盘首次 `install` 判定完整、`install repair` 重写 9 个载荷且摘要不变、
  宿主从原始数据盘镜像按 Vantheor FS 元数据读出 `/boot/installed` 并与串口摘要逐字符比对；第二次启动
  校验 `match=yes`、`seeded=0`、不重新格式化。
- 验证：`python tools\vantheor.py test --timeout 60` 全通过（宿主单元测试 + `selfhost 固定点成立` +
  17 个 QEMU 场景，新增 `boot-net`、`boot-power`、`boot-gpu`、`boot-audio`、`boot-install`）。
- 事实边界：网络只有 ARP 往返；GPU 只有 control queue（桌面仍是 CPU 软渲染）；音频只有 AC'97 播放
  （HDA 未实现）；电源只有 S5 关机；安装介质与启动镜像共用同一 UEFI 镜像，没有独立安装 ISO/USB 介质，
  loader 与内核仍从启动介质加载，`/boot/installed` 是记录而非可执行内容，不参与验签。

## 2026-12-08 · 卷目录层级与每文件 Ed25519 签名

- `crates/vantheorfs` 升到 `VERSION=3`：元数据块从 8 扇区扩到 17 扇区，每个表项从 64 B 扩到
  256 B，字段改为「绝对路径（≤64 B）+ 路径长度 + 标志 + 长度 + CRC-32 + 载荷 LBA + 64 B 签名」。
  文件表不再存扁平名字，`/boot/state`、`/apps/worker`、`/home/note` 都是真实路径；
  目录没有独立表项，由路径前缀推导，新增 `parent()` 取父路径、`Image::slots()` 返回槽号与表项
  （槽号决定载荷 LBA，不能与「第 n 个已用项」混用）。
- 路径校验与 VFS 对齐：必须以 `/` 开头、无尾斜杠、无空段/`.`/`..`、长度 ≤64 B，非法路径在
  写入与解码两侧都拒绝，因此旧镜像的 `A_<名字>` 名字不再被接受，`VERSION=2` 盘会被判为
  `Corrupt` 并要求重新格式化。
- 每文件签名：签名消息是「路径零填充到 64 B + 载荷的 SHA-512 摘要」，`sign_payload`/
  `verify_payload` 由 `vantheorfs` 统一实现，`store_signed_file` 在落盘前验签、`read_signed_file`
  在回读时验签并区分 `Unsigned`（没有签名）与 `BadSignature`（签名不符）；CRC 只证明「没有撕写」，
  签名才证明「是构建签过的那份字节」。
- 装机载荷全部签名：爻言样例源码从 `kernel/src/fs.rs` 的字面量移到
  `kernel/userland/samples/*.yao`，`kernel/build.rs` 读取 4 个样例与 5 个原生 ELF，用开发密钥
  生成 `volume_signatures.rs`（路径 → 签名表 + 公钥），`persist.rs` 用 `include!` 引入。
  内核因此没有任何「绕过签名直接写 `/apps`」的路径：运行期 `write_persistent` 只镜像 `/home`。
- 卷镜像与执行都验签：`fs::init` 逐文件回读并打印
  `VANTHEOR volume: file path="..." bytes=.. lba=.. signed=..`，`/apps` 走 `volume_read_verified`，
  失败的文件计入 `rejected` 并打印 `VANTHEOR volume: rejected path="..." reason=...`，
  `run`/`exec` 每次装载前重新验签。
- 汇报行扩展为 `VANTHEOR volume: mounted=.. loaded=.. seeded=.. nodes=.. signed=.. verified=.. rejected=..`。
- 验证：`python tools\vantheor.py test --timeout 60` 全通过，新增 `boot-signature` 场景
  （QEMU 场景共 12 个）：先正常启动拿到 `/apps/echo` 的 LBA，再改一个载荷字节并**重算 CRC 与
  元数据块校验和**，第二次启动输出 `rejected path="/apps/echo" reason=signature` 且
  `verified=8 rejected=1`，内核照常进入会话。
- 事实边界：卷最多 32 个文件、单文件 16 KiB、路径 64 B；无独立目录项、无硬链接、无权限位与属主；
  `/home` 只做 CRC 不签名；签名密钥仍是构建期开发密钥（无私钥隔离、无证书链、无轮换）。

## 2026-12-08 · xHCI 与 USB HID 真实输入

- 新增 `kernel/src/hw/xhci.rs`：从 PCI 选 class 0x0c / subclass 0x03 / prog-if 0x30 的控制器，
  `pci::memory_bar_size` 用写全 1 回读测出 BAR 长度，`map_mmio_page` 逐页映射为不可缓存内存。
  驱动顺序为停机 → `HCRST` → 等 `CNR` 清零 → 写 `DCBAAP`/`CONFIG.MaxSlotsEn`/`CRCR`(`RCS=1`)
  → `ERSTSZ=1`/`ERSTBA`/`ERDP` → `USBCMD.RS`。事件环用自建段表，环形队列的尾 TRB 是带
  `TC` 的 Link TRB，每次绕回时按新周期重写。
- 端口与枚举：`PORTSC` 先补 `PP`，有 `CCS` 才 `PR` 复位并等 `PRC`，写回时清 RW1C 且不碰
  `PLS`；`ENABLE SLOT` 从命令完成事件取槽号，`ADDRESS DEVICE` 的输入上下文同时加槽与 EP0
  （EP0 dequeue 指向独立控制环，bit0 为 DCS），随后真实读设备/配置描述符，
  `SET_CONFIGURATION(1)`、`SET_PROTOCOL(0)`、`SET_IDLE(0)`，再用 `CONFIGURE ENDPOINT`
  把 EP1 IN 挂到报告环并入队第一个 Normal TRB。
- 控制传输按 xHCI 语义填三个阶段：Setup 带 `IDT` 与 `TRT`，Data 阶段 `DIR=1` 表示设备到主机，
  Status 阶段方向相反；`GET_DESCRIPTOR` 的 `wValue` 直接由类型字（0x0100/0x0200）构成，不再左移。
  运行期寄存器基址 +0x20 起才是中断器 0（+0 是 MFINDEX），`ERSTBA` 高半写入时控制器才锁存段表。
- HID 输入：会话循环在每次派发前轮询事件环，按 `slot`/`DCI` 过滤传输事件，解析 8 字节引导
  键盘报告（修饰键 + 6 个 HID 用途码，按下沿去重）与 3 字节鼠标报告，折算成 set 1 扫描码后
  写入 PS/2 使用的同一条 `input` 队列，因此桌面焦点、终端历史与光标编辑对 USB 键盘完全透明。
  串口证据 `VANTHEOR hw: xhci ...`、`VANTHEOR usb: device/interface/hid ready ...`、
  `VANTHEOR usb: key usage=.. scancode=.. shift=.. reports=..`、`VANTHEOR usb: pointer x=.. y=..`。
- 无 PS/2 的机器不再报错：`input::init` 返回 `online=false` 时主流程只打
  `VANTHEOR input: irq unavailable reason=i8042 offline`，不再向不存在的 8042 发命令。
- 验证：`python tools\vantheor.py test --timeout 60` 全通过，新增 `boot-usb` 场景（QEMU 场景共 11 个）：
  `-machine q35,accel=tcg,i8042=off -device qemu-xhci -device usb-kbd`，monitor `sendkey` 只能落到
  USB 键盘，`command="free"` 被执行且 `key_irqs=0`，另有至少 5 条 `VANTHEOR usb: key usage=` 逐键证据。
- 事实边界：单控制器、单槽、单 HID 接口；只认引导协议键盘（1）与鼠标（2），不解析报告描述符；
  事件环只轮询、未启用 MSI-X/INTx（最坏延迟一个定时器 tick）；无 hub、热插拔重枚举与等时/批量端点；
  `boot-usb` 只覆盖键盘，鼠标路径用一次性手工探针验证，尚未进入自动回归。

## 2026-12-08 · 管道与写时复制

- 进程间管道：`kernel/src/proc.rs` 新增 4 个管道槽（每个 512 B 定长环形缓冲）与
  `PIPES` 表；`Fd { kind, pipe }` 四槽描述符表，fd 0 预留 stdin、fd 1 是控制台。
  系统调用 `SYS_PIPE=8`（返回 `read | write << 32`）、`SYS_READ=9`、`SYS_CLOSE=10`，
  `SYS_WRITE=1` 从「只写控制台」扩展为按 fd 分派。
- 阻塞语义：空的管道读到空、满的管道写不进去时，进程不再空转，而是存帧后记
  `Wait::Pipe { pipe, write }` 并进 `Blocked`；`fork` 继承的描述符会计入端点引用数，
  `close`/`exit` 递减，最后一个写端关闭后读者拿到 0 字节（EOF），两端都关闭即释放管道槽。
  原本的 `wait_for: u32` 被 `Wait { None, Child(pid), Sleep, Pipe{..} }` 取代，管道唤醒
  不会误唤醒阻塞在 `wait` 的父进程或睡眠进程。
- 延迟完成：管道传输必须落在能寻址用户缓冲的时刻，所以 `dispatch` 在
  `activate_root(进程根)` 之后、`iretq` 之前完成挂起的传输并把结果写进该进程保存的
  trap 帧（`rax`）；若管道的可读/可写状态又被改变，进程保持原帧继续阻塞。
- 写时复制：`paging::clone_user_root` 不再逐页深拷贝，改为拷贝父进程的页表树、
  把每个叶子映射成「只读 + 软件位 COW(1<<9)」交给子进程，父进程自己的叶子也清掉
  可写位并 `invlpg`；`fork` 只新建 4 张页表帧。`memory::copy_on_write_fault` 挂在
  `trap.rs` 的 `#PF` 路径上：`PRESENT|WRITE` 且落在用户窗口且叶子带 COW 位时，
  `paging::copy_on_write` 分配新帧、整页复制、把叶子改成私有可写，再让出错指令重试；
  用户态与内核态（内核替进程写用户缓冲）写故障走同一条路径。串口证据
  `VANTHEOR memory: cow page=.. shared=.. private=.. free=.. faults=.. pid=..`。
- 页帧引用计数：`memory` 新增 4 GiB 物理范围的 `SHARE_COUNTS` 字节表；
  `allocate_user_frame` 置 1，`fork` 每共享一页 +1，`destroy_user_root` 逐叶 −1、
  归零才真正归还，因此销毁任一地址空间都不会释放另一侧仍在映射的页。
- 用户程序：新增 `kernel/userland/native_pipe.rs`，父进程建管道 → `fork` → 双方各关一端 →
  子进程 `sleep` 后写入 31 字节并退出 → 父进程从空的管道阻塞读、被唤醒后打印、
  再读到 EOF、`wait` 拿回状态 3。`kernel/build.rs` 与 `fs::PROGRAMS` 注册
  `/apps/pipe`，首次启动装机数变为 4 个爻言样例 + 5 个原生程序（`seeded=9`）。
- 验证：`python tools\vantheor.py test --timeout 60` 全通过，新增 `boot-pipes` 场景
  （QEMU 场景共 10 个）：`pipe pid=1 read=2 write=3`、`fork parent=1 child=2`、
  `pipe block pid=1 pipe=0 write=0` 出现在 `pipe write pid=2 bytes=31` 之前、
  `pipe read pid=1 bytes=31`、`pipe payload: hello from child`、`pipe eof pid=1`、
  `exit pid=2 status=3`/`exit pid=1 status=0`；两条 `cow` 记录证明父子各自拿到了不同的私有帧；
  `reclaim pid=2 frames=9 free=X reason=wait` 与 `reclaim pid=1 frames=9 free=X+9 reason=exit`
  证明共享页只在最后一个映射者退出时归还。
- 事实边界：仍是单核 BSP，无 SMP；共享内存只有 fork 的写时复制页，没有 `shm` 段或
  用户态显式共享映射；管道是内核内固定 4 槽 × 512 B，没有命名管道、没有 `select`；
  仍无 USB HID、无卷目录层级与签名、无网络/GPU/音频/电源与安装镜像。

## 2026-12-08 · 进程生命周期：fork / wait / exec 与地址空间回收

- 进程表从 4 槽扩到 8 槽，槽位新增 `ppid`、`wait_for`、`retired`；`wake()` 只唤醒
  `wait_for == SLEEP_WAIT` 的睡眠进程，避免把阻塞在 `wait` 的父进程误判为睡醒。
- `SYS_FORK`（系统调用 5）：`memory::clone_user_space` → `paging::clone_user_root`
  复制内核根全部 L4 项，再为 L4 槽 1（`USER_BASE` 起 2 MiB 窗口）逐级新建 PDPT/PD/PT，
  每个存在的叶子都分配新帧并复制 4 KiB 内容、沿用父页权限位；子进程与父进程不共享物理页。
  trap 帧整份复制后子帧 `rax=0`、父帧 `rax=子 pid`。
- `SYS_WAIT`（6）：扫表回收 `Exited` 子进程并把状态码写回调用者；没有僵尸就记 `wait_for`、
  存帧、`Blocked`。子进程退出时 `finish()` 直接把状态码写进父进程保存的 trap 帧并唤醒它，
  父进程恢复后即拿到返回值。父进程先被回收时 `free_slot` 会把其子进程的 `ppid` 清零，
  已成僵尸的孤儿立即释放。
- `SYS_EXEC`（7）：`user::read_program_name` 从用户窗口取出文件名（限 `/apps` 命名用字符集），
  `replace_image` 从数据卷重读 ELF 建新地址空间，把新 root 与入口帧装进同一 pid 的槽位，
  旧 root 记入 `retired`；`dispatch` 在 `activate_root(kernel_root())` 之后才拆旧映像。
- 地址空间回收：`memory::destroy_user_space` → `paging::destroy_user_root` 沿用户窗口逐级遍历，
  把叶子数据页与 PT/PD/PDPT/根表帧交还 `FrameAllocator`；`crates/memory` 新增
  `Frame::from_address` 以便按物理地址归还。回收请求先进 `PENDING` 队列，只在 CR3 已切回
  内核根之后执行，串口打印 `reclaim pid=.. frames=.. free=.. reason=exit|wait|exec`。
- 用户程序：新增 `kernel/userland/native_fork.rs`（fork → 子进程 exit 5 → 父进程 wait 校验并退出 0）
  与 `native_exec.rs`（exec 装载 `echo`），由 `kernel/build.rs` 编译、`fs::PROGRAMS` 装机为
  `/apps/fork`、`/apps/exec`；首次启动装机数 4 个爻言样例 + 4 个原生程序（`seeded=8`）。
- 验证：`python tools\vantheor.py test --timeout 60` 全通过，新增 `boot-forks` 场景
  （QEMU 场景共 9 个）：`fork parent=1 child=2` 两地址空间不同、`exit pid=2 status=5 reaped=1`、
  `fork parent reaped child`、`exit pid=1 status=0`、`exec pid=3 name=echo` 后
  `echo here and leaving` 与 `exit pid=3 status=3`；四次 `reclaim frames=8` 的空闲帧数只在
  基线与基线−8 之间往返，最终回到基线，证明没有页帧泄漏。
- 事实边界：仍是单核 BSP，无 SMP；`fork` 是整份复制（无写时复制与共享内存）、无管道；
  `exec` 只接受 `/apps` 扁平文件名、不能传参数；输入仅 PS/2，USB HID 未接入。

## 2026-12-08 · 常驻会话、IOAPIC 真实输入、进程调度与可写数据卷

- 常驻会话 `kernel/src/session.rs`：自检结束后不再停机。主循环在队列为空时执行
  `sti; hlt; cli` 等中断，被唤醒后排空输入队列、按事件重绘、唤醒到期睡眠进程、再轮转派发
  用户进程；命令计数变化时打印
  `VANTHEOR session: command="…" reply="…" commands=… events=… frames=… key_irqs=… mouse_irqs=… pointer=x,y`。
  `qemu-test-exit` 特性仍在会话入口写 `0xf4` 退出，回归的确定性终止不变。
- `arch::apic::restart()`：浸泡测试为让最终报告确定性会 `apic::stop()` 关掉周期定时器，
  会话前必须用标定期保存的 period 重装（LVT 周期模式 + `TIMER_INIT`）。缺这一步时整个会话
  只靠按键中断推进，`sleep` 永不醒来——这是本轮定位到的真实缺陷。
- 真实输入：`hw/ioapic.rs` + `hw/init_interrupts` 走 MADT：遮蔽 8259 主从（`0x21/0xA1=0xff`）、
  读 `IOAPICVER` 得重定向项数、`mask_all()` 清固件遗留项、按 GSI 覆盖装 IRQ1→33 与 IRQ12→44、
  解除屏蔽后回读校验；`input::enable_interrupts` 打开 8042 键盘/鼠标中断与鼠标流模式；
  `trap::dispatch` 对 `vector >= 32` 先 `apic::eoi()`，再分派定时器/键盘/鼠标。
  键盘处理 `0xE0` 前缀、Shift 与断码，鼠标按 3 字节包符号扩展并钳制到屏幕。
- 用户进程模型 `kernel/src/proc.rs`（4 槽）：`run <名>` 从数据卷读回 `A_<名>` 的 ELF，
  逐段逐页建 `UserPage`（不同权限段各自独占页，混页会触发取指 NX）、建私有 CR3 与用户栈、
  `iretq` 进 ring 3；`int 0x40` 在进程激活时交给调度器：`SYS_EXIT` 回收状态码、
  `SYS_YIELD` 存帧让出、`SYS_SLEEP` 写 `wake_at` 阻塞、`SYS_WRITE` 校验用户范围后写 COM1；
  定时器在 ring 3 触发时同路径抢占。新增 `kernel/userland/`（`native_worker.rs`、`native_echo.rs`
  与各段 `ALIGN(4096)` 的链接脚本），由 `kernel/build.rs` 直接编译成独立 ELF 装入数据卷。
- 可写数据卷：`fs::init` 首次启动把 4 个爻言样例与 2 个原生程序 `store_file + commit` 装机，
  之后每次启动先列卷再回读；`/apps/x`→`A_x`、`/home/x`→`H_x` 的扁平命名让
  `save <名> <文本>`/`cat <名>`/`run <名>` 直接操作真实文件。幂等判重改用
  `persist::volume_exists`（`image.find`），不再用小缓冲探测（`BufferTooSmall` 会被误判为不存在）。
- Vantheor FS：文件槽位 8 → 32 扇区（单文件上限 4 KiB → 16 KiB），`VERSION` 1 → 2，
  以便安装可执行文件；`crates/hw-abi` 修正 MADT 条目起始偏移为 44（36..39 是 LAPIC 地址、
  40..43 是 flags），新增 `Madt`/`IoApic`/`SourceOverride` 解码与 `Error::BadEntry`。
- AHCI：命令头 DW0 bit6 `W` 表示“主机→设备”，读命令必须清零。VMware 容忍写反，QEMU 会把
  主机缓冲的零写回盘上，表现为 `IDENTIFY` 全 0；修正后 `IDENTIFY`/读写/FLUSH 在 QEMU 通过。
- 修复：`save` 在持有 `STATE` 锁（`Terminal::execute` 内）时再次取同一把不可重入 `IrqLock`
  造成死锁；文件列表刷新移到 `apps::pump()` 批次末尾。
- 验证：`python tools\vantheor.py test --timeout 60` 全通过，新增 `boot-interactive`、
  `boot-volume`、`boot-procs` 三个 QEMU 场景（QEMU 场景共 8 个）。
- 事实边界：单核 BSP，无 SMP、无 `fork`/`exec`/管道、无进程内存回收；进程表 4 槽、程序只从卷
  只读装载；输入仅 PS/2，USB HID 未接入；数据卷扁平命名、无目录层级、无签名。

## 2026-12-08 · 爻言 M2：机器层、机器码后端与原生 ELF 映像

- 机器层内建（全部经 `以 … 问 名字` 调用）：`读内存`/`写内存` 读写物理内存与 MMIO
  （宽度 `一/二/四/八`），`读端口`/`写端口` 做端口 I/O（宽度 `一/二/四`），`开中断`/`关中断`
  控制可屏蔽中断，`装中断表` 装载 10 字节 IDTR 描述符，`停机` 让 CPU 停机等中断。
  新增操作码 `MEM_READ`/`MEM_WRITE`/`PORT_IN`/`PORT_OUT`/`INT_ON`/`INT_OFF`/`LOAD_IDT`/
  `MACHINE_HALT`（0x3e–0x45），反汇编助记与内建名一致；容器格式与版本 2 不变。
- `Host` trait 新增机器层方法（默认实现返回中文错误，宿主没有机器层时不会假装成功）。
  内核 `KernelHost` 在 ring 0 恒等映射下真实实现：`read_volatile`/`write_volatile`、
  `in`/`out`、`sti`/`cli`、`lidt [{}]`、`hlt`。
- 机器码后端 `crates/yaoyan/src/machine.rs`：消费同一份 `Program` 字节码直接生成 x86-64，
  只用易失寄存器与 `rbp`，本地槽在 `[rbp-8*(slot+1)]`，调用按 SysV 传参并在返回后回收参数、
  保留返回值；全局量基址内联后由 `Image::bind_globals` 回填。覆盖整数运算、比较、位运算、
  分支、循环、做法调用（含递归）与上列机器层内建。
- ELF 后端 `crates/yaoyan/src/elf.rs`：`BASE=0x02000000`，入口桩 `E8 rel32` + `FA F4 EB FD`，
  两个 PT_LOAD（代码段 R+X flags 5、全局段 R+W flags 6），与本机引导器的装载约定一致。
- 工具链新增 `yaoc 原生 源文件 [产物]`（默认后缀 `.爻像`），输出
  `已生成 … 字节=… 机器码=… 全局=…`。
- 新示例 `lang/examples/原生.爻文`（无拉丁字母）：向 COM1 逐字节写 `YY-NATIVE`，用 `但凡`
  累加 1..10，再用 `写端口` 触发 QEMU 调试退出。
- 验证：宿主 63 项通过（新增 8 项，其中 5 项把生成的机器码拷进 RWX 页真实调用，验证循环、
  递归、位运算与真实内存写入）；`python tools\vantheor.py test --timeout 60` 新增
  `boot-yaoyan-native` 场景，爻言程序生成的 ELF 由本机引导器直接启动，串口输出
  `YY-NATIVE` 与 `7`，全量 5 个 QEMU 场景 PASS，自举固定点仍为
  `字节=17115 函数=65 常量=142`。
- 事实边界：机器码后端不支持文本、清单、物、错误值与 `未定`（需要裸机运行时），遇到会报
  “机器后端暂不支持”；机器码里的除零遵循 CPU `#DE`，没有中文错误与 `试`/`失` 捕获；原生
  映像没有重定位与动态装载。指针就是整数地址，物理内存/MMIO、端口 I/O、中断开关、中断表
  装载与停机都已就位，缺的是把这些原语拼成完整内核的工程与裸机运行库。

## 2026-12-08 · 爻言 M1d：跨模块物、可捕获运行期错误与自举扩词

- 跨模块物：`外传 物 点 有 横 、 纵 。` 允许把物交给别的书；别的书用
  `造 形 之 点 ， 横 三 ， 纵 四` 造物，字段名/顺序/个数仍在编译期校验。模块信息里新增
  `records`（只含 `外传` 的物），未外传的物依旧只在本模块可见，报错为
  “模块 `形` 没有公开物 `点`”。
- 可捕获运行期错误：新增句式 `试 ： … 倘若 失 以 因 ： … 至此 。`。正文任何一步失败
  （除零、越界、类型不符、做法里冒上来的失败）都会转到 `失` 段，原因包成错误值存进 `因`；
  正文顺利走完则跳过该段。错误恢复把操作数栈与调用栈帧回退到 `试` 开始处，栈帧外安装的
  处理器在 `返` 时一并清理。步数上限与调用深度上限不可捕获；`答`/`退出`/`止` 是正常结束。
- 字节码新增 `SET_HANDLER`/`POP_HANDLER`（0x3c/0x3d），反汇编助记为 `设护`/`撤护`；
  VM 的运行循环改为“单步返回结果，失败则交给最近的处理器”，没有处理器时才向外报错。
  容器格式与版本 2 不变。
- 自举编译器扩词：`lang/selfhost/compiler.爻文` 的表达式解析新增 `位或`、`位异或`、
  `位与`、`左移`、`右移` 与一元 `位非`（优先级与宿主一致），内建表新增
  `新建缓冲 追加字节 取字节项 存字节 缓冲转文 错误 是错 错因`；仍不支持
  `外传`/`取`/`物`/`造`/`试`。
- 验证：宿主 55 项通过（新增 8 项覆盖跨模块物与 `试`/`失` 的四条路径）；自举固定点变为
  `字节=17115 函数=65 常量=142`（第一级代码 14232 字节），`words.爻文` 7 行输出与宿主
  一致；`python tools\vantheor.py test --timeout 60` 全量通过，4 个 QEMU 场景 PASS。
- 事实边界：错误仍是**值**，没有异常语义与重新抛出；`试` 正文之外的失败依然中止程序；
  字段查找仍在运行期按名字进行，没有静态类型检查；内核、引导器与 ring 3 在此轮仍为 Rust
  （爻言当时没有指针、结构体内存布局、中断/MMIO 与机器码生成能力；M2 已补上机器层与机器码，
  见上一条）。

## 2026-12-08 · 爻言 M1b/M1c：记录与错误值

- 记录：最外层 `物 点 有 横 、 纵 。` 声明物的字段与顺序；`造 点 ， 横 三 ， 纵 四` 造物，
  字段名/顺序/个数在编译期校验；`甲 之 横` 取字段、`改 甲 之 横 为 五 。` 存字段；物是
  共享值（`Value::Record`，`Rc<RecordValue>`），做法内改动对调用方可见；打印为
  `点〔横 五、纵 四〕`，结构相等可按值比较。
- 错误值：`错误` 把一段文本包成错误值，`是错` 判断、`错因` 取原因；做法可以用
  `答 以 以 「…」 问 错误 。` 把失败当值返回，调用方用 `倘若 以 结果 问 是错 ：` 分支。
  错误是值而不是异常：没有抛出/捕获与栈展开，除零等运行期错误仍直接中止。
- 字节码新增 `RECORD_NEW`/`FIELD_GET`/`FIELD_SET`（0x36–0x38）与
  `ERROR_NEW`/`ERROR_IS`/`ERROR_TEXT`（0x39–0x3b），反汇编助记为
  `造物 取物 存物 造错 是错 错因`；容器格式与版本 2 不变。
- 验证：宿主 47 项通过（新增 6 项覆盖记录与错误值）；自举固定点仍为
  `字节=15571 函数=61 常量=116`；`python tools\vantheor.py test --timeout 60` 全量通过，
  4 个 QEMU 场景 PASS；`yaoc 运行` 记录样例输出 `点〔横 三、纵 九〕`。
- 事实边界：`物` 只在声明它的模块里能 `造`，`外传` 不导出物，跨模块只能传递/取字段/比较；
  取字段按名字在运行期查找，不做静态类型检查；错误值不参与算术，条件视其为不成立；
  自举编译器的词表仍停在第三版基础词，不认识上述新词与新内建。

## 2026-12-08 · 爻言 M1a：位运算与字节缓冲

- 新增六个成词关键字：`位与` `位或` `位异或` `左移` `右移` `位非`；`非` 仍是逻辑非。
  优先级从低到高为 `或 且 位或 位异或 位与 等于/不等于 比较 左移/右移 加减 乘除取余
  一元`，移位量按 64 位字取低六位，`右移` 保留符号位。
- 字节码新增 `BAND`/`BOR`/`BXOR`/`SHL`/`SHR`/`BNOT`（0x2f–0x34）与 `BUFFER_TEXT`
  （0x35），反汇编助记符为 `位与 位或 位异或 左移 右移 位非 缓冲转文`；容器格式与
  版本 2 未变。
- 新增五个内建做法：`新建缓冲`（复用建列）、`追加字节`、`取字节项`、`存字节`、
  `缓冲转文`；`缓冲转文` 逐项要求 0 到 255 的整数并要求整体是合法 UTF-8，否则报错。
- 验证：宿主 41 项通过（新增 5 项覆盖数值、优先级、移位边界、缓冲写入读取与两类错误）；
  自举固定点保持 `字节=15571 函数=61 常量=116`，`words.爻文` 7 行输出不变；
  `python tools\vantheor.py test --timeout 60` 全量通过，4 个 QEMU 场景 PASS。
- 事实边界：新词与新内建只在宿主编译器与 VM 中生效，`lang/selfhost/compiler.爻文` 的
  词表仍为第三版基础词，自举子集不含它们；记录与错误值尚未实现；内核、引导器与 ring 3
  仍用 Rust 编写，爻言无法替代需要结构体、指针、中断与机器码生成的部件。

## 2026-12-07 · 爻言第三版“话本式”与去影子

- 表面语言第三次重写，目标是“看不出任何语言的影子”：关键字全部换成话本白话词
  （`定 为 改 言 答 以 倘若 否则 至此 但凡 尚 立 便 反复 如此 需 办 毕 事 外传 取 之 书
  问 且 或 非 负 加 减 乘 除以 取余 等于 不等于 小于 不大于 大于 不小于 是 否 未定`），
  句式全部重拟：`定 甲 为 三 。`、`改 甲 为 四 。`、`言 式 。`、`答 以 式 。`、
  `倘若 式 ： … 否则 ： … 至此 。`、`但凡 式 尚 立 ， 便 反复 如此 ： … 至此 。`、
  `立 名 之 事 ， 需 甲 、 乙 ， 如此 办 ： … 办 毕 。`、`外传 立 …`/`外传 定 …`、
  `取 「路径」 之 书 为 名 。`、`以 式 、 式 问 名`（无参 `问 名`）、`别名 之 名`。
- 16 个内建做法改名为双字白话：`转文 此刻 退出 新建 添入 取出 改存 连串 长度 字节
  截段 取字 认数 是数 读文 取参`；`取字` 放开为完整 Unicode 码点（拒绝代理区）。
- 去英文痕迹：操作码助记符全部中文（`推整 推文 推空 推疑 载 存 载全 存全 弃 加 减 乘
  除 余 负 等 不等 小于 不大于 大于 不小于 非 且 或 跳 若不 调 返 言 转文 此刻 退出 止
  建列 增项 取项 存项 连 长度 字节 截段 取字 认数 是数 读文 取参`）；反汇编标题与函数表
  中文、偏移与操作数十进制、文本转义写作 `〔换行〕` 等；容器魔数改为 UTF-8 的 `爻言码`
  （9 字节）、版本升为 2；`yaoc` 子命令改为 `生成/运行/检查/反汇编/自举/版本`，错误与
  状态前缀改为 `爻言：`；模块内函数名用 `路径 之 名字` 而非 `::`。
- `lang/selfhost/compiler.爻文` 用新句式与新的解析规则整体重写（含 `立 … 办 毕`、
  `但凡 … 尚 立`、`以 … 问 …`），自举产出后以十六进制输出，诊断行改用 `※` 前缀。
  固定点 `字节=15571 函数=61 常量=116`（第一级代码 13087 字节）。
- 工具链与内核同步：`/apps/演示.爻文` 取 `/apps/数学库.爻文` 并输出 `总计 十二 基数
  四十`；`/apps/读入.爻文` 输出 `读入 三百七十七 字节`；REPL 命令以中文为准
  （`：列出/：运行/：样例/：保存/：载入/：清空/：退出/：帮助`），因扫描码键盘只有
  字母键，另设数字命令 `：1`…`：8`，启动演示用 `:3/:2/:4/:7` 驱动。
- 验证：宿主 36 项通过；自举固定点成立且 `words.爻文` 7 行输出与宿主编译一致；
  `words.爻码` 728 字节、298 步执行；4 个 QEMU 场景 PASS；串口
  `file lines=1 steps=107 status=0 container bytes=399 read bytes=377 repl runs=1 output="阶乘 一百二十" saved=250`。
- 事实边界：条件、循环、调用是计算本身，任何语言都要有，这里只是用中文句子表达；
  被清除的是全部借用形式（关键字、括号/分号/等号、英文助记符、ASCII 魔数、英文命令行）。
  内核终端键盘仍只产生 ASCII 字节，因此中文源码要靠演示程序或外部输入注入；自举编译器
  仍只覆盖“自举子集”（不含 `外传`/`取`/成员访问）。

## 2026-12-07 · 白话中文句式、中文扩展名与三值逻辑

- 爻言表面语言整体重写为**白话中文**，不再沿用上一版的 `设/函/归/若/否则/终/当/言`
  关键词式写法，也不再模仿任何现有语言的括号、分号、等号语法：句子以 `。` 收尾、
  以 `：` 起块、以 `到此为止` 收块；`名字 记作 表达式 。` 定义、`让 名字 变成 …`
  赋值、`说出 …` 输出、`答作 …` 返回、`如果 … 不然 …` 分支、`只要 …` 循环、
  `做法 名字 ， 要 甲 、 乙 ：` 定义做法、`公开` 导出、`从 「路径」 借来 别名 。` 导入、
  `把 参数 交给 做法 。` 调用（无参数写 `请 做法 算`）、`别名 的 名字` 访问成员。
- 词法改为“空格分隔的整词 + 标点”：`「」` 是文本（可跨行、无转义）、`（…）` 是注释
  （可嵌套）、`。：、，` 是标点；整数用中文数字（`零〇一二两三四五六七八九十百千万亿`，
  允许 `负` 前缀），阿拉伯数字也接受（数字不是字母）。输出同样用中文数字。
  新增 `crates/yaoyan/src/numeral.rs`（中文数字解析与回写）并在 `lib.rs` 公开
  `parse_number`/`number_text`。
- 新增三值逻辑：`Value::Unsure`（写作 `未定`）、操作码 `PUSH_UNSURE`（0x2d）、
  内建谓词 `是数字` 与操作码 `IS_NUMBER`（0x2e）；`并且/或者/并非` 按 Kleene 三值
  规则传播，条件只在明确为 `是` 时成立。**取舍结论**：机器层继续用二进制（x86-64
  无三值硬件，UTF-8 一个汉字 3 字节、单字节操作码、64 位整数），三值放在语言层，
  用它表达白话里的“不确定”。
- 16 个内建做法改名为白话动词：`转成文字 此刻 退出 新建清单 添加一项 取出项 改存项
  连成串 清单长度 取字节 截一段 取字符 认数字 是数字 读文件 取参数`；值类型名与
  运行时错误消息全部改为中文（`整数 文本 清单 空 未定`）。
- 文件格式名改为中文：源码 `.爻文`、字节码容器 `.爻码`；`yaoc build` 默认写出
  `.爻码`，`yaoc run`/`disasm` 同时接受两种后缀；反汇编标题与函数表改为中文，
  文本常量用 `「」` 引。
- `lang/selfhost/compiler.爻文` 用新句式整体重写（词法分析、递归下降语法、字节码
  生成、容器编码），固定点 `字节=15558 函数=61 常量=112`；容器十六进制输出改用
  `取字符` 按码点生成，源码因此不含任何拉丁字母（新增测试扫描
  `lang/examples/*.爻文` 与自举编译器源码）。
- `lang/examples/sum.爻文`、`lang/examples/words.爻文` 重写；示例输出 7 行，数字改为
  中文（如 `阶乘 一、二、六、二十四、一百二十`）。
- 内核：示例改为 `/apps/数学库.爻文`、`/apps/演示.爻文`、`/apps/记录.爻文`、
  `/apps/读入.爻文`；启动自检期望改为 `总计 十二 基数 四十`、`读入 三百七十六 字节`
  与 `阶乘 一百二十`；REPL 增加 `:sample`（载入内置样例）与中文命令别名
  （`：列出`/`：运行`/`：样例`/`：保存`/`：载入`/`：清空`/`：退出`），`:save` 无参数时
  写入 `/apps/记录输出.爻文`。串口证据：
  `file lines=1 steps=107 status=0 container bytes=391 read bytes=376 repl runs=1 output="阶乘 一百二十" saved=257`。
- 测试：宿主 36 项通过（新增中文数字往返、三值逻辑、白话句式、无拉丁字母检查、
  中文扩展名容器往返），4 个 QEMU 场景 PASS，`PASS selfhost yaoc: 固定点成立
  字节=15558 函数=61 常量=112`。

## 2026-12-07 · 纯中文爻言、编译工具链与自举

- 语言更名为「爻言」（Yaoyan，源码 `.yao`、产物 `.yaoc`），并改为**纯中文表面**：
  关键字 `设`/`函 … 以 …`/`归`/`若 … 否则 … 终`/`当 … 终`/`且`/`或`/`非`/`共`/
  `引 … 为 …`/`言`，英文关键字被移除并新增拒绝性测试；词法支持中文标识符
  （UTF-8 多字节按整体扫描）。更名原因：`VNL`、`Vanta`、`洛书`、`Yan` 等名称均已被
  既有语言或工具占用。
- 扩展语言能力：新增 `Value::List` 与 11 个操作码（`LIST_NEW/LIST_PUSH/LIST_GET/
  LIST_SET/LIST_JOIN/BYTE_AT/SLICE/CHAR/PARSE_INT/LEN/READ_FILE/ARG`），并新增系统
  调用 `SYS_READ`（读文件）与 `SYS_ARG`（取命令行参数）；步数上限可配置，默认
  2,000,000，调用深度上限提高到 128。16 个中文内建
  `言 文 刻 退 列 加 取 置 连 长 序 截 字 数 读 参`。
- 新增 `crates/yaoyan/src/format.rs`：`.yaoc` 字节码容器（魔数 `YAOLANG\0`、版本 1、
  函数表/常量表/全局槽数/入口/代码）编解码与反汇编，含坏魔数、坏版本、截断等测试。
- 新增 `crates/yaoc`（`yaoc` 二进制）：`build`（源码 → 容器）、`run`（直接执行）、
  `check`（只编译）、`disasm`（源码或容器反汇编）、`bootstrap`（自举验证）。
- 新增 `lang/selfhost/compiler.yao`：**完全用爻言写成的编译器**——词法分析、递归下降
  语法分析、字节码生成、容器编码与十六进制输出，共 65 个任务、97 个常量。
  `yaoc bootstrap` 先用 Rust 编译器编译它，再用它编译自己，产物逐字节相同
  （`固定点成立 字节=13975 函数=65 常量=97`），最后用它编译
  `lang/examples/words.yao` 并与宿主编译结果逐行比对（7 行全部一致）。
- `kernel/src/fs.rs`：示例改为中文源码 `/apps/mathx.yao`、`/apps/demo.yao`，
  新增 `/apps/repl.yao` 与 `/apps/io.yao`（后者验证 `读`/`参`）。
- `kernel/src/yaoyan.rs`：`KernelHost` 实现 `SYS_READ`（走 ramfs）；启动自检新增
  容器往返（`container bytes=372`）与 `读`/`参` 校验（`read bytes=209`、`无参数`）。
- `kernel/src/apps.rs`：REPL 演示改用 ASCII 命令 `:load/:run/:save/:quit` 载入中文
  样例（终端键盘路径是扫描码 ASCII），验证 `阶乘 120` 与 125 字节保存。
- 明确边界：爻言不是任何现有语言的兼容层；无浮点、结构体、闭包、动态模块加载、GC
  与标准库；文本按 UTF-8 字节处理；自举编译器只覆盖不含 `共`/`引`/成员访问的子集，
  无类型检查与优化，其产物与宿主编译器不逐字节相同，一致性由固定点与示例输出比对
  保证。
- 验证：`python tools/vantheor.py test --timeout 60` 通过（爻言宿主测试 29 项，
  4 项 QEMU PASS，启动日志含 `VANTHEOR yaoyan: file lines=1 steps=107 status=0
  container bytes=372 read bytes=209 repl runs=1 output="阶乘 120" saved=125`）。

## 2026-12-07 · 自创 Yaoyan 语言、字节码 VM、系统调用 ABI 与终端编辑器/REPL

- 新增 `crates/yaoyan`（`vantheor-yaoyan`）：`lexer`/`parser`/`compiler` 将 Yaoyan 源码
  编译为真实字节数组（1 字节操作码 + 小端操作数），`vm` 为栈式字节码解释器，
  `abi` 定义 `SYS_OUT`/`SYS_TICKS`/`SYS_EXIT`。语言范围严格限定为整数、字符串、
  函数、分支、循环与模块（本里程碑当时写作 `when/else`、`loop while`、`bring ... as`、
  `share`；同日下一条已把字面改为纯中文 `若/否则`、`当`、`引 … 为`、`共`，并移除
  英文关键字）；无浮点、结构体、闭包、动态模块加载、GC 与标准库。每程序 2,000,000
  步上限，调用深度上限 64。18 项宿主单元测试通过（算术优先级、字符串与转义、递归
  `factorial(10)`、分支、循环求和、模块导出且只初始化一次、循环导入拒绝、
  `ticks`/`exit` ABI、编译期参数数量校验、运行时错误与步数上限）。
- 新增内核 `kernel/src/yaoyan.rs`：`VfsLoader` 从 ramfs 解析 `bring`；`KernelHost`
  实现 `say` 输出与实时 tick 读取；`Session` 是终端内的行编辑器 + REPL
  （`:list/:run/:save/:load/:clear/:quit`，逐行累积、整体编译运行）。
- `kernel/src/apps.rs`：终端新增 `yaoyan` 模式与 `yaoyan`/`yaoyan edit <path>` 命令，Yaoyan
  会话激活时所有输入行交由 `Session`；新增 `yaoyan_repl_demo()` 经真实输入队列
  驱动终端执行递归程序并保存文件。
- `kernel/src/input.rs`：新增 `scancode_shifted_char`/`char_for`/`ascii_key`，
  使真实按键与脚本化输入都能产生 `"`、`()`、`<`、`=`、`+`、`*`、`:` 等字符。
- `kernel/src/fs.rs`：在 ramfs 中新增 `/apps` 与示例模块 `/apps/mathx.yao`、
  `/apps/demo.yao`。
- `kernel/src/main.rs` 与 `tools/vantheor.py`：启动自检真实运行
  `/apps/demo.yao`（输出 `total 12 base 40`），并经终端 REPL 运行 `fact(5)`
  （输出 `fact 120`）、保存 `/apps/repl.yao`，串口输出
  `VANTHEOR yaoyan: file lines=1 steps=... repl runs=1 output="fact 120" saved=111`。
- 明确边界：Yaoyan 不是现有语言的兼容层，也不宣称可运行任意现有程序；当前为
  编译期模块链接，无动态模块加载、包管理与网络；终端单行上限 48 字节。
- 验证：`python tools/vantheor.py test --timeout 40` 通过（Yaoyan 宿主测试全通过，
  4 项 QEMU PASS，启动日志包含上述 `VANTHEOR yaoyan:` 行）。

## 2026-12-07 · 统一图层树（原生窗口 + 浏览器帧）

- `crates/compositor/src/compositor.rs`：新增 `LayerKind`/`Layer` 与
  `Compositor::compose_layers`。原生窗口表面与浏览器帧进入同一 back-to-front
  列表，按 z 序做裁剪与 source-over 混合，并同步登记窗口位置。
- `kernel/src/compose.rs`：启动自检改为构造两层场景——底层原生窗口图层、
  顶层 ring 3 浏览器帧图层——并额外校验原生像素可见、浏览器层覆盖原生层。
- `tools/vantheor.py`：宿主测试列表加入 `vantheor-compositor`（15 项）。
- 明确边界：统一图层树已用于合成器 API 与启动自检；桌面窗口渲染器仍直接
  绘制原生窗口，尚未改为经图层树输出；完整浏览器引擎仍未作为 ring 3 进程
  运行。
- 验证：`python tools/vantheor.py test --timeout 30` 通过（宿主测试全通过、
  4 项 QEMU PASS）。

## 2026-12-07 · 浏览器帧改由 ring 3 程序产出

- `kernel/src/user.rs`：新增 `SYS_PRESENT_FRAME`（编号 2）。系统调用校验
  `first >= USER_BASE`、长度恰为 256、`first + length <= USER_STACK_TOP`，通过后
  把 8×8 BGRA 帧拷入内核静态帧缓冲并置就绪标志；`browser_frame()` 对外提供
  只读切片。
- 新增第二段用户态演示程序 `vantheor_browser_demo_start/end`：在用户栈上按
  `tile_pixel` 的同一配色绘制 8×8 瓦片，`mov eax, 2; mov rdi, rsp; mov esi, 256;
  int 0x40` 提交后以 `SYS_EXIT` 退出。`run_browser_frame()` 复用与 `run()` 相同的
  建空间/切 CR3/进入 ring 3 流程，并输出
  `VANTHEOR user: browser frame produced bytes=256 ring3 exit=0`。
- `kernel/src/compose.rs`：帧源改为 `user::browser_frame()`，并先与
  `tile_pixel` 模型逐字节比对；内核不再自行构造合成器输入。
  `kernel/src/main.rs` 在 `compose::verify` 前调用 `user::run_browser_frame()`。
- `tools/vantheor.py`：BOOT_TAIL 新增上述 ring 3 日志与 `VANTHEOR compose:`。
- 明确边界：ring 3 程序是演示帧生产者，完整浏览器引擎仍未作为 OS 用户态进程
  运行；内核桌面合成器仍只绘制原生窗口。
- 验证：`python tools/vantheor.py test --timeout 30` 通过（4 项 PASS）。

## 2026-12-07 · 合成器接入内核启动路径

- `kernel/src/compose.rs`：启动期在真实 IPC 通道上发送 8×8 浏览器窗口瓦片
  分片帧，用 `vantheor_compositor::{send_frame, FrameReceiver, Compositor}` 重组
  合成，逐像素回读校验后恢复桌面并核对帧校验和；串口输出
  `VANTHEOR compose: window=... size=8x8 checksum=... pixels=64 verified`。
- `kernel/src/ipc.rs` 新增 `create_channel()` 与 `with_channel()`；
  `kernel/src/gfx/mod.rs` 新增 `blit_bgra()` 与 `pack_rgb()`。
- 明确边界：自检帧由内核构造，并非真实浏览器进程输出；浏览器尚未作为 OS
  用户态应用运行，内核桌面合成器仍只绘制原生窗口。
- 验证：`python tools/vantheor.py test --timeout 30` 通过（4 项 PASS），QEMU
  启动日志含 `VANTHEOR compose:`。

## 2026-12-07 · 浏览器分片帧合成器 crate（宿主测试）

- 新增 `crates/compositor`（`vantheor-compositor`，`#![no_std]`）：`protocol` 在
  `vantheor_ipc` 固定 64 字节通道上按 `VHR1`/`VHC1`/`VHE1` 头重组分片帧，
  FNV-1a 校验，拒绝尺寸/长度非法与乱序/校验和不匹配的帧；`compositor` 把
  BGRA 帧按固定窗口槽位以非预乘 source-over 混合进调用方扫描表面，支持负坐标
  与越界裁剪，全程不分配。
- 测试：11 项宿主测试覆盖分片往返、超长帧拒绝、乱序复位、校验失败、尺寸校验、
  不透明复制、半透明混合、负坐标裁剪与槽位上限。
- 明确边界：内核启动路径尚未把显示通道泵入该 crate，浏览器尚未作为 OS 用户态
  应用运行；现有内核桌面合成器仍只绘制原生窗口。

| 内容 | 修改文件 |
| --- | --- |
| 帧分片协议与软件合成器 | `crates/compositor/src/protocol.rs`、`crates/compositor/src/compositor.rs`、`crates/compositor/src/lib.rs` |
| workspace 成员 | `Cargo.toml` |
| 文档 | `README.md`、`ARCHITECTURE.md`、`ROADMAP.md`、`CHANGELOG.md` |

## 2026-12-07 · 增量重绘与帧耗时统计（Round 5）

- 增量重绘：`kernel/src/gfx/mod.rs` 把原 `render()` 的场景绘制抽成 `paint(Option<Geometry>)`，新增 `repaint(damage)` 只重绘指定矩形；绘制仍覆盖整场景，但画布裁剪到 damage 区域，因此局部更新逐像素等价于全屏重绘。启动自测把终端移动 `(40, 28)`，用旧矩形 ∪ 新矩形再外扩 12 像素（覆盖双层阴影与聚焦光晕）作为 damage。
- 填充路径优化：新增 `Display::fill_span`，每行只做一次边界计算并连续 `write_volatile`，`Canvas::fill` 从“每像素一次函数调用 + 两次边界检查”改为按行 span 写入，降低整帧与拖动重绘的热路径开销。
- 帧耗时统计：`gfx::stats()` 返回 `frames`、`partial_frames`、`last_cycles`、`last_partial_cycles`、`last_partial_pixels`；耗时用 x86_64 TSC 测量。QEMU 实测整帧 `32,428,496` 周期、局部 `4,069,070` 周期（约 12.5%），与像素覆盖比例一致。
- 自测与断言：移动后先局部重绘并读回校验和，再全屏重绘同一状态并读回，两者必须相等。实测局部覆盖 `290,048 / 2,304,000` 像素（12.6%），两次校验和均为 `0x45472266edfbc1bc`。新增串口证据 `VANTHEOR gfx: repaint pixels=... checksums=a/b ok=1`；`tools/vantheor.py` 同步 marker、正则与断言（像素 1000–1,000,000、`frames>=3`、`partial_frames=1`、两校验和相等）。
- 实测：`build`、`test --timeout 120`、`vmware-test --timeout 120`、`release --version 0.8.0` 全部通过；宿主 69 项 Rust 与 5 项 Python、QEMU 4 场景、VMware 双启动与异常探针均通过；桌面帧 `0x8e59f2ccfdb58533 colors=45`、应用帧 `0x4cec4c7c895a262e colors=51`；VMware 账本链头仍为 `e745ca02…9ad2`（records=64），QEMU 仍为 `2f5d8345…14b7`。
- 明确边界：仍无逐帧渲染循环与动画，damage 矩形由调用者计算（本自测只覆盖窗口移动），尚未对键盘输入、焦点切换与 Dock 悬停自动推导 damage；无双缓冲与垂直同步，撕裂/掉帧仍由宿主呈现路径决定；VMware 内 TSC 读数不递增（局部与整帧均为 `10001`），故耗时结论只引用 QEMU，VMware 以像素覆盖与校验和断言为准。

| 内容 | 修改文件 |
| --- | --- |
| 增量重绘、行填充与帧统计 | `kernel/src/gfx/mod.rs` |
| 自测、damage 计算与串口证据 | `kernel/src/main.rs` |
| marker、正则与断言 | `tools/vantheor.py` |
| 文档 | `README.md`、`TESTING.md`、`CHANGELOG.md` |

## 2026-12-07 · macOS 风窗口控制与最小化/关闭恢复（Round 4）

- 交通灯控制：`kernel/src/wm.rs` 新增 `Control`（Close/Minimize/Maximize）与 `Geometry`，三个圆点圆心由 `control_center` 按标题栏左侧 `CONTROL_LEFT=18`、`CONTROL_SPACING=16` 统一计算；`window_control_at` 对命中的最上层可见窗口做圆内命中测试（半径容差 7 像素）。`toggle_maximize` 在浮动态与工作区几何之间切换，浮动态存入 `restore`，还原时重新 `clamp_window`。
- 可见性状态：`State` 增加并行数组 `visible`/`maximized`/`restore`（不修改 `Window` 结构）；关闭与最小化都只隐藏窗口、保留应用状态，Dock 点击经 `open()` 重新可见；`focused_id`、`cycle_focus_by`、`begin_drag`、`focus_at` 与合成器均过滤隐藏窗口。`hide()` 会把焦点交给剩余可见窗口中层级最高者。
- 事件与渲染：`kernel/src/apps.rs` 在 Dock 命中之后、标题栏拖动之前处理交通灯——最大化/还原、最小化、关闭分别计数；Dock 打开隐藏窗口时计一次恢复。`kernel/src/gfx/mod.rs` 在标题栏左侧绘制红 `0xff5f57`、黄 `0xfebc2e`、绿 `0x28c840` 三个圆点（未聚焦为灰 `0x4a4f57`，聚焦时加一点高光），移除旧的右侧关闭方块，标题文字右移到 `x+66`；会话脚本中原先用于聚焦的标题栏点击移到标题栏中点，避免误触左侧圆点。
- 会话与断言：终端先最大化并核对几何等于工作区、再还原并核对回到原浮动几何；文件浏览器最小化后由 Dock 图标 1 恢复；设置关闭后由 Dock 图标 3 恢复。`kernel/src/main.rs` 断言 `maximize=1 minimize=1 close=1 restore=2 geometry=1 hidden=1 redisplays=2`，并新增串口证据行 `VANTHEOR wm: controls ...`；`tools/vantheor.py` 同步 marker、正则与断言。
- 实测：`build`、`test --timeout 120`、`vmware-test --timeout 120`、`release --version 0.8.0` 全部通过；宿主 69 项 Rust 与 5 项 Python 测试、QEMU 4 场景、VMware 双启动与异常探针均通过。关键证据：`VANTHEOR wm: controls maximize=1 minimize=1 close=1 restore=2 geometry=1 hidden=1 redisplays=2`；桌面帧 `checksum=0x8e59f2ccfdb58533 colors=45`、应用帧 `checksum=0x4cec4c7c895a262e colors=51`；VMware 两次启动账本链头仍为 `e745ca02…9ad2`（records=64），QEMU 仍为 `2f5d8345…14b7`（records=64）。
- 明确边界：合成器仍是单帧静态软件渲染，圆点无悬停动画与缩放过渡；“关闭”只是隐藏窗口并保留应用内存状态，尚未实现进程销毁/应用重启语义；最大化只吸附固定工作区，不支持分屏、贴边或跨显示器；最小化没有 Dock 缩略图预览。

| 内容 | 修改文件 |
| --- | --- |
| 交通灯命中、最大化与可见性 | `kernel/src/wm.rs` |
| 控制事件、Dock 恢复与会话脚本 | `kernel/src/apps.rs` |
| 三圆点渲染与隐藏窗口跳过 | `kernel/src/gfx/mod.rs` |
| 断言、串口证据与离线校验 | `kernel/src/main.rs`、`tools/vantheor.py` |
| 文档 | `README.md`、`TESTING.md`、`CHANGELOG.md` |

## 2026-12-07 · 指针拖动窗口与终端光标行编辑（Round 3）

- 指针拖动窗口：`kernel/src/wm.rs` 新增 `Drag` 状态与 `begin_drag`/`drag_to`/`dragging`/`end_drag`。按下标题栏时选择层级最高的命中窗口，同时提升并聚焦它；拖动过程中窗口左上角按抓取偏移跟随指针，并复用 `clamp_window` 保持在面板与 Dock 之间。`kernel/src/apps.rs` 的指针与按钮事件接入该状态，会话脚本抓取终端标题栏分 3 步拖动 `(+24,+18)`，实测几何由 `(208,232)` 变为 `(232,250)`。后续仅用于聚焦的标题栏点击（位移为 0）不会覆盖已测量的拖动结果。
- 终端光标行编辑：`kernel/src/apps.rs` 的 `Line` 增加 `insert_at`/`remove_at`，`Terminal` 增加 `input_cursor` 与左/右/`Home`/`End`/`Delete`（扫描码 `0x4b`/`0x4d`/`0x47`/`0x4f`/`0x53`）处理；插入、退格与删除都发生在光标处，历史召回后光标回到行尾，`Esc` 与执行后归零，单行上限仍为 48 字节。`kernel/src/gfx/mod.rs` 的 `draw_terminal` 依据光标位置分两段绘制输入行，块光标可出现在行中。
- 会话与断言：`kernel/src/apps.rs` 先构造 `echo abc`，左移 3 次、在 `abc` 前插入 `x`、`Delete` 删除 `a`，回车得到 `xbc`；随后输入 `abc`、`Home`、前置 `echo `、`End`、追加 `z`，回车得到 `abcz`。`kernel/src/main.rs` 断言 `commands=13`、`cursor_moves=5`、`deletes=1`、`last_reply=abcz`、`drag_moves=3` 且拖动位移为 `24,18`，并新增两条串口证据行。`tools/vantheor.py` 的 `BOOT_TAIL`、正则与断言同步。
- 实测：`build`、`test --timeout 120`、`vmware-test --timeout 120` 全部通过；宿主 69 项 Rust 与 5 项 Python 测试、QEMU 4 场景、VMware 双启动与异常探针均通过；`release --version 0.8.0` 重新生成并验签 3 件产物（`manifest verified artifacts=3`）。关键证据：`apps session windows=5 commands=13`、`window drag moves=3 delta=24,18 from=208,232 to=232,250`、`shell edit cursor_moves=5 deletes=1 reply="abcz"`、`history recalls=4 clears=1`；VMware 两次启动账本链头仍为 `e745ca02…9ad2`（records=64）。
- 明确边界：合成器仍是单帧静态软件渲染，块光标不随时间闪烁；拖动仅支持标题栏平移，不含缩放、贴边吸附或多指针；行编辑按单字节 ASCII 处理，单行容量 48 字节；账本链头由保留窗口的起始 `seq` 决定，QEMU 本次保留窗口为 `seq=15..78`（链头 `2f5d8345…14b7`），VMware 为 `seq=17..80`（`e745ca02…9ad2`），两端均由离线验证器按各自记录重算通过，因此不声称跨平台链头相同。

| 内容 | 修改文件 |
| --- | --- |
| 标题栏拖动与命中钳制 | `kernel/src/wm.rs`、`kernel/src/apps.rs` |
| 光标行编辑与渲染 | `kernel/src/apps.rs`、`kernel/src/gfx/mod.rs` |
| 串口断言与离线校验 | `kernel/src/main.rs`、`tools/vantheor.py` |
| 文档 | `README.md`、`TESTING.md`、`CHANGELOG.md` |

## 2026-12-07 · 交互可用性、兼容版本查询与账本 schema 签名绑定（Round 2）

- 终端可用性：`kernel/src/apps.rs` 的 `Terminal` 新增 8 槽命令历史环形缓冲与召回游标——`↑`（0x48）/`↓`（0x50）召回历史、`Esc`（0x01）清空当前行并回到草稿；执行时去重，`↑`+回车不会把同一条命令反复塞入历史。`kernel/src/gfx/mod.rs` 的 `draw_terminal` 现在绘制 `$ ` 提示符、实时输入行和块光标——此前输入缓冲区从不渲染，键入内容不可见。
- 反向键盘导航：`kernel/src/input.rs` 的 `Event::Key` 增加 `shift` 字段，快捷方式不再依赖隐藏修饰键状态；`kernel/src/wm.rs` 将聚焦循环收敛为 `cycle_focus_by(delta)`，`Tab` 正向、`Shift+Tab` 反向遍历全部窗口。
- Windows 兼容版本查询：PE 层新增第 4 个导入 `GetVersion`（id=3），返回 `(800 << 16) | (8 << 8)`，即 Vantheor 兼容级别 0.8 build 800；`kernel/userland/windows_smoke.rs` 解包 major/minor/build 并逐项断言，再经 `WriteFile` 输出 `version compat=0.8 build=800`。`kernel/build.rs` 的 IAT/ILT/名称偏移同步为 ILT `0x30`、IAT `0x58`、DLL 名 `0x80`、名称对 `0x90/0xa0/0xb0/0xc0`。该返回值描述本系统的兼容层版本，不冒充任何微软内核版本。
- 账本 schema 签名绑定：新增 `kernel/audit-schema.txt`（内容 `vantheor-audit/1`）；`kernel/build.rs` 把该字符串的 SHA-256 作为 `ledger=` 条目写入 Ed25519 签名清单；`kernel/src/release.rs` 验签后重算 kernel 侧 `include_str!` 的 schema 摘要并要求与清单一致，随后打印 `VANTHEOR release: ledger schema=... sha256=...`。`tools/vantheor.py` 的 `run_qemu` 与 `verify_attestation` 都离线重算该摘要，schema 与签名清单脱钩即判失败。
- 实测：`build`、`test --timeout 120`、`vmware-test --timeout 120`、`release --version 0.8.0` 全部通过；QEMU 4 场景、宿主 69 项 Rust 与 5 项 Python 测试、VMware 两次启动与异常探针均通过。关键证据：`apps session windows=5 commands=11`、`keyboard focus cycles=5`、`keyboard reverse cycles=5`、`shell history recalls=4 clears=1`、`windows compat verified imports=4 calls=7 exit=0`、`ledger schema=vantheor-audit/1 sha256=1467acaa…1c7f`；账本链头仍为 `e745ca02…9ad2`。
- 明确边界：合成器仍是单帧静态合成，没有持续重绘循环，因此块光标不随时间闪烁；`Shift` 目前只参与 `Tab` 快捷方式，字符输入仍为小写；`GetVersion` 仅覆盖兼容层版本，不实现 NT 内核版本语义、注册表或其他桌面 API；历史容量 8 条、单行 48 字节。

| 内容 | 修改文件 |
| --- | --- |
| 命令历史、Esc、输入行渲染 | `kernel/src/apps.rs`、`kernel/src/gfx/mod.rs` |
| Shift+Tab 与修饰键 | `kernel/src/input.rs`、`kernel/src/wm.rs`、`kernel/src/apps.rs` |
| Windows `GetVersion` | `kernel/src/windows.rs`、`kernel/userland/windows_smoke.rs`、`kernel/build.rs` |
| 账本 schema 绑定 | `kernel/audit-schema.txt`、`kernel/build.rs`、`kernel/src/audit.rs`、`kernel/src/release.rs`、`tools/vantheor.py` |
| 文档 | `README.md`、`TESTING.md`、`CHANGELOG.md` |

## 2026-12-07 · 桌面视觉打磨与兼容身份统一（Phase 9 切片 E–F）

- 切片 E（美观）：`kernel/src/gfx/mod.rs` 在不改变任何渲染产物的既有校验语义下做视觉打磨——壁纸绘制居中的 `VANTHEOR` 品牌水印（含渐变下划线与 `SELF-HOSTED DESKTOP` 副标题）；面板与 Dock 改为竖直渐变并带亮色上边缘；窗口投影升级为“环境投影 + 接触投影”双层，聚焦窗口在边框外多出一圈 1 像素强调光晕并在标题栏顶部保留强调条；标题栏本身按聚焦状态向强调色渐变并加底部分隔线；关闭按钮加高光；Dock 图标改为内嵌描边加顶部反光，聚焦窗口对应的图标绘制强调环，运行中的图标指示点加宽为 8×3；面板中央新增居中工作区胶囊、右侧时钟前加运行状态点。全部为整数运算与 `no_std` 安全绘制，未引入浮点、分配或新依赖。
- 切片 F（兼容身份）：`kernel/src/shell.rs` 的 `uname` 输出由残留的 `VANTHEOR 0.8 x86_64` 统一为 `VANTHEOR 0.8 x86_64`；`kernel/src/linux.rs` 的 `utsname` 六字段改为诚实的 Vantheor 身份 `Vantheor` / `vantheor` / `0.8.0` / `#1 VANTHEOR compatibility` / `x86_64` / `vantheor.local`，`kernel/userland/linux_smoke.rs` 的相应断言同步；`/readme.txt` 文案由 `VANTHEOR FS` 改为 `VANTHEOR FS`。Windows PE 侧当前只导出 `WriteFile`/`GetTickCount`/`ExitProcess` 三个导入，不存在可被查询的版本标识，因此未伪造 `GetVersionEx` 之类的假实现，保持“未实现即不声称”。
- 实测：`python tools/vantheor.py build`、`test --timeout 120`、`vmware-test --timeout 120` 全部通过；宿主 69 项 Rust 与 5 项 Python 测试、QEMU 4 场景、VMware 两次启动与异常探针均通过。视觉与字符串改动不触碰审计事件，自证账本链头仍为 `e745ca02a453174bca5a9d4643cda38088c21f5eef9ca0e2f51b53d948fa9ad2`。
- 明确边界：合成器仍为 CPU 线性帧缓冲软件渲染，无 GPU 加速与逐帧动画（静态合成帧）；水印与装饰不含透明混合，仅做颜色插值；Windows 兼容层未实现版本查询与注册表等桌面 API。

| 内容 | 修改文件 |
| --- | --- |
| 桌面视觉打磨 | `kernel/src/gfx/mod.rs` |
| Linux/Shell 身份字符串 | `kernel/src/linux.rs`、`kernel/src/shell.rs`、`kernel/userland/linux_smoke.rs` |
| ramfs 文案 | `kernel/src/fs.rs` |
| 文档 | `README.md`、`TESTING.md`、`CHANGELOG.md` |

## 2026-12-07 · 品牌改名 Vantheor 与自证启动账本

- 品牌层改名：产品名定为 `Vantheor`（梵穹），串口输出前缀由 `VANTHEOR ` 改为 `VANTHEOR `，图形横幅改为 `VANTHEOR`。构建工具 `tools/vantheor.py` 更名为 `tools/vantheor.py`，镜像 `vantheor.img`/`vantheor-test.img`/`vantheor-exception-probe.img` 更名为 `vantheor*.img`，VMware 串口日志更名为 `vantheor.serial.log`、测试目录更名为 `VMware 安装目录下的 VANTHEOR-OS-tests/`。ESC/FAT OEM 名与卷标同步为 `VANTHEOR`。内部标识保持不变：crate 名 `vantheor-*`、EFI 路径 `\VANTHEOR\KERNEL.ELF`、环境变量 `VANTHEOR_QEMU`/`VANTHEOR_OVMF_*`/`VANTHEOR_HOST_TARGET`、发布清单 schema `vantheor-release/1`。
- 新增独有特性“自证启动账本”：`kernel/src/audit.rs` 的 `dump()` 在停驻前按插入顺序打印全部保留事件，并把每条规范记录 `seq|kind|subject|object|status|tick\n` 折进从 32 字节全零开始的滚动 SHA-256 链，输出 `VANTHEOR attest: records=<n> head=<64 hex>`；`Event` 增加单调 `seq` 以绑定账本顺序。
- 离线验证器：`tools/vantheor.py` 新增 `verify_attestation()`，按同一规范重算链并要求与链头逐字节一致，篡改、缺行或乱序即判失败；VMware 常规镜像的两次启动都执行该校验。
- 实测：QEMU 4 场景、宿主 69 项 Rust 与 5 项 Python 测试、VMware 双启动与异常探针全部通过；两次 VMware 启动均输出 `records=64` 且链头一致，离线重算 `head` 完全匹配。
- 唯一性边界：`Vantheor` 经联网检索无同名操作系统或软件；不声称与全网零结果（任何可发音短词都无法保证），但可确认无同名 OS/软件。账本当前驻留内存、每次启动重建，链头的持久化与签名归档列为下一步。

| 内容 | 修改文件 |
| --- | --- |
| 账本哈希链与链头 | `kernel/src/audit.rs` |
| 串口前缀与横幅 | `kernel/src/**`、`bootloader/src/main.rs` |
| 离线验证器与断言 | `tools/vantheor.py`、`tests/test_vmware.py` |
| 镜像卷标 | `tools/image.py` |
| 文档 | `README.md`、`ARCHITECTURE.md`、`ROADMAP.md`、`SECURITY.md`、`RELEASE.md`、`CONTRIBUTING.md`、`TESTING.md`、`CHANGELOG.md` |

## 2026-12-07 · Shell 实时命令与键盘窗口导航（Phase 9 切片 D）

- `kernel/src/shell.rs` 从 4 条固定命令扩展为 10 条脚本化命令：在 `pwd`/`ls`/`cat`/`uname` 之外新增 `help`、`echo`、`free`、`uptime`、`ps`、`audit`，全部读取实时内核状态——`free` 输出堆已用/空闲、arena 数与空闲页帧，`uptime` 输出定时器 tick 与调度切换数，`ps` 输出线程数及两线程 tick，`audit` 输出环形缓冲事件/失败/覆盖计数。
- `kernel/src/apps.rs` 的原生终端支持同一套 10 条命令：`free`/`uptime`/`ps`/`audit` 直接从 `memory`/`sched`/`audit` 服务取数，`echo` 回显参数，`help` 列出全部命令；脚本会话由 4 条命令扩展为 10 条并逐条断言。
- `kernel/src/wm.rs` 新增 `cycle_focus()`：按窗口 id 升序循环聚焦下一个窗口；`kernel/src/apps.rs` 把 `Tab`（扫描码 0x0f）作为全局快捷键拦截，使无指针场景也能在桌面上切换窗口。
- `kernel/src/audit.rs` 新增 `events()`/`failures()` 只读访问器，供 shell 与终端读取审计摘要。
- `kernel/src/main.rs` 会话断言升级为 `commands=10` 且 `focus_cycles == windows`，并输出 `VANTHEOR apps: keyboard focus cycles=... windows=...`。
- `tools/vantheor.py` 的 `BOOT_TAIL` 增加键盘焦点标记；shell/apps 断言改为 `commands=10`，新增键盘焦点正则并要求 `cycles == windows == 5`。
- 实测：QEMU 与 VMware 下 `VANTHEOR shell: done commands=10`、`free heap used=0 free=4096 arenas=1`、`uptime ticks=306 switches=306`、`ps threads=4 thread0_ticks=153 thread1_ticks=153`、`audit events=64 failures=0 overwrites=15/16`、`keyboard focus cycles=5 windows=5`；宿主 69 项 Rust 与 5 项 Python 测试、QEMU 4 场景、VMware 双启动与异常探针全部通过。
- 明确边界：命令集合仍为脚本化回放，尚无逐行交互式编辑器与历史补全；`Tab` 聚焦为顺序循环，不支持反向（Shift+Tab）与图标化切换；终端单行上限 48 字节，超长输出截断。

| 内容 | 修改文件 |
| --- | --- |
| Shell 实时命令 | `kernel/src/shell.rs` |
| 终端命令与键盘聚焦 | `kernel/src/apps.rs` |
| 窗口聚焦循环 | `kernel/src/wm.rs` |
| 审计只读访问器 | `kernel/src/audit.rs` |
| 会话断言 | `kernel/src/main.rs` |
| 测试工具 | `tools/vantheor.py` |
| 文档 | `README.md`、`ROADMAP.md`、`ARCHITECTURE.md`、`TESTING.md`、`CHANGELOG.md` |

## 2026-12-07 · 错误路径收敛、AHCI 恢复与长时间运行（Phase 9 切片 C）

- 新增统一致命路径 `fatal()`：任何启动期致命错误都按“打印 `VANTHEOR kernel: error` → 记录 `fault` 审计事件 → 输出审计摘要 → 停驻”执行；panic 处理器与致命异常分发器复用同一契约，异常不再只打印后静默停机。
- `kernel/src/audit.rs` 增加 `Fault`/`Stability` 类别与 `overwrites` 计数：环形缓冲满时覆盖最旧槽位并累计覆盖次数，证明长时间运行下内存上界固定；`events` 始终不超过 64 槽。
- `kernel/src/hw/ahci.rs`：数据路径 `issue` 在失败后读取 `PxSSTS.DET` —— 设备仍在（DET=3）则复位端口重试一次，设备消失则返回 `AHCI device detached`，把热拔出收敛为可处理 I/O 错误而非死等；新增 `attempts/retries/failures` 计数。探测命令（IDENTIFY、SET FEATURES、FLUSH 能力探测）走不计数的 `issue_once`，避免正常的 FLUSH 降级被误记为 I/O 故障。
- `kernel/src/main.rs` 增加 300 tick 长时间运行浸泡：两线程与 100 Hz 定时器持续运行，每 4 tick 写一条 stability 审计事件以触发环形覆盖，每 16 tick 申请并释放一个物理页帧；结束前校验堆容量/空闲量、页帧空闲数、抢占切换数与线程 B tick 均未漂移，任一失败走 `fatal()`。输出 `VANTHEOR stability: soak ticks=... switches=... samples=... overwrites=... heap_used=... heap_delta=0 ... frame_delta=0 ... ahci_failures=0`。
- `crates/memory` 堆新增 `free_bytes()`，内核 `memory::heap::stats()` 暴露 `(arenas, capacity, free)` 供浸泡比对。
- `tools/vantheor.py` 的 `BOOT_TAIL` 增加 stability 标记，VMware 断言新增浸泡正则并要求 `ticks>=250`、`switches>0`、`samples>0`、`overwrites>0`、`frame_cycles>0`、`heap_delta=0`、`frame_delta=0`、`ahci_failures=0`。
- 实测：QEMU `soak ticks=300 switches=300 samples=74 overwrites=15 heap_delta=0 frame_delta=0`；VMware 两次启动 `overwrites=16`、`ahci_attempts=37/39 ahci_retries=0 ahci_failures=0`，A/B 槽位与异常探针回归通过；宿主 69 项 Rust 与 5 项 Python 测试全部通过。
- 明确边界：热插拔为命令失败后的轮询检测，尚无 AHCI 中断与异步热插拔事件；浸泡为 300 tick（约 3 秒）的确定性验证，不是小时级压力测试；重试上限为一次。

| 内容 | 修改文件 |
| --- | --- |
| 统一致命路径与浸泡 | `kernel/src/main.rs`、`kernel/src/arch/trap.rs` |
| 审计覆盖计数 | `kernel/src/audit.rs` |
| AHCI 重试与拔出检测 | `kernel/src/hw/ahci.rs` |
| 堆可观测性 | `crates/memory/src/heap.rs`、`kernel/src/memory/heap.rs` |
| 测试工具 | `tools/vantheor.py` |
| 文档 | `README.md`、`ROADMAP.md`、`ARCHITECTURE.md`、`TESTING.md`、`SECURITY.md`、`CHANGELOG.md` |

## 2026-12-07 · 签名信任根、W^X 审计与审计日志（Phase 9 切片 B）

- 新增 `vantheor-ed25519` crate（只依赖 `core`）：5x51-bit limb 域运算、扩展坐标点加/倍点、RFC 8032 编解码、scalar mod L 规约、FIPS 180-4 SHA-512；7 项宿主单测覆盖 SHA-512 NIST 空串/abc、流式一致性、RFC 8032 TEST 1/2/3 逐字节比对、篡改消息/签名/非规范 S 拒绝。
- `kernel/build.rs` 改为生成 `name=hex` 发行清单并用 `tools/keys/dev_ed25519.seed` 派生的 Ed25519 私钥整体签名，`cargo:rustc-env` 注入清单、签名与公钥；同时保留 `VANTHEOR_PACKAGE_SHA256` 供 Installer 使用，确保包摘要单一来源。
- `kernel/src/release.rs` 改为先验证清单签名，再按签名清单逐项校验 ELF64/PE32+/原生包摘要；打印 `VANTHEOR release: signature ed25519 verify=ok signer=... manifest=... bytes` 与逐项 `verify ... sha256=... bytes=...`，任一失败即停驻。
- `kernel/src/memory/paging.rs` 新增 `Tables::audit_wx`：遍历全部 4 KiB 叶子与 1 GiB/2 MiB 大页，统计 executable/writable/violations；用编译期常量断言锁定 `Permissions` 的 W^X 不变量。`memory::audit_wx` 打印 `VANTHEOR security: wx audit pages=... violations=...`，违规或零页即停机。
- 新增 `kernel/src/audit.rs`：64 槽定长环形缓冲记录 boot/memory/integrity/signature/persist 事件（类别/主体/对象/结果/tick），末尾输出 `VANTHEOR audit: last ...` 与 `VANTHEOR audit: events=... failures=... slots=64`；预期降级（如无数据盘）记为 skipped，不计入 failures。
- `persist.rs` 在挂载/格式化/状态/确认各分支写入审计事件；`main.rs` 接入启动、W^X、签名、完整性事件并在停驻前输出审计摘要。
- `tools/vantheor.py` 的 `BOOT_PREFIX`/`BOOT_TAIL` 增加值签、W^X 与审计标记，`host_tests` 纳入 `vantheor-ed25519`，VMware 断言新增签名/W^X/审计正则并要求 `violations=0`、`failures=0`、`pages>0`。
- 宿主测试增至 69 项 Rust 与 5 项 Python；QEMU 4 项启动场景通过；VMware 连续两次启动实测 `boots=1 slot=A pending=B` → `boots=2 slot=B`，签名验签 `signer=a5812e7f1b837811`、W^X `violations=0`、审计 `events=7 failures=0`，异常探针镜像通过。
- 明确边界：签名信任根为仓库内开发密钥（dev-only，发布前必须轮换）；审计日志仅驻留内存、无持久化与远程导出；W^X 审计为启动期快照，尚非全生命周期强制。

| 内容 | 修改文件 |
| --- | --- |
| Ed25519 crate | `crates/ed25519/Cargo.toml`、`crates/ed25519/src/lib.rs`、`Cargo.toml`、`Cargo.lock` |
| 开发签名密钥 | `tools/keys/dev_ed25519.seed`、`kernel/build.rs`、`kernel/Cargo.toml` |
| 启动验签 | `kernel/src/release.rs`、`kernel/src/apps.rs` |
| W^X 审计 | `kernel/src/memory/paging.rs`、`kernel/src/memory/mod.rs` |
| 审计日志 | `kernel/src/audit.rs`、`kernel/src/main.rs`、`kernel/src/persist.rs` |
| 测试工具 | `tools/vantheor.py` |
| 文档 | `README.md`、`ROADMAP.md`、`ARCHITECTURE.md`、`TESTING.md`、`SECURITY.md`、`CHANGELOG.md` |

## 2026-12-07 · 持久化存储与真实 A/B 槽位（Phase 9 切片 A）

- 新增 `vantheor-fs` crate（只依赖 `core`）：512 字节扇区、双 4096 字节元数据块（递增序号、读取择新、撕裂回退）、32 项文件表（名字 ≤32 字节）、每文件 8 扇区（≤4 KiB）数据区、内容 CRC-32；`BlockDevice` trait 抽象扇区读写与刷新。
- `vantheor-fs` 提供与磁盘布局对应的 `BootSlot` A/B 状态机：`begin` 推进启动计数并切到待验证槽，`stage` 记录待切换槽，`confirm` 仅在本次启动槽即待切换槽时清除 pending，尝试耗尽自动回滚；10 项宿主单测覆盖编解码往返/损坏拒绝、确认/回滚、CRC32、镜像头、覆盖写、格式化/挂载/容量与双块择优撕裂回退。
- 扩展 `kernel/src/hw/ahci.rs`：在 IDENTIFY 之外实现 48-bit LBA `READ/WRITE DMA EXT`、`FLUSH CACHE EXT`/`FLUSH CACHE`、`SET FEATURES` 写缓存使能与 `mfence`；探测时先使能写缓存并对 FLUSH 能力位做实测校验，谎报时降级为 `flush=none` 并输出 `flush downgraded`。根因是 VMware 虚拟盘写缓存初始未启用，直接 `0xEA`/`0xE7` 均 `ABRT`。
- 新增 `kernel/src/persist.rs`：启动时选择独立数据盘（仅空白盘或已格式化盘），格式化/挂载 VANTHEOR FS，读写 `boot.state`，在停驻前确认槽位；任一失败只记录日志并降级为内存态启动，不阻断引导。
- `tools/vmware.py`/`tools/vantheor.py` 增加 8 MiB 空数据盘与双启动流程（第二次复用同一目录与数据盘），并断言两次启动的状态推进证据。
- 新增 [docs/vantheor-fs.md](docs/vantheor-fs.md) 实现章节；同步更新 README、ROADMAP、ARCHITECTURE、TESTING、SECURITY、RELEASE 与 docs 索引，明确单盘、32 文件、≤4 KiB、无目录、无签名等限制。
- 宿主测试增至 62 项 Rust 与 5 项 Python；QEMU 4 项启动场景全部通过；VMware 连续两次启动实测 `boots=1 slot=A pending=B` → `boots=2 slot=B`，异常探针镜像通过。

| 内容 | 修改文件 |
| --- | --- |
| VANTHEOR FS crate | `crates/vantheorfs/Cargo.toml`、`crates/vantheorfs/src/lib.rs`、`Cargo.toml`、`Cargo.lock` |
| AHCI 块 I/O 与 FLUSH | `kernel/src/hw/ahci.rs` |
| 持久化集成 | `kernel/src/persist.rs`、`kernel/src/main.rs`、`kernel/Cargo.toml` |
| 测试工具 | `tools/vantheor.py`、`tools/vmware.py` |
| 文档 | `README.md`、`ROADMAP.md`、`ARCHITECTURE.md`、`TESTING.md`、`SECURITY.md`、`RELEASE.md`、`docs/vantheor-fs.md`、`docs/README.md`、`CHANGELOG.md` |

## 2026-12-07 · 完整性校验与可审计发行里程碑（Phase 8）

- 新增 `vantheor-integrity` crate（只依赖 `core`）：FIPS 180-4 SHA-256、hex 编解码、点分数字版本比较、A/B 槽位与回滚状态机；9 项宿主单测覆盖 NIST 向量（含一百万字节）、分块一致性、降级拒绝、尝试耗尽回滚与手动回滚。
- `kernel/build.rs` 在构建后计算内嵌 ELF64、PE32+ 与 `kernel/userland/hello.nap` 的真实 SHA-256，经 `cargo:rustc-env` 注入内核；新增 `VANTHEOR_PACKAGE_NAP` 让 Installer 嵌入真实包文件。
- 新增 `kernel/src/release.rs`：VFS 就绪后、兼容程序执行前校验三类内嵌载荷摘要，不匹配即停驻；Installer 写入前后校验字节与摘要，并输出统一证据行。
- `tools/vantheor.py` 新增 `release --version`：生成 `build/release/<version>/` 与 `manifest.json`（版本、UTC 时间、rustc、目标、产物大小/SHA-256），写入后重新读取逐项自校验；`vmware-test` 增加启动与安装摘要一致性断言。
- 新增 `RELEASE.md`，同步更新 README、ROADMAP、TESTING、SECURITY 与 docs 索引，明确未实现项：无私钥签名/信任根、无 Secure Boot、无持久化槽位、无恢复分区、无网络更新。
- 宿主测试增至 52 项 Rust 与 5 项 Python；常规与异常探针镜像均在 VMware 通过，三类载荷摘要校验成功，安装包摘要与启动期一致。

| 内容 | 修改文件 |
| --- | --- |
| 完整性原语 | `crates/integrity/Cargo.toml`、`crates/integrity/src/lib.rs`、`Cargo.toml`、`Cargo.lock` |
| 构建期摘要 | `kernel/build.rs`、`kernel/Cargo.toml`、`kernel/userland/hello.nap` |
| 启动与安装校验 | `kernel/src/release.rs`、`kernel/src/main.rs`、`kernel/src/apps.rs`、`kernel/src/linux.rs`、`kernel/src/windows.rs` |
| 发行工具 | `tools/vantheor.py` |
| 文档 | `RELEASE.md`、`README.md`、`ROADMAP.md`、`TESTING.md`、`SECURITY.md`、`CHANGELOG.md` |

## 2026-12-07 · 硬件发现与 ATA 磁盘里程碑（Phase 7）

- 启动 ABI 升至 v3（`BootInfo` 112 字节）：加载器从 UEFI 配置表取得 ACPI RSDP 物理地址并随引导信息传递；内核启动顺序检查同步更新。
- 新增 `vantheor-hw-abi` crate：RSDP/RSDT/XSDT/FADT 纯解析与校验和验证、ATA IDENTIFY 的型号与 LBA48/LBA28 扇区解码；6 项宿主单测覆盖正常与拒绝路径。
- 新增 `kernel/src/hw/pci.rs`：机制 #1 配置空间访问、总线 0–255 枚举、BAR 解析（含 64 位 BAR 对）；实测 VMware 7 个设备、2 存储、1 显示。
- 新增 `kernel/src/hw/ahci.rs`：BAR5 映射、端口停止/启动序列（SUD+FRE→FR、ST→CR）、VANTHEOR 自有命令列表/FIS/命令表，完成 `IDENTIFY DEVICE` 并读取型号与扇区数。修复 PRDT `DBC` 偏移（`0x88`→`0x8C`，此前零长度 DMA 触发设备 `ABRT`），并在发命令前等待设备空闲。
- 新增 `kernel/src/hw/acpi.rs`：RSDP 校验（含扩展校验和）、XSDT/RSDT 条目遍历、`FACP` 签名/长度/校验和校验，读取 SCI 中断与 PM1a 控制块；实测 rev2、OEM `VMWARE`、6 条目、`sci=9`、`pm1a=0x444`。
- `memory::map_mmio_page` 在目标页已映射时直接成功，避免 ACPI 表落在已映射 RAM 时误报。
- `tools/vantheor.py` 增加 PCI/AHCI/ACPI 证据标记与断言（设备数、端口数、扇区数、RSDP 版本与条目、SCI/PM1a 非零）。
- 宿主测试增至 43 项 Rust 与 5 项 Python；常规与异常探针镜像均在 VMware 通过。[测试记录](TESTING.md)

| 内容 | 修改文件 |
| --- | --- |
| 启动 ABI 与加载器 | `crates/boot-protocol/src/lib.rs`、`bootloader/src/main.rs`、`bootloader/src/uefi.rs` |
| 硬件 ABI | `crates/hw-abi/Cargo.toml`、`crates/hw-abi/src/lib.rs`、`Cargo.toml`、`Cargo.lock` |
| 硬件发现 | `kernel/src/hw/mod.rs`、`kernel/src/hw/pci.rs`、`kernel/src/hw/ahci.rs`、`kernel/src/hw/acpi.rs`、`kernel/src/memory/mod.rs`、`kernel/src/main.rs`、`kernel/Cargo.toml` |
| 测试与文档 | `tools/vantheor.py`、`TESTING.md`、`CHANGELOG.md`、`ROADMAP.md` |

## 2026-12-07 · Windows 兼容子系统里程碑（Phase 6）

- 新增 `vantheor-win-abi` crate：解析 PE32+（DOS/COFF/Optional 头、节表、导入目录），校验 `IMAGE_FILE_MACHINE_AMD64`、`PE32+` magic、节数上限、节页对齐与文件/镜像边界、入口落在可执行节、导入目录范围；提供 `Section`/`Image`/`Imports` 接口，7 项宿主单测覆盖正常与六类拒绝路径。
- 新增 `kernel/userland/windows_smoke.rs` 与 `kernel/build.rs` 的 Windows 构建分支：用 rustc 编译 COFF 对象并由 rust-lld 链接成基于 `0x0000_0080_0000_0000` 的真实 PE32+（`/fixed /base:0x8000000000 /entry:start /nodefaultlib`）；手工 `KERNEL32.dll` 导入描述符放在独立可写节 `.nvaidata`，构建脚本回填 ILT/IAT/名称 RVA 与 `DataDirectory[1]`。
- 新增 `kernel/src/windows.rs`：按节属性建立用户页（可执行只读、数据可写、BSS 清零），解析导入并把 IAT 补丁指向 ring 3 stub（`mov eax,id; int 0x41; ret`）；镜像以 base / 大小 / 导入三项与用户窗口交叉校验。
- 实现最小 Win32 子集：`WriteFile`（stdout/stderr 经串口输出并回写 `lpNumberOfBytesWritten`）、`GetTickCount`（APIC 计时换算）、`ExitProcess`（重建内核恢复帧返回启动路径）；未知服务返回 `STATUS_NOT_IMPLEMENTED`，参数越界返回 0。
- 扩展中断框架：`EXCEPTION_COUNT` 增至 66、新增 `WIN32_VECTOR=0x41`、DPL 3 门与专用分发分支，确保软件中断不进入设备 IRQ 的 EOI 路径。
- 宿主测试增至 37 项 Rust（新增 7 项 PE 解析）与 5 项 Python；常规与异常探针镜像均在 VMware 通过，内嵌 PE 以 3 个导入、5 次兼容调用、状态 0 退出。[测试记录](TESTING.md)

| 内容 | 修改文件 |
| --- | --- |
| PE32+ 解析 | `crates/win-abi/Cargo.toml`、`crates/win-abi/src/lib.rs`、`Cargo.toml`、`Cargo.lock` |
| 用户镜像与构建 | `kernel/userland/windows_smoke.rs`、`kernel/build.rs` |
| 兼容运行时 | `kernel/src/windows.rs`、`kernel/src/main.rs`、`kernel/Cargo.toml` |
| 中断框架 | `kernel/src/arch/trap.rs`、`kernel/src/arch/exceptions.S`、`kernel/src/arch/mod.rs` |
| 测试与文档 | `tools/vantheor.py`、`TESTING.md`、`CHANGELOG.md`、`ROADMAP.md` |

## 2026-12-07 · Linux 兼容子系统里程碑（Phase 5）

- 新增 `vantheor-linux-abi` crate：解析 ELF64 小端 `ET_EXEC`/`ET_DYN`/`EM_X86_64`，只接受 `PT_LOAD`，校验文件边界、`p_vaddr` 与 `p_offset` 页内一致性、2 MiB 段上限与入口落在镜像内；错误 magic、异地 machine、越界入口、截断文件均由 5 项宿主测试覆盖。
- 新增 `kernel/userland/linux_smoke.rs` 与 `linux_smoke.ld`：构建期由 `kernel/build.rs` 调用 rustc 生成静态链接的 ring 3 程序，链接在 `0x0000_0080_0000_0000`，`.ltext.*`/`.lrodata.*` 合入对应段后两个 `PT_LOAD` 均按 4 KiB 对齐。
- 新增 `kernel/src/linux.rs`：解析内嵌 ELF、按段建立用户页（代码只读可执行、数据只读、栈 NX 可写）、切换到用户 CR3、配置 `EFER.SCE`/`STAR`/`LSTAR`/`SFMASK` 并通过 `SYSCALL`/`SYSRET` 进出 ring 3。
- 实现 Linux 系统调用转换层：`write`、`read`（固定 `EBADF`）、`getpid`、`uname`、`clock_gettime`、`mmap`（兼容窗口内匿名页）、`futex`（返回 0/`-EAGAIN`）、`exit`/`exit_group`；未知调用返回 `-ENOSYS`。
- 修复系统调用桩的栈帧压栈顺序与 `SyscallFrame` 字段顺序不一致的问题；修复用户侧 inline asm 未声明参数寄存器被内核调用破坏（caller-saved）的问题。
- 扩展 `memory`：`UserPage` 多页镜像映射、活动用户 CR3 上补匿名页、读取当前 CR3；`kernel/src/main.rs` 在用户态 smoke 之后接入 `linux::run()`。
- 宿主测试增至 30 项 Rust 与 5 项 Python；常规与异常探针镜像均在 VMware 通过，内嵌程序完成 9 次系统调用并以状态 0 退出。[测试记录](TESTING.md)

| 内容 | 修改文件 |
| --- | --- |
| ELF64 解析 | `crates/linux-abi/Cargo.toml`、`crates/linux-abi/src/lib.rs`、`Cargo.toml`、`Cargo.lock` |
| 用户镜像与构建 | `kernel/userland/linux_smoke.rs`、`kernel/userland/linux_smoke.ld`、`kernel/build.rs` |
| 兼容运行时 | `kernel/src/linux.rs`、`kernel/src/main.rs`、`kernel/Cargo.toml` |
| 内存映射 | `kernel/src/memory/paging.rs`、`kernel/src/memory/mod.rs` |
| 测试与文档 | `tools/vantheor.py`、`TESTING.md`、`CHANGELOG.md`、`ROADMAP.md` |

## 2026-12-07 · 原生应用里程碑（Phase 4）

- 新增 `kernel/src/apps.rs` 原生应用层：定长行缓冲与固定状态，不依赖网页视图、Electron 或外部 UI 工具包。
- Terminal 通过扫描码映射接收键入并执行 `help`、`ls`、`cat /etc/motd`、`uname`，输出写入滚动行缓冲，数据来自 ramfs VFS。
- Files 列举 ramfs 根目录，支持点击行选择与回车打开预览；Monitor 显示真实 ticks、调度切换、窗口数与空闲页帧；Settings 循环四种强调色并触发整屏重绘；Installer 创建 `/apps`、写入并回读校验 `/apps/hello.nap` 23 字节。
- 窗口管理器扩展为 6 槽、5 种窗口类型，新增 `open`/`find`/`window`/`screen` 与统一 Dock 布局 `dock_rects`/`dock_icon_at`；合成器按应用快照绘制五个窗口，强调色动态生效。
- 输入队列新增 `pop`、`move_pointer`、扫描码到 ASCII 的正反向映射；应用会话用与硬件相同的队列完成点击、键入与焦点切换。
- 宿主测试保持 29 项（Rust 24、Python 5），常规与异常探针镜像均在 VMware 通过。[测试记录](TESTING.md)

| 内容 | 修改文件 |
| --- | --- |
| 原生应用 | `kernel/src/apps.rs` |
| 窗口管理 | `kernel/src/wm.rs` |
| 合成器 | `kernel/src/gfx/mod.rs` |
| 输入 | `kernel/src/input.rs` |
| 启动序列 | `kernel/src/main.rs` |
| 测试与文档 | `tools/vantheor.py`、`TESTING.md`、`CHANGELOG.md`、`ROADMAP.md` |

## 2026-12-07 · 图形系统与桌面合成里程碑（Phase 3）

- 启动 ABI 升至 v2，新增 `Framebuffer`（地址、宽高、stride、像素格式）与布局校验；加载器通过 GOP `LocateProtocol`/`query_mode`/`SetMode` 选择最大合法模式并随引导信息传递。
- 内核在自有页表中以 MMIO 权限身份映射扫描缓冲区；新增软件合成器直接写帧缓冲，包含渐变壁纸、顶部菜单栏、Dock、两窗口与指针，启动时回读全屏验证校验和、颜色数与点亮比例。
- 新增 5x7 位图字体与裁剪画布；新增固定槽位窗口管理器（z 序、焦点、拖动、命中测试）；新增 i8042 探测与输入事件队列，用脚本化指针/按键事件驱动焦点切换。
- 修复 ring 3 入口未保存/恢复 SysV callee-saved 寄存器（`rbx/rbp/r12-r15`）的问题；此前 `iretq` 用户帧会破坏内核调用方寄存器。
- 宿主测试保持 29 项（Rust 24、Python 5），常规与异常探针镜像均在 VMware 通过。[测试记录](TESTING.md)

| 内容 | 修改文件 |
| --- | --- |
| 启动 ABI 与加载器 | `crates/boot-protocol/src/lib.rs`、`bootloader/src/uefi.rs`、`bootloader/src/main.rs` |
| 内核显示与合成 | `kernel/src/gfx/font.rs`、`kernel/src/gfx/mod.rs`、`kernel/src/memory/mod.rs`、`kernel/src/main.rs` |
| 窗口与输入 | `kernel/src/wm.rs`、`kernel/src/input.rs` |
| 用户态 ABI 修复 | `kernel/src/user.rs` |
| 测试与文档 | `tools/vantheor.py`、`TESTING.md`、`CHANGELOG.md`、`ROADMAP.md` |

## 2026-12-07 · 核心系统服务里程碑（Phase 2）

- 新增 `vantheor-vfs`：无分配、定长节点的内存 ramfs，支持绝对路径目录/文件创建、读写、列举、删除，并拒绝重复节点、缺失父目录、`//`、`.`、`..` 和尾部斜杠。
- 新增 `vantheor-ipc`：定长消息的非阻塞环形队列，验证 FIFO 顺序、容量上限与非法句柄拒绝；内核通道 0 由线程 B 发送、启动线程接收。
- 新增 ring 3 用户空间：每进程页表根复制内核映射并独占 L4 slot 1（`USER_BASE=0x80_0000_0000`），用户代码页可执行只读、两页栈可写 NX，TSS `RSP0` 指向 16 KiB 内核栈。
- 新增 `int 0x40` 系统调用门（DPL 3）：`write` 校验调用者 CS 与用户缓冲区范围，`exit` 重建内核恢复帧返回启动路径。
- 新增脚本化 Shell，回放 `help`、`ls /`、`cat /etc/motd`、`uname`，数据来自 ramfs。
- 修复用户程序长度立即数被 Intel 语法汇编为绝对地址内存读取的问题（`mov edx, offset ...`）。
- 宿主测试增至 29 项（Rust 24、Python 5），常规与异常探针镜像均在 VMware 通过。[测试记录](TESTING.md)

| 内容 | 修改文件 |
| --- | --- |
| VFS 与 IPC crate | `crates/vfs/Cargo.toml`、`crates/vfs/src/lib.rs`、`crates/ipc/Cargo.toml`、`crates/ipc/src/lib.rs` |
| 内核内存与用户态 | `kernel/src/memory/paging.rs`、`kernel/src/memory/mod.rs`、`kernel/src/user.rs` |
| 内核服务 | `kernel/src/fs.rs`、`kernel/src/ipc.rs`、`kernel/src/shell.rs`、`kernel/src/main.rs`、`kernel/Cargo.toml`、`Cargo.toml` |
| 测试与文档 | `tools/vantheor.py`、`TESTING.md`、`CHANGELOG.md`、`ROADMAP.md` |

## 2026-12-07 · 内核堆、APIC 定时器与单核抢占里程碑

- 新增通用地址有序 free-list 堆（`vantheor-memory::heap`），支持对齐分配、释放、跨 arena 与相邻块合并。内核以 4 KiB 物理页帧为 arena 对接 `GlobalAlloc`，启动时执行真实写入、释放与重用自检。
- 新增 xAPIC 初始化：从 MSR 取得基址，经自有页表建立非缓存恒等映射，用 8254 PIT 校准 LAPIC 周期并启动 100 Hz 周期定时器。
- 新增抢占式内核线程调度器，扩展 IDT 到 48 个向量。定时器中断保存陷阱帧作为线程上下文，返回下一线程栈帧地址，由汇编恢复并 `iretq`。两条内核线程在 VMware 中验证轮转。
- 修复堆分裂路径重复插入导致的空闲链表自环；修正新线程初始栈的 SysV 对齐。
- 宿主测试增至 21 项，两台 VMware 虚拟机验证通过。[测试记录](TESTING.md)

| 内容 | 修改文件 |
| --- | --- |
| 通用堆与测试 | `crates/memory/src/lib.rs`、`crates/memory/src/heap.rs` |
| 内核内存 | `kernel/src/memory/mod.rs`、`kernel/src/memory/paging.rs`、`kernel/src/memory/heap.rs` |
| 中断与时钟 | `kernel/src/arch/apic.rs`、`kernel/src/arch/trap.rs`、`kernel/src/arch/exceptions.S`、`kernel/src/arch/mod.rs`、`kernel/src/sync.rs` |
| 调度与启动 | `kernel/src/sched.rs`、`kernel/src/main.rs` |
| 测试与文档 | `tools/vantheor.py`、`TESTING.md`、`CHANGELOG.md`、`ROADMAP.md` |

## 2026-12-07 · 物理页帧与四级页表里程碑

- 新增 `vantheor-memory` 页帧池，基于 UEFI 内存图登记常规内存，支持申请、释放和重用 4 KiB 页帧。
- 内核构造自己的四级页表并切换 `CR3`，按内核段和启动对象分配页权限，启用 NX 与内核写保护。
- 启动栈和三个异常栈共配置四个保护页。在指定 VMware Workstation 中验证 IST2 保护页的真实故障与恢复，并复测原两种异常探针。[测试记录](TESTING.md)

| 内容 | 修改文件 |
| --- | --- |
| 工程与页帧分配器 | `Cargo.toml`、`Cargo.lock`、`crates/memory/Cargo.toml`、`crates/memory/src/lib.rs` |
| 内核 | `kernel/Cargo.toml`、`kernel/x86_64.ld`、`kernel/src/main.rs`、`kernel/src/memory/mod.rs`、`kernel/src/memory/paging.rs`、`kernel/src/arch/mod.rs`、`kernel/src/arch/trap.rs` |
| 测试与文档 | `tools/vantheor.py`、`README.md`、`ARCHITECTURE.md`、`ROADMAP.md`、`CONTRIBUTING.md`、`SECURITY.md`、`CHANGELOG.md`、`TESTING.md`、`docs/README.md`、`docs/boot-protocol.md`、`docs/x86-exceptions.md`、`docs/boot-memory.md` |

## 2026-12-07 · BSP 描述符与异常里程碑

- 内核接管 GDT、TSS 和异常向量 0–31 的 IDT。双重故障、页故障和 NMI 分别拥有独立的 16 KiB IST 栈。
- 汇编异常入口统一陷阱帧，并将诊断交给 Rust。专用测试构建在 VMware 中验证真实断点与页故障以及 `iretq` 返回。
- 新增 VMware Workstation 自动启动、VMX/VMDK 打包、COM1 校验和关机工具。两种内核均通过指定 Workstation 实测。[测试记录](TESTING.md)

| 内容 | 修改文件 |
| --- | --- |
| 内核 | `kernel/Cargo.toml`、`kernel/src/main.rs`、`kernel/src/arch/mod.rs`、`kernel/src/arch/trap.rs`、`kernel/src/arch/exceptions.S` |
| 工具与验证 | `tools/vantheor.py`、`tools/vmware.py`、`tests/test_vmware.py` |
| 文档 | `README.md`、`ARCHITECTURE.md`、`ROADMAP.md`、`CHANGELOG.md`、`TESTING.md`、`SECURITY.md`、`docs/README.md`、`docs/boot-protocol.md`、`docs/x86-exceptions.md` |

## 0.1.0 · 2026-12-07 · 首次 UEFI 启动里程碑

- 建立 Rust 工作区、双客体目标、内核链接脚本、系统架构、启动 ABI v1 和分阶段验收规则。
- 新增原生 UEFI 加载器，读取启动卷中的独立 ELF64 内核，验证装载段、清零 BSS、获取最终 UEFI 内存图并退出 Boot Services。
- 新增独立内核入口，检查专用栈、CPU 状态、ELF 数据、BSS 和引导内存所有权，并通过轮询 16550 COM1 报告结果。
- 新增原始 GPT/FAT32 镜像生成、QEMU 启动、客体与宿主回归测试流程。测试矩阵见 [TESTING.md](TESTING.md)。
- 细化 GDT/IDT 和内存管理里程碑设计，建立后续系统服务、图形、原生应用、兼容子系统、驱动和发行的目录边界。

### 文件清单

| 阶段 | 文件 |
| --- | --- |
| Phase 0 工程与设计 | `.gitignore`、`Cargo.toml`、`Cargo.lock`、`.cargo/config.toml`、`README.md`、`ARCHITECTURE.md`、`ROADMAP.md`、`CONTRIBUTING.md`、`CHANGELOG.md`、`SECURITY.md`、`docs/README.md`、`docs/boot-protocol.md`、`docs/native-abi.md`、`docs/vantheor-fs.md`、`docs/graphics-desktop.md`、`docs/compatibility.md` |
| Phase 0 后续模块边界 | `services/README.md`、`drivers/README.md`、`compat/README.md`、`graphics/README.md`、`desktop/README.md`、`apps/README.md`、`sdk/README.md`、`release/README.md` |
| Phase 1 启动源码 | `bootloader/Cargo.toml`、`bootloader/src/main.rs`、`bootloader/src/lib.rs`、`bootloader/src/uefi.rs`、`bootloader/src/elf.rs`、`kernel/Cargo.toml`、`kernel/x86_64.ld`、`kernel/src/main.rs`、`crates/boot-protocol/Cargo.toml`、`crates/boot-protocol/src/lib.rs`、`crates/serial/Cargo.toml`、`crates/serial/src/lib.rs` |
| Phase 1 工具与验证 | `tools/vantheor.py`、`tools/image.py`、`tests/test_image.py`、`TESTING.md` |
